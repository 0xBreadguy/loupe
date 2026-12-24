<p align="center">
  <img src="loupe.svg" width="80" height="80" alt="Loupe icon">
</p>

<h1 align="center">Loupe</h1>

<p align="center"><strong>See which of your T3 Code agents needs you, then jump straight to its thread.</strong></p>

<p align="center">
  <a href="https://github.com/0xBreadguy/loupe/actions/workflows/test.yml"><img src="https://img.shields.io/github/actions/workflow/status/0xBreadguy/loupe/test.yml?branch=main&style=flat-square&label=tests&labelColor=1f1f28" alt="Tests"></a>
  <a href="https://github.com/0xBreadguy/loupe/releases/latest"><img src="https://img.shields.io/github/v/release/0xBreadguy/loupe?style=flat-square&label=release&color=94743c&labelColor=1f1f28" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-6a9589?style=flat-square&labelColor=1f1f28" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="#how-it-works">How it works</a> · <a href="#install">Install</a> · <a href="#where-it-runs">Where it runs</a> · <a href="#docs">Docs</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/hero-dark.webp">
    <source media="(prefers-color-scheme: light)" srcset="docs/hero-light.webp">
    <img src="docs/hero-dark.webp" alt="Loupe terminal dashboard on demo data showing 10 active T3 Code agents, 1 waiting on you, context meters, and activity lanes">
  </picture>
</p>

<p align="center"><sub>Kanagawa (dark) and Paper (light) themes on made-up demo data (<a href="docs/dashboard.png">full flat capture</a>). The LIMITS band appears when Omarchy usage records are present.</sub></p>

