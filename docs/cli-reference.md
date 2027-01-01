---
domain: cli
covers: ["src/cli.rs", "src/commands/**", "src/main.rs", "src/screen/**", "src/sync_plans.rs", "src/watch.rs"]
---

# CLI reference

Every command, subcommand and flag, in the order `spoolway --help` prints them. Where a
command has a page of its own, it is linked.

## Global flags

| Flag | Default | What it does |
|---|---|---|
| `-C`, `--repo <DIR>` | current directory's project | Run against this repository |
| `--json` | | Print machine-readable output, where the command supports it |
| `--help` | | Print the full help |
| `--version` | | Print the version |

## The `checkout:` line

Commands that read or write the tracked `.spoolway/` files answer for the checkout they run
in. When that checkout is a linked worktree, they print one line first naming it:

```
checkout: ~/.spoolway/worktrees/checkout-line (task/checkout-line)
```

In the main checkout nothing extra is printed. A linked worktree whose branch has no
`.spoolway/` reads the main checkout's setup, and the line names the main checkout. Under `--json` the same line is one JSON
object, written to stderr so that stdout stays one JSON value a script can parse:

```
{"path":"/home/you/.spoolway/worktrees/checkout-line","branch":"task/checkout-line"}
```

While a project reads its setup from a [source folder](configuration.md#the-source-folder), the
line names that folder, in the main checkout and in a linked worktree with no `.spoolway/`. It
carries no branch, and the `--json` object has no `branch` field:

```
checkout: ~/dev/app-adopt
```

The commands that print it: `pipeline show`, `pipeline check`, `pipeline list`, `pipeline
override`, `pipeline copy`, `pipeline rename`, `prompt contract`, `prompt list`, `prompt
override`, `prompt copy`, `config show`, `config list`, `config get`, `config path`, `config
override`, `doctor`, `jobs list` and `sync`.

## Commands with no JSON form

`--json` is global, but these commands only print text. With `--json` they exit non-zero and
say so instead of printing prose: `pipeline check`, `pipeline override`, `prompt contract`,
`prompt list`, `prompt override`, `config show`, `config get`, `config contract`,
`config override`, `config source`, `template contract`, `hook contract`, `override contract`,
`group list`, `sync`, `queue add`, `queue show`, `prompt show`, `publish` and `whats-new`.

## Your work

### `spoolway`

At a terminal, with no other command typed, opens one screen: five tabs, dispatch, queue,
routines, overrides and eval, in that order. It opens on the dispatch tab. A home-mode project has
no overrides tab. See [the overrides tab](dispatcher.md#the-overrides-tab).

```
spoolway
```

In a main checkout with no `.spoolway/`, no workspace and no `source` line, it first opens a
picker of the repository's other worktrees that hold a `.spoolway/`. `enter` writes the pick as
the `source` line and opens the screen. `esc` leaves and writes nothing. With no such worktree it
prints the same refusal as any other command. See [The source
folder](configuration.md#the-source-folder).

While a project reads a source, every tab shows a dim row under the tab strip, such as `setup
~/dev/app-adopt/.spoolway`.

One `spoolway` runs per project at a time. A second bare `spoolway`, or a typed `spoolway
dispatch`, refuses while this screen is open, or while a dispatcher started from the CLI is
running, printing the one line and exiting without drawing anything:

```
$ spoolway
dispatcher already running
```

A project is `-C <DIR>` or the current directory's repository. A screen open in one project
never refuses one opened in another.

The screen draws on the terminal's alternate screen for as long as it is open, so scrolling up
finds nothing older than the current frame and the mouse wheel does nothing. `q` puts the
terminal back exactly as it was before spoolway started.

The screen draws its first frame before the retention sweep runs. The sweep then runs in the
background, once per start, and deletes what [`[housekeeping]`](configuration.md#housekeeping--everything-spoolway-does-for-its-own-upkeep)
says to delete. When you quit before it finishes, spoolway prints
`spoolway: finishing the retention sweep before it exits…` and waits for it.

The strip is drawn bold, with no colour. Tab labels are written in capitals, each after its
digit in brackets: `[1] DISPATCH`, `[2] QUEUE`. The open tab's label is drawn at normal
brightness and every other label is dimmed. One blank row sits above the strip and one
below it.

The labels sit eight columns apart when they all fit on one row at that gap. Otherwise the
gap is four columns, on every row. When one row still does not fit at four columns, the strip
breaks between two labels, never inside one. The labels then split as evenly as possible
across the fewest rows that fit, in tab order, and earlier rows take the extra label. The
widest row is centred, and every other row starts in the same column as it. A label wider
than the tab is cut at its right edge. Every extra strip row comes off each tab's body.

| Key | What it does |
|---|---|
| `1`–`5` | Open that tab, when no popup or sub-mode of the tab's own is open. The open tab's own digit does nothing. A home-mode project has no overrides tab, so its eval is `4` |
| `←` `→` | Move to the next section or pane, wrapping at either end, when no popup or sub-mode of the tab's own is open |
| `q` | Quit the whole screen, when no popup or sub-mode of the tab's own is open |

Inside the eval tab's filter panel and any popup drawn over a tab, `←` and `→` keep their own
meaning instead.

A key no screen uses, such as `Delete`, `Home` or `End`, is not read as `esc` and types no
character into a search or text box.

All text the screen draws is lowercase. That covers tab-body labels, key lines, popup titles
and sentences, and the details panes. These capitals are allowed:

- Words written in capitals, such as `DISPATCH`, `PIPELINE`, `PR` and `YAML`.
- Month and weekday names and their short forms, such as `August`, `Aug`, `Monday`, `Mon` and
  `Mo`.
- Proper nouns, such as `Windows`, `Unix` and `Jira`.
- The greeting: `Good morning`, `Good afternoon`, `Good evening` and `Working late`, and the
  name that follows it.
- Values read from tasks, routines, jobs and pipelines, shown as the author wrote them.

The test `tui_text_is_lowercase` renders every tab, the details panes and the popups, and
fails on any other word that starts with a capital. Its failure names the screen, the line
and the word, and says what to write instead. Fix the word at its source. Add it to the
test's allowed list only when it falls under one of the cases above.

Every tab keeps column 0 and the last column empty, and leaves two blank rows under its key
line. The tab strip's widest row is centred, and every popup stays centred on its tab. A key line wider
than the tab breaks between two keys, and each broken row starts one column in. Every row it
adds comes off the tab's body.

Every popup drawn over a tab has its border and title in grey teal, 256-colour 109, the same
colour as the dispatch tab's tip row. On its key row, every `[enter]` key and the word after it
are light mint (256-colour 151), and every `[esc]` key and its word are dusty pink (256-colour
181). Both pastels are faint on a light terminal background. The colour follows the key, not the
word, so `[enter] save` is as mint as `[enter] confirm`. Other keys,
such as `[f] search`, and the popup's body keep the terminal's own colour. The key line under
each tab is not a popup and stays dim. Prompts printed straight to a terminal, such as
`spoolway sync`'s, have no colour.

While a popup is open, the screen behind it is drawn dim on every tab. That covers the tab
strip, the tab's frame and its key line, so the popup is the only bright thing on screen. The
whole strip is dim, including the open tab's label. The dim stops at the popup's border. When the popup closes, the tab draws in its own colours again.

The loading spool shows that the screen is busy. It is the spoolway mark alone, six columns by
three rows, in bright white, with no box and no text. It shows when work has been running for 300 ms.
The work that can show it is:

| Tab | Keys |
|---|---|
| Dispatch | `enter` and the stop answers, `u`, and the board's `o`, `r` and `k` with every answer in their menus and confirms |
| Queue and routines | `enter`, the issue question's `enter`, every item in the options menu, every save in a picker, the second stage of a trial, save as routine, every delete confirm, the routines tab's `o`, and the new-job save |
| Overrides | `w`, saving a set value, delete, copying a prompt, saving a pipeline value, and every action in the layer menu: edit, promote, delete and set |
| Eval | The first opening of the tab, a return to a read still running, `r`, the filter panel's `enter`, and `e` |
| Any tab | A switch to another tab |

Moving the cursor, `esc`, `f`, typing in a field, filter or search, and moves inside a picker
never show it. A picker that lists branches first, such as edit lands in, draws only after the
spool has gone. On a tab switch, the spool stays over the tab being left until the next tab
draws its first frame. It sits on a blank patch eight columns by five rows in the middle of the
tab, and the rest of the tab is drawn dim behind it. It switches between the mark's two frames
every 250 ms. It goes the moment the work ends.
Work that ends within 300 ms draws nothing. A pane too small for the patch draws no spool.

When a spool has shown, every key typed while the work ran is thrown away when the work ends, so
a second `enter` does not land on the screen that follows. When it never showed, typed keys are
kept. The exception is the eval tab's read of the ledger. It keeps reading keys while its spool
turns, so a tab's digit and `q` act at once.

The screen checks for changes once a second. The queue tab reads the pending and queue files again, and asks git for the branch, only when a file or the checkout's `HEAD` has changed. The dispatch tab redraws when its board reads a new snapshot, and otherwise waits for the next second or a key.

Each tab draws its own screen, under the strip. The dispatch tab draws the board inside a box
with no title, as wide and as tall as the margin allows, from a `spoolway dispatch` child
it starts and stops. The key line draws under the box, the same as under the queue, routines
and eval screens. The queue and eval tabs draw the queue and eval screens
described below; the routines tab draws the routine list, see
[Routines](planning.md#routines). Typed bare, `spoolway queue`, `spoolway jobs` and `spoolway
eval` print their usage or their tables instead.

The dispatch tab runs no pass itself. `enter` starts dispatching, asking the overrides and
warnings gates as popups first, each only when it has something to say, then spawns a
`spoolway dispatch` child. The warnings gate reads the pipelines from disk when `enter` is
pressed, so it never reports a pipeline deleted since the screen opened, and it does report one
added since. When the pipelines on disk do not load, a popup shows the load error and no child
starts. The moment the child starts, a `Starting dispatcher` popup covers the board, naming no
key: `enter`, the arrow keys and every other key
on this page still reach the board underneath it. It closes once the child's first pass is over,
whatever that pass did, or earlier when the dispatcher starts a lane or a command step. The child
says so by writing its pid to a `first-pass` file in the project's home. The popup does not open again on
a later pass. `enter` again, over a running child, stops it at once when no agent lane or
command step is running and no task is on `queued`.
When a step is running, it opens a popup asking how to stop it, in place of `starting dispatcher` if that is
still up:

```
> let running steps finish
  interrupt them now

[enter] confirm   [esc] close
```

`↑` and `↓` move between the answers. `enter` on `let running steps finish` stops the child the
way `ctrl-c` does: nothing is torn down, and every lane keeps running. `enter` on `interrupt them
now` interrupts every live agent turn and kills every running command step first, parks each of
those tasks on `paused`, then stops the child. `esc` leaves the dispatcher running, and
a second `enter` while a stop is already going does nothing. Starting dispatching again resumes
every task that stop parked. See [Reading the state](dispatcher.md#reading-the-state). With
no step running and at least one task on `queued`, `enter` opens a popup that reads `1 task is
queued and will not start.` (`3 tasks are queued and will not start.` for three) over the answers `stop dispatching` and `keep it running`. `stop
dispatching` stops the child. `keep it running` and `esc` close the popup and leave it running. The
header reads `dispatcher running` and the child's pid, or `dispatcher stopped` with no pid once
it has stopped, next to a count of the steps still working (`3 steps finishing`, `1 step
finishing` for one, left out once none are). `r` and the `o` options menu work whether or not
a child is running. `u` asks whichever dispatcher holds the project's lock, the tab's child or
one started in a terminal, to load every pipeline file and `config.toml` again. The loading
spool turns until the dispatcher answers. A good reload then shows `successfully loaded` for one
second. A refusal opens a popup closed with `enter`. The key line offers `[u] update config` only while a dispatcher holds the lock and a reload has something to load. See
[Updating the config](dispatcher.md#updating-the-config). `q` or `ctrl-c` quits the whole screen
and stops dispatching too.

A child the tab started stays up on an empty queue and the board shows its greeting and `nothing queued`; only
`spoolway dispatch` run from a terminal exits on an empty queue. A child that exits on its own —
a refusal, or a spend ceiling — shows the reason in a popup, closed with `enter`. Ending before
its first pass, including under the `starting dispatcher` popup, shows that reason there instead.

<img src="screenshots/readme/dispatch.png" alt="the dispatcher board">

Bare `spoolway` and the dispatcher its dispatch tab starts print no note on stderr, before,
during or after the screen. A fatal error, such as no project found, still prints as
`spoolway: <error>`. The notes about config keys, ignored overrides and workspace records appear
in the dispatch tab's overrides and "before dispatching" popups instead.

With stdout not a terminal — `spoolway | cat`, a script — it prints the grouped help instead,
the same as `spoolway --help`.

### `spoolway queue`

With no subcommand, prints its usage and exits, the same as `spoolway queue --help`.

Bare `spoolway`'s queue tab draws the queue screen. The left pane lists one row per `group:`
that still has a task to queue or has every task archived. A group with every task already
queued never appears. Below the groups that can be queued, the pane also lists one row per plan
page that no task names yet. See [Queueing a plan](planning.md#queueing-a-plan). The left pane
is titled `groups`. The right pane is titled `tasks` and lists the highlighted group's tasks.
The focused pane's title is drawn in square brackets, such as `[groups]`.
Beside a plan row it says `use /spoolway-tasks`. Each task shows its `pipeline:`, `depends on:`,
`starts from:` and `lands in:`. `starts from:` is the task's own `starts_from:`, else its first
dependency's id, else the same branch as `lands in:`. `lands in:` is the task's `base:`, else the
board's branch.

<img src="screenshots/readme/queue.png" alt="the queue screen">

| Key | What it does |
|---|---|
| `↑` `↓` / `j` `k` | Move the cursor |
| `←` `→` | Switch focus between the groups and tasks panes, and move the brackets with it |
| `esc` | With the tasks pane focused, return focus to the groups pane |
| `space` | Select a group |
| `enter` | Check the selection, queue what can be queued, and show what queued and what did not |
| `o` | Open the options menu of the row the focused pane highlights, titled with its name |
| `f` | Search groups by name, task id and title. The footer reads `[enter] search   [esc] cancel` while you type. `enter` keeps the search and its `search:` row stays drawn, `esc` clears it. The search takes any typed character, such as `ä`, `€` or `🙂`, as one character |
| `h` | Show or hide done groups. A queued group never appears |

The options menu follows focus. Over the tasks pane it offers these items for the highlighted
task, in this order:

| Item | What it does |
|---|---|
| `open task` | Open the task in your editor |
| `edit pipeline` | Pick another of the project's pipelines and write it into the task's `pipeline:`. Listed only on a pending task. See below |
| `edit lands in` | Pick the branch the task's chain lands in, from every local and `origin` branch, and write it into the `base:` of every pending task in its group. Listed only on a pending chain head, the task that depends on no other task in its own group. A head stacked on another group takes only the branch that group lands in |
| `edit depends on` | Pick the task of another group the task's chain stacks on, or `none`, and write it into the task's `depends_on:`. A pick also writes the branch that group lands in into the `base:` of every pending task in the chain's group. Lists the last task of every other pending and queued group, and of each done group whose pull request is still open. Leaves out the current pick and every group that already stacks on this one. Listed only on a pending chain head |
| `gate` | Set or clear a `gate_at` on the task |
| `delete` | Delete the task, when it is pending. See [Deleting pending tasks](planning.md#deleting-pending-tasks) |

Over the groups pane it offers these for the highlighted group. A group with no tasks and no plan
page says `nothing to do here`. To reach them from the tasks pane, press `←` first.

| Item | What it does |
|---|---|
| `open plan` | Open every page the group's tasks name in `plan:`, each distinct page once, in your default browser. Listed only when at least one task's `plan:` is set and not empty. On a plan row, open its page |
| `trial` | Fork the group into a trial. See [Trials](planning.md#trials) |
| `save as routine` | Save the group into `.spoolway/routines/<name>/`. See [Routines](planning.md#routines) |
| `delete` | Delete the group's pending tasks, and the pending tasks that depend on them. See [Deleting pending tasks](planning.md#deleting-pending-tasks). On a plan row, delete the plan page. See [Deleting a plan page](planning.md#deleting-a-plan-page) |

`enter` runs the item under the cursor and `esc` closes the menu. See
[Options menu](planning.md#options-menu).

`edit pipeline` opens a picker of every pipeline the project defines except the task's current one. The picker is titled `pipeline for <task>` and its key row reads `[enter] confirm   [f] search   [esc] back`. `f` searches the list. `enter` writes the pick into the `pipeline:` line of the task's pending file and closes to the queue screen, where the tasks pane shows the new pipeline. `esc` goes back to the options menu. A gate set on the screen stays when the gate picker would offer the same step on the new pipeline. Otherwise the gate is cleared. If the pending file is gone or the task is no longer pending, nothing is written and a popup names the file.

`edit lands in` opens a picker titled `lands in for <task>`. It opens on a `fetching origin…` row while `origin` is fetched, then lists every local branch and every `origin` branch once each, task branches included. A branch only `origin` has shows `origin` beside it. The task's current lands-in branch is left out. If the fetch fails, the list shows the failure and the branches of the last fetch. The key row reads `[enter] confirm   [f] search   [esc] back`. `enter` writes the pick as `base:` into every pending task file of the head's group and closes to the queue screen, where the `lands in:` rows show it. `esc` goes back to the options menu. Tasks of the group that are queued or done are not changed.

Three cases write nothing and open a `lands in not changed` popup that says what to do instead:

| Case | What the popup says |
|---|---|
| The head depends on a task of another group and the pick is not the branch that task lands in. | Change what the head depends on first, or pick that branch. |
| A pending task of another group depends on a pending task of this group, and the pick is not the branch that task lands in. | Change what that other task depends on first. |
| The task was queued, deleted or moved while the picker was open. | Open the options menu again. |

If a file cannot be written, the popup names the files already changed and the files left unchanged. Pick the branch again once the cause is fixed.

`edit depends on` opens a picker titled `depends on for <task>`. It opens on a `checking pull requests…` row while GitHub is asked, through `gh`, which done groups still have an open pull request. Then it lists these rows, each task with its group's name beside it:

| Row | When it is listed |
|---|---|
| `none` | Only while the head depends on a task of another group. |
| The last task of a group | Every other pending group, every other queued group, and each done group whose last task has an open pull request. |

The current pick is left out, and so is every group that stacks on this one, directly or through other groups. A group with more than one last task is left out. `esc` goes back to the options menu while the pull requests are checked.

If the check fails, the list holds no done group, and a notice over it reads `pull request check failed: <reason>. done groups are left out.` and `run gh auth login, then reopen.` The reason is the first line `gh` printed.

The key row reads `[enter] confirm   [f] search   [esc] back`. `enter` on a task writes `depends_on: [<id>]` into the head's pending file. It also writes the branch that task's group lands in as `base:` into every pending task file of the head's group, and closes to the queue screen, where the tasks pane shows the new `depends on` and `lands in:` rows. When that branch is not known, only the head's file is written. `enter` on `none` removes `depends_on:` from the head's file and leaves every `base:` as it is. Tasks of the group that are queued or done are not changed.

Two cases write nothing and open a `depends on not changed` popup that says what to do instead:

| Case | What the popup says |
|---|---|
| A pending task of another group depends on a pending task of this group, and the pick lands in another branch. | Change what that other task depends on first. |
| The task was queued, deleted or moved while the picker was open. | Open the options menu again. |

If a file cannot be written, the popup names the files already changed and the files left unchanged. Pick the task again once the cause is fixed.

`gate` opens a picker of the agent steps the pending task will run. `enter` gates the task at the step
under the cursor, and `enter` on the step already gated clears the gate. `esc` closes the picker
with nothing changed. A step the task walks past is not listed. These are a `first:` step when the task is not its chain's root, a `last:` step while a task above this one in its group runs a `last:` step of its own, and a step its own `skip:` names. Dependents are counted across the pending tasks and the open queue together. A pending task that sets `skip:` is refused when it is queued, so it hides no step in the picker.

Queueing deletes the group's pending tasks from the pending directory. A sibling task
already in the queue or the archive is left where it is. A group that fails validation is
refused and nothing is deleted. See [Queueing a plan](planning.md#queueing-a-plan).

A file in the pending directory that does not parse has no row. The screen names it in a popup
when the tab opens, and again when a file starts to break while the tab is open. A file already
named is not named again until it is fixed and breaks anew. The popup is titled `tasks not listed`
beside queueable groups and `nothing to queue` otherwise.

A task whose start branch does not exist is not queued. Neither is any task in the selection that
depends on it. These tasks stay in the pending directory and the rest of the selection is queued.
See [A start branch that does not exist](tasks.md#a-start-branch-that-does-not-exist).

Queueing a group or a routine ends on a popup naming what queued. A copy of a routine is listed by its routine's name. A task left out is listed under
`not queued, start branch doesn't exist`. A task left out only for its dependency has
`(depends on <id>)` beside it. Under the list, one sentence names each task whose own start branch
is missing:

```
cart-totals starts from task/gh-412-checkout, which doesn't exist. set starts_from: in the task front matter and requeue.
```

Below the list, a line says whether a dispatcher will pick the work up: `dispatcher is running`
or `start the dispatcher to begin working`.

When every task of the selection was queued, the popup has no key row and closes on its own after
2 seconds. While it is up, every key works on the screen beneath it, as if the popup were not
there. A key that opens a popup, a menu, a picker or the filter closes it at once. A popup that
lists tasks left out, or says nothing was queued, ends on `[enter] confirm`, and only `enter`
closes it back to the screen.

With `[issue_tracking]` configured, `enter` first checks the hook's declared tool
requirements and runs its `# spoolway-login:` command. A requirement this machine does not meet,
or a login command that fails, draws a gate naming what is unmet. It ends on
`enter queues it without issue tracking.` and `[enter] confirm   [esc] close`. `enter` queues the group with `tracking:
off` written onto every task, and `esc` returns to the queue screen with nothing queued. A task queued with `tracking: off` fires no
`[issue_tracking]` hook event and is never held waiting on one. See [the shipped hook
scripts](configuration.md#the-shipped-hook-scripts).

When every requirement is met and the batch still has a task with no `ticket:`, `enter` asks
before it opens any ticket. The popup is a checklist of the groups that skip issue tracking for
this run:

```
╭─ issue tracking ─────────────────────────────────────────────────╮
│                                                                  │
│  deactivate issue tracking for selected groups:                  │
│                                                                  │
│  > [ ] cart       3 tasks                                        │
│    [ ] checkout   2 tasks                                        │
│    [ ] search     1 task                                         │
│                                                                  │
│  [enter] confirm   [space] select   [a] select all   [esc] back  │
╰──────────────────────────────────────────────────────────────────╯
```

Each row is a group with at least one task that has no `ticket:`. The count is how many of the
group's tasks the batch queues. Nothing starts ticked.

| Key | What it does |
| --- | --- |
| `space` | Ticks or clears the group under the cursor. |
| `a` | Ticks every group, or clears every tick when all are ticked. |
| `enter` | Queues the batch. A ticked group's tasks get `tracking: off` written onto them and never reach the hook. Every other group's tickets are opened. |
| `esc` | Returns to the queue screen with nothing queued. |

When no group has a task without a `ticket:`, no popup opens. With
`issue_tracking.ask_to_deactivate = false`, the checklist never opens either, on the pending
screen or the routines tab: `enter` opens every group's tickets with no question.
`tracking: off` and `spoolway queue add --no-tracking` still leave a group untracked. See
[`[issue_tracking]`](configuration.md#issue_tracking--a-hook-fired-on-task-events).
While the hook runs, the question closes and the loading spool turns over the tab beneath it.
Every key typed while it runs is thrown away when it returns, even when the spool never showed.
The `queued` popup then opens on `hook executed successfully`, followed by
`queued <n> tasks`, every queued id and the dispatcher line. Like any clean `queued` popup, it
closes on its own after 2 seconds, and keys reach the screen beneath it. When every group was ticked, the hook is never called and the popup has no success line.
Queueing a routine from the routines tab asks the same question and shows the same popups. A
trial never asks and opens no ticket. See
[`open`](configuration.md#open--a-fifth-event-run-by-queue-add-itself).

### `spoolway queue add`

Queue tasks. This is the only way a task enters the queue. See [Queueing a
task](tasks.md#queueing-a-task).

```
spoolway queue add --from <PATH> --base <BRANCH>
```

| Flag | Default | What it does |
|---|---|---|
| `--from <PATH>` | | A task to queue: a file that holds one task, a directory of `*.md` files, or `-` for a `---`-separated stream on stdin. A directory skips dotfiles and links that point nowhere, and names each on standard error. Repeatable. Every task is validated together and written all or none |
| `--base <BRANCH>` | | The branch the whole submission is cut from and merges into. A task's own `base:` wins over it |
| `--dry-run` | | Validate and print what would happen. Writes nothing and opens no ticket |
| `--no-tracking [<GROUP>]` | | Queue a group with `tracking: off` and call no `open` hook for it. Repeatable, once per group. With no group, it covers every group in the batch |

While a dispatcher runs, a task whose `pipeline:` that dispatcher did not load is refused, and
the message says to restart the dispatcher. See [Editing a pipeline while it
runs](dispatcher.md#editing-a-pipeline-while-it-runs).

A task that sets neither its own `base:` nor `--base` is refused by name and nothing is
written. A `base:` that exists only on `origin` is accepted; the worktree is cut from
`origin/<base>` later, with no local branch made for it. A base on neither is refused, naming
both places.

A `base:` that exists locally but not on `origin` is accepted and queued. `queue add`, its
`--dry-run` and `spoolway task contract --from` print one warning on standard error for each
such base, however many tasks name it. The warning names the branch and says to run
`git push origin <base>`. Nothing is pushed. No warning is printed when `origin` cannot be
reached. The queue screen prints no warning.

```
warning: `base: release-0.2` is not on `origin`, so a pull request cannot open against it until it is pushed — run `git push origin release-0.2` before the task hands over
```

A task whose id is already in the queue or the archive refuses the whole batch and writes
nothing. A queue file holds an id under any name, so `dd1 - Copy.md` holds `dd1` as much as
`dd1.md` does:

```
task `cart-totals` already exists at /home/me/.spoolway/proj-ab12cd34/queue/cart-totals.md
```

A task whose id is the name of a routine is refused too, because the lanes of the routine's
copies take the routine's name. Nothing is queued:

```
task id `nite` is the name of routine `nite`, whose copies' lanes are named `nite · <step>`. give this task another id; nothing was queued.
```

When several adds of one id run at the same moment, exactly one is queued and the others are
refused with the same message and write nothing. The queue screen, scheduled jobs and the
routines tab follow the same rule. An add that cannot take the id's lock within three seconds is refused with
`could not lock task`. Run it again.

When several adds of root tasks into one group run at the same moment, one queues its root and
the others are refused. The message names the group and both roots. An add that cannot take the
group's lock within three seconds is refused with `could not lock group`. Run it again.

A task that sets a key that reads as a field of the task contract once case, `-` and `_` are
ignored, such as `gate-at:`, `gateAt:`, `dependsOn:` or `ID:`, refuses the whole batch. The message names the
field. For a field spoolway sets itself, it says to remove the key. See [The frontmatter is
spoolway's](tasks.md#the-frontmatter-is-spoolways).

A task body that still holds its skeleton's `[[…]]` placeholder text refuses the whole batch. The
message names the section. See [One constraint no key can express](tasks.md#one-constraint-no-key-can-express).

A task whose start branch exists neither locally nor on `origin` refuses the whole batch. The
command prints one line for each such task and then `nothing was queued.`:

```
cart-totals starts from task/gh-412-checkout, which doesn't exist. set starts_from: in the task front matter and requeue.
```

See [A start branch that does not exist](tasks.md#a-start-branch-that-does-not-exist).

With no `--from`, it prints a skeleton task to fill in, with a `pipeline:` row to fill in.

A `--from` path under this project's own pending directory is deleted once the batch is
written. A `--from` path anywhere else, including `-`, is read and left alone. When an `open`
hook fails, the ids it already returned are written back into the files in the pending
directory. A file anywhere else is never written. The failure message lists, task by task, which
ids were written into `pending/` and which were not. It names each task whose ticket you must
close by hand.

```
    ids      written into pending/: c2
             not written — only files in pending/ are updated: c1 (outside pending/); close those by hand first
```

A task whose `task-<id>` worktree or `task/<id>` branch is still on disk refuses the whole batch.
Those are the leftovers of an earlier task with that id, such as one whose queue file was
deleted. Nothing is queued. The message names the worktree and the branch, the `git worktree
remove --force` and `git branch -D` commands that drop them, and the `git branch -m` rename that
keeps the work. A task whose `task/<id>` branch only `origin` still has is refused too. The message
names `origin/task/<id>` and the open pull request opened from it, when `gh` lists one. It gives
`git push origin --delete task/<id>` to drop the branch, which also closes that pull request, and a
`git fetch` and `git push` pair that keeps its commits under another name. `queue add` lists
the branches on `origin` once for the whole batch, however many tasks it holds, and gives up after
10 seconds. The same listing answers the start-branch and base checks. An `origin` that cannot be
asked refuses nothing. The queue screen and routines refuse the same id. A task still in the queue is
reported as already existing instead. See [A start branch that does not
exist](tasks.md#a-start-branch-that-does-not-exist).

With `[issue_tracking]` configured, it checks the hook's declared tool requirements and runs its
`# spoolway-login:` command first; an unmet requirement or a failed login prints the same gate
the queue screen draws. A failed login shows as a `login` row naming the command and a `failed`
row with the first line of its stderr, for example `acli jira auth status` and `✗ Error:
unauthorized: ...`. At a terminal it waits for `enter` to
queue with `tracking: off` written onto every task, or `esc` to back out. With no terminal it
proceeds the same way without waiting. Otherwise it opens a ticket per task. It calls no `open`
hook for a task that sets `tracking: off` itself. A batch's other tasks still call it, and a
failure there, or a hook still running after 60 seconds, refuses the whole batch and queues nothing. See
[`open`](configuration.md#open--a-fifth-event-run-by-queue-add-itself).

`--no-tracking` gives the queue screen's issue question from the command line. `--no-tracking
checkout` queues every task of the group `checkout` with `tracking: off`. The other groups open
their tickets as before. Repeat the flag for more groups. On its own, as in `--no-tracking --from
tasks/`, it covers every group in the batch, and the word after it is read as a group only when
it is not a flag. An empty group name, as in `--no-tracking ""`, is refused. The flag is accepted
with no hook configured, where it only writes `tracking: off`. `--dry-run` checks it too.

A group that no task in the batch belongs to is refused before the hook runs, and nothing is
queued:

```
spoolway: --no-tracking names `chekout`, but no task in this batch belongs to that group.
the batch's groups are cart, checkout, search.
fix the group name, or drop the flag to open every group's tickets. nothing was queued.
```

The command prints one row for each issue the hook answers. A group's issue reads `group issue`
and a task's issue reads `task issue`. The status is `created`, `kept` or `FAILED`. The queue
screen does not list these rows.

```
issue_tracking: opening tickets for group `cart`

  group issue  created   KAN-60        cart
  task issue   created   KAN-61        cart-empty-state
  task issue   created   KAN-62        cart-totals
```

### `spoolway queue list`

Print whether a dispatcher is running, then one row per task: TASK, PIPELINE, STEP, STATE,
NEXT, grouped by `group:`.

```
spoolway queue list
spoolway queue list --json
```

STATE is always 13 characters wide, the same as on the board, so NEXT starts at the same column whatever states the rows are in. A running command step that has no pane reads `● running` in STATE. This table has no TIME column. The board's TIME column shows how long the run has gone.

`--json` prints the dispatcher's pid, one object per task, and an `unparseable` array. The `state` of a running command step is `running`, with no time.
While a dispatcher runs, NEXT is routed on the pipelines that dispatcher loaded at start. See [Editing a
pipeline while it runs](dispatcher.md#editing-a-pipeline-while-it-runs).

On a paused or blocked row, STEP and the `--json` `stage` name the step the stop came from, so a
script that finds paused or blocked tasks matches `state`, not `stage`. A task a failed issue hook
stopped reads `● hook failed` in STATE and `hook_failed` in the `--json` `state`. Its STEP and
`stage` read `queued` or `done`, the stage the hook stopped it on.

While a job firing waits on its `open` hook, the list has a row for each task id the hook is
opening a ticket for. The row has STATE `queued`, no pipeline, and NEXT reads
`opening ticket 13s (stopped at 1m)`. The row goes when the hook answers and the task takes its
place in the queue. In `--json` the row is in `tasks` with an empty `pipeline`, so a script that
reads `tasks` as task files should skip a row with no `pipeline`.

```
nite-1   queued   ○ queued   opening ticket 13s (stopped at 1m)
```

While a task's worktree is being cut, its NEXT reads `cutting worktree 24s (stopped at 10m)`.
The cut stops after 10 minutes. See [Git hooks in a
cut](dispatcher.md#git-hooks-in-a-cut).

```
hang3    quick   queued   ◌ starting   cutting worktree 24s (stopped at 10m)
```

A file in the queue that does not parse has no row. A file that holds an id another file holds,
such as `dd1 - Copy.md` beside `dd1.md`, has no row either. The dispatcher skips both. Under the
table, the text output lists the files that do not parse under one heading, and the files that
hold an id already in use under another. Each file is listed with its reason. In `--json`, each
entry of `unparseable` has a `path`, an `error` and a `duplicate` boolean, which is `true` for a
file that holds an id already in use.

A task whose pipeline is missing still has a row, and the other rows are drawn as usual. A task
that names a pipeline that does not exist reads `held`, and one with no pipeline reads `unknown`.
NEXT says why. The command still exits 0, and `spoolway pipeline check` names
the task.

| NEXT reads | When |
|---|---|
| ``<name> is gone: set `pipeline:` in the task file (board: open task) to one that exists, then resume it. Branch and commits kept`` | The task's `pipeline:` names a pipeline that does not exist, and the task is paused or blocked. The row reads `held`. For any other task the line ends ``it then carries on by itself`` in place of ``then resume it``. |
| ``has no pipeline — set `pipeline:` in the task file`` | The task file has no `pipeline:`. |
| ``` `<id>` is not a task — fix `depends_on` ``` | A queued task depends on an id with no task in the queue and no task in the archive. |
| ``` `<a>`, `<b>` are not tasks — fix `depends_on` ``` | The same, for several ids. |
| `→ <step>` | A command step has exited non-zero. The step is the destination of its failure: its `on_fail`, or `blocked` when it has none, or `blocked` when that step has used its `loop:` or its route leads back to a step past its `loop:`. |

A dependency whose queue file does not parse is still a task. A task waiting on it reads
`waiting on: <id>`.

### `spoolway queue show <task>`

Print one task file.

### `spoolway queue route <task>`

Print the steps of the task's own pipeline that the task runs, in step order, with the step the task is on marked, and where resuming it on the board sends it. The command only reads, and a lane may run it.

```
spoolway queue route <task>
spoolway queue route <task> --json
```

The first line names the pipeline and says where the task stands. A task on `hook_failed` reads `hook failed at <event>: <reason>`, such as `hook failed at done: error connecting to api.github.com`, and no step is marked. Each step shows its id, its description and its routes. A step with a `gate:` says which outcome waits for a person: `A pass waits for a person.`, `A fail waits for a person.` or `A pass or a fail waits for a person.` The `blocked` step is not listed.

A step the task walks past is not listed either: one its own `skip:` names, a `first:` step when the task is not its chain's root, and a `last:` step while an open task above this one in its group runs a `last:` step of its own. The step the task is on is the exception, and stays listed and marked even when it is one of these. Every `pass →` and `fail →` route names the step a report really writes, followed past any step the task walks past. If `test` passes to a `last:` step `suite` that passes to `document`, a task with a dependent in its group reads `pass → document` under `test`, and `suite` has no entry.

```
impl_ui — held at look, waiting for a person

  implement         Write the code to satisfy the task's acceptance criteria.
                    pass → review-spec · fail → blocked
  …
▸ look              Open the changed screen, drive it, and read back what
                    it actually renders. A pass waits for a person.
                    pass → e2e · fail → implement
  …

Resuming on the board sends it to e2e.
To send it to another step, in your own shell:
  spoolway resume example --stage <step>
```

The last lines apply to a task on `paused` or `blocked`. They name the step `spoolway resume <task>` sends it to, past any step the task walks past. A task in any other state ends with `It is not held, so there is nothing to resume.` A task whose `stage:` is not a step of its pipeline reads `at \`<stage>\`, a step this pipeline does not have`, and marks no step.

A task on `hook_failed` has no step to resume at. After the step list it prints the hook's last output, then names the two ways out, each with its board key and its shell command:

```
impl — hook failed at done: error connecting to api.github.com

  implement         Write the code to satisfy the task's acceptance criteria.
                    pass → review-spec · fail → blocked
  …

The hook's last output:
  no pull requests found
  github.sh: command failed (exit 1)

To run the done hook again: [r] on the board, or in your own shell
  spoolway resume rel
To skip it and archive the task: [k] on the board, or in your own shell
  spoolway resume rel --skip-hook
```

For a `queued` or `started` hook, the second way reads `To skip it and start the task`. The lines for `--stage` are not printed.

`--json` prints the same facts as one object. A step's `gate` is `"on_pass"`, `"on_fail"`, `"always"` or `null`.

While a dispatcher runs, the command routes on the pipelines that dispatcher loaded at start, so the step it names is the one `spoolway resume` takes.

### `spoolway queue pause <task>`

Interrupt the task's live lane and park it on `paused`. A task already on `paused` stays as it is, so `spoolway resume` still sends it to the step it stopped on. A task on `hook_failed` stays as it is too. The command prints that the task is held on `hook_failed` and that `spoolway resume <task>` runs its hook again. `pause` in the board's options menu does the same.

```
spoolway queue pause <task> [--force]
```

| Flag | Default | What it does |
|---|---|---|
| `--force` | | Kill a running command step and pause anyway. Without it, a task running a command step is refused |

### `spoolway queue resume <task>`

Resume one task, the way the `(next)` row of the board's `r` picker does. It sends a `blocked`, `paused` or `hook_failed` task on exactly as `spoolway resume <task>` does. It also restarts a task that stands on a step with nothing running behind it, such as one whose lane stopped on a question nobody answered. While a dispatcher runs, it routes on the pipelines that dispatcher loaded at start.

A task that is still `queued`, has a live lane or running command on its step, or is `blocked` with an unblocker lane that is live or starting is refused. An archived task is refused with "nothing to resume". The refusals are the ones `spoolway resume` gives. See [`spoolway resume <task>`](#spoolway-resume-task).

### `spoolway queue unqueue <task>`

Take any stopped task back to the pending directory, with no prompt, whether a dispatcher runs or
not. It takes exactly the tasks the board's `unqueue` takes: a task on `queued`, and a task on
`paused`, `blocked` or `hook_failed` with no live agent lane, no unblocker lane at work and no
worktree cut going. Every task after it in its group goes with it, directly or through another
task. Each keeps its `group:` and `depends_on:`, with every reserved key, `hook_paused:`,
`hook_error:`, `missing_start_branch:` and `parent_work_tip:` stripped. The tasks' running hooks are stopped and their
files under `tracking/` are removed. A task paused by its own `gate_at:` keeps that `gate_at:`.
A cut task gets back the `starts_from:` you gave it, and none when you gave none.
`spoolway queue add --from` takes the result again unchanged.

```
spoolway queue unqueue <task>
```

The command takes no flags. Passing `--force` or `--all` is the argument parser's
unknown-argument error.

A task that has started has its checkout torn down first, the way cleanup does for a finished
task. The command stops the task's lanes and runs, adds what the lanes spent to the usage ledger,
removes the worktree and deletes the local `task/<id>` branch, even when the branch holds commits
no remote has. It makes no commit, so work nobody pushed is lost. The worktree goes whichever
branch it is on, including another branch, a detached HEAD, or the middle of a rebase, merge,
cherry-pick or revert. Only `task/<id>` is deleted. Any other branch, the remote branch and any
pull request stay. A borrowed checkout is left standing.

The command prints what it did, in this order. It decides what it deleted by the same rule as the
board's popup, but says it in its own words. The `last:` sentence is the popup's, joined onto one
line.

- A deletion line, only when it deleted a branch or a worktree. It reads `deleted branch <branch>
  and its worktree` when it deleted both, `deleted branch <branch>` when the task had a local
  branch and no worktree, and `deleted worktree <path>` when it had a worktree and no local
  branch. A task that never started, or that ran in a borrowed checkout, prints no such line.
- `<task> is past its last: step <step>. unqueueing leaves no other task to run them.`, only when
  the popup would show it. The task left at the end of the group walked past a `last:` step that
  no task is left to run. Several tasks or steps are named in the one line. Nothing runs the step
  again. See [Unqueue panel](dispatcher.md#unqueue-panel).
- One line for each task it moved, the task you named first.

```
$ spoolway queue pause sessions
paused `sessions`
$ spoolway queue unqueue sessions
deleted branch task/sessions and its worktree
login is past its last: step suite. unqueueing leaves no other task to run them.
unqueued `sessions` → /home/you/.spoolway/shop/pending/sessions.md
unqueued `profile` → /home/you/.spoolway/shop/pending/profile.md
unqueued `settings` → /home/you/.spoolway/shop/pending/settings.md
```

A running task is refused. The command names the pause command to run first and changes
nothing:

```
$ spoolway queue unqueue sessions
`sessions` is running step implement — unqueue takes a stopped task only.

  to stop it where it is, then unqueue it:
      spoolway queue pause sessions
      spoolway queue unqueue sessions

nothing was changed.
```

The pause command it names is the one that works for that task. A task running a command step is
told to run `spoolway queue pause --force <task>` instead, which throws away the command's work in
progress, because the plain pause refuses to do that. A task whose worktree is still being cut is
told to wait for the cut to finish, because pausing does not stop it. If that task is on a working
step rather than a stopped one, it is told to pause it as well, so the step does not start when
the cut ends.

A task on `done` is refused too, with no pause command, because the dispatcher archives a done
task on its own:

```
$ spoolway queue unqueue login
`login` is done — unqueue takes a stopped task only, and a done task is archived on its own.

nothing was changed.
```

A copy of a routine is deleted instead, when a routine file under `.spoolway/routines/` has the
copy's `routine:` as its `id:`. Nothing is written to the pending directory. The command prints
the routine file's path, and the routine stays there to queue again. A copy that has started loses
its checkout and branch first, like any other task.

```
$ spoolway queue unqueue prune-1
deleted `prune-1`, a copy of the routine in /path/to/repo/.spoolway/routines/maintenance/weekly/prune.md — it is still there to queue again
```

A copy whose routine file is gone goes to the pending directory like any other task. So does a
copy that a task going to pending in the same unqueue depends on. See
[Routines](planning.md#routines).

A draft already in pending for the task or for any task carried with it refuses the whole move
before anything is torn down. If the worktree cannot be removed, the task stays queued. Remove the
worktree by hand, then run the command again. The command is also refused when the multiplexer
cannot list its lanes, for example when it is not running, and when another process holds the
task's lock. Nothing is torn down in either case. Run the command again once the cause is gone.

### `spoolway group list`

Print one line per group with open tasks: the group, how many tasks are open, and their ids.
After the groups, it prints one line for each plan page that no task with a `group:` names,
newest first. In home mode a task in any clone of the workspace counts. A plan line always reads `0 open — plan <path>`.

```
$ spoolway group list
auth                          2 open — auth-api, auth-session
pipeline-handover             1 open — pipeline-and-prompts
search                        0 open — plan /home/you/.spoolway/shop-4k2p9x/plans/2026-10-21-search.html
```

If the plan pages cannot be read, the group lines still print. A notice on stderr names the
path that failed. In home mode that path can also be another clone's pending, queue or archive
folder, or the workspace's `project.toml`.

### `spoolway dispatch`

Run the pipeline. It prints one line per pass and keeps running until the queue is empty.
`ctrl-c` stops the run. Bare `spoolway`'s dispatch tab draws the board instead of printing —
see [`spoolway`](#spoolway).

Every run is unattended: a lane starts on `blocked` for every blocked task, and nothing waits for
a person. `spoolway dispatch` takes no flags. It refuses to start while `unattended.blocked_model`
is blank. See [Unattended runs](pipelines.md#unattended-runs).

`spoolway dispatch` asks herdr which pane it is running in and refuses to start outside one.
See [The dispatcher](dispatcher.md#running-it).

Before anything else, each pre-loop check prints its own line as it returns:

```
  spoolway dispatch

  starting
    ✓ queue read            12 tasks
    ✓ task routes           impl_ui, impl, release
    ✓ backend available     herdr
    ✓ git identity
    ✓ index lock
    ✓ backend checkout
```

A check still running names what it is waiting on, in place of the `✓`. `backend available`
names the backend, with no version.

Before it starts, it checks every live task's `pipeline:` field. A task with no `pipeline:` refuses
the whole start and dispatches nothing:

```
refusing to start: task `auth-refresh` has no `pipeline:`
  set `pipeline:` to one of: bugfix, impl, impl_fast, impl_lite, impl_tdd, impl_ui, release.

nothing was dispatched.
```

A task that names a pipeline that does not exist, such as one whose file was renamed or deleted
while the task was paused or blocked, does not refuse the start. The dispatcher holds that one task
and runs every other. The held line leads with the way out: set `pipeline:` in the task file to a
pipeline that exists. The board's `open task` opens the file. A paused or blocked task is then
resumed. Any other task carries on by itself, because `resume` refuses a task that is not stopped.
The branch and commits are kept, and the task carries on from the step it stood on.

It checks every live task's `base:` too. A task not yet cut whose base exists neither locally nor
on `origin` refuses the whole start:

```
refusing to start: task `cart-totals` is based on `task/gh-412-checkout`, which
exists neither locally nor on `origin`
  set `base:` in cart-totals to a branch that exists.

nothing was dispatched.
```

Each question to `origin` about a base is given up after 10 seconds. An `origin` that cannot be
asked, because it is offline, refuses the connection or does not answer in time, does not refuse the
start. The running dispatcher holds that one task and asks again on the next pass. An `origin`
that answers that it has no such branch does refuse the start.

A dependent whose `base:` disagrees with the `base:` of any dependency that is not `done` does not
refuse the start. The dispatcher starts and runs the other tasks. Every pass holds that one task
and prints the reason, which is also written to the problem log:

```
! task `cart-discounts` is based on `main` but depends on `cart-totals`, which is based on `plan/demo` — a chain has one base. set `base:` in cart-discounts to `plan/demo`.
```

See [Tasks and the queue](tasks.md#what-only-holds-across-a-set) for the other two shapes and for
what happens to the same problems once a run is already going.

If another dispatcher, or a screen opened with bare `spoolway`, already holds the project, it
prints the same line and exits:

```
dispatcher already running
```

Queueing a batch while another dispatcher already holds the lock works the same way: the batch
is written, and the running dispatcher picks it up on its own next pass.

When an [overrides layer](configuration.md#the-overrides-layer) is active, it shows what is
patched and waits for an answer:

```
  overrides are active for this project

    pipelines/impl.yml        2 keys      implement.model, test.timeout
    prompts/reviewer          whole file
    config.toml               1 key       agents.claude.concurrency

  > start dispatching
    don't ask again until this changes

  [enter] confirm   [esc] close
```

An entry the load left out draws its own row instead of its keys, labelled the same way:

```
    pipelines/release.yml  publish  ignored — names both `run:` and `agent:`
```

Every other row, the title and the answers are unchanged. `↑` and `↓` move between the answers.
`don't ask again until this changes` starts the run and hides the screen until the layer changes
or the set of ignored entries changes. An entry that stops fitting
with no override file touched brings the screen back. See [the overrides
layer](configuration.md#the-overrides-layer).

It then shows a warnings screen, built from `spoolway doctor`'s own cheap checks, and waits for
an answer:

```
before this run starts

settings
  unattended has no ceiling: set unattended.max_output_tokens or
    unattended.max_cost_usd

files
  1 file(s) are behind this spoolway — run spoolway sync to apply them

problems
  prompt `archivist`: missing
  issue tracker: compact-ctx-launch stopped because its issue could not be marked as started
    (error connecting to api.github.com). fix that, then run
    `spoolway resume compact-ctx-launch`. log:
    ~/.spoolway/project/tracking/compact-ctx-launch · started.log

> start dispatching
  hide until these change

[enter] confirm   [esc] close
```

A line names the setting and its state, and nothing else. A base that tasks are cut from the local
branch of adds a line under `settings`. That is the case when the project has no `origin`, or when
this checkout has no `origin/<base>`:

```
no `origin` remote — tasks are cut from the local `main`, unpushed commits included
`origin` has no `main` here — tasks are cut from the local `main`, unpushed commits included
```

The check reads refs already on disk and asks `origin` nothing. What to do about it is in
[Configuration](configuration.md). A failed task hook is the exception: its row under `problems`
also names the event, the task, the exit code, the command that clears it and the log path. See
[`[issue_tracking]`](configuration.md#issue_tracking--a-hook-fired-on-task-events). Each section is skipped when it has nothing to say, and the
whole screen is skipped, with nothing drawn, when all three are empty. `hide until these change`
starts the run and stores its own fingerprint of the rendered lines, separate from the overrides screen's, and the screen returns
as soon as any line differs from it.

`esc` on either screen ends the command. Bare `spoolway`'s dispatch tab asks the same two things
as popups of its own, with the same answers, before it starts a dispatcher — see
[`spoolway`](#spoolway) — so hiding one there quiets this screen too, and the other way round.

The overrides screen, the warnings screen and the workspace notice below each take the alternate
screen before drawing, the same way bare `spoolway`'s screen does: that is what keeps a herdr pane
from turning a cleared frame into scrollback. Bare `spoolway`'s dispatch tab skips the overrides
and warnings screens — it already asked those two as popups of its own, on the one alternate
screen it holds. Its child dispatch run still reaches the workspace notice, but that child owns no
terminal, so the notice only prints there, without a screen, rather than waiting for a key.

Once the lock is taken, a last checklist row, `workspace`, prints once the run's own workspace
is found or opened. A failure to find or open it is shown instead, on its own notice with only
`[enter] continue` to press.

| Exit code | Meaning |
|---|---|
| `0` | The run finished |
| `3` | Empty queue and no job enabled |
| `4` | Another dispatcher or screen already holds the project |
| `1` | Any other error |

### `spoolway dispatch reload`

Ask the running dispatcher to load every pipeline file and `config.toml` again, without stopping
any lane. It writes a request, waits for the answer to that request and prints it. It does not
start a run, and it takes no flags. `--json` is refused.

A reload refuses a config whose `unattended.blocked_model` is blank.

```
$ spoolway dispatch reload
successfully loaded
```

| Outcome | Prints | Exit code |
|---|---|---|
| The dispatcher loaded the new files | `successfully loaded` on stdout | 0 |
| The dispatcher refused | The whole refusal on stderr: what is in the way and how to fix it | 1 |
| No dispatcher is running | Two lines on stderr, and no request is written | 1 |
| The dispatcher stopped before it answered | That it stopped before answering, on stderr | 1 |

A refusal changes nothing, and the run stays on what it had:

```
reload refused — nothing changed, the run is still on what it had:
  fix-login: sitting on `review`, which pipeline `feature` no longer defines
  put `review` back in feature.yml, or wait until fix-login has left it, then reload again.
```

With no dispatcher running it prints this, so it works even when a pipeline file or `config.toml` is broken:

```
no dispatcher is running, so there is nothing to reload.
  spoolway dispatch    # a new run loads every file as it is now
```

The command has no timeout of its own. It waits until the answer lands, or until the project's
lock stops naming the dispatcher it asked. A dispatcher answers at the top of its next pass, which
on Linux starts as soon as the request is written, and on other systems within 10 seconds. See
[Reloading](dispatcher.md#reloading).

### `spoolway issue show <reference>`

Read one issue through the `[issue_tracking]` hook's `fetch` event and print it as JSON:
`ref`, `url`, `title`, `state`, `labels`, `body`, `comments`.

```
spoolway issue show <reference>
```

The reference is passed to the hook as `SPOOLWAY_REF`, exactly as typed. Refused when no hook
is configured or the hook has no `fetch` branch, and fails when the hook runs past 60 seconds. See
[`fetch`](configuration.md#fetch--a-sixth-event-run-by-spoolway-issue-show).

### `spoolway jobs`

With no subcommand, prints its usage and exits, the same as `spoolway jobs --help`.

Bare `spoolway`'s routines tab is the only place that writes a cron job. A routine's options
menu offers `edit schedule`, and `deactivate job` or `activate job` for its one job; a
routine with two or more jobs offers `deactivate job <name>` or `activate job <name>` for each.
`activate job` is refused, writing nothing, while another job on the routine is active. No menu
deletes a job; `delete routine` deletes the jobs on the routine it removes. A job whose routine
is not a listed one gets a row of its own under the routines, whose menu offers `edit schedule`
alone.

See [Jobs](jobs.md).

### `spoolway jobs contract`

Print the job format: both store paths, every `[jobs.<name>]` key with its default, the cron
grammar, and the one-name-in-both-stores refusal, closed with a sample table to copy.

```
spoolway jobs contract
spoolway jobs contract --json
```

`--json` prints the same facts as one object. See [Jobs](jobs.md).

### `spoolway jobs list`

Print every job as a table: `NAME`, `SCOPE`, `SCHEDULE`, `PIPELINE`, `NEXT`, `LAST`.

```
spoolway jobs list
spoolway jobs list --json
```

`NEXT` reads `inactive`, `bad expr`, `never`, or the next firing time. A job whose table holds an
unknown key gets a `warning:` line under the table. `--json` prints one object per job, with its
unknown keys under `unknown_keys`. See [Jobs](jobs.md).

### `spoolway eval`

What each pipeline costs to run, grouped one way at a time. It always prints the lanes table, on
totals columns unless `--per-task` is given.

```
spoolway eval
```

Bare `spoolway`'s eval tab draws the interactive eval screen instead.

<img src="screenshots/readme/eval.png" alt="the eval screen">

| Key | What it does |
|---|---|
| `[←→]` | Cycle through the lanes, directory and trials tables |
| `[↑↓]` | Move the cursor |
| `[a]` / `[d]` | Open the sort popup, ascending or descending |
| `[t]` | Switch the lanes table between totals and per task, and the directory table between totals and per session |
| `[f]` | Open the filter panel |
| `[e]` | Export the table on screen, in the view drawn, to `.spoolway/evals/eval-by-<by>-<view>-<date>-<time>.csv` |
| `[r]` | Refresh |
| `[p]` | Publish this host's CSV now, only while `[shared]` is set. See [Publishing from the tab](eval.md#publishing-from-the-tab) |
| `[q]` | Quit |

| Flag | Default | What it does |
|---|---|---|
| `--by <group\|task\|pipeline\|step\|version>` | `pipeline` | What one lanes-table row stands for |
| `--pipeline <NAME>` | | One pipeline only |
| `--step <STEP>` | | One step only |
| `--pipeline-version <X.Y>` | | One pipeline version only |
| `--group <NAME>` | | One group's runs |
| `--task <ID>` | | One task's runs |
| `--since <WHEN>` | | Start of the window: a duration ago (`24h`, `7d`), a date (`2026-08-01`) or a month (`2026-08`) |
| `--until <WHEN>` | | End of the window, same forms |
| `--all` | | Every project |
| `--project <NAME>` | | One named project |
| `--trial <ID>` | | One trial's arms. With `--by task`, one row per arm and a delta line per arm against the first |
| `--discard <ID>` | | Delete a whole trial: every arm's task, worktree, branch, pane and run files. The ledger rows and the source group stay |
| `--force` | | `--discard` only: stop live lanes and discard anyway |
| `--csv` | | Print the lanes table's rows as CSV: the drawn view's columns as raw numbers, plus `project`, and `run` and `complexity` under `--by task` |
| `--per-task` | | Print each turn, token, cost and time figure divided by the row's tasks. `--csv` and `--json` then carry the per-task columns. Not with `--discard` |
| `--sort <column>[:asc\|:desc]` | | Sort the rows by one column, descending when the direction is left off. Not with `--discard` |

`--json` prints `{"by", "rows", "total", "commands"}` rather than a bare array, with an empty `rows` when no lane matches. Each row carries the same columns as `--csv`, and `total` follows the same view. `commands` holds the command steps table. `--csv` prints the lanes table only, and its last line is labelled `total`, or `average` under `--per-task`.

See [Comparing pipelines](eval.md).

### `spoolway publish`

Write this host's whole ledger as one CSV file, and copy its finished task files and problem log, into the shared
folder named by [`[shared]`](configuration.md#shared--publish-the-ledger-for-a-team).

```
spoolway publish
```

It prints the file and the number of rows, then the task folder, how many task files it holds and
how many this publish added, then the problem log, how many lines it holds and how many are new.
When the publish dropped lines older than `[shared] retention_days`, the third line ends with how
many. A project with no problem log prints no third line:

```
wrote   /mnt/team/spoolway/alice/alice-laptop-3f9a/github.com-acme-webshop.csv  1,204 rows
wrote   /mnt/team/spoolway/alice/alice-laptop-3f9a/github.com-acme-webshop/tasks/  163 tasks, 2 new
wrote   /mnt/team/spoolway/alice/alice-laptop-3f9a/github.com-acme-webshop/problems.log  251 lines, 3 new
```

When the shared folder is a git clone, it also prints the remote it pushed to:

```
wrote   /mnt/team/spoolway/alice/alice-laptop-3f9a/github.com-acme-webshop.csv  1,204 rows
wrote   /mnt/team/spoolway/alice/alice-laptop-3f9a/github.com-acme-webshop/tasks/  163 tasks, 2 new
wrote   /mnt/team/spoolway/alice/alice-laptop-3f9a/github.com-acme-webshop/problems.log  251 lines, 3 new
pushed  git@github.com:acme/spoolway-shared.git
```

A publish that dropped old lines from the shared problem log says so at the end of that line:

```
wrote   /mnt/team/spoolway/alice/alice-laptop-3f9a/github.com-acme-webshop.csv  1,204 rows
wrote   /mnt/team/spoolway/alice/alice-laptop-3f9a/github.com-acme-webshop/tasks/  163 tasks, 2 new
wrote   /mnt/team/spoolway/alice/alice-laptop-3f9a/github.com-acme-webshop/problems.log  251 lines, 14 new, 38 older than 180 days dropped
pushed  git@github.com:acme/spoolway-shared.git
```

The file is `<dir>/<person>/<hostname>-<id>/<repo>.csv`. See [Published as CSV](cost.md#published-as-csv)
for what the rows hold. The rows come from the ledger alone. Beside it, every `archive/<id>.md` of
the project is copied as written to `<dir>/<person>/<hostname>-<id>/<repo>/tasks/<id>.md`, so lane
text and absolute paths reach the share. The first publish after an upgrade copies the whole
archive. A task the local sweep deletes stays in the share. A later task that reuses its id leaves
both records: the older one is renamed `<id>.<YYYY-MM-DD>.md`. The project's problem log is copied
as written to `<repo>/problems.log`: a publish adds every local line it does not hold, in the local
order, and a line the local trim drops stays until it is older than `[shared] retention_days`.
Each publish drops the older lines from this host's copy, and never copies an older local line back.

| Case | What happens |
|---|---|
| `[shared] dir` is blank, or `enabled = false` | Nothing is written. The command says why and exits 0. |
| The project has no `origin` remote | Nothing is written. The command exits with an error that names the two ways out: `git remote add origin <url>`, or `enabled = false` under `[shared]` in the overrides file. |
| `dir` is not an absolute path | The command exits with an error. Write the whole path, or start it with `~`. |
| `person` is blank and `git config user.name` has no answer | The command exits with an error that says how to set a name. |
| The shared folder is not mounted or not writable | The command exits with an error naming the folder. |
| A second checkout of the same repository on this host already publishes to the path | Nothing is written. The command exits with an error that names the other checkout and the two shared paths. Turn sharing off in this checkout, or move the CSV and the `<repo>/` folder out of the share, and publish again. See below. |
| The shared folder is the top level of a git clone | The command commits this host's CSV and `<repo>/` folder alone, by path, pulls with rebase, and pushes the current branch to `origin`. Nothing is committed when none of them changed. |
| A push to `origin` fails | The command pulls and pushes once more. A second failure exits with an error that holds git's message. |
| The pull stops on a conflict | The pull is aborted and the command exits with an error that says so. |
| A change the person left in the clone conflicts with a pulled commit | The change stays in git's stash. The command exits before pushing, with an error that names the file and the commands that bring the change back. |
| The clone has no `origin`, or is on a detached HEAD | The command exits with an error that says what to run. |
| The shared folder is not the top level of a git clone | The file is written and nothing else happens. No `pushed` line is printed. |

Two checkouts of one repository on one host would write the same CSV and replace each other's rows. So
the host notes which project home, and which checkout, wrote each CSV path, in
`~/.spoolway/shared-claims.json`. The path is the CSV's real path, so a symlink or `..` that reaches one
folder by two names counts as one path. Two mounts of one folder count as two. A publish from another project home is refused before it writes anything,
for as long as the CSV or the `<repo>/` folder is still in the share. A path with no note goes to the
first checkout that publishes to it, which includes every share published before the note existed. The
note does not change when its checkout turns sharing off, points `[shared] dir` elsewhere or is
deleted. Moving both the CSV and the `<repo>/` folder out of the share frees the path, and the next
publish to it takes it. The refusal is a failed publish like any other, so `spoolway doctor` and the
eval tab show it.

Only one publish per host runs at a time. A second one waits for the first, for up to 30 seconds.

Each publish, a failed one too, updates `shared-publish.json` in the project home. See
[`[shared]`](configuration.md#shared--publish-the-ledger-for-a-team).

## When something needs you

### `spoolway lane [<lane>]`

Read a lane's output, answer it, or open its session. With no lane named, list the lanes.

```
spoolway lane
spoolway lane "<task> · <step>"
spoolway lane "<task> · <step>" -m "yes, use the second option"
spoolway lane "<task> · <step>" --attach
```

A lane is named for its task id. A copy of a routine is named for its routine, so `release · ship`
reaches the live copy of `release`. The copy's numbered id also works, for
example `release-6 · ship`. Once the copy has left the queue, only the numbered id reads its
transcript.

| Flag | Default | What it does |
|---|---|---|
| `-n`, `--lines <N>` | `100` | How many lines from the end |
| `-m`, `--message <WORDS>` | | Answer a lane that stopped on a question |
| `--attach` | | Open the lane's session in this terminal |

`-n` cannot be combined with `-m` or `--attach`. `--attach` needs a lane name.

### `spoolway resume <task>`

Carry a stopped task on. A `blocked` task resumes the step it stopped on. A task that cleanup holds at `done`, on `blocked` or `paused`, resumes at `done`, where only cleanup runs again. A `paused` task goes
on to the gated step's `on_pass`, unless the gate caught a block or a loop-max, in which case
it goes to `blocked`. A caught `--fail` goes to that step's `on_fail`. A task on `hook_failed`, stopped by an [issue-tracking
hook](configuration.md#issue_tracking--a-hook-fired-on-task-events), forgets that
hook's failed run, so it fires again; a task its `queued` or `started` hook stopped resumes to
`queued`, and one its `done` hook stopped resumes straight back to `done`. With `--skip-hook`, the
task goes on without that hook running. See [Skipping a hook](#skipping-a-hook). A task paused because its
[start branch does not exist](tasks.md#a-start-branch-that-does-not-exist) resumes to `queued`
with `missing_start_branch:` cleared.

These tasks are refused, each with a message that names the reason and what to do:

| Task | Refused | What the message says to do |
|---|---|---|
| On `queued` | Always | It starts on its own, so there is nothing to resume |
| On a step an agent or command is running | Always | Run `spoolway queue pause <task>` to stop it where it is |
| On `blocked` while its unblocker lane is live or starting | Always, except `--stage done` with a live lane, which stops the lane | Run `spoolway queue pause <task>` to take the task from the unblocker, then `spoolway resume <task> --stage <step>` with the step it blocked on. A resume without `--stage` puts the task back on `blocked`. A task that cleanup holds has passed every step. Run `spoolway queue pause <task>`, then a plain `spoolway resume <task>` once the work is committed on its task branch. Cleanup then checks it again and keeps the held commit. `spoolway resume <task> --stage done` stops the unblocker and drops the record of any held commit |
| Archived | Always, with or without `--stage` | There is nothing to resume. Run `spoolway queue add` to queue a new task |
| On `blocked`, resumed by its own lane | Always | Only a person resumes it |
| Depends on a task that is not `done` | With `--stage` | Resume that task first if it is `blocked`, `paused` or `hook_failed`, otherwise wait for it to finish |
| Depends on a task that is not in the queue or the archive | With `--stage` | Correct or remove it in `depends_on` |
| Names a step the task walks past | With `--stage` | Nothing is resumed. The message names the rule: `it is not last in its chain`, `it is not the root of its chain`, or `its own skip: names it` |
| Stands on, is parked on, is held at the gate of, or is blocked on a step its pipeline does not define | Without `--stage` | The message names the missing step. Run `spoolway resume <task> --stage <step>` |

A plain resume of such a task would restart it at the first step or put it back on a step nothing
runs. `--stage <step>` resumes it on the step you name. A task that stopped before it ever
reported has no recorded step and resumes at the first step.

A resume that sends the task to another step lands on the first step the task runs. When that destination is one the task [walks past](pipelines.md#steps-a-task-walks-past), the task lands on the step after it, and its `## Status Log` names the step passed. `--stage` refuses such a step instead: `` `suite` does not run for `fix-cart-rounding`: it is not last in its chain. nothing was resumed. ``

While a dispatcher runs, the destination comes from the pipelines it loaded at start. See
[Editing a pipeline while it runs](dispatcher.md#editing-a-pipeline-while-it-runs).

```
spoolway resume <task>
spoolway resume <task> --stage review -m "send it back round"
spoolway resume <task> --stage done -m "work already on main"
spoolway resume <task> --skip-hook
```

`--stage done` prints `<task>: -> done (skipped: <steps>)` and stops a lane still working on the
task. See [Closing a stuck task](tasks.md#closing-a-stuck-task).

| Flag | Default | What it does |
|---|---|---|
| `--stage <STEP>` | | Resume at this step instead. `done` closes a `blocked`, `paused` or `hook_failed` task, skipping every step it has left |
| `--skip-hook` | | Carry a `hook_failed` task past the hook that failed, without running it. Cannot be combined with `--stage`. A lane cannot use it |
| `-m`, `--message <TEXT>` | | Note for the status log |

See [Gates](pipelines.md#gates).

#### Skipping a hook

`spoolway resume <task> --skip-hook` carries a task on `hook_failed` past the issue-tracking hook that failed. It is for a hook that cannot pass for this task.

The board's `k` on a `hook_failed` row runs the same skip behind a confirm panel. See [Skip panel](dispatcher.md#skip-panel).

```
$ spoolway resume rel --skip-hook
skipped the done hook for rel
archived rel; ticket https://github.com/acme/app/issues/1025 left as it was
```

| The failed hook | What happens |
|---|---|
| `done` | The task goes back to `done`. The dispatcher's next pass archives it and removes its worktree. The second line reads `archived <task>`, with the task's stored ticket when it has one |
| `queued` or `started` | The task goes back to `queued` and on to its first step. The second line reads `<task> goes on to <step>` |

Only the failed event is skipped. Later hook events of the task still fire, and the task file does not gain `tracking: off`. The task's `## Status Log` names the skipped event. `-m` adds a note to that line.

A task on any other stage is refused with exit 2. The message names the task's stage. For a `blocked` or `paused` task it also names the command that carries it on:

```
$ spoolway resume build --skip-hook
error: build is on `blocked`, not `hook_failed`, so there is no hook to skip.
to carry it on from the step it stopped on:
  spoolway resume build
```

A `queued` task is told `it starts on its own when the dispatcher reaches it.` A task on any other stage is told `it is not stopped, so there is nothing to carry on.`

### `spoolway restart <task>`

Start the step a task is on over. On an agent step, the step's conversation is discarded, and the step is briefed from scratch even where it declares `session: true`. On a step that runs a command, a running command is stopped with everything it started, and the step runs again from the start. Nothing in the worktree is touched.

The command writes the task first, then ends the lane on the step it restarts. A blocked task owns its unblocker lane, so that lane is ended too. A lane that is working or waiting on a prompt is interrupted first, and each is stopped, whichever terminal backend runs it. The lanes on steps the task has already run stay open until the task is done, as they do after a resume. The task goes back to the same step with `attempts` at zero. An agent step also gets `restart: <step>` set. A command step gets no `restart:` key. A task on `blocked` also starts every step's [`loop:`](pipelines.md#loops) count again from zero.

A `paused` task restarts the step it was parked or gated on. A task parked from an escalated unblocker, or held by `gate_at: blocked`, restarts on `blocked` and keeps the step it stopped on. Its next pass or resume goes on from that step. The command accepts a task that is running, paused or blocked, and refuses these, each with a message that says what to do:

| Task | What the message says to do |
|---|---|
| On `queued` | It starts on its own. Run `spoolway queue pause <task>` to hold it back |
| On `hook_failed` | Run `spoolway resume <task>` |
| Held by cleanup, on `blocked` or `paused` | Every step already passed. Run `spoolway resume <task>` to finish it |
| On `done` | A finished task cannot run again. Run `spoolway queue add` to queue a new task |
| On a step the pipeline does not define | Run `spoolway resume <task> --stage <step>` |
| Blocked or paused at a step the pipeline no longer defines | Run `spoolway resume <task> --stage <step>`. The message ends with that command on its own line |

With `--step <step>`, the command restarts only while the task is on that step. When the task has moved on, it exits 1 and restarts nothing:

```
spoolway: r1 is on `review` now, not `implement`; nothing was restarted. Run `spoolway restart r1 --step review` to restart `review`, or look at it first with `spoolway queue route r1`.
```

The command is refused when run from inside a lane. It is also refused when a `spoolway report` changed the task file first. In that case it touches no lane and asks you to run it again.

```
spoolway restart <task>
spoolway restart <task> -m "the conversation looped"
spoolway restart <task> --step review
```

| Flag | Default | What it does |
|---|---|---|
| `--step <STEP>` | | Restart only if the task is on this step |
| `-m`, `--message <WORDS>` | | Note for the status log |

The output names each lane it tore down, the session it abandoned and the step it sent the task to:

```
  tore down lane `<task> · <step>`
  session 32b0d7bd — abandoned, already banked
<task>: -> <step> (fresh session)
```

On a command step, the output names the run it stopped and its elapsed time. The `stopped command` line is left out when no run is going:

```
  stopped command `build` (4m 12s)
<task>: -> build (fresh run)
```

The session line reads `abandoned, already banked` when the usage ledger already holds that session, and `abandoned` otherwise. If a lane will not stop, the task is already restarted. Run the command again to retry the stop.

| Flag | Default | What it does |
|---|---|---|
| `-m`, `--message <TEXT>` | `restarted by hand — fresh session`, or `restarted by hand — fresh run` on a command step | Note for the status log |

`restart` in the board's options menu does the same on the row under the cursor. See [Restart panel](dispatcher.md#restart-panel).

While a dispatcher runs, the step is checked against the pipelines it loaded at start. See
[Editing a pipeline while it runs](dispatcher.md#editing-a-pipeline-while-it-runs).

See [A step that carries its own session](dispatcher.md#a-step-that-carries-its-own-session).

### `spoolway task edit <task>`

Rewrite one section of a `paused`, `blocked` or `hook_failed` task, under its task lock. Refused
against a task on any other stage.

```
spoolway task edit <task> --section Mockup --from mockup.md
spoolway task edit <task> --section Mockup --from -
```

| Flag | Default | What it does |
|---|---|---|
| `--section <NAME>` | | The `##` heading to rewrite, named without its `##`. A `##` line inside a code fence stays in the section |
| `--from <PATH>` | | The section's new content: a file path, or `-` for standard input |

See [The stop is yours to work in](tasks.md#the-stop-is-yours-to-work-in).

## Shaping the project

### `spoolway pipeline show`

Print every pipeline as a flow, with every default resolved and each pipeline's
`description:` under its header.

```
$ spoolway pipeline show
pipeline `impl`  entry: implement
    One unit of feature work, start to finish: implement against the acceptance criteria, review the diff, carry the change into the end-to-end suites, then document and hand over.

  implement  agent     agent=claude prompt=implementer model=claude-sonnet-5 session loop=2 exit=blocked
             Write the code to satisfy the task's acceptance criteria.
             pass -> review   fail -> blocked

  review     agent     agent=codex prompt=reviewer model=gpt-5.6-sol session
             Check the diff against the acceptance criteria and project standards.
             pass -> e2e   fail -> implement

  suite      command   waits timeout=45m last-of-chain
             The end-to-end suites, on the last task of the chain.
             run: scripts/e2e-pr.sh
             pass -> document   fail -> e2e
```

A step that sets `hide:` prints `hide=true` or `hide=false`. A step without it prints nothing. A step marked `first: true` prints `first-of-chain` the same way, in place of
`last-of-chain`. A pipeline loaded from `local/pipelines/` prints `private · <file>` after its
`entry:` line, naming the file it came from. See [Private
pipelines](pipelines.md#private-pipelines).

### `spoolway pipeline show --json`

The same pipelines as JSON, each with its full list of steps.

```
$ spoolway pipeline show --json
{"pipelines": [{"name": "bugfix", "entry": "reproduce", "description": "...", "source": "tracked", "file": null, "steps": [{"id": "reproduce", "kind": "agent", "description": "...", "agent": "claude", "prompt": "reproducer", "model": "claude-sonnet-5", "effort": "medium", "session": true, "slot": true, "gate": null, "loop": null, "loop_exit": null, "on_pass": "fix", "on_fail": null, "run": null, "timeout_seconds": null, "background": false, "hide": null, "last": false, "first": false, "serial": false}, ...]}, ...]}
```

`source` and `file` read the same as [`pipeline list
--json`](#spoolway-pipeline-list---json). `kind` is `"agent"` or `"command"`.
`gate` is `"on_pass"`, `"on_fail"`, `"always"` or `null`. `loop` is `null` for a step with no `loop:` limit; `timeout_seconds` is `null` for an agent
step.

### `spoolway pipeline check`

Validate every pipeline file, its agent references and its prompts against the config. This
covers a private pipeline in `local/pipelines/` and a private prompt in `local/prompts/` the
same way it covers a tracked one.

```
$ spoolway pipeline check
3 pipeline(s) valid: ["bugfix", "impl", "local"], agents ["claude", "pi"]
```

A missing or overlong `description:` is a warning, not a failure. So is a step that no route
from the first step reaches.

A step's `prompt:` fails when it starts with `/` or holds `..`. A name such as `team/worker` is
looked up beneath the prompts directory and passes. A `task_template:` that names a missing file
also fails.

While a dispatcher runs, the check first prints a line naming each pipeline file edited since
it started. That line is not a failure. See [Editing a pipeline while it
runs](dispatcher.md#editing-a-pipeline-while-it-runs).

The check also reads every task in the queue. It fails, naming the task, when the task's
`pipeline:` names a pipeline the project does not define. It fails, naming the task, the step
and the pipeline, when the task's `stage:`, `paused_at`, `blocked_from` or `parked_from` names
a step its pipeline does not have. The stages `queued`, `paused`, `blocked` and `done` are never
reported. It also fails, naming the task and the gate, when the task's `gate_at:` names a step its
pipeline does not have, including a reserved word such as `done`, or a step that runs a command.
A task at `done` is not reported. Pending tasks and routines are not read.

The check also fails, naming the prompt, the step and the command, when a prompt tells its lane
to run a command that spoolway refuses in a lane. See [Prompts](prompts.md#writing-your-own).

The check also fails when two routine files hold one task id. It prints `routines:` followed by the
text of the `routines` row of `spoolway doctor`.

It also fails, naming the task, the step and the pipeline, when a task's `skip:` names a step its
pipeline does not have.

```
  problem: queued task `t2` has `gate_at: review`, which pipeline `default` does not define.
    change `gate_at:` in the task to a step `default` has.
```

For a `gate_at:` that names a command step the line reads:

```
  problem: queued task `t2` has `gate_at: publish`, which runs a command in pipeline `release` — only an agent step can be held for a person. its exit is not held.
    change `gate_at:` in the task to an agent step, or delete it.
```

Run inside a task's worktree, the check reads that branch's own pipelines. Every finding about
another task in the queue is then a warning, and the check still exits 0. In a lane of a project
whose main checkout has no `.spoolway/`, the check reads the pipelines its dispatcher runs on. A task that names a
pipeline the branch lacks reads:

```
  warning: live task `l2` names pipeline `newp`, which this branch does not have yet
```

Run anywhere else, the same finding is a failure. It reads:

```
  live task `l2` names pipeline `newp`, which this project no longer defines — the run holds it; set `pipeline:` in its task file to one that exists
```

A first step of `blocked` and a `loop: 0` are failures. See [Routing](pipelines.md#routing).

### `spoolway pipeline contract`

Print the pipeline format: every key, every rule refused at load, this project's agent
profiles and prompts, and a blank pipeline to copy. It runs even when `.spoolway/pipelines/`
is empty, since the format it prints needs no pipeline of this project's own.

Copy the blank to `.spoolway/pipelines/<name>.yml`, delete what you do not need, and run
`spoolway pipeline check`.

### `spoolway pipeline list`

Print every pipeline's name and description. A pipeline loaded from `local/pipelines/` prints
`private · <file>` after its name, naming the file it came from. See [Private
pipelines](pipelines.md#private-pipelines).

```
$ spoolway pipeline list
bugfix
    Reproduce the bug first with a failing test, fix it, then run the same reproduction again to prove it is gone. For a defect with a known symptom and a way to trigger it, never for new work.

impl
    One unit of feature work, start to finish: implement against the acceptance criteria, review the diff, carry the change into the end-to-end suites, then document and hand over.

impl-strict  private · /home/you/.spoolway/proj-ab12cd34/local/pipelines/impl-strict.yml
```

### `spoolway pipeline list --json`

The same list as JSON, one entry per pipeline.

```
$ spoolway pipeline list --json
{"pipelines": [{"name": "bugfix", "description": "...", "source": "tracked", "file": null}, ...]}
```

A pipeline with no `description:` carries `"description": null`. `source` is `"tracked"` for a
pipeline from `.spoolway/pipelines/` or `"private"` for one from `local/pipelines/`. `file`
names the private file a private pipeline came from, and is `null` for a tracked one.

A name claimed by both a tracked and a private pipeline prints as `<name>  held`, with the held
line indented under it. See [`pipeline rename`](#spoolway-pipeline-rename-old-new). In the JSON,
each such name is an entry of a `clashes` array with `name`, `tracked`, `private` and `held`.

### `spoolway pipeline override <name> --set <step>.<key>=<value>`

Patch one step's key in the [overrides layer](configuration.md#the-overrides-layer). The
tracked file is not touched.

Refused in a dispatcher lane. See [Commands in a lane](configuration.md#commands-in-a-lane).

```
$ spoolway pipeline override impl --set implement.model=claude-opus-5

  wrote ~/.spoolway/spoolway/overrides/pipelines/impl.yml
    implement.model   claude-sonnet-5 -> claude-opus-5

  a running dispatcher uses it once restarted, as with an edit to the pipeline file. `spoolway override drop impl` to clear it.
```

| Flag | Default | What it does |
|---|---|---|
| `--set <STEP.KEY=VALUE>` | required | The step, key and new value |

Parallel `--set` calls in one project run one after another, and each keeps its key. A call
waits up to ten seconds for the one before it. After that it exits 1 and writes nothing. Run it
again.

The command exits 1 and writes nothing when the pipeline has no such step, when the key is
one the merge refuses, when `id:` is set, or when the key is `headless`. Use `--set <step>.hide=<value>`
in place of `headless`. Every pipeline has a `blocked` step, so
`blocked.<key>` is accepted even when the pipeline file does not declare one. The command also refuses
`blocked.description`, and `blocked.session=false` while `unattended.blocked_session` is `true`. See [Staffing
`blocked`](pipelines.md#staffing-blocked) and [`spoolway
override`](#spoolway-override-list--promote--drop).

`<name>` may also name a private pipeline. The patch is written the same way, but it only
starts applying once [`spoolway pipeline promote <name>`](#spoolway-pipeline-promote-name)
makes the pipeline tracked:

```
$ spoolway pipeline override strict --set implement.model=x

  wrote ~/.spoolway/spoolway/overrides/pipelines/strict.yml
    implement.model   claude-sonnet-5 -> x

  waiting on `spoolway pipeline promote strict` — a private pipeline's patch only starts
  applying once it is tracked. `spoolway override drop strict` to clear it.
```

### `spoolway pipeline copy <from> <to>`

Copy a pipeline into the private layer, along with a task skeleton to read from.

Refused in a dispatcher lane. See [Commands in a lane](configuration.md#commands-in-a-lane).

```
$ spoolway pipeline copy impl impl-strict
wrote    ~/.spoolway/proj-ab12cd34/local/pipelines/impl-strict.yml
wrote    ~/.spoolway/proj-ab12cd34/local/templates/tasks/impl-strict.md
```

The skeleton written is whatever `from` would hand a task queued on it right now: `from`'s own
file if it has one, down to the built-in. When `from` names an explicit `task_template:`, the
copy keeps that same `task_template:` and shares the named skeleton instead of writing a new
one, so `--json` then lists only the pipeline file.

`<from>` may already be tracked or private. Both `<from>` and `<to>` must be one plain name:
not empty, not absolute, and holding none of `/`, `\` or `..`; anything else is refused, naming
the bad name. A `<to>` that already names a pipeline, tracked or private, is also refused,
naming `spoolway pipeline list`. A `<to>` whose skeleton already exists, tracked or private, is
refused the same way, so a copy never replaces an existing skeleton. Run from a linked
worktree, both checks also cover the main checkout's tracked files, naming the clashing file:
the main checkout and the dispatcher load those files even when the worktree's own checkout
has never picked up the commit that added them. In home mode, where the whole setup is already
private, this writes into the workspace's own `config/` instead. `--json` prints
`{"wrote": [<path>, ...]}`, with each path in full. See [Private
pipelines](pipelines.md#private-pipelines).

### `spoolway pipeline rename <old> <new>`

Rename a private pipeline, and move everything that names it onto the new name. This is how a
name clash with a tracked pipeline is settled.

Refused in a dispatcher lane. See [Commands in a lane](configuration.md#commands-in-a-lane).

```
$ spoolway pipeline rename hotfix hotfix-mine
renamed local/pipelines/hotfix.yml → local/pipelines/hotfix-mine.yml
moved 1 queued task onto `hotfix-mine`: q1
```

While a private `hotfix` and a tracked `hotfix` both exist, neither runs. Every other pipeline
loads and every other task runs. A task on `hotfix` is held: `queue list` and the board show it
as `held`, with this line:

```
private `hotfix` clashes with the tracked one: spoolway pipeline rename hotfix <new-name>
```

`doctor` and `pipeline check` still report the clash, naming both files. `pipeline list` shows
the name as `held`.

The rename rewrites these to name `<new>`, so each keeps the steps it was queued with:

| What | Moved |
|---|---|
| Tasks in the queue | Those on `queued`, `paused`, `blocked`, `hook_failed` or `done`. |
| Drafted tasks in `pending/` | All of them. |
| Jobs in your own `jobs.toml` | All of them. |

Jobs in the tracked `.spoolway/jobs.toml` are shared with the team. They stay on `<old>`, and
the command names them in its output.

The private task skeleton `<old>.md` moves with the pipeline, unless the pipeline names its own
`task_template:`. The tracked pipeline keeps the old name. A running dispatcher loaded the old
name, so the command prints a line saying to restart the dispatcher before the tasks run on
`<new>`.

Both names must be one plain name, as for `pipeline copy`. The command is refused when:

- `<old>` names no private pipeline.
- `<new>` already names a pipeline or a skeleton, tracked or private.
- the project is in home mode, where the whole setup is already private and no name can clash.
- a task naming `<old>` is on a step, since a lane may be working it.
- a queue file or a drafted task that may name `<old>` cannot be read.
- a job file cannot be read.

A refusal changes nothing. If one task, draft or job cannot be moved, the command moves the rest
and keeps the pipeline file under `<old>`. It names each one it left, with the line to set by
hand. Run the command again to finish. Until the file is renamed, the clash holds `<old>`.

`--json` prints:

```
{"renamed": {"from", "to"}, "moved": [<id>, ...], "moved_pending": [<path>, ...],
 "moved_jobs": [<name>, ...], "shared_jobs_left": [<name>, ...]}
```

### `spoolway pipeline promote <name>`

Move a private pipeline, the private prompts it names, and its private task skeleton into the
tracked `.spoolway/`, then delete the private files.

```
$ spoolway pipeline promote impl-strict
moved    local/pipelines/impl-strict.yml       ->  .spoolway/pipelines/impl-strict.yml
moved    local/prompts/reviewer-strict/        ->  .spoolway/prompts/reviewer-strict/
moved    local/templates/tasks/impl-strict.md  ->  .spoolway/templates/tasks/impl-strict.md
```

The skeleton moved is the one `task_template:` names, the pipeline's own name when it sets
none — the same file a task queued on it would read.

Refused when `<name>` names no private pipeline. If `<name>` is already a tracked pipeline's
name, the message says so plainly and names the tracked file, rather than the generic "no
private pipeline named" message a name that is missing outright gets.

Run in a linked worktree on its own branch that has its own `.spoolway/`, it moves the files
into that worktree's `.spoolway/`, ready to commit on its branch. The main checkout's files are
not touched. After the `moved` lines it prints which branch carries the files:

```
  the main checkout runs without these files until feature/strict merges
```

The main checkout runs without the pipeline until that branch merges.

Refused in a worktree with no `.spoolway/` of its own, in a dispatcher lane and on a
detached HEAD. The message names the command to run in the main checkout instead, where it
applies. Refused against a clash with any tracked file, naming it. In a worktree, the check
covers the worktree's tracked files and the main checkout's. Refused if a step names a prompt,
or the pipeline names a `task_template:`, that is not one plain name, or if a private prompt's
folder holds a symlinked directory, before anything is moved. Refused if another private
pipeline names the same skeleton, naming it, so promoting one does not pull the file out from
under the other. Refused in home mode, where the whole setup is already private and there is
nothing to promote into. Nothing is committed.

A promote that fails partway through puts every file back where it was. Nothing is left tracked
or deleted halfway, and the same `spoolway pipeline promote <name>` can be run again.

If an override file was already waiting on this pipeline, or on a prompt it names — written by
`pipeline override` or `prompt override` while the target was still private — promote names it
once the move starts it applying:

```
  ~/.spoolway/proj-ab12cd34/overrides/pipelines/impl-strict.yml already exists and will start applying now that it is tracked
```

From a worktree the line ends `will start applying once <branch> merges`.

`--json` prints `{"moved": [{"from", "to"}, ...]}`, `from` relative to the project's home and
`to` relative to the checkout written into, matching the two columns above. It carries no line
for the branch or for a waiting override file. See [Private pipelines](pipelines.md#private-pipelines).

### `spoolway prompt contract`

Print the contract a prompt is written against, rendered from the checkout's own pipeline.

```
spoolway prompt contract [--step <STEP>] [--pipeline <PIPELINE>] [--task <TASK>]
```

| Flag | Default | What it does |
|---|---|---|
| `--step <STEP>` | `--pipeline`'s first agent step | Which step to render for |
| `--pipeline <PIPELINE>` | required unless `--task` names one | Which pipeline the step belongs to |
| `--task <TASK>` | a sample task | Render against a real queued task |

With `--task` and no `--step`, a task on a step renders that step. A queued task renders the
pipeline's first agent step. A paused task renders the step `spoolway resume` sends it to, the
one `spoolway queue route` prints. If that step is a command step, the command says no agent
runs there. A done task has no next step, and the command says so.

With neither `--pipeline` nor `--task`, and no pipeline yet in the project, it prints a line
pointing at `spoolway pipeline contract` instead of a step's contract: there is no step yet to
render against.

### `spoolway prompt list`

Print every prompt and which steps run it. A private prompt — one with no tracked file of the
same name, see [Private prompts](prompts.md#private-prompts) — is listed too, with `private`
first in its row:

```
PROMPT       USED BY
implementer  impl/implement
reviewer     impl/review, bugfix/review
impl2        private, — nothing runs it
```

### `spoolway prompt show <name>`

Print one prompt file.

### `spoolway prompt override <name>`

Copy the tracked prompt into `overrides/prompts/<name>/PROMPT.md` to edit there. An override
replaces the whole file. See the [overrides layer](configuration.md#the-overrides-layer).

Refused in a dispatcher lane. See [Commands in a lane](configuration.md#commands-in-a-lane).

`<name>` may also be a private prompt. The fork is written the same way, but it only starts
applying once the pipeline that runs it is promoted. See [Private
prompts](prompts.md#private-prompts).

### `spoolway prompt copy <from> <to>`

Copy a prompt into the private layer, along with any assets it uses.

Refused in a dispatcher lane. See [Commands in a lane](configuration.md#commands-in-a-lane).

```
$ spoolway prompt copy reviewer reviewer-strict
wrote    ~/.spoolway/proj-ab12cd34/local/prompts/reviewer-strict/PROMPT.md
```

This copies the whole prompt folder `from` names, `assets/` included, not just its
`PROMPT.md`. A source folder holding a symlinked directory is refused outright, naming it,
and nothing is copied. `<from>` may already be tracked or private. Both `<from>` and `<to>`
must be one plain name: not empty, not absolute, and holding none of `/`, `\` or `..`;
anything else is refused, naming the bad name. A `<to>` that already names a prompt, tracked or
private, is also refused, naming `spoolway prompt list`. Run from a linked worktree, that check
also covers the main checkout's tracked prompts, naming the clashing file: the main checkout
and the dispatcher load those files even when the worktree's own checkout has never picked up
the commit that added them. In home mode, where the whole setup is already private, this
writes into the workspace's own `config/prompts/<to>/` instead. `--json` prints
`{"wrote": [<path>]}`, with the path in full. See [Private
pipelines](pipelines.md#private-pipelines).

### `spoolway agent list`

Print every agent kind spoolway knows, with its launch state, accounting state and binary
path. `--json` prints one object per kind.

### `spoolway agent verify <kind>`

Check one agent kind clause by clause: binary, launch row, args, env, session pinning, resume,
accounting, transcript directory. The exit code follows the launch checks only. See [Agents
and models](agents.md#accounting-is-optional-and-its-absence-is-a-cost-not-a-refusal).

```
spoolway agent verify claude
spoolway agent verify pi --live --model qwen3-coder
```

| Flag | Default | What it does |
|---|---|---|
| `--live` | | Run one real turn and one resumed turn, and read the transcript. Prints whether the session age comes from the last reply or the file's modified time. Spends tokens |
| `--model <MODEL>` | a model this project's pipelines name for the kind | The model the live turns run |

`--json` prints the launch checks as one object. `--json` and `--live` cannot be combined. A
live turn is killed after 180 seconds.

Neither `agent list` nor `agent verify` needs a project.

### `spoolway task contract`

Print the task contract as JSON, or validate tasks against it.

```
spoolway task contract
spoolway task contract --from ~/.spoolway/<project>/pending/
```

| Flag | Default | What it does |
|---|---|---|
| `--from <PATH>` | | A task, a directory of `*.md` files, or `-` for stdin. Repeatable. Checked as one set. Writes nothing |
| `--base <BRANCH>` | | The base to check a task against when it sets none of its own. Same rule as `queue add --base` |

The contract holds every pipeline's longest agent step and body skeleton, the sizing guidance,
the output directory, the allowed and refused keys, one sentence per key, and the rules that
hold across a set. `--from` runs the same validation as `queue add --from`, including the
start-branch check and the placeholder check, and exits non-zero on a refusal.

Bare, with no `--from`, the contract also carries a top-level `base`: the branch the checkout
it ran in has out. A worktree reports its own branch. A detached checkout reports `null`.

Bare, it also carries a `routines` section: the routines directory, the task templates
directory, and the routine shape itself. That shape is one finished task per file,
`depends_on` between siblings, folder-versus-single-file queueing, fresh ids on every queue,
and the fact that a routine is never a task template. See [Routines](planning.md#routines).

### `spoolway template contract`

Print the prose template a project owns and where it lives.

| Template | File |
|---|---|
| Task body | `.spoolway/templates/tasks/<pipeline>.md` |

### `spoolway hook contract`

Print every event an issue-tracking hook runs on and the environment each one carries, and
close with this project's own hooks folder: `.spoolway/hooks/` in repo mode, or the workspace's
`config/hooks/` in home mode. See
[`[issue_tracking]`](configuration.md#issue_tracking--a-hook-fired-on-task-events).

| Event | When it runs |
|---|---|
| `open` | Before a task is queued. `queue add` waits for it. A job firing does not, and asks again on each dispatcher pass |
| `queued`, `blocked`, `paused`, `done` | When a task reaches that state |
| `started` | When a queued task is ready and about to leave `queued` for its entry step |
| `fetch` | From `spoolway issue show`. Synchronous |

### `spoolway config contract`

Print every setting `config.toml` may carry, its values and one sentence each.

### `spoolway config show` / `list` / `path` / `get <key>` / `set <key> <value>` / `edit`

Read or write config values.

```
spoolway config show
spoolway config list
spoolway config path
spoolway config get agents.pi.concurrency
spoolway config set agents.pi.concurrency 4
spoolway config edit
```

| Subcommand | What it does |
|---|---|
| `show` | Print the whole file |
| `list` | Print every scalar setting as `key = value`. `--json` prints `[{"key","value"}, …]` |
| `path` | Print every place this project's setup lives: the setup folder, the plans folder, the private `local/` folder (repo mode only), the overrides folder, the routines folder and both job stores. Also prints this checkout's own workspace and every workspace on the machine. `--json` prints `{"mode","setup","plans","local","overrides","routines","jobs":{"user","project"},"workspace","workspaces"}`, with `local` `null` in home mode |
| `get <key>` | Print one value |
| `set <key> <value>` | Write one value into the project's file. In a linked worktree that has its own `.spoolway/`, it writes that worktree's file and prints which branch carries it. In a main checkout that reads a [source folder](configuration.md#the-source-folder), it writes the source folder's file and prints `  spoolway uses <folder> as its setup`. Refused in a worktree with no `.spoolway/` of its own, in a dispatcher lane and on a detached HEAD. Refused when the source is not a checkout or worktree of this repository. Parallel calls run one after another. Refuses a value that can never be right, such as a negative `unattended.max_cost_usd`. Saves a value that names something not set up yet and warns that `doctor` fails until it is. Edits the tracked file against tracked values, and prints a note when the overrides layer still decides the value in effect. See [Configuration](configuration.md#what-config-set-checks) and [With an active overrides layer](configuration.md#with-an-active-overrides-layer) |
| `edit` | Open the file in `$VISUAL`, else `$EDITOR`, else `vim`, and validate it on save. Fails when the file does not load, and when it holds a value `doctor` fails, such as a `session_blocked_ctx` at or below `session_reuse_ctx`. See [Wrong values written by hand](configuration.md#wrong-values-written-by-hand) |

In a dispatcher lane's worktree that carries its own branch copy of `config.toml`, `show`, `list`,
`get` and `doctor` read that copy. They print this line on standard error:

```
note: the dispatcher reads the project's config, not this worktree's. a change to this worktree's config.toml does not reach it; put the setting you wanted in your report, and a person will make the change.
```

Standard output, including the `--json` output, is the same as without the line. The main checkout
and a lane that reads the dispatcher's own folder print no such line. See
[Commands in a lane](configuration.md#commands-in-a-lane).

The `plans:` line follows `setup:`. In repo mode it names `plans/` in the project's home. In home
mode it names the workspace's `plans/`, the same folder for every clone. The planning skills
read it instead of building the path.

`path` also runs in a checkout no project claims. There it prints `mode: null`, no project paths,
and the workspace list. That list is what `spoolway init --workspace <name>` needs next. Each
`workspaces` entry carries a name, a `config/` path and a clone count. An unreadable
`project.toml` gives that entry an `error` field instead, and the rest of the list still prints.

See [Configuration](configuration.md).

### `spoolway config source <folder>` / `--clear`

Read the project's setup from another folder, or stop doing so. The folder is a checkout or
worktree of this repository that holds a `.spoolway/`. The command stores its absolute path as
the `source` line in the project's `project.toml`, and a relative folder is read from the
directory the command runs in. See [The source folder](configuration.md#the-source-folder).

```
$ spoolway config source ~/dev/app-limits
  spoolway uses ~/dev/app-limits as its setup
$ spoolway config source --clear
  cleared the source ~/dev/app-limits
```

| Argument | What it does |
|---|---|
| `<folder>` | Set or change the `source` line |
| `--clear` | Remove the `source` line. Prints `  no source is set, so nothing changed` when there is none |

The command refuses when the main checkout has a `.spoolway/` of its own, when the folder does not
exist or holds no `.spoolway/`, when the folder is not a checkout or worktree of this
repository, when the folder is a worktree spoolway made for a task, and in a workspace clone. It
is refused in a dispatcher lane. It has no
`--json` form. Parallel calls run one after another.

### `spoolway config override [--set <key>=<value>]`

Open `overrides/config.toml` in `$VISUAL`, else `$EDITOR`, else `vim`, creating it if needed. See the [overrides
layer](configuration.md#the-overrides-layer).

With `--set`, write one key into the file and open no editor. The value is checked the way
[`config set`](#spoolway-config) checks it, and nothing is written if the check fails. The other
keys and comments in the file stay as they were.

```
$ spoolway config override --set dispatch.lane_quiet=5m

  wrote ~/.spoolway/spoolway/overrides/config.toml
    dispatch.lane_quiet   15m -> 5m

  a running dispatcher uses it on its next pass. `spoolway override drop config.toml dispatch.lane_quiet` to clear it.
```

Refused in a dispatcher lane. See [Commands in a lane](configuration.md#commands-in-a-lane).

### `spoolway override contract`

Print the merge rule, what a pipeline, config or prompt patch may carry, and the four
`override` commands.

### `spoolway override list` / `promote` / `drop`

Manage the [overrides layer](configuration.md#the-overrides-layer).

```
$ spoolway override list

TARGET                     KIND        OVERRIDES
pipelines/impl.yml         patch       implement.model
                                        ignored  test.timeout — names step `test`, which pipeline `impl` does not have
prompts/reviewer           whole file  —
config.toml                patch       agents.claude.concurrency

layer version  a91c4f02    3 artifacts    `override promote <target>` to keep one
```

A stale entry gets its own `ignored` line under its row, naming the keys left out of the merge
and why. `--json` carries the same list under `ignored`.

| Subcommand | What it does |
|---|---|
| `list` | One line per patched artifact, plus one `ignored` line per stale entry. `--json` prints an array |
| `promote <target>` | Write the patched values into the tracked file and keep the entry in the layer. In a linked worktree that has its own `.spoolway/`, it writes that worktree's file and prints which branch carries it. In a main checkout that reads a [source folder](configuration.md#the-source-folder), it writes the source folder's file and prints `  spoolway uses <folder> as its setup`. Refused in a worktree with no `.spoolway/` of its own, in a dispatcher lane and on a detached HEAD. Refused when the source is not a checkout or worktree of this repository. `promote config.toml` writes every key or none. A pipeline patch that sets `headless:` on a step is refused and nothing is written |
| `drop [<target>]` | Remove one entry, or the whole layer when none is named. Works on a layer file that does not parse. Refused in a dispatcher lane |
| `drop <target> <key>` | Remove one key from the target's patch and print `cleared <key> from <file>`. The key is written the way `list` prints it: `<step>.<key>`, `description`, `task_template` or `add_dirs` for a pipeline, a dotted key for `config.toml`. A file left with no key is removed from the layer. Refused on a prompt, because a prompt override has no keys. Refused in a dispatcher lane |

A target is a bare pipeline name, or the form `list` prints: `pipelines/<name>.yml`,
`prompts/<name>`, `config.toml`.

`promote` keeps the entry in the layer, so the dispatcher keeps using the new values until the
branch that carries the promote has merged. Run `drop` on the entry afterwards. In a worktree of
your own, `promote` leaves the main checkout's files as they are. The command prints this line,
with the worktree's branch:

```
  the main checkout keeps its own copy until feature/limits merges
```

Commit the file on that branch and open a pull request. A refused worktree prints the command to
run in the main checkout instead, as `spoolway -C <root> override promote <target>`. A worktree
the dispatcher made for a task is the exception. It tells the lane to write the setting it wanted
into its report, and prints no command.

```
$ spoolway override promote impl && git diff --stat

  wrote .spoolway/pipelines/impl.yml
    implement.model   claude-opus-5
    test.timeout      90m
  kept pipelines/impl.yml in the layer until you drop it

 .spoolway/pipelines/impl.yml | 4 ++--
 1 file changed, 2 insertions(+), 2 deletions(-)
```

### `spoolway models`

Print every model this project's pipelines name, with its window, prices, `SLOTS`
and which price table answered. A model in no table is `unknown`.

```
spoolway models
spoolway models refresh [--vendor]
```

| Subcommand | What it does |
|---|---|
| `refresh` | Fetch litellm's price map and replace `~/.spoolway/model-prices.json` |
| `refresh --vendor` | Replace this checkout's `assets/model-prices.json` instead |

See [Pricing](cost.md#pricing).

## Setting up

### `spoolway init`

Scaffold a project's setup: config, pipelines, prompts, templates, hook scripts and skills. At
a terminal it asks where the setup lives, for the agent, whether to install the example setup,
the tracker and the project key. With no terminal it takes the defaults.

Before any of that, it prints the project directory it resolved — a path you do not recognise
is the whole of the check, and it matters most when `init` was reached from a keybinding rather
than typed in a directory you were looking at. At a terminal the first menu or question that
the flags leave open follows at once, and nothing is written until every question is answered,
so Ctrl-C there writes nothing. A run whose flags answer every question writes right after
printing the path. With no terminal to answer, `init` writes nothing unless `--yes` is given:
it prints one line saying nothing was written and that `--yes` lets such a run write, so a
script, CI runner or agent passes `--yes`.

Run from a linked worktree, the project it resolves to is the main checkout the worktree was
cut from. When the main checkout cannot be found this way, `init` refuses and says to run it in
the main checkout, or to pass `-C <main checkout>`.

While the main checkout has no `.spoolway/`, `init` in a linked worktree writes the setup into
that worktree, so you can commit it on your feature branch. It asks no `Where should this
project's setup live?` question, because only a repo-mode setup can sit on a branch. The id is
stamped in the shared `.git`, `project.toml` records the main checkout as the project, and the
worktree is recorded as the project's [source folder](configuration.md#the-source-folder). A
`source` row follows the `project` row and names the worktree:

```
$ spoolway init --yes
  project  ~/dev/app
  source   ~/dev/app-adopt
```

Once the main checkout has a `.spoolway/`, `init` in a worktree acts on the main checkout and
prints no `source` row. `--setup home`, `--workspace` and a main checkout that a workspace lists
act on the main checkout the same way. `init` in a dispatcher lane's worktree is refused while the main checkout has no
`.spoolway/`, with nothing written.

A project has one setup, at the top of the repo. `init` writes it there, from whichever folder of
the checkout it runs in. When the top has no setup and a `.spoolway/` sits in a folder below it, `init` writes
nothing and refuses, naming that folder and where the setup belongs:

```
$ spoolway init
~/work/mono/vendor/.spoolway is not at the top of the repo.
  A project's setup lives at ~/work/mono/.spoolway — move it there, or remove it.
```

`Where should this project's setup live?` comes next, and `--setup` answers it. `repo`, the
default and the answer with nobody to ask, scaffolds a tracked `.spoolway/` in the checkout.
`home` puts the setup in a workspace under `~/.spoolway/` instead, and writes nothing into the
checkout or its `.git`. At a terminal the question always offers three entries, each with a
note saying when to use it:

```
Where should this project's setup live?:
> repo            add config to this directory, use when working with the team
  home            add config to a local workspace, use when running spoolway without changing the repo
  workspace only  only the workspace, use when .spoolway/ is already in the repo
```

`repo` is highlighted on a fresh checkout. On a checkout with a tracked `.spoolway/` that no
workspace lists, `workspace only` is highlighted instead, and Enter gives the checkout its local
workspace without changing the checkout. Picking `repo` there repeats the repo-mode setup.
Picking `home` is refused. `--setup repo` and a run with no terminal skip the question and
repeat the repo-mode setup. See [Scaffolding a project](installation.md#scaffolding-a-project).

`workspace only` is a menu entry and not a `--setup` value, so `--setup` still takes `repo` or
`home`. Picking it stamps `.git/spoolway-id` and writes the checkout's local workspace under
`~/.spoolway/`. It writes no config, installs no skills and asks no further question. It ends
with `Workspace initialized successfully.` The flags `--provider`, `--examples`,
`--no-examples`, `--tracker`, `--project-key` and `--force` have nothing to apply to after this
pick. A run given any of them stops right after the pick with nothing written, and the message
names every one given:

```
$ spoolway init --provider codex --force
Where should this project's setup live?: workspace only  only the workspace, use when .spoolway/ is already in the repo
spoolway: workspace only writes no config and installs no skills, so --provider and --force have nothing to apply to
  run `spoolway init` again without --provider and --force to set up the workspace only, or pick repo or home to use them
```

With no workspace yet, home mode creates one. With workspaces already
there, `init` asks the workspace menu instead: `Select the spoolway workspace for this
checkout. Pick an existing workspace or create a new one.` A checkout no workspace lists yet
sees the workspaces it may join, those of this repository marked `same repository` and listed
first, and `Create a new workspace` last as the default, so pressing Enter without reading the menu starts
a fresh workspace. A checkout a workspace already lists sees that workspace first, marked
`current` and still the default, then every other workspace of this repository, then `Create a
new workspace`. `--workspace <name>` or `--workspace new` answers the menu without asking: a
name joins an unlisted checkout to that workspace, or moves a listed one there; `new` starts a
new workspace for an unlisted checkout, or moves a listed one into a new workspace.

Joining a workspace, or moving into one that already exists, keeps its `config/` exactly as it
is and skips the example and tracker questions; `--tracker`, `--project-key`, `--examples` or
`--no-examples` passed anyway are ignored, and `init` prints a note naming which. `--tracker` is
still checked for a valid value even though a join or a move into an existing workspace ignores
it. Moving into a new workspace scaffolds a `config/` from scratch instead, asking the usual
questions. Either way the run ends with one line naming where the checkout went: `Joined
workspace <name>.`, `Moved to workspace <name>.`, or `Joined workspace <name>, taking over the
entry for <old path>` when the join takes over an entry whose folder is gone.

With nobody to ask and no `--workspace`, an unlisted checkout starts a new workspace, the same
default the menu takes; when a workspace already holds a clone of this repository, `init` prints
a note naming it and the `--workspace` that joins it instead. A listed checkout with nobody to
ask stays where it is. See [Home mode](concepts.md#home-mode). Either mode needs a git
repository with a working tree behind the checkout. A plain folder, a bare repository, a path
that is not valid UTF-8, and a `.spoolway` file in repo mode are each refused with the reason,
before anything is written to `.git`.

Repo mode refuses outright, before writing anything, when the checkout is your home directory,
including when `$HOME` is a symlink to it:
`~/.spoolway` there is already spoolway's own state directory, so it can never also hold a
project's tracked setup. The refusal says to run `--setup home` instead, or to run `init` in the
actual project checkout. Home mode is unaffected, since it never writes into the checkout.

Moving a project between the two modes is refused in these cases:

- `--setup repo` on a checkout a workspace already lists.
- `--setup home` or `--workspace` on a checkout with a tracked `.spoolway/`.
- `--setup home` on a repository where a branch tracks a `.spoolway/` of its own. `init` finds
  the default branch from `origin/HEAD`, then `init.defaultBranch`, then `main` or `master`. When
  none of these names a branch, any local branch that tracks `.spoolway/` is refused.
- `--setup home` on a checkout whose repo-mode home still holds queued tasks. The refusal names
  the tasks.

Each refusal names the steps to take instead.

Picking another workspace in the menu, or passing `--workspace <other>`, moves a listed
checkout there, carrying its queue, archive and worktrees along. The move is refused, with
nothing written, while any of its tasks holds a worktree, naming each one, and for a workspace
of another repository, with no flag to force it. Joining a workspace of another repository is
refused the same way. A workspace the move leaves with no checkout listed is kept. The move
prints the folder's path and says to remove it by hand:

```
Moved to workspace other-h4m1xs.
Workspace api-k7f2q9 lists no checkout now. Its folder is kept:
  ~/.spoolway/api-k7f2q9
Remove it yourself once nothing in it is needed.
```

Joining a workspace, or moving into one, whose `config/` has gone missing is refused too, naming
the missing path. `init` on a checkout a workspace already lists refuses the same way when that
workspace's `config/` is missing, naming the missing path, instead of writing a fresh one into
the workspace.

`init` also binds this checkout to its home under `~/.spoolway/`. The binding is two files that
must agree: an id stamped into the checkout's `.git`, and a `project.toml` in the home holding
that id and the checkout's path. A fresh clone binds itself on whatever command it runs first; a
checkout whose stamp and recorded home disagree is refused rather than silently rewritten. A
home-mode checkout is listed in its workspace's `project.toml` instead, with nothing stamped
into `.git`. See [Runtime state](configuration.md#runtime-state).

```
spoolway init
spoolway init --yes --provider codex --tracker github --project-key owner/repo
spoolway init --setup home --workspace new --provider claude --examples --tracker none --yes
```

| Flag | Default | What it does |
|---|---|---|
| `--setup <repo\|home>` | `repo`. At a terminal, `workspace only` is highlighted on a checkout with a tracked `.spoolway/` that no workspace lists | Answer `Where should this project's setup live?` without asking |
| `--workspace <NAME\|new>` | | Answer the workspace menu without asking. Implies `--setup home`. A name joins an unlisted checkout to that workspace, or moves a listed one there; `new` starts a new workspace, or moves a listed checkout into one |
| `--provider <claude\|codex\|pi>` | the project's own provider, or `claude` on a fresh one | The coding agent whose skills are installed and which becomes the project's agent profile |
| `--examples` | | Answer `Install the example setup?` yes without asking: write the shipped pipelines, prompts and task templates. Also the answer with nobody to ask |
| `--no-examples` | | Answer `Install the example setup?` no without asking: write `config.toml` and empty `pipelines/`, `prompts/` and `templates/` folders instead |
| `--tracker <github\|jira\|none>` | `none` | The tracker `[issue_tracking]` names |
| `--project-key <KEY>` | | Where tickets open: `owner/repo` on github, a project key on jira. With nobody to answer and no existing key to keep, `init` writes it empty and prints a note naming this flag |
| `--yes` | | Let a run with no terminal write. Without it, a run with nobody to answer writes nothing and exits 0. A run at a terminal does not need it |
| `--force` | | Overwrite existing config, pipeline and prompt files. Keeps the project's provider, tracker and project key unless `--provider` or `--tracker` is passed. In a home-mode clone, names the other clones that share that config before rewriting it |

A skill file that matches no copy spoolway has shipped also refuses `init` before it writes
anything, `--force` included. The error names each such file and `spoolway sync --replace
<path>`. See [Files spoolway refuses](installation.md#files-spoolway-refuses).

`init` deletes a leftover `.spoolway/spoolway-version`, and in home mode the agent's user-level
`.spoolway-version`, and lists each as a `removed` row, such as `removed  .spoolway/spoolway-version`.
See [The retired version marker](installation.md#the-retired-version-marker).

Run again in a project that already has a config, it installs skills for the project's own
configured provider, restores any example file that went missing, and otherwise changes
nothing: with no `--provider`, it keeps the provider already configured rather than falling
back to `claude`, and a `--tracker` with no `--project-key` keeps the project's existing key
instead of blanking it. Hook scripts are written only when a tracker is chosen, whichever one,
so switching trackers later is a `spoolway config set issue_tracking.hook` away.

In a project set up with `--no-examples`, a repeat run writes one prompt: the one named by
`unattended.blocked_prompt` in `config.toml`, `unblocker` by default. It writes it only when no
prompt of that name exists yet, whether tracked, in the old flat form or private. It installs no
pipeline, no other prompt and no template. `--examples` installs them all. See
[Installation and setup](installation.md#scaffolding-a-project).

### `spoolway install <provider>`

Install the pipeline skills for one coding agent. `init` runs this for you.

```
spoolway install codex
spoolway install claude --user
```

| Provider | Skills go in |
|---|---|
| `claude` | `.claude/skills/` |
| `codex` | `.agents/skills/` |
| `pi` | `.pi/skills/`. Loaded once the project is trusted |

`install` writes the skill folders of the checkout it runs in. Run inside a linked worktree, it
writes that worktree's folders and leaves the main checkout's files as they were.

`--user` installs into the agent's user folder instead — `~/.claude/skills/`,
`~/.agents/skills/` or `~/.pi/agent/skills/` — which it loads in every project. It needs no
project and writes nothing into any checkout. A home-mode project's plain `install` goes there
too, with or without `--user`, since its project skill folder sits inside a checkout that home
mode promises to leave untouched. pi's project-trust note is not printed for a user-level install,
since a user folder loads without being asked. See [The pipeline
skills](installation.md#the-pipeline-skills).

| Flag | Default | What it does |
|---|---|---|
| `--force` | | Overwrite files that already exist. Does not override a skill file that matches no shipped copy |
| `--user` | | Install into the agent's user folder instead of the project's |

When any skill file `install` would write matches no copy spoolway has shipped, `install` writes
nothing and fails, naming each such file and `spoolway sync --replace <path>`. See [Files
spoolway refuses](installation.md#files-spoolway-refuses). `install` also deletes a leftover version
marker in the folder it installs into, and lists it as a `removed` row. See [The retired version
marker](installation.md#the-retired-version-marker).

### `spoolway update`

Install the latest release. Runs from any directory, project or not, and writes no project
file. After a self-update at a terminal, it prints the release notes. A successful
install ends with one line telling you to run `spoolway sync` in each project.

```
spoolway update
```

The binary is only updated where npm or Homebrew installed it. A running dispatcher stops the
install and `update` says so. `update` asks the tool that installed the binary which release is
out each time it runs:

| Installed by | Lookup | Wait | Upgrade command |
|---|---|---|---|
| npm | `npm view` | 3 seconds | `npm install -g spoolway@<version> --ignore-scripts` |
| Homebrew | `brew update`, then `brew info --json=v2 marvingygas/tap/spoolway` | 30 seconds | `brew upgrade marvingygas/tap/spoolway` |

If the tool does not answer in time, `update` uses the last known version and carries on. The
output of `brew upgrade` goes straight to the terminal. When it fails, `update` exits with brew's
exit code. See [Keeping spoolway current](installation.md#keeping-spoolway-current).

On a binary that neither npm nor Homebrew installed, `update` starts no process. It prints its
own version and the install line
`curl -fsSL https://github.com/marvingygas/spoolway/releases/latest/download/install.sh | sh`,
then exits 0.

### `spoolway sync`

Bring forward the files spoolway writes, without touching what you wrote. Prompts and task
skeletons are never touched.

It writes the checkout it runs in. In a linked worktree that is the worktree's own files, not
the main checkout's, and the [`checkout:` line](#the-checkout-line) names which one. In a
linked worktree whose branch has no `.spoolway/`, `sync` writes nothing and says to run it in
the main checkout. When the main checkout reads a [source
folder](configuration.md#the-source-folder), that message names the source folder instead.
In the main checkout of such a project, `sync` writes the source folder's files, and the
`checkout:` line names the folder. It refuses when the source is not a checkout or worktree of
this repository. It refuses in a lane of such a project, because that lane reads the setup its
dispatcher runs on and does not change it.

In any other lane's worktree, `sync` refreshes the lane's tracked files and leaves the private overrides
layer alone. If `overrides/config.toml` holds a retired key, the report names the key and says
to run `spoolway sync` in the main checkout.

```
spoolway sync --dry-run
spoolway sync
```

| Flag | Default | What it does |
|---|---|---|
| `--dry-run` | | Print what would change. Writes nothing |
| `--replace <PATH>` | | Replace one file with the shipped version. Yours is saved beside it as `.bak`, or `.bak.<n>` if that name is taken, with the same file mode. Takes a prompt, a skeleton, a hook script, a project skill file, a user-level skill file (absolute or starting with `~`), a pipeline file and `config.toml`. A pipeline file gets only its key block swapped. `config.toml` is rewritten as `sync` does and keeps your values. In home mode a path under `.spoolway/` is the workspace's `config/`. Repeatable |

At a terminal, with something to write or remove, `sync` lists it and waits: enter writes the
files and prints the report; esc, ctrl-c, or the terminal going away
mid-question writes nothing and prints "Nothing was changed." With no terminal to answer, under
`--json`, inside a lane, with `--dry-run`, with `--replace`, or with nothing to write, it writes
straight away with no panel.

See [Keeping a project's files current](installation.md#keeping-a-projects-files-current) for
the panel itself.

`sync` checks that it can make every write and removal before it makes the first. If any check
fails, it writes nothing, names each file it cannot change, and exits with an error. If a write
fails part-way, the error lists every file already changed. The dry run prints the same list a
real run acts on. See [Keeping a project's files current](installation.md#keeping-a-projects-files-current)
for the messages.

`sync` refuses a copied checkout, one that carries the same id as another checkout, the way every
other command does.

`sync` rewrites a skill file, a pipeline key block or a `config.toml` settings reference only
when it equals a copy an older spoolway shipped. One equal to no shipped copy is refused and left
as it is. The refusal names the file and `spoolway sync --replace <path>`. See [Files spoolway
refuses](installation.md#files-spoolway-refuses).

`sync` also deletes the version marker spoolway 0.10.0 left in the project's setup folder and in
each agent's user-level skills folder, and lists each as removed. See [The retired version
marker](installation.md#the-retired-version-marker).

The report lists refused files first. It then lists each file written or removed, and a line
for each replaced key block, each value `sync` set on its own, each group of unknown settings
it kept, each group of settings it added, and each group of retired settings it dropped. See
[Unknown keys](configuration.md#unknown-keys).

When a step runs the deprecated stack command, the report ends with a `note` that names
each `pipeline · step`, above the closing line. See
[Keeping a project's files current](installation.md#keeping-a-projects-files-current).

#### Plan pages in a home-mode clone

In a home-mode clone, `sync` also moves the clone's plan pages into the workspace. It moves each
`.html` file directly inside `<workspace>/dispatchers/<name>/plans/` to `<workspace>/plans/`.
Folders inside it stay, and so do the pages of every other clone.

`sync` then rewrites `plan:` in each pending and queued task of that clone that named a moved
page. It changes only that line. Archived tasks keep their old `plan:`.

If `<workspace>/plans-since` is missing, `sync` writes it before it moves any page. See
[Home mode](concepts.md#home-mode).

`sync` never overwrites a page. A page whose file name is already in `<workspace>/plans/` with
different content stays where it is. Every other page still moves.

Each entry starts with a word, then a path:

| Word | With `--dry-run` | What it reports |
|---|---|---|
| `seeded` | `would seed` | The `plans-since` file, with its number and where the number came from |
| `moved` | `would move` | A page, with its old and new path |
| `rewrote` | `would rewrite` | A task file whose `plan:` line names the new path |
| `refused` | `refused` | A page that did not move, with both paths and each task that names it |

A refused entry looks like this:

```
refused  ~/.spoolway/shop-8mg3gx/dispatchers/shop/plans/2026-10-20-search.html
         — ~/.spoolway/shop-8mg3gx/plans/2026-10-20-search.html is already there
         this task names it: ~/.spoolway/shop-8mg3gx/dispatchers/shop/pending/search-api.md
         rename the page and that task's plan: line to a free name, then run spoolway sync again
```

Run `spoolway sync` again after the rename. In a lane, `sync` moves and rewrites nothing. It
prints one line that says to run `spoolway sync` in the main checkout. In a repo-mode project,
`sync` does none of this.

No other command prints a line or shows a popup about an unrun `sync`. `spoolway doctor` notes
a project that `sync` would change.

### `spoolway whats-new`

Print the release notes embedded in the installed binary. Works offline from any directory.

```
spoolway whats-new
spoolway whats-new --since 0.1.0
```

| Flag | Default | What it does |
|---|---|---|
| `--since <VERSION>` | | Print every embedded release after this version, oldest first |

### `spoolway doctor`

Check that everything the configured pipeline needs is present. It still runs when the config
or a pipeline file does not parse. When the config does not parse, it names the file at fault:
the tracked `.spoolway/config.toml`, or the override layer's `config.toml`. One check opens a throwaway pane and runs a command in it
to prove a lane can start.

```
$ spoolway doctor
28 checks passed.
```

| Flag | Default | What it does |
|---|---|---|
| `-v`, `--verbose` | | Print every check, including the ones that passed |
| `--no-live` | | Skip the throwaway-pane check |
| `--live` | | Run the throwaway-pane check even from outside the herdr pane it would open a pane in |

By default it prints only failures, notes and a closing line. A failing run exits non-zero.
`--json` prints the findings as one object. The `bound to its home` check, under `-v`, names
whether the project runs in repo mode or home mode. A note names each workspace under
`~/.spoolway/` that lists no checkout, to be removed by hand. See
[Home mode](concepts.md#home-mode).
A note names each project home under `~/.spoolway/` whose recorded checkout is gone, by path,
so you can delete the folder. A workspace is named only when all of its clones are gone.
`doctor` deletes nothing.

When the configured hook declares a `# spoolway-login: <command>` line, the full run adds one
row labelled `<hook> login`. It runs that command and fails on a non-zero exit or after 15
seconds, as below. The warnings screen shown before dispatching never runs it.

```
  FAIL  jira.sh login: `acli jira auth status` failed: ✗ Error: unauthorized: use 'acli jira auth login' to authenticate. Log in again with `acli jira auth login`, then re-run `spoolway doctor`.
```

A `FAIL` row labelled `queue ids are unique` names each queue file that holds an id another file
holds. A `FAIL` row labelled `no queued task is named like a routine` names each queued task whose
id is the name of a routine.

A `FAIL` row labelled `routines` names each task id that two or more routine files hold, with
every file and an id to give one of them:

```
  FAIL  routines: task id `lint` is in two routines — .spoolway/routines/backend/lint.md and .spoolway/routines/frontend/lint.md. give one of them another id:, such as backend-lint.
```

A `FAIL` row labelled `no deleted task left a worktree or branch` names each worktree and
`task/<id>` branch that no queued task owns, with the commands that drop them and the rename
that keeps the work. The row also fails when git cannot list the worktrees.

A `FAIL` row labelled ``gate of task `<id>` `` names a task whose `gate_at:` names a step its
pipeline does not have or that runs a command, with the line `spoolway pipeline check` prints. A task at `done` is not
reported. The row also shows on the warnings screen before dispatching.

A `FAIL` row labelled `issue tracker` names each task hook run that exited non-zero. It says what
did not happen to the issue, quotes the first line of the hook's log as the reason, says whether the
task is fine or how to restart it, and gives the log path.

A `FAIL` row labelled `the configured hook script has Unix line endings` names a hook whose first
line ends in a carriage return. A `FAIL` row labelled `the configured hook script is executable`
names a hook with no executable bit and gives its mode. Each row gives the command that fixes it.
See [The issue-tracking hook](configuration.md#issue_tracking--a-hook-fired-on-task-events).

A `FAIL` row labelled ``prompt `<name>` `` names a step prompt that starts with `/` or holds `..`.
A `FAIL` row labelled ``task template of pipeline `<name>` `` names a pipeline whose
`task_template:` file is missing.

```
  note  2 project home(s) under ~/.spoolway/ record a checkout that is gone; delete a folder to remove it: /home/you/.spoolway/scratch-1a2b, /home/you/.spoolway/demo-3c4d
```

With `[shared]` on, a note names a failed publish with its cause, the last good publish and the
fix. A project with no `origin` gets a note that says how to add one or turn sharing off. A
publish record that cannot be read gets a note too.

```
  note  shared publish failed at 14:02: /mnt/team/spoolway is not there. Last good publish 13:02. Mount the shared folder, or set [shared] dir in ~/.spoolway/webshop-1a2b/overrides/config.toml, then run `spoolway publish`.
```

A note names every key in `config.toml` that this spoolway does not know. See
[Unknown keys](configuration.md#unknown-keys).

Under `-v`, one `editor` row names the editor the TUI's `open task` runs. A setting that cannot work
prints a note with the fix and is never a failure. See [Editor](dispatcher.md#editor).

```
  ok    editor — notepad.exe, from $VISUAL — own window, Windows paths
```

A note names a zero retention window, with the command that sets one. `housekeeping.retention_days`
at `0` keeps the problem log and every run log forever. `[shared] retention_days` at `0` keeps every
line of the shared problem log. The warnings screen shows the same note under `settings`.

```
  note  housekeeping.retention_days is 0, so the problem log and every run log are kept forever — set a window: spoolway config set housekeeping.retention_days 30
  note  [shared] retention_days is 0, so the shared problem log keeps every line — set a window: spoolway config set shared.retention_days 180
```

A note names each `pipeline · step` that runs the deprecated stack command. See [Checking the setup](installation.md#checking-the-setup).

A note names each file `sync` refuses, on its own line with the reason. A refused file is not
counted in the `file(s) are behind this spoolway` note. See [Files spoolway
refuses](installation.md#files-spoolway-refuses).

The throwaway-pane check only opens a pane when `doctor` runs inside the herdr pane it would
open one in. From any other shell — a script, a test sandbox, another agent's terminal — it
skips the check with a note instead. A running herdr server answers even without `HERDR_*`
set, so without this skip the check would open its pane in the caller's own real herdr
session. `--live` runs the check anyway; `--no-live` always skips it. The two flags conflict
and cannot be combined.

### `spoolway herdr bind`

Print the three `[[keys.command]]` blocks this writes into herdr's
`~/.config/herdr/config.toml`, then write them once confirmed.

```
$ spoolway herdr bind

  ~/.config/herdr/config.toml — 3 bindings to add

  prefix+alt+s  popup   spoolway init
  prefix+alt+d  popup   spoolway
  prefix+alt+k  popup   spoolway doctor

  Write them? [y/N] y

  wrote 3 bindings to ~/.config/herdr/config.toml
  reloaded the running herdr config
```

| Flag | Default | What it does |
|---|---|---|
| `--yes` | | Answer the confirmation yes without asking |

Each block opens `init`, bare `spoolway` or `doctor` as an 80%×80% popup. A key already
bound, to this or to anything else, is skipped and reported, never overwritten. The command
each block runs is `spoolway`, when that resolves on `PATH`; otherwise the absolute path to the
plugin's own binary, read off `herdr plugin list --json`. After a successful write it runs
`herdr server reload-config` and reports that separately, so a write that landed and a reload
that failed are never mistaken for one outcome.

### `spoolway herdr unbind`

Remove the blocks `bind` wrote from `~/.config/herdr/config.toml`, leaving every other block,
comment and table untouched.

```
$ spoolway herdr unbind

  ~/.config/herdr/config.toml — 3 bindings to remove

  prefix+alt+s   prefix+alt+d   prefix+alt+k

  Remove them? [y/N] y

  removed 3 bindings from ~/.config/herdr/config.toml
  reloaded the running herdr config
```

| Flag | Default | What it does |
|---|---|---|
| `--yes` | | Answer the confirmation yes without asking |

Only a block whose command matches one `bind` writes is removed. It also reloads the running
herdr config afterward, reported on its own line.

## Called by lanes, not by you

Prompts call these. You rarely run them yourself.

### `spoolway report [<task>]`

Report a step's outcome. The task defaults to `$SPOOLWAY_TASK`. A lane may only report on its
own task.

```
spoolway report --pass -m "tests green"
spoolway report --fail -m "review found a missing migration" --handoff "add the migration for sessions"
```

| Flag | Default | What it does |
|---|---|---|
| `--pass` | | The step succeeded. Route along `on_pass`. On `blocked`, when the step this pass stands in for is an agent step with `gate: on_pass` or `gate: always`, it lands on `paused` at that step's own gate instead. A command step is handed back to itself. In an unattended run the fourth such pass in a row parks the task on `paused` instead. See [Loops](pipelines.md#loops) |
| `--stage <STEP>` | | Only with `--pass` on `blocked`: land on `<STEP>` instead of the default. `<STEP>` must be one this task has already run, or the step the task is blocked at, even if that step never launched. It is never one past a gate this pass has not answered for |
| `--fail` | | The step is not finished, or a requirement is not met, so another round is needed. Route along `on_fail` |
| `--block` | | The step cannot be finished: something unexpected is in the way, or the planned solution does not work out. Escalate |
| `--pause` | | Only on `blocked`: park the task on `paused` for a person |
| `-m`, `--message <TEXT>` | | One line for the status log |
| `--handoff <TEXT>` | | One thing the next step should know. Repeatable. A blank one is left out. Written into `## Handoff`. A report a gate holds needs at least one |

A report a gate holds, with no non-empty `--handoff`, is refused with exit 2. Nothing is recorded, and the task stays where it was:

```
error: this pass is held at `deploy`'s gate for a person, and carries no
handoff for them. report again with at least one --handoff: what this step
did, in plain words, then how to verify it. nothing was recorded.
```

A report that is held prints the held line, then each `--handoff` of the report indented, and nothing after them:

```
ship: deploy --pass--> paused - held here for a person

  shipped the build
  open https://example.test and log in
```

A pass from `blocked` held at an origin step's gate adds ``, at `<step>`'s gate`` to the held line.

A report from a `queued`, `paused` or `hook_failed` task is refused, because no lane works at any of those stages. The refusal names the next action: `spoolway resume <task>` for a paused task, `spoolway resume <task>` to run the hook again for a `hook_failed` task, and waiting for the dispatcher for a queued one.

While a dispatcher runs, the route comes from the pipelines it loaded at start. See [Editing a
pipeline while it runs](dispatcher.md#editing-a-pipeline-while-it-runs).

See [Gates](pipelines.md#gates).

### `spoolway stack [<task>]`

Deprecated. Commits what is left in the task's worktree, squashes the branch to one commit and force-pushes it for the task's pull request. The task defaults to `$SPOOLWAY_TASK`.

`stack` runs only in the task's own worktree. That is a linked worktree on the task's `branch:`, or on `task/<task>` when the task has no `branch:`. A step's worktree comes from `$SPOOLWAY_WORKTREE`. Run by hand, `stack` uses the current directory.

When the task's first dependency was [closed without a pull request](tasks.md#a-dependency-closed-without-a-pull-request), `stack` opens the pull request against the `starts_from` that dependency recorded and stacks it on nothing.

When the first dependency did its work and opened no pull request, because its chain went on past the handover step, `stack` opens the pull request against that dependency's `starts_from`, prints ``none — dependency `<dep>` opened no pull request, so `<task>` stands on `<base>` ``, and stacks it on nothing. It does this only when GitHub reports no pull request for the dependency's branch. If `gh` cannot answer, `stack` exits 1 saying the dependency has no pull request to stack onto.

From any other directory, `stack` exits 1 before it commits, squashes or pushes. The main checkout, your own worktree and another task's worktree are all refused. A worktree on a detached HEAD is refused with a message that says to check out the task's branch.

```
`stack` hands a task over from the task's own worktree, and this is not one.
  Nothing was committed or pushed. Run it in r1's worktree,
  or let r1's handover step run it.
```
