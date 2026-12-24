# Using Loupe from an agent

Loupe can tell another program what T3 Code's agents are doing, and how they
did. That program is often a coding agent: one asked "is anything waiting on
me?", "why was that task slow?" or "which commands keep failing?". This page
lists the commands that print something a program can parse, what the fields
mean, how a failure shows up, and what the numbers can and can't support.

[AGENTS.md](../AGENTS.md) covers installing Loupe and working on its code.

## Ground rules

- Every command on this page only reads. None of them changes T3 Code's data,
  and none of them sends anything anywhere.
- Try a command with `--demo` first. It prints made-up agents in the same shape
  as the real output. Never report demo output as the person's.
- Let Loupe read T3's database. Don't open, copy or query `statev2.sqlite`
  yourself. Loupe keeps prompts, message text, tool output and reasoning out of
  its results, and a direct query doesn't.
- The output holds thread titles, model names, program names and, when you pass
  `--by-project`, project titles (never filesystem paths). Treat it as the
  person's private data. Don't put it in a public issue or send it to an
  outside service without asking.
- `loupe --version` says which release is installed. Fields can differ
  between releases, so note it when you report what Loupe said.

## Which command answers which question

| Question | Command | Prints |
| --- | --- | --- |
| Is anything running, or waiting on the person? | `loupe --status` | one line of JSON |
| Tell me each time that changes | `loupe --status --watch` | one JSON line per change, until stopped |
| What is every agent doing? | `loupe --once` | plain text, one row per agent |
| How much did agents work, and on what? | `loupe --recap --json` | JSON |
| Which tools and commands ran, and which failed? | `loupe --tools --json` | JSON |
| Where did one task's time go, or where did it stop? | `loupe --trace [ID] --json` | JSON |
| Does T3 Code send telemetry, and do the opt-outs work? | `loupe --telemetry-check --json` | JSON |

Recap and Tools cover the last full week. Add `--this-week`, `--month` or
`--this-month` for another calendar period, `--json --from TIME [--to TIME]`
for a custom half-open `[from, to)` range, and `--by-project` with `--json`
(for calendar or custom ranges) to include a per-project breakdown. `--from`
and `--to` require RFC 3339 timestamps with an explicit timezone offset (`Z` or
`±HH:MM`, such as `2026-12-15T14:00:00-08:00`); naive timestamps and date-only
strings are rejected with exit 2. When `--to` is omitted it defaults to now;
when `--to` is in the future, the effective end clamps to now with
`so_far: true`. Custom ranges span at most 366 local days, require `--json`,
cannot be combined with `--this-week`, `--month`, `--this-month`, or card size
flags, and never fall back to another period when empty (they exit 0 with empty
JSON). `--trace` without an `ID` picks the latest task. An `ID` is a run id, a
thread id, or the end of a thread id as the Tools report prints it.

Loupe reads `~/.t3/userdata/statev2.sqlite` unless `T3CODE_HOME` names another
folder or `--db PATH` names the file. `--telemetry-check` reads T3's data
folder, not the database, and refuses `--db`.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Finished. `--status` exits 0 even when it can't read the database (see `error` below), and `--telemetry-check` exits 0 whatever its verdict. |
| 1 | It couldn't read T3's data, or the `--trace` id matched nothing. The reason is on stderr. |
| 2 | The command line was wrong: an unknown option, options that don't go together, or a theme it can't use. The usage is on stderr. |

Results go to stdout and problems to stderr, so stdout is empty when a read
fails.

Piping into `head` is fine. When the reader closes the pipe early, the reports,
`--once` and `--status --watch` stop quietly with the code they would have
returned. One-shot `--status` and `--help` exit 1 with one line on stderr, as
the original app did.

## `--status`

The line the Omarchy bar widget reads. From the demo, cut to one agent:

```json
{"v":1,"running":10,"waiting":1,"failed":2,"agents":[{"title":"Plan the search index rebuild","state":"waiting","ctx":0.54,"model":"opus 5.5","family":"claude","now":"ask","openAsks":1,"estimatedAsks":0,"id":"demo-search"}],"openAsks":1,"estimatedAsks":0}
```

