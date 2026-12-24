//! Pure tray state, card layout, tooltip formatting, icon selection, and CLI parsing
//! for `loupe-tray`. Shared across platforms so every non-Win32 invariant is tested on
//! Linux, macOS, and Windows.
pub mod icons;
#[cfg(windows)]
pub mod windows;

use crate::icons::TrayVisual;
use loupe_core::{
    integration,
    model::{self, Agent, Snapshot},
    product::{self, Environment},
    source::SourceError,
    status,
    terminal,
};
use std::{path::PathBuf, time::Duration};

/// Consistent label used everywhere in the tray for opening the interactive dashboard.
pub const OPEN_DASHBOARD_LABEL: &str = "Open the dashboard";
/// Menu item at the bottom of the card for exiting the tray watcher cleanly.
pub const QUIT_TRAY_LABEL: &str = "Quit Loupe tray";

const FAILED_WINDOW_MS: f64 = 10.0 * 60_000.0;
const MAX_CARD_AGENTS: usize = 8;

/// Usage text for `loupe-tray --help`.
pub const TRAY_BIN_USAGE: &str = "Usage: loupe-tray [--db PATH] [--interval SECONDS] [--calm]

  --db PATH         T3 statev2.sqlite (default: ${T3CODE_HOME:-~/.t3}/userdata/statev2.sqlite)
  --interval SECS   data refresh period, minimum 0.5 (default 2)
  --calm            turn off needs-you notifications
  --version         show the installed version
  --help            list the options
";

/// Parsed `loupe-tray` command.
#[derive(Clone, Debug, PartialEq)]
pub enum TrayCommand {
    Help,
    Version,
    Run(TrayConfig),
}

/// Configuration for a live tray session.
#[derive(Clone, Debug, PartialEq)]
pub struct TrayConfig {
    pub db_path: PathBuf,
    /// True when watching T3's default or `T3CODE_HOME` database (thread links allowed);
    /// false when launched with an explicit `--db PATH`.
    pub allow_open: bool,
    /// Explicit `--db` argument to forward when opening the dashboard from the tray.
    pub explicit_db: Option<PathBuf>,
    pub interval: Duration,
    /// When true, suppresses Windows "Needs you" balloon notifications.
    pub calm: bool,
}

/// Parse `loupe-tray` command-line arguments.
pub fn parse_args(args: &[String], env: &Environment) -> Result<TrayCommand, String> {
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
                return Err("loupe-tray watches T3's database: leave out --demo".into());
            }
            _ if arg.starts_with('-') && arg != "-" => {
                return Err(format!("Unknown option '{arg}'"));
            }
            _ => {}
        }
        i += 1;
    }

    if version {
        if args.len() != 1 {
            return Err("--version cannot be used with other options".into());
        }
        return Ok(TrayCommand::Version);
    }
    if help {
        return Ok(TrayCommand::Help);
    }

    let explicit = db.as_deref().is_some_and(|v| !v.is_empty());
    let db_path = if explicit {
        PathBuf::from(db.as_deref().unwrap())
    } else {
        product::default_database_for(env.t3code_home.as_deref(), env.home.as_deref())
    };
    let secs = product::parse_interval(interval_raw.as_deref());
    Ok(TrayCommand::Run(TrayConfig {
        db_path: db_path.clone(),
        allow_open: !explicit,
        explicit_db: explicit.then_some(db_path),
        interval: Duration::from_secs_f64(secs),
        calm,
    }))
}

/// Current state observed by the tray watcher.
#[derive(Clone, Debug)]
pub enum TrayStatus {
    /// Waiting for the first poll result.
    Starting,
    /// Last poll succeeded.
    Ready(Snapshot),
    /// Last poll could not see or read T3's database (plain-language reason).
    Broken(String),
}

impl TrayStatus {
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

    /// Icon state shown in the notification area.
    pub fn visual(&self) -> TrayVisual {
        match self {
            Self::Starting => TrayVisual::Idle,
            Self::Broken(_) => TrayVisual::Broken,
            Self::Ready(snap) => {
                let (waiting, running) = counts(snap);
                if waiting > 0 {
                    TrayVisual::NeedsYou(waiting)
                } else if running > 0 {
                    TrayVisual::Running(running)
                } else {
                    TrayVisual::Idle
                }
            }
        }
    }

    /// One-line hover summary matching the Omarchy bar widget (`BarWidget.qml` / `i18n/en.json`).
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

