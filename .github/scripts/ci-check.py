#!/usr/bin/env python3
"""The verdict of the test workflow, for the one required check, `Check`.

    ci-check.py REPORTS_DIR     judge this run (reads NEEDS, MACOS and `ci.sh --list`)
    ci-check.py --self-test     check the judging against made-up runs, then exit

It passes only when all three hold:

1. Every job ran and passed, or was skipped because its lane was off. A failed, cancelled or
   unexplained skipped job fails it, and so does a job this file does not know about.
2. Every check `checks/scripts/ci.sh --list` names for the lanes that were on passed, exactly
   once (the tmux check once per part), and nothing ran that the list does not name.
3. The parts of the tmux parity check ran every planned case exactly once between them, and the
   parts of the Windows tests ran every test the build listed exactly once between them.

Standard library only.
"""

import glob
import json
import os
import subprocess
import sys

# Every job in test.yml except Check, and what decides whether it must run.
JOBS = {
    "changes": "always",
    "static": "always",
    "windows-installer": "always",
    "harness": "gates",
    "build": "gates",
    "gate": "gates",
    "tests": "rust",
    "windows-build": "rust",
    "windows-test": "rust",
    "windows-cross": "rust",
    "macos": "macos",
}
# Which lane each ci.sh group follows.
GROUPS = {
    "static": "always",
    "harness": "gates",
    "golden": "rust",
    "tests": "rust",
    "engine": "gates",
    "grid-widths": "gates",
    "grid-states": "gates",
    "caps": "gates",
    "tmux": "gates",
}
TMUX_CHECK = ("tmux", "Real terminal parity (tmux)")


