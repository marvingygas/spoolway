---
domain: configuration
covers: ["src/config.rs", "src/confkv.rs", "src/confdoc.rs", "src/overrides.rs", "src/tracking.rs", "src/retain.rs", "src/local.rs", "assets/hooks/**", ".github/workflows/spoolway-issues.yml", ".github/scripts/close-jira.sh"]
---

# Configuration

Every setting lives in one file: `.spoolway/config.toml`. It holds facts about this machine:
where lanes run, how many at once, what a model costs. What a step runs and which model it
uses is written in the pipeline file. See [Pipelines](pipelines.md).

## Editing it

```
spoolway config contract       # every setting, its values and one sentence
spoolway config edit           # open the file in $VISUAL, $EDITOR or vim, checked on save
spoolway config show           # the whole config
spoolway config list           # every scalar key, as `key = value`
spoolway config path           # every place the setup lives, and every workspace on the machine
spoolway config get agents.pi.kind
spoolway config set models.claude-opus-5.input 5.0
```

The top of the file holds a table of every key, its values and one sentence. `config set`
changes one key and leaves every other byte alone. A file with CRLF line endings keeps them, so
one `config set` changes one line. A comment after the value stays. Setting a key to the value it
already holds changes no byte. A key of a `[models]` row written as an inline table, such as
`"claude-haiku-5-5" = { context_window = 200000 }`, is changed inside that row.

`config set` refuses a key the file does not already hold, with two exceptions: a
`[models."<glob>"]` field and `agents.<profile>.concurrency` are created on first write.
A model glob may be quoted in the key, as in `spoolway config set
'models."claude-haiku-5-5".context_window' 200000`. It names the same row as the unquoted glob.

