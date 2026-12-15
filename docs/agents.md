---
domain: agents
covers: ["src/agent.rs"]
---

# Agents and models

An agent profile says which agent binary runs, how many at a time, and under what limits.
A pipeline step names a profile with `agent:`. The model and the effort are the step's own
keys. See [Which model a step runs](#which-model-a-step-runs).

## Profiles

Profiles live in `.spoolway/config.toml` under `[agents.<name>]`. Three ship:

| Profile | Kind | Used by |
|---|---|---|
| `pi` | `pi` | the shipped pipelines |
| `claude` | `claude` | the shipped pipelines |
| `codex` | `codex` | no shipped step |

Each shipped profile is named after its kind. You can name a profile anything, for example
`[agents.fast]` with `kind = "pi"`. A step is checked against the profiles the config
defines.

### Every profile key

| Key | Default | Meaning |
|---|---|---|
| `kind` | `pi` | Which agent binary this profile runs. See [Agent kinds](#agent-kinds). |
| `concurrency` | absent (`0`, unlimited) | Most lanes of this profile running at once. For a local model, set `models."<glob>".slots` instead. |
| `session_reuse_ctx` | `20` | Percent of the model's context window. If the earlier session's last turn is larger, a `session: true` step opens a fresh session. `1..=100`. |
| `session_blocked_ctx` | `40` | Percent of the model's context window. If a running lane's last turn is larger, the dispatcher stops the lane and escalates the task. An unattended run sends it to `blocked`. Any other run parks it on `paused`. Must be above `session_reuse_ctx` when both are set. |
| `permission_mode` | the kind's first mode; absent on `pi` | Whether the kind's lanes stop and ask about a tool call. `claude` ships `"auto"`, `codex` ships `"never"`. |

A profile carries no `model`, `context_window` or `args`. The model is a step key. The
context window is a `[models]` key. The argv is fixed per kind.

## Agent kinds

A kind is one row in spoolway's adapter table. The row says how the binary is launched, which
permission modes it accepts, how it takes an effort level and a compaction threshold, and
where its transcripts are read from.

| Kind | Permission modes | Effort | Skills directory | Transcripts |
|---|---|---|---|---|
| `pi` | none | none | `.pi/skills` | `~/.pi/agent/sessions` |
| `claude` | `auto` (default), `acceptEdits`, `dontAsk`, `bypassPermissions`, `plan`, `manual` | `--effort <level>` | `.claude/skills` | `~/.claude/projects` |
| `codex` | `never` (default), `on-request`, `untrusted` | `-c model_reasoning_effort=<level>` | `.agents/skills` | `$CODEX_HOME/sessions` |

`spoolway agent list` prints this table for the installed binaries.

### A Claude lane on the trust dialog

Claude Code asks "Is this a project you created or one you trust?" when it opens in a folder it
has not been told to trust. A lane that meets this dialog is waiting on a person.

spoolway has no screen reader of its own. It takes the lane's state from herdr. herdr reports a
Claude lane on this dialog as `blocked`, and spoolway reads that as a blocked lane. spoolway
installs no herdr rule for this.

herdr answers `agent start` with `agent_not_ready` while the dialog is up. spoolway reads that as
a lane that has started. The pane stays open and the launch is not counted as a failure. While
the lane waits there, the [problem log](problem-log.md) holds an open `lane.trust-dialog`
condition for it.

spoolway sends no key to the dialog and no opening message to the lane. It sends the opening
messages once the person has answered the dialog and the lane is at its prompt. See [What a lane
is sent](dispatcher.md#what-a-lane-is-sent). If the person picks No and Claude exits, the lane is
gone and is launched again like any lane that is gone.

Before a Claude lane starts, spoolway reads Claude's config file, `~/.claude.json`, to see whether
the lane's folder is trusted. When `CLAUDE_CONFIG_DIR` is set, it reads `.claude.json` in that
folder instead. It writes nothing there. When the folder is not trusted, the board
names it on the lane's prompt row, as described under [`prompt`](dispatcher.md#states).
Claude saves the Yes for the lane's repo, so the next lane in that repo starts without asking. The
folders a lane is granted with `--add-dir` are not checked, because Claude does not ask about
them.

herdr recognises the dialog through the rules of its Claude agent manifest. Keep that manifest
current with `herdr server update-agent-manifests`. A herdr with outdated rules may not know a
newer dialog wording. Then it does not report the lane as `blocked`.

### Telling an interrupted turn from a finished one

Each kind writes a known last record when a person interrupts a turn with Escape. The
dispatcher reads that record off the transcript of every settled lane. See [A lane that
settles without reporting](dispatcher.md#a-lane-that-settles-without-reporting).

### Two ways to pin a session

Every lane's spend is read from the transcript spoolway pinned to that lane.

| Kind | How the session is pinned |
|---|---|
| `pi`, `claude` | spoolway mints a session id and passes it as `{session_id}`. The transcript file carries that id in its name. |
| `codex` | codex mints its own id. spoolway gives the lane its own `$CODEX_HOME` directory, so that home holds exactly one session. |

For `pi` and `claude`, spoolway searches the agent's transcript store until it finds that file. It then
reads the same file for as long as it exists. Each later read parses only the whole lines added
since the last read. A newer file that carries the same session id is not picked up while the
first one exists.

A codex lane's home links to the real `auth.json` and holds a copy of the real `config.toml`
with the worktree marked trusted. The lane runs with `-c check_for_update_on_startup=false`.
The home is removed when the task is archived.

Your own planning session gets its id from `$CLAUDE_CODE_SESSION_ID` or `$CODEX_THREAD_ID`,
and its transcript is read from the agent's own home.

### Cache warmth is a model's fact

A session is continued only while its last reply is recent enough. The check applies to a
`session: true` carry and to a resume after `blocked`, a park or a gate onto a `session: true` step.
A resume past the limit opens a fresh session at the same step. A resume onto a step without
`session: true` always opens a fresh session.

Age is the time since the last line in the transcript that carries model usage, read as UTC.
Lines that never reach the model do not count. A transcript with no such timestamp uses the
file's modified time instead.
`spoolway agent verify <kind> --live` prints which of the two the kind gave.

The limit is `models."<glob>".prompt_cache_ttl`, matched by the same glob that prices the model.
There is no default. A model that sets none has no limit, whether or not it is marked
`local = true`, and that includes a model with no `[models]` entry at all. Writing
`prompt_cache_ttl = ""` means the same as leaving it out. A row that holds only that blank value
is dropped when the config loads, so it takes no part in model matching. `spoolway init`
and `spoolway sync` write a commented example for `claude-*` when the project has a `claude`
profile and for `gpt-*` when it has a `codex` profile. `sync` keeps a row that is already there,
with its value.

While a hosted model has no value, `spoolway doctor` and the "before dispatching" popup show
`models.'<row>'.prompt_cache_ttl is not set; set it to your provider's cache TTL (highly
recommended)`. Set any value, `"0"` included, and the note goes away. See
[`[models."<glob>"]`](configuration.md#modelsglob--what-a-model-costs-and-how-big-its-window-is).

```toml
[models."claude-*"]
prompt_cache_ttl = "1h"

[models."gpt-*"]
prompt_cache_ttl = "10m"
```

Five minutes is the shortest cache lifetime Anthropic uses. A project whose Claude lanes write to
the one-hour cache can set `"1h"` on `claude-*`, and one that wants to match the short cache can
set `"5m"`. A llama.cpp cache has no timer, so a local model needs no limit. `"0"` says outright
that there is none. The older names `session_reuse_idle` and `cache_ttl` still parse and are
rewritten on the next save.

```mermaid
flowchart TD
  A[step has session: true] --> B{earlier session for this task and prompt?}
  B -- no --> F[start fresh]
  B -- yes --> C{session_reuse_ctx set and last turn over it?}
  C -- yes --> F
  C -- no --> D{prompt_cache_ttl set and last reply older than it?}
  D -- yes --> F
  D -- no --> R[resume the session]
  R --> E{session_blocked_ctx set and a running turn over it?}
  E -- yes --> S[stop the lane, escalate the task]
  E -- no --> K[keep running]
```

### Accounting is optional, and its absence is a cost, not a refusal

A kind with no accounting row still launches and runs, but unmetered: no ledger lines, no
session reuse, and silence is read off the pane. Every shipped kind is metered.
`spoolway doctor` reports an unmetered profile as a note and still passes.

### Checking a kind

```
spoolway agent list                              # every kind: launch state, accounting state, binary
spoolway agent verify claude                     # one kind, clause by clause, nothing started
spoolway agent verify pi --live --model <name>   # plus one real turn and one resumed turn
```

`--live` checks that the turn ran, the prompt reached it, the transcript readings work, and
the resumed turn continued the same session. It needs a model: pass `--model`, or run it in a
project whose pipelines name one for that kind. Against a local endpoint it costs nothing.
codex needs `wire_api = "responses"` in its own config to talk to llama.cpp.

### Local models, and the pi integration

The shipped local steps run on `pi`. pi accepts a session id, prices its own transcripts, and
reports zero cost for a local model. The `pi` profile passes `--no-approve`, which skips the
project-trust dialog.

### Claude Code lanes

A `claude` lane receives its prompt as a file and is given the project's `.spoolway/`
directory, the project's own home, the repository's shared `.git` and the plans folder as
extra workspace directories with `--add-dir`. The plans folder lets the lane read the plan
page and mockups its task links to. `bypassPermissions` is not the default mode, because many
organisations disable it.

Every `claude` lane also gets the folders named in `dispatch.add_dirs`, then those named in its
pipeline's `add_dirs:`, then those named in its step's `add_dirs:`, one `--add-dir` each,
after these. See [`dispatch`](configuration.md#dispatch--the-run-loop) and the
[per-pipeline](pipelines.md#per-pipeline-keys) and [per-step](pipelines.md#per-step-keys) keys.

### Codex lanes

A `codex` lane runs with `--sandbox workspace-write`, so it can write only inside its worktree
and the directories it is granted with `--add-dir`. It is granted the project's `.spoolway/`
directory, the project's own home, the repository's shared `.git`, the worktree's own git
directory (`.git/worktrees/<name>`) and the plans folder. The worktree's git directory lets
the lane run `git add` and `git commit` in a linked worktree. In a checkout that is not a
linked worktree, it is the same path as the shared `.git`. The plans folder lets the lane read
the plan page and mockups its task links to.

Every `codex` lane also gets the folders named in `dispatch.add_dirs`, then those named in its
pipeline's `add_dirs:`, then those named in its step's `add_dirs:`, one `--add-dir` each,
after these. A `pi` lane gets none, because `pi` has no such flag.

### Leaving a pane without closing it

No kind is asked to leave its pane. When a step finishes, its agent stays running, idle, in its
own pane until the task is done or `dispatch.visible_lanes` closes it, whichever kind it is. The next step splits a new pane. See
[Finished lanes keep their pane](dispatcher.md#finished-lanes-keep-their-pane). Each kept
session holds the memory an idle agent holds, so a task keeps one idle process for each of its
`dispatch.visible_lanes` newest agent steps.

## The argument template

The argv a lane is started with is fixed per kind. Each row's template substitutes:

| Placeholder | Resolves to |
|---|---|
| `{model}` | The step's model |
| `{prompt_file}` | Absolute path to the composed system prompt |
| `{task_file}` | Absolute path to the task file |
| `{worktree}` | Absolute path to the task's worktree |
| `{repo}` | Absolute path to the project root |
| `{state_dir}` | Absolute path to the project's `.spoolway/` |
| `{project_home}` | Absolute path to the project's own home under `~/.spoolway/` |
| `{git_dir}` | Absolute path to the repository's shared `.git` |
| `{worktree_git_dir}` | Absolute path to the git directory the lane's worktree owns: `.git/worktrees/<name>` in a linked worktree, the same path as `{git_dir}` in any other checkout |
| `{plans_dir}` | Absolute path to the plans folder: `<workspace>/plans` in home mode, `plans/` under the project's home in repo mode |
| `{session_id}` | The session id spoolway minted for this lane |

`codex` has no `{session_id}`; its session is pinned by `$CODEX_HOME`. No part of the argv is
a config key.

## Which model a step runs

Exactly what its `model:` names. Every agent step must name one. `spoolway pipeline check`
and `spoolway doctor` refuse a step with a missing or blank model. See
[Pipelines](pipelines.md) for the step key.

### Effort

A step's `effort:` is a free string, handed to the kind's effort flag:

```yaml
- id: review
  agent: claude
  prompt: reviewer
  model: claude-opus-5
  effort: high
```

| Kind | How it is sent |
|---|---|
| `claude` | `--effort high` |
| `codex` | `-c model_reasoning_effort=high` |
| `pi` | not supported |

spoolway keeps no list of levels. `pipeline check` refuses `effort:` on a kind that cannot
carry one, and refuses the literal `auto`. No `effort:` sends nothing.

### Compaction threshold

A model's `compact_ctx` sets the context percentage at which its lanes compact. The step's
model picks the value. Each kind takes it in its own form:

| Kind | How it is sent |
|---|---|
| `claude` | environment variable `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE=<compact_ctx>` |
| `codex` | `-c model_auto_compact_token_limit=<tokens>` |
| `pi` | not supported |

Claude takes the percentage as written and measures it against its own window. It only
compacts earlier, so a value above its default of about 95 changes nothing. Codex takes a
token count. spoolway sends `compact_ctx` percent of the model's `context_window`, rounded
down. With `context_window = 100096` and `compact_ctx = 60`, codex gets `60057`. A codex lane
on a model with no `context_window` gets nothing. A model with no `compact_ctx` sends nothing.
Both backends, herdr and headless, send the same value for a model that sets `compact_ctx`.
A headless lane on a model with no `compact_ctx` starts without `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`,
even when the dispatcher's shell exports it. See
[`compact_ctx`](configuration.md#modelsglob--what-a-model-costs-and-how-big-its-window-is).

`spoolway doctor` prints one `FAIL` row for each pipeline step that cannot take the threshold.
The dispatcher refuses to start the same step with the same words and runs no lane for it.
The `blocked` step is judged only while `unattended.enabled` is on, or for a run started with
`spoolway dispatch --unattended`. An attended run never staffs it.

| Step | Why it is refused | What to change |
|---|---|---|
| The profile's `session_blocked_ctx` is nonzero and at or below the model's `compact_ctx` | The lane is blocked before it compacts | Lower `compact_ctx`, raise `session_blocked_ctx`, or set `session_blocked_ctx = 0` |
| The step runs a `pi` agent and the model sets `compact_ctx` | `pi` takes no compaction setting | Remove `compact_ctx`, or run the step on a claude or codex agent |
| The step runs a `codex` agent, the model sets `compact_ctx` and has no `context_window` | A percentage cannot become a token count | Set `context_window`, or remove `compact_ctx` |

```
  FAIL  pipeline `default` step `implement`: agents.claude.session_blocked_ctx = 40 is at or below models."claude-opus-5".compact_ctx = 50, so the lane is blocked before it ever compacts. Lower models."claude-opus-5".compact_ctx below 40, or raise agents.claude.session_blocked_ctx above 50. Setting session_blocked_ctx = 0 also clears it, but leaves no brake if compaction fails.
```

The dispatcher also refuses a step whose model row holds a `compact_ctx` over `100`. It refuses a
step whose agent profile holds a `permission_mode` that the profile's `kind` does not accept.
Each refusal uses the words `spoolway doctor` fails the same value with. No lane starts.

```
pipeline `default` step `implement`: models."claude-opus-5": `compact_ctx` (150) must be between 1 and 100 (in .spoolway/config.toml; correct it with `spoolway config edit`)
pipeline `default` step `implement`: `agents.claude.permission_mode` in .spoolway/config.toml: `no-such-mode` is not a mode `claude` accepts — pick one of: …
```

A model with no `compact_ctx` is never refused. `session_blocked_ctx = 0` skips the order
check only. `session_reuse_ctx` may sit on either side of `compact_ctx`.

### Skills

A step's `skills:` names skills the lane invokes. Each kind reads them from its own directory,
listed in the kinds table above. `spoolway install` writes a project's skills there.
`pipeline check` refuses `skills:` on a command step and on a kind that loads none. Skill
names are not checked on disk; the agent resolves them at launch.

Each listed skill is invoked on its own, in the order listed, with no argument. The briefing
sentence, `Read <task> before anything else.`, is sent once, after the last skill.
Each skill runs as a turn of its own. The dispatcher sends the next message only on a pass
that finds the lane's turn ended, so a step with several skills takes a pass per skill to
open, and nothing is typed into a lane that is working or waiting on a permission prompt.

## Concurrency and the model server

`concurrency` caps how many lanes of one profile run at once. No shipped profile sets it.

For a local model, set `models."<glob>".slots` instead. It replaces `concurrency` for any
step naming that model. See
[`[models."<glob>"]`](configuration.md#modelsglob--what-a-model-costs-and-how-big-its-window-is).

A step capped by neither runs as many lanes as the queue offers. `spoolway doctor` names each
step in that state.

`session_reuse_ctx` and `session_blocked_ctx` read the model's `context_window` from
`[models]`. With no window set, a nonzero `session_reuse_ctx` opens a fresh session.

## What ends a lane

No profile carries a timeout. A busy lane runs until its turn ends.

A lane whose turn ended without `spoolway report` is sent the report contract again once it
has been quiet for `dispatch.lane_quiet`. A lane that answers three reminders and still has
not reported is escalated in place of a fourth. A reminder the lane does not answer is sent
again after the next `lane_quiet`, never counted, and never moves the task, so a usage limit
that silences a lane ends when the harness resumes it. The lane record keeps whether the last
reminder went unanswered.

On a claude lane only a turn the model wrote counts as an answer. The reply Claude Code writes
itself, such as a usage-limit notice, does not. Silence is otherwise read off the transcript
file, not the pane.

## What confines a profile

Nothing. A lane runs with the privileges of whoever started the dispatcher. Confine it with
the agent's own settings if you need to.
