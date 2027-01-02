---
domain: dispatcher
covers: ["src/dispatch.rs", "src/mux.rs", "src/lane_alias.rs", "src/headless.rs", "src/editor.rs", "src/browser.rs", "src/lock.rs", "src/status/**", "src/tips.rs", "assets/tips.txt", "src/prompt.rs", "src/teardown.rs", "src/archive_index.rs", "src/runfiles.rs", "src/claim.rs", "src/pipeline_snapshot.rs", "src/file_stamp.rs", "src/reload.rs", "src/cut.rs", "src/claude_trust.rs", "src/collapsed_groups.rs", "src/board_view.rs"]
---

# The dispatcher

The dispatcher moves tasks through their pipelines. It uses no model. Every decision is a
lookup in a task file or in the list of live lanes.

## Running it

```
spoolway dispatch                 # runs until the queue is empty, printing a line per pass
```

`spoolway dispatch` asks herdr which pane it is running in and refuses to start outside one,
whatever flags are given:

```
$ spoolway dispatch
spoolway: open herdr and start spoolway there:

  herdr
  spoolway
```

An internal headless backend exists for automated tests only. The test harness picks it by
exporting `SPOOLWAY_TEST_BACKEND=headless`. It is not a supported runtime or an alternative to
installing herdr. See [Testing](testing.md).

One `spoolway` serves the whole project at a time: a dispatcher started with `spoolway
dispatch`, or a screen opened with bare `spoolway`. Every pass re-reads the queue, so a task
queued while a dispatcher runs is picked up on the next pass. A second `spoolway dispatch`
while either is up prints the same line and exits without drawing a board:

```
$ spoolway dispatch
dispatcher already running
```

