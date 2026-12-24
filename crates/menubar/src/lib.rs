//! Pure menu bar state, menu model, notification controller, CLI parsing, and
//! dashboard-launch helpers for `loupe-menubar` (`Loupe.app`).
//!
//! Shared across platforms so every non-AppKit invariant is verified on Linux,
//! Windows, and macOS.
pub mod icons;
#[cfg(target_os = "macos")]
pub mod macos;

use crate::icons::MenubarVisual;
use loupe_core::{
    integration,
    model::{self, Agent, Snapshot},
    notify::{NeedsYouTracker, Notice},
    product::{self, Environment},
    source::SourceError,
    status,
    terminal,
};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    time::Duration,
};

/// Bundle identifier used for `Loupe.app` and `UNUserNotificationCenter`.
pub const BUNDLE_ID: &str = "org.loupe.menubar";
/// Consistent label used across front ends for opening the interactive dashboard.
pub const OPEN_DASHBOARD_LABEL: &str = "Open the dashboard";
/// Menu toggle for pausing or re-enabling needs-you notifications during a session.
pub const NOTIFICATIONS_LABEL: &str = "Needs-you notifications";
/// Bottom menu action to exit the macOS menu bar app cleanly.
pub const QUIT_LABEL: &str = "Quit Loupe";

const FAILED_WINDOW_MS: f64 = 10.0 * 60_000.0;
const MAX_MENU_AGENTS: usize = 8;

/// Usage text for `loupe-menubar --help`.
pub const MENUBAR_BIN_USAGE: &str = "Usage: loupe-menubar [--db PATH] [--interval SECONDS] [--calm]

  --db PATH         T3 statev2.sqlite (default: ${T3CODE_HOME:-~/.t3}/userdata/statev2.sqlite)
  --interval SECS   data refresh period, minimum 0.5 (default 2)
  --calm            start with needs-you notifications turned off
  --version         show the installed version
  --help            list the options
";

/// Parsed `loupe-menubar` command.
#[derive(Clone, Debug, PartialEq)]
pub enum MenubarCommand {
    Help,
    Version,
    Run(MenubarConfig),
}

/// Configuration for a live macOS menu bar session.
#[derive(Clone, Debug, PartialEq)]
pub struct MenubarConfig {
    pub db_path: PathBuf,
    /// True when watching T3's default or `T3CODE_HOME` database (thread links allowed);
    /// false when launched with an explicit `--db PATH`.
    pub allow_open: bool,
    /// Explicit `--db` argument to forward when opening the dashboard from the menu bar.
    pub explicit_db: Option<PathBuf>,
    pub interval: Duration,
    /// When true, starts with "Needs you" macOS notifications turned off.
    pub calm: bool,
}

/// Parse `loupe-menubar` command-line arguments.
///
/// Silently ignores macOS LaunchServices `-psn_*` process serial arguments so launching
/// `Loupe.app` from Finder or LaunchServices never fails argument parsing.
pub fn parse_args(args: &[String], env: &Environment) -> Result<MenubarCommand, String> {
    let mut db: Option<String> = None;
    let mut interval_raw: Option<String> = None;
    let mut calm = false;
    let mut help = false;
    let mut version = false;
    let mut i = 0;

    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            break;
        }
        // macOS LaunchServices can inject `-psn_0_...` when launching `.app` bundles.
        if arg.starts_with("-psn_") {
            i += 1;
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with('-') => (f, Some(v)),
            _ => (arg.as_str(), None),
        };
        let take_bool = |slot: &mut bool| -> Result<(), String> {
            if inline.is_some() {
                return Err(format!("Option '{flag}' does not take an argument"));
            }
            *slot = true;
            Ok(())
        };
        let take_value = |i: &mut usize| -> Result<String, String> {
            if let Some(v) = inline {
                return Ok(v.to_owned());
            }
            match args.get(*i + 1) {
                Some(v) if !v.starts_with('-') || v == "-" => {
                    *i += 1;
                    Ok(v.clone())
                }
                _ => Err(format!("Option '{flag} <value>' argument missing")),
            }
        };
        match flag {
            "--help" | "-h" => take_bool(&mut help)?,
            "--version" => take_bool(&mut version)?,
            "--calm" => take_bool(&mut calm)?,
            "--db" => db = Some(take_value(&mut i)?),
            "--interval" => interval_raw = Some(take_value(&mut i)?),
            "--demo" => {
                return Err("loupe-menubar watches T3's database: leave out --demo".into());
            }
            _ if arg.starts_with('-') && arg != "-" => {
                return Err(format!("Unknown option '{arg}'"));
            }
            _ => {}
        }
        i += 1;
    }

    if version {
        let non_psn = args.iter().filter(|a| !a.starts_with("-psn_")).count();
        if non_psn != 1 {
            return Err("--version cannot be used with other options".into());
        }
        return Ok(MenubarCommand::Version);
    }
    if help {
        return Ok(MenubarCommand::Help);
    }

    let explicit = db.as_deref().is_some_and(|v| !v.is_empty());
    let db_path = if explicit {
        PathBuf::from(db.as_deref().unwrap())
    } else {
        product::default_database_for(env.t3code_home.as_deref(), env.home.as_deref())
    };
    let secs = product::parse_interval(interval_raw.as_deref());
    Ok(MenubarCommand::Run(MenubarConfig {
        db_path: db_path.clone(),
        allow_open: !explicit,
        explicit_db: explicit.then_some(db_path),
        interval: Duration::from_secs_f64(secs),
        calm,
    }))
}