| Field | Meaning |
| --- | --- |
| `v` | The format's version, 1. Fields have been added under version 1, so ignore any you don't know. |
| `running` | Agents with a run in progress, queued and starting ones included. |
| `waiting` | Agents that need the person. |
| `failed` | Failures recorded across all agents in the last ten minutes. |
| `agents` | At most eight: the ones waiting first, then the running ones, newest started first in each group (then by `id`). |
| `openAsks` | Recorded questions, secret cards and link cards still open, across every agent. |
| `estimatedAsks` | Questions to the person estimated from agent replies since the person last wrote, counted once per thread. |
| `error` | Only when the database can't be read: a short reason. Every count is 0 then. |

Within each group, agents with equal or missing start times are ordered by `id`
(agents with a start time come before those without one). `failed` counts only
failures among the 8,000 most recently updated items of the last three hours;
equal timestamps resolve consistently.

Each agent in `agents`:

| Field | Meaning |
| --- | --- |
| `title` | The thread's title, cut to 80 characters. |
| `state` | `waiting` when it needs the person, otherwise its run status, such as `running`, `queued` or `starting`. |
| `ctx` | The share of its context window in use, from 0 to 1, or `null` when T3 hasn't recorded it. |
| `model` | The short model name. |
| `family` | `claude`, `openai`, `grok`, `gemini` or `other`. |
| `now` | What it's doing: `shell`, `read`, `edit`, `web`, `agent`, `ask`, `think`, `reply`, `you`, `note`, `tool` or `other`. `null` between steps. |
| `openAsks`, `estimatedAsks` | As above, for this agent. |
| `id` | The agent's stable identifier (a thread or subagent id). |

## The `--json` reports

Each report's JSON starts with `"schema": 1`. Each report has its own number.
It goes up when a field is removed or renamed, or changes meaning or unit.
Adding a field doesn't change it, so read the fields you need by name and
ignore new ones. Check `schema` before you rely on a field. [Features](features.md)
explains what each number counts.

- **Recap** (`--recap --json`): `period` (`week`, `month` or `custom`), `from`
  and `to` (inclusive local dates), `so_far` (true for a period still running),
  and hours as decimal agent hours. Two agents at work for an hour are two
  agent hours. A day outside T3's records is `null`, not zero. With
  `--by-project`, adds a trailing `by_project` array (omitted without the flag;
  `[]` when empty) where each entry carries `project_id`, `title`, `hours`,
  `split`, `runs`, `threads`, `tasks`, `models`, `lines_added`,
  `lines_removed`, `file_changes`, `runs_changing_files`, `handed`, `asks`,
  `tokens`, `compactions`, `turns_past_90`, `tool_calls`, `closed_together`,
  `commands` and `commands_failed` (omitting `by_day`, `by_hour`, `findings`
  and PR counts, which stay global at top level).
- **Tools** (`--tools --json`): the same period fields, then counts, and
  durations in milliseconds (`ms`, `busy_ms`). `commands.exits` breaks
  failures down by exit code where the provider recorded one. With
  `--by-project`, adds a trailing `by_project` array (omitted without the flag;
  `[]` when empty) where each entry carries `project_id`, `title`, `calls`,
  `ms`, `busy_ms`, `failed`, `open`, `closed_together`, `threads`,
  `without_run`, `commands`, `kinds` and `providers` (omitting `programs`,
  `tools`, `lengths` and `longest`).
- **Project buckets (`--by-project`)**: entries are ordered deterministically
  by `project_id` ascending, with the projectless bucket (`"project_id": null,
  "title": null`) last and omitted when it has no activity. Real projects keep
  their `project_id` and sanitized `title` from `projection_projects` (deleted
  project rows still resolve when present; T3's scratch project keeps its real
  `project_id` and title, such as `"No project"`). When a real project's row is
  missing or its title is blank, `title` is `null`; Loupe never reads or falls
  back to `workspace_root` or filesystem paths. Threads with a missing or blank
  `project_id` (and missing thread rows) group into the `project_id: null`
  bucket; in Tools, a native subagent whose own thread row is missing falls
  back to its parent thread's project.