`spoolway sync` rewrites the table when it matches a table an older spoolway shipped. It refuses a
table that matches none, and `spoolway sync --replace .spoolway/config.toml` rewrites the file and
keeps its values. See [Files spoolway refuses](installation.md#files-spoolway-refuses).

A key that `config set` creates is written where `spoolway sync` would put it, with no comment
above it. The keys after it move down. The first `[models."<glob>"]` row also removes an empty
`[models]` header. A file that only `config set` has changed is therefore not behind, and `sync`
leaves it as it is.

`spoolway sync` also writes the commented `prompt_cache_ttl` example for each `claude` or `codex`
profile that has no row for its glob. See [`[models."<glob>"]`](#modelsglob--what-a-model-costs-and-how-big-its-window-is).

A `config.toml` that is a symlink stays one. `config set` writes the new value into the file the link
points at. If the link points at a file that does not exist yet, `config set` creates that file.

Parallel `config set` calls in one project run one after another, and each saves its key. So do
`spoolway sync` and `spoolway override promote config.toml`: each is ordered with `config set`,
and none of them loses a key another wrote. A call waits up to ten seconds for the one before it.
After that it exits 1, names the process that holds the lock, and writes nothing. Run it again.

In the main checkout, `config set` writes `.spoolway/config.toml` there. In a linked worktree that
has its own `.spoolway/` on a branch, it loads, checks and saves that worktree's `config.toml`.
It then prints this line, with the worktree's branch:

```
  the main checkout keeps its own copy until feature/limits merges
```

Commit the file on the branch and open a pull request. The dispatcher keeps reading the main
checkout's config until the branch merges.

`config set` refuses, and writes nothing, in three worktrees. Two refusals print the command to
run in the main checkout, as `spoolway -C <root> config set …`. The refusal in a task's worktree
does not. It tells the lane to write the setting it wanted into its report, so a person makes the
change.

| Worktree | Why it refuses |
|---|---|
| A worktree whose branch has no `.spoolway/` | There is no setup in it to write. |
| A worktree the dispatcher made for a task | The dispatcher reads the project's config, not this worktree's. A lane does not change the project's setup, so it writes the setting into its report. |
| A worktree on a detached HEAD | The change would have no branch to be committed on. Check a branch out first. |

A lane is refused in the main checkout too. See [Commands in a lane](#commands-in-a-lane).

### What `config set` checks

`config set` checks the value's type. It also runs the checks of `spoolway doctor` that read only
the config, the hook files and the pipeline files. It treats the result in one of two ways.

| Value | Result |
|---|---|
| One that can never be right | The command refuses, names the values that are allowed, and saves nothing. |
| One that names something not set up yet | The command saves the value and prints a warning on stderr. `spoolway doctor` fails until the missing piece is added. |

These keys are refused:

| Key | Refused when | Allowed |
|---|---|---|
| `issue_tracking.hook` | The value is not a bare filename | A bare filename in `.spoolway/hooks/`, or blank |
| `shared.dir` | The value is not blank, not absolute and is neither `~` nor starts with `~/` | An absolute path, `~` or a path starting with `~/`, or blank |
| `models.<glob>.input`, `output`, `cache_read`, `cache_write_5m`, `cache_write_1h`, and the same rates under an `above_<N>k_tokens` tier | The value is negative, `inf` or `NaN` | A finite number of dollars per million tokens, 0 or more |
| `unattended.max_cost_usd` | The value is negative, `inf` or `NaN` | A finite number of dollars, 0 or more |
| `dispatch.lane_quiet`, `dispatch.lane_child_ceiling` | The value is `0`, `0s` or any other zero duration | A duration above zero, such as `15m` or `1h` |

Warnings come from the same checks `doctor` runs. They cover only the keys you set:

| Key set | Warned when |
|---|---|
| `unattended.blocked_agent` | The name has no profile in `[agents]` |
| `unattended.*` | `unattended.blocked_model` is blank |
| `unattended.blocked_agent`, `unattended.blocked_model` | The `blocked` step would be blocked before it compacts. The warning is the line `doctor` fails that step with. |
| `unattended.blocked_prompt` | The prompt file of the `blocked` step is missing |
| `issue_tracking.*` | Any issue-tracking check of `doctor` fails, such as a missing hook script or a blank `project_key` beside a hook |
| `models.<glob>.compact_ctx`, `agents.<profile>.session_blocked_ctx` | A pipeline step would be blocked before it compacts. The warning is the line `doctor` fails that step with. |

A warning does not fail the command, so a script can set keys one after another.

A base rate set to `0` also prints a `warning:` line on stderr. `doctor` does not fail on it. A zero
base rate means unset, so for a model that the price table or another `[models]` row prices, the
line names the rate that stays in effect. For a model nothing prices, there is no line.

A zero rate inside an `above_<N>k_tokens` tier means unset too, when the price table or another
matching `[models]` row has a tier at the same threshold: the line names the rate that stays in
effect. Where no tier at that threshold fills it in, the rate is charged as zero, and the line says
that part of a request is free above the threshold.
Setting a tier rate to `0` where the row has no tier writes no tier. The line names the tier the
model keeps.

```
$ spoolway config set unattended.blocked_agent ghost
unattended.blocked_agent = ghost
warning: no agent `ghost` in [agents] yet — `spoolway doctor` fails until one is added
```

The checks on `issue_tracking.*` look for `acli` and `jq` on `PATH`. They also run
`<tool> --version` for each tool a hook declares.

`config set` also checks the agent profiles. It refuses a `permission_mode` the profile's `kind`
does not accept. It refuses a `session_reuse_ctx` or `session_blocked_ctx` outside `0` to `100`.
It refuses a `session_blocked_ctx` that is not above `session_reuse_ctx`.

Only a wrong value that the command itself introduces is refused. A wrong value already in the
file does not stop `config set` from changing another key. The same holds for each key of the
overrides layer.

### With an active overrides layer

`config set` writes the tracked `config.toml` and checks the new value against the other tracked
values. A key in `overrides/config.toml` never reaches the tracked file. It does not make
`config set` refuse another key.

The warnings above are judged on the config the project runs on, which is the tracked file
merged with the layer. `spoolway doctor` judges the same config.

When the layer still decides the value in effect for the key just set, `config set` prints a
note on stderr. The note names the value in effect. A layer value that fails to apply is
dropped on load, so it draws no note.

```
$ spoolway config set dispatch.lane_quiet 20m
dispatch.lane_quiet = 20m
note: ~/.spoolway/<project>/overrides/config.toml still sets `dispatch.lane_quiet`, so the value in effect is 5m.
  `spoolway override drop config.toml dispatch.lane_quiet` removes just that key and lets the value just set apply. `spoolway override drop config.toml` clears the whole config layer, and `spoolway override promote config.toml` writes all of its keys, this one included, into the tracked file.
```

When the value in effect differs from the one just set and no layer key sets it, the note says
that another change to the config landed after this one. It does not name the layer file.
Run `spoolway config get <key>` to see what the key holds.

### Wrong values written by hand

A line edited by hand in `config.toml` can hold a value that loads but that spoolway cannot run
on. This covers the three agent-profile values above. It also covers a model's `compact_ctx`
over `100`, and a `dispatch.lane_quiet` or `dispatch.lane_child_ceiling` of zero. Two commands report each such value:

| Command | What it shows |
|---|---|
| `spoolway doctor` | A failed check that gives the value and the path of `config.toml`. |
| `spoolway config edit` | An error that lists the values, after the file loads. |

Both read the tracked `config.toml`, not the file merged with the overrides layer. A layer key
that corrects the value does not hide it.

The dispatcher refuses to start a step that uses such a value. The step's lane does not start.
See [Compaction threshold](agents.md#compaction-threshold).

```
$ spoolway doctor --no-live
  FAIL  agents.claude holds a valid value: `session_blocked_ctx` (15) must be above `session_reuse_ctx` (20) (in .spoolway/config.toml; correct it with `spoolway config edit`)

$ spoolway config edit
spoolway: .spoolway/config.toml parses, but holds 1 value(s) spoolway cannot run on: `session_blocked_ctx` (15) must be above `session_reuse_ctx` (20) — reopen it with `spoolway config edit`
```

## Runtime state

This section describes repo mode, where the checkout itself holds the tracked files. A
checkout with no `.spoolway/` can run in home mode instead, reading its config from a
workspace elsewhere on the machine. See [Home mode](concepts.md#home-mode).

The checkout holds the tracked files: `config.toml`, `.spoolway/pipelines/` and
`.spoolway/prompts/`. Everything spoolway writes while it runs lives at
`~/.spoolway/<label>-<id>/`. The `<id>` is a short id stamped into the project's `.git`
directory, which every branch and worktree of one clone shares. The `<label>` is a cleaned-up
form of the checkout's name, cut to 64 characters. A name that is blank gets the label `project`.

Every command needs `HOME` to be set. When `HOME` is unset or empty, the command refuses, names
`HOME` and writes nothing.

The binding is two files that must agree: the stamp at `.git/spoolway-id`, and the record at
`~/.spoolway/<label>-<id>/project.toml`. Every command checks them before it does anything else.

| Case | What happens |
|---|---|
| The home already records this checkout | The command runs. |
| The checkout has no stamp and no home records it | It stamps itself and writes the record. A fresh clone needs no `init` first. Commands started together in a fresh clone agree on one home. |
| The record names a checkout that is gone, one without the id, or a linked worktree of this clone | The record is rewritten to name this checkout. One line says so. A moved checkout, or a moved superproject, finds its queue this way. The command then runs `git worktree repair` on the task worktrees under the home, so git works in them again. When that repair fails, a note on stderr names the `git worktree repair` command to run by hand. |
| `.git/spoolway-label` is missing, and a home's `project.toml` records this id | The label is read from that home and written back. |
| `.git/spoolway-label` is missing, and no home records this id | The command refuses, names `.git/spoolway-id` and tells you to delete it and run `spoolway init`. |
| Anything else | The command refuses, naming both files by absolute path. |

A home is always named with the clone's own id. A command that finds no id for the checkout
refuses and tells you to run `spoolway init`.

`spoolway init` writes the stamp and the record together, after its last question. A cancelled
`init` leaves `.git` and `~/.spoolway/` as they were.

A third file, `.git/spoolway-root`, sits beside the id stamp in the same common git directory.
It records the checkout's own absolute path. Unlike the id, which is minted once, it is
rewritten each time the checkout is stamped: by `spoolway init`, and by the first command that
binds an unstamped checkout. It is also rewritten when a moved checkout's record is rewritten.
It exists for one case that neither the id stamp nor an ordinary
`git rev-parse` answers: a `--separate-git-dir` clone or a submodule. There the common git
directory need not sit inside the checkout, so its parent is not a reliable way back to it.

Nothing checks `spoolway-root` against anything else. It is a locator, not part of the binding
above. A linked worktree finds its checkout from the common directory's parent when that parent
checks out, then from this record when it names no linked worktree, then from the workspace's clone listing. When none of the
three answers, as in a fresh `--separate-git-dir` clone or submodule with no record, `spoolway
init` refuses that linked worktree and tells you to run `spoolway init` in the main checkout
first. Run `spoolway init` there before working from a linked worktree of such a clone.

| Directory | Holds | Swept by |
|---|---|---|
| `queue/`, `pending/`, `worktrees/`, `removing/`, `overrides/`, `local/`, `claims/` | Work in flight | Never |
| `plans/` (its `.html` plan pages and mockup folders) | Plan pages and mockups | Never by age. `archive_retention_days` deletes a page or folder once no task names or links it. See [`[housekeeping]`](#housekeeping--everything-spoolway-does-for-its-own-upkeep). |
| `archive/` (its `<id>.md` files and `index.jsonl`) | Finished tasks | `archive_retention_days`, off by default |
| `scratch/`, `headless/` (lane records, and lane logs in `headless/logs/`), `system-prompts/` | What finished runs left behind. An entry of a task still in the queue is kept, except in `system-prompts/`. | `retention_days` |
| `commands/`, `tracking/`, `cuts/` | Run files of a task still in the queue | Deleted when the task is archived; `retention_days` sweeps only strays, and keeps an entry whose task is still in the queue |
| `logs/<project>/` (beside the home, with the problem log) | A copy of the log of each command step that failed and sent its task anywhere but `done`, named `<task> · <step> · <YYYY-MM-DDTHH-MM>.log` | `retention_days`. A copy of a task still in the queue goes too. |
| `project.toml`, `lanes.json`, `first-pass`, `last-pass`, `plans-since`, `usage.jsonl`, `dispatch.pid`, `problems-open.json`, `spoolway.pid`, `archive-index.lock`, `edit.lock`, `jobs.toml`, `jobs.state.json`, `collapsed-groups.json`, `board-view.json` | Project records | Never |

A lock file that a crashed process left behind gets an empty `<lock>.reap` file beside it the next
time another process clears it. See [A lock left by a crashed process](dispatcher.md#a-lock-left-by-a-crashed-process).

In home mode, `plans/` and `plans-since` sit in the workspace, not in a clone's home. The archive
sweep deletes plan pages there as well, and `plans-since` is never swept. The problem log and
`logs/<project>/` sit in the workspace's own `logs/`, as `<dispatcher>.log` and `<dispatcher>/`. See
[Home mode](concepts.md#home-mode).

Every directory inside a home is created the first time something resolves it. `overrides/` is
the exception. It is never created for you, because its absence is how the patch layer is
turned off. See [The overrides layer](#the-overrides-layer).

`local/` holds a project's own private pipelines, prompts and task skeletons, read only in
repo mode. See [Private pipelines](pipelines.md#private-pipelines).

Delete `~/.spoolway/<label>-<id>/` to forget every task, plan and lane. The checkout is
untouched. The next command in that checkout refuses, because the checkout still carries a stamp
no home holds. Delete `.git/spoolway-id` too and run `spoolway init` again to mint a fresh id
and a fresh home.

### The source folder

A project whose main checkout has no `.spoolway/` can read its whole setup from another folder.
Set it with `spoolway config source <folder>`. The folder is a checkout or worktree of this
repository that holds a `.spoolway/`. The command stores the folder's absolute path as the
`source` line in the project's own `project.toml`:

```
$ spoolway config source ~/dev/app-adopt
  spoolway uses ~/dev/app-adopt as its setup
```

```toml
source = "/home/you/dev/app-adopt"
```

`spoolway config source <folder>` changes the folder. `spoolway config source --clear` removes
the line. See [`config source`](cli-reference.md#spoolway-config-source-folder--clear).

A worktree that spoolway made for a task is refused as a source. It is deleted when its task is
handed over.

Bare `spoolway` can set the line for you. It starts in a main checkout with no `.spoolway/`, no
workspace and no `source` line. If another worktree of the repository holds a `.spoolway/`, bare
`spoolway` opens a picker of those worktrees before any tab. Lane worktrees are not listed.

```
╭─ read the setup from ──────────────────────╮
│  search:                                   │
│  > ~/dev/app-adopt                         │
│    ~/dev/app-limits                        │
│                                            │
│  [enter] confirm   [f] search   [esc] back │
╰────────────────────────────────────────────╯
```

| Key | What it does |
|---|---|
| `enter` | Writes the highlighted folder as the `source` line and opens the screen |
| `f` | Searches the list |
| `esc` | Leaves and writes nothing |

With no worktree to list, bare `spoolway` prints the same refusal as any other command.

While a source is in use, every tab of the screen shows one dim row under the tab strip. It names
the setup folder the screen reads:

```
setup  ~/dev/app-adopt/.spoolway
```

With no source, the row is not drawn.

| Where | What happens |
|---|---|
| The main checkout has no `.spoolway/`, and no workspace lists it | The config, pipelines, prompts, hooks and jobs are read from `<source>/.spoolway/`. |
| A linked worktree has no `.spoolway/` of its own | It reads the same source. A worktree with its own `.spoolway/` reads that. |
| A dispatcher lane's worktree | It reads the same source, whatever `.spoolway/` the lane's own worktree carries. `spoolway report`, `config get` and `prompt show` there print the dispatcher's setup. |
| The main checkout has a `.spoolway/` | The first command that finds it deletes the `source` line and prints one note on stderr. |
| The folder is gone or holds no `.spoolway/` | The command refuses, names the folder and tells you to point the line at another one. |
| The path is relative or starts with `~` | The command refuses and asks for the full path. |

`config source` accepts a relative folder and stores it as an absolute path.

The note reads `note  <checkout> has its own .spoolway/ now; cleared the source <folder>`.

A workspace clone has no `source` line. A project with no line behaves as it always does.

While the source supplies the setup, these commands run in the main checkout and write the
source folder's files:

| Command | What it prints |
|---|---|
| `config set` | The new value, then `  spoolway uses <folder> as its setup` |
| `override promote` | The promoted keys, then the same line |
| `sync` | The [`checkout:` line](cli-reference.md#the-checkout-line) naming the folder, then the report |

`config path` and the `checkout:` line name the source folder:

```
$ spoolway config path
checkout: ~/dev/app-adopt
mode:      repo
setup:     /home/you/dev/app-adopt/.spoolway
```

A source that is not a checkout or worktree of this repository is refused by these three
commands. The refusal says to run `spoolway config source <folder>` or `spoolway config source
--clear`.

While the source supplies the setup, these commands refuse in the main checkout and say so:
`pipeline promote`, saving or deleting a routine or job on the board, and the eval tab's CSV
export. Check out a branch that carries `.spoolway/`, or run `spoolway init` in the checkout.
`spoolway init` in the main checkout writes its own `.spoolway/` and leaves the source alone.
`spoolway init` in a linked worktree, while the main checkout has no `.spoolway/`, writes the
worktree's `.spoolway/` and records the worktree as the source. See
[`init`](cli-reference.md#spoolway-init).

A linked worktree with no `.spoolway/` of its own refuses `config set` and `sync`. The refusal
gives a `-C` line, or a `sync` command, that names the source folder.

A spoolway binary that does not know the `source` key ignores it. If that binary rewrites
`project.toml`, the line is dropped and the project refuses again until the line is written back.

## The overrides layer

`~/.spoolway/<project>/overrides/` patches the tracked pipelines, config and prompts without
changing the checkout. It is merged at load time, and nothing downstream sees a difference.

```
~/.spoolway/<project>/overrides/
  pipelines/<name>.yml     # patches one pipeline, by file name
  config.toml              # patches the config, by dotted key
  prompts/<name>/PROMPT.md # replaces one prompt whole
```

A pipeline patch names steps by id and only the keys it changes:

```yaml
steps:
  implement:
    model: claude-opus-5
```

A pipeline patch may also set `description`, `task_template` and `add_dirs` above `steps:`.

One override is one step's whole entry: every key it sets on that step id. An entry is stale
when it sets `id:`, names a step the pipeline no longer has, or leaves the step invalid once
merged, for example a step that already runs a command and gets `agent:` added on top. A
stale entry is left out of the merge. The step stays exactly as the tracked file wrote it, and
every other entry, in this file and in every other, still applies. A config patch key the
tracked config would refuse is left out the same way, with every other key in the patch still
applied. A wrong value already in the tracked config does not stop a layer key from applying; see
[Wrong values written by hand](#wrong-values-written-by-hand). A `session_reuse_ctx` and a
`session_blocked_ctx` that are valid as a pair both apply, whichever the file lists first. For
example, `5` and `12` over tracked `20` and `40` read as `5` and `12`. A pair that is wrong
together, such as `30` and `10`, leaves out the key that fails and applies the other. A prompt
override for a prompt the checkout no longer has is left out too. A pipeline
patch or a prompt override written for a private target is also left out of the merge — a
patch only ever applies to a tracked file — but is named as waiting on `spoolway pipeline
promote`, not as missing, since the name is not wrong, only not tracked yet. The override file
itself is left alone, except for one case: `spoolway sync` deletes a key on the [Retired
keys](#retired-keys) list from `overrides/config.toml`, the same way it drops that key from
the tracked file. Run in a lane, `spoolway sync` leaves the layer as it is and reports the
retired keys it left there. A config patch key merely unknown to the tracked config, such as a typo,
stays in the override file for you to fix yourself.

Outside a lane, each command that loads prints one stderr line per entry it leaves out:

```
spoolway: override ignored — pipelines/release.yml step `publish`: names both `run:` and `agent:` — a step runs a process or a model, not both
```

A command running inside a lane prints nothing. `spoolway override list`, its `--json` form
and `spoolway doctor`'s standing note mark the same entries and reasons.

Bare `spoolway` and the dispatcher its dispatch tab starts print no such line. The dispatch tab
names each ignored entry in the overrides popup it asks before it starts a dispatcher. The popup
draws the entry's row as `ignored — <reason>` in place of its keys, with every other row
unchanged. See [`spoolway dispatch`](cli-reference.md#spoolway-dispatch).

The popup's `don't ask again until this changes` answer hides it until the layer changes or the set of ignored entries changes. An
entry that stops fitting with no override file touched, such as a step a pull renamed, brings the
popup back.

### A layer file that does not parse

While `overrides/config.toml` is not valid TOML, commands that load the config stop with an
error. Two commands still work. `spoolway doctor` names the layer file as the one that does not parse, with the
command that removes it. `spoolway override drop` removes the file, so a bare drop or
`spoolway override drop config.toml` clears the layer. When the tracked `.spoolway/config.toml`
is the file that does not parse, `doctor` names that file instead.

`spoolway override promote config.toml` writes every key of the layer into the tracked file,
or none. A session pair that is valid together is written as a pair. A key the tracked config refuses stops the promote with an error naming that key. The
tracked file stays as it was, and the layer keeps all its keys.

`spoolway override promote` keeps the entry in the layer. The running dispatcher keeps using the
overridden values until you remove the entry with `spoolway override drop`. In a linked worktree
that has its own `.spoolway/`, it writes that worktree's pipeline file, prompt or `config.toml`.
The layer belongs to the whole project, so the entry stays there for every checkout. The main
checkout's files stay as they were until the branch merges. A worktree with no `.spoolway/` of
its own, a dispatcher lane and a worktree on a detached HEAD refuse, as `config set`
does.

The overrides tab's active section promotes whole files onto a branch you pick, in the checkout
that holds it. See [Promoting from the tab](dispatcher.md#promoting-from-the-tab).

### When an override takes effect

| Override | When a running dispatcher uses it |
|---|---|
| `config.toml` | On the next pass, with no restart. |
| `prompts/<name>/PROMPT.md` | When a lane starts. |
| `pipelines/<name>.yml` | After the dispatcher restarts, the same as an edit to a pipeline file. |

The same rule holds for the tracked `.spoolway/config.toml`. `spoolway config get` shows a new
value at once. The running dispatcher keeps the old value of
the `unattended.blocked_*` keys until you run `spoolway dispatch reload`
or restart it. See [Editing a pipeline while it runs](dispatcher.md#editing-a-pipeline-while-it-runs).

Write and inspect the layer with `spoolway pipeline override`, `prompt override`,
`config override` and `spoolway override list | promote | drop`. `spoolway config override --set
<key>=<value>` writes one config key, and `spoolway override drop <target> <key>` removes one key
of a pipeline or config patch. A file left with no key is removed from the layer. See
[`spoolway override`](cli-reference.md#spoolway-override-list--promote--drop).

### Commands in a lane

A dispatcher lane does not change the project's setup. These commands exit 1 and write nothing,
wherever the lane runs them: in its own worktree or in the main checkout. The dispatcher sets
`SPOOLWAY_TASK` on every lane, and the commands read it to tell a lane from a person. Each refusal is
logged as `lane.refused-command`. Run from your own checkout, without that variable, the same
commands work. The rule holds in repo mode and in home mode, where a lane's worktree sits under
the dispatcher folder's `worktrees/`.

| Command | What it would write |
|---|---|
| `spoolway config set` | The project's `config.toml`. |
| `spoolway config source` | The `source` line of the project's `project.toml`. |
| `spoolway override drop` | Removes the layer, one entry of it, or one key of an entry. |
| `spoolway pipeline override` | `overrides/pipelines/<name>.yml` |
| `spoolway prompt override` | `overrides/prompts/<name>/PROMPT.md` |
| `spoolway config override`, with or without `--set` | `overrides/config.toml` |
| `spoolway pipeline copy`, `spoolway prompt copy` | The private `local/` folder. In home mode, the workspace's own setup. |
| `spoolway pipeline rename` | The private pipeline file, its task skeleton, and the tasks and jobs that name it. |

The refusal tells the lane to write the change it wanted into its report, so a person makes it.
`spoolway override promote` and `spoolway pipeline promote` refuse in a lane as well.

The dispatcher reads the main checkout's `config.toml`, not the copy on a lane's own branch. In a
worktree that carries that copy, `spoolway config show`, `config list`, `config get` and `doctor`
read the branch copy and print a note on standard error saying so. A value read there is not the
value the dispatcher runs on.

## `[dispatch]` — the run loop

```toml
[dispatch]
lane_quiet = "15m"
auto_commit = true
priority = "group"
lane_child_ceiling = "1h"
visible_lanes = 3
hide_commands = false
autofocus_panes = false
lane_layout = "panes"
tips = true
add_dirs = []
```

| Key | Default | What it controls |
|---|---|---|
| `lane_quiet` | `15m` | How long a lane may stay silent before the dispatcher reminds it to report, and again after each further stretch of silence. A reminder the lane does not answer is never counted and never escalates the task. Only a lane that answers three reminders without reporting is escalated. Not how often a pass looks — the dispatcher polls at a fixed rate nobody sets. Zero is refused. |
| `auto_commit` | `true` | Commit a lane's uncommitted work as `wip(<task>): <step>` when its step ends. A task with work spoolway could not commit stops at `blocked` instead of being archived. |
| `priority` | `group` | Which ready task fills a free slot. `group` prefers a task whose group is already running. `any` weighs every ready task on steps left, group size and dependents. `reserve` ranks as `group` does, and also holds one slot on the cap of its next agent step for each group that has started. A group that has never run starts only while a slot is free beyond the held ones. See [What runs next](dispatcher.md#what-runs-next). |
| `lane_child_ceiling` | `1h` | How long a lane with a running child process is excused from the reminder loop. Past it the task is escalated. Zero is refused. |
| `visible_lanes` | `3` | How many of a task's most recent lanes stay open in its tab, or `all`. Each new agent step, and each shown command step, first closes the task's oldest finished lanes until the tab, with the new lane in it, holds this many, then opens where the spiral puts it. The oldest lane keeps the biggest area and the newest the smallest. A running lane and a pane held for you on `blocked` or `paused` are never closed, so a tab can go over its limit until they end. A limit of `1` opens the new pane first and closes the old one after, so the tab is never empty. `0` is refused. Set `visible_lanes = "all"` to keep every pane until the task is done. |
| `hide_commands` | `false` | Whether a command step runs detached with no pane, so it never takes a place in its task's tab. Its output still goes to the same log file. Off, a command opens a pane that stays open after the command exits, so a failed gate's output stays on screen. The pane counts toward `visible_lanes` and closes oldest first, like a finished agent lane. Set to `true` to run commands with no pane. A pane whose command is still running is never closed by the limit. A step's `hide:` key overrides this setting for that step. See [Background and headless](pipelines.md#background-and-headless). |
| `autofocus_panes` | `false` | Whether the dispatcher may bring a lane's pane to the front on its own. Off, a held pane is still kept open and the notification still fires, but your focus stays where it was. On, a pane comes forward in three cases: a task paused at a gate, a task waiting for you on `blocked` or `hook_failed`, and a lane that was stopped and given up on. Set to `true` to have panes come forward. |
| `lane_layout` | `panes` | Where a task's steps run in its workspace. `panes` puts every step in one tab as a labelled pane. `tabs` opens each agent step, and each shown command step, in a tab of its own, named after the step, with one unlabelled pane in it. The workspace keeps its `spoolway/<task>` label in both. `visible_lanes` limits tabs as it limits panes. A step that comes back reuses its own tab. A new tab opens in the background and never takes focus. |
| `tips` | `true` | Whether the dispatch tab ends on a tip row, with one tip at a time that changes every 30 seconds. Set to `false` to draw no tip row, so the table and the task panel keep its row. Other tabs never show a tip. An open `spoolway` screen reads this setting when it starts, so a change takes effect the next time you open it. |
| `add_dirs` | `[]` | Extra folders every `claude` and `codex` lane of the project is started with, one `--add-dir` each, after spoolway's own grants and in list order. An entry is absolute, `~`-relative or relative to the repo root, the forms `watch.dirs` takes. A folder that does not exist is left out without a notice, so the lane still starts. A `pi` lane gets none. Each kind keeps the access its own flag gives in an added folder. A path that only exists on your machine belongs in the overrides layer's `config.toml`, which takes the same key. |

A fresh `config.toml` holds every one of these keys with its value, and `spoolway sync` adds any that
an older file lacks and names each one it adds in its report. `all` is written as `visible_lanes = "all"`.

`keep_finished_lanes` is retired. See [Retired keys](#retired-keys).

Gates are not configured here. `gate:` is a step key in the pipeline.

## `[unattended]` — the overnight run

```toml
[unattended]
max_output_tokens = 0
max_cost_usd = 0.0
blocked_agent = "claude"
blocked_model = "claude-opus-5"
blocked_effort = ""
blocked_session = true
blocked_prompt = "unblocker"
```

These keys apply only when nobody is watching. See [Unattended runs](pipelines.md#unattended-runs).

| Key | Default | What it controls |
|---|---|---|
| `max_output_tokens` | `0` | Output tokens one unattended run may spend before the dispatcher stops starting lanes. `0` is no limit. Live lanes finish. |
| `max_cost_usd` | `0.0` | Dollars one unattended run may spend before the dispatcher stops starting lanes. `0.0` is no limit. Whichever limit is hit first stops the run. See [Cost accounting](cost.md). |
| `blocked_agent` | `claude` | The `[agents.*]` profile that runs the `blocked` step. A pipeline may override these five keys in its own `blocked` step. `spoolway init`, run again with no `--provider`, reads this key as the project's own provider; pointing it at a profile `init` did not create falls back to the menu's default, `claude`. |
| `blocked_model` | `claude-opus-5` | The model for the `blocked` step. Blank refuses `spoolway dispatch` and `spoolway dispatch reload`. `spoolway init` writes it blank, so set it before the first run. |
| `blocked_effort` | blank | The effort for the `blocked` step. |
| `blocked_session` | `true` | Whether the `blocked` lane carries its earlier session forward. |
| `blocked_prompt` | `unblocker` | The prompt the `blocked` lane runs. |

## `[housekeeping]` — everything spoolway does for its own upkeep

```toml
[housekeeping]
update_check = true
retention_days = 30
archive_retention_days = 0
```

| Key | Default | What it controls |
|---|---|---|
| `update_check` | `true` | Show a newer release in the dispatcher header when one is out. The header shows the published version in yellow. Only a binary that npm or Homebrew installed checks. It asks npm or `brew info`. The check reads a cached answer and refreshes it in the background once a day. `SPOOLWAY_SKIP_VERSION_CHECK=1` turns it off for one machine. |
| `retention_days` | `30` | Days before an entry in `scratch/`, `headless/`, `commands/`, `tracking/`, `cuts/` or `system-prompts/` is deleted. `0` keeps everything. An entry in `scratch/`, `headless/`, `commands/`, `tracking/` or `cuts/` of a task still in the queue is kept. Lane logs in `headless/logs/` are deleted one file at a time; the `logs/` folder itself is never deleted. It also deletes the copies of failed command logs in `~/.spoolway/logs/<project>/`, whatever task they belong to, and trims lines older than that from the problem log `~/.spoolway/logs/<project>.log` at the start of every command and once a day in a running dispatcher. A trim drops a timestamped line together with the lines under it that carry no timestamp. It does not touch `archive/`. |
| `archive_retention_days` | `0` | Days before a finished task's file in `archive/` is deleted, together with its line in `archive/index.jsonl`. `0` keeps every finished task. Each task takes about 25 KB. The sweep never deletes `index.jsonl`. It also keeps a finished task, whatever its age, while a task in `queue/` lists it in `depends_on` or holds its id. The sweep skips `archive/` while a file in `queue/` does not parse, and runs again once that file is fixed. A deleted task can no longer be named in `depends_on`, and drops out of what `spoolway eval` reads. The sweep also deletes each plan page a deleted task named, once no task in `pending/`, `queue/` or `archive/` names it. In home mode no task in any clone may name it. It keeps every plan page while a task file in `pending/` or in another clone does not read or parse. The sweep also deletes each folder directly under `plans/` that a deleted task's text links to by path, such as `<plans>/board-focus/options.png`, once no task left links to it. A remaining task keeps the folder when its text spells the folder's path, with or without a trailing `/`. In home mode a task in `pending/` or `queue/` of any other clone also keeps it. The sweep reads the remaining tasks only when a deleted task linked a folder. If any of them cannot be read, every folder stays. It deletes no other plan page and no other folder in `plans/`. |

Archiving a task removes its files under `tracking/`, `commands/`, `cuts/` and its session home at
once. Moving a task back to the pending directory stops its running hooks and removes its files
under `tracking/`, so the next queue fires each hook again. `queue add` cannot name a `depends_on` that was swept out of `archive/`, which happens
only when `archive_retention_days` is set.

## `[watch]` — directories whose own sessions count as this project's spend

```toml
[watch]
# Directories whose own sessions are counted beside the lanes. The project
# root is always watched; these are extra. Absolute, or ~-relative.
dirs = ["~/notes"]
```

| Key | Default | Meaning |
|---|---|---|
| `dirs` | `[]` | Directories, beside the project root, whose own agent sessions count as this project's spend. Absolute, or `~`-relative. |

The ledger holds one line per settled lane, plus one line per command step run. A person also runs agent sessions by hand, and this
project pays for those too. This list names the directories those sessions run in. See
[Directory spend](cost.md#directory-spend).

Each entry is absolute, `~`-relative, or relative to the repo root. The project root is always
watched and never has to be named. An entry naming nothing that exists, or naming a file, is
dropped, and the rest of the config still loads.

Set the list with `spoolway config set watch.dirs ~/notes,docs`, comma-separated, the same as
every other list-valued key. `spoolway sync` keeps whatever a project has put there.

## `[issue_tracking]` — a hook fired on task events

```toml
[issue_tracking]
hook = ""
project_key = ""
key_in_names = true
ask_to_deactivate = true
```

One script in `.spoolway/hooks/` (a home-mode workspace's own `config/hooks/`) connects
spoolway to an issue tracker. No pipeline file names a tracker.

| Key | Default | What it controls |
|---|---|---|
| `hook` | blank | A bare file name inside `.spoolway/hooks/` (a home-mode workspace's own `config/hooks/`), such as `github.sh`. Blank runs no hook. A path is refused. |
| `project_key` | blank | Handed to the script as `SPOOLWAY_PROJECT_KEY`, unparsed. `owner/repo` on GitHub, a project key on Jira. |
| `key_in_names` | `true` | Prefix the `group:`, the branch (`task/<slug>-<id>`) and the worktree directory with the slug the `open` hook returns. A group already carrying the slug gains it exactly once. A group whose every task in the batch sets `tracking: off` gets no prefix. With no hook configured, or a blank `hook`, there is no slug to prefix with, so this changes nothing either way. |
| `ask_to_deactivate` | `true` | Ask on the queue screen which groups to leave untracked before any ticket opens. `false` skips the question on the pending screen and the routines tab, and `enter` opens every group's tickets with no question. `tracking: off` and `queue add --no-tracking` still leave a group untracked. See the checklist below. |

A project whose `config.toml` already spells out `key_in_names = false` keeps that value; the
new default only applies where the key is absent. Delete the line, or set it to `true`, to pick
up the default.

The script is called once per task per event. A non-zero exit on `queued`, `started` or `done`
moves the task to `hook_failed`. The reason is the first non-blank line of the hook's own output, or
`no output, exit <code>` when it printed nothing. The task file gains a
`## Hook error` section holding the run's last 15 log lines under `Last output:`, appended on
each failure. `spoolway resume` forgets that run, so the hook fires again. A non-zero exit on
`blocked` or `paused` only records the failure, since both stages are already stopped for a
person.

A `queued`, `started` or `done` hook that is still running after 10 minutes is stopped and the
task moves to `hook_failed`. The reason reads:

```
the hook ran longer than 10m and was stopped
```

While such a hook runs, the task's row names it and how long it has run. The NEXT column reads:

```
`started` hook running 2m (stopped at 10m)
```

A `blocked` or `paused` hook that is still running after 10 minutes is stopped and recorded as
exit code 124. It is not fired again, and the dispatcher prints a line for it once:

```
issue tracker: the issue for t5 was not updated when it was paused (the hook ran longer than 10m and was stopped). the task is fine.
```

Every task a hook moves to `hook_failed` adds a line to the dispatcher's problems, whether the
hook exited non-zero or ran past its limit. It uses the same sentence as the `doctor` row below:

```
issue tracker: t5 stopped because its issue could not be marked as done (error connecting to api.github.com). fix that, then run `spoolway resume t5`. log: ~/.spoolway/project/tracking/t5 · done.log
```

A hook the dispatcher cannot start adds this line, and the task is not stopped:

```
issue tracker: the hook for t5 could not start (<the error>).
```

The board shows such a task as `● hook failed`, with `[r] rerun hook  [k] skip hook` in NEXT. No hook event
fires for the `hook_failed` stage, so a failing hook is never asked to report its own failure.
`spoolway resume <task> --skip-hook`, or `k` on the board, carries the task on without running the hook again. See
[Skipping a hook](cli-reference.md#skipping-a-hook) and the board's [Skip panel](dispatcher.md#skip-panel).

A hook run killed without an exit code, by a reboot or `wsl --shutdown` for example, is fired
again on the next pass. The pass report says so:

```
issue tracker: marking the issue for t5 as done was interrupted. trying again (1 of 3).
```

If three runs in a row are killed this way, the
hook is not fired again. For the `queued`, `started` and `done` events the task then moves to `hook_failed`
with the reason `the hook was interrupted 3 times in a row`. `spoolway resume` clears
that count along with the run. A re-fired hook can repeat whatever the killed run already did,
such as opening a ticket.

| Event | When it fires | Waits for the script | Time limit | A non-zero exit |
|---|---|---|---|---|
| `fetch` | `spoolway issue show <ref>` reads one issue | Yes | 60 s | Refuses the command |
| `open` | `spoolway queue add` opens a ticket per task | Yes | 60 s | Refuses the whole batch |
| `queued` | A task arrives in the queue | No | 10 min | Moves the task to `hook_failed` |
| `started` | A queued task is ready and about to leave `queued` for its entry step | No | 10 min | Moves the task to `hook_failed` |
| `blocked` | A task comes to rest on `blocked` | No | 10 min | Records the failure |
| `paused` | A task arrives on the persisted `paused` stage | No | 10 min | Records the failure |
| `done` | A task finishes | No | 10 min | Moves the task to `hook_failed` |

The time limits are fixed. No key changes them. A hook that is still running at its limit is
stopped together with every process it started.

A task queued with `tracking: off` fires none of `queued`, `started`, `blocked`, `paused` or
`done`, and is never held waiting on one of them. See [`tracking`](tasks.md#the-frontmatter-is-spoolways).

```mermaid
flowchart LR
  A[dispatcher pass] -->|task reaches queued, started, blocked, paused or done| B[.spoolway/hooks/hook]
  B --> C[log in ~/.spoolway/project/tracking/]
  C -->|non-zero exit| D{queued, started or done?}
  D -->|yes| E[task moves to hook_failed]
  D -->|no| F[failure recorded]
  E --> G[named by doctor and the before-dispatching popup]
  F --> G
```

Every hook run on `queued`, `started`, `blocked`, `paused` or `done` gets `SPOOLWAY_EVENT`,
`SPOOLWAY_PROJECT_KEY`, `SPOOLWAY_TASK`, `SPOOLWAY_FROM`, `SPOOLWAY_SOURCE`, `SPOOLWAY_GROUP`,
`SPOOLWAY_BRANCH`, `SPOOLWAY_TITLE`, `SPOOLWAY_TASK_FILE`, `SPOOLWAY_GROUP_SIZE`,
`SPOOLWAY_LABELS` (its `labels:`, comma-joined, empty when it has none), `SPOOLWAY_EPIC` and
`SPOOLWAY_TICKET`. The `done` event of a group's last open task also gets
`SPOOLWAY_GROUP_LAST=1`. Output goes to a log under `~/.spoolway/<project>/tracking/`.

Each failed hook run of a task is named once by `spoolway doctor` and by the "before dispatching"
popup, under `problems`. The row says what did not happen to the issue, quotes the first non-blank
line of the hook's own log as the reason, says whether the task is fine or how to restart it, and
gives the log path. A hook that printed nothing is quoted as `no output, exit <code>`.

A failed `queued`, `started` or `done` hook stops the task on `hook_failed`:

```
issue tracker: compact-ctx-launch stopped because its issue could not be marked as started (error connecting to api.github.com). fix that, then run `spoolway resume compact-ctx-launch`. log: ~/.spoolway/project/tracking/compact-ctx-launch · started.log
```

`spoolway resume <task>` or `spoolway resume <task> --skip-hook` clears that row.

A failed `blocked`, `paused` or `open` hook does not stop the task:

```
issue tracker: the issue for compact-ctx-launch was not updated when it became blocked (error connecting to api.github.com). the task is fine. log: ~/.spoolway/project/tracking/compact-ctx-launch · blocked.log
```

The `paused` row reads "was not updated when it was paused" and the `open` row reads "could not be
opened". These rows clear once the task is archived. `spoolway issue show` runs produce no row.

`spoolway doctor` reports a `hook` with a blank `project_key`, a `hook` that is not a bare
file name, a script with no `fetch` branch, `key_in_names` on with a script that never writes
`slug=`, and a tool named in a `# spoolway-requires:` line whose installed version is below
the line's floor.

It also fails a script that cannot start. Each failure names the fix.

| Script | Run time result | Fix |
|---|---|---|
| First line ends in a carriage return (Windows line endings) | Exit 127 | `sed -i 's/\r$//' <path>` |
| No executable bit, such as mode 644 | Exit 126 | `chmod +x <path>` |

Either failure makes every `queue add` fail and pauses each task on its next lifecycle event.
The mode check runs on Unix only. spoolway never rewrites the script.

### `open` — a fifth event, run by `queue add` itself

`spoolway queue add` calls the hook with `SPOOLWAY_EVENT=open` once per task that has no
`ticket:` yet and does not set `tracking: off`, in dependency order, before it writes anything.
The script also gets `SPOOLWAY_DEPENDS_TICKETS` (the ticket ids of the task's `depends_on`),
`SPOOLWAY_GROUP_SIZE` (the number of tasks in the group that have or get a ticket) and
`SPOOLWAY_GROUP_DESCRIPTION` (the group's `group_description:`, blank if no task set one).
`SPOOLWAY_TASK_FILE` is the task's own path while this hook runs, blank when the task
has no file of its own, such as a `queue add --from -` stream entry. The hook builds the
whole issue body itself, from `SPOOLWAY_GROUP_DESCRIPTION` and the task file's own
`## Context` and `## Acceptance criteria` sections; spoolway renders nothing into it.

An `open` hook that is still running after 60 seconds is stopped, together with every process
it started. The whole `queue add` fails and nothing is queued.

A job firing runs the hook in the background. The dispatcher's pass goes on at once, asks for the
answer again on each pass, and queues the routine's tasks when the hook has answered. A hook
that is still running after 60 seconds is stopped, and that minute's firing fails. See
[A firing waiting on its `open` hook](jobs.md#a-firing-waiting-on-its-open-hook).

A hook that is still running is never started a second time for the same task. When a
`queue add` is stopped while its hook runs, the hook keeps running. The next `queue add` of the
same task, or the next job firing, picks up that run and uses its answer. A hook left behind
that nothing asks about is stopped by the dispatcher after 60 seconds, with this problem line:

```
! the open hook for `hx2` was still running after 1m and was stopped — nothing was queued for it. run `spoolway queue add` again, or let the job that fired it run again, to open it.
```

The submission is refused, naming the group, when no task in a group sets
`group_description:`. A group whose tasks in the submission all set `tracking: off` and name
no `ticket:` needs none. A group named by `queue add --no-tracking` needs none either. A
failed login does not waive it. The gate shows the failed login once the description is there.

On the queue screen, `enter` asks before any of this runs, with a checklist headed
`deactivate issue tracking for selected groups:`. It lists every group in the batch that has a
task with no `ticket:`, with how many of its tasks the batch queues. Nothing starts ticked.

| Key | What it does |
| --- | --- |
| `space` | Ticks or clears the group under the cursor. |
| `a` | Ticks every group, or clears every tick when all are ticked. |
| `enter` | Queues the batch. Every task of a ticked group gets `tracking: off` and never reaches the hook. Every other group's tickets are created. |
| `esc` | Goes back with nothing queued. |

Ticks are not remembered, so the next `enter` asks again with nothing ticked. A ticked group's
names get no `key_in_names` prefix. `spoolway queue add --no-tracking <group>` gives the same
answer from the command line. Queueing a routine asks the same question. A trial never
asks and opens no ticket. See [`spoolway queue`](cli-reference.md#spoolway-queue) and
[`tracking`](tasks.md#the-frontmatter-is-spoolways).

With `ask_to_deactivate = false`, the question is skipped on both the pending screen and the
routines tab. `enter` then opens every group's tickets with no question, so the screen cannot
keep a group off the tracker. Set `tracking: off` on its tasks, or queue it with
`spoolway queue add --no-tracking <group>`, to leave it untracked.

The script answers by writing lines to the file named in `SPOOLWAY_OUT`:

| Line | Stored as | Notes |
|---|---|---|
| `epic=` | `epic:` | One epic per group. The first task's answer wins. |
| `ticket=` | `ticket:` | One ticket per task. |
| `slug=` | prefix on names | Used only with `key_in_names`. Lowercase letters, digits and hyphens, at most 64 characters. A longer slug is ignored with a note, and the task is queued without it. |
| `url=` | `url:` | Must be an absolute `http` or `https` URL. |

A non-zero exit refuses the whole batch. Ids already returned are written back into the
pending tasks first, so running the command again resumes. A task read from outside the pending
directory, or from `-`, gets nothing written back. The failure message lists it, and you close
its ticket by hand.

### `fetch` — a sixth event, run by `spoolway issue show`

`spoolway issue show <ref>` calls the hook with `SPOOLWAY_EVENT=fetch`, `SPOOLWAY_REF` (the
reference as typed) and `SPOOLWAY_PROJECT_KEY`. The script writes one JSON object to
`SPOOLWAY_OUT` with `ref`, `url`, `title`, `state`, `labels`, `body` and `comments`. The
command prints it. With no hook configured, or a script with no `fetch` branch, the command
refuses. A `fetch` hook that is still running after 60 seconds is stopped and the command fails.

### `started` — a seventh event, fired by the dispatcher itself

`queued` fires on a task's first pass through the queue, even while it still waits on a
dependency. `started` fires once, the moment a task actually leaves `queued` for its entry
step. It carries the same variables `queued`, `blocked`, `paused` and `done` do. The task
launches only once this hook exits clean. A non-zero exit moves the task to `hook_failed`, exactly as a
failing `queued` hook does. `spoolway resume` runs the hook again. A trial arm never fires
`started`, the same as `queued` and `done`.

### The shipped hook scripts

`spoolway init` writes sample `github.sh` and `jira.sh` files into `.spoolway/hooks/` (a
home-mode workspace's own `config/hooks/`), but only when a tracker is chosen; answering `none`
leaves that folder unwritten. They are project-owned starting points, not required
integrations: edit either script, replace it with any executable that follows `spoolway hook
contract`, or leave `hook` blank. `spoolway sync` never changes them. Switch trackers with
`spoolway config set issue_tracking.hook <file>`.

A hook script names the tools it needs with a `# spoolway-requires: <tool> >= <version>`
comment line, one per tool. `spoolway doctor` reads these lines and checks each named tool's
`--version` output against the floor. Only `<tool> >= <version>` is understood; any other
shape in the line is reported as unreadable rather than interpreted.

A hook script names the command that proves its tracker login works with a `# spoolway-login:
<command>` comment line, such as `# spoolway-login: acli jira auth status`. `spoolway doctor`
splits the line on whitespace and runs it itself, with no shell, giving it 15 seconds. It never
runs the hook. Both shipped scripts declare one: `acli jira auth status` for `jira.sh` and `gh
auth status` for `github.sh`.

| Situation | What `spoolway doctor` shows |
|---|---|
| The command exits 0 | A passing `<hook> login` row |
| The command exits non-zero or times out | A failing row with the command, the first line of its stderr and how to log in again |
| The command's tool is below the floor the hook declares for it | No login row |
| The command's tool is not on PATH | A note naming the tool, unless another row already reports it |
| The hook declares `# spoolway-requires:` tools but no login line | A note showing the line to add |
Every submit route — the queue screen's `enter`, `spoolway queue add --from` and a job the
dispatcher fires — checks the same lines before it opens any ticket. A tool below its floor,
or missing from PATH, gates the submission. So does a `# spoolway-login:` command that exits
non-zero, takes longer than 15 seconds or cannot be started. The gate shows it as two rows in the same columns as
the tool rows, the hook with `login` and the command, then the command's program with `failed`
and the first line of its stderr. The command is not run when its program is already unmet, and
not for a batch where every task sets `tracking: off`. The answer and `esc` are the same as for a
tool. On a screen it shows what is unmet as a popup: `enter` queues with `tracking: off` written
onto every task, `esc` backs out. `spoolway queue add --from` at a terminal prints the notice and
asks for the same two keys. Anywhere else it prints the same notice and proceeds the same way.
A job the dispatcher fires never asks, even when the dispatcher runs in a terminal. It prints the
notice once for that minute and queues its tasks with `tracking: off`. See
[`spoolway queue`](cli-reference.md#spoolway-queue).

Both shipped scripts run under `bash`, with `set -eE` and an ERR trap. A command that fails
outside an `if`, an `&&`/`||` list, or one marked `|| true` stops the script and writes a trace
to the run's own log: the command, its line, the case arm it ran in, and the functions that
called it. That log is what a failed hook's `## Hook error` reads its tail from.

| Script | Needs | What it does |
|---|---|---|
| `github.sh` | `bash` >= 3.2, `gh` >= 2.97.0, logged in | Reads an issue on `fetch`. Creates the epic and ticket on `open`, nests them under the issue in `SPOOLWAY_SOURCE`, and returns `slug=gh-<number>` and `url=`. The epic is titled with the group's name; its body is `group_description:` as one flat paragraph. The ticket is titled with `SPOOLWAY_TITLE` minus a leading commit prefix (a lowercase word, an optional `(scope)` and an optional `!`, such as `fix(hooks)!: `); a title with no such prefix is unchanged. The ticket's body is the task's own `## Context` and `## Acceptance criteria` sections, never `## Intend`. A section the task does not have is left out, heading and all. Before either issue, it creates whichever of `SPOOLWAY_LABELS` `gh label list` does not already show, matched case-insensitively, then puts every one of them on both the epic and the ticket, beside `spoolway:group` and `spoolway:task`; a task queued later onto an already-open epic adds its own labels there too. Labels the ticket `spoolway:in-progress` on `started`. Comments with the task file on `blocked` and `paused`. On `done` it swaps the `spoolway:in-progress` label for `spoolway:review` and comments "Ready for review in `<PR URL>`" on the ticket. It posts nothing on the pull request and closes nothing itself. The one exception is a branch with no pull request, such as a release's: `gh pr view` then answers "no pull requests found", and the hook removes `spoolway:in-progress`, comments "Done. No pull request on `<branch>`." and closes the ticket as completed. When that task is its group's last and no ticket under the group issue is still open, it closes the group issue as completed too. Any other lookup failure, such as `gh` not being logged in, still fails the hook and closes nothing. |
| `jira.sh` | `bash` >= 3.2, `acli` >= 1.3.39, `gh` >= 2.97.0 and `jq` >= 1.6 | Reads an issue on `fetch`. On `open` creates one Story per group, a group of one included, and one Sub-task per task under it; links a Sub-task `Blocks` the task named in its own `depends_on`, and links the Story `Relates` to a `…/browse/<key>` source. The Story is titled with the group's name; its body is `group_description:` as one flat paragraph. The Sub-task is titled with `SPOOLWAY_TITLE` minus the same leading commit prefix `github.sh` strips. Its body is the task's own `## Context` and `## Acceptance criteria` sections, never `## Intend`; a section the task does not have is left out, heading and all. Both bodies are converted from Markdown to Atlassian Document Format by a `jq` filter built into the script, and checked with `jq empty`, before `acli` sends them, so headings, lists, code, bold text and links show as rich text on Jira Cloud instead of one plain paragraph. Returns the lowercased Story key as the slug. Comments the task's own `## Status Log` and `## Handoff`, as ADF, on `blocked` and `paused`, the same content `github.sh` posts; a missing section is skipped. A Sub-task moves to Draft at `open`, In Progress at `started`, and Review at `done`, and carries the task's own labels. On `done` it also comments "Ready for review in `<owner>/<repo>#<n>`" on the Sub-task, the pull request's own URL behind that link, and fails naming the branch when `gh pr view` fails for any reason except finding no pull request. When the branch has no pull request, `status_done` (default `Done`) is set instead: the Sub-task gets the comment "Done. No pull request on `<branch>`." and moves to `status_done`, and on the group's last task the Story moves there too once no Sub-task under it is outside `status_done`. The Story leaves Draft at the first `started` in its group and moves to Review once the group's last task reaches `done`; its own labels are the union of every task's. Nothing in the shipped script ever sets Resolved. Check the link type and the four status names (`status_draft`, `status_progress`, `status_review`, `status_done`) named in the script's header against your site. |

### How the sample GitHub workflow works

At a high level, the sample connects four things: a source issue, a group issue, one child
issue per task, and the pull request that delivers each task. The `open` event creates the
group and task issues. Later events add progress comments. The `done` event swaps the
`spoolway:in-progress` label for `spoolway:review` and comments the pull request's URL on the
task issue. Closing the issue waits for the pull request to merge.

The shipped hook does not close an issue that has a pull request. Nobody has necessarily
merged or reviewed anything at `done`, so closing there would mark work as delivered before it
was. The one exception is a branch with no pull request, such as a release's, whose pull
request lives on another branch and merged before `done`. Nothing is left to review, so the
hook closes the ticket as completed, and the group issue too when nothing under it is still
open. A custom hook can give `done` any behavior that suits its pipeline.

spoolway's own repository keeps a closing workflow at `.github/workflows/spoolway-issues.yml`.
Neither `init` nor `sync` writes or checks it in a project. It triggers on `pull_request:
closed` and runs only when `github.event.pull_request.merged` is true, in a single
`spoolway-issues` concurrency group. GitHub keeps at most one pending run per group and
replaces an older pending run with a newer one, so some runs may never execute. That is
harmless only because every run sweeps every open group, not the group its own branch names:
the run that survives sees all merged work, however many groups one push touched.

Each run lists every open issue labelled `spoolway:group`, whatever branch triggered it, so a
merged branch with no `task/gh-<n>-` prefix still runs the full sweep. For every open child
(sub-issue) of each group issue, the workflow reads the most recent trusted comment — one whose
author association is OWNER, MEMBER or COLLABORATOR — matching "Ready for review in `<PR URL>`",
the comment `github.sh` posts on `done`. A child with no such comment, or whose named pull
request has not merged, is left open. A merged child is commented "**spoolway:** merged in
#`<n>`." and closed, and its `spoolway:in-progress` and `spoolway:review` labels are removed.
A group whose sweep fails does not stop the others, and the run is marked failed afterwards.

```mermaid
flowchart LR
  PR[pull request] -->|merges| Workflow[spoolway-issues.yml: pull_request closed, merged]
  Workflow -->|sweeps every open group, each child's own comment| Closed[merged children closed]
  Closed -->|every child in the group closed| Epic[group epic closed]
```

Once every child of a group has closed, the workflow closes the group issue too, commented
with the number of a merged pull request belonging to one of that group's own children.

The shipped Jira hook has no pull request lifecycle to wait on. `jira.sh` moves a Sub-task to
Review on `done`, and moves its Story to Review too once the group's last task reaches `done`.
A branch with no pull request goes to `status_done` instead. See [Closing tickets on merge](#closing-tickets-on-merge).

### Closing tickets on merge

Neither shipped hook closes a ticket that has a pull request on `done`. `github.sh` leaves an
issue labelled `spoolway:review`, with the pull request's URL commented on it. It closes a
ticket only when the branch has no pull request, as described above. `jira.sh` leaves a Sub-task,
and its Story on the group's last task, in Review, with the same comment on the Sub-task. It moves
a Sub-task to `status_done` only when the branch has no pull request. Spoolway's own part ends
there.

Every tracker names its own closing status. Setting it is left to the user's own merge
automation, not a shipped hook. Three ordinary ways to wire it:

- The tracker's own GitHub app, with an automation rule keyed on the pull request title.
- A pull request workflow the project already runs, reading the pull request link off the
  ticket's own "Ready for review" comment.
- A `spoolway jobs` routine polled on a schedule. See [Jobs](jobs.md).

A custom hook should keep the same split: move a ticket toward review on `done`, and leave the
close for whatever watches the merge.

spoolway's own repository wires the GitHub side this way, through
`.github/workflows/spoolway-issues.yml` above. It wires the Jira side with
`.github/scripts/close-jira.sh`, run by hand after a merge:
`.github/scripts/close-jira.sh <pull request number>`. This project holds no Jira API token,
so the script only ever runs against a local `acli` login, never from a GitHub Actions runner.

The pull request's own head branch names the Story the same way `jira.sh` reads it:
`task/kan-40-…` is Story KAN-40. A branch with no such prefix names no Story, and the run
stops. For every Sub-task of that Story not already in its done status — `Resolved` in this
project, named once at the script's head, since this Jira site has no status named `Done` —
the script reads the most recent "Ready for review in `<owner>/<repo>#<n>`" comment on it and
asks `gh` whether that pull request merged. A Sub-task with no such comment is left open. A
merged Sub-task is assigned to its reporter, commented "Merged `<PR URL>`", with the full URL
as the link text, and moved to the done status. Once no Sub-task is left open, the Story gets
the same three steps, commented with the triggering pull request's URL. Running the script
again changes nothing already done.

Both scripts sweep the whole group on any merge in it, the same way: a stack merge fires one
`pull_request closed` event per pull request at nearly the same time, so whichever run goes
last still finds every sibling merged and closes the group once. Neither ships in the binary
or in `spoolway init`; they belong to this repository only.

## `[shared]` — publish the ledger for a team

```toml
[shared]
dir = "/mnt/team/spoolway"
publish_every = "1h"
```

| Key | Default | Meaning |
|---|---|---|
| `dir` | blank | The shared folder for the CSV and the finished task files, absolute or `~`-relative. Blank means nothing is published. |
| `publish_every` | `1h` | How often a running dispatcher publishes the CSV and the task files. It takes `30m`, `36h` or `1d`. Less than `1m` is read as `1m`. |
| `person` | blank | Whose rows these are. Blank reads `git config user.name`. |
| `enabled` | `true` | `false` stops this host publishing, whatever `dir` says. |
| `retention_days` | `180` | Days a line stays in this host's shared `problems.log`. A publish drops older lines and never copies an older local line back. `0` keeps every line, and doctor warns. |

Sharing is on only when `dir` is set and `enabled` is not `false`. Every host running spoolway then
writes its own ledger as one CSV file into `dir`. A team reads everyone's spend, pass rate and time
in a spreadsheet, with no spoolway installed. Beside the CSV, each publish also copies the
project's finished task files as written, with the lane text and absolute paths they hold, into
`<repo>/tasks/`. It copies the project's problem log as written to `<repo>/problems.log` beside
them. That copy keeps a line the local trim drops, until it is older than `retention_days`. There is no key for
either: wherever sharing is on, the copy happens, and the first publish after an upgrade copies the
whole archive. See [Published as CSV](cost.md#published-as-csv).

Put `dir` and `publish_every` in the tracked config, so the whole repo shares once. Each person's
[overrides layer](#the-overrides-layer) then holds only what is theirs. The folder sits at a
different path on each host, so a person sets their own `dir`. They can set `person` too, and
`enabled = false` to opt out:

```toml
# ~/.spoolway/<project>/overrides/config.toml
[shared]
person = "alice"
dir = "~/Sync/team-spoolway"
# enabled = false
```

A team can share the folder as a git repository. Each person clones it and sets `dir` to the
clone. spoolway never clones it. When `dir` is the top level of a git clone, a publish also
commits this host's CSV and `<repo>/` folder, pulls with rebase and pushes the current branch to
`origin`. A `dir` that is only a folder inside some other checkout is written to and nothing more,
so a home directory kept in git is never pushed.

Only the CSV and the `<repo>/` folder are staged and committed, so other files changed in the clone
are never committed. They are staged even when the clone's `.gitignore` names `*.md`. A change the person had staged is
left unstaged after a publish, with its content kept.
A change that conflicts with a commit pulled in stays in git's stash. The publish stops before
pushing, and the error names the file and the commands that bring the change back.

A push that fails is pulled and pushed once more. A second failure makes `spoolway publish` exit
with an error that holds git's message. A pull that stops on a conflict is aborted and the error
says so. A clone with no `origin`, or one on a detached HEAD, also makes the command exit with an
error that says what to run. Each git call is stopped after 60 seconds and never asks for a
password. Any `user:password@` in the remote's URL is dropped from what is printed.

A running dispatcher publishes on a timer. It publishes once when it starts, then once every
`publish_every`, and never when sharing is off. It also publishes once more as it stops, when the
ledger or the finished tasks changed since the last publish started. A publish that fails is not
tried again until the next interval, except by that last publish on a stop. Each publish, from the
timer, from `spoolway publish` or from `[p]` on the eval tab, updates a small record in the project
home, `shared-publish.json`. It holds the time of the last good publish, and the time, cause and
fix of the last failure. A good publish clears the failure. `spoolway doctor` prints a
note while the last publish failed, with the cause, the last good publish and what to do. A record
that cannot be read is named in a note too, and the next publish replaces it. Doctor also prints a
note for a project with no `origin` while sharing is on, because that project cannot be named and
so is not published. The eval tab shows the same failure on two lines between its table and its key line. See
[Publishing from the tab](eval.md#publishing-from-the-tab).

A value that cannot be read, such as `publish_every = "soon"` or `enabled = "maybe"`, is refused
like any other key. So is a relative `dir`, because one tracked line would then name a different
folder in every checkout. `spoolway config set` and `config override --set` refuse it, and so does
`spoolway publish` when a relative one was written by hand.

## `[agents.*]` — who runs a step

```toml
[agents.pi]
kind = "pi"
session_reuse_ctx = 20
session_blocked_ctx = 40

[agents.claude]
kind = "claude"
session_reuse_ctx = 20
session_blocked_ctx = 40
permission_mode = "auto"
```

A profile says which agent binary runs and under what limits. Three ship: `pi`, `codex` and
`claude`. `spoolway init` keeps only the one you chose. See [Agents and models](agents.md).

| Key | Default | What it controls |
|---|---|---|
| `kind` | one per profile | Which agent binary runs: `pi`, `codex` or `claude`. The command line per kind is fixed in the binary. A kind spoolway has no row for, such as the typo `Claude`, keeps its profile as written. `sync` and `config set` leave it alone. `spoolway doctor` and `spoolway pipeline check` fail it until the kind is corrected. `spoolway config set agents.<profile>.kind` switches a profile between `pi`, `codex` and `claude` in one call. It sets `permission_mode` to the new kind's default when the old mode does not fit. |
| `concurrency` | unset | Most lanes of this profile at once. Absent means no cap. `config set` writes it; setting it to `0` removes it. |
| `session_reuse_ctx` | `20` | Percentage of the model's `context_window` (`1..=100`) above which a `session: true` step starts fresh instead of reusing its session. `0` never refuses on size. See [sessions](dispatcher.md#a-step-that-carries-its-own-session). |
| `session_blocked_ctx` | `40` | Percentage of the model's `context_window` (`1..=100`) above which a running lane is stopped and its task escalated to `blocked`. Checked at turn ends. `0` is off. Must be above `session_reuse_ctx` when both are set. |
| `permission_mode` | the kind's first mode | The permission mode the lane starts with. `claude` ships `auto`, `codex` ships `never`. `pi` has no mode and no key. Blank is refused. |

`spoolway doctor` warns when `session_blocked_ctx` is set but the profile's steps run a model
with no `context_window`.

## `[models."<glob>"]` — what a model costs, and how big its window is

```toml
[models."claude-opus-5"]
context_window = 1000000
input = 5.0
output = 25.0
cache_read = 0.5
cache_write_5m = 6.25
cache_write_1h = 10.0
prompt_cache_ttl = "1h"

[models."Qwen3.6-35B-A3B"]
context_window = 100096
slots = 3
local = true
```

Each row is keyed by a glob over the model name. Every row that matches a model applies, merged
value by value: each value comes from the most literal row that sets it. A `claude-*` row that
sets only `prompt_cache_ttl` therefore leaves a `*haiku*` row's `compact_ctx`, `slots` and
`context_window` in force.

A tier merges the same way when it names the same threshold as the tier below it, whether that
tier comes from a less literal row or from the price table. Setting one tier rate leaves the other
four at the values from below.

`spoolway models` prints a `rows:` line under a model that two or more rows supply values for. It
lists the rows least literal first, each with the values it supplies:

```
  rows: *haiku* (window, slots, compact_ctx) · claude-* (prompt_cache_ttl)
```

`spoolway models --json` carries the same list in a `rows` array on that model. Each entry has a
`row` and the `sets` it supplies.

A bare name also matches `vendor/name`, but only when no row matches the full name. Once one does,
bare-name rows are not merged in.

Leave a field out and it keeps the value from the built-in or
refreshed price table, when that table has an entry for the model. Only a model with no
entry, such as a local model, reads a field you leave out as zero. One exception: a row that sets
`cache_write_5m` and leaves `cache_write_1h` out prices hourly cache writes at its own
five-minute rate, not at the table's hourly rate. The built-in price table covers known models,
so a row only corrects a price or describes a local model. A row that sets only
`prompt_cache_ttl` prices nothing. An unpriced model is reported as unpriced, not counted as
free. See [Cost accounting](cost.md).

`spoolway init` and `spoolway sync` write a commented-out example for each hosted agent profile.
A `claude` profile brings `# [models."claude-*"]` and a `codex` profile brings
`# [models."gpt-*"]`, each above a commented `prompt_cache_ttl = "1h"`. The comment sits above the
first `[models."<glob>"]` row, or at the end of the file when there is none. It shows that the
cache lifetime is yours to choose. A `pi` profile brings none. A glob that already has a row
brings no example. A row that holds nothing but
`prompt_cache_ttl = ""` is dropped whenever the config loads, so it takes no part in model
matching, and `spoolway sync` writes the comment in its place. A glob that no hosted profile
brings gets no comment, and `sync` names the dropped row. A row that holds any other setting is
left as it is.

| Key | Default | What it controls |
|---|---|---|
| `context_window` | table entry, else `0` | Tokens one session gets. `session_reuse_ctx` and `session_blocked_ctx` take their percentage of this. For a local model use the server's per-slot window, such as llama.cpp's `--ctx-size` divided by `--parallel`. |
| `input` | table entry, else `0` | USD per million input tokens. |
| `output` | table entry, else `0` | USD per million output tokens. |
| `cache_read` | table entry, else `0` | USD per million cached input tokens read. |
| `cache_write_5m` | table entry, else `0` | USD per million tokens written to a five-minute cache. |
| `cache_write_1h` | table entry, else `0` | USD per million tokens written to a one-hour cache. If the row sets `cache_write_5m` and leaves this out, hourly writes are charged at the row's `cache_write_5m`. |
| `prompt_cache_ttl` | none | How long a session's prompt cache is trusted to stay warm. A carried session older than this opens fresh. Unset, or `""`, means no limit, and `"0"` says so outright. `init` and `sync` write a commented example for `claude-*` and `gpt-*`. The old names `session_reuse_idle` and `cache_ttl` still parse. See [cache warmth](agents.md#cache-warmth-is-a-models-fact). |
| `slots` | `0` | Most lanes running at once on all the model names this row matches, across every profile. `0` falls back to the profile's `concurrency`. Different from a step's `slot:` key. |
| `local` | `false` | The model runs on your own hardware. `spoolway doctor` reads it: setting it on a model that carries `slots` silences doctor's note that the model should probably say so. |
| `compact_ctx` | unset | Percentage of the agent's own window at which its auto-compaction fires, from `1` to `100`. Unset keeps the agent's default. Must be below `session_blocked_ctx` on every step that pairs them, unless that is `0`. `spoolway doctor` refuses a step that breaks this, a `pi` step, and a codex step on a row with no `context_window`; see [Compaction threshold](agents.md#compaction-threshold). Claude and codex only. Claude takes the percentage as written, against its own window. Codex takes that percentage of this row's `context_window`, rounded down, so it needs the window set. Claude only ever compacts earlier, so a value above its default of about 95 changes nothing. A value over `100` written by hand is a wrong value, as in [Wrong values written by hand](#wrong-values-written-by-hand). |

A row can also carry one higher tier: the rates a request pays once its prompt passes a
threshold. The tier is a sub-table named `above_<N>k_tokens` with the five rate keys above.
A row that sets its own base prices keeps the price table's tier for the model. A row that
wants other tier rates writes its own `above_<N>k_tokens` table.

```toml
[models."claude-haiku-5-5".above_100k_tokens]
input = 0.50
output = 2.50
cache_read = 0.05
cache_write_5m = 0.625
cache_write_1h = 1.00
```

A sub-table with any other name loads with a note and is left out, as described in [Unknown
keys](#unknown-keys). A second tier on the same model is refused when the config loads. Set a
tier rate with `spoolway config set models.'<glob>'.above_100k_tokens.input <usd>`. See
[Pricing](cost.md#pricing).

The window here is what spoolway believes, not what the server reports. Keep it in step with
the server yourself.

`spoolway doctor` notes a row with `slots` but no `local`, a row no pipeline step uses, and a
row that still names `cache_ttl` or `session_reuse_idle`. It does not note an unused row that
sets only `prompt_cache_ttl`.

`spoolway doctor` also notes each row that leaves a hosted model without a `prompt_cache_ttl`:

```
  note  models.'claude-*'.prompt_cache_ttl is not set; set it to your provider's cache TTL (highly recommended)
```

The note appears once per row, however many models the row matches. A hosted model that no row
covers is named by its hosted glob, `claude-*` or `gpt-*`. Any other model with no row is named by
its own name. Any value ends the note, including `"0"`. A model with
`local = true` is never named. The models checked are those that agent steps name in any
pipeline, and `unattended.blocked_model`. The "before
dispatching" popup shows the same note under `settings`, and `hide until these change` hides it
like any other note.

## Unknown keys

A key this spoolway does not know never stops the file loading. That covers a typo, a key a
newer spoolway added, and a misspelt table name such as `[unatended]` or `[model.qwen3]`. This
holds in every table, `[agents.*]` and `[models."<glob>"]` rows included. A table inside a
`[models]` row whose name is not a price tier, such as `above_100K_token`, is an unknown key
too. It is left out, so that model is priced at its base rate until the name is fixed.

Each unknown key loads with a note that names it, for example ``note: `dispatch.lane_quite` in
<file> is not a setting this spoolway knows``, and `spoolway doctor` lists them all in one
row. The key is otherwise ignored, so a typo does nothing until you fix it. Bare `spoolway`
prints no note. Its dispatch tab shows the same row in the "before dispatching" popup.

The file keeps them. `spoolway config set` edits one key in place. `spoolway sync` rewrites
the whole file, and carries every unknown key and unknown table over with the comment above
it. It prints every setting it removes. Those are retired keys (see
[Retired keys](#retired-keys)) and keys inside a table that was itself retired. A key that is
only renamed, such as `cache_write` or a `[pricing]` row, is written under its new name and
not listed.

A profile whose `kind` spoolway has no row for is treated the same way. It stays in the file
with its comment, and `spoolway sync` does not list it as dropped.

A key from a newer spoolway is read by that binary only. A spoolway that includes this
handling still loads the file, names the key, and ignores it. 0.8.0 and 0.7.x do not: they
refuse a key they do not know inside a table.

## Retired keys

A file naming a retired key always loads, whether the key sits in a plain table or in an
inline table such as `issue_tracking = { ..., on_fail = "" }`. Commands that write one key,
such as `spoolway config set`, `spoolway init --tracker` and `spoolway override promote`,
leave a retired key in the file. `spoolway sync` drops it. These keys load with a note:
`dispatch.interval`, `issue_tracking.on_fail`, a non-blank `dispatch.worktree_root`,
`dispatch.tear_lanes_on_stop`, `dispatch.herdr_mode`, `dispatch.keep_finished_lanes` and an `[agents.<profile>.env]` table. Only the notes for
`dispatch.interval`, `issue_tracking.on_fail`, `dispatch.worktree_root` and `dispatch.herdr_mode`
name `spoolway sync` as the command that drops the key for good. The others say the key is
rewritten or dropped on the next save. The rest of the table below load with no note.
Bare `spoolway` prints none of these notes. Its dispatch tab shows a row for each in the
"before dispatching" popup.
`spoolway sync` lists every setting it drops. It also drops a retired key it finds in the [overrides layer](#the-overrides-layer).

| Key | Replaced by |
|---|---|
| `[update]`, `[calibrate]`, `[retention]`, `[prices]` | Nothing. `[housekeeping]` holds the same settings under new names. |
| `[pricing]` | `[models]` |
| `[effort]` | A step's own `model:` and `effort:` |
| `[stack.summary]` | The task's `title:` and body are the pull request |
| `[sandbox]`, `blocked_on_write`, `blocked_on_overreach` | Nothing. See [What confines a profile](agents.md#what-confines-a-profile). |
| `[paths]`, `[docs]`, `[plans]` | Fixed locations. See [Runtime state](#runtime-state). |
| `dispatch.max_launches`, `open_on_escalation`, `open`, `protected_branches`, `notify`, `default_pipeline`, `tmux_mode`, `worktree_root` | Nothing |
| `dispatch.backend` (`herdr` or `headless`) | Nothing. Every run uses herdr. Only the test harness picks the headless backend, by exporting `SPOOLWAY_TEST_BACKEND=headless`; see [Testing](testing.md). |
| `dispatch.herdr_mode` (`split` or `grouped`) | Nothing. Every task runs in a herdr workspace of its own. |
| `dispatch.keep_finished_lanes` | `dispatch.visible_lanes`. `true` loads as `"all"` and `false` as `1`. |
| `housekeeping.price_max_age_days` | Nothing. `spoolway models` prints how old the price table is. |
| `issue_tracking.on_fail` | Nothing. A failing `queued`, `started` or `done` hook always moves its task to `hook_failed`. |
| `[pipeline_gen]` | Nothing |
| `models.<glob>.exclusive` | Nothing. Serving one model at a time, and sizing `slots` and `concurrency` to match, is up to you. |
| `agents.<profile>.model`, `context_window`, `args`, `env`, `session_reuse_uncached` | `model:` on the step, `[models]`, and `models.<glob>.prompt_cache_ttl` |

## When the config will not parse

Every command stops on a config error except `spoolway doctor` and `spoolway report`.

`spoolway doctor` prints the error with its line and still runs the checks that read no
settings.

A lane's `spoolway report` runs while a dispatcher is running, so it can start while
`config.toml` or `overrides/config.toml` is being edited. It uses the last good config that the
dispatcher recorded, and prints a note naming the file it could not read:

```
note: running on the last good config, because it cannot be read now: …
```

Both stop with an error naming the file in these cases:

- No dispatcher is running and the file does not parse.
- The dispatcher has not recorded a good config yet.
- The recorded config cannot be read.
- `config.toml` is missing while a dispatcher is running.

A task that stops this way carries on when you run the command again after fixing the file.

A missing `config.toml` is also an error when the whole `.spoolway/` directory is gone because
the main checkout is on a branch that does not carry it. Check out the branch that carries it.
