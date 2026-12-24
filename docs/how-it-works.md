# How it works, and what it touches

Loupe reads T3 Code's local database and draws what it finds. It never
writes to it, and it makes no network connections.

## What it reads and touches

- **T3 data:** it opens T3's `userdata/statev2.sqlite` read-only (`query_only`)
  and never creates, migrates or writes it. Query results contain dashboard
  metadata and counts and exclude authentication tables, prompts, message
  bodies, tool output, subagent results and reasoning text. The dashboard shows
  thread titles, tool names, file names and todo steps. For a command, it
  reads the first 240 characters of input and displays the first line locally,
  with terminal controls stripped. You can see it in the row’s current or last
  activity and in the selected agent’s details, including recent calls and
  failures. The status JSON’s `now` holds the activity category, such as
  `shell`. The plain `--once` list omits command excerpts. The developer
  option `--dump-snapshot` prints the dashboard’s data before display
  cleanup, including the bounded excerpt. Trace and Tools return only listed
  program names from a command line. Tools can also return its integer exit code. Recap counts and times
  calls. Ask counts and cached facts exclude command excerpts.
- **Open asks:** T3 records pending formal questions, secret cards and link
  cards. A question that accepts a later message can remain open while a run
  works. A separate estimate counts questions or requests directed to the
  person in assistant prose. A SQLite function inspects eligible messages
  inside the query and returns a number. The dashboard takes the most recent
  positive count since the person last wrote. Automated deliveries and repeated
  reminders do not add to the total. The estimate never changes thread state.
  The version 1 status JSON reports `openAsks` for recorded questions and
  cards and `estimatedAsks` for prose, on each returned agent and across the
  whole snapshot. The widget uses `waiting` for the number of agents that
  need you. Its list shows at most eight agents. Recap counts recorded asks
  that held up an agent during the period and measures the time spent waiting.
- **Storage on Linux and Windows:** the dashboard checks the space available on the
  managed worktree folder, each distinct device reached by a local worktree,
  and the effective temporary folder on every refresh. A memory-backed temp
  volume is identified as such. The Storage view measures allocated blocks
  from directory entries and file metadata. It includes nested `target` and
  `node_modules` directories in the worktree size and shows their subtotal.
  It attributes Claude scratch under the current user's temporary folder when
  the working directory identifies an owner. On a dedicated memory-backed temp
  volume, a complete scan also shows the remaining used space in Other. Hard links count once. Scans run
  in the background and results stay in memory. The scanner does not read file
  contents or remove anything. T3 Code owns its cleanup settings.
  Storage reads only the worktree cleanup keys of `userdata/settings.json`
  (`worktreeCleanup`, the `worktree*` fields of `storageCleanup`, each
  project's `worktreeCleanup` override, `sidebarAutoSettleAfterDays`,
  `sidebarAutoSettleOnMerge`, `worktreesDirectory` and
  `previousWorktreesDirectories`), with Telemetry Check's no-follow, FIFO and
  4 MiB defenses, skips every other key while parsing, and resolves them the
  way T3 does. It reads the file when Storage opens and on `r`, and again
  when the file's stat changes. When Storage opens or rescans, one
  `query_only` query reads, for thread rows that record a worktree (archived
  and deleted ones too), the creation, archive and delete times, `settledAt`,
  `settledOverride` and the latest run times. "They would cover" counts, once
  per folder, the WORKTREE column of worktrees inside T3's managed folders
  whose thread is idle and whose project follows the global settings, when
  the thread is settled, has been idle for a week or more, or was deleted,
  and no setting that is on already covers it. The settings panel's rows use
  the same groups. Every size says "up to": T3 also keeps worktrees with
  local changes, open terminals or switched branches, which Loupe does not
  check. Merged and unchanged are not estimated: T3 checks the pull request
  and asks git. Loupe never runs git and never
  changes the settings. The demo uses example folder sizes. An explicit
  `--db` skips filesystem measurements. On Windows it reads the same facts
  through file handles opened for attributes only, never follows symbolic links
  or junctions, never opens a OneDrive placeholder (so nothing downloads), looks
  for Claude scratch in `%TEMP%\claude`, and treats a RAM disk as memory-backed
  temporary space. macOS has no disk measurements yet.