def judge(needs, macos, listed, report_lines, tmux_reports, windows=None):
    """A list of problems; empty means the run passed. `windows` is (inventory, parts): the tests
    the Windows build listed as (binary, test) pairs, or None if it sent no list, and for each
    part its (binary, test, outcome) rows from JUnit."""
    problems = []
    if set(needs) != set(JOBS):
        for job in sorted(set(needs) - set(JOBS)):
            problems.append(f"job {job} is not known to ci-check.py; add it to JOBS")
        for job in sorted(set(JOBS) - set(needs)):
            problems.append(f"job {job} is missing from Check's needs")
    changes = needs.get("changes", {})
    if changes.get("result") != "success":
        return problems + [f"changes: {changes.get('result')}, so no lane can be trusted"]
    outputs = changes.get("outputs", {})
    on = {"always": True, "macos": macos,
          "rust": outputs.get("rust") == "true", "gates": outputs.get("gates") == "true"}
    if outputs.get("rust") not in ("true", "false") or outputs.get("gates") not in ("true", "false"):
        problems.append(f"changes gave no clear lanes: {outputs}")
    for job, lane in JOBS.items():
        result = needs.get(job, {}).get("result")
        if on[lane] and result != "success":
            problems.append(f"{job}: {result}, and its lane ({lane}) was on")
        elif not on[lane] and result != "skipped":
            problems.append(f"{job}: {result}, but its lane ({lane}) was off, so it should have been skipped")

    # 2. Every listed check, for the lanes that were on, and at least one check from each group
    # that was on: an empty or shrunken listing must not pass for a complete one.
    if not listed:
        problems.append("ci.sh --list named no checks")
    for group, lane in GROUPS.items():
        if on[lane] and not any(g == group for g, _ in listed):
            problems.append(f"ci.sh lists no check in group {group}, and its lane ({lane}) was on")
    expected = {}
    for group, check in listed:
        if group not in GROUPS:
            problems.append(f"ci.sh lists group {group}, which ci-check.py does not know")
        elif on[GROUPS[group]]:
            expected[(group, check)] = len(tmux_reports) if (group, check) == TMUX_CHECK else 1
    seen = {}
    for line in report_lines:
        key = (line.get("group"), line.get("check"))
        if line.get("status") != "pass":
            problems.append(f"{key[0]} / {key[1]}: {line.get('status')}")
        seen[key] = seen.get(key, 0) + 1
    for key, count in sorted(expected.items()):
        if seen.get(key, 0) != count:
            problems.append(f"{key[0]} / {key[1]}: reported {seen.get(key, 0)} time(s), expected {count}")
    for key in sorted(set(seen) - set(expected)):
        problems.append(f"{key[0]} / {key[1]}: reported, but not expected for these lanes")

    # 3. The tmux parts add up to the plan.
    if on["gates"]:
        if not tmux_reports:
            problems.append("no tmux parity report")
        else:
            specs = [r.get("shard") or "" for r in tmux_reports]
            parts = sorted(int(s.split("/")[0]) for s in specs if s.count("/") == 1)
            total = {s.split("/")[1] for s in specs if s.count("/") == 1}
            if len(parts) != len(specs) or len(total) != 1 or parts != list(range(1, len(specs) + 1)) \
                    or int(total.pop()) != len(specs):
                problems.append(f"tmux parts do not make a whole: {sorted(specs)}")
            plans = {tuple(r.get("planned") or []) for r in tmux_reports}
            if len(plans) != 1 or not next(iter(plans)):
                problems.append("tmux parts disagree about the plan")
            else:
                planned = list(next(iter(plans)))
                ran = [label for r in tmux_reports for label in r.get("ran") or []]
                if any(r.get("filter") for r in tmux_reports):
                    problems.append("a tmux part ran with T3_PARITY_FILTER set")
                missing = sorted(set(planned) - set(ran))
                twice = sorted({label for label in ran if ran.count(label) > 1})
                extra = sorted(set(ran) - set(planned))
                if missing:
                    problems.append(f"tmux cases never ran: {missing}")
                if twice:
                    problems.append(f"tmux cases ran more than once: {twice}")
                if extra:
                    problems.append(f"tmux cases ran that are not in the plan: {extra}")
            for r in tmux_reports:
                if r.get("differences") or r.get("errors"):
                    problems.append(f"tmux part {r.get('shard')}: {r.get('differences')} difference(s), {r.get('errors')} error(s)")

    # 4. The Windows parts add up to the build's list of tests.
    inventory, parts = windows if windows else (None, [])
    if on["rust"]:
        if not inventory:
            problems.append("no list of Windows tests from windows-build")
        else:
            ran = [(binary, name) for part in parts for binary, name, _ in part]
            failed = sorted(f"{b}::{n} ({o})" for part in parts for b, n, o in part if o != "pass")
            missing = sorted(set(inventory) - set(ran))
            extra = sorted(set(ran) - set(inventory))
            twice = sorted({f"{b}::{n}" for b, n in ran if ran.count((b, n)) > 1})
            if missing:
                problems.append(f"{len(missing)} Windows test(s) never ran, e.g. {'; '.join(f'{b}::{n}' for b, n in missing[:5])}")
            if extra:
                problems.append(f"{len(extra)} Windows test(s) ran that the build did not list, e.g. {'; '.join(f'{b}::{n}' for b, n in extra[:5])}")
            if twice:
                problems.append(f"Windows tests ran more than once: {twice[:5]}")
            if failed:
                problems.append(f"Windows tests did not pass: {failed[:5]}")
    elif parts:
        problems.append("Windows test results arrived with the Rust lane off")
    return problems


def windows_inventory(path):
    """The tests a `cargo nextest list --message-format json` run would execute: (binary, test)."""
    with open(path, encoding="utf-8") as f:
        listing = json.load(f)
    return sorted((binary, name)
                  for binary, suite in listing.get("rust-suites", {}).items()
                  for name, case in suite.get("testcases", {}).items()
                  if not case.get("ignored") and (case.get("filter-match") or {}).get("status") == "matches")


def junit_rows(path):
    """(binary, test, outcome) for each test case in a nextest JUnit file."""
    import xml.etree.ElementTree as ET
    rows = []
    for case in ET.parse(path).getroot().iter("testcase"):
        tags = {child.tag for child in case}
        if "skipped" in tags:
            continue
        outcome = "fail" if tags & {"failure", "error", "flakyFailure", "rerunFailure"} else "pass"
        rows.append((case.get("classname"), case.get("name"), outcome))
    return rows