    /// Build the left-click card rows (needs-you first, then running, newest first, max 8).
    pub fn card(&self, now_ms: f64, allow_open: bool, local_env: Option<&str>) -> CardModel {
        match self {
            Self::Starting => CardModel {
                state: CardState::Starting,
                needs_you: Vec::new(),
                running: Vec::new(),
                total_waiting: 0,
                total_running: 0,
                more: 0,
                failed: 0,
            },
            Self::Broken(reason) => CardModel {
                state: CardState::Broken(reason.clone()),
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
                let show_waiting = total_waiting.min(MAX_CARD_AGENTS);
                let show_running = total_running.min(MAX_CARD_AGENTS - show_waiting);

                let to_row = |agent: &Agent, is_waiting: bool| CardRow {
                    label: format_row_label(agent, is_waiting),
                    link: if allow_open {
                        integration::agent_thread_link(agent, local_env)
                    } else {
                        None
                    },
                };

                let needs_you: Vec<CardRow> = waiting
                    .iter()
                    .take(show_waiting)
                    .map(|a| to_row(a, true))
                    .collect();
                let running: Vec<CardRow> = live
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
                    CardState::Idle
                } else {
                    CardState::Active
                };
                CardModel {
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

/// What the left-click card displays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardState {
    Starting,
    Idle,
    Active,
    Broken(String),
}

/// One agent entry in the left-click card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardRow {
    /// Formatted Win32 menu item text (`&` already escaped as `&&`).
    pub label: String,
    /// `t3code://threads/...` URL to open when clicked (`None` under `--db` or missing env id).
    pub link: Option<String>,
}

/// Complete view model for the left-click card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardModel {
    pub state: CardState,
    pub needs_you: Vec<CardRow>,
    pub running: Vec<CardRow>,
    pub total_waiting: usize,
    pub total_running: usize,
    pub more: usize,
    pub failed: usize,
}

impl CardModel {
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

/// Escape `&` as `&&` so Win32 menu rendering never treats ampersands as underline mnemonics.
pub fn escape_menu_text(text: &str) -> String {
    text.replace('&', "&&")
}

/// Format one agent row in the card: title on the left, model · activity · context% on the right.
pub fn format_row_label(agent: &Agent, waiting: bool) -> String {
    let cleaned: String = terminal::clean(&agent.title)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let title_raw = if cleaned.is_empty() {
        "Untitled".to_owned()
    } else {
        terminal::fit(&cleaned, 48)
    };
    let title = escape_menu_text(&title_raw);

    let mut meta = Vec::with_capacity(3);
    let short_model = terminal::short_model(&model::clean(&agent.model));
    if !short_model.is_empty() {
        meta.push(escape_menu_text(&short_model));
    }
    meta.push(activity_phrase(agent, waiting).to_owned());
    if let Some(pct) = context_percent(agent) {
        meta.push(format!("{pct}%"));
    }
    format!("{title}\t{}", meta.join(" · "))
}

/// Human-readable activity phrase matching `ui/AgentRow.qml` and `i18n/en.json`.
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
    fn parses_tray_cli_flags_and_rejects_demo_and_unknown() {
        let env = Environment {
            home: Some("/tmp/home".into()),
            ..Environment::default()
        };
        let s = |xs: &[&str]| xs.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();

        match parse_args(&s(&["--interval", "5", "--calm"]), &env).unwrap() {
            TrayCommand::Run(cfg) => {
                assert_eq!(cfg.interval, Duration::from_secs(5));
                assert!(cfg.calm);
                assert!(cfg.allow_open);
                assert!(cfg.explicit_db.is_none());
            }
            other => panic!("expected Run, got {other:?}"),
        }

        // Minimum interval is clamped to 0.5s like the dashboard.
        match parse_args(&s(&["--interval=0.1", "--db", "/tmp/custom.sqlite"]), &env).unwrap() {
            TrayCommand::Run(cfg) => {
                assert_eq!(cfg.interval, Duration::from_secs_f64(0.5));
                assert!(!cfg.calm);
                assert!(!cfg.allow_open);
                assert_eq!(cfg.explicit_db, Some(PathBuf::from("/tmp/custom.sqlite")));
            }
            other => panic!("expected Run, got {other:?}"),
        }

        assert_eq!(parse_args(&s(&["--help"]), &env), Ok(TrayCommand::Help));
        assert_eq!(parse_args(&s(&["--version"]), &env), Ok(TrayCommand::Version));
        assert!(parse_args(&s(&["--demo"]), &env).is_err());
        assert!(parse_args(&s(&["--bogus"]), &env).is_err());
    }