- **Reading everything, on several connections:** `--once`, `--status` and
  the dashboard's initial read scan every table they use once. That read runs on
  up to three read-only connections at the same time. Before any of them
  reads, it asks SQLite (`PRAGMA data_version`) whether a write landed while
  they were starting, so all of them see the same moment, and it checks that
  the database files are still the ones it opened. If it can't be sure, or
  anything fails, it reads on one connection instead.
  `LOUPE_FULL_READ_THREADS=1` always reads on one connection.
- **Order and limits:** T3 records every tool call, thought and message as an
  item. What each agent is doing, and its tool counts, come from the 3,000 most
  recently updated items of the agents' latest runs, or of their threads if
  they have no run, using T3's conversation ordinal to break equal timestamps
  first. Lanes, calls per minute and failed calls come from the 8,000 most
  recently updated items of the last three hours. An agent's plan is the most
  recently updated todo list with steps in its latest run. Equal timestamps in
  those queries resolve consistently. Visible lists follow product order rather
  than storage order: the ACTIVE tile draws running agents from oldest started
  to newest (then by id), and `--status`, the bar widget, the macOS menu bar
  and the Windows tray list agents waiting on you first, then running ones,
  newest started first (then by id), capped at eight.
- **Staying current without rereading everything:** by default, every two seconds it asks
  SQLite whether T3 has written anything. If it has, it reads the new entries
  in T3's event log to learn which threads changed, and rereads only those. From
  the log it takes each entry's sequence number, the id of the thread or
  project it names, and its kind and version, plus T3's own note of how far
  its tables have caught up with the log. It also counts T3's migration rows
  to detect changes that can happen outside the event log. It never reads
  what an event contains. Whenever it can't be sure that shortcut gives the
  same answer as reading everything, it reads everything.
- **If you'd rather it didn't read the event log:** start it with
  `LOUPE_SYNC_READ=1` in its environment. It then rereads the tables it
  uses directly, the way the Node.js version did. That
  costs more CPU on a large database and changes nothing you see.
- **Insights** uses the same read-only report data as `--recap --json` and
  `--tools --json`. Opening a report starts a background read. Scrolling and
  resizing reuse the result in memory. Returning to Live ends the visit, and
  reopening reads a fresh report. The persistent report cache described below
  remains opt-in.
- **Recap:** `--recap` reads the same database read-only, with parallel
  item reads when there are enough runs. For runs open during the selected
  week or month it reads when each was asked for, started and finished, how
  it ended, its provider
  and model, and whether it continues an earlier run. For those runs' items it
  reads when each tool call started and ended and whether it failed, who sent
  the message that started the run and from where, a failure's class and code,
  compactions, and each checkpoint's count of files and of lines added and
  removed. It also reads when a person was asked something and when they
  answered, which thread was waiting, and whether an unanswered ask is still
  open; each handoff's model, end state and times; each turn's token
  counts and how full its context was; and each linked pull request's state
  and the times it was linked, merged or closed. A pull request's host,
  repository and number are read only to count one linked on two threads
  once, and are never shown. It never reads a prompt, a reply, a result, a
  failure message, a title, a file path or a command line. The opt-in report
  cache can keep derived facts for finished runs.
- **Tools:** `--tools` normally uses up to four parallel workers with
  read-only connections. A report can combine snapshots taken at different
  moments while T3 is writing. For the runs open
  during the week or month asked for it reads each one's id, its thread and
  its provider. For those runs' tool calls, and for the calls on the threads
  of providers' own subagents, it reads the call's kind, whether it failed,
  when it started and ended, a named tool's name when it looks like a name
  (letters, digits and a few marks, at most 80 characters), a command's exit
  code when it is an integer, and the names of the listed programs a command
  runs. A function inside the query passes over each call record once and
  returns only those fields. It also reads when each thread was created, to
  say how many days have records. The program names are the part to look at.
  For a command line, the function returns only names from a fixed list of
  75 programs, or nothing. Tools never returns, stores, prints or logs the
  command line. Its SQL functions can parse item records and command input
  internally. Their results contain only the fields above.
