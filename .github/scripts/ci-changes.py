#!/usr/bin/env python3
"""Which CI lanes a change can affect.

    ci-changes.py               write the lanes for this GitHub Actions run to $GITHUB_OUTPUT
    ci-changes.py --self-test   check the path rules against known cases, then exit

Two lanes, and the jobs in .github/workflows/test.yml that follow them:

    rust    the Rust tests, both Windows jobs           anything the Rust build or its tests read
    gates   the release build, the parity groups, the   everything in `rust`, plus the parity
            two harness checks                          scripts, harnesses and the Linux installer

The dashboard and bar widget tests, the whitespace check and the Windows installer test always
run, and so does every lane on a push or a hand-started run. On a pull request the files the
merge changes pick the lanes. It fails open: a path no rule knows, a change to CI itself, an
empty diff or any git error turns every lane on. Standard library only.
"""

import fnmatch
import json
import os
import subprocess
import sys

ALL = frozenset({"rust", "gates"})
RUST = frozenset({"rust", "gates"})
GATES = frozenset({"gates"})
NONE = frozenset()

# First match wins. A pattern with no slash matches a file at the top of the repository only;
# `**` matches any depth.
RULES = [
    # CI itself: a mistake here could hide anything else, so it runs everything.
    (".github/**", ALL, "CI"),
    # The script every CI job runs its checks through, Rust tests included.
    ("checks/scripts/ci.sh", ALL, "CI"),
    # What the Rust build and its tests read: the crates, Cargo, the compiled-in themes, the
    # fixtures the crates include or open, and the generated inputs (fixtures.ts builds them from
    # the original app in oracle/).
    ("crates/**", RUST, "Rust"),
    ("Cargo.toml", RUST, "Rust"),
    ("Cargo.lock", RUST, "Rust"),
    (".cargo/**", RUST, "Rust"),
    (".config/nextest.toml", RUST, "Rust"),
    ("rust-toolchain", RUST, "Rust"),
    ("rust-toolchain.toml", RUST, "Rust"),
    ("themes/**", RUST, "Rust"),
    ("checks/fixtures/**", RUST, "Rust"),
    ("oracle/**", RUST, "original app"),
    ("checks/scripts/fixtures.ts", RUST, "generated inputs"),
    # The parity scripts, the harnesses, and the Linux installer the installer parity check runs.
    ("checks/**", GATES, "checks"),
    ("install.sh", GATES, "Linux installer"),
    ("dashboard/**", GATES, "Linux installer"),
    ("loupe.svg", GATES, "Linux installer"),
    # Covered by the jobs that always run.
    ("install.ps1", NONE, "Windows installer"),
    ("*.qml", NONE, "bar widget"),
    ("Status.js", NONE, "bar widget"),
    ("manifest.json", NONE, "bar widget"),
    ("ui/**", NONE, "bar widget"),
    ("i18n/**", NONE, "bar widget"),
    ("test/**", NONE, "bar widget"),
    # Read by people, not by any check.
    ("docs/**", NONE, "docs"),
    ("*.md", NONE, "docs"),
    ("**/*.md", NONE, "docs"),
    ("LICENSE", NONE, "docs"),
    ("preview.png", NONE, "docs"),
    (".gitignore", NONE, "repository"),
]


def matches(path, pattern):
    if pattern.startswith("**/"):
        return fnmatch.fnmatchcase(path, pattern[3:]) or fnmatch.fnmatchcase(path, pattern)
    if pattern.endswith("/**"):
        return path.startswith(pattern[:-2])
    if "/" not in pattern:
        return "/" not in path and fnmatch.fnmatchcase(path, pattern)
    return fnmatch.fnmatchcase(path, pattern)


def classify(path):
    """The lanes one changed path needs, and why. Unknown paths need everything."""
    for pattern, lanes, why in RULES:
        if matches(path, pattern):
            return lanes, why
    return ALL, "no rule knows this path"


def changed_paths():
    """The paths the pull request's merge commit changes against its base, or None."""
    def git(*args):
        return subprocess.run(["git", "-c", "core.quotepath=false", *args],
                              check=True, capture_output=True).stdout
    try:
        # actions/checkout puts the test merge at HEAD: its first parent is the base and its
        # second the pull request's head. Anything else means the diff would be wrong.
        git("rev-parse", "--verify", "--quiet", "HEAD^2")
        out = git("diff", "--name-only", "-z", "--no-renames", "HEAD^1", "HEAD")
    except (subprocess.CalledProcessError, OSError):
        return None
    return [p for p in out.decode("utf-8", "surrogateescape").split("\0") if p]


