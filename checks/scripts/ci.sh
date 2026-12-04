#!/usr/bin/env bash
# Every check CI runs, in one place.
#
#   checks/scripts/ci.sh                   everything, one after another: run this before a pull request
#   checks/scripts/ci.sh --group NAME      only that group; repeat it for several
#   checks/scripts/ci.sh --prebuilt        use the release loupe-term and loupe-core as found, never build them
#   checks/scripts/ci.sh --report FILE     also write one JSON line per check to FILE
#   checks/scripts/ci.sh --list            print "group<TAB>check" for every check and run nothing
#
# Groups: static, harness, golden, tests, engine, grid-widths, grid-states, caps, tmux.
# CI (.github/workflows/test.yml) runs each group in a job of its own, and its Check job compares
# the reports with --list, so a check added here cannot be left out of CI. T3_PARITY_SHARD=K/N
# runs one part of the tmux group's cases (checks/scripts/terminal-parity.ts says how they split).
set -euo pipefail

all_groups=(static harness golden tests engine grid-widths grid-states caps tmux)
groups=() prebuilt=0 report='' list=0
while (($#)); do
  case $1 in
    --group) groups+=("${2:?--group needs a name}"); shift 2 ;;
    --prebuilt) prebuilt=1; shift ;;
    --report) report=$(realpath -m -- "${2:?--report needs a file}"); shift 2 ;;
    --list) list=1; shift ;;
    -h | --help) sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) printf 'ci.sh: unknown argument %s (see --help)\n' "$1" >&2; exit 2 ;;
  esac
done
for group in "${groups[@]}"; do
  known=0
  for name in "${all_groups[@]}"; do [[ $group == "$name" ]] && known=1; done
  ((known)) || { printf 'ci.sh: no group %s; the groups are: %s\n' "$group" "${all_groups[*]}" >&2; exit 2; }
done

cd "$(dirname "$0")/../.."
[[ -z $report ]] || : > "$report"
# Where `cargo build --release` puts the two programs.
release_dir=${CARGO_TARGET_DIR:-$PWD/target}/release