def load(reports_dir):
    lines, tmux = [], []
    for path in sorted(glob.glob(os.path.join(reports_dir, "**", "*.jsonl"), recursive=True)):
        with open(path, encoding="utf-8") as f:
            lines += [json.loads(line) for line in f if line.strip()]
    for path in sorted(glob.glob(os.path.join(reports_dir, "**", "tmux-*.json"), recursive=True)):
        with open(path, encoding="utf-8") as f:
            tmux.append(json.load(f))
    inventories = glob.glob(os.path.join(reports_dir, "**", "windows-inventory.json"), recursive=True)
    inventory = windows_inventory(inventories[0]) if len(inventories) == 1 else None
    parts = [junit_rows(path) for path in sorted(glob.glob(os.path.join(reports_dir, "**", "windows-junit-*.xml"), recursive=True))]
    return lines, tmux, (inventory, parts)


def self_test():
    listed = [("static", "Lint"), ("harness", "Counts"), ("golden", "Recorded"), ("tests", "Rust tests"), ("engine", "Parity"),
              ("grid-widths", "Widths"), ("grid-states", "States"), ("caps", "Caps"), TMUX_CHECK]

    def needs(rust, gates, macos=False, **override):
        lanes = {"always": True, "rust": rust, "gates": gates, "macos": macos}
        out = {job: {"result": "success" if lanes[lane] else "skipped"} for job, lane in JOBS.items()}
        out["changes"]["outputs"] = {"rust": str(rust).lower(), "gates": str(gates).lower()}
        for job, result in override.items():
            out[job.replace("_", "-")]["result"] = result
        return out

    plan = ["a", "b", "c", "d"]
    tmux = [{"shard": "1/2", "planned": plan, "ran": ["a", "c"]}, {"shard": "2/2", "planned": plan, "ran": ["b", "d"]}]

    def lines(groups, tmux_parts=2, status="pass"):
        out = []
        for group, check in listed:
            if group in groups:
                out += [{"group": group, "check": check, "status": status}] * (tmux_parts if (group, check) == TMUX_CHECK else 1)
        return out

    every = set(GROUPS)
    inventory = [("core::a", "t1"), ("core::a", "t2"), ("term::b", "t3")]
    win = (inventory, [[("core::a", "t1", "pass"), ("term::b", "t3", "pass")], [("core::a", "t2", "pass")]])
    nowin = (None, [])
    # (what, needs, macos, listing, report lines, tmux reports, windows, should pass)
    cases = [
        ("a full run passes", needs(True, True), False, listed, lines(every), tmux, win, True),
        ("a docs-only run passes", needs(False, False), False, listed, lines({"static"}), [], nowin, True),
        ("a gates-only run passes", needs(False, True), False, listed, lines(every - {"golden", "tests"}), tmux, nowin, True),
        ("a Rust-only run passes", needs(True, False), False, listed, lines({"static", "golden", "tests"}), [], win, True),
        ("macOS counts when expected", needs(True, True, macos=True), True, listed, lines(every), tmux, win, True),
        ("a failed job fails", needs(True, True, gate="failure"), False, listed, lines(every), tmux, win, False),
        ("a cancelled job fails", needs(True, True, windows_test="cancelled"), False, listed, lines(every), tmux, win, False),
        ("a job skipped with its lane on fails", needs(True, True, tests="skipped"), False, listed, lines(every - {"golden", "tests"}), tmux, win, False),
        ("a job run with its lane off fails", needs(False, False, build="success"), False, listed, lines({"static"}), [], nowin, False),
        ("macOS skipped when expected fails", needs(True, True, macos=False), True, listed, lines(every), tmux, win, False),
        ("a failed changes job fails", needs(True, True, changes="failure"), False, listed, lines(every), tmux, win, False),
        ("a missing check fails", needs(True, True), False, listed, lines(every - {"caps"}), tmux, win, False),
        ("a failing check fails", needs(True, True), False, listed, lines(every, status="fail"), tmux, win, False),
        ("a check reported twice fails", needs(True, True), False, listed, lines(every) + lines({"engine"}), tmux, win, False),
        ("an unlisted check fails", needs(True, True), False, listed, lines(every) + [{"group": "engine", "check": "Old", "status": "pass"}], tmux, win, False),
        ("a group gone from listing and reports fails", needs(True, True), False, [c for c in listed if c[0] != "tests"], lines(every - {"tests"}), tmux, win, False),
        ("an empty listing fails", needs(False, False), False, [], [], [], nowin, False),
        ("a missing tmux case fails", needs(True, True), False, listed, lines(every), [tmux[0], {**tmux[1], "ran": ["b"]}], win, False),
        ("a tmux case run twice fails", needs(True, True), False, listed, lines(every), [tmux[0], {**tmux[1], "ran": ["b", "c", "d"]}], win, False),
        ("a missing tmux part fails", needs(True, True), False, listed, lines(every, tmux_parts=1), tmux[:1], win, False),
        ("a filtered tmux part fails", needs(True, True), False, listed, lines(every), [tmux[0], {**tmux[1], "filter": "b"}], win, False),
        ("a tmux difference fails", needs(True, True), False, listed, lines(every), [tmux[0], {**tmux[1], "differences": 1}], win, False),
        ("a missing Windows part fails", needs(True, True), False, listed, lines(every), tmux, (inventory, win[1][:1]), False),
        ("a Windows test run twice fails", needs(True, True), False, listed, lines(every), tmux, (inventory, win[1] + [[("core::a", "t2", "pass")]]), False),
        ("a failed Windows test fails", needs(True, True), False, listed, lines(every), tmux, (inventory, [win[1][0], [("core::a", "t2", "fail")]]), False),
        ("an unlisted Windows test fails", needs(True, True), False, listed, lines(every), tmux, (inventory, win[1] + [[("core::a", "t9", "pass")]]), False),
        ("no Windows list fails", needs(True, True), False, listed, lines(every), tmux, (None, win[1]), False),
        ("Windows results with the lane off fail", needs(False, True), False, listed, lines(every - {"golden", "tests"}), tmux, win, False),
    ]
    unknown = needs(True, True)
    unknown["new-job"] = {"result": "success"}
    cases.append(("an unknown job fails", unknown, False, listed, lines(every), tmux, win, False))
    missing = needs(True, True)
    del missing["windows-cross"]
    cases.append(("a job missing from needs fails", missing, False, listed, lines(every), tmux, win, False))
    failures = 0
    for what, n, macos, ls, rl, tr, w, want in cases:
        problems = judge(n, macos, ls, rl, tr, w)
        if (not problems) != want:
            failures += 1
            print(f"ci-check self-test: {what}: got {'pass' if not problems else 'fail'}: {problems}", file=sys.stderr)
    print(f"ci-check self-test: {len(cases) - failures} of {len(cases)} pass")
    return 1 if failures else 0


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    needs = json.loads(os.environ["NEEDS"])
    macos = os.environ.get("MACOS") == "true"
    listing = subprocess.run(["checks/scripts/ci.sh", "--list"], check=True, capture_output=True, text=True).stdout
    listed = [tuple(line.split("\t", 1)) for line in listing.splitlines() if line]
    report_lines, tmux_reports, windows = load(sys.argv[1])
    problems = judge(needs, macos, listed, report_lines, tmux_reports, windows)
    jobs = ", ".join(f"{job} {needs[job]['result']}" for job in sorted(needs))
    print(f"jobs: {jobs}")
    print(f"checks reported: {len(report_lines)}; tmux parts: {len(tmux_reports)}; "
          f"Windows tests listed: {len(windows[0] or [])}, run in {len(windows[1])} part(s): {sum(len(p) for p in windows[1])}")
    for problem in problems:
        print(f"::error::{problem}")
    print("Check passed" if not problems else f"Check failed: {len(problems)} problem(s)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
