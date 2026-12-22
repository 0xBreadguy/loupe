# Loupe: notes for coding agents

Loupe is a terminal dashboard for T3 Code agents, and an Omarchy bar widget that shows their status. The dashboard is one Rust program, `loupe-term`, installed as the command `loupe`. It reads T3 Code's local SQLite database read-only and never writes to it.

This file covers four jobs: installing it for someone, using its output to answer questions, working on the code, and reviewing a pull request. [docs/vision.md](docs/vision.md) defines the product vision and invariants, [CONTRIBUTING.md](CONTRIBUTING.md) has the detail for contributing and reviewing, [docs/agents.md](docs/agents.md) covers reading Loupe's output, [README.md](README.md) describes the product, and [docs/](docs/) has the full install guide, the keys and options, and what the program reads.

## Installing it for someone

T3 Code's desktop app must be on the same machine, because the dashboard reads its database. It runs on Linux. Windows 10 and 11 have a preview with an installer (below): say that it is a preview, tested on GitHub's Windows runners but not yet on a Windows desktop. For macOS there is a preview build with the terminal dashboard (`loupe-term`) and menu bar app (`Loupe.app`) and no installer: follow [docs/install.md](docs/install.md#macos-preview) (download, unpack, run `./loupe-term --demo`, open `Loupe.app` or copy them into place only if the person wants to keep them), and say that it is a preview.

**With a release archive.** No toolchain is needed. The [releases page](https://github.com/0xBreadguy/loupe/releases/latest) has one archive for x86-64 and one for ARM, and a `SHA256SUMS` file listing all release archives. Check the page for the newest version and use its number for `v`.

```sh
v=1.10.0 t=$(uname -m)-unknown-linux-gnu
curl -fLO "https://github.com/0xBreadguy/loupe/releases/download/v$v/loupe-$v-$t.tar.gz" &&
  curl -fLO "https://github.com/0xBreadguy/loupe/releases/download/v$v/SHA256SUMS" &&
  sha256sum -c --ignore-missing SHA256SUMS &&
  tar -xzf "loupe-$v-$t.tar.gz"
```

Stop if the checksum does not match. Compare the highest glibc symbol version in `loupe-$v-$t/BUILD-INFO` with the installed version shown by `ldd --version`. If the installed glibc is older, build from source; otherwise run `cd "loupe-$v-$t" && ./install.sh --binary ./loupe-term`.

**From source.** This needs a Rust toolchain with `cargo`. Check for one before starting, and ask before installing one.

```sh
git clone https://github.com/0xBreadguy/loupe
./loupe/install.sh
```

**On Windows.** Use PowerShell. Pick the architecture (`x86_64-pc-windows-msvc`, or `aarch64-pc-windows-msvc` on ARM), download the zip and `SHA256SUMS`, and compare `Get-FileHash` with the matching line before unpacking. Then run the installer from the unpacked folder:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 --binary .\loupe-term.exe
```

From source, clone and run the same `install.ps1` without `--binary`; this needs `cargo` and the Microsoft C++ build tools. The installer writes `loupe-term.exe`, `loupe-tray.exe` and `icons\` under `%LOCALAPPDATA%\Programs\loupe\`, the command `%LOCALAPPDATA%\Programs\bin\loupe.cmd`, and a Start-menu shortcut. It does not change the user PATH unless the person explicitly passed `--add-path`, and adds no login autostart unless `--tray-at-login` is passed; if the bin folder is not on PATH, tell the person the printed command rather than editing their environment unasked. `--name NAME` installs beside another copy, and `--uninstall` removes everything that name wrote (including any Startup shortcut). Do not run the installer as administrator, and do not open T3 Code's database yourself.

**On Omarchy, with the bar widget.**

```sh
omarchy plugin add https://github.com/0xBreadguy/loupe --enable
~/.config/omarchy/plugins/0xbreadguy.loupe/install.sh
```

On Linux the installer writes, all for the current user: the program in `~/.local/share/loupe/`, the command `~/.local/bin/loupe`, and a launcher entry; the Windows paths are the `%LOCALAPPDATA%` ones above. It adds no autostart, keybinding or window rule, and needs no root or administrator rights. `--name NAME` installs under another name beside an existing install. `--uninstall` removes what an install wrote and nothing else.

Check the result without touching anyone's data:

```sh
loupe --version              # the installed release
loupe --status --demo        # one line of JSON
loupe --once --demo          # the list, printed once
```

Then `loupe` opens the dashboard on the real data, and `loupe --window` opens it in its own terminal window.

Things not to do while installing:

- Do not run the installer with `sudo`. It installs for one user.
- Do not open, copy or edit T3 Code's database. If the dashboard says it cannot read it, report what it says.
- Do not add autostart entries, keybindings or shell configuration the person did not ask for. If `~/.local/bin` is not on `PATH`, the installer says so; tell the person rather than editing their shell files unasked.
- If an older Node.js install of Loupe is present, run the installer the same way. It upgrades that install in place.

## Using its output to answer questions

When someone asks what their agents are doing, what is waiting on them, why a task was slow or which commands keep failing, run Loupe and read what it prints. [docs/agents.md](docs/agents.md) says which command answers which question, what each field means, the exit codes, and what the numbers can't tell you.

- `loupe --status` is one line of JSON about now. `--recap`, `--tools`, `--trace` and `--telemetry-check` take `--json`.
- Try a command with `--demo` first, and never report demo output as the person's.
- Let Loupe read the database. Do not open it yourself.
- The output names threads and models. Keep it out of public issues and outside services unless the person says otherwise.

## Working on the code

```text
crates/core/    the product without a screen: model, read-only T3 reader, demo, status line,
                command line, waiting-transition notifications, and the dashboard composed into a grid of cells
crates/term/    the terminal presenter; this is the installed program
crates/tray/    the Windows system tray front end (`loupe-tray.exe`) and its icon set
crates/menubar/ the macOS menu bar front end (`Loupe.app` / `loupe-menubar`) and its `.icns` icon
themes/         the built-in color themes, compiled in (crates/core/src/theme.rs reads them)
oracle/         the original TypeScript app, kept as the reference. Do not edit it to make
                a check pass
checks/         the comparisons against the reference, benchmarks and fixtures
install.sh      the installer
```

```sh
cargo build --release --locked
cargo run --release -p loupe-term -- --demo
cargo test --release --locked -p loupe-core
checks/scripts/ci.sh             # everything CI runs; about 25 minutes; needs Node.js 26.4+, tmux
checks/scripts/ci.sh --list      # its checks by group; --group NAME runs one group
```

The rules, in the order they matter:

1. **Never open a real T3 Code database** in a test, check, benchmark or experiment. Use `--demo` or a database the check built with `--db`, and set `T3CODE_HOME` to a new empty folder too. Nothing under `~/.t3` is yours to read.
2. **Never run `install.sh` against the real account to try it.** Use `checks/scripts/install-parity.mjs`, or `env -i HOME=/scratch/folder PATH=/usr/bin:/bin ./install.sh ...`. A stand-in `HOME` is not isolation when the session exports `XDG_DATA_HOME` or `XDG_CACHE_HOME`.
3. **Never open a window or a terminal emulator on the real desktop.** `checks/scripts/window-parity.sh` runs them in an isolated desktop.
4. **Follow [docs/vision.md](docs/vision.md), and match `oracle/` for the behavior it covers.** Never edit `oracle/` just to make a check pass. Never add query-plan emulation to mimic SQLite's unspecified row order—if a reference query is underspecified, give it a complete order on both sides and regenerate the affected fixture. A deliberate change to shared behavior is stated in the pull request and covered by a check.
5. **Read the source for a rule; do not infer it.** Terminal behavior comes from OpenTUI 0.8.3. Find the rule in its source and cite the file in your comment.
6. **Keep the reader read-only.** Follow the field list in [CONTRIBUTING.md](CONTRIBUTING.md) and explain each new read in the pull request. Never read authentication tables or return prompts, message text, tool output, subagent results or reasoning text. Only the ask-count function may inspect eligible assistant prose, and it returns a number. The live dashboard may display up to 240 characters of command input locally in row activity and details, with terminal controls stripped. For tool calls, Trace and Tools may return tool names and allowlisted program names, and Tools may return integer command exit codes. Recap uses counts and timings for commands. Storage measures directory entries and file metadata, reads only the worktree cleanup keys of T3's `settings.json` and never writes it, and reads thread worktree paths with their creation, archive, delete, settle and run times. Telemetry Check reads local configuration files and allowlisted env vars only, never opens secrets, auth files or `/proc/*/environ`, and never sends data or writes files.
7. **Stop only processes you started**, by process id. Do not kill by name, and do not delete temporary folders by pattern: other work may be running on the machine.
8. **Do not hand-edit generated files**: `crates/core/src/cluster_tables.rs`, `checks/fixtures/golden/`, the schema fixtures. Their generators are named in [CONTRIBUTING.md](CONTRIBUTING.md).
9. **Measure, do not estimate.** A performance claim is the median and range of at least five alternating trials on built binaries. Say what was not measured.

Before you say a change is done: build with `--locked`, run the core's tests, run the checks [CONTRIBUTING.md](CONTRIBUTING.md#what-to-run-for-what-you-changed) lists for what you changed, and run `checks/scripts/ci.sh` if you touched anything the screen, the reader or the installer depends on. Report what passed, what failed and what you did not run, with the command for each. A pull request fills in [the template](.github/pull_request_template.md) and says an agent wrote it.

## Reviewing a pull request

Work through [How a pull request is evaluated](CONTRIBUTING.md#how-a-pull-request-is-evaluated) in order, and stop at the first point that fails.

- Check out the pull request's head commit. Every check you run, and every claim you weigh, is about that commit.
- Rerun what the description claims where you can, starting with the narrow checks for what changed. A claim with no command behind it is unverified, not passed.
- The same rules bind you as a reviewer: no real database, no real installer run, no window on the real desktop.
- Report each finding with the point it fails, the file and line, and the evidence. Say which checks you ran and which you didn't. Keep blocking findings apart from suggestions.