def shown(path):
    """A path for display. Git paths need not be UTF-8; classify the real one, show it escaped."""
    return path.encode("utf-8", "surrogateescape").decode("utf-8", "backslashreplace").replace("|", "\\|")


def plan(event, paths):
    """(lanes, reason, rows): the lanes on, a one-line reason, and one row per changed path."""
    if event != "pull_request":
        return set(ALL), f"a {event} run checks everything", []
    if paths is None:
        return set(ALL), "the change could not be read, so everything runs", []
    if not paths:
        return set(ALL), "the change lists no files, so everything runs", []
    lanes, rows = set(), []
    for path in paths:
        need, why = classify(path)
        lanes |= need
        rows.append((path, sorted(need), why))
    return lanes, f"{len(paths)} changed file(s) pick the lanes", rows


def self_test():
    cases = {
        "crates/core/src/ui.rs": RUST,
        "crates/term/tests/pty.rs": RUST,
        "crates/core/README.md": RUST,
        "Cargo.lock": RUST,
        "themes/catppuccin.toml": RUST,
        "checks/fixtures/golden/demo.json": RUST,
        "oracle/src/view.ts": RUST,
        "checks/scripts/fixtures.ts": RUST,
        "checks/scripts/terminal-parity.ts": GATES,
        "checks/scripts/ci.sh": ALL,
        "checks/asks-count/src/main.rs": GATES,
        "install.sh": GATES,
        "dashboard/install.sh": GATES,
        "install.ps1": NONE,
        "BarWidget.qml": NONE,
        "ui/Panel.qml": NONE,
        "test/status.test.js": NONE,
        "README.md": NONE,
        "docs/install.md": NONE,
        "checks/README.md": GATES,
        "THIRD-PARTY-NOTICES.md": NONE,
        ".github/workflows/test.yml": ALL,
        ".github/scripts/ci-changes.py": ALL,
        "Makefile": ALL,
        "crates": ALL,
        "nested/BarWidget.qml": ALL,
        "rust-toolchain.toml": RUST,
        ".config/nextest.toml": RUST,
    }
    failures = [f"{path}: {sorted(classify(path)[0])}, expected {sorted(want)}"
                for path, want in cases.items() if classify(path)[0] != want]
    checks = [
        (plan("push", ["README.md"])[0] == ALL, "a push runs everything"),
        (plan("workflow_dispatch", None)[0] == ALL, "a hand-started run runs everything"),
        (plan("pull_request", None)[0] == ALL, "an unreadable diff runs everything"),
        (plan("pull_request", [])[0] == ALL, "an empty diff runs everything"),
        (plan("pull_request", ["README.md", "test/x.js"])[0] == set(), "docs and widget run no lane"),
        (plan("pull_request", ["README.md", "crates/core/src/ui.rs"])[0] == RUST, "lanes add up"),
        (plan("pull_request", ["docs/a.md", "who/knows"])[0] == ALL, "one unknown path runs everything"),
        (shown(b"docs/caf\xe9.md".decode("utf-8", "surrogateescape")) == "docs/caf\\xe9.md", "a non-UTF-8 path displays escaped"),
    ]
    failures += [f"plan: {what}" for ok, what in checks if not ok]
    for line in failures:
        print("ci-changes self-test: " + line, file=sys.stderr)
    print(f"ci-changes self-test: {len(cases) + len(checks) - len(failures)} of {len(cases) + len(checks)} pass")
    return 1 if failures else 0


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    if sys.argv[1:]:
        print(__doc__, file=sys.stderr)
        return 2
    event = os.environ.get("GITHUB_EVENT_NAME", "")
    lanes, reason, rows = plan(event, changed_paths() if event == "pull_request" else None)
    on = {lane: lane in lanes for lane in sorted(ALL)}
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
        for lane, value in on.items():
            out.write(f"{lane}={'true' if value else 'false'}\n")
        out.write(f"lanes={json.dumps(on)}\n")
    summary = [f"### Lanes: {', '.join(l for l, v in on.items() if v) or 'none'}", "", reason, ""]
    if rows:
        summary += ["| Changed file | Lanes | Why |", "| --- | --- | --- |"]
        summary += [f"| `{shown(p)}` | {', '.join(n) or 'none'} | {why} |" for p, n, why in rows]
    text = "\n".join(summary) + "\n"
    print(text)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
            out.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