- **Report cache:** With `LOUPE_CACHE=1`, Recap and Tools can reuse
  facts for finished runs from
  `insights.sqlite3` in `${XDG_CACHE_HOME:-$HOME/.cache}/loupe/` (an
  install made with `--name NAME` uses `NAME` for the folder when started
  through its own command). The cache stores derived facts such as timings,
  counts and program-list indices, plus hashed lookup keys and structural
  data used to verify entries. Raw thread and run IDs, tool names, command
  lines and message bodies stay out of the cache. Cache reuse requires
  Linux with the source on a supported local filesystem (ext, Btrfs, XFS
  or tmpfs), or Windows with the source on a local NTFS or ReFS volume.
  Otherwise the reports read directly from T3. On Windows the store is
  `%LOCALAPPDATA%\loupe\cache\insights.sqlite3`, created readable by your
  account only.
  The default is off. `LOUPE_NO_CACHE=1` takes precedence, even when
  the cache is enabled. Demo reports use no cache. `LOUPE_CACHE_STATS=1`
  prints hit and write counts or a cache-unused diagnostic on standard error.
  [Uninstalling](install.md#remove) explains when the installer can remove the file.
- **Trace:** `w` and `--trace` read one task the same way, read-only, and store
  nothing. For the thread's runs: when each was asked for, started and ended,
  how it ended, its provider and model, its place in the queue, and whether it
  carries on earlier work. For their items: each tool call's, ask's, reasoning
  item's and reply's start and end and status; a tool's name; a failure's
  class; and for a command, only which programs from a fixed list it runs. The
  command line is handed to a function inside the query that can only return
  names from that list, so no Trace query returns the command itself. For each
  delegate: its model, title, times, how it ended and whether it has a thread
  here. The header uses the thread's title. While Trace is open it checks the
  task on its own connection at the dashboard's refresh interval. It usually
  reuses unchanged items and skips rereading a finished task while the
  database's change counter stays the same.
- **Telemetry Check:** `e` and `--telemetry-check` inspect local configuration
  files only, make no network connections, and change nothing. On Windows it
  reads the same T3 files, T3's managed policy file
  (`C:\Program Files\T3Code\policy.json`) and policy registry key
  (`HKLM\SOFTWARE\Policies\T3Tools\T3Code`, read-only), and the hosts file;
  the Linux desktop and shell files below don't apply there. On Linux and
  macOS it reads T3's `userdata/server-runtime.json` (PID, start time, server
  version, launch mode, loaded policy metadata), `userdata/settings.json`
  (`agentFeedback`, `enableProviderUpdateChecks`, `shareUsageData`),
  `service.env`, the OS managed policy file (`/etc/t3code/policy.json` on Linux
  or `/Library/Application Support/T3Code/policy.json` on macOS), `/etc/hosts`,
  and `/etc/nsswitch.conf` (Linux), plus allowlisted telemetry environment
  variables from the current process (`T3CODE_TELEMETRY_ENABLED`,
  `T3CODE_OTEL_SDK_DISABLED`, `OTEL_SDK_DISABLED`, `T3CODE_POSTHOG_HOST`,
  `OTEL_*_EXPORTER`, `OTEL_EXPORTER_OTLP_*PROTOCOL`,
  `OTEL_EXPORTER_OTLP_*ENDPOINT` and `T3CODE_OTLP_*_URL` with
  userinfo/path/query stripped). It also scans desktop launcher env files
  (`~/.config/hypr/hyprland.lua`, `~/.config/uwsm/env`,
  `~/.config/environment.d/*.conf`, `/etc/environment`) and shell rc files
  (`~/.bashrc`, `~/.zshrc`, `~/.profile`) for those same allowlisted keys,
  strictly read-only with `O_NOFOLLOW`, never exposing unrelated filenames or
  values. It calls `symlink_metadata()` only on
  `userdata/anonymous-id` (and on macOS `/Library/Managed Preferences/com.t3tools.t3code.plist`)
  to check existence and modification date without opening them, and checks PID liveness/ancestry with
  `kill(pid, 0)` and `/proc/<pid>/stat` on Linux, or the process list on
  Windows. It never opens
  `userdata/secrets/`, `~/.codex/auth.json`, `~/.claude.json`,
  `/proc/*/environ`, `/proc/*/cmdline`, `OTEL_EXPORTER_OTLP_HEADERS`, or
  `statev2.sqlite`. In the live dashboard a background watcher polls file
  metadata and PID liveness cheaply and re-evaluates only when an input changes
  or you press `r`.
