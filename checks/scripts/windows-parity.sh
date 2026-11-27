#!/usr/bin/env bash
# Windows/Linux release parity on Linux. Set up checks/windows/env.sh's cross tools and Wine.
# Needs Node.js with node:sqlite and TypeScript support, Python 3, GNU timeout and tmux.
# Set LOUPE_PARITY_TARGET_ROOT to reuse separate linux/ and windows/ Cargo target directories.
# TMPDIR can point at a short scratch path with room for two private Wine prefixes.
#
# Output normalization: none. CLI stdout and stderr are byte-exact (including CRLF).
# Database arguments are relative paths in the same scratch directory on both systems.
# The terminal comparison uses tmux's rendered cells, including ANSI attributes and spaces
# (capture-pane -e -p -N). Terminal transport bytes are covered separately by the CLI cases
# with redirected stdout/stderr. --once has fixed columns, so the width cases check its
# wrapping in terminals of different widths. tmux's own exit banner is disabled.
# Under Wine the dashboard frames are reported as SKIP when both programs drew one but they
# differ (Wine's console bridge); the quit step and every CLI case still pass or fail.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
targets=$(realpath -m "${LOUPE_PARITY_TARGET_ROOT:-$root/target/windows-parity}")
target=x86_64-pc-windows-gnullvm
linux="$targets/linux/release/loupe-term"
windows="$targets/windows/$target/release/loupe-term.exe"

scratch=$(mktemp -d "${TMPDIR:-/tmp}/loupe-win-parity.XXXXXX")
scratch=$(realpath "$scratch")
linux_socket=linux
windows_socket=windows
export TMUX_TMPDIR="$scratch"
unset TMUX
prefixes=()
tm() {
  local socket=$1
  shift
  timeout -k 1s 5s tmux -L "$socket" -f /dev/null "$@"
}
cleanup() {
  tm "$linux_socket" kill-server >/dev/null 2>&1 || true
  tm "$windows_socket" kill-server >/dev/null 2>&1 || true
  local prefix
  for prefix in "${prefixes[@]}"; do
    # Wait for Wine's own idle shutdown before removing this run's prefix.
    if ! WINEPREFIX="$prefix" timeout -k 1s 15s "${WINE%/*}/wineserver" -w; then
      printf 'Wine is still running. Kept scratch directory %s\n' "$scratch" >&2
      return 1
    fi
  done
  rm -rf -- "$scratch"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

cd "$root"
CARGO_TARGET_DIR="$targets/linux" cargo build --release --locked
# shellcheck source=checks/windows/env.sh
source "$root/checks/windows/env.sh"
CARGO_TARGET_DIR="$targets/windows" cargo build --release --locked --target "$target"

cd "$scratch"
mkdir empty-t3 home
export T3CODE_HOME="$scratch/empty-t3"
prepare() {
  local label=$1 status=0
  shift
  timeout -k 2s 120s "$@" || status=$?
  if ((status != 0)); then
    printf 'FAIL: %s (exit %s)\n' "$label" "$status" >&2
    cat seed.log >&2
    exit "$status"
  fi
}
prepare 'Generate the scale fixture' node "$root/checks/scripts/scale-db.ts" --tier s --db scale.sqlite >seed.log
prepare 'Populate the schema fixtures' python3 "$root/checks/windows/parity-fixtures.py"
printf 'This is not a SQLite database.\n' > corrupt.sqlite
mkdir directory.sqlite
now=1794484800000 # Same epoch as scale-db.ts and cli-parity.ts.
summer=1783944000000
empty_home=(HOME="$scratch/home" T3CODE_HOME=empty-t3 PATH="$PATH" LANG=C.UTF-8
  TERM=xterm-256color COLORTERM=truecolor LOUPE_THEME=paper)
passed=0 failed=0 skipped=0

# Show control bytes in diagnostics only. Compare the captured files themselves.
show_diff() {
  local name=$1 left=$2 right=$3
  if ! cmp -s "$left" "$right"; then
    diff -au --label "Linux $name" --label "Windows $name" "$left" "$right" |
      sed -e 's/\r/\\r/g' -e 's/\x1b/\\x1b/g' || true
  fi
}
row() {
  printf '%-20s %-49s %s\n' "$zone" "$1" "$2"
  case $2 in
    PASS*) ((passed+=1)) ;;
    FAIL*) ((failed+=1)) ;;
    SKIP*) ((skipped+=1)) ;;
  esac
}
check() {
  local label=$1 expected=$2 native_rc=0 win_rc=0
  shift 2
  "${native[@]}" "$@" </dev/null >linux.out 2>linux.err || native_rc=$?
  "${wine[@]}" "$@" </dev/null >windows.out 2>windows.err || win_rc=$?
  if [[ $native_rc == "$expected" && $win_rc == "$expected" ]] &&
     cmp -s linux.out windows.out && cmp -s linux.err windows.err; then
    row "$label" "PASS ($native_rc)"
  else
    row "$label" "FAIL (exit Linux=$native_rc Windows=$win_rc expected=$expected)"
    show_diff stdout linux.out windows.out
    show_diff stderr linux.err windows.err
  fi
}