/// Current state observed by the menu bar watcher.
#[derive(Clone, Debug)]
pub enum MenubarStatus {
    /// Waiting for the first poll result.
    Starting,
    /// Last poll succeeded.
    Ready(Snapshot),
    /// Last poll could not see or read T3's database (plain-language reason).
    Broken(String),
}

impl MenubarStatus {
    /// Format a [`SourceError`] into a short, plain-language reason matching `status.rs`.
    pub fn broken_from(err: &SourceError) -> Self {
        let message = match err.kind {
            "missing" => format!(
                "No T3 database at {}. Is T3 Code installed and opened once?",
                err.path.display()
            ),
            "unreadable" => format!(
                "Can't read the T3 database at {}: {}",
                err.path.display(),
                err.detail
            ),
            _ => format!("Unsupported T3 schema: {}", err.detail),
        };
        Self::Broken(message)
    }

    /// Icon and count state shown in the macOS menu bar.
    pub fn visual(&self) -> MenubarVisual {
        match self {
            Self::Starting => MenubarVisual::Idle,
            Self::Broken(_) => MenubarVisual::Broken,
            Self::Ready(snap) => {
                let (waiting, running) = counts(snap);
                if waiting > 0 {
                    MenubarVisual::NeedsYou(waiting)
                } else if running > 0 {
                    MenubarVisual::Running(running)
                } else {
                    MenubarVisual::Idle
                }
            }
        }
    }

    /// One-line hover summary matching the Omarchy bar widget and Windows tray.
    pub fn tooltip(&self) -> String {
        match self {
            Self::Starting => "Loupe · starting".to_owned(),
            Self::Broken(_) => "Loupe can't read T3".to_owned(),
            Self::Ready(snap) => {
                let (waiting, running) = counts(snap);
                if waiting == 0 && running == 0 {
                    return "Loupe · no agents running".to_owned();
                }
                let mut parts = Vec::with_capacity(2);
                if waiting > 0 {
                    parts.push(if waiting == 1 {
                        "1 needs you".to_owned()
                    } else {
                        format!("{waiting} need you")
                    });
                }
                if running > 0 {
                    parts.push(format!("{running} running"));
                }
                format!("Loupe · {}", parts.join(" · "))
            }
        }
    }