Loupe is a live terminal dashboard for [T3 Code](https://t3.codes) agents and subagents. It shows who is running, who is waiting on you, who has gone quiet, and how full each context window is. Press `n` to jump to the next waiting agent and `Enter` to open its thread in T3 Code. On [Omarchy](https://omarchy.org) (Linux), macOS, and Windows it also runs an ambient desktop watcher.

> Unofficial, and not affiliated with T3 Code or Omarchy. Loupe reads T3 Code's local database on the same machine, so an upstream T3 update can change what it reads.

## How it works

**Spot who needs you.** One hot color marks what needs attention: agents waiting on you, failed calls, and meters past 90%. Press `n` to jump straight to the waiting thread, `Enter` to open it in T3 Code, or `M` on a local thread to send a nudge or quick reply after confirmation. Quiet runs and slow tool calls get flagged before they burn time.

**Watch the live board.** Your locally recorded agents and subagents stay in one tree with status, context fill, run time, current tool, and recent failures (with exit codes when available). Older subagents fold into one row so long sessions stay scannable. Switch scopes with `a` between T3's sidebar, all unarchived threads, or active runs only. On Hyprland and Windows, Loupe follows the thread you have open in T3.

**Trace a task or review the week.** Press `w` on any agent to inspect its task on a shared timeline, separating model time, tool calls, delegates, and waits on you. Press `i` for a weekly or monthly **Recap**, then `Tab` for **Tools** to see which programs took the most time or failed most often.

![Task Trace showing a 27-minute run split across model time, tool calls, a delegate, and time waiting on you, on demo data](docs/trace.png)

**Check storage and telemetry, then hand off fixes.** Press `s` on Linux or Windows to see worktree and build-folder disk use by project alongside T3's automatic cleanup settings. Press `e` (or run `loupe --telemetry-check`) to check what T3 Code is configured to send and whether your opt-outs look like they are taking effect, with suggested fixes from local configuration only. Press `f` from Telemetry, Storage, Trace, or Insights to preview and confirm a handoff to T3 Code's own CLI (disabled with `--demo` or `--db`).

<table>
  <tr>
    <td width="66%" valign="top">
      <img src="docs/insights-recap.png" alt="Insights Recap showing a week of agent hours, models, handoffs, and output on demo data">
    </td>
    <td width="34%" valign="top">
      <img src="docs/widget-card.webp" alt="Omarchy bar widget indicator and popup card listing waiting and running agents on demo data">
    </td>
  </tr>
  <tr>
    <td><sub><strong>Insights Recap</strong> (<code>i</code>): weekly agent hours and model breakdown on demo data.</sub></td>
    <td><sub><strong>Omarchy bar card</strong>: live counts in the bar, up to eight agents on click (demo data).</sub></td>
  </tr>
</table>

- **Ambient watchers & notifications:** Use the bar widget on Omarchy, `Loupe.app` (`loupe --menubar`) on macOS, or the system tray watcher (`loupe --tray`) on Windows. Native "Needs you" notifications respect Focus and Do Not Disturb (`--calm` turns them off on macOS and Windows; Omarchy's widget has its own `notify` setting).
- **27 built-in themes:** 23 Omarchy themes plus Dracula and three Loupe originals. Loupe follows your live Omarchy theme or your terminal's light and dark mode where supported, and `c` steps through them live.
- **Built for scripts and agents too:** Run `loupe --status` for one line of JSON about right now (add `--demo` to try it on made-up data), or pass `--json` to `--recap`, `--tools`, `--trace`, and `--telemetry-check`.

See [docs/features.md](docs/features.md) for Tools, Storage, Telemetry Check captures, and the full walkthrough.

## Read-only by design

Loupe is built from one Rust core (`loupe-core`) with thin presenters for the terminal and desktop watchers. It checks T3 Code's local SQLite database read-only every two seconds by default, rereading only what changed when possible (falling back to a full read when needed). Loupe never opens auth files, never returns prompts or message text (a SQLite helper counts likely questions in eligible agent replies and returns only a number), and makes no network connections of its own. When you explicitly confirm a handoff (`f`) or local reply (`M`), Loupe hands the request to T3 Code's own command-line tool. See [docs/how-it-works.md](docs/how-it-works.md) for the exact files and fields it reads.

## Install

### Let your agent set it up

Paste this into T3 Code or any coding agent on the machine where you want Loupe:

```text
Install Loupe for me from https://github.com/0xBreadguy/loupe for my user only.
Read AGENTS.md first and follow "Installing it for someone" for my platform.
Verify the release archive against SHA256SUMS and stop if the checksum fails.
Do not use sudo, do not open T3 Code's database yourself, and do not change my
shell config or startup settings. If I'm on Omarchy, ask whether I want
the bar widget too. When you finish, run the demo checks and tell me what you
installed and where.
```

### Linux (supported)

Download the verified release archive for x86-64 or ARM64:

```sh
v=1.10.0 t=$(uname -m)-unknown-linux-gnu
curl -fLO "https://github.com/0xBreadguy/loupe/releases/download/v$v/loupe-$v-$t.tar.gz" &&
  curl -fLO "https://github.com/0xBreadguy/loupe/releases/download/v$v/SHA256SUMS" &&
  sha256sum -c --ignore-missing SHA256SUMS &&
  tar -xzf "loupe-$v-$t.tar.gz"
```

Compare `loupe-$v-$t/BUILD-INFO` against `ldd --version`; if your glibc is older, [build from source](docs/install.md#linux-from-source). Otherwise install for your user:

```sh
cd "loupe-$v-$t" && ./install.sh --binary ./loupe-term
```

Try it on made-up data first with `loupe --demo` (or `loupe --telemetry-check --demo`), then run `loupe` for your live agents.

### Omarchy bar widget

```sh
omarchy plugin add https://github.com/0xBreadguy/loupe --enable
```

The widget calls `loupe`, so install the dashboard above first (or build it from `~/.config/omarchy/plugins/0xbreadguy.loupe/install.sh` if you have `cargo`). The dashboard installer writes only to your user directories and leaves your shell config and window rules alone.

<details>
<summary><strong>macOS (preview):</strong> terminal dashboard and <code>Loupe.app</code> menu bar watcher</summary>

```sh
v=1.10.0 f=loupe-$v-universal-apple-darwin
curl -fLO "https://github.com/0xBreadguy/loupe/releases/download/v$v/$f.tar.gz" &&
  curl -fLO "https://github.com/0xBreadguy/loupe/releases/download/v$v/SHA256SUMS" &&
  shasum -a 256 -c --ignore-missing SHA256SUMS &&
  tar -xzf "$f.tar.gz" &&
  "$f/loupe-term" --demo
```

Drop `--demo` for your live agents, or open `"$f/Loupe.app"` (or run `"$f/loupe-term" --menubar`) for the menu bar watcher. Copy steps and macOS preview caveats live in [docs/install.md](docs/install.md#macos-preview).

</details>

<details>
<summary><strong>Windows (preview):</strong> terminal dashboard and system tray watcher</summary>

Download the release zip (`x86_64-pc-windows-msvc` or `aarch64-pc-windows-msvc`) and `SHA256SUMS`, verify the hash, and run `install.ps1` from the unpacked folder. Full PowerShell steps live in [docs/install.md](docs/install.md#windows-preview).

</details>

Source builds, updates, and uninstall steps for every platform live in [docs/install.md](docs/install.md).

## Where it runs

| Platform | Status | Included |
| --- | --- | --- |
| **Linux** (x86-64, ARM64) | Supported | Terminal dashboard, Storage, optional Omarchy bar widget |
| **macOS 11+** (Apple silicon, Intel) | Preview | Terminal dashboard and `Loupe.app` menu bar watcher (no installer yet) |
| **Windows 10/11** (x86-64, ARM64) | Preview | Terminal dashboard, Storage, system tray watcher, PowerShell installer (tested on GitHub's Windows runners; desktop testing still needed) |

Requires T3 Code's desktop app on the same machine and any 256-color or truecolor terminal.

## Docs

- **Using Loupe:** [Features in detail](docs/features.md) · [Keys and options](docs/usage.md) · [Themes](docs/themes.md)
- **Installing & maintaining:** [Install guide](docs/install.md)
- **Privacy & automation:** [How it works and what it touches](docs/how-it-works.md) · [Using Loupe from an agent or script](docs/agents.md)
- **Project:** [Product vision](docs/vision.md) · [Contributing](CONTRIBUTING.md) · [Agent instructions](AGENTS.md)

## License

[MIT](LICENSE)

*loupe (n.): a small magnifying glass used by jewelers and watchmakers to inspect fine moving parts.*