reports() {
  local label=$1 trace_id=$2
  shift 2
  local fixed=(--now-ms "$now") report
  check "$label/status" 0 --status "${fixed[@]}" "$@"
  check "$label/once" 0 --once "${fixed[@]}" "$@"
  for report in recap tools; do
    check "$label/$report" 0 "--$report" "${fixed[@]}" "$@"
    check "$label/$report-json" 0 "--$report" --json "${fixed[@]}" "$@"
  done
  check "$label/trace" 0 --trace "$trace_id" "${fixed[@]}" "$@"
  check "$label/trace-json" 0 --trace="$trace_id" --json "${fixed[@]}" "$@"
}

usage_and_errors() {
  local mode file opt
  check help 0 --help
  check help-short 0 -h
  check usage/unknown-long 2 --bogus
  check usage/unknown-short 2 -x
  check usage/unexpected-value 2 --demo=yes
  for opt in db interval now-ms theme theme-check; do
    check "usage/$opt-needs-value" 2 "--$opt"
  done
  check usage/invalid-clock 2 --now-ms NaN
  check usage/version-exclusive 2 --version --demo
  check usage/demo-and-db 2 --demo --db scale.sqlite
  check usage/recap-and-tools 2 --recap --tools
  check usage/report-option-alone 2 --json
  check usage/exclusive-periods 2 --recap --month --this-week
  check usage/tools-narrow 2 --tools --narrow
  check usage/tools-exclusive-widths 2 --tools --compact --wide
  check usage/recap-exclusive-widths 2 --recap --compact --wide
  check usage/trace-with-status 2 --trace --status
  check usage/telemetry-with-db 2 --telemetry-check --db scale.sqlite
  check usage/telemetry-with-status 2 --telemetry-check --status
  check usage/telemetry-exclusive-widths 2 --telemetry-check --compact --wide
  check error/unknown-theme 1 --theme-check no-such-theme
  check usage/themes-unknown-theme 2 --themes --theme no-such-theme
  check error/no-terminal 1 --demo
  check error/trace-unknown-id 1 --trace no-such-id --db scale.sqlite --now-ms "$now"
  check error/trace-ambiguous-id 1 --trace shared --db ambiguous.sqlite --now-ms "$now"
  check error/trace-no-runs 0 --trace --db empty.sqlite --now-ms "$now"

  for file in missing.sqlite corrupt.sqlite directory.sqlite legacy-054.sqlite; do
    check "error/${file%.sqlite}/status" 0 --status --db "$file" --now-ms "$now"
    for mode in once recap tools trace; do
      check "error/${file%.sqlite}/$mode" 1 "--$mode" --db "$file" --now-ms "$now"
    done
    for mode in recap tools trace; do
      check "error/${file%.sqlite}/$mode-json" 1 "--$mode" --json --db "$file" --now-ms "$now"
    done
  done
}

