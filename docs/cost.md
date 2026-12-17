---
domain: cost
covers: ["src/usage.rs", "src/transcript_index.rs", "src/spend.rs", "src/models.rs", "assets/model-prices.json", "src/clock.rs", "src/publish.rs"]
---

# Cost accounting

spoolway records what every lane spent: tokens, cost, wall time and outcome. The record is
the ledger, in `~/.spoolway/<project>/usage.jsonl`. It holds one line per lane and one line per
command step run. A command step line carries no tokens and no cost. See
[The command steps table](eval.md#the-command-steps-table).

Each line carries `ts`, the time it was written, in UTC with a `+00:00` offset, such as
`2026-08-04T06:14:15+00:00`. A fraction of a second, when there is one, has three, six or nine
digits. spoolway reads a `ts` with a `Z` or any other offset as well.

A line written for a copy of a routine carries `routine`, the routine's id. A line for any other
task leaves it out.

A line for a task that sets `complexity:` carries that number as `complexity`. Lane lines, command
step lines and the lines the sweep banks for a lane's missed spend all carry it. A line for a task
without the key leaves it out. See [The frontmatter is spoolway's](tasks.md#the-frontmatter-is-spoolways).

## How the numbers get there

spoolway does not talk to a model. Each agent writes its own transcript with per-turn token
counts. The dispatcher names the session when it starts the lane, finds that transcript when
the lane ends, and appends one line to the ledger.

```mermaid
flowchart LR
  A[lane starts] -->|session id| B[agent writes transcript]
  B --> C[lane settles]
  C -->|read transcript| D[one line in usage.jsonl]
  D --> E[spoolway eval]
```

`pi` and `claude` accept a session id from spoolway. `codex` gets its own `$CODEX_HOME`
directory named after the id. See [Two ways to pin a session](agents.md#two-ways-to-pin-a-session).

Every launchable agent kind is metered. `spoolway agent verify <kind>` shows how a kind is
read back.

A lane's wall time is the time it spent working. The dispatcher adds it up each time it checks
the lane, about every ten seconds. Time a lane spends held for a person adds nothing. A lane
that starts and finishes between two checks still counts the seconds it ran. The count runs to
the check that sees the lane finished, so a lane of a few seconds can show up to ten seconds.

### Settled lanes

A transcript can grow after the lane is torn down. Every `spoolway eval` reads settled sessions
again and appends one line for the turns that arrived later. That line carries no `outcome`.
Lanes still running are left alone. One read walks the transcript store of
claude and pi once, and parses the ledger once, however many sessions the ledger names. codex sessions are looked up one
at a time.

A lane banked more than once still counts as one lane. `spoolway eval`
groups these lines by task, step, round and session. Tokens, cost and time are deltas against
what a lane already banked, so a settled line's zero adds nothing and `WALL` sums every line
for that lane.

### What Claude Code reports

A claude session is banked at the larger of two figures. One is the price of its assistant
turns, summed from the transcript. The other is the total Claude Code itself reports. Claude
Code appends that total to the transcript as a `cost-state` record at the end of every turn,
and the ledger lines carry it as `reported_usd`. Like `cost_usd`, each line holds only what
was new since the session's previous line, and the figure is Claude Code's own, subagents
included.

The reported total covers spend that no assistant turn records:

- the auto-mode classifier in an interactive session,
- the side calls behind WebSearch and WebFetch, and the search fee,
- the call that writes the session's title,
- the session's subagents.

Subagents are also priced from their own transcripts, so the two are never added. A lane is
banked at the larger of the reported total and the priced turns of the lane and its subagents.
A session a person ran by hand keeps its subagents as lines of their own, so its own line is
compared with the reported total less what those subagent lines price to.

The total restarts when the Claude process does. spoolway takes the last record of each run and
adds the runs together. The record can also lag the turns after it, which is why the larger
figure is used. A total that lands after a lane was banked is caught up like a late turn, as a
line with no tokens. `spoolway eval` and `unattended.max_cost_usd` read the banked figure.

One cost is still not counted. With `CLAUDE_CODE_AUTO_MODE_SERVER=0` the client runs the
auto-mode classifier itself. Those calls appear in no transcript and in no `cost-state` record,
so they are missing from the ledger. Other agent kinds report no such total.

### Directory spend

A watched directory has sessions of its own that never went through the dispatcher: a person
running `claude` or `pi` by hand inside it. See
[`[watch]`](configuration.md#watch--directories-whose-own-sessions-count-as-this-projects-spend).
Every read of the ledger sweeps those too, and banks one line per session under `dir`. The `dir`
is the most specific watched root the session ran under.

A directory line carries no `task`, `step`, `pipeline`, `agent`, `outcome`, `run` or
`pipeline_version`, because spoolway dispatched no such work. The lanes table of
`spoolway eval` skips these lines. Its directory table reads them, and reads nothing else. See
[The directory table](eval.md#the-directory-table).

A session already banked as a lane is never banked again under `dir`. A transcript that has not
changed since its last banked line is not read again.

A subagent's transcript is banked as its own session line, under its own id. `spoolway eval`
folds that line onto the session that ran it, so the directory table never shows a row for a
subagent on its own. See [The directory table](eval.md#the-directory-table).

codex sessions are not swept. Its session store records no working directory, so there is
nothing to match against a watched root.

### The transcript index

The sweep remembers what it learns about each transcript in `~/.local/state/spoolway/transcript-index`.
For each transcript path it keeps the directory the session ran in, and the size and modification
time the file had when it was last read. An unchanged transcript is not opened again. A transcript
outside every watched directory is opened once on the machine, by whichever project reads it
first. One inside a watched directory is opened once by each project that watches it.

The index also keeps the skills and the time span that `spoolway eval` shows for a session. A new
`spoolway eval` process reads these from the index, so it opens no transcript that is unchanged
since the last read. A skill read stored by a build that finds skills differently is read again.
A transcript that cannot be read is not stored.

When spoolway looks for the transcript of a session id, it checks the index first. If the index
holds a file for that id, spoolway uses it without walking the transcript store. If that file has
moved, spoolway walks the store.

A transcript counts as unchanged only while its size and modification time match the index. A
transcript that grew is read again. One that shrank or was replaced is read from the start.

The index is only a shortcut. If the file is missing or damaged, spoolway reads the transcripts
and writes a fresh one. If a project's ledger is deleted and set up again, its transcripts are
read again and banked into the new ledger. Entries for transcripts that are no longer on disk are
dropped.

### Worktree spend

A session run by hand inside one of the project's own worktrees is swept the same way as a
watched directory's own sessions. Where it lands depends on whose worktree it is.

Inside a task's own worktree, the session is not a directory line. It joins the lanes table
instead, on the step the task was on when the session started. Its tokens and cost add to that
step's row. No run, pass or block of its own is added. A held task's worktree still counts this
way, on the step it was held from.

Inside a worktree no task owns, the session is banked as a directory line on the project root's
own row, the same row the checkout itself banks under. Neither table has a row for a worktree
on its own.

A subagent started inside that session follows it: onto the same lanes row for a session in a
task's own worktree, or folded onto the same directory row otherwise. A subagent of a dispatched
lane's own session is never banked this way. That spend is banked on the lane itself, in the
same line as the lane's own turns, and a subagent that finishes after the lane settles is caught
up on the lane like any other late turn. A session a person ran by hand keeps its subagents as
lines of their own, even when a lane later resumes that session.

## Reading it

```
spoolway eval --by pipeline                    # this project, by pipeline
spoolway eval --by task                        # what each task came to
spoolway eval --by group --all                 # every project
spoolway eval --by group --project webshop     # one named project
spoolway eval --since 2026-06-01 --until 7d    # a window
```

```
PIPELINE   TASKS  PASS  BLOCKS  TURNS  CTX AVG       IN      OUT  CACHE R  CACHE W       USD      TIME
impl          41   82%       3   2410      32%    26.3k    6.39M    1.72B   32.78M    692.90   49h 12m
impl_ui       15   79%       2    890      31%    12.2k    2.95M   793.5M   15.15M    319.95   31h 00m
total         56             5   3300            38.5k    9.34M    2.51B   47.93M   1012.85   80h 12m
```

| Column | What it is |
|---|---|
| `TASKS` | Tasks that touched this row |
| `TURNS` | The model's replies in the row's lanes, subagents included |
| `CTX AVG` | The mean of the row's lanes' own peak context reading, each as a share of its model's window |
| `CTX PEAK` | Drawn under `--by task` only: the highest share of its model's window any of the task's lanes reached |
| `IN`, `OUT`, `CACHE R`, `CACHE W` | Each priced token class, summed over the row |
| `USD` | Priced spend. Blank when no lane on the row has a price. See [Pricing](#pricing). |
| `TIME` | Wall time, summed over the row |

`spoolway eval --per-task` divides the turns, each token class and the time by `TASKS`. See
[Comparing pipelines](eval.md) for the full column set, `--by` and the rest of the flags.

## Pricing

Prices are per million tokens, keyed by a glob over the model name, in `.spoolway/config.toml`:

```toml
[models."claude-opus-5"]
context_window = 1000000
input = 5.0
output = 25.0
cache_read = 0.5        # 0.1x input
cache_write_5m = 6.25   # 1.25x input
cache_write_1h = 10.0   # 2x input
prompt_cache_ttl = "1h"
```

In a glob, `*` matches any run of characters, and the glob has to match the whole model name.
`*-5` matches `claude-opus-5`, `claude-sonnet-5-5` and `claude-haiku-5-5`.

| Key | What it is |
|---|---|
| `context_window` | The model's window in tokens. `session_reuse_ctx` in the agent profile is a percentage of it. |
| `input`, `output` | USD per 1M tokens |
| `cache_read` | USD per 1M tokens read from the prompt cache |
| `cache_write_5m`, `cache_write_1h` | USD per 1M tokens written to a five-minute or one-hour cache |
| `prompt_cache_ttl` | How long a session's prompt cache is trusted to stay warm. A carried session older than this opens fresh. No limit unless you set one. `""` and `"0"` also mean no limit. |
| `compact_ctx` | Percentage of context at which a lane on this model compacts, from `1` to `100`. See [Compaction threshold](agents.md#compaction-threshold). |
| `slots`, `local` | See [`[models."<glob>"]`](configuration.md#modelsglob--what-a-model-costs-and-how-big-its-window-is) |

A model can carry one higher tier: the rates a request pays once its prompt passes a
threshold. The tier is a sub-table named `above_<N>k_tokens`, the way litellm names it, and
holds the same five rate keys in USD per 1M tokens. A row that sets its own base prices keeps
the price table's tier for the model. A row that wants other tier rates writes its own
`above_<N>k_tokens` table. When that table names the same threshold as the price table's tier,
each rate it leaves out keeps the price table's value:

```toml
[models."claude-haiku-5-5".above_100k_tokens]
input = 0.50
output = 2.50
cache_read = 0.05
cache_write_5m = 0.625
cache_write_1h = 1.00
```

A sub-table whose name does not read as `above_<N>k_tokens` loads with a note and is left out,
so the model is priced at its base rate. A second tier on the same model is refused when the
config loads. A tier rate left out with no tier at the same threshold to fill it in is unset, as
on the base entry, and a missing `cache_write_1h` falls back to the tier's `cache_write_5m`. `spoolway models`
shows a tier's rates on an indented row under its model.

### How a lane is priced

spoolway prices each turn of a transcript on its own and adds up the costs. A turn is over the
threshold when its `input + cache_read + cache_write` is more than the threshold. An over-threshold
turn is charged whole at the tier's rates, output included. Every other turn is charged at the
base rates. A model with no tier is charged at the base rates for every turn.

A ledger line also carries `tier_tokens`: the part of its `tokens` that came from over-threshold
turns, in the same shape as `tokens`. It is left out of the line when it is zero. A line with no
`tier_tokens` has no split, and `spoolway eval` prices all of it at the base rates.

A lane that has been banked before adds only the cost, `tokens` and `tier_tokens` it has not
banked yet. The `COST` column of the dispatch board shows the same cost for a running step.

A lane with a turn whose model has no price banks no cost at all. The cost is left out, not
set to zero. A claude lane that has a reported total banks at least that total, even when a
turn has no price.

Set a price from the command line:

```
spoolway config set models.'<model-glob>'.input <usd per 1M>
spoolway config set models.'<model-glob>'.above_100k_tokens.input <usd per 1M>
```

A model is priced from the first table that knows it:

| Table | Where | Matched by |
|---|---|---|
| Project | `[models]` in `config.toml` | glob |
| Refreshed | `~/.spoolway/model-prices.json`, written by `spoolway models refresh` | exact name |
| Built-in | `assets/model-prices.json`, compiled into the binary | exact name |

spoolway reads `~/.spoolway/model-prices.json` again only when the file has changed or can no longer be read.
Otherwise it prices a model from the copy it already holds.

A project row keeps the refreshed or built-in value for every field it leaves out, when those tables
know the model. See [`[models."<glob>"]`](configuration.md#modelsglob--what-a-model-costs-and-how-big-its-window-is).

A model in none of them has an unknown cost, not a free one. A project row that sets only
`prompt_cache_ttl` does not price a model. A model that no table knows stays unpriced under it. `spoolway models` lists every
model the pipelines name, its window, its rates, which table answered, and how old that table is.

A tiered model's higher rates print on an indented row under it:

```
MODEL                 WINDOW        IN       OUT   CACHE R  CACHE W5M  CACHE W1H  ...
claude-haiku-5-5       1.00M     $0.10     $0.50     $0.01      $0.12      $0.20  ...
  above 100k tokens              $0.50     $2.50     $0.05      $0.62      $1.00
```

`spoolway models --json` carries the same rates in a `tier` object on a tiered model, with the
threshold as `above_tokens`.

The built-in table is litellm's `model_prices_and_context_window.json` (MIT), cut down to the
fields above. litellm's `*_above_<N>k_tokens` fields become the tier, including the one-hour
cache write. A model litellm prices only through a `tiered_pricing` list takes its base rates
from the range that starts at zero, and its tier from the next range, when that range starts at
a whole number of thousands of tokens. A model with more than one threshold keeps its lowest.
Batch, priority, fast-mode and US-only rates are not read, so a lane that uses them is priced at
the standard rates.

`spoolway models refresh` fetches the upstream file with curl and writes the table only after
every check below passes. The built-in URL must use HTTPS and may be at most 32 MB. A URL set
in `SPOOLWAY_MODEL_PRICES_URL` is not held to either limit, so it can point at a `file://`
fixture.

| Check | Result |
|---|---|
| A rate is negative or above $100,000 per million tokens | The row is dropped and named on the `refused` line. |
| A window is above 100M tokens | The row is dropped and named on the `refused` line. |
| The refresh keeps fewer than half the rows of the table it replaces | Nothing is written. The error names both counts and the source URL. |

```
$ spoolway models refresh
  fetched  raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json
  wrote    ~/.spoolway/model-prices.json
  models   3229 priced chat rows kept, 4120 other rows dropped
  changed  12 added, 31 repriced, 3186 unchanged, 2 dropped
  tiered   274 rows carry a higher tier
  refused  1 rows out of range: example-model
```

The `refused` line appears only when a row was dropped.

`spoolway models refresh --vendor` rewrites `assets/model-prices.json` for review and commit.
It prints the written path, and the `refused` line when a row was dropped.
Every [release](releasing.md) runs it in the `prepare` step, and the release pull request
carries the diff.

`pi` prices its own transcripts and reports zero for a local model. Claude Code and codex
record no cost, so the price table answers for them, one turn at a time.

## The version a lane ran under

Each line records the `pipeline_version` its pipeline file carried when the lane started, and
what the lane reported. See [Comparing pipelines](eval.md).

## Published as CSV

`spoolway publish` writes the whole ledger as one CSV file into the shared folder named by
[`[shared] dir`](configuration.md#shared--publish-the-ledger-for-a-team). No ledger line says which
person or host wrote it, so the file adds that.

```
<dir>/<person>/<hostname>-<id>/<repo>.csv
```

`<id>` is the first four characters of `/etc/machine-id`, so two hosts cloned with one hostname still
get a folder each. A machine without that file, such as macOS, takes an id made once and kept in
`~/.spoolway/machine-id`. `<repo>` is the `origin` remote URL folded into a file name, such as
`github.com-acme-webshop`. `git@github.com:acme/webshop.git` and `https://github.com/acme/webshop`
give the same name. Any character in `<person>`, `<hostname>` or `<repo>` other than a letter, a
digit, `.`, `_` or `-` becomes `-`. No two hosts write one file, so any number can publish into one
folder.

Two checkouts of one repository on one host would name the same file, so the host keeps
`~/.spoolway/shared-claims.json` with the project home and checkout that wrote each CSV path by its real path.
A symlink or `..` that reaches one folder by two names counts as one path. Two mounts of one folder count as two.
A publish from another project home is refused before it writes anything, while the CSV or the `<repo>/` folder
is still in the share. Moving both out of the share frees the path for the next publish. A path with no
note goes to the first checkout that publishes to it.

The file has one row per ledger line. Its first three columns are:

| Column | Holds |
|---|---|
| `person` | Who publishes, from `[shared] person` or `git config user.name`. |
| `host` | The same `<hostname>-<id>` as the folder. |
| `project` | The remote URL as `github.com/acme/webshop`. |

Every key any ledger line holds is a column after them. A nested object spreads over one column per field,
so `tokens` becomes `tokens_input`, `tokens_output`, `tokens_cache_read`, `tokens_cache_write_5m`,
`tokens_cache_write_1h` and `tokens_reasoning`, and a command step's `command` becomes `command_id`
and `command_exit`. A line that lacks a key leaves its cell empty, so lane lines, command step lines
and directory lines share one header. A directory line's `dir` path is kept as it is.

The columns `ts`, `task`, `plan`, `step`, `pipeline`, `version`, `pipeline_version`, `agent`, `kind`, `model`,
`session`, `round`, `run`, `outcome`, `commit`, `dir`, `turns`, `ctx_peak`, `wall_s`, the token
columns, `cost_usd`, `reported_usd`, `blocked` and `complexity` come first when the ledger has them. Any other key follows, in the order the
ledger first shows it.

The CSV is read from `usage.jsonl` alone, and holds names, ids, counts, costs and paths. Beside
it, every finished task file in the project's `archive/` is copied as written into a folder named
like the CSV, so lane text, review findings and absolute paths leave the host too:

```
<dir>/<person>/<hostname>-<id>/<repo>/tasks/<id>.md
```

Sharing turns this on, with no key of its own, and the first publish after the upgrade copies the
whole archive. A task file is written only when the shared copy is missing or differs, so a publish
with nothing new writes none. The shared copy only grows: a task the local archive sweep deletes
stays in the share. A later task can reuse that id. Its `run:` in the front matter then differs from
the shared copy's. The publish renames the older copy to `<id>.<YYYY-MM-DD>.md`, dated by the last
dated line of its Status Log, and copies the new task to `<id>.md`. A taken dated name gets `-2`,
`-3` and so on, so nothing is overwritten. A renamed copy is not touched again.
`archive/index.jsonl` is not copied.

The project's problem log is copied as written to `<repo>/problems.log` beside the
task folder. A publish adds every local line the copy does not
already hold, in the local order, and the local trim of old lines does not remove one from the share.
A line stays in the share for `[shared] retention_days`, 180 days by default. Each publish drops
older entries from this host's copy and never copies an older local entry back.
A line still being written waits for the next publish. A project with no problem log makes no
shared one. The failed command logs are not copied.

A publish writes `<file>.tmp` and renames it over the old file, so a reader never sees half a
file. A project with no `origin` remote is not published. When the shared folder is a git clone,
the publish also commits this host's CSV and `<repo>/` folder, by path and nothing else in the clone,
and pushes them. See [`[shared]`](configuration.md#shared--publish-the-ledger-for-a-team).

## One ledger per project

Each project has its own `usage.jsonl`. Setup and dispatch note the project root in an index
under the state directory, and `--all` reads every ledger it lists. The index holds no usage.

A read or a write of the index drops any project whose checkout and whose home are both gone
from disk.
