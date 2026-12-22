# Loupe product vision

Loupe is a local, glanceable instrument for watching your [T3 Code](https://t3.codes) agents. At a glance, you should know who's working, who needs you, what's gone quiet or failing, and where the time, tokens, and disk went—and jump straight to the thread that deserves your attention.

One headless Rust core (`loupe-core`) powers every surface: the terminal dashboard (`loupe-term`), ambient watchers (the Omarchy bar widget, macOS `Loupe.app`, and Windows `loupe-tray`), and machine-readable CLI commands (`--status`, `--json`) so coding agents and scripts can inspect runs without touching `~/.t3`.

## What Loupe is not

- **Not a control plane or T3 replacement.** Loupe observes T3 Code; it does not orchestrate runs, edit `statev2.sqlite` or `settings.json`, modify worktrees, or run `git`. Explicit actions (`Enter`, `f` handoffs, `M` nudges/replies) always go through T3 Code's own links or CLI after a preview and confirmation.
- **Not a transcript viewer, prompt scraper, or quality grader.** Authentication tables, prompts, message bodies, subagent results, tool output, and reasoning text stay out of query results and caches. The narrow exceptions are explicit and bounded: a sanitized 240-character first-line command excerpt in local dashboard activity and details, allowlisted program names in Trace and Tools, and an integer-only `t3_ask_count` inside SQLite. Insights and Recap measure time, volume, and failures—never output quality.
- **Not a hosted or networked service.** Loupe makes zero network connections and sends no telemetry. Cross-machine delegation is rendered strictly from local records, and missing remote state is shown honestly.
- **Not an invasive daemon.** Installs are user-local only, need no root or administrator rights, and never edit shell profiles, `PATH`, autostart, or desktop configs unless explicitly asked.

## Product invariants

Every feature, fix, and optimization should preserve these:

1. **Private by field.** Each read projects only the allowlisted fields it needs, with a stated purpose. Sensitive content stays out of process memory at the query boundary rather than being redacted later. Tests, checks, and benchmarks use synthetic databases only—never a real `~/.t3` database. Exact field boundaries live in [CONTRIBUTING.md](../CONTRIBUTING.md#rules).
2. **Read-only on T3's data, zero network.** SQLite opens with `PRAGMA query_only`, local config reads use no-follow, size-bounded handles (`safe_file.rs`), and nothing writes outside documented user-local install paths and the opt-in report cache.
3. **Ambient cost across T3 schema churn.** Loupe is an unofficial reader of a fast-moving local database. An idle watcher should do very little; an ordinary T3 write should cost work proportional to what changed and finish well inside the two-second poll. Full reads are a recovery path, never steady state. Startup and status paths should stay affordable on large histories, and an upstream T3 migration that adds or changes an index must not change Loupe's output or force sustained full reads.
4. **Correct before fast.** When an incremental or shortcut path cannot prove its answer, it falls back to a full read instead of guessing.
5. **Calm, honest, intentional signals.** One hot color is reserved for Needs-You and failures; zeros stay quiet; motion means work is happening (`--calm` and Do Not Disturb / Focus are always respected). A broken or blind monitor never looks like a quiet one—unreadable data shows an explicit alert, never fake zeros. Any order a person can see is a deliberate product choice made from product data, never an artifact of database storage or SQLite index selection.
6. **One core, thin front ends.** Interpretation, attribution, ordering, status, and notification transitions live in `loupe-core`. Terminal, bar widget, tray, and menu bar presenters own only platform chrome and OS/terminal I/O. `loupe-core` never depends on a presenter.
7. **Evidence over claims.** Performance changes are measured on built binaries across alternating trials on synthetic workloads. Generated files come from their generators, never hand edits.

## The role of `oracle/` after 1.0

Loupe began as a TypeScript app kept in `oracle/`. It remains valuable as an independent executable regression harness, provided its three layers stay distinct:

| Layer | Examples | Authority |
| --- | --- | --- |
| **Product behavior it covers** | Core dashboard cells, keys, terminal behavior, legacy `--status` v1 fields | Binding regression floor. Changing it is a product decision: state why, update both sides together, and regenerate affected fixtures. |
| **Reader determinism** | Full, incremental, parallel, status, and reference reads agree on the same synthetic input | Equality is binding; the specific internal tie-breaker is not. Update both sides together with a regression test when tightening a query. |
| **SQLite planner accidents** | Unordered queries, index scan encounter order, unspecified tie winners | Never a contract. Fix the specification explicitly on both sides; do not emulate SQLite's planner (`EXPLAIN QUERY PLAN` matching, `INDEXED BY` pins, or reorder workarounds) to preserve an unspecified order. |

Post-1.0 features that live only in Rust—themes, Insights (Recap and Tools), Trace, Storage, Telemetry Check, handoffs, the macOS menu bar app, and the Windows tray—have no counterpart in `oracle/`. Their docs and Rust tests are the specification; do not backport them to TypeScript.

Never edit `oracle/` to make a failing check pass. Edit it only to fix an underspecified reference or to record an intentional product change.