- **Following T3:** under Hyprland it listens on Hyprland's event socket for
  the T3 Code window's title, which T3 sets to `project / thread`. It queries
  the window list when connecting and keeps only T3 windows' titles. On
  Windows it follows the same title through the desktop's window events, and
  reads no other program's window titles.
- **Opening and handing off to T3 Code:** `Enter` passes a `t3code://threads/…`
  link to `xdg-open` on Linux, `open` on macOS or the shell's URL handler on
  Windows (disabled when viewing an
  explicit `--db`). Local links use the environment ID T3 keeps beside the
  database; remote links use the recorded destination. Pressing `f` in
  Telemetry, Storage, Trace or Insights (Tools and Recap) opens an exact
  payload preview (`p` to toggle, `j`/`k` to scroll) displaying clean project
  and model names (without raw IDs or CLI flags), a project picker (`←`/`→`,
  including T3's `"No project"` scratch workspace read-only from
  `projection_projects` — the default for machine-wide Telemetry and Insights
  handoffs), and a model picker (`↑`/`↓`) showing provider and provenance, and
  invokes `t3 thread start` only after confirmation (two-step confirmation for
  Storage and Telemetry). All variable metadata is serialized inside a bounded,
  explicitly labeled untrusted JSON block built strictly from non-secret
  findings, timings, program names or paths already shown on screen (never
  secrets, auth files, message bodies or command arguments). When a project has
  no default model set in T3, Loupe inherits that project's most recent local
  `(providerInstanceId, model)` read-only, or requires you to pick a model
  explicitly if the project has no local runs yet.
  Pressing `M` on a local thread in Live shows contextual nudge presets and a
  single-line reply box and, after you confirm with `Enter`, invokes
  `t3 thread send` (which queues safely on busy threads without interrupting).
  Both resolve `t3` only from trusted `PATH` directories, suppress desktop
  auto-open over SSH (including X11 forwarding), never run in `--demo` or with
  an explicit `--db`, and leave Loupe's database reader strictly read-only.
- **Usage limits and tokens today:** read from Omarchy's agent usage records in
  `~/.local/state/omarchy/agents/usage/`, if they exist. Without them, tokens
  today are summed from the token counts T3 records on each finished turn, the
  same fields Recap reads.
- **Themes:** it reads the theme it's told to use, once a second so edits
  show: its own files in `~/.config/loupe/themes/`, and on Omarchy the live
  theme in `~/.local/state/omarchy/current/theme/` (`colors.toml`,
  `loupe.toml` and `theme.name` beside it) and installed theme folders. The
  theme picker saves its choice to the `theme` line in
  `~/.config/loupe/config.toml` when you press `c`. With a dark and light pair away from
  Omarchy it asks the terminal for its background color and for color scheme
  reports, and switches those reports off when it quits.
- **Network:** none. The bar widget runs one `loupe --status --watch`
  process that checks the database and WAL file sizes and modification times
  every two seconds. It rereads after a change and at least every 30 seconds (so the failed-call
  count ages out) and prints only when the status changes. If that process
  can't start or stops, the widget tries again every 15 seconds. When an agent
  starts waiting on you (and `notify` is enabled), the widget sends a local
  normal-urgency desktop notification over `org.freedesktop.Notifications`
  carrying only `"Needs you"` and the sanitized thread title (never prompts or
  message text), so Do Not Disturb applies.
- **The window on Windows:** `install.ps1`'s launcher opens the dashboard in
  Windows Terminal (a second launch reuses the same named window), or in a new
  console window when Windows Terminal isn't installed.