selected() {
  ((${#groups[@]} == 0)) && return 0
  local group
  for group in "${groups[@]}"; do [[ $group == "$1" ]] && return 0; done
  return 1
}
any_selected() {
  local group
  for group; do selected "$group" && return 0; done
  return 1
}
json() { local s=${1//\\/\\\\}; printf '"%s"' "${s//\"/\\\"}"; }

step() {
  local name=$1 start=$SECONDS status
  shift
  printf '\n==> %s\n' "$name"
  if "$@"; then
    printf 'PASS: %s (%ss)\n' "$name" "$((SECONDS - start))"
  else
    status=$?
    printf 'FAIL: %s (%ss, exit %s)\n' "$name" "$((SECONDS - start))" "$status" >&2
    return "$status"
  fi
}
# A check: listed by --list, run when its group is selected, and recorded in the report.
check() {
  local group=$1 name=$2 start=$SECONDS status=0
  shift 2
  if ((list)); then printf '%s\t%s\n' "$group" "$name"; return 0; fi
  selected "$group" || return 0
  step "$name" "$@" || status=$?
  if [[ -n $report ]]; then
    printf '{"group":%s,"check":%s,"status":%s,"seconds":%s}\n' "$(json "$group")" "$(json "$name")" \
      "$( ((status == 0)) && echo '"pass"' || echo '"fail"')" "$((SECONDS - start))" >> "$report"
  fi
  ((status == 0)) || exit "$status"
}

node_gate() { node --experimental-ffi --disable-warning=ExperimentalWarning "checks/scripts/$1" "${@:2}"; }
dashboard() { (cd oracle && "$@"); }

# The integration tests that replay recorded fixtures. In CI they run in a fresh checkout before
# checks/generated exists, which shows they need no generated input. The other Rust tests run
# after the fixtures are generated; rest_tests derives their list from Cargo, so a new test file
# joins one list or the other and is never skipped. A command that fails inside a check fails the
# check: these functions return its status, since `set -e` does not apply inside an `if`.
golden=(golden golden_status golden_cli golden_semantic golden_behavior golden_fuzz golden_demo golden_cross golden_full_read golden_text golden_terminal)
golden_tests() {
  local args=() name
  for name in "${golden[@]}"; do args+=(--test "$name"); done
  cargo test --release --locked -p loupe-core -p loupe-term "${args[@]}"
}
rest_tests() {
  local meta="$scratch/cargo-metadata.json" targets="$scratch/rust-test-targets" args=()
  cargo metadata --no-deps --locked --format-version 1 > "$meta" || return
  # What a plain `cargo test` selects besides libraries, binaries and doc tests: every integration
  # test, and examples and benches marked `test = true`. Less the recorded-fixture tests.
  python3 - "$meta" "${golden[@]}" > "$targets" <<'PY' || return
import json, sys
meta = json.load(open(sys.argv[1]))
golden = set(sys.argv[2:])
members = set(meta.get("workspace_default_members") or meta["workspace_members"])
targets = [t for p in meta["packages"] if p["id"] in members for t in p["targets"]]
tests = [t["name"] for t in targets if "test" in t["kind"]]
missing = golden - set(tests)
if missing:
    sys.exit("ci.sh: the golden list names no test target: " + ", ".join(sorted(missing)))
if not set(tests) - golden:
    sys.exit("ci.sh: Cargo lists no integration tests besides the recorded-fixture ones")
for name in tests:
    if name not in golden:
        print("--test"); print(name)
for kind in ("example", "bench"):
    for t in targets:
        if kind in t["kind"] and t.get("test"):
            print("--" + kind); print(t["name"])
PY
  mapfile -t args < "$targets"
  ((${#args[@]})) || { echo 'ci.sh: no Rust test targets found' >&2; return 1; }
  cargo test --release --locked --workspace --lib --bins "${args[@]}" &&
    cargo test --release --locked --workspace --doc
}

# Whitespace errors in what changed. CI names the commit the change started from; locally this
# checks uncommitted and staged edits.
whitespace() {
  if [[ -n ${CI_DIFF_BASE:-} ]]; then
    git diff --check "$CI_DIFF_BASE" HEAD
  else
    git diff --check && git diff --check --cached
  fi
}

binaries_ready() {
  local bin
  for bin in "$release_dir/loupe-term" "$release_dir/loupe-core"; do
    [[ -x $bin ]] || { printf '%s is missing or not executable (--prebuilt never builds it)\n' "$bin" >&2; return 1; }
  done
}

if ((!list)); then
  scratch=$(mktemp -d)
  trap 'rm -rf -- "$scratch"' EXIT
  export T3CODE_HOME="$scratch/t3"
  mkdir -p "$T3CODE_HOME" "$scratch/oracle-home"
  if any_selected static tests engine grid-widths grid-states caps tmux; then
    step 'Install dashboard dependencies' dashboard npm ci
  fi
  if any_selected engine grid-widths grid-states caps tmux; then
    if ((prebuilt)); then
      step 'Use the prebuilt release binaries' binaries_ready
    else
      step 'Build Rust workspace' cargo build --release --locked
    fi
  fi
fi

# The two harnesses are workspaces of their own; sharing one target folder compiles their
# dependencies once between them.
harness_target=${CARGO_TARGET_DIR:-$PWD/checks/generated/harness-target}
check harness 'Prose ask counts' env CARGO_TARGET_DIR="$harness_target" checks/scripts/asks-count.sh
if [[ $(uname -s) == Linux ]]; then
  check harness 'Linux storage inventory against independent metadata walk' env CARGO_TARGET_DIR="$harness_target" checks/scripts/storage-walker.sh
fi
check golden 'Recorded fixtures without generated inputs' golden_tests

if ((!list)) && any_selected tests engine grid-widths grid-states caps tmux; then
  step 'Generate fixtures' node_gate fixtures.ts
fi

check tests 'Rust tests' rest_tests
check engine 'Ask privacy and numeric output' env LOUPE_BIN="$release_dir/loupe-term" LOUPE_CORE_BIN="$release_dir/loupe-core" checks/scripts/asks-privacy.sh
check grid-states 'Grid parity: demo UTC' env TZ=UTC node --experimental-ffi --disable-warning=ExperimentalWarning checks/scripts/grid-parity.ts
check grid-states 'Grid parity: edge UTC' env TZ=UTC node --experimental-ffi --disable-warning=ExperimentalWarning checks/scripts/grid-parity.ts checks/generated/edge.json
check grid-states 'Grid parity: hidden characters UTC' env TZ=UTC node --experimental-ffi --disable-warning=ExperimentalWarning checks/scripts/grid-parity.ts checks/fixtures/hidden.json
check grid-states 'Grid parity: activity labels UTC' env TZ=UTC node --experimental-ffi --disable-warning=ExperimentalWarning checks/scripts/grid-parity.ts checks/fixtures/labels.json
check grid-states 'Grid parity: empty UTC' env TZ=UTC node --experimental-ffi --disable-warning=ExperimentalWarning checks/scripts/grid-parity.ts checks/generated/empty.json
# A meter's colors depend on its width, and a rounding tie shows at a few widths only.
check grid-widths 'Grid parity: every width from 60 to 300' env TZ=UTC GATE_GRIDS=60..300x58 'GATE_ACTIONS=|pick:demo-checkout|pick:demo-billing' node --experimental-ffi --disable-warning=ExperimentalWarning checks/scripts/grid-parity.ts
check engine 'Semantic parity' node_gate parity.ts
check engine 'Demo parity' node_gate demo-parity.mjs
check engine 'Semantic fuzz' node_gate semantic-fuzz.ts
check engine 'Behavior parity' node_gate behavior-parity.ts
check engine 'Cross-machine parity UTC' env TZ=UTC node --experimental-ffi --disable-warning=ExperimentalWarning checks/scripts/cross-machine-parity.ts
check engine 'Text parity' node_gate text-parity.ts
check engine 'Status parity' node_gate status-parity.ts
check engine 'CLI parity' node_gate cli-parity.ts
check engine 'Recap command line' python3 checks/scripts/recap-check.py
check engine 'Recap cache' python3 checks/scripts/insights-cache-check.py
check engine 'Recap and Tools sharing one cache' python3 checks/scripts/recap-tools-cache-check.py
check engine 'Status watcher on changing databases' node_gate status-live-parity.ts
check engine 'Installer and launcher parity' node_gate install-parity.mjs
check engine 'T3 schema versions 054 to 096' python3 checks/scripts/schema-compat.py
check engine 'Tools report against an independent count' python3 checks/scripts/tools-check.py
check engine 'Tools report, one connection and SQLite'"'"'s parser' env LOUPE_READ_THREADS=1 LOUPE_SKIM=off python3 checks/scripts/tools-check.py
check tmux 'Real terminal parity (tmux)' node_gate terminal-parity.ts
# The Rust layout of grapheme clusters against the original renderer's own buffer.
check grid-widths 'Cluster layout fuzz (20,000 seeded strings)' node_gate cluster-fuzz.ts
check caps 'Terminal capability parity (fake foot on a pty)' node_gate terminal-caps-parity.ts
check grid-states 'Grid parity: Asia/Kolkata' env GATE_TZ=Asia/Kolkata node --experimental-ffi --disable-warning=ExperimentalWarning checks/scripts/grid-parity.ts
# The reference expects absolute paths for fixtures outside its home. This also
# holds when TMPDIR is on a home volume instead of the system temporary disk.
check static 'Dashboard tests' dashboard env -i HOME="${scratch:-}/oracle-home" PATH="$PATH" \
  TMPDIR="${TMPDIR:-/tmp}" T3CODE_HOME="${T3CODE_HOME:-}" npm test
check static 'Dashboard type check' dashboard npm run check
check static 'Bar widget tests' node --test test/
check static 'Whitespace check' whitespace
