---
domain: problem-log
covers: ["src/problem_log.rs", "src/problem_open.rs", "src/load_notes.rs", "src/tool_versions.rs"]
---

# The problem log

The problem log is the file where spoolway records every problem that points at a fix, one tagged line each.

## Overview

Each project has one log, `~/.spoolway/logs/<project>.log`. A home-mode clone's log is
`<workspace>/logs/<dispatcher>.log`, one per clone, beside the workspace's `config/` and
`dispatchers/`. The dispatcher, the board and the commands append to it. Each line carries a kind from a fixed list, so a team can count the kinds
across many users' logs. The log is trimmed at the start of every command and once a day in a running dispatcher, as described in
[The dispatcher](dispatcher.md#the-problem-log).

## How it works

An entry is one line. Two spaces separate the time, the kind, the version with the fields, and the sentence:

```
<time>  <kind>  v=<version> <fields>  <sentence>
```

| Part | What it holds |
|---|---|
| Time | The time of the write in RFC 3339 local time, with the offset. |
| Kind | One of the kinds listed below. |
| Version | `v=<version>` is the spoolway version that wrote the line. |
| Fields | `key=value` pairs separated by one space, after the version. A line has only the fields that apply to it. |
| Sentence | What a person reads. A newline in it is written as ` / `. A sentence over 300 characters is cut to 300 and ends with `…`. |

The fields are:

| What the line is about | Field |
|---|---|
| The task | `task=` |
| The dependency | `dep=` |
| The step | `step=` |
| The step a task went to after a fail turned aside by a `loop:` | `to=` |
| The base branch a fetch was for | `base=` |
| The task branch that could not be deleted | `branch=` |
| The process | `pid=` |
| The dispatcher process that died | `dead=` |
| The lock file that was cleared | `lock=` |
| The queue file, or the task files a refused submission named | `file=` |
| The cron job | `job=` |
| The hook event | `event=` |
| The retired key or ignored override | `key=` |
| The warnings gate finding's check | `check=` |
| The board panel that refused | `panel=` |
| The board tab that failed | `tab=` |
| The reload request | `request=` |
| The model | `model=` |
| The usage limit's window | `window=` |
| How many reminders a lane needed | `reminders=` |
| Which launch attempt failed | `attempt=` |
| The exit code of a headless turn | `code=` |
| How long a condition lasted | `lasted=` |
| How many passes saw a condition | `passes=` |

No field value holds a space. The sentence does not repeat a task, step or process that a field names.

```
2026-12-09T15:16:00.085811863+01:00  dispatcher.stopped  v=0.20.0 pid=616  stopped: asked by the board, which was quitting; the board left before it exited
2026-11-30T02:57:17.850711619+01:00  launch.failed  v=0.20.0 task=eval-one-walk-per-load step=review-spec  could not be started: pane `w1:p2` never reached its prompt after 1m00s
```

### Events and conditions

An event writes one line each time it happens.

A condition writes one line when it first appears. It writes no more lines while it lasts, however many passes or dispatcher restarts see it. When a pass no longer raises it, one more line is written. That line has the same kind and fields, then `lasted=` and `passes=`, and the sentence `cleared`.

```
2026-10-09T09:02:41.118204733+02:00  task.unparsable  v=0.20.0 file=queue/gd.md lasted=43m passes=258  cleared
```

`lasted=` reads as `45s`, `43m`, `1h0m` or `2d3h`. `passes=` is the number of passes that saw the condition.

Two conditions are the same condition when their kind and fields match. The sentence is not compared. The open conditions are kept in `problems-open.json` in the project home. A dispatcher that starts reads that file, so it does not write the open lines again. The first pass of a dispatcher also clears every open condition that pass does not raise.

`config.reload-failed` and `config.record-failed` are opened when a config reload fails. A good reload clears them.

The `lane.limit` kind is opened when a lane's transcript ends in a usage limit or rate limit reply. It carries `model=` and `window=`, and the sentence reads `resets <time>`. It is cleared when the model writes a turn after the reply.

The `lane.trust-dialog` kind is opened while a Claude lane waits on its trust dialog. It is cleared once the lane is seen idle, working or done, or is gone.

The `route.loop-spent` kind carries `step=` with the step whose `loop:` budget is spent and `to=` with its loop exit. The `route.cycling` kind is opened on the pass after 100 passes in a row have moved a task, and is cleared by the first pass that moves nothing. The `task.held` kind carries `task=` and is cleared once `gh` can answer.

The `git.fetch-failed` kind carries `base=`. Its sentence holds git's message, or says the fetch was stopped, and says what the cut uses instead: the base as last fetched, the local branch, or that this checkout has no such branch. It is opened by a failed or stopped fetch of a base. It is cleared by the next fetch of that base that works, or once no queued task names that base any more. A checkout with no `origin` never opens it, and neither does a base that `origin` does not have, such as a branch that only this checkout holds.

Every dispatcher start opens its run with `dispatcher.started`. Its `pid=` is the new dispatcher, and its sentence names the tools the run uses: herdr, each agent CLI a step of a loaded pipeline runs, and the operating system with its kernel. A tool that does not answer `--version` within three seconds is written as `unknown`.

```
2026-12-15T17:21:09.412903551+01:00  dispatcher.started  v=0.20.0 pid=3479300  herdr 0.9.5, claude 2.1.294, linux 6.18.33.2-microsoft-standard-WSL2
```

A start that is refused writes `dispatcher.refused` with the refusal's sentence, whether it was started in a terminal or from the board. The `lock.taken-over` kind carries `dead=` with the pid the stale `dispatch.pid` named, when it named one. The `lock.cleared` kind carries `lock=` with the file name of the task, ledger, publish or archive lock.

The `ledger.unbanked` kind carries `task=` and `step=`, and its sentence says whether the lane had no session or no transcript. The `model.unpriced` kind carries `model=`. It is opened by the first row of that model with no `cost_usd`, and cleared by the next row of the model that has a price, or by a dispatcher pass that finds the config now prices it.

A command that finds `config.toml` or a pipeline does not parse opens `config.broken`, with `file=config.toml` or `file=pipelines`. Most commands go on without a pipeline that will not load, and still open it. The sentence holds the parse error. The next command that loads that file closes it. The line is written only once the project's home is known without the broken file, and a project with no home gets none.

A retired key in `config.toml` and an override that no longer applies open `config.retired-key`, one for each `key=`. A key in the config is named by its dotted path. An override is named by its target, then the keys it set. The overrides are read off the private layer itself: a pipeline patch, a whole-prompt replacement and a config patch that no longer fit the project. The condition closes when a command finds the setup without it. A command that cannot load the tracked config or pipelines cannot tell whether an override still fits, and closes nothing.

The warnings gate that `spoolway dispatch` and the board show before a start opens `doctor.finding` for each finding it shows, with `check=` naming the check. A failed check is named by its label, and any other note by its whole text, each in lowercase words joined by `-`. A note whose text carries a count or a list that changes has its own fixed name instead, such as `retention` or `sync-behind`. The line closes when the gate no longer shows the finding.

```
2026-12-15T17:21:09.913550210+01:00  doctor.finding  v=0.20.0 check=retention  housekeeping.retention_days is 0, so the problem log and every run log are kept forever — set a window: spoolway config set housekeeping.retention_days 30
```

`lane.refused-command` carries `task=` and `step=` from the lane's environment, and its sentence names the command, such as `spoolway queue add --from`, and why it was refused. It is written for a command a lane may not run, and for a `spoolway report` the lane got wrong. It holds no output of the lane. A person's own `spoolway report` is not logged.

`task.refused` carries `file=` with the first three files of the refused submission, then `+N` for the rest, and its sentence is the refusal. It is written by `spoolway queue add --from`, with or without `--dry-run`, and by `spoolway task contract --from`.

`hook.failed` carries `task=` and `event=open`, and its sentence says how the open hook ended. It is written by `spoolway queue add`, and the add queues nothing.

`publish.failed` is opened by a publish that fails, whether the timer or `spoolway publish` ran it. Further failures add no line. The next publish that works closes it, and so does turning sharing off. `update.failed` carries npm's first lines of its error, or brew's last lines. It is written to the log of the project that `spoolway update` ran in, or nowhere when it ran outside any project. The project is only looked up, so a git checkout that is not one yet is not made one.

`board.error` carries `tab=`. It is written when the dispatch tab drops the error of a key press, and when a tab ends the screen with an error. `board.refused` carries `task=` and `panel=`, one of `resume`, `unqueue`, `restart` or `skip`, and its sentence is the refusal the panel shows.

The dispatcher prints the same problems on its own output. There the line starts with the task's id
when it has one, as `<task>: <sentence>`, and the other fields are left out.

## Usage

The kind is the third space-separated field of a line. This command counts the lines of each kind and skips the `cleared` lines:

```
grep -v ' lasted=' ~/.spoolway/logs/<project>.log | cut -d' ' -f3 | sort | uniq -c
```

## Configuration

| Setting | Default | What it controls |
|---|---|---|
| Retention window, `housekeeping.retention_days` | `30` | Days a line is kept. Every command start and a running dispatcher, once a day, delete older entries. `0` keeps every line, and `spoolway doctor` warns. |

## Reference

The type says how a kind behaves. An event writes a line each time it happens. A condition writes a
line when it starts and a `cleared` line when it ends.

### Dispatcher and locks

| Kind | Type | Written when |
|---|---|---|
| `dispatcher.started` | event | A dispatcher started. Carries its pid, herdr, the agent CLIs a pipeline uses and the OS. |
| `dispatcher.refused` | event | `spoolway dispatch` refused to start. |
| `dispatcher.stopped` | event | A dispatcher stopped on ctrl-c, an empty queue, a spend ceiling, or when the board asked it to. |
| `dispatcher.exited` | event | The dispatcher the board started exited on its own. Carries the exit status and the last of what it said. |
| `lock.lost` | event | A dispatcher found `dispatch.pid` no longer named it, and stopped. |
| `lock.taken-over` | event | A stale dispatcher lock was taken over: the last dispatcher crashed. Carries `dead=`, its pid. |
| `lock.cleared` | event | A stale task, ledger, publish or archive lock was cleared. Carries `lock=`. |
| `pass.failed` | event | A pass returned an error. The loop goes on to the next pass. |
| `lock.task-held` | event | A live process still held a task's lock after the wait, so a save, report or edit went ahead without it. |
| `config.reload-failed` | condition | `config.toml` did not reload, so the run stays on the last good one. |
| `config.record-failed` | condition | The last good config could not be recorded in the project home. |
| `reload.refused` | event | A reload request was refused and nothing changed. |
| `reload.answer-failed` | event | The answer to a reload request could not be written. |
| `first-pass.unwritten` | event | The `first-pass` file could not be written, so the dispatch tab's popup stays up. |

### Task files and routing

| Kind | Type | Written when |
|---|---|---|
| `task.unparsable` | condition | A queue file did not parse and was skipped. |
| `task.duplicate-id` | condition | A queue file repeats the id of another queue file, and was skipped. |
| `task.lost-dependency` | condition | A queued task depends on an id that is not a task. The line carries `dep=` with that id. |
| `task.no-base` | condition | A queued task has no `base:`. |
| `task.base-conflict` | condition | A task's `base:` disagrees with its branch or the remote. |
| `task.step-undefined` | condition | A task sits on a step its pipeline does not define. |
| `task.paused` | event | A task was paused because the branch it starts from does not exist. |
| `pipeline.unresolved` | condition | No pipeline could be found for a task. |
| `route.fall-through` | condition | Skipped steps did not settle on a step, so the pipeline's `on_pass` wiring likely cycles. |
| `route.loop-unchecked` | event | A step's loop limit could not be checked because its pipeline went missing mid-pass. |
| `route.loop-spent` | event | A fail was turned aside because its destination used its `loop:`, or its route leads back to a step past its `loop:`. The task went to `blocked`. Carries `step=` and `to=`. |
| `route.sent-back` | event | An unattended run had no one on `blocked`, so the task went back to its step. |
| `route.cycling` | condition | Passes kept moving tasks without the queue settling. |
| `task.held` | condition | `gh` could not say whether a parent's work landed, so the task waits. |
| `step.no-agent` | condition | A lane step reached the scheduler with no `agent:`. |
| `step.agent-undefined` | condition | A step names an agent profile the config does not define. |
| `step.no-run` | condition | A command step names no `run:`. |

### Lanes, launches and hooks

| Kind | Type | Written when |
|---|---|---|
| `lane.limit` | condition | The agent answered with a usage limit or a rate limit. |
| `lane.no-report` | event | A lane reported, or was torn down, after one or more reminders. Carries the count. |
| `lane.stuck` | event | Three answered reminders drew no report, so the lane was torn down. |
| `lane.crashed` | event | The agent exited mid-step and was started again, or a headless turn ended with a non-zero exit code or none. |
| `lane.context-ceiling` | event | The lane passed `session_blocked_ctx` and was stopped. |
| `lane.child-ceiling` | event | The lane held a child process past `dispatch.lane_child_ceiling`. |
| `lane.stop-failed` | event | A lane, or the pane of an earlier step, could not be stopped or closed. |
| `tab.failed` | event | A herdr tab could not be listed, closed or renamed. |
| `lane.prompt-failed` | event | A lane's next opening message could not be sent. It is tried again. |
| `lane.focus-failed` | event | A finished lane's pane could not be focused. |
| `launch.failed` | event | A step could not be started after its last attempt, or its pane never became ready. |
| `launch.retry` | event | A launch failed and will be tried again. The last attempt keeps its own `launch.failed` line. |
| `prompt.stalled` | event | A prompt sat unsent until spoolway pressed Enter again. |
| `session.fresh` | event | A step could not resume or reuse its session and opened a fresh one. Carries why. |
| `lane.trust-dialog` | condition | A lane is waiting on the agent's trust dialog. |
| `hook.not-started` | event | A lifecycle hook could not be started. |
| `hook.stopped` | event | A lifecycle hook was stopped after running past its limit. |
| `command.log-unkept` | event | A failed command step's log could not be copied beside the problem log. |
| `command.unbanked` | event | A background command's Status Log line or ledger row could not be written. |
| `ledger.unbanked` | event | A lane's spend was not written: it had no session, or its transcript was not found. |
| `ledger.write-failed` | event | A ledger line could not be written, or ledger lines could not be read. |
| `model.unpriced` | condition | A model has no price, so its rows have no `cost_usd`. Carries `model=`. |

### Cleanup, git and worktrees

| Kind | Type | Written when |
|---|---|---|
| `lanes.write-failed` | event | `lanes.json` could not be written. |
| `lanes.unparsable` | event | `lanes.json` did not parse, so the pass started from no lane records. |
| `worktree.remove-failed` | event | A worktree could not be removed. |
| `workspace.shared-unknown` | event | Whether a workspace is shared could not be told, so it was left standing. |
| `git.branch-undeletable` | event | A task branch could not be deleted. |
| `git.branch-kept` | event | A task branch was kept because it holds work no remote has, or something still needs it. |
| `git.branch-left` | event | A task branch could not be deleted, so it stays. Carries `branch=`. |
| `git.fetch-failed` | condition | Fetching a base failed, so worktrees are cut from a stale base. Carries `base=`. |
| `worktree.recut` | event | A worktree was missing or half cut, and was cut again. |
| `workspace.reopened` | event | herdr no longer had a task's workspace, so it was opened again. |
| `teardown.held` | event | Cleanup held a task on `blocked`, or on `paused` when an unattended run met the same hold a second time. The task was off its branch, or its uncommitted work could not be recorded. |
| `teardown.retry` | event | A finished task's worktree could not be removed, so cleanup runs again next pass. |
| `archive.index-stale` | event | The archive index was not updated, so its next read rebuilds it. |
| `lane-aliases.kept` | event | A task's herdr lane names could not be removed from `lane_aliases.json`. |
| `teardown.stop-failed` | event | A task's worktree cut could not be stopped before its cleanup or unqueue. |
| `resume.failed` | event | A task a stopping dispatcher parked could not be resumed at the next start. |
| `unqueue.skipped` | event | The board did not unqueue a task because a newer draft is already pending. |

### Commands, config and the board

| Kind | Type | Written when |
|---|---|---|
| `lane.refused-command` | event | A lane ran a command refused inside a lane, or misused `spoolway report`. |
| `config.broken` | condition | A command found that `config.toml` or a pipeline did not parse. Carries `file=`. |
| `config.retired-key` | condition | The config holds a retired key, or an override that no longer applies. Carries `key=`. |
| `task.refused` | event | `task contract` or `queue add --from` refused a task file. Carries `file=`. |
| `doctor.finding` | condition | The warnings gate showed a finding before a start. Carries `check=`. |
| `hook.failed` | event | An issue hook failed during `queue add`. |
| `publish.failed` | condition | A publish failed. A good publish clears it. |
| `update.failed` | event | `spoolway update` failed. Carries npm's or brew's own message. |
| `board.error` | event | The board dropped a key press's error, or a tab closed the screen. |
| `board.refused` | event | A board panel refused a resume, unqueue, restart or skip. Carries `panel=`. |

### Cron jobs

| Kind | Type | Written when |
|---|---|---|
| `job.failed` | event | A cron job could not be read, locked, fired or recorded. |
| `job.open-stopped` | event | An `open` hook a stopped `queue add` left running was stopped. |

## Related

- [The dispatcher](dispatcher.md#the-problem-log) writes most lines, trims the log and keeps `problems-open.json`.
- [Cost accounting](cost.md) covers the copy of the log that a publish makes.
