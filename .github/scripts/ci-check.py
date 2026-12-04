#!/usr/bin/env python3
"""The verdict of the test workflow, for the one required check, `Check`.

    ci-check.py REPORTS_DIR     judge this run (reads NEEDS, MACOS and `ci.sh --list`)
    ci-check.py --self-test     check the judging against made-up runs, then exit

It passes only when all three hold:

1. Every job ran and passed, or was skipped because its lane was off. A failed, cancelled or
   unexplained skipped job fails it, and so does a job this file does not know about.
2. Every check `checks/scripts/ci.sh --list` names for the lanes that were on passed, exactly
   once (the tmux check once per part), and nothing ran that the list does not name.
3. The parts of the tmux parity check ran every planned case exactly once between them.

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


def judge(needs, macos, listed, report_lines, tmux_reports):
    """A list of problems; empty means the run passed."""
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

    # 2. Every listed check, for the lanes that were on.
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
    return problems


def load(reports_dir):
    lines, tmux = [], []
    for path in sorted(glob.glob(os.path.join(reports_dir, "**", "*.jsonl"), recursive=True)):
        with open(path, encoding="utf-8") as f:
            lines += [json.loads(line) for line in f if line.strip()]
    for path in sorted(glob.glob(os.path.join(reports_dir, "**", "tmux-*.json"), recursive=True)):
        with open(path, encoding="utf-8") as f:
            tmux.append(json.load(f))
    return lines, tmux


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
    cases = [
        ("a full run passes", needs(True, True), False, lines(every), tmux, True),
        ("a docs-only run passes", needs(False, False), False, lines({"static"}), [], True),
        ("a gates-only run passes", needs(False, True), False, lines(every - {"golden", "tests"}), tmux, True),
        ("macOS counts when expected", needs(True, True, macos=True), True, lines(every), tmux, True),
        ("a failed job fails", needs(True, True, gate="failure"), False, lines(every), tmux, False),
        ("a cancelled job fails", needs(True, True, windows_test="cancelled"), False, lines(every), tmux, False),
        ("a job skipped with its lane on fails", needs(True, True, tests="skipped"), False, lines(every - {"golden", "tests"}), tmux, False),
        ("a job run with its lane off fails", needs(False, False, build="success"), False, lines({"static"}), [], False),
        ("macOS skipped when expected fails", needs(True, True, macos=False), True, lines(every), tmux, False),
        ("a failed changes job fails", needs(True, True, changes="failure"), False, lines(every), tmux, False),
        ("a missing check fails", needs(True, True), False, lines(every - {"caps"}), tmux, False),
        ("a failing check fails", needs(True, True), False, lines(every, status="fail"), tmux, False),
        ("a check reported twice fails", needs(True, True), False, lines(every) + lines({"engine"}), tmux, False),
        ("an unlisted check fails", needs(True, True), False, lines(every) + [{"group": "engine", "check": "Old", "status": "pass"}], tmux, False),
        ("a missing tmux case fails", needs(True, True), False, lines(every), [tmux[0], {**tmux[1], "ran": ["b"]}], False),
        ("a tmux case run twice fails", needs(True, True), False, lines(every), [tmux[0], {**tmux[1], "ran": ["b", "c", "d"]}], False),
        ("a missing tmux part fails", needs(True, True), False, lines(every, tmux_parts=1), tmux[:1], False),
        ("a filtered tmux part fails", needs(True, True), False, lines(every), [tmux[0], {**tmux[1], "filter": "b"}], False),
        ("a tmux difference fails", needs(True, True), False, lines(every), [tmux[0], {**tmux[1], "differences": 1}], False),
    ]
    unknown = needs(True, True)
    unknown["new-job"] = {"result": "success"}
    cases.append(("an unknown job fails", unknown, False, lines(every), tmux, False))
    missing = needs(True, True)
    del missing["windows-cross"]
    cases.append(("a job missing from needs fails", missing, False, lines(every), tmux, False))
    failures = 0
    for what, n, macos, rl, tr, want in cases:
        got = not judge(n, macos, listed, rl, tr)
        if got != want:
            failures += 1
            print(f"ci-check self-test: {what}: got {'pass' if got else 'fail'}: {judge(n, macos, listed, rl, tr)}", file=sys.stderr)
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
    report_lines, tmux_reports = load(sys.argv[1])
    problems = judge(needs, macos, listed, report_lines, tmux_reports)
    jobs = ", ".join(f"{job} {needs[job]['result']}" for job in sorted(needs))
    print(f"jobs: {jobs}")
    print(f"checks reported: {len(report_lines)}; tmux parts: {len(tmux_reports)}")
    for problem in problems:
        print(f"::error::{problem}")
    print("Check passed" if not problems else f"Check failed: {len(problems)} problem(s)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