pane_start() {
  local socket=$1 cols=$2 rows=$3
  shift 3
  # Keep the final frame and status. The pane's shell opens stderr before exec.
  # shellcheck disable=SC2016
  tm "$socket" start-server \; set-option -g remain-on-exit on \; \
    set-option -g remain-on-exit-format '' \; set-option -g status off \; \
    new-session -d -s parity -x "$cols" -y "$rows" \
    bash -c 'err=$1; shift; exec "$@" 2>"$err"' bash "$socket.tty.err" "$@"
}
pane_stop() { tm "$1" kill-server; }
pane_capture() { tm "$1" capture-pane -e -p -N -t parity; }
pane_status() { tm "$1" display-message -p -t parity '#{pane_dead_status}'; }

wait_exit() {
  local socket=$1 status deadline=$((SECONDS + 15))
  while ((SECONDS < deadline)); do
    status=$(pane_status "$socket")
    if [[ -n $status ]]; then
      printf '%s\n' "$status"
      return
    fi
    sleep 0.1
  done
  printf 'still running\n'
}

terminal_once() {
  local width=$1 data=$2
  shift 2
  pane_start "$linux_socket" "$width" 80 "${native_tty[@]}" --once --now-ms "$now" "$@"
  pane_start "$windows_socket" "$width" 80 "${wine_tty[@]}" --once --now-ms "$now" "$@"
  local lx wx
  lx=$(wait_exit "$linux_socket")
  wx=$(wait_exit "$windows_socket")
  pane_capture "$linux_socket" >linux.frame
  pane_capture "$windows_socket" >windows.frame
  if [[ $lx == 0 && $wx == 0 ]] && cmp -s linux.frame windows.frame &&
     cmp -s linux.tty.err windows.tty.err; then
    row "terminal/$data/once/${width}x80" 'PASS (0)'
  else
    row "terminal/$data/once/${width}x80" "FAIL (exit Linux=$lx Windows=$wx)"
    show_diff pane linux.frame windows.frame
    show_diff stderr linux.tty.err windows.tty.err
  fi
  pane_stop "$linux_socket"
  pane_stop "$windows_socket"
}

wait_frame() {
  local socket=$1 out=$2 previous=$3 deadline=$((SECONDS + 8))
  : >"$out.last"
  while ((SECONDS < deadline)); do
    pane_capture "$socket" >"$out"
    [[ -z $(pane_status "$socket") ]] || return 1
    # Calm mode may take up to 500ms to paint. Require a new frame held across
    # a full idle frame, rather than accepting two quick captures of the old one.
    if grep -q '[^[:space:]]' "$out" && ! cmp -s "$previous" "$out" &&
       cmp -s "$out.last" "$out"; then
      return 0
    fi
    cp "$out" "$out.last"
    sleep 0.6
  done
  return 1
}