    #[test]
    fn visual_and_tooltip_match_bar_widget_states() {
        assert_eq!(TrayStatus::Starting.visual(), TrayVisual::Idle);
        assert_eq!(TrayStatus::Starting.tooltip(), "Loupe · starting");

        let broken = TrayStatus::Broken("No T3 database".into());
        assert_eq!(broken.visual(), TrayVisual::Broken);
        assert_eq!(broken.tooltip(), "Loupe can't read T3");

        let idle = TrayStatus::Ready(Snapshot::default());
        assert_eq!(idle.visual(), TrayVisual::Idle);
        assert_eq!(idle.tooltip(), "Loupe · no agents running");

        let running = TrayStatus::Ready(Snapshot {
            agents: vec![
                agent("a", "One", "running", None),
                agent("b", "Two", "queued", None),
            ],
            ..Snapshot::default()
        });
        assert_eq!(running.visual(), TrayVisual::Running(2));
        assert_eq!(running.tooltip(), "Loupe · 2 running");

        let one_waiting = TrayStatus::Ready(Snapshot {
            agents: vec![
                agent("a", "One", "waiting", None),
                agent("b", "Two", "running", None),
            ],
            ..Snapshot::default()
        });
        assert_eq!(one_waiting.visual(), TrayVisual::NeedsYou(1));
        assert_eq!(one_waiting.tooltip(), "Loupe · 1 needs you · 1 running");

        let two_waiting = TrayStatus::Ready(Snapshot {
            agents: vec![
                agent("a", "One", "waiting", None),
                agent("b", "Two", "waiting", None),
            ],
            ..Snapshot::default()
        });
        assert_eq!(two_waiting.visual(), TrayVisual::NeedsYou(2));
        assert_eq!(two_waiting.tooltip(), "Loupe · 2 need you");
    }

    #[test]
    fn card_lists_needs_you_first_then_running_capped_at_eight_with_footer() {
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

        let status = TrayStatus::Ready(Snapshot {
            agents,
            ..Snapshot::default()
        });
        let card = status.card(now, true, Some("env-1"));
        assert_eq!(card.state, CardState::Active);
        assert_eq!(card.needs_you.len(), 1);
        assert_eq!(card.running.len(), 7);
        assert_eq!(card.more, 2);
        assert_eq!(card.failed, 1);
        assert_eq!(
            card.needs_you[0].label,
            "Build && test\topus 5.5 · asking you · 54%"
        );
        assert_eq!(
            card.needs_you[0].link.as_deref(),
            Some("t3code://threads/env-1/w1")
        );
        // Newest running thread is first (r8 started at 12:08).
        assert!(card.running[0].label.starts_with("Task 8\t"));
        assert!(card.running[0].label.contains("running a command"));
        assert_eq!(
            card.footer().as_deref(),
            Some("+2 more in the dashboard · 1 failed tool call in 10 min")
        );

        // When launched with --db (allow_open = false), thread links are suppressed.
        let card_db = status.card(now, false, Some("env-1"));
        assert!(card_db.needs_you[0].link.is_none());
        assert!(card_db.running[0].link.is_none());
    }

    #[test]
    fn card_tie_breaks_equal_start_times_by_id_across_permutations() {
        let now = 1_794_484_800_000.0;
        let same = Some("2026-11-12T12:00:00Z");
        let mut agents: Vec<Arc<Agent>> = ["r09", "r02", "r07", "r01", "r05", "r08", "r03", "r06", "r04"]
            .into_iter()
            .map(|id| agent(id, id, "running", same))
            .collect();
        let expected = vec!["r01", "r02", "r03", "r04", "r05", "r06", "r07", "r08"];
        let first = TrayStatus::Ready(Snapshot { agents: agents.clone(), ..Snapshot::default() })
            .card(now, false, None);
        agents.reverse();
        let reversed = TrayStatus::Ready(Snapshot { agents, ..Snapshot::default() })
            .card(now, false, None);
        fn titles(c: &CardModel) -> Vec<&str> {
            c.running
                .iter()
                .map(|r| r.label.split('\t').next().unwrap())
                .collect()
        }
        assert_eq!(titles(&first), expected);
        assert_eq!(titles(&reversed), expected);
        assert_eq!(first.more, 1);
    }
}
