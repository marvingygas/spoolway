# The problem log

Everything spoolway writes about trouble that points at a fix goes to one file per project,
`~/.spoolway/logs/<project>.log`. This page gives the shape of a line and lists every kind a line
can have.

## The shape of a line

Every line reads on one line:

```
<time>  <kind>  v=<version> <fields>  <sentence>
```

There are two spaces between the four parts, and no other line breaks. Only the sentence holds
spaces of its own.

- The time is RFC 3339 in local time, with the offset.
- The kind comes from the fixed list below. A team that collects many users' logs counts them with
  `cut -d' ' -f3 problems.log | sort | uniq -c`, because the kind is the third space-separated
  field.
- `v=` is the spoolway version that wrote the line.
- The fields are `key=value` pairs separated by one space. No value holds a space. They name the
  task (`task=`), the step (`step=`), the process (`pid=`) or the file (`file=`) the line is about.
  A line has only the fields that apply to it.
- The sentence is what a person reads. A newline in it is written as ` / `, and a sentence longer
  than 300 characters is cut to 300 and ends with `…`.

For example:

```
2026-12-09T15:16:00.085811863+01:00  dispatcher.stopped  v=0.20.0 pid=616  stopped: asked by the board, which was quitting; the board left before it exited
2026-11-30T02:57:17.850711619+01:00  launch.failed  v=0.20.0 task=eval-one-walk-per-load step=review-spec  `review-spec` could not be started: pane `w1:p2` never reached its prompt after 1m00s
```

The dispatcher prints the same problems on its own output. There the task's id leads the sentence,
as `<task>: <sentence>`, and the other fields are left out.

## Kinds

The type says how a kind behaves. An event happens once. A condition holds for as long as its cause
does.

### Dispatcher and locks

| Kind | Type | Written when |
|---|---|---|
| `dispatcher.stopped` | event | A dispatcher stopped on ctrl-c, an empty queue, a spend ceiling, or when the board asked it to. |
| `dispatcher.exited` | event | The dispatcher the board started exited on its own. Carries the exit status and the last of what it said. |
| `lock.lost` | event | A dispatcher found `dispatch.pid` no longer named it, and stopped. |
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
| `task.unparsable` | condition | A queue file did not parse, or repeated another file's id, and was skipped. |
| `task.duplicate-id` | condition | A queue file repeats the id of another queue file, and was skipped. |
| `task.lost-dependency` | condition | A queued task depends on an id that is not a task. |
| `task.no-base` | condition | A queued task has no `base:`. |
| `task.base-conflict` | condition | A task's `base:` disagrees with its branch or the remote. |
| `task.step-undefined` | condition | A task sits on a step its pipeline does not define. |
| `task.paused` | event | A task was paused because the branch it starts from does not exist. |
| `pipeline.unresolved` | condition | No pipeline could be found for a task. |
| `route.fall-through` | condition | Skipped steps did not settle on a step, so the pipeline's `on_pass` wiring likely cycles. |
| `route.loop-unchecked` | event | A step's loop limit could not be checked because its pipeline went missing mid-pass. |
| `step.no-agent` | condition | A lane step reached the scheduler with no `agent:`. |
| `step.agent-undefined` | condition | A step names an agent profile the config does not define. |
| `step.no-run` | condition | A command step names no `run:`. |

### Lanes, launches and hooks

| Kind | Type | Written when |
|---|---|---|
| `lane.stop-failed` | event | A lane, or the pane of an earlier step, could not be stopped or closed. |
| `tab.failed` | event | A herdr tab could not be listed, closed or renamed. |
| `lane.prompt-failed` | event | A lane's next opening message could not be sent. It is tried again. |
| `lane.focus-failed` | event | A finished lane's pane could not be focused. |
| `launch.failed` | event | A step could not be started after its last attempt, or its pane never became ready. |
| `hook.not-started` | event | A lifecycle hook could not be started. |
| `hook.stopped` | event | A lifecycle hook was stopped after running past its limit. |
| `command.log-unkept` | event | A failed command step's log could not be copied beside the problem log. |
| `command.unbanked` | event | A background command's Status Log line or ledger row could not be written. |

### Cleanup, git and worktrees

| Kind | Type | Written when |
|---|---|---|
| `lanes.write-failed` | event | `lanes.json` could not be written. |
| `lanes.unparsable` | event | `lanes.json` did not parse, so the pass started from no lane records. |
| `worktree.remove-failed` | event | A worktree could not be removed. |
| `workspace.shared-unknown` | event | Whether a workspace is shared could not be told, so it was left standing. |
| `git.branch-undeletable` | event | A task branch could not be deleted. |
| `git.branch-kept` | event | A task branch was kept because it holds work no remote has, or something still needs it. |
| `teardown.held` | event | Cleanup held a task on `blocked`: it was off its branch, or its uncommitted work could not be recorded. |
| `teardown.retry` | event | A finished task's worktree could not be removed, so cleanup runs again next pass. |
| `archive.index-stale` | event | The archive index was not updated, so its next read rebuilds it. |
| `lane-aliases.kept` | event | A task's herdr lane names could not be removed from `lane_aliases.json`. |
| `teardown.stop-failed` | event | A worktree cut or hook run could not be stopped before cleanup. |
| `resume.failed` | event | A task a stopping dispatcher parked could not be resumed at the next start. |
| `unqueue.skipped` | event | The board did not unqueue a task because a newer draft is already pending. |

### Cron jobs

| Kind | Type | Written when |
|---|---|---|
| `job.failed` | event | A cron job could not be read, locked, fired or recorded. |
| `job.open-stopped` | event | An `open` hook a stopped `queue add` left running was stopped. |