- **Custom `--from`/`--to` ranges** (Recap and Tools): add a `window` object
  with the exact local RFC 3339 bounds (`from`, exclusive `to`, effective
  `until` = `min(to, now)`, `recorded_from` = `max(from, first_record)` or
  `null` when no record exists before `until`, and `bounds: "[)"`). Calendar
  weeks and months omit `window`. Custom ranges compose with `--by-project`. On
  custom ranges, `days_recorded` clips each day to `[from, until)` so a window
  before `first_record` on the same day reports `0`; Recap emits `null` in
  `by_hour` for hours outside `[from, until)`, averages partial hours over
  their covered duration, and sets `typical_day` to `null` on sub-day windows.
  - *Recap boundary attribution:* agent hours, `split`, `asks.hours`, `by_day`,
    `by_hour`, `most_at_once`, and model hours are clipped to `[from, until)`.
    `tasks`, `asks.count`, `handed`, and `tokens` are attributed by timestamp
    inside `[from, until)` (`requested_at`, ask start, handoff start, turn
    `completed_at`). Run-level counters (`runs`, `threads`, `projects`,
    `tool_calls`, `closed_together`, `commands`, `commands_failed`,
    `compactions`, `lines_added`, `lines_removed`, `file_changes`,
    `runs_changing_files`) count every run overlapping `[from, until)`.
  - *Tools boundary attribution:* a call belongs to the window if its
    `startedAt` is in `[from, until)`, with its full duration counted in that
    window. `closed_together` is classified across the full overlapping run on
    each thread before filtering calls to `[from, until)`, so pairs straddling
    a window boundary are not misreported as long calls.
- **Trace** (`--trace --json`): one task. Times such as `requested`, `ended`,
  `now` and each span's `start` and `end` are Unix times in milliseconds.
  `ended` is `null` while the task runs. `split` gives the task's time in
  milliseconds: `queue`, `model`, `tools`, `waiting` (on the person), `between`
  and `total`.
- **Telemetry Check** (`--telemetry-check --json`): `verdict` is one of `off`,
  `blocked`, `partial`, `on`, `misconfigured`, `restart_needed` or
  `unverified`. `summary` says it in a sentence. Each of `findings` has an
  `id`, a `severity`, a `message` and usually a `fix`. `source` is `demo` for
  made-up data. `network` and `writes` are always `none`.

## Reading the numbers right

- **Recorded asks and estimated asks are different things.** `openAsks` counts
  questions T3 recorded. `estimatedAsks` is a guess from the wording of agent
  replies. Say which one you mean.
- **A failed command isn't always broken.** Exit 1 from `rg` or `grep` means it
  found nothing. Only some providers record exit codes, so a provider with no
  failures on record may simply not record them.
- **`--status` is one moment.** Use `--status --watch` to follow it, or ask
  again. The widget asks every two seconds.
- **A period still running isn't comparable to a full one.** Check `so_far` and
  `days_recorded` before comparing two Recaps or two Tools reports.
- **No record isn't zero.** T3 prunes old records, and Recap marks the days it
  has none of as `null`.

## Evaluating agent work with Loupe

The reports are evidence about how agents worked, and they can back up a
review of a run, a model or a workflow.

- To see where one task's time went, use Trace's `split` and `spans`: time in
  the queue, the model thinking, tools running, and the person's replies.
- To find commands that fail often, use Tools' `programs` and
  `commands.exits`. Always give a rate with its count.
- To compare periods, use Recap: agent hours, how tasks ended, models, lines
  changed and pull requests.

What Loupe can't tell you: it never reads prompts, replies, tool output or
the content of files. It can say that a command failed and with which exit
code, but not why. It can say a task took 40 minutes, but not whether the
result was any good. Judge quality from the work itself, and use Loupe for the
when, how long and how often.
