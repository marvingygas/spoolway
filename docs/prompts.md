---
domain: prompts
covers: ["src/prompt.rs", "src/compose.rs", "assets/prompts/**"]
---

# Prompts

A prompt is the Markdown file a step runs its lane with. spoolway has no built-in roles. A
step names a file, the file is prose. Adding a role is two things: the prompt and the step
that runs it.

## Where a prompt lives

A prompt is a directory under `.spoolway/prompts/` holding a `PROMPT.md`, plus any assets the
role uses. A step's `prompt:` names it and defaults to the step's own id. A step with
`id: review` and no `prompt:` runs `.spoolway/prompts/review/PROMPT.md`.

### Private prompts

A private prompt lives at `local/prompts/<name>/PROMPT.md`, under the project's own home
rather than the checkout, in the same directory shape as a tracked prompt. See [Private
pipelines](pipelines.md#private-pipelines). It answers only when the tracked prompt of that
name is absent, only in repo mode, only when `<name>` is one plain name with no `/`, and only
in the directory shape above: a flat `local/prompts/<name>.md` is not read.

A private prompt whose name matches a tracked one is refused, naming both: the private file,
and the tracked one in whichever shape actually exists, the directory `<name>/PROMPT.md` or
the flat `<name>.md`.

A private pipeline's step whose prompt is in neither layer is told so by both files at once,
the tracked `.spoolway/prompts/<name>/PROMPT.md` and the private `local/prompts/<name>/PROMPT.md`.
The message adds that the private layer never reads a flat `local/prompts/<name>.md`.

`spoolway prompt list` and `spoolway prompt override` find a private prompt the same way
`spoolway prompt show` does. `prompt list` marks its row `private`. `prompt override` forks it
into the overrides layer, but the fork only starts applying once the pipeline that runs it is
promoted, since an override patches a tracked file and a private prompt is not one. See [The
overrides layer](configuration.md#the-overrides-layer).

### A missing prompt

`spoolway doctor`, `spoolway pipeline check`, `spoolway prompt contract` and the lane launch all
report a step whose prompt file is missing. The advice depends on the prompt's name.

| The prompt | The advice |
|---|---|
| One of the six that `spoolway init` ships | Run `spoolway init --setup repo`. On a checkout a workspace lists, run `spoolway init`. |
| Any other, such as one named by `unattended.blocked_prompt` | `init` does not ship it, so write it yourself at a path the message names. |

## A prompt is prose, and nothing else

spoolway never parses a prompt. There is no format and no generated region:

```markdown
# Reviewer

Review one task's diff against its acceptance criteria. Fix nothing.
Done: a verdict, with every problem as its own finding.

## Domain knowledge
...

## Never
...
```

Edit the shipped prompts in place. `spoolway sync` never touches a prompt. To take a shipped
prompt back, run `spoolway sync --replace .spoolway/prompts/<name>/PROMPT.md`.

## A prompt is a section of the system prompt, not the whole of it

A lane is sent two things.

```mermaid
flowchart LR
  A[spoolway's framing<br>WHAT YOU HAVE, WHAT YOU WRITE DOWN] --> S[system prompt file]
  B[your PROMPT.md, verbatim] --> S
  C[this pass: fix pass, failed command, report contract] --> S
  S -->|"{prompt_file}"| L[lane]
  M[typed message: where the task file is] --> L
```

The system prompt is composed at launch and written to
`~/.spoolway/<project>/system-prompts/<task> · <step>.md`. A copy of a routine uses the routine's name for `<task>`. The typed message is one
sentence naming the task file. The file in `.spoolway/prompts/` is never changed.

Paragraphs sent only when they apply:

| Paragraph | Sent when |
|---|---|
| The previous step failed the task back. Work from its `## Handoff`. | the previous step routes `on_fail` here. On `blocked`, only when that step reported `--fail` and its `on_fail` is `blocked` |
| A command step failed into this one, and where its log is. | the previous step is a command step whose `on_fail` is here |
| A command step stopped the task here, why, and where its log is. | the step is `blocked` and the task came from a command step |
| A `loop:` limit sent the task here: which step failed, which step's limit was reached, and that this is an escalation. It gives the failed command step's log, or points at the failed agent step's `## Handoff`. It is sent in place of the paragraph that says how the task reached `blocked`. | the step is `blocked` and the task file records a `loop:` limit as the cause |
| How the task reached `blocked`, and where the reason is written: the latest `## Status Log` entry that contains `→ blocked` and the entries just above it. Also `## Blocker` when the dispatcher stopped the lane. The paragraph says whether the step reported `--block`, the dispatcher stopped its lane, or the step did not report and the dispatcher sent the task here. | the step is `blocked` and the task came from an agent step |
| The task blocked and nobody is coming. Clear the obstacle. | the lane runs in an [unattended run](pipelines.md#unattended-runs) |
| `spoolway queue list`, `spoolway queue show`, `spoolway lane`, `spoolway prompt show <name>` and `spoolway resume`. | the step is `blocked` |
| Which step this pass stands in for, that step's own `description:` when it has one, and where to read its craft: `spoolway prompt show <name>` for an agent step, the command line itself for a command step. For an agent step, also the ready `spoolway report --pass --stage <step>` command that runs that step again, for a lane that only cleared the cause. A command step gets no such command, because a plain pass already runs it again. For a task that cleanup held at `done`, the paragraph says every step passed and a plain pass goes back to `done`, and it names no step. | the step is `blocked`, rendered against a real task whose `blocked_from` names a step this pipeline still has |

`WHAT YOU HAVE` lists the lane's diff command, log command, scratch path, and what its branch
sits on. For a task cut from its `base:`, the diff and log commands name `origin/<base>` when this
checkout has that ref, and `<base>` otherwise. `WHAT YOU WRITE DOWN` lists the task-file headings spoolway appends to: `Status Log`,
`Handoff`, `Blocker`. Their wording is fixed and built into spoolway. See
[Tasks and the queue](tasks.md#the-body-is-the-projects).

## What every lane is told about spoolway

The system prompt opens with the step and the task, then nine rules:

- One step's worth of the job, and nothing enforces it. The role below is the whole of what is
  the lane's. Steps split the work for a reason; the lane does not do another step's on its own.
- The lane's output is not read. Only what it writes to the task file reaches anyone. It asks
  nothing unless told to.
- Nothing will wake you. Poll anything you wait on.
- Reporting is the only exit. A turn ended any other way stalls the task.
- Commit as you go. Uncommitted work is committed for you when the lane reports.
- `spoolway queue route <task>` shows every step the task runs, what each does, and where resuming sends the
  task. The lane reads it before it tells a person what happens next.
- If a person talks to the lane in its pane, it does what they ask, whichever step's work it
  is. It writes every change they ask for into the task file, so later steps see it:
  `spoolway task edit <task> --section <heading> --from -` while the task is held on `paused`
  or `blocked`, `--handoff` while it runs.
- Resuming a held task stays the person's. Once their request is done, the lane tells them
  where resuming sends it, and to resume it on the board.
- What a person has to do, name on the board, never as a `spoolway` command. To send the task
  to another step than resuming would, the lane tells them to press `r` on its row and pick the
  step.

A `blocked` step gets a different first rule: its remit is the run, not one task's step, and it
lacks the "another step's" sentence. Two rules follow it. The first says that whatever stands
between the task and its next step is the lane's to clear: the code, the tests, a rebase, a red
check, a missing tool, or a choice the task or the code already settles. Another step's work is
the lane's too. The second says the prompt's `## Never` list still holds. A `blocked` step also
gets a `READING THE RUN` block naming
`spoolway queue list`, `spoolway queue show`, `spoolway lane`, `spoolway prompt show <name>` and
`spoolway resume`.

A prompt does not repeat or contradict these rules. Compare a new prompt with
`spoolway prompt contract` and cut any overlap.

A report can leave a note for the next step with `--handoff "<text>"`. It is written into the
task file's `## Handoff` and can be repeated.

## What a lane is handed

The binary prints the contract:

```
spoolway prompt contract --pipeline impl    # impl's first agent step
spoolway prompt contract --pipeline impl --step review   # one step
spoolway prompt contract --task login       # rendered against a real queued task
```

It prints seven sections:

| # | Section | What it shows |
|---|---|---|
| 1 | Where the prompt goes | The file path and the flag it reaches the agent through |
| 2 | The system prompt | The whole composed prompt |
| 3 | The message typed into its pane | Eight states: `opening`, `restart` and six more. Each shows one sentence naming the task file. `restart` adds a paragraph saying an earlier attempt's changes are still in the worktree. A step with `skills:` shows one message per skill first, then that briefing, each labelled `message N of M`, for `opening` and `restart` alike |
| 4 | The environment every lane has, and never reads | The table below, with a note that these variables are set for the lane's own tooling and that a prompt naming one only runs under spoolway. A closing note says what a role needs is in the task file whose path section 3 names |
| 5 | What a lane may reach | Whatever the person running the dispatcher can |
| 6 | How a lane finishes | The forms this step may use, each with a sentence saying what reporting it claims. `--pass` claims every requirement is met, the task's acceptance criteria and what the role asks for, with nothing left open. `--fail` claims the step is not finished or a requirement is not met, so another round is needed, and asks for what is wrong or left to finish. `--block` claims the step cannot be finished because something unexpected is in the way or the planned solution does not work out, and asks for what happened, what is in the way and what the lane tried. `--block` says an unblocker lane picks the task up next, and asks for nothing about a person. No form names the step a report sends the task to. `--pause`, on `blocked`, ends with two sentences telling the unblocker that a blocker naming what a person must do is the stuck lane's view, not a finding, and to check it before it pauses. `--fail` is left out when it would route where `--block` already does. On `blocked`: `--pass`, `--pass --stage <step>` and `--pause`. Off `blocked`, a step that leaves out `--fail` prints no refusal for it — `commands::report` already refuses `--stage` by name on every other step, so `blocked`'s own forms are what teach a lane the flag exists. A step with nothing left to withhold prints no "not available to you" block at all. A step whose report would be held for a person ends with one held line and the order its `--handoff` points take. The held line is `A pass is held here for a person.`, `A fail is held here for a person.` or `A pass or a fail is held here for a person.` for a step's own `gate:`, and `This report is held here for a person, whatever it is.` for a task's own `gate_at:`. The order has three points: what the step did, in plain words, for someone who has not seen the task; how to verify it, with every path, URL or command; and, only when the usual next step makes no sense, a step to skip or take instead. On `blocked`, the held line, the order and the `--stage` form's own "never one past `<step>`" clause all ask the step this pass stands in for, never `blocked` itself, which no pipeline may gate. A `gate_at: blocked` gives the `gate_at` line |
| 7 | The shape to write | The headings below, then what a prompt may never restate, the ban on examples, and the ban on sentences defending a rule |

| Variable | What it is |
|---|---|
| `SPOOLWAY_TASK` | The task's id |
| `SPOOLWAY_TASK_FILE` | The task file's path |
| `SPOOLWAY_REPO` | The project root |
| `SPOOLWAY_STEP` | The step's id. A prompt should not branch on it. |
| `SPOOLWAY_WORKTREE` | The lane's worktree, already the working directory |
| `SPOOLWAY_SCRATCH` | Writable space outside the worktree, one per task, removed when the task is archived or unqueued. Branches that existed when the space was first made are never deleted. Branches a lane made in it are deleted. |

The `resume`, `resume-unattended` and `carry` states are the messages a lane gets when its session continues:

| State | What the lane is told |
|---|---|
| `resume` | A person cleared its block. The last `## Status Log` entry is the person's note. |
| `resume-unattended` | An unblocker lane has run. The last `## Status Log` entry is the unblocker's work. |
| `carry` | The next visit of a `session: true` step. Nobody moved the task in between. A `blocked` step that a person resumed the task in between is told so. |

## The sample workflow's cast

Six prompts ship. None of them is named in the binary.

| Prompt | Role |
|---|---|
| `implementer` | Implements one task in one worktree, then stops. Treats a task's `## Mockup` as the specification and each mitigation under its `## Risks` as part of the work. |
| `reviewer` | Reviews one task's diff and gives a verdict. Fixes nothing. A mitigation under the task's `## Risks` that the change does not carry out is a finding. |
| `reproducer` | Writes a failing repro for a bug and runs it. The bugfix pipeline runs it before and after the fix. |
| `archivist` | Updates the domain documents for its own task's diff. |
| `create-pr` | Pushes the task's branch and opens its pull request with a plain-English summary of the diff. The title starts with the task's issue: `KAN-11`, `#1410`, or `owner/repo#N` for an issue in another repo. A task with no `ticket:` keeps its `title:` alone. A pull request already open for the branch is updated, and its title gets the issue put in front when it does not start with it. A task whose base branch is not on `origin` blocks, naming `git push origin <base>` for you to run. The step never pushes the base. Squashes, rebases, force-pushes and merges nothing. |
| `unblocker` | Staffs `blocked` in an unattended run. Clears the obstacle or pauses the task for a person. See [Staffing `blocked`](pipelines.md#staffing-blocked). |

## Writing your own

Write `.spoolway/prompts/auditor/PROMPT.md`. Nothing registers it; the step naming it is the
only reference. Use this shape:

```markdown
# auditor

<the job and when it is done, 1–3 lines>

## Domain knowledge
- <a fact the model cannot know: a path, a convention, a trap>

## Never
- <a guardrail; none is fine>
```

Bullets, not paragraphs. Facts, not narration. No jargon, and no procedure any capable model
follows unasked. Knowledge two prompts share belongs in a skill, reached through the step's
`skills:`. `spoolway prompt show implementer` shows the house style.

Then add the step:

```yaml
  - id: audit
    agent: claude
    prompt: auditor
    on_pass: document
    on_fail: implement
```

The step says where the role sits. The prompt says what the role does.

```
spoolway pipeline check             # reads every prompt against the steps that run it
```

It refuses a prompt that names a `spoolway` command or flag this release does not have. It also
refuses a prompt that tells its lane to run a command spoolway refuses in a lane. It warns,
without refusing, on a prompt that names `spoolway report` or one of its flags — the report
contract spoolway already injects at launch.

Each refusal names the prompt, the step, the command and what the lane would do from outside
itself. The check judges every step that runs the prompt on its own.

| A prompt that names | Fails on |
|---|---|
| `spoolway queue add` with `--from` | Every step. Bare `spoolway queue add` passes. |
| `spoolway lane` with `-m` or `--message` | Every step. |
| `spoolway restart` | Every step. |
| `spoolway resume` | Every step except `blocked`. |
| `spoolway resume --skip-hook` | Every step. |
| `spoolway resume --stage` | `blocked`. On any other step it fails as `spoolway resume`. |
| `spoolway config set`, `spoolway config override` | Every step. |
| `spoolway override promote`, `spoolway override drop`, `spoolway pipeline promote` | Every step. |
| `spoolway pipeline override`, `copy` or `rename`; `spoolway prompt override` or `copy` | Every step. |

A prompt that names such a command only to forbid it fails too. Describe the action in words
instead, such as "do not restart the step".

A command that ends a sentence passes. In `Report with spoolway report.` the check reads the
command as `spoolway report`. The same holds for a closing `:`, `!` or `?`.

The `spoolway-config` skill writes the prompt and the step together. To turn a whole workflow
into steps and prompts, see
[Converting a workflow you already run](pipelines.md#converting-a-workflow-you-already-run).

## Reading what you have

```
spoolway prompt list          # each prompt, and which steps run it
spoolway prompt show <name>   # one file
```