    /// Build the dropdown menu rows (needs-you first, then running, newest first, max 8).
    pub fn menu(&self, now_ms: f64, allow_open: bool, local_env: Option<&str>) -> MenuModel {
        match self {
            Self::Starting => MenuModel {
                state: MenuState::Starting,
                needs_you: Vec::new(),
                running: Vec::new(),
                total_waiting: 0,
                total_running: 0,
                more: 0,
                failed: 0,
            },
            Self::Broken(reason) => MenuModel {
                state: MenuState::Broken(reason.clone()),
                needs_you: Vec::new(),
                running: Vec::new(),
                total_waiting: 0,
                total_running: 0,
                more: 0,
                failed: 0,
            },
            Self::Ready(snap) => {
                let mut waiting: Vec<&Agent> = snap
                    .agents
                    .iter()
                    .map(AsRef::as_ref)
                    .filter(|a| model::needs_you(a))
                    .collect();
                let mut live: Vec<&Agent> = snap
                    .agents
                    .iter()
                    .map(AsRef::as_ref)
                    .filter(|a| model::running(a))
                    .collect();
                waiting.sort_by(|a, b| status::cmp_agents(a, b));
                live.sort_by(|a, b| status::cmp_agents(a, b));

                let total_waiting = waiting.len();
                let total_running = live.len();
                let show_waiting = total_waiting.min(MAX_MENU_AGENTS);
                let show_running = total_running.min(MAX_MENU_AGENTS - show_waiting);

                let to_row = |agent: &Agent, is_waiting: bool| {
                    let (title, meta) = format_row_parts(agent, is_waiting);
                    MenuRow {
                        title,
                        meta,
                        waiting: is_waiting,
                        link: if allow_open {
                            integration::agent_thread_link(agent, local_env)
                        } else {
                            None
                        },
                    }
                };

                let needs_you: Vec<MenuRow> = waiting
                    .iter()
                    .take(show_waiting)
                    .map(|a| to_row(a, true))
                    .collect();
                let running: Vec<MenuRow> = live
                    .iter()
                    .take(show_running)
                    .map(|a| to_row(a, false))
                    .collect();
                let shown = needs_you.len() + running.len();
                let more = (total_waiting + total_running).saturating_sub(shown);
                let failed = snap
                    .agents
                    .iter()
                    .flat_map(|a| a.events.iter())
                    .filter(|e| e.failed && e.t >= now_ms - FAILED_WINDOW_MS)
                    .count();

                let state = if total_waiting == 0 && total_running == 0 {
                    MenuState::Idle
                } else {
                    MenuState::Active
                };
                MenuModel {
                    state,
                    needs_you,
                    running,
                    total_waiting,
                    total_running,
                    more,
                    failed,
                }
            }
        }
    }
}

/// What the menu displays above the app actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuState {
    Starting,
    Idle,
    Active,
    Broken(String),
}

/// One agent entry in the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuRow {
    /// Cleaned thread title, fitted for menu width.
    pub title: String,
    /// Secondary metadata (`model · activity · context%`).
    pub meta: String,
    /// True when this agent needs the person.
    pub waiting: bool,
    /// `t3code://threads/...` URL to open when clicked (`None` under `--db` or missing env id).
    pub link: Option<String>,
}

/// Complete view model for the menu bar dropdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuModel {
    pub state: MenuState,
    pub needs_you: Vec<MenuRow>,
    pub running: Vec<MenuRow>,
    pub total_waiting: usize,
    pub total_running: usize,
    pub more: usize,
    pub failed: usize,
}