dashboard() {
  local step lx wx key
  : >linux.frame
  : >windows.frame
  pane_start "$linux_socket" 120 40 "${native_tty[@]}" --demo --calm
  pane_start "$windows_socket" 120 40 "${wine_tty[@]}" --demo --calm
  for step in start select trace close-trace help close-help storage close-storage; do
    case $step in
      start) key='' ;;
      select) key=Down ;;
      trace) key=w ;;
      close-trace|close-help|close-storage) key=Escape ;;
      help) key='?' ;;
      storage) key=s ;;
    esac
    if [[ -n $key ]]; then
      tm "$linux_socket" send-keys -t parity "$key"
      tm "$windows_socket" send-keys -t parity "$key"
    fi
    lx=0 wx=0
    wait_frame "$linux_socket" linux.next linux.frame || lx=$?
    wait_frame "$windows_socket" windows.next windows.frame || wx=$?
    if [[ $step == start && $lx == 0 && $wx != 0 ]] &&
       grep -Fq 'not_supported("the terminal presenter")' "$root/crates/term/src/platform/windows.rs" &&
       [[ $(pane_status "$windows_socket") == 1 ]] &&
       grep -Eq 'Run in a terminal, or use --once|the terminal presenter: not supported yet' \
         windows.tty.err windows.next; then
      row dashboard 'SKIP (presenter not available)'
      pane_stop "$linux_socket"
      pane_stop "$windows_socket"
      return
    fi
    if [[ $lx == 0 && $wx == 0 ]] && cmp -s linux.next windows.next; then
      row "dashboard/$step" PASS
    elif [[ $lx == 0 && $wx == 0 && ${LOUPE_PARITY_WINE_FRAMES:-} != 1 ]]; then
      # Both programs drew a settled frame. Wine 11's console bridge to a Unix pty passes
      # part of the VT stream through as text, so its frames never match a real terminal's
      # (programs/conhost/conhost.c). The frames are compared on real Windows instead, cell
      # by cell, by crates/term/tests/conpty.rs. LOUPE_PARITY_WINE_FRAMES=1 makes this a FAIL.
      row "dashboard/$step" 'SKIP (Wine console bridge; frames are checked on Windows by conpty.rs)'
    else
      row "dashboard/$step" "FAIL (frame readiness Linux=$lx Windows=$wx)"
      show_diff pane linux.next windows.next
      show_diff stderr linux.tty.err windows.tty.err
    fi
    if [[ -n $(pane_status "$linux_socket") || -n $(pane_status "$windows_socket") ]]; then
      pane_stop "$linux_socket"
      pane_stop "$windows_socket"
      return
    fi
    mv linux.next linux.frame
    mv windows.next windows.frame
  done
  tm "$linux_socket" send-keys -t parity q
  tm "$windows_socket" send-keys -t parity q
  lx=$(wait_exit "$linux_socket")
  wx=$(wait_exit "$windows_socket")
  if [[ $lx == 0 && $wx == 0 ]] && cmp -s linux.tty.err windows.tty.err; then
    row dashboard/quit 'PASS (0)'
  else
    row dashboard/quit "FAIL (exit Linux=$lx Windows=$wx)"
    show_diff stderr linux.tty.err windows.tty.err
  fi
  pane_stop "$linux_socket"
  pane_stop "$windows_socket"
}

printf '\n%-20s %-49s %s\n' 'Time zone' 'Comparison' 'Result'
for zone in UTC America/New_York; do
  prefix="$scratch/wine-${zone##*/}"
  prefixes+=("$prefix")
  common=(env -i "${empty_home[@]}" TZ="$zone" T3_FIXED_NOW="$now")
  win_env=(WINEPREFIX="$prefix" WINEDEBUG="$WINEDEBUG" WINEPATH="$WINEPATH"
    WINEDLLOVERRIDES="$WINEDLLOVERRIDES")
  # Warm each zone's private prefix before the measured commands. Never reuse a
  # server initialized in the other zone or with access to the desktop.
  if ! "${common[@]}" "${win_env[@]}" timeout -k 2s 90s "$WINE" cmd.exe /d /c exit >wine-boot.log 2>&1; then
    cat wine-boot.log >&2
    row setup 'FAIL (Wine initialization)'
    continue
  fi
  native=("${common[@]}" timeout -k 2s 20s "$linux")
  wine=("${common[@]}" "${win_env[@]}" timeout -k 2s 20s "$WINE" "$windows")
  native_tty=("${common[@]}" timeout --foreground -k 2s 45s "$linux")
  wine_tty=("${common[@]}" "${win_env[@]}" timeout --foreground -k 2s 45s "$WINE" "$windows")
  check version 0 --version
  reports demo demo-billing --demo
  check demo/once-summer 0 --once --demo --now-ms "$summer"
  check demo/telemetry 0 --telemetry-check --demo --now-ms "$now"
  check demo/telemetry-json 0 --telemetry-check --demo --json --now-ms "$now"
  # Telemetry Check rejects --db. Its DB boundary is tested in usage_and_errors.
  for db in scale main-096 older-074 replayed-083; do
    reports "$db" t-00000 --db "$db.sqlite"
  done
  usage_and_errors
  for width in 60 80 120; do
    terminal_once "$width" demo --demo
    terminal_once "$width" scale --db scale.sqlite
  done
  dashboard
done

printf '\n%s passed, %s failed, %s skipped\n' "$passed" "$failed" "$skipped"
((failed == 0))