- **The system tray on Windows:** `loupe --tray` starts `loupe-tray.exe`
  detached (a Windows GUI-subsystem program with no console window). It uses the
  same read-only `status_only` SQLite projection as `--status`, never opens
  authentication tables, and never reads prompts, message bodies, tool output or
  reasoning text. Notifications carry only the title `Needs you` and the cleaned
  thread title, respect Windows Focus Assist (`NIIF_RESPECT_QUIET_TIME`), and
  are turned off by `--calm`. A per-session named mutex (`Local\LoupeTray`)
  ensures only one tray watcher runs at a time, and a hidden top-level message
  window listens for Explorer's `TaskbarCreated` broadcast to restore the icon
  if Explorer restarts.
- **The menu bar item on macOS:** `Loupe.app` (bundle identifier
  `org.loupe.menubar`, `LSUIElement = true`, also launchable via
  `loupe --menubar`) is a separate menu bar binary (`loupe-menubar`) that links
  only Apple's Cocoa/AppKit and UserNotifications frameworks alongside
  `/usr/lib`, leaving `loupe-term` linked solely against `/usr/lib/*.dylib`. It
  uses the same read-only `status_only` SQLite projection as `--status`, never
  opens authentication tables, and never reads prompts, message bodies, tool
  output or reasoning text. Notifications go through `UNUserNotificationCenter`
  with only the title `Needs you` and the sanitized thread title, respect macOS
  Focus / Do Not Disturb, and can be turned off with `--calm` or the menu
  toggle. A per-user exclusive `flock` ensures only one menu bar watcher runs at
  a time.
- **The window:** The Linux installer's launcher handles `--window` and
  opens the dashboard with the app ID `TUI.loupe` by default. With
  `hyprctl` and `jq` under Hyprland, it can focus a matching window first.
  Omarchy treats `TUI.*` windows as terminal apps (Super+C
  copies instead of sending Ctrl+C, terminal opacity) and still tiles them; you
  can match the id in your own window rules.

## Limits worth knowing

Only agents in your local T3 database show up;
delegates on linked machines show the status recorded here. Cross-machine
children nest under their actual parents using both the machine and thread
IDs, including chains that return to this machine. When a parent's state is
absent locally, its row says **UNKNOWN** and identifies it as a parent reference.
Nesting does not change settlement values or infer a remote parent's settlement.
Context figures are
whatever the provider reports, sometimes only between turns. Stall thresholds
are judgment calls: a model can think for a while, and builds take minutes, so
read `◌` as "take a look", not "broken".

## Requirements and compatibility

- Linux, on x86-64 or ARM. Each Linux archive lists its required glibc version in
  `BUILD-INFO`. SQLite is compiled in. The Windows preview needs Windows 10
  or 11, on x86-64 or ARM. The macOS preview needs
  macOS 11 or later, on Apple silicon or Intel. Building it yourself needs a
  Rust toolchain (developed with Rust 1.99, released with 1.100).
- T3 Code's desktop app with its v2 local database. This is an unofficial
  adapter to internal storage: a T3 update can change the tables or the window
  title format. Built against T3 Code Nightly, November 2026.
- A terminal with full color or 256 colors. It has been checked against the
  original, pixel for pixel, in foot, kitty, Alacritty, Ghostty, WezTerm and a
  VTE terminal, and inside tmux. On Windows, frames drawn through the console
  (ConPTY, which Windows Terminal uses) match Linux cell for cell in the tests.
  Other terminals and real SSH sessions should work and haven't been tried yet.
- Times follow your system time zone. On Windows, `TZ` set to a tz database
  name (such as `Europe/Berlin`) takes precedence, as it does on Linux; POSIX
  rule strings like `CET-1CEST` aren't read there.
- Optional: Omarchy for the bar widget, its usage records and the live theme
  (the built-in themes work anywhere);
  Hyprland to follow the open T3 thread and to focus an open dashboard; foot,
  `xdg-terminal-exec` or `$TERMINAL` for `--window`.
- Tested on one Omarchy laptop (Hyprland 0.56). Other setups are untested so
  far, and reports are welcome.