impl MenuModel {
    /// Optional footer line combining overflow and recent failed-call counts.
    pub fn footer(&self) -> Option<String> {
        let mut parts = Vec::with_capacity(2);
        if self.more > 0 {
            parts.push(format!("+{} more in the dashboard", self.more));
        }
        if self.failed > 0 {
            let noun = if self.failed == 1 {
                "failed tool call"
            } else {
                "failed tool calls"
            };
            parts.push(format!("{} {noun} in 10 min", self.failed));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// Pure controller combining [`MenubarStatus`], [`NeedsYouTracker`], and the session
/// notification switch (`--calm` / menu toggle).
#[derive(Clone, Debug)]
pub struct MenubarController {
    pub status: MenubarStatus,
    tracker: NeedsYouTracker,
    calm: bool,
}

impl MenubarController {
    pub fn new(calm: bool) -> Self {
        Self {
            status: MenubarStatus::Starting,
            tracker: NeedsYouTracker::new(),
            calm,
        }
    }

    pub fn notifications_enabled(&self) -> bool {
        !self.calm
    }

    /// Flip the session notification toggle and return whether notifications are now enabled.
    /// Does not re-notify threads that were already waiting while muted because
    /// [`NeedsYouTracker`] kept tracking transitions continuously.
    pub fn toggle_notifications(&mut self) -> bool {
        self.calm = !self.calm;
        !self.calm
    }

    /// Apply one watcher poll result and return any notices that should fire now.
    pub fn apply_poll(&mut self, poll: Result<Snapshot, SourceError>) -> Vec<Notice> {
        match poll {
            Ok(snapshot) => {
                // Always advance the tracker so toggling notifications on later never bursts
                // threads that were already waiting.
                let newly_waiting = self.tracker.update(&snapshot);
                self.status = MenubarStatus::Ready(snapshot);
                if self.calm {
                    Vec::new()
                } else {
                    newly_waiting
                }
            }
            Err(err) => {
                // Keep the tracker's baseline intact across transient read errors so
                // recovery does not re-notify threads that were already waiting.
                self.status = MenubarStatus::broken_from(&err);
                Vec::new()
            }
        }
    }
}

fn counts(snap: &Snapshot) -> (usize, usize) {
    let mut waiting = 0usize;
    let mut running = 0usize;
    for agent in &snap.agents {
        if model::needs_you(agent) {
            waiting += 1;
        } else if model::running(agent) {
            running += 1;
        }
    }
    (waiting, running)
}

/// Format one agent row into `(title, meta)` for macOS menu rendering.
pub fn format_row_parts(agent: &Agent, waiting: bool) -> (String, String) {
    let cleaned: String = terminal::clean(&agent.title)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let title = if cleaned.is_empty() {
        "Untitled".to_owned()
    } else {
        terminal::fit(&cleaned, 44)
    };

    let mut meta = Vec::with_capacity(3);
    let short_model = terminal::short_model(&model::clean(&agent.model));
    if !short_model.is_empty() {
        meta.push(short_model);
    }
    meta.push(activity_phrase(agent, waiting).to_owned());
    if let Some(pct) = context_percent(agent) {
        meta.push(format!("{pct}%"));
    }
    (title, meta.join(" · "))
}

/// Human-readable activity phrase matching `ui/AgentRow.qml`, `i18n/en.json`, and `loupe-tray`.
fn activity_phrase(agent: &Agent, waiting: bool) -> &'static str {
    if waiting {
        return "asking you";
    }
    if matches!(agent.status.as_str(), "queued" | "pending") {
        return "queued";
    }
    let Some(now) = &agent.now else {
        return "quiet";
    };
    match model::category(&now.kind, now.tool.as_deref()) {
        "shell" => "running a command",
        "read" => "reading",
        "edit" => "editing",
        "web" => "searching the web",
        "agent" => "running a subagent",
        "ask" => "asking you",
        "think" => "thinking",
        "reply" => "writing a reply",
        "you" => "reading your message",
        "note" => "sending a note",
        "tool" => "using a tool",
        _ => "working",
    }
}

fn context_percent(agent: &Agent) -> Option<u32> {
    let used = agent.context.used_tokens?;
    let max = agent.context.max_tokens?;
    if !(max > 0.0) {
        return None;
    }
    let ratio = (used / max).clamp(0.0, 1.0);
    if !ratio.is_finite() {
        return None;
    }
    Some((ratio * 100.0).round() as u32)
}

/// Candidate locations for the `loupe-term` / `loupe` CLI binary when opening the dashboard
/// from `Loupe.app` (which may run with Finder's minimal `PATH`).
pub fn dashboard_binary_candidates(
    current_exe: Option<&Path>,
    home: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if !out.contains(&path) {
            out.push(path);
        }
    };

    if let Some(exe) = current_exe {
        if let Some(exe_dir) = exe.parent() {
            // Dev layout (`target/release/loupe-term`) or bundled copy inside `Contents/MacOS/`.
            push_unique(exe_dir.join("loupe-term"));
            // Release folder layout: `<folder>/Loupe.app/Contents/MacOS/loupe-menubar`
            // sitting beside `<folder>/loupe-term`.
            if exe_dir.file_name().is_some_and(|n| n == "MacOS")
                && let Some(contents) = exe_dir.parent()
                && contents.file_name().is_some_and(|n| n == "Contents")
                && let Some(app_dir) = contents.parent()
                && let Some(bundle_parent) = app_dir.parent()
            {
                push_unique(bundle_parent.join("loupe-term"));
            }
        }
    }

    if let Some(path_var) = path_env {
        for dir in std::env::split_paths(path_var) {
            if !dir.as_os_str().is_empty() {
                push_unique(dir.join("loupe"));
                push_unique(dir.join("loupe-term"));
            }
        }
    }

    if let Some(home) = home {
        push_unique(home.join(".local").join("bin").join("loupe"));
        push_unique(home.join(".local").join("bin").join("loupe-term"));
        push_unique(home.join(".cargo").join("bin").join("loupe"));
    }
    push_unique(PathBuf::from("/opt/homebrew/bin/loupe"));
    push_unique(PathBuf::from("/usr/local/bin/loupe"));
    out
}

/// Resolve the first existing dashboard executable from [`dashboard_binary_candidates`].
pub fn find_dashboard_binary(
    current_exe: Option<&Path>,
    home: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Option<PathBuf> {
    dashboard_binary_candidates(current_exe, home, path_env)
        .into_iter()
        .find(|path| path.is_file())
}

/// POSIX single-quoted shell literal (safe for any UTF-8 path including spaces and quotes).
pub fn shell_single_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Build the self-deleting `.command` wrapper script used when forwarding `--db PATH` to
/// `Terminal.app` without requiring AppleScript Automation permissions.
pub fn dashboard_command_script(bin: &Path, explicit_db: Option<&Path>) -> String {
    let mut line = format!("exec {}", shell_single_quote(&bin.to_string_lossy()));
    if let Some(db) = explicit_db {
        line.push_str(" --db ");
        line.push_str(&shell_single_quote(&db.to_string_lossy()));
    }
    format!("#!/bin/sh\nrm -f \"$0\"\n{line}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use loupe_core::model::{Event, Item};
    use std::sync::Arc;

    fn agent(id: &str, title: &str, status: &str, started: Option<&str>) -> Arc<Agent> {
        Arc::new(Agent {
            kind: "thread".into(),
            id: id.into(),
            thread_id: id.into(),
            title: title.into(),
            status: status.into(),
            started: started.map(str::to_owned),
            ..Agent::default()
        })
    }

    #[test]
    fn parses_cli_flags_ignores_launchservices_psn_and_rejects_demo() {
        let env = Environment {
            home: Some("/tmp/home".into()),
            ..Environment::default()
        };
        let s = |xs: &[&str]| xs.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();

        // LaunchServices `-psn_*` argument is ignored cleanly.
        match parse_args(&s(&["-psn_0_12345", "--interval", "5", "--calm"]), &env).unwrap() {
            MenubarCommand::Run(cfg) => {
                assert_eq!(cfg.interval, Duration::from_secs(5));
                assert!(cfg.calm);
                assert!(cfg.allow_open);
                assert!(cfg.explicit_db.is_none());
            }
            other => panic!("expected Run, got {other:?}"),
        }

        // Minimum interval clamps to 0.5s; explicit --db disables thread links.
        match parse_args(&s(&["--interval=0.1", "--db", "/tmp/custom.sqlite"]), &env).unwrap() {
            MenubarCommand::Run(cfg) => {
                assert_eq!(cfg.interval, Duration::from_secs_f64(0.5));
                assert!(!cfg.calm);
                assert!(!cfg.allow_open);
                assert_eq!(cfg.explicit_db, Some(PathBuf::from("/tmp/custom.sqlite")));
            }
            other => panic!("expected Run, got {other:?}"),
        }

        assert_eq!(parse_args(&s(&["--help"]), &env), Ok(MenubarCommand::Help));
        assert_eq!(parse_args(&s(&["--version"]), &env), Ok(MenubarCommand::Version));
        assert_eq!(
            parse_args(&s(&["-psn_0_99", "--version"]), &env),
            Ok(MenubarCommand::Version)
        );
        assert!(parse_args(&s(&["--demo"]), &env).is_err());
        assert!(parse_args(&s(&["--bogus"]), &env).is_err());
    }

    #[test]
    fn visual_and_tooltip_match_omarchy_and_windows_states() {
        assert_eq!(MenubarStatus::Starting.visual(), MenubarVisual::Idle);
        assert_eq!(MenubarStatus::Starting.tooltip(), "Loupe · starting");

        let broken = MenubarStatus::Broken("No T3 database".into());
        assert_eq!(broken.visual(), MenubarVisual::Broken);
        assert_eq!(broken.tooltip(), "Loupe can't read T3");

        let idle = MenubarStatus::Ready(Snapshot::default());
        assert_eq!(idle.visual(), MenubarVisual::Idle);
        assert_eq!(idle.tooltip(), "Loupe · no agents running");

        let running = MenubarStatus::Ready(Snapshot {
            agents: vec![
                agent("a", "One", "running", None),
                agent("b", "Two", "queued", None),
            ],
            ..Snapshot::default()
        });
        assert_eq!(running.visual(), MenubarVisual::Running(2));
        assert_eq!(running.tooltip(), "Loupe · 2 running");

        let one_waiting = MenubarStatus::Ready(Snapshot {
            agents: vec![
                agent("a", "One", "waiting", None),
                agent("b", "Two", "running", None),
            ],
            ..Snapshot::default()
        });
        assert_eq!(one_waiting.visual(), MenubarVisual::NeedsYou(1));
        assert_eq!(
            one_waiting.tooltip(),
            "Loupe · 1 needs you · 1 running"
        );

        let two_waiting = MenubarStatus::Ready(Snapshot {
            agents: vec![
                agent("a", "One", "waiting", None),
                agent("b", "Two", "waiting", None),
            ],
            ..Snapshot::default()
        });
        assert_eq!(two_waiting.visual(), MenubarVisual::NeedsYou(2));
        assert_eq!(two_waiting.tooltip(), "Loupe · 2 need you");
    }

    #[test]
    fn menu_lists_needs_you_first_then_running_capped_at_eight_with_footer() {
        let now = 1_794_484_800_000.0;
        let mut w = (*agent("w1", "Build & test", "waiting", Some("2026-11-12T12:00:00Z"))).clone();
        w.model = "claude-opus-5-5".into();
        w.context.used_tokens = Some(54.0);
        w.context.max_tokens = Some(100.0);
        w.events.push(Event {
            t: now - 60_000.0,
            failed: true,
            ..Event::default()
        });

        let mut agents = vec![Arc::new(w)];
        for i in 0..9 {
            let mut r = (*agent(
                &format!("r{i}"),
                &format!("Task {i}"),
                "running",
                Some(&format!("2026-11-12T12:0{i}:00Z")),
            ))
            .clone();
            r.now = Some(Item {
                kind: "command_execution".into(),
                ..Item::default()
            });
            agents.push(Arc::new(r));
        }

        let status = MenubarStatus::Ready(Snapshot {
            agents,
            ..Snapshot::default()
        });
        let menu = status.menu(now, true, Some("env-1"));
        assert_eq!(menu.state, MenuState::Active);
        assert_eq!(menu.needs_you.len(), 1);
        assert_eq!(menu.running.len(), 7);
        assert_eq!(menu.more, 2);
        assert_eq!(menu.failed, 1);
        // No Win32 && ampersand escaping on macOS.
        assert_eq!(menu.needs_you[0].title, "Build & test");
        assert_eq!(menu.needs_you[0].meta, "opus 5.5 · asking you · 54%");
        assert!(menu.needs_you[0].waiting);
        assert_eq!(
            menu.needs_you[0].link.as_deref(),
            Some("t3code://threads/env-1/w1")
        );
        // Newest running thread is first (r8 started at 12:08).
        assert_eq!(menu.running[0].title, "Task 8");
        assert!(menu.running[0].meta.contains("running a command"));
        assert_eq!(
            menu.footer().as_deref(),
            Some("+2 more in the dashboard · 1 failed tool call in 10 min")
        );

        // Under --db (allow_open = false), thread links are suppressed.
        let menu_db = status.menu(now, false, Some("env-1"));
        assert!(menu_db.needs_you[0].link.is_none());
        assert!(menu_db.running[0].link.is_none());
    }

    #[test]
    fn menu_tie_breaks_equal_start_times_by_id_across_permutations() {
        let now = 1_794_484_800_000.0;
        let same = Some("2026-11-12T12:00:00Z");
        let mut agents: Vec<Arc<Agent>> = ["r09", "r02", "r07", "r01", "r05", "r08", "r03", "r06", "r04"]
            .into_iter()
            .map(|id| agent(id, id, "running", same))
            .collect();
        let expected = vec!["r01", "r02", "r03", "r04", "r05", "r06", "r07", "r08"];
        let first = MenubarStatus::Ready(Snapshot { agents: agents.clone(), ..Snapshot::default() })
            .menu(now, false, None);
        agents.reverse();
        let reversed = MenubarStatus::Ready(Snapshot { agents, ..Snapshot::default() })
            .menu(now, false, None);
        fn titles(m: &MenuModel) -> Vec<&str> {
            m.running.iter().map(|r| r.title.as_str()).collect()
        }
        assert_eq!(titles(&first), expected);
        assert_eq!(titles(&reversed), expected);
        assert_eq!(first.more, 1);
    }

    #[test]
    fn controller_enforces_notification_rules_across_startup_errors_and_calm_toggle() {
        let mut ctrl = MenubarController::new(false);
        assert!(ctrl.notifications_enabled());

        // Startup backlog is silent.
        let initial = Snapshot {
            agents: vec![
                agent("a", "Already waiting", "waiting", None),
                agent("b", "Working", "running", None),
            ],
            ..Snapshot::default()
        };
        assert!(ctrl.apply_poll(Ok(initial.clone())).is_empty());

        // Transient DB read error marks Broken without clearing the waiting baseline.
        let err = SourceError {
            kind: "unreadable",
            path: PathBuf::from("/tmp/fake.sqlite"),
            detail: "database is locked".into(),
        };
        assert!(ctrl.apply_poll(Err(err)).is_empty());
        assert_eq!(ctrl.status.visual(), MenubarVisual::Broken);

        // Recovery with the same waiting thread does NOT re-notify `a`.
        assert!(ctrl.apply_poll(Ok(initial)).is_empty());

        // `b` starts waiting: notifies `b` only, with sanitized title.
        let b_waits = Snapshot {
            agents: vec![
                agent("a", "Already waiting", "waiting", None),
                agent("b", "\tShip\x07  fix\r\n", "waiting", None),
            ],
            ..Snapshot::default()
        };
        let notices = ctrl.apply_poll(Ok(b_waits.clone()));
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].thread_id, "b");
        assert_eq!(notices[0].thread_title, "Ship fix");

        // Toggle calm on: new waiting thread `c` is suppressed, yet tracked.
        assert!(!ctrl.toggle_notifications());
        let c_waits = Snapshot {
            agents: vec![
                agent("a", "Already waiting", "waiting", None),
                agent("b", "Ship fix", "waiting", None),
                agent("c", "Muted ask", "waiting", None),
            ],
            ..Snapshot::default()
        };
        assert!(ctrl.apply_poll(Ok(c_waits.clone())).is_empty());

        // Toggle notifications back on: `c` (already waiting) does NOT burst.
        assert!(ctrl.toggle_notifications());
        assert!(ctrl.apply_poll(Ok(c_waits)).is_empty());

        // New transition `d` fires immediately.
        let d_waits = Snapshot {
            agents: vec![agent("d", "Fresh ask", "waiting", None)],
            ..Snapshot::default()
        };
        let notices = ctrl.apply_poll(Ok(d_waits));
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].thread_title, "Fresh ask");
    }

    #[test]
    fn dashboard_binary_candidates_include_bundle_sibling_and_standard_paths() {
        let exe = Path::new("/Users/example/Downloads/loupe/Loupe.app/Contents/MacOS/loupe-menubar");
        let home = Path::new("/Users/example");
        let candidates = dashboard_binary_candidates(Some(exe), Some(home), None);
        assert!(candidates.contains(&Path::new("/Users/example/Downloads/loupe").join("loupe-term")));
        assert!(candidates.contains(&home.join(".local").join("bin").join("loupe")));
        assert!(candidates.contains(&PathBuf::from("/opt/homebrew/bin/loupe")));
    }

    #[test]
    fn shell_quoting_and_command_script_handle_spaces_and_single_quotes() {
        assert_eq!(shell_single_quote("/tmp/a'b c/db.sqlite"), "'/tmp/a'\\''b c/db.sqlite'");
        let script = dashboard_command_script(
            Path::new("/Applications/Loupe Folder/loupe-term"),
            Some(Path::new("/tmp/o'neil/statev2.sqlite")),
        );
        assert!(script.starts_with("#!/bin/sh\nrm -f \"$0\"\n"));
        assert!(script.contains(
            "exec '/Applications/Loupe Folder/loupe-term' --db '/tmp/o'\\''neil/statev2.sqlite'\n"
        ));
    }
}
