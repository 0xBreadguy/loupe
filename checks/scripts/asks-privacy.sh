#!/usr/bin/env bash
# Isolated synthetic integration gate; no installed binary or real T3 home.
set -euo pipefail
cd "$(dirname "$0")/../.."
scratch=$(mktemp -d "$HOME/asks-check.XXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
mkdir -p "$scratch"/{tmp,target,tmux,t3}
export TMPDIR="$scratch/tmp" SQLITE_TMPDIR="$scratch/tmp" CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$scratch/target}" TMUX_TMPDIR="$scratch/tmux" T3CODE_HOME="$scratch/t3"
# Given both release binaries (ci.sh passes the ones it just built), test those; otherwise build
# a fresh pair here.
if [[ -n ${LOUPE_BIN:-} && -n ${LOUPE_CORE_BIN:-} ]]; then
  for bin in "$LOUPE_BIN" "$LOUPE_CORE_BIN"; do
    [[ -x $bin ]] || { printf '%s is missing or not executable\n' "$bin" >&2; exit 1; }
  done
else
  unset LOUPE_BIN LOUPE_CORE_BIN
  cargo build --release --locked
fi
result=0
ASKS_STRICT=1 python3 checks/scripts/asks_sql_guard.py || result=1
python3 checks/scripts/asks_privacy.py || result=1
exit "$result"