Queueing a batch from the queue screen while another dispatcher holds the lock works the same
way: the batch is written, and the running dispatcher picks it up on its next pass. See
[`spoolway queue`](cli-reference.md#spoolway-queue).

Before the first pass, an [overrides layer](configuration.md#the-overrides-layer) screen, then
a warnings screen holding `spoolway doctor`'s cheap findings, each holds for a key, whenever
either has something to say. See [`spoolway dispatch`](cli-reference.md#spoolway-dispatch). Once
the run has taken the lock, a failure to find or open its own workspace gets a notice of its
own.

| Exit code | Meaning |
|---|---|
| 0 | The run dispatched and stopped on its own. |
| 3 | The queue was empty and no job is enabled. |
| 4 | Another dispatcher or screen already holds the project. |
| 1 | Any other error. |

### When it stops

The run stops when the queue is empty. A `paused` or `blocked` task keeps the run alive,
because it is waiting on a person. A queue file that does not parse keeps the run alive too. Each
pass names the file until it is fixed or moved out of the queue. While any job is enabled, the run also stays up on an empty
queue and prints when the next job fires. A job store that will not parse keeps the run up too.
See [Jobs](jobs.md).

An `open` hook that is still running also keeps the run up on an empty queue. The plain run
prints:

```
nothing queued
an open hook is still running — staying up to stop it at 1m if it hangs
```

The run ends on its next empty pass, once the hook has answered or been stopped.

### A dependency with no task

A queued task that names a dependency in `depends_on` with no task in the queue and none in the
archive never becomes ready. Each pass prints a problem for it, in place of `nothing to do`:

```
! `leaf` depends on `d1`, which is not a task — remove it from `depends_on` or restore the task
```

A task that is already past `queued` is not named. A dependency whose queue file does not parse
counts as a task that is still waiting, so it is not named.

`ctrl-c` stops the run the same way. A stop tears nothing down. Every worktree, pane, tab and
lane stays where it is, and the next run picks it back up. Before it exits, the run banks each
still-running lane's spend in the usage ledger and forgives that lane's launch counter, so the
next run does not treat a lane that survived the stop as a failed launch. A second `ctrl-c`
kills the process at once.

### When the lock file is lost

The run records itself in `dispatch.pid`. At the start of every pass it reads that file again.
If the file is deleted, or no longer names this run, the run prints one line and exits with code 0:

```
  ! dispatch.pid no longer names this dispatcher (pid 4711); another one holds it. stopping, so two dispatchers never work one queue.
```

The same line goes to the problem log. Under the screen it is printed without the `  ! ` prefix.

The run moves no task and stops no lane before it exits. A dispatcher that holds the lock
carries the running lanes on. Do not delete `dispatch.pid` while a dispatcher runs. A lock left
by a process that no longer exists is cleared on the next start.

### A lock left by a crashed process

Every spoolway lock is a file that names the process holding it. When that process has crashed,
the next process that needs the lock deletes the file and takes the lock. When several processes
wait for the same crashed holder's lock, exactly one of them takes it.

To do this, each process clears a dead holder's lock under a second file named `<lock>.reap`,
next to the lock. The `.reap` file is empty. It stays in place after the lock is cleared, and
nothing reads it. For the lock that stamps a checkout's id, it is `.git/spoolway-id.lock.reap`.

If a process stays stopped while it clears a dead lock, for example under `ctrl-z` or a
debugger, other processes wait for it up to their lock's usual wait. Then they give up with this
message:

```
another process has held <lock>.reap for too long while clearing a stale lock, and may be stopped. resume or stop it, then run this again.
```

A task lock reports the same case as `still held by a process clearing a stale lock`. The
dispatcher handles it like a task lock that a live process still holds.

## What a pass does

A pass reads two things: each task file's stage, and the list of live lanes. Before it reads the
queue, it deletes any half-written task file in `queue/` whose writer has stopped running.

```mermaid
flowchart TD
  A[Fire any cron job due this minute] --> B[Reconcile every task]
  B --> B1[A lane settled: read its report, move the stage]
  B --> B2[A queued task whose dependencies are archived: mark it ready]
  B --> B3[A lane that ended without reporting: remind, or escalate after three answered reminders]
  B1 & B2 & B3 --> C[Sort the ready tasks]
  C --> D[Start lanes while slots are free]
  D --> E[Fire issue-tracking hooks for tasks that arrived at queued, blocked, paused or done, and started for a queued task about to launch]
  E --> F{Draw the board. Did this pass move a task?}
  F -->|yes| A
  F -->|no| G[Wait for the next pass]
  G --> A
```

A key also answers inside a pass, not only during the wait between passes: the dispatcher checks
stdin between each task, during and between each lane start, the sweep and the archive, so a busy
run reads the keyboard at the same rate as an idle one.

Between two passes the wait is not empty. The dispatcher slices the wait into one-second
stretches and draws a frame at the top of each one, so the board redraws every second on every
target. On Linux, the dispatcher also watches the commands directory for the whole wait,
alongside the keystroke it already listens for. A file landing there, such as a background
command step finishing, ends the wait immediately and starts the next pass, which is what routes
that step. A pass also draws on the same once-a-second cadence between the checkpoints in its
own work, so the board keeps redrawing through a slow pass too.

A task that `spoolway queue unqueue` moves to the pending directory or deletes while a pass runs is dropped
by that pass. The pass does not write its task file back. It starts no command and sends no
briefing for the task, and it removes the checkout and the branch it cut for it, unless that branch
holds commits. A lane already booting for the task is stopped, and so is a worktree cut still running for it.

A model's `slots` caps lanes on that model, and a profile's `concurrency` caps lanes on that
profile. See
[`[models."<glob>"]`](configuration.md#modelsglob--what-a-model-costs-and-how-big-its-window-is).

The `slots` cap belongs to the most literal `[models]` row that sets `slots` for a model. Every
model name that gets its `slots` from the same row shares its count. With
`[models.qwen3] slots = 1`, a step on `qwen3` and a step on `local/qwen3` share one slot. A row
keyed by a glob such as `qwen3-coder*` shares its slots across all the names it matches, even
when another row also matches one of those names. A task that waits prints the row, as in
`waiting for a qwen3 slot (1/1)`. A model with no `[models]` row that sets `slots` is not capped.

Only the lane on a task's current step counts against those caps, from the pass that starts it.
A lane whose task has moved to another step counts for nothing, even while it is `Working`, the
same as a session you started by hand. Typing into one on a local model may make the server swap
weights. The footer counts lanes by the same rule.

A task with a `depends_on` is cut from its first dependency's branch. When that dependency was
[closed without a pull request](tasks.md#a-dependency-closed-without-a-pull-request), meaning it
changed nothing, the task is cut from the branch that dependency stood on. A task is always cut
from the branch of a dependency with commits, even when that dependency opened no pull request,
so a group's one pull request carries every task's commits. When the dependency's pull request has
[merged](tasks.md#a-dependency-whose-pull-request-merged), the task is cut from the branch that
pull request merged into, usually `origin/<base>`. A task without a `depends_on` is cut from
`origin/<base>` when `origin` has the base, and from the local `<base>` branch when it does
not. A `starts_from:` set in the task file wins over both. When the branch to cut from
exists nowhere, the task pauses instead, as
[A start branch that does not exist](tasks.md#a-start-branch-that-does-not-exist) describes. A task file that does not parse, or that holds an id another file holds, is skipped and named under the board. See [When it stops](#when-it-stops).

### A quiet pass

A pass in which nothing changed does little work. It starts no `git` process, and it asks herdr
for the list of agents once.

| Work | When the dispatcher does it |
|---|---|
| Load the config and write `dispatch-config.toml` | Only when `config.toml`, `overrides/config.toml` or `dispatch-config.toml` has changed |
| Write `lanes.json` | Only when the lane records differ from the file. A pass that fails still saves the records it changed |
| Ask herdr for workspaces, panes, agents and tabs | When a lane has started or ended, and at least once every 60 seconds. Every other pass asks only for the list of agents |
| Rename a tab | Only when herdr shows a name other than the one the dispatcher wants |

A lane that ends is noticed on the next pass, because the list of agents no longer shows it.
That pass also asks herdr for workspaces, panes and tabs.

### Publishing for a team

When `[shared]` names a folder, the dispatcher also publishes this host's ledger as CSV, and copies
its finished task files and its problem log, as written, into a folder beside it. Those files carry
lane text and absolute paths. The shared problem log drops lines older than `[shared] retention_days`. The first publish happens when the dispatcher starts, and then one happens every
`publish_every`, which is one hour by default. The first publish after an upgrade copies the whole
archive. With sharing off, the dispatcher never publishes.

The publish runs on a thread of its own, so a slow mount or a slow `git push` never holds up a
pass. A publish that is still running when the next interval comes is not joined by a second one.

When the dispatcher stops, it publishes once more if the ledger or the finished task files changed
since the last publish started. This covers the empty-queue stop, the ctrl-c stop and the spend
ceiling stop, so a run shorter than `publish_every` still reaches the team's share. With sharing
off, or with nothing new, the stop publishes nothing. The stop waits up to 30 seconds for a publish
that is still running, including this last one, so the last publish of a run is not cut off. A
publish that has not finished by then is left behind.

A failed publish does not stop or slow the dispatcher. The dispatcher tries again at the next
interval, and not on every pass, so an unreachable folder is asked once per interval. Each publish
writes `shared-publish.json` in the project home with the last good publish and the last failure.
`spoolway doctor` reads it. See [`[shared]`](configuration.md#shared--publish-the-ledger-for-a-team).

## What runs next

When more tasks are ready than there are free slots, the pass sorts them:

1. Fewest steps left on its pipeline first.
2. Then the group with the least work left.
3. Then the task the most other tasks wait on.

With `dispatch.priority = "group"`, the default, a task from a group that has not started yet
ranks behind every task from a group that is already running. It still takes a slot when no
running group has ready work. With `dispatch.priority = "any"` only the three rules apply.

`dispatch.priority = "reserve"` ranks tasks the same way as `group`, and also keeps a slot. A
group that has started holds one slot until its last task is archived. A task from a group that
has never run starts only while the lanes running on a cap plus the slots held on it stay below
the cap. A started group is never kept out by another group's hold. A task with no `group:` is
never kept out by a hold.

A started group holds its slot while no lane is running on its current step. That covers a
command step and the pause between two tasks of its chain. Once a lane for its current step is
listed, that lane takes the slot and the group holds nothing. The held slot is on the cap of the
first agent step the group's `on_pass` path reaches. That is the model's `slots` row when the
model has one. Otherwise it is the profile's `concurrency`, which a step with `slot: false` does
not count against. A group whose task is `paused`, `hook_failed` or `blocked` with no unblocker
lane holds nothing until it is resumed. A task kept out by a hold logs a line naming the cap and
the group that holds it. The board shows the same hold in its [footer](#footer) and in the NEXT column.

A task that reaches a command step whose id some pipeline marks `serial: true` waits there
unstarted while another task's run of that step id, on any pipeline, is going. The task's own
pipeline need not mark it. The wait is out of the sort above. Its run starts on the first pass
after that run exits, alongside whichever other ready task the sort picks first.

## What a lane is sent

A lane starts with a system prompt and a typed opening. The system prompt holds the step's
prompt file and the report contract: the exact `spoolway report` calls and what they do. It is
written to `~/.spoolway/<project>/system-prompts/<lane>.md`. `spoolway prompt contract` prints
the system prompt for a sample task.

The opening is one message naming the task file's path. A step that lists `skills:` opens with
one message per skill, in the order listed, and then that message. The first message is typed
when the lane starts. The unsent ones are saved with the lane in `lanes.json`.

A lane that is `blocked` when it starts is sent nothing, and it is not stopped. This is the case
for a Claude lane on its [trust dialog](agents.md#a-claude-lane-on-the-trust-dialog). Every
message stays in `lanes.json` until the person has answered and the lane is at its prompt.

A later pass types the next message when the lane's turn has ended. It types nothing into a
lane that is working or waiting on a permission prompt. A step with several skills therefore
takes one pass per skill to open. If herdr refuses a message, the pass shows a problem line,
keeps the message and tries again on the next pass.

## The spoolway a lane runs

Every agent lane and every command step runs the same `spoolway` as the dispatcher. The
dispatcher puts the folder that holds its own binary first on the `PATH` of each one it starts.
A `spoolway report` or `spoolway` call inside a lane therefore never reaches an older install
that comes earlier on the person's `PATH`. The `PATH` of the person's own shell is not changed.

The dispatcher works out the folder once, when it starts. It uses the folder only when the
`spoolway` file in it reports the dispatcher's own version. After `spoolway update` replaces the
binary under a running dispatcher, that file reports another version or is gone. The dispatcher
then leaves each lane's `PATH` as it is. The `settings` list on the warnings screen names the
problem. The dispatch tab of bare `spoolway` shows the same note.

```
settings
  lanes use the `spoolway` on PATH: /usr/local/bin/spoolway is version 0.14.0, not this
    dispatcher's 0.13.0. Restart the dispatcher to pick up the new install
```

Restart the dispatcher to run lanes on the new install.

## Reading the state

The dispatcher runs a pass every ten seconds. That rate is not configurable, and stays the floor
under how long a quiet run can go without a pass: a change in the commands directory
wakes the next pass sooner, as described above. A resume or `queue add` of an agent step waits out
the ten second floor. A pass that moves a task to a new stage, frees a
lane or archives a task runs the next pass at once instead of waiting for the next one. A long
run of such passes in a row eventually waits anyway.

<img src="screenshots/readme/dispatch.png" alt="the dispatcher board">

The header sits in the top-right corner of the board, on the first line of the wordmark. On a pane too narrow for both, it takes its own right-aligned row above the wordmark. On a pane too narrow for the wordmark, it stays at the left margin. A header wider than the pane is cut short with `…`.

The wordmark's spool turns once a second while a dispatcher is running, even when no task is running. With no dispatcher, it turns only while steps are still finishing.

The header names the running dispatcher's version, next to its pid. If a
`spoolway` executable on `PATH` reports a newer version, the header adds `(restart to use latest
installed version)`.
Otherwise, if a newer release is out, the header adds `(<version> available)` in
yellow, for example `v0.9.0 (0.10.0 available)`. The notice comes from npm for an npm install and
from Homebrew for a Homebrew install, which asks `brew info` and never runs `brew update`. Only a
binary that npm or Homebrew installed shows this notice. Any other binary shows `v<version>`
alone, or the restart label. The check is off when `housekeeping.update_check` is `false` or `SPOOLWAY_SKIP_VERSION_CHECK` is set.

Bare `spoolway`'s dispatch tab draws the same board, under the tab strip, from a `spoolway
dispatch` child the tab starts on `enter` and stops with the next `enter` — the tab runs no
pass itself. Its header names the pid of that child, or reads `dispatcher stopped`
with no pid once it has stopped, next to a count of the steps still working: `dispatcher stopped
· 3 steps finishing` (`1 step finishing` for one), left out once none are. The wordmark's spool
turns while that count is above zero. On `enter`, until the child's first pass is over, or the
dispatcher has started a lane or a command step, the tab covers the board with a keyless `starting dispatcher` popup. See
[`spoolway`](cli-reference.md#spoolway).

The dispatch tab opens on its last reading and refreshes. The first time it opens, it reads the
queue before it draws. Each time you come back to it, it draws the reading it last took at once
and starts a fresh one, which replaces the rows when it lands. Until then the rows can be up to
one reading old. Leaving the queue or routines tab does not wait for a reading still running.

A tab keeps its view until spoolway quits. Coming back to any tab shows its search, filters,
sort, cursor, section, and the eval tab's totals or per-task view as they were left. Every
tab but eval reads its rows again on every visit, so a change made from the command line shows.
The eval tab keeps the rows of its last read until `r` or the filter panel, as
[Comparing pipelines](eval.md) describes. A cursor past the end of a list that came back
shorter moves to its last row. The queue tab's
cursor follows its group, so it stays on that group when another group above it leaves the list.
A search that narrows a list keeps its `search:` row drawn, so a row it hides is accounted for.
Ticked rows and gates are not kept. Nothing of this is saved to disk.

`enter` over a running dispatcher stops it at once when no agent lane or command step is
running and no task is on `queued`. Scheduled jobs do not count. When at least one agent lane
or command step is running, `enter` opens the stop popup instead:

```
╭─ stop dispatching ──────────────────────────────────────────────────╮
│                                                                     │
│  no new steps will be started.                                      │
│  interrupting stops agents and commands. when resumed, agents pick  │
│  up where they left off and commands restart.                       │
│                                                                     │
│  > let running steps finish                                         │
│    interrupt them now                                               │
│                                                                     │
│  [enter] confirm   [esc] close                                      │
╰─────────────────────────────────────────────────────────────────────╯
```

`↑` and `↓` move the cursor between the two answers, and it opens on the first. `enter` on `let
running steps finish` stops the child the way `ctrl-c` does: nothing is interrupted, and every
lane keeps running. `enter` on `interrupt them now` interrupts every live agent turn and kills
every running command step first, parking each of those tasks on `paused` with a mark saying
the stop parked it, then stops the child. `esc` leaves the dispatcher running. A second `enter` while a stop is already going does
nothing: there is nothing left to ask.

When no step is running and at least one task is on `queued`, `enter` opens a different popup. It names
how many tasks are queued, because stopping the dispatcher leaves them waiting:

```
╭─ stop dispatching ───────────────────────╮
│                                          │
│  1 task is queued and will not start.    │
│                                          │
│  > stop dispatching                      │
│    keep it running                       │
│                                          │
│  [enter] confirm   [esc] close           │
╰──────────────────────────────────────────╯
```

With several tasks the line reads `3 tasks are queued and will not start.`. The cursor opens on
`stop dispatching`, and `↑` and `↓` move it. `enter` on `stop dispatching` stops the child the way
`ctrl-c` does. `enter` on `keep it running` and `esc` close the popup and leave the dispatcher
running. A task that is paused, blocked or between steps is not counted.

Starting dispatching again, from the tab or with `spoolway dispatch`, resumes every task the
stop parked, back onto the step it was on, before its first pass.

Rows are grouped by `group:`. A `▌<group>` line opens each block, and a total line closes it.
The total is the group's banked spend: every step that has settled, across every task in the
group, added up as soon as each one banks. It does not include a running step's unbanked
figures, so it can read lower than the row above it. A group with nothing banked yet closes
with no figures at all.
When the group has an issue behind it, the group name is a link to that issue. A group whose
first task stacks onto another group's own last task reads `▌<group>  after <group>`. See
[Stacking one group on another](tasks.md#stacking-one-group-on-another).

`←` collapses the cursor's group into one row, such as `▹▌checkout  ██░░░░ 1/3`. `→` on that row
expands the group again, with the cursor on its first task. `c` collapses every named group, or
expands them all when every one is already collapsed. A group queued after `c` arrives expanded.
The `no group` block cannot be collapsed. The board saves the collapsed groups in
`~/.spoolway/<project>/collapsed-groups.json`. Bare `spoolway` and `spoolway dispatch` read and write
the same file, so a group stays collapsed when spoolway restarts. A missing, empty or unreadable
file means no group is collapsed.

| Cell of the collapsed row | What it shows |
|---|---|
| TASK | `▌<group>`, a six-cell bar, and the group's archived tasks out of all of them |
| PIPELINE, STEP, STATE and the figures | The lead task's own |
| NEXT | The lead task's name, then the lead task's own NEXT |

The lead task is the first one waiting on a person (paused, blocked, `hook_failed` or `prompt`).
If none waits, it is the first running one. If none runs, it is the first queued one.

The group's total line and any `after <group>` are not drawn while it is collapsed. The `▌` sits
in the column an open group's line uses. `▹` stands in front of it, or `▸` while the cursor is on
the row. A collapsed group stays collapsed, however its tasks move, until `→` or `c` expands it. The dispatcher
removes a group from the file when it archives the group's last task. When it starts, it also removes
every group that has no task left in the queue.

The row has no task of its own, and the keys act as follows. `spoolway queue list` always prints
every row.

| Key | On a collapsed row |
|---|---|
| `o` | Opens the group's own [options menu](#options-menu), when any of its tasks sets `plan:`. Does nothing otherwise, and `[o] group options` is left off the key line. |
| `r` and `k` | Act on the lead task, wherever its NEXT names `[r]` or `[k]`. `[r] resume` shows only where `r` would act. |
| `f` | Does nothing, and `[f] focus` is left off the key line. |

[The task panel](#the-task-panel) describes the lead task and names it in its title.

### A full board

When the queue has more rows than the pane can show, the task table scrolls under the cursor, in
`spoolway dispatch` and in the dispatch tab alike. [The task panel](#the-task-panel) keeps its
rows under the table, and so do the wordmark, the column header, the slots, the jobs and the key
line. The table takes every row left between the column header and the panel.
`d` hides the panel, the slots and the jobs, and the table takes their rows too. See [Keys](#keys).

The panel is never cut short. On a pane too short for the table to show the cursor's row and its
marker beside the panel, the panel is left off whole, with no bracket line drawn. The table then
takes every row between the column header and the rule. The view keeps
the cursor's row on screen, and the total line under it when the cursor is on a group's last
task. `↑` and `↓` walk every task, so every task can be reached and seen.

The table's last row is a marker counting the tasks out of view, such as `↑ 7 tasks above · ↓ 18
tasks below`. It counts task rows only, never group lines, total lines or blank rows. A collapsed
group above or below the view adds all its tasks, as if it were expanded. One on screen adds
nothing. It names one side alone when tasks are hidden on that side only, and it is left off when
no task is hidden. On a narrow pane it shortens to `↑ 7 above · ↓ 18 below`, then to `↑ 7 · ↓ 18`.

When the view starts partway through a group, that group's `▌<group>` line is drawn on the
view's first row, in place of a task or the group's total line. A task it covers counts as
above. The cursor never lands on this line.

A pane too short for the wordmark, the footer and the key line together gives the table no rows
at all. The frame is then cut from the bottom so it never scrolls the terminal.

### The empty board

With no task on the queue, the board clears to a calm screen. The header stays in the top-right corner. The wordmark sits in the middle of the pane, with a bold greeting under it and a dim `nothing queued` under that. The pane's key line shows only `[enter]` and, inside bare `spoolway`'s dispatch tab, `[q] quit`. `[u] update config` joins it under the rule in [Keys](#keys).

```
Good afternoon, Marvin.
nothing queued
```

The greeting follows the local hour and ends in a full stop.

| Local time | Greeting |
|---|---|
| 05:00 to 11:59 | `Good morning` |
| 12:00 to 17:59 | `Good afternoon` |
| 18:00 to 21:59 | `Good evening` |
| 22:00 to 04:59 | `Working late` |

The greeting adds a comma and the first word of `git config user.name` for the board's repo. With no git, no name set or a blank value, it reads `Good afternoon.` instead. The board draws its first frame without the name and adds it within about a second. It reads the name once, when it opens.

While a dispatcher holds the lock and at least one job will fire, the busy board's [jobs row](#footer) follows `nothing queued`, after one blank row, centred. Jobs fire only inside a dispatcher's pass, so a board with no dispatcher running draws no jobs row. When a job fires and queues its routine, the board switches back to the busy layout by itself.

```
Good evening, Marvin.
nothing queued

jobs   next nightly-audit in 5h 12m · 1 more active
```

An empty board draws none of the following, and each returns once a task is on the board: the rule, the slots row and the parse warning. The keys that act on a row are left off the key line. The [`config changed` line](#the-config-changed-line) still shows while a reload has something to load, and [the tip row](#the-tip-row) shows otherwise while `dispatch.tips` is on. The wordmark turns while a dispatcher is running, and holds still otherwise.

An empty board draws no task panel, whether a dispatcher is running or not, because no task is under the cursor. The wordmark, the two lines and the jobs row are centred together. A pane too short for all of them drops the jobs row first, then the wordmark, and always keeps the two lines. Once the wordmark is gone the jobs row stays gone.

### Columns

| Column | What it shows |
|---|---|
| TASK | The task id. For a copy of a routine, the routine's name. See [Routines](planning.md#routines). |
| PIPELINE | The pipeline the task runs on. |
| STEP | The current step. For a starting task, the step the dispatcher is booting a lane for or starting as a command, ahead of the task file's own stage. For a paused row, or a blocked row no unblocker lane is working, the step the stop came from, and OUT, COST and TIME read that same step. For a `hook_failed` row, the stage the hook stopped the task on, `queued` or `done`. When the task file records no such step, the row shows `paused` or `blocked`. A task that cleanup held for a worktree off its branch reads `blocked`. `↻ <n>` is how many times the task has arrived at that step, whichever route carried it there. It appears from the second arrival on and always draws dim. |
| STATE | One of the states below. The column is always 13 characters wide, the width of `● hook failed`, so the columns to its right stay in place when a task changes state. A narrow pane sheds other columns and never narrows STATE. |
| CTX | How full the lane's context window is, as a percentage of the model's `context_window`. |
| OUT | Output tokens this step has produced. |
| COST | What this step has cost. |
| TIME | How long the lane's pane has been busy on this step. A paused or blocked row's TIME does not grow. |
| NEXT | For a running or starting task, the step it goes to on pass. For one with a scheduled pause, `→ paused after <step>`. For a queued task, what it waits on, the issue hook it is running, such as `` `started` hook running 2m (stopped at 10m)``, the worktree cut it is waiting on, such as `cutting worktree 24s (stopped at 10m)`, or that a dependency it names is not a task. Under `dispatch.priority = "reserve"`, a task that a held slot keeps out reads `<cap> slot held for group <group>`, where `<cap>` is the agent profile or, for a model's own `slots`, the model. A task that waits because the cap is full reads `waiting for a worker slot to free up`. A queued task whose first dependency was closed without a pull request reads `` based on `main`: `a-noop` closed without a pull request `` once nothing else holds it. On a stopped dispatch tab, with no dispatcher running, a queued task that would read any of those three lines reads `dispatcher is not running` instead. `spoolway queue list` never reads it. For a command step that has exited non-zero, the destination of its failure: the step's `on_fail`, or `blocked` when it names none, or `blocked` when that destination has used its `loop:` or its route leads back to a step past its `loop:`. For a paused task, the outcome the pause caught and where a resume sends it, key first: `[r] review failed → implement`; a caught pass reads `[r] → e2e`. A task parked before it ever started reads `→ queued — [r] resumes it`. A queued task, or one parked before it started, whose `gate_at:` names a step its pipeline does not define reads ``<queued or live> task `<id>` has `gate_at: <step>`, which pipeline `<pipeline>` does not define. change `gate_at:` in the task to a step `<pipeline>` has.`` One whose `gate_at:` names a command step reads ``<queued or live> task `<id>` has `gate_at: <step>`, which runs a command in pipeline `<pipeline>` — only an agent step can be held for a person. its exit is not held. change `gate_at:` in the task to an agent step, or delete it.`` A task the dispatch tab's stop popup parked reads `→ <step> — resumes when dispatching starts`. A paused task held or parked on a step its pipeline no longer defines reads ``stopped at `<step>`, which `<pipeline>` no longer defines``. A paused task whose resume has no other step to name reads `[r] resume`, or `no step named` while a dependency or its own lane is busy. A `hook_failed` task reads `[r] rerun hook  [k] skip hook`. A blocked task waiting for a person reads `[r] → <step>`, naming the step a resume sends it back to. When that step is not in the pipeline, it reads ``[r] pick a step — `<step>` is gone``. A task that cleanup held for a worktree off its branch reads `[r]` and the reason instead, such as ``[r] worktree on a detached HEAD, not `task/cart-totals`, holding commit 3f9a1c2: put the work back on `task/cart-totals` (merge or fast-forward it to 3f9a1c2) ``. Any other cleanup hold reads `[r] → done`. While a dependency or the task's own lane is busy, the row reads `→ <step>` with no key. For a lane holding a permission prompt, `press a key in pane \`<task> · <step>\``. For a Claude lane held on its trust dialog, ``trust <folder>: press Yes in pane `<task> · <step>` `` — see the `prompt` state below. NEXT never names a step the task walks past. When a pass or a resume leads onto one, NEXT names the first step after it that the task runs. |

`spoolway eval --by task` gives the task's whole bill.

### States

```mermaid
stateDiagram-v2
  [*] --> queued
  [*] --> unknown: stage: names a step the pipeline does not have
  queued --> starting: dependencies archived, slot free
  starting --> running: the lane comes up or the command starts
  starting --> queued: the boot fails
  running --> starting: step passes or fails, the next lane starts
  running --> prompt: a permission prompt in its pane
  prompt --> running: the prompt is answered
  running --> paused: gate, o then pause on the board, or the stop popup's i
  running --> blocked: a step reports a block or a budget runs out
  paused --> running: spoolway resume, or a board pause's or an Escape park's lane working again
  blocked --> running: spoolway resume
  running --> done: last step passes
  queued --> hook_failed: the queued or started hook fails
  done --> hook_failed: the done hook fails
  hook_failed --> queued: spoolway resume, after a queued or started hook
  hook_failed --> done: spoolway resume, after a done hook
  hook_failed --> queued: spoolway resume --skip-hook, after a queued or started hook
  hook_failed --> done: spoolway resume --skip-hook, after a done hook
  done --> [*]
```

| State | Meaning |
|---|---|
| `queued` | Waiting for its dependencies and a free slot. Also a task back on a step whose old lane is still open and idle, until a new lane starts. On a stopped dispatch tab, a queued task that only needs a dispatcher reads `dispatcher is not running` in NEXT. |
| `starting` | The dispatcher is booting the lane, or cutting the worktree and starting the run of a command step. herdr does not list a lane until the boot is well along. The logo turns the same as it does for `running`. |
| `running` | A lane is working the current step. The row reads `● running`. For a command step that runs with no pane, TIME shows how long it has run. |
| `prompt` | A live lane's pane is holding a permission prompt. Read fresh off the lane list every redraw, and gone the instant the prompt is answered. Not resumable: the task has not stopped. NEXT reads ``press a key in pane `<task> · <step>` ``. A Claude lane that started in a folder Claude does not trust is on Claude's trust dialog. Its NEXT names that folder from `~` instead: ``trust ~/.spoolway/shop/worktrees/login: press Yes in pane `login · implement` ``. The dispatcher reads Claude's config file once, before the lane starts, and writes nothing to it. A Yes in the pane saves trust for the lane's repo, so later lanes there start without asking. The folders a lane is granted with `--add-dir` are never named, because Claude does not ask about them. Any other prompt, the pre-approved-settings dialog included, keeps the plain line. |
| `silent` | A live lane has not answered the last reminder the dispatcher sent it. Drawn `● silent`. The task stays on its step and the lane is reminded again. A usage limit clears by itself, and the row reads `running` once the lane writes a turn. A lane that will never answer, such as a dead pane, stays silent: restart the step with `restart` in the board's options menu. See [A lane that settles without reporting](#a-lane-that-settles-without-reporting). |
| `paused` | The task's own stage is `paused`: a gate, a `pause` from the options menu or the dispatch tab's stop, or a cleanup hold met a second time. See [A worktree that is off its branch](#a-worktree-that-is-off-its-branch). |
| `hook_failed` | The task's own stage is `hook_failed`: an issue-tracking hook failed on `queued`, `started` or `done`. Drawn `● hook failed`. NEXT reads `[r] rerun hook  [k] skip hook`. |
| `waiting` | The task cannot start its step yet. NEXT names why, for example `serial: after <task>`. See [Background and headless](pipelines.md#background-and-headless). |
| `blocked` | A step reported a block, a launch failed, a fail ran into a spent `loop:`, or the dispatcher stopped a lane that ended without reporting or crossed a ceiling. Read the latest `## Status Log` entry that contains `→ blocked`, and the entries just above it, for the reason. A failed launch or a fail turned aside by a `loop:` logs its reason on the entry above. `## Blocker` holds a stop the dispatcher made. Entries above a `Cleared` line belong to a stop that is over. Cleanup also holds a task here when its worktree is off its branch or its work cannot be committed. See [A worktree that is off its branch](#a-worktree-that-is-off-its-branch). A task cut without the commits of a dependency that opened no pull request stops here before its next step. See [A task cut without its parent's commits](#a-task-cut-without-its-parents-commits). |
| `unknown` | The task file's `stage:` names a step the task's pipeline does not have. `spoolway resume <task> --stage <step>` puts it on a step the pipeline has, and the refusal says so. Or correct `stage:` in the task file. A task whose `pipeline:` is missing also reads `unknown`. NEXT says so, and the other rows are drawn as usual. The dispatcher does not start such a task. A task that names a pipeline that does not exist reads `held` instead. See `held` below. |
| `held` | The dispatcher starts nothing for the task, and other tasks run as usual. Drawn `○ held`. Two causes. The task's pipeline name belongs to both a tracked and a private pipeline, and NEXT reads ``private `<name>` clashes with the tracked one: spoolway pipeline rename <name> <new-name>``. Or the task's `pipeline:` names a pipeline that does not exist, and NEXT reads ``<name> is gone: set `pipeline:` in the task file (board: open task) to one that exists, then resume it. Branch and commits kept``. A task that is not paused or blocked ends ``it then carries on by itself`` instead, because `resume` refuses a task that is not stopped. See [`pipeline rename`](cli-reference.md#spoolway-pipeline-rename-old-new). |
| `done` | Finished and archived. The row stays, dimmed, until the whole group is done. Under the cursor, its name is pastel blue. A group with a live copy of a routine draws no `done` rows. |
| `finished` | Only on a stopped dispatch tab: a step whose lane has settled, or whose command run has exited, with nothing up to move it on. TIME stops where the board first saw it settle. NEXT reads `moves on when dispatching starts`. The same step reads `running` while a dispatcher is up, since it moves on within the pass that settles it. An open, idle lane left from an earlier visit to the step does not make a row `finished`. |

### The task panel

Under the table, the board describes the task the `▸` cursor is on. The panel moves with the
cursor, so `↑` and `↓` change the task it names. On a collapsed group's row it describes the
group's lead task. `d` hides the panel, with the slots and jobs rows, and `d` again shows it. See
[Keys](#keys).

```
 ╭─ details current selected task · cart-totals
 │  pipeline  impl_ui 1.2          stops       blocked 1× · paused 0×
 │  model     opus · effort high   complexity  42 / 100
 │  skills    rust, testing
 ╰─
```

The panel opens on a label line with the task's name in bold. A rail runs down its left edge, and
a short corner closes it. The bracket and the label are dim. The right side is left open, so the
panel does not look like one of the board's popups, which are full boxes.

The task's name is pastel blue in the panel's label and in the cursor's task row, so you can see which
row the panel describes. On a done row under the cursor the name is pastel blue too, not dim.

The fields sit in two columns, so the panel takes five lines and leaves the rest to the table.
`stops` and `complexity` sit in the right column, beside `pipeline` and `model`. A value too long
for its column ends in `…`.

The two columns need a board 77 columns wide. `spoolway dispatch` gives the board the whole pane,
so it needs a pane 77 columns wide. The dispatch tab of bare `spoolway` draws the board in a box
with a margin on each side, which take four columns, so it needs a pane 81 columns wide. On a
narrower pane the panel draws one field to a line, in seven lines:

```
 ╭─ details current selected task · cart-totals
 │  pipeline    impl_ui 1.2
 │  model       opus · effort high
 │  skills      rust, testing
 │  stops       blocked 1× · paused 0×
 │  complexity  42 / 100
 ╰─
```

Only the pane's width decides the layout. The panel keeps its height as the cursor moves, so the
table above it does not jump.

Each field line reads as follows. A value the board cannot show reads a dim dash.

| Line | Reads |
|---|---|
| `pipeline` | The task's pipeline and its `version`, such as `impl_ui 1.2`. A pipeline that sets no `version` reads `1.0`. |
| `model` | The running step's model, then `· effort <effort>`, such as `opus · effort high`. A step that sets no effort reads the model alone. |
| `run` | Takes the place of `model` for a command step. It reads the step's command on one line, with the lines of a multi-line command joined by `; `. |
| `skills` | The running step's skills, separated by commas. |
| `stops` | `blocked <n>× · paused <n>×`: how many times the task's `## Status Log` moved it to `blocked` and to `paused`. |
| `complexity` | The task's `complexity:` as `<n> / 100`. |

The `model`, `run` and `skills` lines read from the step a lane is running for the task. The
board reads that step from the pipelines the dispatcher loaded, so a private override shows. A task
with no step running, such as a queued, paused or done task, reads a dash on those lines. Its
`pipeline`, `stops` and `complexity` lines still read.

A done task's `stops` and `complexity` come from its archived task file. When that file cannot be
read, those two lines read a dash. A value too long for the pane ends in `…`.

The panel names a copy of a routine by its routine, as the TASK column does, such as
`release-spoolway` for the task `release-spoolway-8`. A board with no task under the cursor draws
no panel.

The board's popups name a copy of a routine the same way. The options menu and the `resume`,
`pause`, `restart` and `unqueue` panels put the routine's name in their title in place of `<task>`.
A panel's body still names a file by the task's id.

### The problem log

Errors from a pass go to `~/.spoolway/logs/<project>.log`. The same file gets one line for every
stop of a dispatcher. Every command start deletes the lines older than
`housekeeping.retention_days` days, and a running dispatcher does the same once a day. A line
that carries no time goes with the timed line above it. `0` keeps them all, and the warnings
screen names it under `settings`.

Every line reads `<time>  <kind>  v=<version> <fields>  <sentence>`, on one line, with two spaces
between the four parts. The kind comes from a fixed list, so logs can be counted by kind. The
fields are `key=value` pairs that name the task, step or process the line is about. The page
[The problem log](problem-log.md) gives the full shape and lists every kind.

A problem that lasts across passes is written once when it starts and once when it ends. The
dispatcher keeps the open ones in `problems-open.json` in the project home, so a restart does not
write them again.

```
2026-12-09T15:16:00.085811863+01:00  dispatcher.stopped  v=0.20.0 pid=70211  stopped: asked by the board, which was quitting; the board left before it exited
```

These are the lines a dispatcher's stop leaves. The table shows the kind, the fields and the
sentence of each. A dispatcher also writes `dispatcher.started` when it starts, and
`dispatcher.refused` when `spoolway dispatch` refuses to start. See [The problem log](problem-log.md).

| Who writes it | When | The line reads |
|---|---|---|
| The board | The dispatcher it started exits on its own. | `dispatcher.exited  v=0.20.0 pid=70211  exited with signal: 9 (SIGKILL) and said nothing`, or `dispatcher.exited  v=0.20.0 pid=70211  exited with exit status: 1, last said: <last 5 stderr lines joined by " / ">` |
| The board | `enter` on the dispatch tab stops the dispatcher. | `dispatcher.stopped  v=0.20.0 pid=70211  stopped: asked by the board (enter on the dispatch tab); it exited with exit status: 0` |
| The board | The board quits and stops the dispatcher. | `dispatcher.stopped  v=0.20.0 pid=70211  stopped: asked by the board, which was quitting; the board left before it exited` |
| A dispatcher run in a terminal | `ctrl-c` | `dispatcher.stopped  v=0.20.0 pid=70211  stopped on ctrl-c` |
| A dispatcher run in a terminal | The queue is empty. | `dispatcher.stopped  v=0.20.0 pid=70211  stopped on an empty queue: every task is done` |
| A dispatcher run in a terminal | A spend ceiling is reached. | `dispatcher.stopped  v=0.20.0 pid=70211  stopped on a spend ceiling: <the ceiling reached>` |

The board writes the line for the dispatcher it started, so a dispatcher that was killed still
leaves one. That dispatcher writes no line of its own for `ctrl-c`, an empty queue or a spend
ceiling. A lost lock writes the line shown under
[When the lock file is lost](#when-the-lock-file-is-lost).

A command step that exits non-zero and sends its task anywhere but `done` also leaves a copy of
its log in `~/.spoolway/logs/<project>/`, beside the problem log. The copy is named
`<task> · <step> · <YYYY-MM-DDTHH-MM>.log`. When two failures of one step fall in the same
minute, the second copy gets ` · 2` before `.log`, the third ` · 3`, and so on.

The task's `## Status Log` line for that failure names the copy's path, not the path under
`commands/`. The copy stays after the task is archived. The unblocker-lap line keeps its wording,
and its log is copied too. If the copy cannot be made, the reason goes to the problem log and the
line names the `commands/` path. `retention_days` deletes copies older than that many days, and
`0` keeps them all.

### Keys

The key line under the board reads `[enter] start dispatching   [o] task options   [q] quit`. It
reads `stop dispatching` while the dispatcher is running, and `q` shows only inside the dispatch
tab. The `o` pair names the row its menu acts on. It reads `[o] task options` on a task row and
`[o] group options` on a collapsed group's row. `[r] resume` joins the line, between the `enter`
pair and the `o` pair, only while the `▸` cursor sits on a row it can resume. `[f] focus` follows
it, between `[r] resume` and the `o` pair, only while the cursor's row has a pane `f` can bring
forward. `[o] group options` is left off while the cursor is on a collapsed group none of whose
tasks sets `plan:`. `[c] collapse all` follows the `o` pair while the board has a named group,
and reads `[c] expand all` while every named group is collapsed. `[d] hide details` follows the
`c` pair while the board has a task, and reads `[d] show details` while the details are hidden.
An empty board leaves it off.
`[u] update config` joins the line, after those and before `[q] quit`, only while a dispatcher
holds the lock and the `config changed` line is up. On an empty board it sits between `enter` and
`q`. It is drawn in normal text, and every other pair on the line is dim.

The `enter` pair shows only while `enter` would start or stop dispatching. While a menu, a panel
or a popup that reads keys is open, such as the stop popup, `enter` answers that instead, so the
pair leaves the key line until it closes. The `starting dispatcher` and
`successfully loaded` popups read no keys, so the pair stays under them. Once the dispatcher has
been asked to stop, `enter` does nothing until it has gone, so the pair is off the key line until
`[enter] start dispatching` replaces it.

| Key | What it does |
|---|---|
| `↑` `↓` | Move the cursor. It starts on the first row of the first group and walks every row the board draws, done ones included. If its row leaves the board, such as its group finishing, the cursor falls back to the first row with no key pressed. |
| `←` `→` | Collapse the cursor's group into one row, or expand the collapsed group under the cursor again. `↑` and `↓` stop once on a collapsed row. See [Reading the state](#reading-the-state). |
| `c` | Collapse every named group into one row, or expand them all when every one is already collapsed. A cursor on a task row of a named group moves onto that group's collapsed row. A cursor in the `no group` block stays where it is. See [Reading the state](#reading-the-state). |
| `d` | Hide [the task panel](#the-task-panel), the slots row and the jobs row, or show them again. The rule stays to close the table, and the table takes the rows they leave. The board saves the choice in `~/.spoolway/<project>/board-view.json`. Bare `spoolway` and `spoolway dispatch` read and write the same file, so the choice holds when spoolway restarts. A missing, empty or unreadable file shows the details. Does nothing on an empty board, or while a menu or a panel is open. |
| `o` | Open the options menu of the row under the cursor, or of the collapsed group under it. See [Options menu](#options-menu). |
| `f` | Bring the pane of the row under the cursor in front of you. Does nothing while `[f] focus` is not on the key line. See [Focus](#focus). |
| `r` | Open the resume picker for a paused or blocked row whose dependencies have finished. The picker lists every step the task runs, preselects the natural next step, and `enter` resumes the task there. A row parked before it ever started resumes at once with no picker. A `hook_failed` row also resumes at once and runs its hook again. See [Resume picker](#resume-picker). |
| `k` | Open the skip panel for a `hook_failed` row. Does nothing on any other row. See [Skip panel](#skip-panel). |
| `u` | Ask the running dispatcher to load every pipeline file and `config.toml` again. Does nothing while `[u] update config` is not on the key line, or while an earlier `u` is still waiting for its answer. See [Updating the config](#updating-the-config). |
| `ctrl-c` | Stop the run. |

Every menu and every panel with two or more answers lists its answers under its text, with `>` on
the cursor's row. `↑` and `↓` move the cursor, `enter` runs the answer under it, and `esc` closes it
with nothing changed. No letter answers a menu or a panel. The cursor opens on the first answer,
such as `open task` or `pause now`, and on the `(next)` step in the resume picker.

A panel with only one answer draws no answer row. It ends on its text and
`[enter] confirm   [esc] close`, and `enter` runs its one answer. The restart, skip and unqueue
panels are drawn this way, and so is the pause panel on a command step.

### Updating the config

`u` writes the same reload request as `spoolway dispatch reload` and waits for the dispatcher's
answer. See [Reloading](#reloading). The loading spool turns over the dimmed board while the
reload is asked, the same as for every other key that does work. It shows only once the wait
passes 300 ms, so a dispatcher that answers sooner goes straight to the answer. Keys typed while
the spool shows are thrown away. A dispatcher in the middle of a pass answers only once that pass
ends, so the spool can turn for some seconds.

A good reload opens this popup as soon as the answer lands. It closes by itself after one second:

```
╭─ update config ───────╮
│  successfully loaded  │
╰───────────────────────╯
```

Every other answer opens its popup once the spool is down. A refusal opens a popup that holds
the whole refusal and closes on `enter`. It ends each fix
with `press u again.`

```
╭─ reload refused ──────────────────────────────────────────────╮
│                                                               │
│  nothing changed. the run is still on what it had.            │
│                                                               │
│  fix-login: sitting on `review`, which pipeline `feature`     │
│  no longer defines                                            │
│                                                               │
│  put `review` back in feature.yml, or wait until fix-login    │
│  has left it, then press u again.                             │
│                                                               │
│  [enter] confirm                                              │
╰───────────────────────────────────────────────────────────────╯
```

```mermaid
flowchart LR
  U[u] --> W[loading spool]
  W -->|loaded| L[successfully loaded, closes after 1 s]
  W -->|refused| R[reload refused, closes on enter]
  W -->|dispatcher stopped| S[stopped before answering, closes on enter]
```

When the dispatcher stops before it answers, the popup reads `the dispatcher stopped before
answering, so nothing was reloaded. a new run loads every file as it is now.` When the dispatch
tab's own dispatcher stops, that sentence follows the reason it stopped in the exit popup. When
the answer cannot be read, the popup says the board cannot tell whether the reload loaded, and to
press `u` again if the board still shows its `config changed` line.

### Options menu

`o` opens a menu titled with the task's id, or with the routine's name for a copy of a routine. It
lists only what that row can do right now, always in this order, and the cursor opens on the first
item:

```
╭─ cart-empty-state ──────────────╮
│  > open task                    │
│    open plan                    │
│    pause                        │
│    restart                      │
│                                 │
│  [enter] confirm   [esc] close  │
╰─────────────────────────────────╯
```

| Item | Listed on | What it does |
|---|---|---|
| `open task` | Every row, `done` ones included. | Open the task file in your editor. See [Editor](#editor). |
| `open plan` | A row whose task sets `plan:` to a value that is not empty. | Open the plan page `plan:` names in your default browser. |
| `pause` | Every row but a `paused` or `done` one, a `blocked` one included. | Pause the row. Asks first if it would interrupt a running agent turn or command. See [Pause panel](#pause-panel). |
| `restart` | A row `spoolway restart` accepts. | Open the restart panel. See [Restart panel](#restart-panel). |
| `unqueue` | A `queued` row, and a `paused`, `blocked` or `hook_failed` row with no live agent lane, no unblocker lane at work and no worktree cut going. Never a running or `done` row. | Take the task, and every unstarted task that depends on it, out of the queue and write their tasks back to `~/.spoolway/<project>/pending/`. A task that has started is torn down first: its runs stop, its worktree is removed and its local `task/<id>` branch is deleted. A copy of a routine is deleted instead, when its routine file still exists. Asks first. The panel names the task and what happens to it. See [Unqueue panel](#unqueue-panel). |

So a running row lists `open task`, `pause` and `restart`. A paused row that can be resumed
lists `open task`, `restart` and `unqueue`. It is resumed with `r`. Neither lists `focus`, which
is the `f` key:

```
╭─ cart-empty-state ──────────────╮
│  > open task                    │
│    restart                      │
│    unqueue                      │
│                                 │
│  [enter] confirm   [esc] close  │
╰─────────────────────────────────╯
```

A queued row lists `open task`, `pause`
and `unqueue`, and a done row lists `open task` alone. A row whose task sets `plan:` also lists
`open plan`, directly under `open task`. A row whose task file is gone opens the menu with
`nothing to do here` over `[esc] close`.

On a collapsed group's row, `o` opens a menu titled with the group's name. It lists `open plan`
alone, and only while at least one of the group's tasks sets `plan:` to a value that is not empty.
Picking it opens every distinct page the group's tasks name, in task order. Pages that cannot open
are listed together in one `open plan` popup, and the others still open.

```
╭─ checkout ──────────────────────╮
│  > open plan                    │
│                                 │
│  [enter] confirm   [esc] close  │
╰─────────────────────────────────╯
```

`open plan` on a task reads `plan:` alone, never `source:`. The menu lists it without checking that the
page exists. Picking it starts the browser in the background, so the board keeps drawing and
nothing waits on the browser. macOS uses `open`, WSL uses `wslview` or else `explorer.exe`, and
any other Linux uses `xdg-open`. When the page is gone, or the platform's program is not on
`PATH`, a popup titled `open plan` says what went wrong and what to do, and `enter` closes it.

### Focus

`f` brings a task's pane in front of you in one key press. `[f] focus` is on the key line only
while the row under the cursor has a pane to bring forward. These rows have one:

- A row whose current step is running in a herdr pane. That is an agent step with a live lane, a
  lane waiting on you included, or a command step whose run is going in a pane. A blocked row an
  unblocker lane is working on counts as running.
- A `paused`, `blocked` or `hook_failed` row whose task still has a pane open. That is an agent
  lane, a kept one included, or a command step's pane.

`[f] focus` is never drawn under the headless backend, on a queued row, on a running row for a
kept pane or a finished step, or with no row under the cursor. With no row under the cursor, `f`
does nothing.

`f` looks the pane up with `herdr pane get <pane>`, then runs `herdr workspace focus <workspace>`,
`herdr tab focus <tab>` and `herdr pane zoom <pane> --on`, in that order, so your view moves to the
pane's workspace and tab first. On a `paused`, `blocked` or `hook_failed` row with no step
running, it is the task's open pane that started last. The pane stays zoomed until you unzoom it
in herdr.

The board reads whether the row has a pane along with the rest of each reading, so drawing the key
line makes no herdr call. `f` looks the pane up again when you press it. When the lane or the run
has ended since the last reading, it does nothing. When herdr refuses `pane get`, `workspace
focus`, `tab focus` or `pane zoom`, a popup titled `focus` shows the call and herdr's message on
an `f:` line and says the step's pane may have been closed. On a running row, a blocked row an
unblocker lane is working on included, it adds that `restart` in the options menu starts the step
again in a new pane. On any other `paused`, `blocked` or `hook_failed` row it ends there, with no
restart or resume advice:

```
╭─ focus ─────────────────────────────────────────────╮
│  f: herdr pane get w2:p3: pane w2:p3 not found      │
│                                                     │
│  The step's pane may have been closed.              │
│                                                     │
│  [enter] confirm                                    │
╰─────────────────────────────────────────────────────╯
```

A command step's pane that you closed by hand leaves its record behind, so it can still be
found, and `f` on it is refused this way. `enter` closes the popup.

On the queue screen, a group lists `open plan` when any of its tasks sets `plan:`. Picking it opens every distinct page the group's tasks name, in task order. A task on that screen does not list it. A plan row lists it too, and opens its own page. The routines pane does not list it.

`enter` runs exactly what the item names, through the same check that decided the list. A row
that changed state while the menu was open gets nothing done to it. Resume is never in the menu.
The board has no key that unqueues every task at once. Name each task to `spoolway queue unqueue
<task>` from a shell.

### Editor

`open task` runs one editor, chosen in this order. The first one that is set to something other
than blank wins.

| Order | Source |
|---|---|
| 1 | `$VISUAL` |
| 2 | `$EDITOR` |
| 3 | `vim` |

spoolway has no editor setting of its own. To use another editor, name it once in your shell
profile, for example `export VISUAL=notepad.exe`.

The same choice serves every item that opens a task file in the terminal screens. These are
`open task` on the board and on the queue screen's tasks and routines panes, and `open` on the jobs
routine picker. `spoolway config edit` and `spoolway config override` use it too. They run the
editor in the terminal, wait for it to close, and then check the file. They wait for an `.exe`
editor as well. They read only the environment and `PATH`, so they open a `config.toml` that does
not parse.

The variable may hold flags, such as `code --wait`. The task path is added at the end.

A program whose first word ends in `.exe` opens in its own window. spoolway starts it in the
background with no pane, in a session of its own, so quitting spoolway leaves it open. It starts on
every backend, the headless one included. Any other editor opens in a pane, and the headless
backend has no pane to open it in. A Windows editor set without the `.exe` suffix therefore opens
in a pane, not in its own window.

On WSL, a command whose program ends in `.exe` receives the Windows form of the path, such as
`\\wsl.localhost\Ubuntu\home\you\...`. Other commands receive the Linux path.

Some `.exe` programs want the Linux path instead. To keep it, point `$VISUAL` at a small wrapper
script whose name does not end in `.exe`. The script runs the program itself and passes the path on.
The wrapper opens in a pane, because only the `.exe` suffix makes an editor open in its own window.

`spoolway doctor` reports the choice. With `--verbose` it prints one `editor` row that names the
program, where it came from (`$VISUAL`, `$EDITOR` or the vim fallback), whether it opens its own
window, and whether paths are converted for Windows. When the setting cannot work, doctor prints a
note with the same fix the popup gives. The note covers a program that is not on `PATH` and a
missing `wslpath` on WSL. On the headless backend it also covers a terminal editor, which has no
pane to open in. It is never a failure and does not change the count of checks passed. The
warnings screen shown before a run does not include it.

`open task` refuses and starts nothing in these cases:

| Case | What the refusal says |
|---|---|
| The command has no program, such as `''` | The error says the editor command is empty and says to set `$VISUAL` or `$EDITOR` to an editor on `PATH`, or unset both to use vim. |
| The program is not on `PATH` | The error names the program and says to set `$VISUAL` or `$EDITOR` to an editor on `PATH`, or unset both to use vim. |
| `wslpath` is not on `PATH`, for an `.exe` editor on WSL | The error says to install it, or to set `$VISUAL` or `$EDITOR` to a wrapper script without the `.exe` suffix. |
| The Windows path conversion fails | The error names the task path and says why the conversion failed. |
| A terminal editor is chosen on the headless backend | The error says the backend has no pane to open a command in. |

`spoolway config edit` and `spoolway config override` refuse in the first four cases with the same
error. They print it, exit non-zero and leave the file as it was.

A refusal shows in a popup titled `open task`. The popup holds the whole error, including its fix,
and closes with `enter` alone. It appears on the board and on the queue screen's tasks and routines
panes, and the text is the same on each. The board keeps redrawing
and the dispatcher keeps running while the popup is open.

### Saving an old copy of a started task

An editor may save a copy of a task file that it opened before the task started. That copy says
`stage: queued` and has none of the keys the start wrote.

When such a save lands while the task's lane is running, the dispatcher puts the task back on the
lane's step and writes the start's keys back into the file. The lane keeps running and the step
does not start again. The text you saved stays as you saved it.

| Put back | Keys |
|---|---|
| The run and its checkout | `run`, `base_commit`, `worktree_path`, `branch`, `base`, `borrowed`, `starts_from` |
| The lane's pane | `workspace_id`, `pane_id`, `tab_id`, `spare_pane`, `launched_at` |
| The counters | `steps`, `rounds`, `arrivals`, `arrived_from`, `attempts`, `unblock_laps` |

The dispatcher adds one line to the task's Status Log, ending `they were put back`.

A save that lands while a command step runs, or in the gap between two steps after a lane has
finished, is not put back. The task starts again from its first step.

### Resume picker

`r` on a held row opens a picker titled `resume <task>`. It lists the steps of the task's pipeline in pipeline order, except `blocked` and `done`. The line above the list says where the task stopped. A blocked or paused task ends the list with a `done` row.

A step the task walks past is left out: a `first:` step when the task is not its chain's root, a `last:` step when a task above it in its group runs a `last:` step of its own, and a step its own `skip:` names. `spoolway resume --stage` refuses those steps, so the picker does not offer them. Two hidden steps are still listed. One is the step the task stopped at, so the person sees where the task is. `enter` on that row is refused unless it is also the `(next)` row. The other is the `(next)` row when a plain resume lands on a hidden step, which happens when that step has no `on_pass`.

```
paused at review — it passed

  reproduce   on fail
  review      paused
> document    on pass (next)

[enter] confirm   [esc] close
```

| Label | Meaning |
|---|---|
| `paused`, `blocked` | The step the task stopped at. |
| `on pass`, `on fail` | The steps a pass or a fail of the stopped step lands on. A route onto a hidden step is followed past it, so these name the step the task would really run next. |
| `(next)` | Where `spoolway resume <task>` sends the task, past any hidden step. The cursor starts here. After a caught `--fail`, this is the stopped step's `on fail` step. |

When a plain resume goes to `blocked` or `done`, one extra `blocked (next)` or `done (next)` row sits under the steps. When the stopped step is not in the pipeline, the header names it, no row reads `(next)`, and the cursor starts on the first step.

| Key | What it does |
|---|---|
| `↑` `↓` | Move the cursor. A long list scrolls, with `▲ n more` and `▼ n more` lines. |
| `enter` on the `(next)` row | The same as `spoolway resume <task>`. |
| `enter` on any other row | The same as `spoolway resume <task> --stage <step>`. |
| `enter` on the `done` row | The same as `spoolway resume <task> --stage done`. See [Closing a stuck task](tasks.md#closing-a-stuck-task). |
| `esc` | Close the picker and change nothing. |

The `done` row has no note and sits under the steps after a blank line. The cursor never starts on it, unless a plain resume already lands on `done`.

An `enter` the resume refuses leaves the picker open and prints the reason above the list. When the task has moved on since the picker opened, `enter` resumes nothing and says so. Press `esc` and `r` again to see where the task stands.

### Pause panel

`pause` from the options menu of a row with a running agent turn or command opens a panel titled
`pause <task>`. It names the step it would abort and lists its answers:

```
╭─ pause cart-empty-state ────────────╮
│  pausing aborts the step it is on:  │
│                                     │
│  implement    agent    2m 21s       │
│                                     │
│  > pause now                        │
│    pause when implement finishes    │
│                                     │
│  [enter] confirm   [esc] close      │
╰─────────────────────────────────────╯
```

When the board cannot route the task for an `r`, the picker lists no steps and shows the reason. Its key line offers only `esc`, which closes it.

Pausing an agent turn sends Escape to the pane. A resume picks the session back up on a step that
declares `session: true`, and opens a fresh conversation on any other step. Pausing
a command step kills the run, and the command runs again in full on resume. On a command step
the panel says so in two lines under the step: `pausing terminates the command's process.`
and `resuming restarts the command.`

`pause when <step> finishes` interrupts nothing. It writes a `gate_at` for the step the panel
named, so the named task pauses itself once that step reports, whatever it reports. The answer is
listed only on a running agent step. A running command step offers `pause now` alone, so its
panel draws no answer row and `enter` pauses at once. On a row
that already has a scheduled pause, the same answer reads `cancel the scheduled pause` and clears
it.

### Restart panel

`restart` from a row's options menu opens a panel titled `restart <task>`. The panel has one form for an agent step and one for a command step.

The agent form names the step, the lane and the session that a restart throws away. The session row is left out when the task has no session on record.

```
╭─ restart login ─────────────────────────────────────────────╮
│  step      review                                           │
│  lane      login · review                                   │
│  session   32b0d7bd — abandoned, already banked             │
│                                                             │
│  the current session is removed, a new one will be started  │
│                                                             │
│  [enter] confirm   [esc] close                              │
╰─────────────────────────────────────────────────────────────╯
```

The command form is drawn for a command step, which has no lane and no session. It names the step and the run instead. The `run` row gives how long the command has been running, and is left out when no run is going, as on a paused or blocked task. The closing sentence says the running command is stopped and started again. When no run is going, the sentence says the command is started again.

```
╭─ restart solo ──────────────────────────────────────╮
│                                                     │
│  step      build                                    │
│  run       command · 4m 12s                         │
│                                                     │
│  the running command is stopped and started again.  │
│                                                     │
│  [enter] confirm   [esc] close                      │
╰─────────────────────────────────────────────────────╯
```

| Key | What it does |
|---|---|
| `enter` | The same as `spoolway restart <task>`. |
| `esc` | Close the panel and change nothing. |

The options menu lists `restart` only for a task that `spoolway restart` accepts, judged on the pipelines the running dispatcher loaded. A queued, done or hook-held row does not list it. When those pipelines refuse the task, the panel opens with the refusal in it and `enter` restarts nothing. A restart the command refuses leaves the panel open and prints the reason under the closing sentence, above the key row. When the task has moved to another step since the panel opened, `enter` restarts nothing and says so.

### Skip panel

`k` on a `hook_failed` row opens a panel titled `skip the <event> hook?`, where `<event>` is the hook that failed. The panel says where the task goes without that hook. It has one answer, so it draws no answer row.

For a failed `done` hook the panel names the archive and the worktree removal. A line about the ticket follows when the task has a `ticket:`.

```
╭─ skip the done hook? ────────────────────────╮
│  release-spoolway is archived and its        │
│  worktree removed.                           │
│  ticket #1025 stays as it is.                │
│                                              │
│  [enter] confirm   [esc] close               │
╰──────────────────────────────────────────────╯
```

For a failed `queued` or `started` hook the panel names the step the task starts on.

| Key | What it does |
|---|---|
| `enter` | The same as `spoolway resume <task> --skip-hook`. The board prints nothing over itself. |
| `esc` | Close the panel and change nothing. The task stays on `hook_failed`. |

When the dispatcher's copy of the pipelines refuses the task, the panel opens with the refusal in it, and the step is read from the board's own copy. When no copy can place the task, `k` shows the refusal in a popup instead. A skip that is refused leaves the panel open and prints the reason above the key row. When the task is no longer held by the hook the panel named, `enter` skips nothing and says so.

### Unqueue panel

`unqueue` in the options menu opens a panel titled `unqueue <task>`. A copy of a routine puts the routine's name in the title. The panel says what happens to the task before `enter` runs it.

```
╭─ unqueue sessions ─────────────────────────────╮
│                                                │
│  sessions has a branch and a worktree.         │
│  both are deleted and cannot be recovered.     │
│                                                │
│  login is past its last: step suite.           │
│  unqueueing leaves no other task to run them.  │
│                                                │
│  3 tasks go back to:                           │
│  ~/.spoolway/shop/pending/                     │
│                                                │
│    sessions                                    │
│    profile    (depends on sessions)            │
│    settings   (depends on profile)             │
│                                                │
│  [enter] confirm   [esc] close                 │
╰────────────────────────────────────────────────╯
```

| Part of the panel | When it shows |
|---|---|
| `<task> has a branch and a worktree.` and `both are deleted and cannot be recovered.` | A task being unqueued has a worktree or a local branch. A task that ran in a borrowed checkout gets neither line. |
| `nothing has run for it yet.` or `nothing has run for these yet.` | No task being unqueued has started. |
| `<task> is past its last: step <step>.` or `<task> is past its last: steps <a>, <b>.`, then `unqueueing leaves no other task to run them.` | The task that the unqueued one depends on, in its group, is past one or more `last:` steps without having run them. A task that is `done` or archived counts as past every `last:` step. |
| `the task goes back to:` or a count of tasks that go back to the pending directory, with the tasks listed | Every task that is not a routine copy being deleted. |
| `1 routine copy is deleted:` or `<n> routine copies are deleted:`, then `the routines tab queues it again.` | A routine copy whose routine file still exists. |

The panel names a `last:` step and does nothing else about it. No task runs the step afterwards.

| Key | What it does |
|---|---|
| `enter` | Unqueue the task and every unstarted task that depends on it. A task that has started is torn down first, as `spoolway queue unqueue` does it, with or without a dispatcher running. |
| `esc` | Close the panel and change nothing. |

`spoolway queue unqueue <task>` takes the same tasks without asking. It decides
what it deleted by the same rule as the first row of the parts table above, and prints it as one
line in its own words. It prints the `last:` sentence from the third row as one line, then one line
for each task it moved. See [`spoolway queue unqueue <task>`](cli-reference.md#spoolway-queue-unqueue-task).

When anything the panel drew has changed since it opened, `enter` redraws the panel with the line `this changed since it opened, so nothing was unqueued.` and changes nothing. A task that resumed, a new unblocker lane and a different `last:` result all count. A refusal `enter` meets stays in the panel, above the key line. On a short pane the panel folds its task lists under `… and n more` before it drops anything else. The warnings, the count and the key line always show.

### Footer

A board with at least one task ends with a footer of two rows under the rule: a slots row and a jobs row.
`d` hides both rows, with [the task panel](#the-task-panel), and `d` again shows them. The rule stays
to close the table. See [Keys](#keys).

The slots row gives every agent profile its figure, `<profile> <live>/<cap>`, with ` · ` between profiles. A model with its own `slots` gets its own figure after its profile's, model name then `<live>/<cap>`. A profile with no cap reads `∞` as its cap. A profile running a pooled model reads `pi 2/3 Ornith-1.5-35B-A3B 1/2`.

Under `dispatch.priority = "reserve"`, a cap that has a held slot ends its figure with `(<n> held)`. A model's own figure carries its own count, and the profile's figure does not count it:

```
slots  claude 0/1 (1 held) · pi 1/∞ small-local 0/1 (1 held)
```

The count is the number of slots started groups hold on that cap. On a running board, the NEXT column names the group. Under `group` and `any`, no figure shows `held`.

The jobs row names the enabled job that fires next and its countdown, then how many other enabled jobs will fire:

```
jobs   next nightly-audit in 6h 48m · 1 more active
```

With no other job to fire, the row ends after the countdown. A job whose schedule never comes round is left off the row and not counted; `spoolway doctor` names it. With no job to fire, the board draws no jobs row.

On a pane too narrow for a row, the row is cut with `…` one column short of the pane's right edge, as the header is, so it never wraps.

`spoolway queue list` prints the same table from another terminal, and `spoolway lane <lane>`
shows what one lane is doing.

### The config changed line

The busy board and the empty board draw one line above the key line while a reload has something
to load. Inside the dispatch tab it is the last row of the box, with a blank row above it. It
starts with a bold `config changed:` and names the kinds of change, joined by `, `.

| Kind | Shown while |
|---|---|
| `pipelines updated` | A pipeline file differs from the copy the dispatcher loaded. |
| `config.toml updated` | `config.toml` holds a different value than the run is using for an `unattended.blocked_*` key. |

```
config changed: pipelines updated, config.toml updated
```

The line names no file or key. Press `u` to load them; see
[Editing a pipeline while it runs](#editing-a-pipeline-while-it-runs). A prompt edit adds no kind,
because each lane reads its `PROMPT.md` when it starts. With nothing to load, neither board draws
the line, and `[u] update config` is off the key line.

### The tip row

Inside the dispatch tab, the box ends on one tip from [the tip list](#the-tip-list). It is the
box's last row, with a blank row above it, on the busy board and the empty board alike. The row
reads `tip:`, the label of the tip's section, a `·` and the tip. `tip:` and the tip are drawn in
grey teal, 256-colour 109, a colour no task state uses. The label and its `·` are drawn in the
board's dim grey.

```
jobs   next nightly-audit in 5h 22m

tip: queue · "edit pipeline" moves a pending task to another pipeline.
```

The tip's row comes out of the rows the table and the task panel share, so the board is no taller
with it. On a narrow pane the tip is cut at the box's border.

A tip stays up for 30 seconds, then the next one takes its place. The board keeps its own clock,
so the tip changes whether or not a dispatcher is running. The board shuffles the list when it
opens. Every tip shows once before any tip shows again, and then the board shuffles the list
again. A new round never opens on the tip that closed the last one.

While a reload has something to load, [the `config changed` line](#the-config-changed-line) takes
the row and no tip is drawn. The board is the same height either way. Once `u` loads the change,
the tip comes back on the next redraw.

Set `dispatch.tips = false` to draw no tip row. The table and the task panel then keep that row.
An open screen reads the setting when it starts, so a change takes effect the next time you open
`spoolway`.

### The tip list

`assets/tips.txt` holds one tip per line, and it is compiled into the binary. Lines that start with `#` and blank lines are not tips.

A line in brackets, such as `[queue]`, starts a section. Every tip belongs to the section above it. The sections are `dispatch`, `tabs`, `queue`, `routines`, `overrides`, `eval`, `pipeline`, `lanes`, `stopping`, `config`, `commands` and `pull requests`.

Three rules are written at the top of the file, for whoever edits it:

- A feature gets a tip when a user cannot see what it does without digging deep into the documentation.
- A tip says what a feature does, and never names the key that runs it.
- A tip puts names in quotes, such as `"agent:"` or `"edit pipeline"`.

The board draws a tip's section label before it, so the label, the ` · ` and the tip share one row. Together they fit an 80-column terminal: a tip holds at most 66 characters less its label's length, so a `pipeline` tip holds at most 58.

No test asks for a tip per key or setting. One test fails when a tip is too long beside its label, naming the line, the label and the limit, or when it breaks the lowercase rule in [the CLI reference](cli-reference.md). A tip may hold `∞`, `↻`, `←` and `→`, and each counts as one character, as the `·` does.

## The overrides tab

Bare `spoolway`'s tab strip numbers `DISPATCH`, `QUEUE`, `ROUTINES`, `OVERRIDES` and `EVAL` from `1`
to `5`, and `4` opens the overrides tab. While the project reads a
[source folder](configuration.md#the-source-folder), one dim row under the strip reads
`setup <folder>/.spoolway`. The overrides tab sets keys in the private
[overrides layer](configuration.md#the-overrides-layer) from the screen, so a change needs no
`override` command per key. A home-mode project has no overrides tab: its whole setup already lives privately in its workspace, so there is no
checked-in file to override. Its strip numbers `DISPATCH`, `QUEUE`, `ROUTINES` and `EVAL` from `1`
to `4`, and `4` opens eval.

The tab has four sections, named in its list box's title. The open one is bracketed. The tab
opens on config the first time, and on the section it was left on after that. `→` moves the
brackets one section right, wrapping from active back to config, and `←` moves them one section
left, wrapping from config to active. They move the section only while the section is at rest.
They do nothing inside a search row or a popup.

```
╭─ [config]   pipeline   prompts   active (2) ─────────────────────────────────╮
╭─ config   [pipeline]   prompts   active (2) ─────────────────────────────────╮
╭─ config   pipeline   [prompts]   active (2) ─────────────────────────────────╮
╭─ config   pipeline   prompts   [active (2)] ─────────────────────────────────╮
```

The count on active is the number of keys in the layer: every config key, every field of every
patched pipeline step, a pipeline's `description`, `task_template` and `add_dirs`, and each prompt as one.
The [active section](#the-active-section) lists those keys, deletes them, and promotes them onto
a branch. On every section `w` opens the overrides folder. See [Opening the overrides folder](#opening-the-overrides-folder).

### The config section

The config section lists every key `spoolway config list` prints, grouped under its table. Each
key shows the value in use now, which is the tracked `config.toml` with the layer merged onto it.
The cursor starts on the first key.

A key that neither the tracked `config.toml` nor `overrides/config.toml` holds is drawn dimmed
and reads `not set`, whatever built-in default it falls back to. A key either file holds is drawn
at normal brightness, even when the file gives it its default value. A key a file sets to an
empty list or an empty string, such as `watch.dirs = []`, reads `empty`. `spoolway init` writes
almost every key, so few rows dim in a typical project: an `agents.<profile>.concurrency` the
profile leaves out, and the price and limit fields a `[models]` glob leaves out. While a note
above the list says the tracked file or the layer no longer loads, no row is dimmed. Every key
with an empty value then reads `empty`, whether or not a file holds it.

The list holds only keys that exist. A key it does not show, such as a `[models]` glob the config
has no entry for yet, is written by hand: `w` opens the overrides folder, or
`spoolway config override --set models.qwen3-coder.input=0.4` writes one key from the command line.

```
    [1] DISPATCH        [2] QUEUE        [3] ROUTINES        [4] OVERRIDES        [5] EVAL

╭─ [config]   pipeline   prompts   active (2) ─────────────────────────────────╮
│                                                                              │
│   agents.claude                                                              │
│ >   concurrency                 5                                            │
│     permission_mode             auto                                         │
│   agents.pi                                                                  │
│     concurrency                 not set                                      │
│   dispatch                                                                   │
│     lane_quiet                  15m                                          │
│     visible_lanes               3                                            │
│   watch                                                                      │
│     dirs                        empty                                        │
╰──────────────────────────────────────────────────────────────────────────────╯
 [enter] set value   [f] search   [o] options   [w] open workspace   [q] quit
```

| Key | What it does |
|---|---|
| `↑` `↓` | Move the cursor over the keys. Table headings are skipped. |
| `enter` | Open the value field of the key under the cursor. |
| `f` | Open the `search:` row at the top of the list. |
| `o` | Open the options menu of the key under the cursor. |
| `w` | Open the overrides folder. |
| `←` `→` | Move to the previous or the next section. |

The options menu is titled with the key. It offers `delete override` when the layer sets the key, and a key the layer does not set shows an empty menu. `delete override` opens a confirm popup that names the key and the file, as in [The active section](#the-active-section). `enter` removes the key from `overrides/config.toml`, and the file leaves the layer when no key is left in it. `esc` closes the popup with nothing deleted.

While the `search:` row is open the key line reads `[enter] search   [esc] cancel`. What is
typed narrows the list to the keys whose dotted name or shown value holds it, so `not set` finds
exactly the dimmed keys. `enter` keeps the results, and `esc` clears the search. After `enter`, the `search:` row stays at
the top of the list while the search narrows it. A search that
leaves no key leaves nothing for `enter` or `o` to open, so the key line drops
`[enter] set value` and `[o] options` until a key matches again. A list taller than
the screen keeps the cursor's row in view, and its last row says how many keys are out of sight,
such as `↑ 3 keys above · ↓ 6 keys below`.

`enter` on a key opens its one-line field, filled with the value in use now. On a dimmed key the
field opens empty. The `current` row reads what the list reads: the value, any override already
in the layer included, `empty`, or `not set`.

```
╭─ set dispatch.lane_quiet ────────────────────────╮
│                                                  │
│  value: 5m▏                                      │
│                                                  │
│  current   15m                                   │
│                                                  │
│  [enter] save   [esc] back                       │
╰──────────────────────────────────────────────────╯
```

`enter` in the popup writes the typed value under its key in the layer's `config.toml`, and the
list shows the new value. Text that reads as a TOML number, boolean or array is written as one,
and anything else is written as a string: `5`, `true` and `["a", "b"]` keep their type, and
`5m`, `010` and `group first` are written as strings. `enter` on an empty field writes nothing.
`esc` closes the popup with nothing written.

When the tracked `config.toml` or `overrides/config.toml` stops loading while the screen is open,
the list keeps the config the screen started with. A note at the top of the box names the file
that failed and the first line of its error, and gives the command to fix it: `spoolway config
edit` for the tracked file, `spoolway config override` for the layer. The note stays in view
while the list scrolls and goes once the file loads again.

The tab does not check the value. A value the config cannot hold is still written, and
`spoolway override list` reports it as ignored with the reason. A write that fails, such as on a layer file that does not parse, opens a
`not written` popup naming the key and the error, closed by `enter`.

### The pipeline section

The pipeline section sets one step field on many pipeline steps at once. It lists step fields,
not pipelines. Every step key but `id` is listed, under three headers. `all steps` holds the
fields every step takes, such as a route or a description. `agent steps` holds the fields only
agent steps take, and `command steps` the fields only command steps take. A field under one of
those two goes only on that kind of step, because the merge refuses anything else.
Each row names the field. A field the layer already overrides also shows `N overridden`, the
number of steps it is set on. Only the pipelines in the repo's `.spoolway/` are used. The
`blocked` step is left out, because every pipeline takes it from `[unattended]` in config.

```
╭─ config   [pipeline]   prompts   active (3) ─────────────────────────────────╮
│                                                                              │
│   all steps                                                                  │
│ >   description                                                              │
│     on_pass                                                                  │
│     on_fail                                                                  │
│     loop                                                                     │
│     last                                                                     │
│     first                                                                    │
│   agent steps                                                                │
│     model                                                                    │
│     effort                                                                   │
│     agent                                                                    │
│     prompt                                                                   │
│     session                                                                  │
│     skills                                                                   │
│     add_dirs                                                                 │
│     slot                                                                     │
│     gate                                                                     │
│   command steps                                                              │
│     run                                                                      │
│     timeout              1 overridden                                        │
│     hide                                                                     │
│     background                                                               │
│     serial                                                                   │
│                                                                              │
╰──────────────────────────────────────────────────────────────────────────────╯
 [enter] select   [f] search   [o] options   [w] open workspace   [q] quit
```

`↑` and `↓` move the cursor, and `f` opens a `search:` row that narrows the list by field name.
After `enter`, the `search:` row stays at the top of the list while the search narrows it.
A search that leaves no field drops `[enter] select` and `[o] options` from the key line until a
field matches again, since neither has a field to act on.
`w` opens the overrides folder.
`o` opens the options menu of the field under the cursor. It offers `delete override` when a pipeline patch sets the field. That removes the field from every step of every patch that sets it, after one confirm popup that names each file and key. A patch left with no keys leaves the layer.
`enter` on a field opens its step selection. It lists every pipeline with a step that takes the
field, and under each pipeline's row all of those steps. A field under `all steps` lists agent
steps and command steps together. Nothing opens or closes, so `space` on a
step selects it with one key. A pipeline's row shows only its box and its name. The box reads
`[x]` when any of its steps is selected, and `[ ]` otherwise. Each step shows the value in use now:
the tracked step with the layer merged onto it. A step that leaves the field out, or leaves it
blank, reads `not set`. Steps the layer already overrides the field on start selected.

The list opens with the `not set` steps hidden, so the steps that have a value come first. A
pipeline with no step left to show is hidden too. `h` shows the hidden steps and hides them
again. Hiding them unselects every `not set` step that was selected. A search shows the hidden
steps it matches. When no step sets the field, the list shows every step and has no `h` key. Each
time the step selection opens, the `not set` steps are hidden.

```
╭─ config   [pipeline]   prompts   active (3) ─────────────────────────────────╮
│ search: sonnet                                                               │
│                                                                              │
│   [x] bugfix                                                                 │
│         [x] reproduce            claude-sonnet-5-5                           │
│ >       [x] fix                  claude-sonnet-5-5                           │
│         [ ] fix-spec-review      claude-sonnet-5-5                           │
│         [ ] fix-code-review      claude-sonnet-5-5                           │
│         [ ] reproduce-again      claude-sonnet-5-5                           │
│         [ ] fix-gate             claude-sonnet-5-5                           │
│         [ ] document             claude-sonnet-5-5                           │
│   [ ] impl                                                                   │
│         [ ] implement            claude-sonnet-5-5                           │
│   ↓ 4 pipelines below                                                        │
╰──────────────────────────────────────────────────────────────────────────────╯
 [space] select   [a] select all   [enter] set value   [h] show not set   [esc] back
```

| Key | What it does |
|---|---|
| `space` | On a step, select or unselect that step alone. On a pipeline, select every step listed under it, or, when one of its steps is selected, clear them all. |
| `a` | Select every listed step. Pressed again once they all are, clear the selection. |
| `f` | Open the `search:` row. |
| `h` | Show the `not set` steps, or hide them again. The key line reads `[h] show not set` while they are hidden and `[h] hide not set` while they are shown. |
| `enter` | Open the value field. With no step selected it does nothing, and the key line leaves `[enter] set value` out until a step is selected. |
| `esc` | Go back to the field list. |

The search matches pipeline names, step ids and the values shown, `not set` included, so `not
set` finds every step that leaves the field out. It finds them while they are hidden too. When
`h` has them hidden, clearing the search, with `esc` or by deleting its text, hides them again and
unselects them. A step that has a value stays selected when a search leaves it out. A pipeline whose name matches lists all its
steps, and any other lists only the steps that match. `space` and `a` select only the steps the
search leaves. After `enter` leaves the search, the `search:` row stays at the top of the list
while the search narrows it.

`enter` opens the value field over the selection. It is filled with the value the selected steps
share, and empty when they differ. The `current` row shows the shared value, `not set`, or
`varies`. Under it, each pipeline names its selected steps.

```
╭─ set model on 11 steps ──────────────────────────╮
│                                                  │
│  value: claude-opus-5-5▏                         │
│                                                  │
│  current   claude-sonnet-5-5                     │
│  bugfix    reproduce, fix, fix-spec-review,      │
│            fix-code-review, reproduce-again,     │
│            fix-gate, document                    │
│  impl      implement, fix-spec-review,           │
│            fix-code-review, document             │
│                                                  │
│  [enter] save   [esc] back                       │
╰──────────────────────────────────────────────────╯
```

`enter` writes the value into the patch of every pipeline with a selected step, under
`overrides/pipelines/<name>.yml`, the same patch `spoolway pipeline override --set` writes. The
value is written as the YAML it reads as: `true` is a boolean, and `claude-opus-5-5` and `5m` are
strings. A field the patch already sets on another step, or another field on the same step, is
kept. Every patch is built before any file is written, so a patch that does not parse, or a value
that is not YAML, writes nothing at all and opens a `not written` popup with the reason. A file
that fails to write after others were written leaves those written, and opens a `written in part`
popup naming the pipelines that took the value and those that did not. `enter` closes either
popup onto the selection. `enter` on an empty field, or `esc`, goes back to the selection
with nothing written. A popup naming more pipelines than the screen has rows for ends on a line
such as `and 2 more pipelines`.

A write that goes through opens a popup with the field, how many steps in how many pipelines it
was written to, and the value it replaced. `enter` closes it onto the field list.

```
╭─ overrides written ──────────────────────────────╮
│                                                  │
│  model on 11 steps in 2 pipelines                │
│    claude-sonnet-5-5 → claude-opus-5-5           │
│                                                  │
│  [enter] close                                   │
╰──────────────────────────────────────────────────╯
```

Like the config section, the tab does not check the value. A value the merge cannot use is still
written, and `spoolway override list` reports it as ignored with the reason. When a patch stops
parsing while the screen is open, a note at the top of the box names it and the command that
drops it, `spoolway override drop <pipeline>`. That pipeline's steps then show their tracked
values.

### The prompts section

The prompts section lists every prompt in the repo's `.spoolway/prompts/`, by name. A prompt the
layer already holds a copy of reads `overridden`.

```
╭─ config   pipeline   [prompts]   active (2) ─────────────────────────────────╮
│                                                                              │
│   archivist                                                                  │
│   code-reviewer                   overridden                                 │
│   create-pr                                                                  │
│ > implementer                                                                │
│   prober                                                                     │
│   reproducer                                                                 │
│                                                                              │
╰──────────────────────────────────────────────────────────────────────────────╯
 [enter] override   [f] search   [w] open workspace   [q] quit
```

`↑` and `↓` move the cursor. `f` opens a `search:` row that narrows the list to the prompts whose
name holds what is typed, and `overridden` finds the prompts the layer holds. After `enter`, the
`search:` row stays at the top of the list while the search narrows it. A search that leaves
no prompt drops `[enter] override` from the key line until a prompt matches again.

A prompt override replaces the whole `PROMPT.md`, so the tab has no field for it and starts no
editor. `enter` on a prompt the layer does not hold writes its copy to
`overrides/prompts/<name>/PROMPT.md`, the same copy `spoolway prompt override <name>` writes, and
a popup says where it is. `enter` on a prompt the layer already holds writes nothing, so a copy
you have edited is kept, and the popup says so.

```
╭─ prompt override ────────────────────────────────╮
│                                                  │
│  wrote overrides/prompts/implementer/PROMPT.md   │
│                                                  │
│  [enter] close   [w] open workspace              │
╰──────────────────────────────────────────────────╯

╭─ prompt override ────────────────────────────────╮
│                                                  │
│  overrides/prompts/code-reviewer/PROMPT.md       │
│  already exists, nothing written                 │
│                                                  │
│  [enter] close   [w] open workspace              │
╰──────────────────────────────────────────────────╯
```

`enter` closes either popup onto the list, and `w` closes it and opens the overrides folder, where
the copy is edited by hand. A copy that cannot be written opens a `not written` popup naming the
prompt and the error, closed by `enter`.

### The active section

The active section lists every file in the layer, `config.toml` first, then the pipeline patches,
then the prompt copies. Each file's keys are listed under it. A key shows the setup's value, then
the layer's, as the layer spells it. The setup is the tracked files in the main checkout, the
ones the dispatcher reads. A worktree's own copy of them never changes what a row says. A prompt
copy replaces the whole file, so its row reads `whole file`.

```
    [1] DISPATCH        [2] QUEUE        [3] ROUTINES        [4] OVERRIDES        [5] EVAL

╭─ config   pipeline   prompts   [active (7)] ─────────────────────────────────╮
│                                                                              │
│   [ ] config.toml                                                            │
│         [ ] dispatch.lane_quiet      15m → 5m                                │
│   [ ] pipelines/bugfix.yml                                                   │
│         [ ] fix.model                claude-sonnet-5-5 → claude-opus-5-5     │
│         [ ] reproduce.model          claude-sonnet-5-5 → claude-opus-5-5     │
│   [x] pipelines/impl.yml                                                     │
│         [x] document.model           claude-sonnet-5-5 → claude-opus-5-5     │
│         [x] implement.model          claude-sonnet-5-5 → claude-opus-5-5     │
│ > [x] pipelines/impl_fast.yml                                                │
│         [x] test.timeout             45m → 90m                               │
│   [ ] prompts/code-reviewer          whole file                              │
│                                                                              │
╰──────────────────────────────────────────────────────────────────────────────╯
 [space] select   [a] select all   [o] options   [w] open workspace   [q] quit
```

A key the merge leaves out reads `ignored —` and the reason `spoolway override list` prints. The
reason wraps under the key and takes no other row. A whole file the merge leaves out, such as a
patch on a pipeline the checkout no longer has, carries the reason on its own row. A file that
does not read says so on its row, lists no keys, and can still be deleted as a whole.

```
│   [ ] config.toml                                                            │
│         [ ] dispatch.visible_lanes   ignored — setting                       │
│                                      `dispatch.visible_lanes` to `three`     │
│                                      produces an invalid config: …           │
```

A key whose value the setup already holds reads `matches the setup — o to delete`. It does
nothing, and this is how a [promoted](configuration.md#the-overrides-layer) entry shows that its
branch has merged: a promote keeps its entries in the layer until you delete them.

```
│   [ ] pipelines/bugfix.yml                                                   │
│         [ ] fix.model                matches the setup — o to delete         │
│         [ ] reproduce.model          matches the setup — o to delete         │
```

| Key | What it does |
|---|---|
| `↑` `↓` | Move the cursor over the files and keys. |
| `space` | Select the row under the cursor, or clear it. A file selects every key under it. |
| `a` | Select every file and key. A second `a` clears the selection. |
| `o` | Open the menu: `edit`, `promote selected` and `delete selected`. |
| `w` | Open the overrides folder. |
| `←` `→` | Move to the previous or the next section. |

An empty layer has no row to select and nothing for the menu to act on. Its key line reads
`[w] open workspace   [q] quit`, and `space`, `a` and `o` come back once the layer holds a file.

`enter` on the list does nothing: every row is edited through `o`, then `edit`. The menu opens
on `edit`, which always acts on the row under the cursor. The menu's title says how many keys are
selected. With nothing selected, `promote selected` and `delete selected` act on the row under
the cursor too, and the menu is titled with that row's name. `promote selected` comes after
`edit`, and only when every selected key belongs to a fully selected file: a promote writes whole
files, so on part of a file it would write keys you did not select.

```
╭─ 3 selected ─────────────────────────╮
│                                      │
│  > edit                              │
│    promote selected                  │
│    delete selected                   │
│                                      │
│  [enter] confirm   [esc] close       │
╰──────────────────────────────────────╯
```

`delete selected` opens one confirm popup that names every file and key it deletes. `enter` deletes
them and `esc` closes the popup with nothing deleted.

```
╭─ delete these overrides ─────────────────────────╮
│                                                  │
│  3 keys in 2 files                               │
│                                                  │
│  pipelines/impl.yml        document.model        │
│                            implement.model       │
│  pipelines/impl_fast.yml   test.timeout          │
│                                                  │
│  [enter] confirm   [esc] close                   │
╰──────────────────────────────────────────────────╯
```

`delete selected` removes the selected keys from each file with one write, and a file left with
no keys leaves the layer. A selected prompt copy goes as a whole. To empty the layer, press `a`
to select everything, then `delete selected`. A delete that fails on one file stops there. The
files before it are already changed, so a `deleted in part` popup names them and the files left
as they were. A delete that fails on its first file opens a `not deleted` popup instead. `enter`
closes either.

`edit` on a config key opens the same value field the config section opens. `edit` on a
pipeline key opens a `set <key> in <pipeline>` field, filled with the value in use now, and
writes what is typed into that one key, read as YAML the way `spoolway pipeline override --set`
reads it. `enter` on an empty field writes nothing, and `esc` closes the field.

`edit` on a file row, such as `config.toml` or `pipelines/impl.yml`, or on a prompt copy, opens
that file in the layer in your editor: `$VISUAL`, else `$EDITOR`, else `vim`, as every open on
the board picks it. The editor saves in its own pane or window, so the section reads the layer
again on the next key you press, and the list then shows whatever the file holds. When the
editor cannot start, a `not opened` popup names the file and why, and `enter` closes it.

```
╭─ not opened ─────────────────────────────────────────╮
│                                                      │
│  prompts/code-reviewer was not opened: `nano` is     │
│  not on PATH — set $VISUAL or $EDITOR to an editor   │
│  on PATH, or unset both to use vim                   │
│                                                      │
│  [enter] confirm                                     │
╰──────────────────────────────────────────────────────╯
```

#### Promoting from the tab

`promote selected` writes the selected files into the tracked setup of a branch you pick, as
`spoolway override promote` does in that branch's checkout. It opens a branch picker first. The
picker lists local branches and `origin`'s in one list, sorted by name. A branch only `origin`
has carries `origin`. Task branches are left out, and the default branch stays. The picker
fetches `origin` as it opens. It shows a `fetching origin…` row until the fetch ends, then lists
the branches. `esc` closes the picker while the fetch runs.

```
╭─ promote pipelines/bugfix.yml to ────────────────────────╮
│  search: ▏                                               │
│                                                          │
│    fetching origin…                                      │
│                                                          │
│  [enter] pick   [f] search   [esc] close                 │
╰──────────────────────────────────────────────────────────╯
```

A fetch that fails, offline or with `origin` out of reach, lists the branches the last fetch saw.
Rows above the list give git's reason, such as `fetch failed: Could not resolve host: github.com.
showing the last fetch's branches. esc and reopen to try again.` The fetch asks for no
credentials, and one still running after 30 seconds is stopped. When the fetch works but the
branches cannot be read afterwards, a row reads `branches not read again: <reason>. showing the
branches from before the fetch. esc and reopen to try again.` A checkout with no `origin`
lists its branches at once. `f` searches the list, and `esc` closes the picker.

```
╭─ promote pipelines/bugfix.yml to ────────────────────────╮
│  search: ▏                                               │
│                                                          │
│    ↑ 10 branches above                                   │
│  > feature/config-update                                 │
│    feature/github-issues                                 │
│    fix/rehearsal-skips-homebrew                          │
│    fix/release-verify-npm-lag                            │
│    main                                                  │
│    release-fix/release-spoolway-3                        │
│    release-fix/v0.14.0-macos                   origin    │
│    ↓ 4 branches below                                    │
│                                                          │
│  [enter] pick   [f] search   [esc] close                 │
╰──────────────────────────────────────────────────────────╯
```

`enter` on a branch opens a confirm popup. It names the folder written, the branch, each file and
each key with the value written, and says the change is not committed. A branch already checked
out somewhere, in the main checkout or a worktree, is written in that checkout. Any other branch
first gets a worktree beside the main checkout, at `<parent of the checkout>/<checkout
name>-<branch>`, each `/` in the branch written as `-`. A branch only `origin` has gets a local
branch tracking `origin`'s there.

```
╭─ promote pipelines/bugfix.yml ───────────────────────────╮
│                                                          │
│  makes a worktree for feature/config-update at           │
│    ~/dev/project/spoolway-feature-config-update          │
│  and writes .spoolway/pipelines/bugfix.yml there,        │
│  not committed                                           │
│                                                          │
│    fix.model               claude-opus-5-5               │
│    reproduce.model         claude-opus-5-5               │
│                                                          │
│  the overrides stay in the layer until you delete them   │
│                                                          │
│  [enter] confirm   [esc] close                           │
╰──────────────────────────────────────────────────────────╯
```

`enter` makes the worktree when one is needed, then writes the files, and a `promoted` popup says
where. Nothing is committed: commit the change on that branch and open a pull request for it. The
layer keeps every promoted entry, so dispatch keeps the new values until the branch merges. Each
entry then reads `matches the setup`, and you can delete it.

Nothing is written when the worktree cannot be made, such as when a folder is already in its
place. A `not promoted` popup then gives git's error and the path. A checkout that `spoolway
override promote` would refuse is refused here in the same words: a lane's worktree, one on a
detached HEAD, or a branch with no `.spoolway/` of its own. A branch with no `.spoolway/` is
refused before any worktree is made.

Nothing is written, either, when the checkout no longer has the branch out by the time you press
`enter`, such as after a `git switch` there. The popup names the branch it has out now. A
worktree whose folder was deleted is still listed by git until it is pruned. Picking its branch
says so and asks you to run `git worktree prune` and promote again. A worktree inside the main
checkout's folder is refused too, since spoolway reads it as the main checkout. The popup names
the `git worktree move` that puts it beside the main checkout instead.

A project in home mode keeps its setup in its workspace, which no branch carries. `promote
selected` refuses there before the picker opens, and names the `spoolway override promote`
command for each file, which writes the workspace's setup.

### Opening the overrides folder

`w` on every section, and in both prompt popups, opens the overrides folder: the one on the
`overrides:` line of `spoolway config path`. A project that has overridden nothing has no such
folder, so `w` creates it empty first. An empty folder still reads as no overrides, to `spoolway
override list` and to the dispatch tab alike.

The folder opens in the file manager. macOS runs `open`, which opens it in Finder. WSL runs
`explorer.exe`. Other Linux runs `xdg-open`, and only when `DISPLAY` or `WAYLAND_DISPLAY` is set,
since with no display it cannot show anything.

When none of these can start and the board runs inside herdr, a shell pane splits beside the
board's own pane, starts in the folder and takes focus.

```
╭─ config  pipeline  [prompts]  active (2) ───╮ │ $ pwd
│                                             │ │ /home/marvin/.spoolway/
│   archivist                                 │ │ spoolway-1axtn7/overrides
│   create-pr                                 │ │ $ ls
│ > implementer                               │ │ prompts
│                                             │ │ $ ▏
╰─────────────────────────────────────────────╯ │
 [enter] override   [f] search   …              │
```

Outside herdr, the `open workspace` popup says why the folder could not be opened and gives its
path, for you to open yourself. `enter` closes it.

```
╭─ open workspace ─────────────────────────────────────────╮
│                                                          │
│  w: could not open the overrides folder: no display is   │
│  set, and the board is not running inside herdr.         │
│  open this folder yourself:                              │
│  /home/marvin/.spoolway/spoolway-1axtn7/overrides        │
│                                                          │
│  [enter] close                                           │
╰──────────────────────────────────────────────────────────╯
```

## Editing a pipeline while it runs

The dispatcher reads the pipelines when it starts and when a [reload](#reloading) is requested.
Configuration is reloaded whenever its files change, with a few exceptions; see the end of this
section. Right after it takes the project's lock, and after each good reload, it writes a copy of
what it loaded to `<home>/dispatch-pipelines.json`. The copy also records the run's
`unattended.blocked_*` values and the folder the setup was read from. A lane whose project's main
checkout has no `.spoolway/` reads its setup from that folder, so a reload moves the lane with
the dispatcher. A dispatcher that starts later replaces that copy.

While a dispatcher is running, these commands route a task on that copy and not on the files:

- `spoolway report`
- `spoolway resume` and `spoolway queue resume`
- `spoolway queue route`
- `spoolway restart`
- the `r` picker and `restart` in the board's options menu
- `spoolway queue add`
- the NEXT column of the board and of `spoolway queue list`

Each reads only the pipelines its own tasks name. With no dispatcher running, they read the
pipeline files.

`spoolway queue route`, `spoolway queue list` and the board therefore name the step that
`spoolway resume` takes. A task whose pipeline file was added since the dispatcher started shows
as `unknown`, with NEXT telling you to restart the dispatcher. A task whose pipeline no file
defines shows as `held`, with the line from [States](#states) that names the way out. While a dispatcher runs,
`spoolway queue list` still answers when a pipeline file does not parse.

An edit to a pipeline file changes nothing until the dispatcher restarts or reloads. A pipeline
override follows the same rule: `spoolway pipeline override` writes a patch file, and the running
dispatcher uses it only after a restart or a reload. `spoolway pipeline check` names each
pipeline file or override patch that differs from the loaded copy. The board's
[`config changed` line](#the-config-changed-line) says when pipelines or config keys differ, and
its `u` key reloads them. These commands and the board read the copy, each pipeline file and
`config.toml` again only when its size, modification time, inode or change time is different. They
list each pipeline folder every time, so an added or removed pipeline file shows on the next
reading.

The board applies the same rule to `lanes.json`, `lane_aliases.json` and the two job stores. It
reads each file again only when its size, modification time, inode or change time is different, so
a change to any of them shows on the next reading. It resolves each task's `worktree_path` once,
and resolves it again when the path in the task file changes. It works out the release channel
once for each process.

`spoolway pipeline check` prints:

```
$ spoolway pipeline check
  pipelines: t.yml changed since the running dispatcher started — restart the dispatcher to use it
```

`spoolway queue add` refuses a task whose pipeline the running dispatcher did not load. It
tells you to restart the dispatcher and try again.

### Reloading

A reload request makes the running dispatcher load every pipeline file and `config.toml` again
without stopping any lane. In a terminal, `spoolway dispatch reload` writes the request, waits for
the answer and prints it; see [`spoolway dispatch reload`](cli-reference.md#spoolway-dispatch-reload).
On the board, `u` writes the request; see [Updating the config](#updating-the-config).
A request is a file in `<home>/reload/requests/`. On Linux the
dispatcher wakes when the file appears. On every system it answers at the top of its next pass. It writes the answer to
`<home>/reload/answers/<request id>.json`, and the answer names the request it answers.

On a good reload, the dispatcher writes the new pipelines to `dispatch-pipelines.json` before it
starts any lane on them. From then on `spoolway report`, `spoolway queue route` and the board route
on the new pipelines, and `spoolway pipeline check` stops naming the reloaded
files and keys. The `config changed` line goes. Edited steps, the private layer, pipeline override patches and the `unattended.blocked_*`
keys all take effect.

A reload does not touch the lock file `dispatch.pid`. The ceilings `unattended.max_output_tokens`
and `unattended.max_cost_usd` add up the spend since that file's modified time, so a reload does
not restart their count.

The dispatcher refuses a reload and changes nothing when one of these is true:

| Cause | What the answer says |
|---|---|
| `config.toml` does not load | The load error, and to fix `config.toml`. |
| A pipeline file does not load | The load error, and to fix the file it names. |
| A task sits on a step the new pipelines lack, or is held at one | The task and the missing step, and to put the step back or wait until the task has left it. |
| A task names a pipeline the new pipelines lack, and the running pipelines have it | The task and the pipeline, and to put its file back or wait until the task is done. A task on a pipeline the running pipelines lack too does not refuse a reload. The dispatcher already holds it. |
| A queue file does not parse, or the queue cannot be read | The file and the error, and to fix or remove it. |
| `unattended.blocked_model` is blank | The key, and to set the model. |
| The project home cannot be written | That the new pipelines could not be recorded. |

A refusal leaves the pipelines, the config and `dispatch-pipelines.json` as they were. It prints
the answer and adds one line to the [problem log](#the-problem-log). A good reload prints the
answer and adds nothing to the log.

`spoolway dispatch reload` checks while it waits that the lock still names the dispatcher it
asked. If that dispatcher stops before it answers, the command says so and exits 1. With no
dispatcher running it writes no request.

A request found when a dispatcher starts is answered as loaded. The start has loaded every file, so
the dispatcher does not load again. The dispatcher deletes answers after one hour.

Configuration is the exception. At the start of every pass the dispatcher checks `config.toml` and the config override, and
loads them again when either has changed. A change such as a higher `agents.claude.concurrency`
applies on the next pass with no restart. If the file stops parsing or goes missing, the dispatcher keeps
running on the last good config. It prints the error once.
It starts no lane beyond the `concurrency` caps of that config. The error clears as soon as the
file is valid.

After each good load, the dispatcher writes the merged config to `<home>/dispatch-config.toml`.
A lane's `spoolway report` runs on this record when `config.toml` or
`overrides/config.toml` cannot be read. See
[When the config will not parse](configuration.md#when-the-config-will-not-parse). A record is
used only while the dispatcher that wrote it is running. The dispatcher writes it on the first
pass whose load succeeds. If it cannot write the record, it prints that once, and lanes then stop on a broken config.

The pass-by-pass check does not apply two groups of keys. `spoolway config get` shows a new
value for them at once. The running dispatcher keeps the old value of
the `unattended.blocked_*` keys until you restart it or it reloads on a request.

## Gates: when the pipeline waits for you

An agent step with `gate:` stops the task on `paused` when the step reports the outcome the gate
holds. The pane stays open for you to read. A command step cannot be gated.

Press `r` on the paused row to open the [resume picker](#resume-picker). The natural next step
is preselected, so `enter` lets the task past the gate. Move the cursor to another step and press
`enter` to send the task back round to it instead.

A paused task holds no slot. You can type into its pane. When that turn ends, the dispatcher
commits the worktree with a `## Status Log` line saying a person drove the round.

Other things put a task on `paused`:

| Cause | How the task file records it |
|---|---|
| `pause` from the board's options menu | `parked_from: <step>` |
| The dispatch tab's stop popup, `interrupt them now` | `parked_from: <step>` and `parked_by_stop: true` |
| Escape typed by hand into a lane's pane | `parked_from: <step>`, written on the next pass |
| A staffed `blocked` lane reports `--pause`, `--fail` or `--block` | `paused_at: <the step it blocked on>` |
| A queued task whose start branch exists nowhere | `missing_start_branch: <branch>` |

`spoolway resume` on any of these puts the task back on its step, and so does `r` on the board.
A task the stop popup parked also resumes on its own, back onto the step it was on, the next
time dispatching starts — from the tab or from `spoolway dispatch` — and its NEXT column reads
`→ <step> — resumes when dispatching starts` until then. A paused task's pane survives a stop of
the dispatcher.

A board `pause` or an Escape park also goes back onto its step without a key press, once its own lane is seen
`Working` again — a person typed a follow-up straight into the pane instead of pressing `r`. The
next pass restores it straight away; nothing is relaunched, since the lane never left. A report
that lane sends while the task is still parked is applied the same way, as if the task were
already back on its step. The stop popup's own park does not auto-restore like this: it waits for
dispatching to start, as above.

A failing `[issue_tracking]` hook on `queued`, `started` or `done` moves the task to `hook_failed`.
The task file gets `hook_paused: queued`, `hook_paused: started` or
`hook_paused: done`, and `hook_error: <reason>`. No hook event fires for `hook_failed`.
Nothing inside the pipeline failed, so there is no step to go back to. `spoolway resume`, or
`r` on the board, forgets the hook's failed run, so it fires again. A task stopped by its
`queued` or `started` hook resumes to `queued`. A task stopped by its `done` hook resumes
straight back to `done`.
`spoolway resume --skip-hook` moves the task the same way and records the hook event as passed, so
the hook does not fire for it again. The task's other hook events still fire.

## A lane that settles without reporting

A lane can end its turn without calling `spoolway report`. A report filed after the lane
started counts, however soon after, and the lane is not reminded. If the lane still has opening
messages to receive, the pass types the next one instead. Otherwise:

1. Once the transcript has been quiet for `dispatch.lane_quiet`, the pass sends the report
   contract into the pane.
2. A reminder counts as answered when the lane writes a turn after it. On a claude lane the
   turn must be the model's own. The reply Claude Code writes itself, such as a usage-limit
   notice, does not answer anything.
3. A reminder that was not answered is sent again after the next `lane_quiet` of silence. The
   task stays on its step, and the repeat is not counted.
   The lane record in `lanes.json` holds whether the last reminder is unanswered and when the
   model last wrote a turn.
4. A lane that has answered three reminders and still has not reported is escalated in place of
   a fourth, with the last of what the pane said in the task's `## Blocker`. The task goes to
   `blocked`. `spoolway resume`
   restarts the step on the same session if the step declares `session: true`, unless its last
   reply is past `prompt_cache_ttl`, in which case it opens fresh. A step without
   `session: true` opens fresh.

A lane that still holds a process it started, such as a long build, is excused from reminders
until `dispatch.lane_child_ceiling` (one hour by default), then escalated the same way.

A lane whose multiplexer reports it `blocked` is on a permission prompt. The board reads this
live off the lane list every redraw: the row draws `● prompt` with the pane named in NEXT, and
nothing is sent to it. The task's own stage does not move. Answer the prompt and the row reads
`running` again on the next redraw.

The board waits at most two seconds for herdr's answer. When herdr is slower, the board stops that
call and draws the lane states from the last answer it got. The next redraw asks again. A board
that has no earlier answer draws no lane states. The dispatcher's own herdr calls have no such limit.

A lane whose last reminder is unanswered is silent. The board and `spoolway queue list` read
this from the lane's record in `lanes.json` and draw `● silent`.
The task's own stage does not move. A usage limit clears by itself, and the row
reads `running` again once the lane writes a turn. A lane that will never answer, such as a
dead pane or an out-of-date harness, stays silent. Nothing escalates it, so restart the step
with `restart` in the board's options menu.

## A step that carries its own session

```yaml
- id: implement
  session: true       # reuse the newest session this prompt held on this task
- id: document
  session: false      # the default: every visit opens fresh
```

The step carries the session on if two bounds hold:

| Bound | Setting | Checked against |
|---|---|---|
| Size | `agents.<profile>.session_reuse_ctx`, a percentage | The input, cache-read and cache-write tokens of the session's last turn, over the model's `context_window`. |
| Age | `models.<glob>.prompt_cache_ttl`, no limit unless set | The time since the session's last reply to the model, read from the transcript. A transcript with no reply timestamp uses the file's modification time. |

Otherwise the step opens a fresh session. The lookup goes by prompt,
so two steps running the same prompt share one conversation. A task carrying `restart: <step>`
opens a fresh session on that step whatever `session:` says. A resume onto a step
without `session: true` opens fresh too, and the lane is told the worktree already holds
earlier work. On a `session: true` step, a blocked task's resume
passes the same age check but not the size bound. See [When a task needs a person](tasks.md#when-a-task-needs-a-person).

## Restarts, laps and escalation

| Limit | What it bounds | Reset by |
|---|---|---|
| Launch guard | A lane that dies at launch and leaves no session is launched again on a doubling delay, capped at one hour. | A pass that sees the lane; every stage transition; a dispatcher stop. |
| Launch-failure ceiling | A launch that cannot start at all, such as a refused tab, an unconfigured model or a worktree that cannot be cut, is retried twice. The third failure in a row routes the task to `blocked`. Only a command step whose own process will not start goes to its `on_fail`, or `blocked` when it names none. If the `blocked` lane itself cannot start, the task stops on `paused` for a person. | A launch that starts; arriving at the step again; re-queueing the task. |
| Pane-busy wait | A pane that has not reached its shell prompt refuses `agent start`. On the headless backend, a step revisited while its old lane is still finishing a turn is refused the same way. The task waits. After ten minutes it routes the task to the step's `on_fail`, or to `blocked` when the step names none. | A launch that starts; arriving at the step again; re-queueing the task. |
| A step's `loop:` | How many times a task may arrive at the step by a lane's report, a command step's exit, a walk-past or a failed launch. Every arrival counts. Only a fail, or a failed launch, is turned aside to `blocked` by it. A pass goes through. A resume that walks past nothing is not checked. A walk-past also counts at each step it skips that has a `loop:`. | The task leaving `blocked`, by any road. Every step's count starts again from zero. A resume from any other step refunds nothing. |
| Command kills | A command step whose run is killed without an exit code runs again. The third kill in a row blocks the task. | An exit code from any run; arriving at the step again. |
| Hook kills | An issue hook run killed without an exit code is fired again. The third kill in a row moves the task to `hook_failed`. | `spoolway resume` or `spoolway resume --skip-hook` on the task. |
| Hook time limit | An issue hook that runs 10 minutes without exiting is stopped. A `queued`, `started` or `done` hook moves the task to `hook_failed`. | `spoolway resume` or `spoolway resume --skip-hook` on the task. |
| Reminder loop | Three answered reminders. A silent lane is reminded again and never counted. | Anything the lane writes to its transcript. On a claude lane, a turn the model wrote. |
| Live-child ceiling | How long a lane may hold a child process before it is escalated. | The process exiting. |

When a loop budget runs out, the task parks on `blocked`.

## Escalation

An escalation stops a task that the pipeline cannot move on by itself. The task goes to `blocked`
or to `paused`, depending on the cause.

| Cause | Lands on |
|---|---|
| A step reported a block, a launch failed, or a loop budget ran out | `blocked` |
| A lane answered three reminders without reporting, held a child past `dispatch.lane_child_ceiling`, or crossed `session_blocked_ctx` | `blocked` |
| The `blocked` lane itself answered three reminders without reporting, or could not be started | `paused` |

A lane starts on the `blocked` step, using the `[unattended]` `blocked_*` settings. A task on
`paused` waits for `spoolway resume`. See [Unattended runs](pipelines.md#unattended-runs).

A staffed `blocked` lane answers with `--pass` when it cleared the way, or `--pause` when the
cause lies outside spoolway and nothing a lane can do removes it. A `--fail` or `--block` from it is read as
`--pause`. A `--pass` carries the task past the blocked step to that step's `on_pass`, or back to
itself for a command step. `--pass --stage <step>` sends it to `<step>` instead, which must be a
step this task has already run or the step it is blocked at. A lane that cleared the cause but
did not do the stuck step's work names that step, so the step runs again. A `--pause`, `--fail` or `--block` puts the task on
`paused`, and `spoolway resume` then hands it back to the step it blocked on.

A blocked task keeps its pane open until it is resumed.

## Where a lane lives

Every task runs in a herdr workspace of its own, nested under the project's row as
`spoolway/<task>`. A copy of a routine uses the routine's name in place of the task id. There is no setting for the layout. A config that still names
`dispatch.herdr_mode` loads with a note, and `spoolway sync` drops the key.

A task that an older release left in a pane of the shared `spoolway-dispatcher` workspace is
moved on its next step. Spoolway closes that pane and opens the task a workspace of its own on
the checkout it already has.

Under a multiplexer every lane is a real pane you can watch and type into. Each agent step of a
task gets a pane of its own, and keeps it until the task is done or `dispatch.visible_lanes` closes
it. See [Finished lanes keep their pane](#finished-lanes-keep-their-pane). A lane is named
`<task> · <step>`. A copy of a routine is named `<routine> · <step>`. Sessions you start by hand
are never touched.

The board itself stays in the pane you ran `spoolway dispatch` in.

### herdr

Each task's workspace is bound to its worktree with `herdr worktree open`.

A task gets one tab, whichever step it is on. Every pane after the first splits inside that same
tab. Each new step's split halves the smallest pane in the tab along its longer side, so a tab
grows as a spiral. A step that comes back is the exception. See [Finished lanes keep their
pane](#finished-lanes-keep-their-pane). A tab left holding nothing is closed on the next pass,
unless it is its workspace's only tab.

A task's workspace opens at the first step that shows a pane. That is an agent step, or a command step
that shows its command. The workspace comes with one pane, and that step runs in it. A hidden command
step before it needs only the worktree, so the task has no workspace, tab or pane yet. A task that
ends on hidden command steps never opens a workspace.

If a step's launch fails after the workspace opened, or a hidden command finds its workspace gone and
the dispatcher reopens it, the dispatcher records the unused first pane as `spare_pane` in the task
file until a step takes it. A pane with a command still running in it is
left alone, and the step splits beside it. An idle pane is moved to the task's worktree before the
step runs in it.

A task's tab is renamed to the task's id, or to the routine's name for a copy of a routine, and stays that way across a dispatcher restart. Its
panes then show only the step.

#### How a lane is named in herdr

Herdr's sidebar shows one name per agent, at most 32 characters, and no two live agents share
one. Every agent lane starts in herdr as `<step>-<tag>`, such as `review-spec-5f2`. The tag is the
first three hex characters of a hash of the task id, so all of a task's lanes share it. The hash
never changes, so a task keeps its tag across passes, restarts and releases. A copy of a routine
uses the routine's name.

Two tasks can have the same tag. A name is taken only when herdr lists it as a live agent right
now. The later lane then gets a four-character tag, and a five-character one if that is taken too.
A step that runs again first takes its name away from its own old agent with `herdr agent rename
<old> --clear`, then starts with its task's three-character tag.

Each lane has a record in `lane_aliases.json` in the project's home. The record maps the herdr
name back to `<task> · <step>`, and the dispatcher reads it after a restart. Archiving a task
removes its records, and so does discarding a trial. If the file cannot be read or does not
parse, spoolway reports it and leaves it as it is.

A `<task>__<step>` name reads back directly, and an `l…` name reads back through its record. The
name spoolway shows in files, messages and commands is `<task> · <step>`.

Spoolway types at most 512 bytes into a pane in one `herdr pane run`. Longer text is refused with
an error naming the pane and the byte count, and nothing is typed. A command step's pane, when
the step shows its command, is typed one short line that runs the step's script file. See [Background and
headless](pipelines.md#background-and-headless).

### Finished lanes keep their pane

When a step finishes, its agent is left running, idle, in its own pane. Nothing is typed into it
and nothing is closed. The task's next step splits a new pane in the same tab, so the steps the
task has run stay on screen, up to the limit below, and you can still type into them. See
[Leaving a pane without closing it](agents.md#leaving-a-pane-without-closing-it).

A finished lane does not count as running. A profile's `concurrency` and a model's `slots`
count only the lane on the step the task is on. A follow-up you type into a finished pane runs
outside every cap, the same as a session you started by hand. A report from a
finished lane is refused, because the task has left its step.

The board and the footer also leave a finished lane out. A task that comes back to a step whose
old lane is still open reads `queued` until the dispatcher starts a new lane for that step. The
old lane takes no footer slot, and a stop with `interrupt them now` does not park the task.

A step that comes back replaces its own pane. A review that fails and sends the task round again
splits the old review pane, and then closes it. The new pane takes the old one's whole area, so
the tab looks the same. The old run's transcript stays on disk under its session id, and its
report stays in the task file. If the old lane is still mid-turn, its spend is banked first.

A task's tab holds at most `dispatch.visible_lanes` lanes, three by default. Set it to a whole
number of 1 or more, or to `all`, with `spoolway config set dispatch.visible_lanes 2`. A `0` is
refused.

Each new agent step, and each shown command step, that would go over the limit first closes the
task's oldest finished lanes, oldest by start time. It then opens the new pane where the spiral puts it. The spiral splits the
smallest pane, so the oldest lane keeps the biggest area and the newest the smallest. Each lane
closed this way has its spend banked first, even if it is still mid-turn.

A limit of 1 works the other way round. The old pane is the tab's last, so the new pane opens
first and the old one closes after, and the tab never empties.

Some lanes are never closed by the limit. A lane that is still running stays, and so does a pane
held for you on `paused` or on a `blocked` step. A tab can therefore sit over its limit until they
end. A step that comes back still replaces its own pane in place.

To keep every pane until the task is done, set `visible_lanes = "all"`. The `keep_finished_lanes` key is retired.
`true` loads as `all` and `false` as `1`.

A lane is banked when its step moves on, and again when the task is done. The second bank
counts only what was added since the first, so rounds you ran in a finished pane are counted.

A task whose pane is parked for you, on `paused` or on a `blocked` step nobody staffs, is still
focused once when `dispatch.autofocus_panes` is on. It is off by default, and then the pane is
kept open but your focus stays where it was. Its pane stays open when the task moves on.
`spoolway resume` closes only the settled lane on the step it sends the task to. Every pane
closes with the task's workspace when the task is done.

The headless backend has no panes, so none are kept there.

### One tab to a step

By default every step of a task is a pane of the task's one tab. To give each step a tab of its own,
run `spoolway config set dispatch.lane_layout tabs`. The workspace keeps its `spoolway/<task>` label,
so the task's name is still on screen. Each tab is named after its step, and the one pane in it has
no label of its own.

The workspace's first tab becomes the first step's tab. Every step after it opens a new tab in the
background, and never takes focus from the tab you are looking at. That is an agent step, or a
command step that shows its command. The dispatcher renames a step's tab
whenever herdr shows a different name for it, so a name herdr forgot when it restarted comes back.

A step that comes back reuses its own tab. Its new pane replaces the old one inside that tab, so
the tabs stay in the order the steps first ran.

`dispatch.visible_lanes` limits tabs as it limits panes. A new step that would go over the limit
first closes the tab of the task's oldest finished lane, oldest by start time. At a limit of 1 the
new tab opens first and the old one closes after, because closing a workspace's last tab closes the
workspace. A lane that is still running, and a pane held for you on `blocked` or `paused`, keep their
tab.

When `dispatch.autofocus_panes` is on and a task blocks, its lane's tab is brought forward, as its pane is in `panes` mode.

A task switched from `panes` while it runs has all its earlier panes in its first tab. Each counts as
a finished lane, and the limit closes them one pane at a time. That tab keeps the task's name while
it holds more than one step. The headless backend has no tabs, so it ignores the setting.

### Commands are shown by default

A command step opens a pane like an agent step. The pane stays open after the command exits, so
the output of a failed gate is still on screen. The output also goes to the log file, which is
`commands/<task> · <step>.log` under the project's home. A shown command
counts toward `visible_lanes` and closes oldest first, like a finished agent lane. A pane whose
command is still running is never closed by the limit, and that includes a `background: true`
step. A command step that comes back replaces its own pane in place. Every shown command pane
closes when the task is done.

To run commands without a pane, set `hide_commands = true` with `spoolway config set
dispatch.hide_commands true`. A hidden command opens no pane and does not open the task's
workspace. See [herdr](#herdr). It runs detached and writes the same log file, and it sees the same
named environment as a run in a pane. A hidden command is never a lane, so it takes no part in
`visible_lanes`. A config that already holds `hide_commands = true` keeps hiding commands.

A step's `hide:` key overrides this setting for that step. `hide: true` keeps the step detached
while commands are shown. `hide: false` gives the step a pane while commands are hidden, and the
pane behaves like any other shown command's pane. A step with no `hide:` follows the setting. See
[Background and headless](pipelines.md#background-and-headless).

## Looking into a lane

```
spoolway lane                       # the lanes there are
spoolway lane "login · implement"   # that lane's output
spoolway lane "login · implement" -n 500
```

Quote the lane name. It holds a space.

## Where work happens on disk

Each task gets a git worktree under the project's own home, at
`~/.spoolway/<project>/worktrees/task-<id>`, or, for a home-mode checkout, its
workspace's `dispatchers/<dispatcher>/worktrees/task-<id>`. See [Home
mode](concepts.md#home-mode). If somebody already has the task's branch checked out in another
checkout, the lane borrows it and cleanup leaves it alone. A lane never runs in the main checkout:
if that has the task's branch out, the start fails, retries, and then moves the task to `blocked`.
Switch the main checkout to another branch, such as `git switch main`, then resume the task. See
[Whose worktree](pipelines.md#whose-worktree).

If you delete a task's worktree folder by hand, the dispatcher runs `git worktree prune` before the
task's next start and cuts the worktree again. The task is not marked `borrowed`. If the prune
fails, the start fails with a message that says to run `git worktree prune` in the repository and
resume the task. The new worktree uses the task's own branch, and `base_commit` keeps the value it
had.

A worktree deleted while a step is running is not cut again. For an agent step, the dispatcher stops
the lane and moves the task to `blocked`. For a command step, it does this when the command exits,
whatever the exit code, and ignores the step's `on_pass` and `on_fail`. The reason names the vanished worktree. A `spoolway report` that lands first
is read as `--block`. Changes the step had not committed are lost. Its commits stay on the task's
branch. Resuming the task runs the step again in a fresh worktree. In an unattended run whose
pipeline has no `blocked` step, an agent step runs again at once instead of waiting on `blocked`.

A task's first worktree is never cut onto a branch that already exists. If `task/<id>` exists and
the task has no checkout on record, the start fails and the task retries, then moves to `blocked`.
In an unattended run the `blocked` lane meets the same failure, and the task then stops on
`paused`. The message names the branch. The branch is left over from an earlier task with the same
id. A dispatcher stopped in the middle of a cut does not count: the task records the cut before
the branch is made, so the next dispatcher re-cuts onto it. Otherwise, choose one:

| Goal | Steps |
|---|---|
| Keep the branch | Run `git branch -m task/<id> <name>`. Set `starts_from: <name>` in the task. Resume the task. |
| Drop the branch | Run `git branch -D task/<id>`. Resume the task. |

### A cut that was stopped part way

A machine that goes down, or a kill of the cut's process group, while `git worktree add` runs
leaves a half checkout under `worktrees/`. Git marks that checkout as locked with the reason
`initializing` until the files are out. The dispatcher cuts every worktree with `LC_ALL=C`, so the
reason is always that English word.

A dispatcher that is stopped or killed does not stop the cut. The next dispatcher finds the cut
by its run files under `cuts/` and waits for it. It cuts nothing a second time.

When the cut's run is gone and left no exit code, the dispatcher stops whatever the run left
running and cuts again. This spends no launch attempt. The third vanished run in a row counts as a
failed launch.

On the task's next start, the dispatcher looks at a checkout of the task's branch under
`worktrees/`:

| The checkout is | The dispatcher |
|---|---|
| locked `initializing` | removes it and cuts it again onto the same branch |
| any other checkout of a task that has started before | takes it back as the task's own, and not as borrowed |
| a folder git has no record of | clears it, then cuts, without counting a launch attempt |

A checkout under `worktrees/` is never marked `borrowed` for a task that has started before. A
checkout that a person locked for another reason is never removed.

### Git hooks in a cut

The dispatcher runs `git worktree add` with your repository's own git hooks, such as a
`post-checkout` that installs packages. It does not skip them.

The cut runs beside the pass as a detached process, the way a command step does. The pass waits
about 1.5 seconds for a new cut. A repository with no slow hook is cut in that time, and the task
starts in the same pass. A cut that is still going after that is left to a later pass, and only
its own task waits. Every other task keeps moving.

While the cut runs, `spoolway queue list` shows the task with NEXT reading
`cutting worktree 24s (stopped at 10m)`. A cut that is still going counts as no failed launch.
This holds for an agent step, whose task stays `queued`, and for a command step.

```
hang3   quick   queued   ◌ starting   cutting worktree 24s (stopped at 10m)
```

A git hook that is still running after 10 minutes is stopped together with the processes it
started. Every pass checks every cut of a task in the queue, so the limit holds for a task that
waits for a worker slot or that a person paused. The cut fails and the failure names the hook
and the limit:

```
could not cut a worktree for `task/cart-totals` at <path>: `git worktree add --no-track -b task/cart-totals <path> main` was stopped after 10m because its `post-checkout` git hook was still running. spoolway does not skip a repository's git hooks: make that hook exit, then run this again.
```

When the dispatcher cannot tell which hook was running, the failure says the call was still
running and lists the git hooks it could have been.

A git hook that exits with an error fails the cut as well. The failure carries the hook's output:

```
could not cut a worktree for `task/cart-totals` at <path>: `git worktree add` failed (exit status: 1): hook: npm install failed
```

The dispatcher removes the checkout of a stopped or failed cut, and the branch the cut created,
so the next attempt cuts afresh and runs the hook again. A checkout that was already at the path
when the cut began is left alone. A failed cut is tried again on a later pass. When the checkout cannot be removed, the dispatcher locks it as `initializing` and the
failure gives the by-hand command shown under [A removal that was stopped or
failed](#a-removal-that-was-stopped-or-failed). Run it before the task is resumed.
The failure counts toward the launch-failure ceiling described under [Restarts, laps and
escalation](#restarts-laps-and-escalation). The third failure moves the task to `blocked`.

A task that leaves the queue while its cut runs, by `spoolway queue unqueue`, a discard or
cleanup, has its cut stopped first. A checkout and branch the cut made are removed with it.

The cut keeps its run files in the `cuts/` folder of the project's home. See [Runtime state](configuration.md#runtime-state).

The commit that saves leftover work when a task reaches `done` runs the `pre-commit`,
`prepare-commit-msg`, `commit-msg` and `post-commit` hooks under the same 10-minute limit. When
one is stopped, the task is held on `blocked` and the dispatcher prints the hook and the limit
beside `uncommitted work could not be recorded before cleanup`. An unattended run that meets
this hold a second time parks the task on `paused`. See [A worktree that is off its
branch](#a-worktree-that-is-off-its-branch).

Each worktree builds into its own `target/` directory. Lanes never share a build directory.

A task is cut from what `origin` has, so a commit on your local base that you have not pushed
stays out of its branch and its pull request. Before the worktree is cut, the dispatcher runs
`git fetch origin <base>` in your checkout and waits at most 10 seconds for it. The task is then
cut from `origin/<base>`. A dependent is cut from its dependency's local branch, which may never
reach `origin`, and a `starts_from:` you set is cut from that branch as it is. The fetch uses your
own `core.sshCommand`.

A cut that makes no new branch, such as one after you deleted the worktree by hand, runs no fetch.
A base that has no local branch and no `origin/<base>` after the fetch is fetched a second time
when the worktree is cut, so a pass can wait up to about 22 seconds.

When `origin` is missing, or has no `<base>`, the task is cut from the local branch, and the
unpushed commits on it come along. The warnings screen shown before the run names each such
base under `settings`. See [`spoolway dispatch`](cli-reference.md#spoolway-dispatch).

When the fetch does not finish in 10 seconds, the dispatcher stops it and the transport it
started. The cut then uses the `origin/<base>` an earlier fetch left, when your checkout has it,
and the base name as written in the task otherwise. If your checkout has that branch, the task
starts. If it does not, the cut fails and the failure names the fetch:

```
could not cut a worktree for `task/cart-totals` at <path>; `git fetch origin task/gh-412-checkout` did not finish within 10s and was stopped, so `task/gh-412-checkout` may exist on origin but not here. Run `git fetch origin task/gh-412-checkout` in the repository yourself, then resume the task
```

The failure counts toward the launch-failure ceiling described under [Restarts, laps and
escalation](#restarts-laps-and-escalation). A dispatcher that is killed while it waits leaves
the fetch running.

A failed or stopped fetch opens `git.fetch-failed` in the [problem log](problem-log.md). The next fetch of that base that works clears it.

Before a pass cuts that worktree, it asks `origin` whether the base exists there, with `git ls-remote
--heads origin <base>`. The dispatcher waits at most 10 seconds for the answer, then stops the
command and the transport it started. A task whose base is not a local branch and whose `origin`
does not answer is held for that pass. The hold reads ``task `cart-totals` is based on
`task/gh-412-checkout`, which is not a local branch, and `origin` could not be asked whether it has
it``. Other tasks go on, and the held task is tried again on the next pass.

When a task reaches `done`:

1. A lane that is still mid-turn is waited for while its transcript keeps moving. Closing its
   pane ends the wait. A lane silent for two minutes is stopped. On the headless backend a busy
   lane is stopped at once.
2. The worktree is checked. When it is off the task's branch, the task is held on `blocked`
   and keeps every pane open. See [A worktree that is off its
   branch](#a-worktree-that-is-off-its-branch).
   Otherwise leftover work is committed as `wip(<task>): <step>`. If that fails, the task is
   held on `blocked` and keeps every pane open. A second meeting with either hold parks the
   task on `paused`.
3. Every lane of the task is stopped, its pane closes, and its spend is banked.
4. The dispatcher writes the file `removing/<task>` in the project home. The file holds the
   task's run. Then the worktree is removed, unless it was borrowed.
5. The branch is deleted, unless a queued task or a task in `pending/` still depends on it, or the
   work is not safe elsewhere. With a remote, that means it has commits no remote has. With no remote at all, it
   means the task's base branch does not contain it. A kept branch is named on a `kept branch`
   line. A branch that does not exist is skipped without a message.
6. The `removing/<task>` file is deleted. The `conflicts` and `pull req` lines that the handover
   step printed are copied into a `## Handover` section of the task file. The task file moves to
   `archive/`. The task's run files and every codex session home made for it are deleted.
7. The task's line is added to `archive/index.jsonl`.

### A worktree that is off its branch

Cleanup commits and removes a worktree only while it is on the task's branch. It holds the task
on `blocked` and commits and removes nothing when the worktree is in one of these states:

| State | Reads |
|---|---|
| A rebase is under way | `rebase in progress in the worktree` |
| A merge is under way | `merge in progress in the worktree` |
| A revert is under way | `revert in progress in the worktree` |
| A cherry-pick is under way | `cherry-pick in progress in the worktree` |
| Another branch is checked out | ``worktree on `<branch>`, not `task/<id>`, holding commit <7sha>: put the work back on `task/<id>` (merge or fast-forward it to <7sha>)`` |
| HEAD is detached | ``worktree on a detached HEAD, not `task/<id>`, holding commit <7sha>: put the work back on `task/<id>` (merge or fast-forward it to <7sha>)`` |

A task that depends on the held one stays queued until the held task is archived. The board
reads `blocked` in STEP and `[r]` with the reason in NEXT. The dispatcher prints the reason and
the command that resumes the task:

```
! <task>: the worktree is on a detached HEAD, not `task/<task>` — held on `blocked`.
    nothing was committed or removed. put the work back on `task/<task>` (merge or fast-forward it to <7sha>) in <path>, then: spoolway resume <task>
```

### A held commit

A worktree on another branch or on a detached HEAD holds commits that `task/<id>` does not have.
The hold records the commit HEAD stands on in the task's `held_tip` key and names it in `## Blocker`.
The unblocker's briefing names the same commit and says that `task/<id>` must reach it.

Checking out `task/<id>` does not carry the commit there. Cleanup checks that `task/<id>` contains
the recorded commit before it commits or removes anything. When it does not, cleanup holds the task
again with this reason, and the worktree stays:

```
commit <7sha> is not on `task/<task>`: merge it into `task/<task>`, or resume with --stage done if the work is to be dropped
```

A copy of the changes made by `git cherry-pick` or a rebase has a new commit id and does not count.

| Way out | Effect |
|---|---|
| Merge or fast-forward `task/<id>` to the commit, then `spoolway resume <task>` | Cleanup runs again and archives the task. |
| `spoolway resume <task> --stage done` | The work is dropped. The record is cleared and the task is archived. |
| `spoolway resume <task> --stage <step>` | The record is cleared and the task runs from that step. |

A plain `spoolway resume <task>` keeps the record. `spoolway queue add` clears it.

### A cleanup hold met a second time

The first cleanup hold sends the task to an unblocker. Cleanup runs
again when the unblocker passes. If it meets the same hold, the task parks on `paused` and no
second unblocker starts. This applies to the off-branch hold, the hold for work that cannot be
committed, and the same hold when a step reports it. It applies to a
[held commit](#a-held-commit) that `task/<id>` does not reach after the unblocker's pass.

The park writes one entry to the `## Status Log`, with the advice on a second line:

```
- 2026-12-17 23:41 <task>: parked at `paused` — worktree on a detached HEAD, not `task/<task>`, holding commit <7sha>: put the work back on `task/<task>` (merge or fast-forward it to <7sha>)
  put the work back on `task/<task>` (merge or fast-forward it to <7sha>) in <path>, then: spoolway resume <task>
```

The dispatcher's printed line for the hold ends `held on paused, the unblocker having already
passed without fixing it`. A person fixes the worktree, then resumes the task.

Each hold writes its reason under `## Blocker`. A hold counts as a second meeting only when
that reason is already there below the last `Cleared` line. A resume writes a `Cleared` line,
so the same hold met after a resume sends the unblocker again. A pipeline with no `blocked`
step holds on `blocked` every time.

Put the work on `task/<id>`, or finish or abort the operation, then resume the task. A plain
`spoolway resume <task>` sends it straight back to `done`, held on `blocked` or parked on
`paused`, because every step already passed. Cleanup then runs again, and no lane starts.
`spoolway resume <task> --stage <step>` sends it to the step named. An unblocker's plain pass
from the hold also goes to `done`. A borrowed checkout is not checked, because it is yours.

### A task cut without its parent's commits

A task queued before a parent's branch was handed on may already be cut from the base while its
first dependency ended at `done` with commits and no pull request. Those commits reach the base
only through this task, so running on would drop them. Before each step, the dispatcher holds
the task on `blocked` when all of these hold:

- the first dependency is archived at `done` and its patch has files
- GitHub knows no pull request for the dependency's branch, in any state
- the dependency's branch exists, its tip is in neither the task's branch nor the commit the
  task was cut from, and no earlier pass recorded the tip as inside

The Status Log and `## Blocker` read:

```
- 2026-11-04 14:07 → `blocked`: `b` was cut without the work of its dependency `a`: `task/a` has commits that `task/b` does not, and `a` opened no pull request, so they reach `release/sprint-5` only through `b`. merge `task/a` into `task/b`, then resume `b` on the board
```

The dispatcher never merges the branch itself. Merge the dependency's branch into the task's
branch in the task's worktree, then resume the task. The first pass that finds the branch inside
the task records its tip as `parent_work_tip:` in the task file. The record is what keeps the
check quiet once handover squashes the task's branch, which takes the tip out of its history.
The check does not run while a lane or a foreground command is working the step, or on
`blocked` itself, so an unblocker is never stopped by the fault it was sent to clear. When an
unattended run's unblocker passes without merging the branch and the same reason comes up
again, the task parks on `paused` for a person instead.

A dependency whose pull request is open is stacked and may lag behind it, and a dependency with
an empty patch has nothing to hand over, so neither is checked. When `gh` cannot say whether the
dependency has a pull request, the task waits for the next pass and neither runs nor blocks. A
project with no `origin` is not checked.

### Tearing down a stopped task

`spoolway queue unqueue <task>` tears a task that has stopped down the way cleanup does,
with these differences. It makes no `wip` commit and deletes `task/<id>` whatever the branch
holds. It tears down a worktree in any state listed under
[A worktree that is off its branch](#a-worktree-that-is-off-its-branch). It writes no `removing/`
file, no `## Handover` section, no archive entry and no patch measure. A pending draft of the task
or of a task carried with it refuses the command before anything is torn down.

| Step | What happens |
|---|---|
| 1 | The task lock is taken, and the task is checked again under the lock. |
| 2 | Every lane of the task in a checkout of this project is stopped, and its spend is banked. |
| 3 | Its hook runs, command runs and panes end. |
| 4 | The worktree is removed, unless it was borrowed, and `task/<id>` is deleted. |
| 5 | Its run files, lane aliases, lane records and session homes are deleted. |
| 6 | The task and every not-started task that depends on it go to pending. A copy of a routine whose file exists is deleted instead. |

A task counts as stopped when it is on `queued`, or on `paused`, `blocked` or `hook_failed` with
no live lane and no worktree cut, whether a dispatcher runs or not. Any other task is refused. A
pass that is running drops a task that leaves the queue, as described in
[What a pass does](#what-a-pass-does). If the worktree or branch cannot be removed, the task stays
queued with its run files in place.

### A removal that was stopped or failed

A dispatcher killed during step 4 leaves a tree with most of its files gone. On the next pass the
dispatcher finds `removing/<task>` with the task's run. It skips the commit of step 2 and the
measuring of the patch. It removes the worktree again. The branch tip stays at the task's last
real commit.

The `removing/<task>` file is ignored when it names another run. It is deleted when the task
starts a step.

The worktree counts as not removed when any of these is true:

- Git still lists the task's own worktree.
- The folder is still on disk under `worktrees/`.
- A removal call gave an error.

The dispatcher then prints this problem and keeps the task at `done`:

```
! <task>: its worktree <path> could not be removed. to do it by hand, run `chmod -R u+w '<path>' 2>/dev/null; rm -rf '<path>'; git -C '<repo>' worktree unlock '<path>' 2>/dev/null; git -C '<repo>' worktree prune`
! <task>: stays at `done`; cleanup removes its worktree again on the next pass
```

The dispatcher makes read-only folders inside the worktree writable before it deletes them, so a
step that leaves a read-only tree does not hold the task on `done`. The task is archived on the
first pass after the worktree is gone. Removing a worktree deletes the folder directly only when it
sits under `worktrees/`.

If `spoolway queue unqueue` cannot remove a worktree, it prints the first message on
standard error and leaves the task queued. Run the command again once the worktree is gone.

### The archive index

`archive/index.jsonl` holds one JSON line for each archived task. The last line is `{"end":N}`, where
`N` is the number of task lines before it. The `<id>.md` files in `archive/` stay as they are, and
the index is a copy that spoolway can always rebuild from them.

| Field | Holds |
|---|---|
| `id` | The task id. |
| `group` | The task's group. |
| `title` | The task's title. |
| `pipeline` | The pipeline the task ran. |
| `branch` | The task's branch. |
| `depends_on` | The ids the task depended on. |
| `worktree_path` | The task's worktree. Left out when the task had none. |
| `base` | The branch the task's group lands on. Left out when the task has none. |
| `plan` | The plan page the task names in `plan:`. `null` when the task names none. |
| `trial` | `true` when the task was a trial arm. Left out otherwise. |
| `slug` | The task's issue slug. Left out when the task has none. |
| `url` | The task's issue URL. Left out when the task has none. |
| `created_ns` | When the task file was created, in nanoseconds. It is the file's modification time on a filesystem that keeps no creation time. |
| `archived_at` | When the task was archived, in Unix seconds. |

Four readers list archived tasks from the index:

| Reader | Uses it for |
|---|---|
| The board | The done rows and the issue link on a group band. |
| The queue tab | The archived groups, ordered by `created_ns`. |
| `spoolway queue add` and `spoolway task contract` | The check that a `depends_on` names a queued or archived task. |
| `spoolway eval` | The worktree path of each archived task. |

None of them opens a task file while the index matches the folder. The queue tab opens one
archived file by name when a key needs that task's text. The index matches when its modification
time equals the modification time of `archive/`. Each write to the index sets its time to the
folder's.

Archiving a task adds its line to a screen's cache without reading any other archived file.

The index is rebuilt from the `<id>.md` files when it is missing, when a line does not parse or
has no `plan` field, when the last line is not an `{"end":N}` line or `N` does not match the
number of task lines, or when the folder has changed since the index was written. A power loss
that cuts the index short therefore costs a rebuild and nothing else. A file that does not parse is left out.
A rebuilt line uses the file's modification time as `archived_at` and the file's creation time as `created_ns`.

The retention sweep removes the line of every archive file it deletes. It never deletes
`index.jsonl` itself. It only deletes archive files when `archive_retention_days` is set. After it
removes them, it deletes each plan page those tasks named when no remaining task names it. See
[Configuration](configuration.md).

Archiving a task, the retention sweep, a trial settling and `spoolway eval --discard` each take
the lock at `<home>/archive-index.lock` before they change `archive/`. They wait up to ten minutes
for it. A reader of the index waits three seconds, then reads the task files without writing the
index.

`spoolway config set`, `spoolway pipeline override --set`, `spoolway sync`, `spoolway override
promote` of a pipeline or of `config.toml`, and `spoolway init --tracker` on an existing project
take the lock at `<home>/edit.lock` while they read and write their file. They wait up to ten
seconds for it. A `config set` that runs beside a `sync` or a promote is ordered with it, so its
key is not lost. A lock left by a crashed command is removed, so the next call saves.

### Trial arms

A trial forks a group into one full copy per ticked pipeline, each copy in a group of its own,
every task in every copy an arm under one shared `trial:` id. See [Trials](planning.md#trials).
An arm is a disposable copy:

- Its `queued`, `started` and `done` events never fire the `[issue_tracking]` hook.
- The deprecated stack command is a no-op for it.
- It runs every step the person left in, so a step such as `create-pr` still pushes its branch and
  opens a pull request. Tick that step to skip it in the trial picker.
- A new trial mints arm ids that no local branch or fetched remote-tracking branch holds, so
  an arm whose pushed branch this clone has fetched never blocks the next trial.
- Its branch is deleted at cleanup whether or not a remote has it.
- It carries `trial_group:`, the source group a person tried. Every ledger line it banks stores
  that source group beside `trial:`. The field is absent on an ordinary task's lines.

When the last arm reaches `done`, every arm's copy is removed. The source group and the usage
rows stay:

```
trial t9f3a settled

  kept      source group board-step-grace-window
  kept      usage rows for 6 trial tasks
  removed   6 tasks, worktrees and local branches
  removed   6 panes, scratch dirs, sessions and run-file sets

  read      spoolway eval --by task --trial t9f3a
```

`spoolway eval --discard <id>` removes a trial before it settles. It refuses while an arm is
mid-turn unless you pass `--force`.
