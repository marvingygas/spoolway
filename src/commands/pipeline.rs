//! Everything read or written against the pipeline graph itself, as one
//! command family in one file:
//! `pipeline show`, `check`, `contract` and `list` read it; `override`
//! forks one step's key into the patch layer; `copy` and `promote`, with
//! `prompt copy` beside them, are the private layer's own write commands —
//! see [`crate::local`] and the plan's `d-private-pipelines` decision.

use std::path::PathBuf;

use super::*;

pub fn pipeline_show(repo: &Repo, pipelines: &Pipelines, json: bool) -> Result<()> {
    if let Some(note) = repo.checkout_note()? {
        note.print(json)?;
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&build_show(pipelines))?);
        return Ok(());
    }
    for pipeline in pipelines.pipelines.values() {
        show_one(pipeline)?;
    }
    Ok(())
}

/// One step, as `--json pipeline show` names it — every key [`show_one`]
/// prints for a step, read off the struct rather than the text a person
/// reads, so a script sees the same facts without parsing the flow.
#[derive(Debug, serde::Serialize)]
struct StepShowJson {
    id: String,
    kind: &'static str,
    description: Option<String>,
    agent: Option<String>,
    prompt: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    session: bool,
    slot: bool,
    gate: Option<String>,
    #[serde(rename = "loop")]
    loop_limit: Option<u32>,
    loop_exit: Option<String>,
    on_pass: Option<String>,
    on_fail: Option<String>,
    run: Option<String>,
    timeout_seconds: Option<u64>,
    background: bool,
    hide: Option<bool>,
    last: bool,
    first: bool,
    serial: bool,
}

#[derive(Debug, serde::Serialize)]
struct PipelineShowEntry {
    name: String,
    entry: String,
    description: Option<String>,
    source: &'static str,
    file: Option<String>,
    steps: Vec<StepShowJson>,
}

#[derive(Debug, serde::Serialize)]
struct PipelineShowJson {
    pipelines: Vec<PipelineShowEntry>,
}

fn build_show(pipelines: &Pipelines) -> PipelineShowJson {
    PipelineShowJson {
        pipelines: pipelines
            .pipelines
            .values()
            .map(|pipeline| PipelineShowEntry {
                name: pipeline.name.clone(),
                entry: pipeline.entry().to_string(),
                description: pipeline.description.clone(),
                source: if pipeline.private_file.is_some() {
                    "private"
                } else {
                    "tracked"
                },
                file: pipeline
                    .private_file
                    .as_ref()
                    .map(|path| path.display().to_string()),
                steps: pipeline
                    .steps
                    .iter()
                    .map(|step| StepShowJson {
                        id: step.id.clone(),
                        kind: step.kind().as_str(),
                        description: step.description.clone(),
                        agent: step.agent.clone(),
                        prompt: step.agent.as_ref().map(|_| step.prompt_name().to_string()),
                        model: step.model.clone(),
                        effort: step.effort.clone(),
                        session: step.session,
                        slot: step.slot,
                        gate: step.gate.as_ref().map(|gate| gate.as_str().to_string()),
                        loop_limit: step.r#loop.limit(),
                        loop_exit: (!step.r#loop.is_unbounded())
                            .then(|| step.loop_exit().to_string()),
                        on_pass: step.on_pass.clone(),
                        on_fail: step.on_fail.clone(),
                        run: step.run.clone(),
                        timeout_seconds: step
                            .run
                            .is_some()
                            .then(|| step.command_timeout().as_secs()),
                        background: step.background,
                        hide: step.hide,
                        last: step.last,
                        first: step.first,
                        serial: step.serial,
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// Every pipeline's name, one per line, with its `description:` indented
/// underneath — the fact a reader is choosing between pipelines on, not
/// just their names.
///
/// For `/spoolway-plan`'s own cutting step, which needs a name to write onto
/// a task's card as `pipeline:` and nothing else — not a step, not an agent,
/// not a prompt. `pipeline show` already prints all of that; this is
/// written to be chosen from instead of read.
pub fn pipeline_list(repo: &Repo, pipelines: &Pipelines, json: bool) -> Result<()> {
    if let Some(note) = repo.checkout_note()? {
        note.print(json)?;
    }
    if json {
        // Pretty, like every other `--json` command's own payload
        // (`doctor.rs`, `commands/queue.rs`, `commands/agent.rs`,
        // `commands/lanes.rs`, and `pipeline contract` in this file) —
        // compact would be the one command whose `--json` a person cannot
        // read straight off the screen.
        println!("{}", serde_json::to_string_pretty(&build_list(pipelines))?);
        return Ok(());
    }
    for pipeline in pipelines.pipelines.values() {
        println!("{}{}", pipeline.name, private_marker(pipeline));
        if let Some(description) = &pipeline.description {
            println!("    {description}");
        }
        println!();
    }
    // A clashed name is in neither file's pipeline: it left the set, and a
    // list without it would hide the very name the refusals above point the
    // person at.
    for (name, clash) in &pipelines.clashes {
        println!("{name}  held");
        println!("    {}", clash.held_line(name));
        println!();
    }
    Ok(())
}

/// `  private · <file>` for a pipeline loaded from `local/pipelines/`, empty
/// for a tracked one — the one piece of text `pipeline list` and
/// `pipeline show` both print after a private pipeline's name, factored out
/// so it is one sentence to get right and one place a test can check it
/// against, rather than two copies that could read differently. Never a
/// stand-in for a tracked pipeline of the same name — a private file of a
/// tracked name is held out of the set, see `crate::pipeline::merge_private`
/// — only a mark so nobody mistakes this pipeline for the tracked one it may
/// have started life as a copy of.
fn private_marker(pipeline: &Pipeline) -> String {
    match &pipeline.private_file {
        Some(file) => format!("  private · {}", file.display()),
        None => String::new(),
    }
}

/// One pipeline, as `--json pipeline list` names it: exactly the facts a
/// script needs to choose between pipelines, and nothing about its steps —
/// `pipeline contract` already carries those.
#[derive(Debug, serde::Serialize)]
struct PipelineListEntry {
    name: String,
    description: Option<String>,
    /// `"tracked"` for a pipeline from `.spoolway/pipelines/`, `"private"`
    /// for one from `local/pipelines/` — see [`crate::local`].
    source: &'static str,
    /// The private file this pipeline was loaded from, `None` for a tracked
    /// one.
    file: Option<String>,
}

/// A name both a tracked and a private file claim, held out of
/// `pipelines` until `pipeline rename` settles it.
#[derive(Debug, serde::Serialize)]
struct PipelineClashEntry {
    name: String,
    tracked: String,
    private: String,
    /// The line a task on this name is held with.
    held: String,
}

#[derive(Debug, serde::Serialize)]
struct PipelineListJson {
    pipelines: Vec<PipelineListEntry>,
    clashes: Vec<PipelineClashEntry>,
}

fn build_list(pipelines: &Pipelines) -> PipelineListJson {
    PipelineListJson {
        pipelines: pipelines
            .pipelines
            .values()
            .map(|pipeline| PipelineListEntry {
                name: pipeline.name.clone(),
                description: pipeline.description.clone(),
                source: if pipeline.private_file.is_some() {
                    "private"
                } else {
                    "tracked"
                },
                file: pipeline
                    .private_file
                    .as_ref()
                    .map(|path| path.display().to_string()),
            })
            .collect(),
        clashes: pipelines
            .clashes
            .iter()
            .map(|(name, clash)| PipelineClashEntry {
                name: name.clone(),
                tracked: clash.tracked.display().to_string(),
                private: clash.private.display().to_string(),
                held: clash.held_line(name),
            })
            .collect(),
    }
}

/// Keys a pipeline file may carry at the top level, above `steps:`.
const PIPELINE_KEYS: &[&str] = &[
    "version",
    "description",
    "task_template",
    "add_dirs",
    "steps",
];

/// Keys a step may carry — every one `Step` actually reads a value from.
/// `loop` stands for the struct's own `r#loop`, a raw identifier only
/// because `loop` is a Rust keyword.
const STEP_KEYS: &[&str] = &[
    "id",
    "description",
    "agent",
    "prompt",
    "model",
    "effort",
    "skills",
    "add_dirs",
    "session",
    "slot",
    "gate",
    "on_pass",
    "on_fail",
    "loop",
    "run",
    "timeout",
    "background",
    "hide",
    "last",
    "first",
    "serial",
];

/// Keys a file may still name and be refused by name for: two retired
/// spellings of `loop:`, the retired `cleanup:` and the retired
/// `on_loop_max:`, the retired `end:`, and the retired `headless:`, kept on
/// [`Step`] only so a file still naming them gets a message pointing at the
/// replacement — or, for `cleanup:` and `on_loop_max:`, saying why there is
/// none — rather than serde's own
/// "unknown field", and three struct fields that answer a fact about where a
/// `Pipeline` came from rather than something a file could ever set —
/// [`Pipeline::name`], because the file name is the name;
/// [`Pipeline::blocked_declared`], read off the file by the parser; and [`Pipeline::private_file`], set only by
/// [`crate::pipeline::Pipelines::load_impl`] when this pipeline came from
/// `local/pipelines/` rather than the tracked directory — see
/// [`crate::local`].
const REFUSED_KEYS: &[&str] = &[
    "name",
    "blocked_declared",
    "private_file",
    "max_new_sessions",
    "max_rounds",
    "cleanup",
    "on_loop_max",
    "end",
    "headless",
];

/// One sentence per key a pipeline file may actually set — [`PIPELINE_KEYS`]
/// and [`STEP_KEYS`] together — written from the doc comment already on the
/// field in `pipeline.rs`.
const FIELD_SENTENCES: &[(&str, &str)] = &[
    (
        "version",
        "Yours to raise when this pipeline changed enough to compare, in `x.y` \
         form. spoolway only records it — absent takes `1.0`.",
    ),
    (
        "task_template",
        "Which task skeleton a task queued on this pipeline is written from, by \
         name under the task-templates directory — absent takes this pipeline's \
         own name, falling back to `default`.",
    ),
    (
        "add_dirs",
        "Extra folders, as one comma-separated line, given to a claude or codex \
         lane with `--add-dir`: at the top level to every agent step of the \
         pipeline, on a step to that step only, each after `dispatch.add_dirs`. \
         A pipeline's list skips its pi steps, and `pipeline check` refuses the \
         key on a pi step. Absent means none.",
    ),
    (
        "steps",
        "The ordered list of steps a task walks. The first one is where a task \
         starts, and the same order sets scheduling priority — a step later in \
         the list outranks one earlier in it.",
    ),
    (
        "id",
        "A short, unique identifier for this step — the literal value written to \
         a task file's `stage:` field, so renaming a step renames the stage.",
    ),
    (
        "description",
        "At the top level, one sentence on what this pipeline is for — read to \
         choose between pipelines. On a step, a human-facing one-liner, shown by \
         `spoolway pipeline show`.",
    ),
    (
        "agent",
        "A profile from `[agents.*]`. Carrying it is what makes this an agent \
         step — there is no `kind:`.",
    ),
    (
        "prompt",
        "Prompt file, without extension, under the prompts directory. \
         Defaults to the step id.",
    ),
    (
        "model",
        "The model this step runs. Required on every agent step — spoolway names \
         no model of its own, so a step whose `model:` is missing or blank is \
         refused by `pipeline check`.",
    ),
    (
        "effort",
        "How hard `model:` thinks, handed straight through to the flag its agent \
         kind carries an effort on — refused on a kind with no such flag, and on \
         the literal `auto`.",
    ),
    (
        "skills",
        "Skills invoked at the top of this step's opening prompt, one `/name` \
         per skill, in declaration order. Comma separated, leading slash \
         optional, names only. Absent means none.",
    ),
    (
        "session",
        "Whether this step's conversation carries over from an earlier step that \
         ran the same prompt, rather than opening fresh. `false`, same as \
         absent.",
    ),
    (
        "slot",
        "Whether running this step consumes one of the agent profile's \
         concurrency slots. `true` unless set otherwise.",
    ),
    (
        "gate",
        "A person sees this step's outcome before the task goes any further — \
         `on_pass` parks a pass on `paused` until `spoolway resume`, `on_fail` \
         parks a fail, `always` parks either. Absent holds nothing. `true` \
         reads as `on_pass` and `false` as absent.",
    ),
    (
        "on_pass",
        "Step to move to on a `pass`. Absent means the task stays put.",
    ),
    (
        "on_fail",
        "Step to move to on a `fail`. Absent falls back to the pipeline's \
         `blocked` step.",
    ),
    (
        "loop",
        "Most arrivals this step may take, by any route in — the same number \
         the board draws as `↻`. A fail past it parks the task on \
         `blocked` for a person; a pass is never parked. Absent means unbounded. Three is the ceiling \
         worth reaching for; a flow that needs more is welcome to say so, and \
         nothing refuses it.",
    ),
    (
        "run",
        "The command line a command step runs, through the environment's own \
         shell, in the task's worktree. Refused on any other kind of step. The \
         line names none of the six variables `spoolway prompt contract` lists \
         in its section 4 (`SPOOLWAY_TASK`, `SPOOLWAY_TASK_FILE`, `SPOOLWAY_REPO`, \
         `SPOOLWAY_STEP`, `SPOOLWAY_WORKTREE`, `SPOOLWAY_SCRATCH`) and no \
         `spoolway report`, and nothing it calls reads one, so a person could \
         run it by hand. Any other `SPOOLWAY_` name or subcommand is legal.",
    ),
    (
        "timeout",
        "How long a command step may run before it is killed. Absent takes \
         thirty minutes.",
    ),
    (
        "background",
        "Let the task move on while the command keeps running. Refuses \
         `on_fail`, since nothing is left to route on once the task has gone.",
    ),
    (
        "hide",
        "`true` runs the command detached, with no pane. `false` gives it a \
         pane of its own under the herdr backend, even while \
         `dispatch.hide_commands` hides commands. Absent follows \
         `dispatch.hide_commands`.",
    ),
    (
        "last",
        "Only the highest task in its chain whose pipeline has a \
         `last` step runs it; every task below it walks past to `on_pass`.",
    ),
    (
        "first",
        "`false` when absent. Only a chain's declared root \
         — a task whose own `depends_on` is empty — runs it; every task that \
         names a dependency walks past to `on_pass`. `depends_on` is read \
         from the task's own file, and archiving what it names does not empty \
         it, so a task naming an archived dependency is still not the root. \
         Every root of a fan runs it, since none of them declares a \
         dependency. Refused together with `last:` on the same step.",
    ),
    (
        "serial",
        "Command steps only, `false` when absent. One task at a time runs this \
         step's command: while another task's run of it is still going, a task \
         reaching the step waits there unstarted, and its run starts on the \
         first pass after that one exits. A background run holds the step until \
         it exits, wherever its task has moved on to. The hold is per step id \
         across the project: one pipeline marking it is enough, and the same \
         step in another pipeline waits its turn too.",
    ),
];

/// The things refused when a pipeline file is loaded — [`Pipeline::validate`]'s
/// own checks, worded for a reader with no access to its source.
fn rules() -> Vec<&'static str> {
    vec![
        "the file name is the pipeline's name, and a task starts on the first step",
        "every cycle carries a `loop`, wherever along it the bound sits — a fail past a \
         spent budget parks on `blocked`",
        "a cycle made only of `on_pass` routes is refused, whatever `loop` it carries — make one \
         route along it an `on_fail`",
        "`blocked` may be declared to staff it; `queued`, `done`, `paused` never",
        "a step is what it carries — `agent:` or `run:`",
        "prefer a script the repo already holds over a multi-command `run:` — a chain more \
         than one pipeline runs belongs in a file, named by relative path from the worktree \
         root",
        "a step never names its own id in `on_pass` or `on_fail` — a lap goes through another \
         step or not at all",
        "a `run:` means one thing by each exit code — a command that answers the same code \
         for two different outcomes cannot be routed on, and is not spoolway's to fix",
    ]
}

#[derive(Debug, serde::Serialize)]
struct ContractKeys {
    pipeline: &'static [&'static str],
    step: &'static [&'static str],
    refused: &'static [&'static str],
    reserved_ids: [&'static str; 4],
}

/// One of this project's own agent profiles, as `spoolway pipeline contract`
/// shows it — the facts a pipeline author needs in order to write `agent:`
/// and `effort:` without opening `config.toml`.
#[derive(Debug, serde::Serialize)]
struct AgentContractEntry {
    kind: String,
    /// `hosted` when this profile caps how many of its own lanes may run at
    /// once — a real question for an account with a rate limit — and `local`
    /// when it does not, the same distinction `docs/agents.md` draws between
    /// a cloud kind's `concurrency` and a local one's `models.<glob>.slots`.
    /// Derived rather than stored: no field on [`crate::config::AgentProfile`]
    /// names it directly.
    tier: &'static str,
    /// Whether this kind's adapter carries a flag `effort:` renders into —
    /// [`crate::agent::adapter`]'s own answer, the same one `pipeline check`
    /// refuses an `effort:` against when it is `false`.
    effort: bool,
    concurrency: usize,
}

/// The whole pipeline-file contract, printed as JSON by bare `spoolway
/// pipeline contract`.
#[derive(Debug, serde::Serialize)]
struct Contract {
    path: &'static str,
    keys: ContractKeys,
    fields: std::collections::BTreeMap<&'static str, &'static str>,
    rules: Vec<&'static str>,
    agents: std::collections::BTreeMap<String, AgentContractEntry>,
    prompts: Vec<String>,
    task_skeletons: Vec<String>,
    existing: Vec<String>,
    template: String,
    /// A second file, `overrides/pipelines/<name>.yml`, can patch what a
    /// tracked pipeline file says without touching the checkout — see
    /// `spoolway override contract` for the merge rule and what it may carry.
    overrides: &'static str,
}

/// Every `<name>.md` this project has written under the task-templates
/// directory, by file stem — the skeleton names that actually have a file of
/// their own, as against a pipeline whose `task_template:` falls back to
/// `default.md` with nothing written for it.
fn task_skeletons(repo: &Repo) -> Vec<String> {
    let dir = repo.task_templates_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .filter_map(|path| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
        })
        .collect();
    names.sort();
    names
}

fn build_contract(repo: &Repo, pipelines: &Pipelines) -> Contract {
    let agents = repo
        .config
        .agents
        .iter()
        .map(|(name, profile)| {
            let effort = crate::agent::adapter(&profile.kind)
                .is_some_and(|adapter| adapter.effort.is_some());
            let tier = if profile.concurrency > 0 {
                "hosted"
            } else {
                "local"
            };
            (
                name.clone(),
                AgentContractEntry {
                    kind: profile.kind.clone(),
                    tier,
                    effort,
                    concurrency: profile.concurrency,
                },
            )
        })
        .collect();

    let prompts = crate::prompt::entries(repo)
        .map(|entries| entries.into_iter().map(|e| e.name).collect())
        .unwrap_or_default();

    Contract {
        path: ".spoolway/pipelines/<name>.yml",
        keys: ContractKeys {
            pipeline: PIPELINE_KEYS,
            step: STEP_KEYS,
            refused: REFUSED_KEYS,
            reserved_ids: [
                crate::pipeline::QUEUED,
                crate::pipeline::DONE,
                crate::pipeline::PAUSED,
                crate::pipeline::HOOK_FAILED,
            ],
        },
        fields: FIELD_SENTENCES.iter().copied().collect(),
        rules: rules(),
        agents,
        prompts,
        task_skeletons: task_skeletons(repo),
        existing: pipelines.names().into_iter().map(str::to_string).collect(),
        template: template(),
        overrides: "A second file, `overrides/pipelines/<name>.yml`, can patch a step's values \
                    without touching this one — see `spoolway override contract`.",
    }
}

/// The annotated blank pipeline `template` carries — every key in
/// [`STEP_KEYS`] shown at least once, live or commented, and a real model on
/// every agent step so the file it becomes validates as written rather than
/// only once somebody has filled it in.
///
/// The model is [`crate::models::PLACEHOLDER`] on the local steps and
/// `claude-opus-5` on the hosted one, read into the string rather than typed
/// twice — the same placeholder `init` writes into a fresh project's own
/// pipelines.
fn template() -> String {
    format!(
        "# An annotated pipeline. Copy it to `.spoolway/pipelines/<name>.yml`, delete\n\
         # what this flow has no use for, and run `spoolway pipeline check`.\n\
         #\n\
         # Three things are never written here, because something else already says\n\
         # them: the name — the file name is the name, and a `name:` key is refused;\n\
         # the entry — a task starts on the first step in `steps:`; and queued, done,\n\
         # paused — the dispatcher's own states, never declared. `blocked` is the one\n\
         # exception: a pipeline may declare it to staff the step.\n\
         \n\
         # What this pipeline is for, in one sentence — read to choose between\n\
         # pipelines.\n\
         description: >-\n\
         \x20\x20One sentence on what this pipeline is for, and which tasks belong on\n\
         \x20\x20it rather than another one.\n\
         \n\
         # Which task skeleton a task queued here is written from. Defaults to this\n\
         # pipeline's own name under `.spoolway/templates/tasks/`, falling back to\n\
         # `default.md`.\n\
         # task_template: default\n\
         \n\
         # Extra folders every claude or codex step here is given, on top of\n\
         # `dispatch.add_dirs`. Comma separated; pi steps are skipped.\n\
         # add_dirs: ~/dev/notes\n\
         \n\
         steps:\n\
         \x20\x20- id: implement\n\
         \x20\x20\x20\x20description: Write the code to satisfy the task's acceptance criteria.\n\
         \x20\x20\x20\x20agent: pi                 # a profile from `[agents.*]` in config.toml\n\
         \x20\x20\x20\x20prompt: implementer       # a file under the prompts dir; defaults to the step id\n\
         \x20\x20\x20\x20model: {local_model}\n\
         \x20\x20\x20\x20# effort: high             `medium` or `high`; the kind must carry a level\n\
         \x20\x20\x20\x20# skills: a, b             invoked at the top of this step's opening prompt\n\
         \x20\x20\x20\x20# add_dirs: ~/dev/specs    extra folders for this step; refused on a pi step\n\
         \x20\x20\x20\x20# slot: false              run without consuming one of the profile's lanes\n\
         \x20\x20\x20\x20# gate: on_pass            or on_fail, always: that outcome parks on `paused` for `spoolway resume`\n\
         \x20\x20\x20\x20on_pass: review\n\
         \x20\x20\x20\x20on_fail: fix\n\
         \n\
         \x20\x20- id: review\n\
         \x20\x20\x20\x20description: Check the diff against the acceptance criteria and project standards.\n\
         \x20\x20\x20\x20agent: claude\n\
         \x20\x20\x20\x20prompt: reviewer\n\
         \x20\x20\x20\x20model: {hosted_model}\n\
         \x20\x20\x20\x20effort: high\n\
         \x20\x20\x20\x20on_pass: check\n\
         \x20\x20\x20\x20on_fail: fix\n\
         \n\
         \x20\x20- id: fix\n\
         \x20\x20\x20\x20description: Work the review's findings, and nothing else.\n\
         \x20\x20\x20\x20agent: pi\n\
         \x20\x20\x20\x20prompt: implementer\n\
         \x20\x20\x20\x20model: {local_model}\n\
         \x20\x20\x20\x20session: true\n\
         \x20\x20\x20\x20loop: 3\n\
         \x20\x20\x20\x20on_pass: review\n\
         \x20\x20\x20\x20# on_fail:                a fail with none of its own goes to `blocked`\n\
         \n\
         \x20\x20# A command step: no model, no lane, no worker slot. `run:` is what makes\n\
         \x20\x20# it one, and its exit code is the outcome — zero takes `on_pass`, anything\n\
         \x20\x20# else `on_fail`. A `run:` line names none of the six variables in\n\
         \x20\x20# `spoolway prompt contract` section 4 and no `spoolway report`, and\n\
         \x20\x20# nothing it calls reads one; any other `SPOOLWAY_` name or subcommand is\n\
         \x20\x20# legal.\n\
         \x20\x20- id: check\n\
         \x20\x20\x20\x20run: ./scripts/check.sh\n\
         \x20\x20\x20\x20# timeout: 45m             30m unless the step says otherwise\n\
         \x20\x20\x20\x20# background: true         let the task move on; its exit never moves it\n\
         \x20\x20\x20\x20# hide: false                run in a pane even when dispatch.hide_commands hides commands\n\
         \x20\x20\x20\x20# last: true                only the highest task of a chain with a last step runs it\n\
         \x20\x20\x20\x20# first: true               only a chain's declared root runs it\n\
         \x20\x20\x20\x20# serial: true              one task runs it at a time; the rest wait on the step\n\
         \x20\x20\x20\x20on_pass: done\n\
         \x20\x20\x20\x20# on_fail:                a fail with none of its own goes to `blocked`\n",
        local_model = crate::models::PLACEHOLDER,
        hosted_model = "claude-opus-5",
    )
}

/// `spoolway pipeline contract`: the whole pipeline-file format as JSON, and
/// nothing else on stdout.
pub fn pipeline_contract(repo: &Repo, pipelines: &Pipelines) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(&build_contract(repo, pipelines))?
    );
    Ok(())
}

/// `pipeline show`'s marker for a step carrying `last:` or `first:`
/// — refused together at load, so at most one ever applies. Pulled out of
/// [`show_one`] so the text is a fact `cargo test` can check without
/// capturing stdout.
fn chain_marker(step: &crate::pipeline::Step) -> &'static str {
    if step.last {
        " last-of-chain"
    } else if step.first {
        " first-of-chain"
    } else {
        ""
    }
}

fn show_one(pipeline: &Pipeline) -> Result<()> {
    println!(
        "pipeline `{}`  entry: {}{}",
        pipeline.name,
        pipeline.entry(),
        private_marker(pipeline)
    );
    if let Some(description) = &pipeline.description {
        println!("    {description}");
    }
    println!();

    for step in &pipeline.steps {
        let kind = step.kind().as_str();

        print!("  {:<10} {:<9}", step.id, kind);
        // `blocked` is never in the file the same way another step is: either
        // `Pipelines::assemble` materialised it whole from `[unattended]`, or
        // the pipeline declared an override and assemble filled in whatever
        // it left out. A reader looking at `agent=claude model=claude-opus-5`
        // has no way to tell those apart without this.
        if step.id == crate::pipeline::BLOCKED {
            let origin = if pipeline.blocked_declared {
                format!("overridden in {}.yml", pipeline.name)
            } else {
                "from config".to_string()
            };
            print!(" {origin}  ");
        }
        if let Some(agent) = &step.agent {
            print!(" agent={agent}");
            print!(" prompt={}", step.prompt_name());
            if let Some(model) = &step.model {
                print!(" model={model}");
            }
            if step.session {
                print!(" session");
            }
            if !step.slot {
                print!(" no-slot");
            }
            if step.gate.is_some() {
                print!(" human-gate");
            }
            // Same marker a command step gets below: an agent step can walk
            // most tasks past it too.
            print!("{}", chain_marker(step));
            if !step.r#loop.is_unbounded() {
                print!(" loop={}", step.r#loop.describe());
                print!(" exit={}", step.loop_exit());
            }
        }
        if step.kind() == StepKind::Command {
            // Whether the pipeline waits is the thing a reader is looking for
            // here, so it is said either way rather than only when it is true.
            match step.background {
                true => print!(" background"),
                false => print!(" waits"),
            }
            // Said only when the step sets it, like `last-of-chain` below: a
            // step that follows `dispatch.hide_commands` has nothing to
            // tell.
            if let Some(hide) = step.hide {
                print!(" hide={hide}");
            }
            // Always, and resolved rather than only when written: a reader
            // asking what stops this hanging is asking about the default as
            // much as about an override.
            print!(
                " timeout={}",
                crate::config::human_duration::format(step.command_timeout())
            );
            // The keys that make a flow read differently for two tasks on the
            // same pipeline, so a reader who does not see one here would have
            // no way to know a step they are looking at is one most tasks
            // walk straight past.
            print!("{}", chain_marker(step));
            if !step.r#loop.is_unbounded() {
                print!(" loop={}", step.r#loop.describe());
                print!(" exit={}", step.loop_exit());
            }
        }
        println!();

        if let Some(description) = &step.description {
            println!("             {description}");
        }
        if let Some(run) = &step.run {
            println!("             run: {run}");
        }
        match step.kind() {
            // `blocked` declares neither: where its pass goes is read from the
            // step the task stopped on rather than from here, and anything
            // else — a fail, a block, or a pause — parks the task on `paused`
            // instead, with the same destination waiting — none of which
            // `on_pass`/`on_fail` could say even if it did.
            _ if step.id == crate::pipeline::BLOCKED => {
                println!(
                    "             pass -> past where it blocked   fail/block/pause -> paused \
                     (same destination waiting)"
                );
            }
            _ => {
                println!(
                    "             pass -> {}   fail -> {}",
                    step.on_pass.as_deref().unwrap_or("(stays)"),
                    step.on_fail.as_deref().unwrap_or(crate::pipeline::BLOCKED)
                );
            }
        }
        println!();
    }

    Ok(())
}

/// The problem when `pipeline` names a `task_template:` whose file is not
/// there, shared by `pipeline check` and `doctor` so the two refuse the same
/// pipelines in the same words.
pub(crate) fn missing_task_template_problem(repo: &Repo, pipeline: &Pipeline) -> Option<String> {
    let named = pipeline.task_template.as_ref()?;
    if crate::task_template::exists_for(repo, pipeline) {
        return None;
    }
    let path = repo.task_templates_dir().join(format!("{named}.md"));
    Some(format!(
        "pipeline `{}` names task skeleton `{named}`, and {} is not there — write \
         it, or drop the `task_template:` to take `{}`",
        pipeline.name,
        relative(&repo.checkout, &path),
        crate::task_template::FALLBACK
    ))
}

/// The problem when a step's prompt name is an absolute path or holds a `..`
/// component. A prompt is looked up as `prompts/<name>`, so `../implementer`
/// reads a file from outside the prompts directory and still passes the
/// existence check. Shared by `pipeline check` and `doctor`.
///
/// Any `..` is refused, even one that would stay inside, such as
/// `team/../worker`: telling the two apart needs the same path arithmetic the
/// lookup itself does, and a name that needs it is better written plainly. A
/// name with a `/` and no `..`, such as `team/worker`, resolves at run time
/// and is left alone. This is not a load-time refusal either: a pipeline set
/// that fails to load stops every command, and `pipeline promote` already
/// refuses non-plain names in its own words.
pub(crate) fn prompt_name_problem(prompt: &str) -> Option<String> {
    use std::path::Component;
    let leaves = Path::new(prompt)
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir));
    leaves.then(|| {
        format!(
            "prompt `{prompt}` is an absolute path or holds `..`, which can leave the prompts \
             directory — a name is looked up beneath it, so use a name with no leading `/` \
             and no `..`"
        )
    })
}

/// Every disk-dependent problem `pipeline_check` finds in the project's own
/// loaded pipelines: an agent profile a step names but config does not
/// define or whose kind spoolway cannot launch, a task skeleton a `task_template:` names but nobody wrote, and —
/// per agent step — a prompt name that is absolute or holds `..`, a missing prompt file, a blank model, an
/// `effort:`/`session:`/`skills:` the step's agent kind cannot carry.
///
/// Runtime readiness is a project's own to answer: whether `assets/pipelines/*.yml`
/// still parses and stays neutral about Pi, model and effort choices is
/// release-time proof instead, held in `src/assets.rs`'s own tests against
/// the repository rather than any one project's config.
fn step_problems(repo: &Repo, pipelines: &Pipelines, config: &Config) -> Vec<String> {
    let mut problems = Vec::new();

    for (agent, steps) in pipelines.referenced_agents() {
        match config.agents.get(agent) {
            None => problems.push(format!(
                "agent profile `{agent}` is not defined in config, and {steps:?} run on it"
            )),
            // A profile naming a kind with no adapter row is kept by `migrate`
            // so a typo is not deleted, which leaves this check the place to
            // refuse it: the dispatcher would otherwise refuse the launch of
            // each of these steps.
            Some(profile) if crate::agent::adapter(&profile.kind).is_none() => {
                problems.push(format!(
                    "agent profile `{agent}` names kind `{}`, which spoolway cannot launch, \
                     and {steps:?} run on it — set `kind` to `pi`, `codex` or `claude`",
                    profile.kind
                ))
            }
            Some(_) => {}
        }
    }

    for pipeline in pipelines.pipelines.values() {
        // A pipeline that names no skeleton is the normal case and needs no
        // file: it takes its own name, and `default.md` answers when there is
        // nothing under it. One that names a skeleton meant that name, so a
        // file that is not there is a typo rather than an intention.
        problems.extend(missing_task_template_problem(repo, pipeline));

        for step in &pipeline.steps {
            // A command or terminal step starts no lane, so `skills:` on one
            // is written in the belief that it does something. `prompt:`,
            // `model:`, `effort:` and `session:` are refused the same way on
            // a non-agent step, but by `Pipeline::validate` — this one stays
            // here instead, so every `skills:` problem a project sees comes
            // out of the one command, in the one pass.
            if !step.skills.is_empty() && step.kind() != StepKind::Agent {
                problems.push(format!(
                    "`{}`/`{}` sets `skills:` on a {} step, which runs no model at all — \
                     delete `skills:`",
                    pipeline.name,
                    step.id,
                    step.kind().as_str()
                ));
            }

            if step.kind() != StepKind::Agent {
                continue;
            }
            // A name that leaves the directory is reported on its own, and the
            // existence check is skipped: the file it points at may well be
            // there, and "missing" would send the person to write a second one.
            // Everything below still runs, so one pass reports every problem.
            let escapes = prompt_name_problem(step.prompt_name());
            if let Some(problem) = &escapes {
                problems.push(format!("`{}`/`{}`: {problem}", pipeline.name, step.id));
            }
            let prompt = crate::prompt::path_for(repo, step.prompt_name());
            if escapes.is_none() && !prompt.exists() {
                problems.push(crate::prompt::missing_prompt_message(
                    repo,
                    pipeline.private_file.is_some(),
                    step.prompt_name(),
                    &format!("`{}`/`{}`", pipeline.name, step.id),
                    &crate::prompt::missing_prompt_fix(&repo.checkout, step.prompt_name()),
                ));
            }

            // spoolway names no model of its own: a step that names none, or
            // names blank, has nothing to launch.
            let model_is_blank = step.model.as_deref().is_some_and(|m| m.trim().is_empty());
            let model_is_missing = step.model.is_none();
            if model_is_missing || model_is_blank {
                problems.push(format!(
                    "`{}`/`{}` names no model — set `model:` on it",
                    pipeline.name, step.id
                ));
            }

            // Init writes an explicit blank so every step shows the choice a
            // person still has to make. A blank means no effort argument; it
            // is not an unsupported level on kinds without an effort flag.
            if let Some(effort) = step.effort.as_deref().filter(|e| !e.trim().is_empty()) {
                if effort.trim().eq_ignore_ascii_case("auto") {
                    problems.push(format!(
                        "`{}`/`{}` sets `effort: auto` — spoolway resolved that itself once, \
                         against sensitive paths nothing computes any more, so it is not a \
                         level any kind accepts; name a real one or drop the key",
                        pipeline.name, step.id
                    ));
                } else {
                    let carries_effort = step
                        .agent
                        .as_deref()
                        .and_then(|agent| config.agent(agent).ok())
                        .is_some_and(|profile| {
                            crate::agent::adapter(&profile.kind)
                                .is_some_and(|adapter| adapter.effort.is_some())
                        });
                    if !carries_effort {
                        problems.push(format!(
                            "`{}`/`{}` sets `effort:`, but its agent kind has no way to carry \
                             a level — some kinds spell it as a flag and some as a config \
                             override, and this one does neither",
                            pipeline.name, step.id
                        ));
                    }
                }
            }

            if step.session {
                let kind = step
                    .agent
                    .as_deref()
                    .and_then(|agent| config.agent(agent).ok())
                    .map(|profile| profile.kind.as_str());
                let resumes = kind
                    .and_then(crate::agent::adapter)
                    .is_some_and(|adapter| adapter.resumes());
                if !resumes {
                    let resuming: Vec<&str> = crate::agent::ADAPTERS
                        .iter()
                        .filter(|adapter| adapter.resumes())
                        .map(|adapter| adapter.kind)
                        .collect();
                    problems.push(format!(
                        "`{}`/`{}` sets `session:`, but its agent kind{} has no established \
                         resume flag. Kinds that resume: {}",
                        pipeline.name,
                        step.id,
                        kind.map(|k| format!(" `{k}`")).unwrap_or_default(),
                        resuming.join(", ")
                    ));
                }
            }

            if !step.skills.is_empty() {
                let kind = step
                    .agent
                    .as_deref()
                    .and_then(|agent| config.agent(agent).ok())
                    .map(|profile| profile.kind.clone());
                let loads = kind
                    .as_deref()
                    .and_then(crate::agent::adapter)
                    .is_some_and(|adapter| adapter.skills);
                // Whether the kind loads skills at all is the whole of the
                // check. The names themselves are never read off the disk:
                // spoolway can see a project's own skills and the user's, but
                // a plugin installs its skills somewhere spoolway has no way
                // to enumerate, so "in neither directory" does not mean "not
                // installed" — and refusing on it fails every pipeline that
                // names a plugin skill. The agent resolves the name at
                // launch, which is the only place it can be resolved.
                if !loads {
                    let loading: Vec<&str> = crate::agent::ADAPTERS
                        .iter()
                        .filter(|adapter| adapter.skills)
                        .map(|adapter| adapter.kind)
                        .collect();
                    problems.push(format!(
                        "`{}`/`{}` sets `skills:`, but its agent kind{} loads no skills. \
                         Kinds that load skills: {}",
                        pipeline.name,
                        step.id,
                        kind.map(|k| format!(" `{k}`")).unwrap_or_default(),
                        loading.join(", ")
                    ));
                }
            }

            // The same test `dispatch` makes before it hands a lane any
            // `add_dirs`: a kind whose launch row carries `--add-dir`. A
            // pipeline's own list skips a kind without one, but a step that
            // names its own was written in the belief that it reaches the
            // lane.
            if !step.add_dirs.is_empty() {
                let kind = step
                    .agent
                    .as_deref()
                    .and_then(|agent| config.agent(agent).ok())
                    .map(|profile| profile.kind.clone());
                let grants = kind
                    .as_deref()
                    .and_then(crate::agent::adapter)
                    .is_some_and(|adapter| adapter.args.contains(&"--add-dir"));
                if !grants {
                    problems.push(format!(
                        "`{}`/`{}` sets `add_dirs:`, but its agent kind{} has no way to grant \
                         a folder — run the step on a claude or codex profile, or drop \
                         `add_dirs:` from it",
                        pipeline.name,
                        step.id,
                        kind.map(|k| format!(" `{k}`")).unwrap_or_default(),
                    ));
                }
            }
        }
    }

    problems
}

/// Every step a task is recorded on that `pipeline` has no step for, as the
/// field that records it and the step it names.
///
/// A task can be stopped on any of four fields: `stage:` for a running one,
/// `paused_at` for a gate, `blocked_from` for a block and `parked_from` for a
/// `p` park. The reserved stages are stand-ins rather than steps, so they are
/// never reported as missing. Shared by `pipeline check` and by a reload of
/// the running dispatcher, so the two never disagree on which task an edit
/// strands.
pub(crate) fn missing_recorded_steps<'a>(
    task: &'a crate::task::Task,
    pipeline: &crate::pipeline::Pipeline,
) -> Vec<(&'static str, &'a str)> {
    [
        ("stage", Some(task.stage())),
        ("paused_at", task.front.paused_at.as_deref()),
        ("blocked_from", task.front.blocked_from.as_deref()),
        ("parked_from", task.front.parked_from.as_deref()),
    ]
    .into_iter()
    .filter_map(|(field, step)| Some((field, step?)))
    .filter(|(_, step)| !crate::pipeline::RESERVED.contains(step) && pipeline.step(step).is_none())
    .collect()
}

/// Name every live task a pipeline edit has stranded.
///
/// A deleted pipeline stops the whole dispatcher at its next start, and a
/// renamed step sends a plain `spoolway resume` of the task standing on it
/// nowhere good, so both are caught here, while the edit can still be undone.
/// Each of the four step fields is read because a task can be stopped on any
/// of them: `stage:` for a running one, `paused_at` for a gate, `blocked_from`
/// for a block and `parked_from` for a `p` park. The reserved stages are
/// stand-ins rather than steps, so they are never reported as missing.
///
/// The task's own `gate_at:` is checked too, but not as a recorded step: it
/// is the step the task is meant to stop at, so any name no step has is
/// reported, a reserved word such as `done` included. A task already at
/// `done` is past every gate and is left out.
///
/// A task whose `pipeline:` is absent is left to the dispatcher's own start
/// refusal; only a name `pipelines` lacks is reported here.
///
/// `on_branch` is set when `pipelines` came from a task's own worktree, where
/// the findings are shown as warnings. The usual cause there is a pipeline
/// added on main after that branch was cut, so a missing pipeline is worded
/// as one the branch does not have yet. A branch that itself deletes a
/// pipeline gets the same wording, because the check cannot tell the two
/// apart without reading the branch's base.
fn live_task_problems(
    tasks: &[crate::task::Task],
    pipelines: &Pipelines,
    on_branch: bool,
) -> Vec<String> {
    let mut problems = Vec::new();
    for task in tasks {
        let Some(name) = task.front.pipeline.as_deref().map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let Ok(pipeline) = pipelines.get(name) else {
            // The run holds such a task and starts every other, so the finding
            // carries the way out the held line gives, not only the fact.
            let lack = if on_branch {
                "this branch does not have yet"
            } else {
                "this project no longer defines — the run holds it; set `pipeline:` in its \
                 task file to one that exists"
            };
            problems.push(format!(
                "live task `{}` names pipeline `{name}`, which {lack}",
                task.id()
            ));
            continue;
        };
        for (field, step) in missing_recorded_steps(task, pipeline) {
            problems.push(format!(
                "live task `{}` has `{field}: {step}`, and pipeline `{}` has no such step",
                task.id(),
                pipeline.name
            ));
        }
        // `gate_at` names a step too, but the holds compare it with a step
        // id: a name no step has never matches, and a command step's exit is
        // never held, so either way the task runs past where its author
        // asked it to stop.
        if let Some(gate_at) = crate::commands::stale_gate_at(task, pipeline) {
            problems.push(crate::commands::stale_gate_note(task, pipeline, gate_at));
        }
    }
    problems
}

/// Split an old single `pipeline.yml` into one file per pipeline.
///
/// Writes what it can and *says* what it cannot: `default:` and `observer:`
/// belong in config.toml now, and rewriting somebody's config on their behalf
/// is a bigger liberty than this command needs to take. The old file is left
/// alone for the same reason — the directory wins from the moment it exists, so
/// nothing is lost by leaving it until its author has read what came out of it.
/// Validate the pipelines against the config they will actually run with.
pub fn pipeline_check(repo: &Repo, pipelines: Result<Pipelines>) -> Result<()> {
    if let Some(note) = repo.checkout_note()? {
        note.print(false)?;
    }

    // First, and ahead of the load below: a file a person broke mid-run is
    // exactly the edit a running dispatcher has not seen, and the problems
    // below describe the files, not the graph that run is routing on. Never
    // a problem itself — the edit may be right, and only waits on a restart.
    let changed = crate::pipeline_snapshot::changed_since_start(repo);
    if let Some(notice) =
        crate::pipeline_snapshot::restart_notice(&changed, "the running dispatcher")
    {
        println!("  pipelines: {notice}");
    }

    // A pipeline file that will not load does not stop this check — it is
    // reported, and nothing else is derived: there is no loaded set left to
    // check a step, a skip, or a prompt against, and the embedded samples
    // are release-time proof, not this project's own. A project carrying
    // one of the four retired step shapes — refused by name, never
    // rewritten for it — hears about every occurrence at once, across
    // every pipeline file, rather than the one `Pipelines::load` itself
    // stopped at — see `crate::pipeline::Pipelines::refusals`.
    let pipelines = match pipelines {
        Ok(pipelines) => pipelines,
        Err(err) => {
            let refusals = crate::pipeline::Pipelines::refusals(&repo.checkout);
            if refusals.is_empty() {
                println!("  problem: pipelines do not load: {err:#}");
                bail!("1 problem(s) found");
            }
            for refusal in &refusals {
                println!("  problem: {refusal}");
            }
            bail!("{} problem(s) found", refusals.len());
        }
    };
    let pipelines = &pipelines;

    pipelines.validate()?;

    // Redundant-key, gate, description and unreachable-step warnings,
    // gathered up front: they are worth a person's attention but never fail
    // this check on their own — see `Pipeline::redundant_on_fail_warnings`,
    // `Pipeline::gate_warnings`, `Pipeline::description_warnings` and
    // `Pipeline::unreachable_warnings`.
    let mut gate_warnings = Vec::new();
    for pipeline in pipelines.pipelines.values() {
        gate_warnings.extend(pipeline.redundant_on_fail_warnings());
        gate_warnings.extend(pipeline.gate_warnings());
        gate_warnings.extend(pipeline.description_warnings());
        gate_warnings.extend(pipeline.unreachable_warnings());
    }

    let mut problems = step_problems(repo, pipelines, &repo.config);

    // What the queue's other tasks say about these pipelines. Inside a task's
    // worktree the pipelines are that branch's own, cut before whatever main
    // has gained since, so a task naming a newer pipeline is most often the
    // branch being behind, and failing every task in flight whenever main
    // gains a pipeline is worse than the gap: these are warnings there. The
    // gap is that a branch which itself deletes a pipeline or renames a step
    // is only warned too. Everywhere else the same finding is a real
    // stranded task and fails. A lane in home mode is everywhere else: it
    // reads the workspace's pipelines, not its branch's.
    let on_branch = repo.checkout_in_lane_dir();
    let mut queue_findings =
        live_task_problems(&repo.tasks().unwrap_or_default(), pipelines, on_branch);

    // A queued task's own `skip:` names steps by hand — a replay's copy, or
    // one a person edited in — and a pipeline's steps can be renamed out from
    // under it. Caught here rather than only at the dispatch pass that would
    // otherwise silently do nothing with a name that never matches.
    for task in repo.tasks().unwrap_or_default() {
        if task.front.skip.is_empty() {
            continue;
        }
        let Ok(pipeline) = pipelines.for_task(&task) else {
            continue;
        };
        for step in &task.front.skip {
            if pipeline.step(step).is_none() {
                queue_findings.push(format!(
                    "task `{}` names `{step}` in `skip:`, and pipeline `{}` has no such step",
                    task.id(),
                    pipeline.name
                ));
            }
        }
    }

    // Two routine files with one id are one routine to the dispatcher, so
    // one job is skipped while the other's copy is queued, and nothing says
    // the copy came from another folder. Doctor refuses it too.
    let routines = super::routines::list_routines(repo).unwrap_or_default();
    for clash in super::routines::id_clashes(&routines) {
        problems.push(format!("routines: {}", clash.refusal(&repo.routines_dir())));
    }

    if on_branch {
        gate_warnings.extend(queue_findings);
    } else {
        problems.extend(queue_findings);
    }

    // Read the prompts against the steps that run them: these two rules are
    // facts, not opinions. One finds a prompt naming a `spoolway …` command
    // this binary does not have, checked against clap's own command tree.
    // The other finds a prompt naming a command spoolway refuses in a lane.
    // Nothing regenerates a prompt on upgrade any more, so this is the only
    // place left that catches the drift, and it fails the check rather than
    // printing beneath a green result — the alternative is a lane running a
    // command that no longer exists or is refused, twenty minutes in, in a
    // pane nobody is watching. The lint's third rule, below, reads the same
    // prompts for a restated report contract, and warns instead.
    for finding in crate::prompt::lint(repo, pipelines)? {
        problems.push(finding.render());
    }

    // A prompt naming `spoolway report` or one of its flags is a second
    // report contract shipped inside the prompt, which can contradict the
    // one spoolway injects at launch — but a prompt whose role is writing
    // *about* spoolway has a real reason to name it, and reading prose
    // cannot tell that reason from a careless restatement. Warned rather
    // than failed, on the same channel as the gate and description
    // warnings above.
    for finding in crate::prompt::lint_warnings(repo, pipelines)? {
        gate_warnings.push(finding.render());
    }

    if problems.is_empty() {
        println!(
            "{} pipeline(s) valid: {:?}, agents {:?}",
            pipelines.pipelines.len(),
            pipelines.names(),
            pipelines.referenced_agents().keys().collect::<Vec<_>>()
        );
        report_gate_warnings(&gate_warnings);
        return Ok(());
    }

    for problem in &problems {
        println!("  problem: {problem}");
    }
    report_gate_warnings(&gate_warnings);
    bail!("{} problem(s) found", problems.len())
}

/// Print the gate and description warnings `pipeline_check` gathered —
/// worth a person's attention, but never a reason this check fails.
fn report_gate_warnings(warnings: &[String]) {
    if warnings.is_empty() {
        return;
    }
    println!();
    for warning in warnings {
        println!("  warning: {warning}");
    }
}

/// `spoolway pipeline override <name> --set <step>.<key>=<value>`.
///
/// Reads the tracked pipeline from `repo.checkout` — the branch actually
/// running, same as [`pipeline_show`] and every other reader here — so a
/// step id or a key the merge would refuse is caught before anything is
/// written, by probing the exact rule [`crate::overrides::apply_step_patch`]
/// applies at load rather than a second copy of it. The one rule the command
/// adds on its own is `blocked.session=false`, which load cannot honour. The layer itself is
/// project-wide (`repo.overrides_dir()`), so a lane in any worktree sees the
/// same fork on its next pass.
pub fn pipeline_override(repo: &Repo, name: &str, set: &str) -> Result<()> {
    repo.refuse_in_lane(
        &crate::commands::refusal::PIPELINE_OVERRIDE,
        "the overrides layer",
    )?;
    if let Some(note) = repo.checkout_note()? {
        note.print(false)?;
    }
    let (step_key, raw_value) = set
        .split_once('=')
        .with_context(|| format!("`--set {set}` — expected `<step>.<key>=<value>`"))?;
    let (step_id, key) = step_key
        .split_once('.')
        .with_context(|| format!("`--set {set}` — expected `<step>.<key>=<value>`"))?;
    // Caught ahead of the probe below, whose refusal is the one a *written*
    // patch gets at load and so tells the person to run `sync`. Nothing has
    // been written here, so `sync` would have nothing to rename.
    if key == "headless" {
        bail!(
            "`--set {set}` — `headless:` is no longer a step key; use `--set \
             {step_id}.hide={raw_value}` instead"
        );
    }

    let tracked = Pipelines::load_tracked(&repo.checkout, &repo.config)
        .with_context(|| format!("reading the tracked pipeline `{name}`"))?;
    // A private pipeline is never in `tracked` — `load_tracked` never reads
    // `local/` — so it is looked up there separately before giving up. The
    // patch this writes only ever merges onto a *tracked* pipeline at load
    // (`merge_private` never applies one to a private file), so a private
    // pipeline's patch sits waiting rather than taking effect the moment
    // this command writes it — `spoolway pipeline promote` is what starts
    // it applying. `private` is kept past this match to tell that case
    // apart from a tracked one below, for the closing message.
    let private = if tracked.pipelines.contains_key(name) {
        None
    } else {
        crate::pipeline::Pipelines::private(&repo.checkout, name)?
    };
    let pipeline = match tracked.pipelines.get(name).or(private.as_ref()) {
        Some(pipeline) => pipeline,
        None => bail!("no pipeline named `{name}`"),
    };
    let step = pipeline.steps.iter().find(|s| s.id == step_id).with_context(|| {
        format!(
            "pipeline `{name}` has no step `{step_id}` — a patch may only set a value on a step \
             that already exists"
        )
    })?;

    let value: serde_norway::Value = serde_norway::from_str(raw_value)
        .with_context(|| format!("`{raw_value}` is not a value `{key}` can take"))?;

    // Refused by the exact rule the merge itself applies at load — see
    // `apply_step_patch` — so nothing it refuses can be accepted here and
    // then rejected, silently, the next time the pipelines are loaded. The
    // `session` check below is the one extra rule.
    let mut fields = serde_norway::Mapping::new();
    fields.insert(serde_norway::Value::String(key.to_string()), value.clone());
    let mut probe = step.clone();
    crate::overrides::apply_step_patch(&mut probe, &fields)
        .with_context(|| format!("`{key}` on step `{step_id}` of pipeline `{name}`"))?;
    // `apply_step_patch` keeps an unknown `gate:` so that load can refuse it
    // naming the step; refused here too, so it is never written.
    if let Some(crate::pipeline::GateOn::Other(raw)) = &probe.gate {
        bail!(
            "{} (pipeline `{name}`)",
            crate::pipeline::unknown_gate_message(step_id, raw)
        );
    }
    // The same goes for a `gate:` on a command step. Load validates the
    // patched pipeline and refuses it, which drops this step's whole patch
    // entry as ignored — every other field patched on the step with it.
    if probe.kind() == crate::pipeline::StepKind::Command && probe.gate.is_some() {
        bail!(
            "{} (pipeline `{name}`)",
            crate::pipeline::command_gate_message(step_id)
        );
    }

    // `session: false` on `blocked` cannot be told apart from the key being
    // left out, so load fills it back in from `[unattended]`. Written anyway,
    // the patch would be reported active and the lane would still start with
    // a session. Refused here until config itself says `false`.
    if step_id == crate::pipeline::BLOCKED
        && key == "session"
        && !probe.session
        && repo.config.unattended.blocked_session
    {
        bail!(
            "`session: false` on step `blocked` of pipeline `{name}` would be read as left out \
             and filled back in from `unattended.blocked_session`, which is true; set that \
             config key to false instead"
        );
    }

    // The value currently active, override already layered on included, so a
    // second `--set` on the same key shows what it is actually replacing.
    let active = Pipelines::load(&repo.checkout, &repo.config)?;
    let old = match active
        .pipelines
        .get(name)
        .and_then(|p| p.steps.iter().find(|s| s.id == step_id))
    {
        Some(step) => crate::overrides::field_display(step, key)?,
        None => String::new(),
    };
    let new = crate::overrides::field_display(&probe, key)?;

    let overrides_dir = repo.overrides_dir();
    // Held from the read of the patch to its write, so a parallel `--set` on
    // another key starts from what this one saved instead of replacing it.
    let _lock = crate::lock::EditLock::acquire(&repo.edit_lock_path())?;
    let mut patch =
        crate::overrides::read_pipeline_patch(&overrides_dir, name)?.unwrap_or_default();
    patch
        .steps
        .entry(step_id.to_string())
        .or_default()
        .insert(serde_norway::Value::String(key.to_string()), value);
    crate::overrides::write_pipeline_patch(&overrides_dir, name, &patch)?;

    let path = crate::overrides::pipeline_patch_path(&overrides_dir, name);
    println!("  wrote {}", path.display());
    println!("    {step_id}.{key}   {old} -> {new}");
    println!();
    if private.is_some() {
        println!(
            "  waiting on `spoolway pipeline promote {name}` — a private pipeline's patch only \
             starts applying once it is tracked. `spoolway override drop {name}` to clear it."
        );
    } else {
        println!(
            "  a running dispatcher uses it once restarted, as with an edit to the pipeline file. \
             `spoolway override drop {name}` to clear it."
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// `pipeline copy`, `prompt copy`, `pipeline rename` and `pipeline promote` —
// the private layer's own write commands, see `crate::local`. `copy` starts a
// private pipeline or prompt from one that already exists, tracked or
// private; `promote` is its reverse, moving a private pipeline — the private
// prompts it names and its own private skeleton — into the tracked control
// plane. `copy` and `promote` refuse a clash rather than silently shadow or
// overwrite a file. `rename` is what settles one that already exists: a
// private pipeline whose name a tracked file also holds is renamed, and the
// tasks and jobs naming it follow.
// ---------------------------------------------------------------------------

/// Extensions [`crate::pipeline::Pipelines::dir_in`]'s own directory accepts
/// for a pipeline file — `.yml` first, `.yaml` for a project that wrote
/// that instead — the same two [`crate::pipeline`]'s own `read_pipeline_dir`
/// reads, so a `.yaml` pipeline is found, and clashed against, the way
/// `merge_private` already treats it.
const PIPELINE_EXTS: &[&str] = &["yml", "yaml"];

/// The first of `dir/<name>.yml` and `dir/<name>.yaml` that exists, or
/// `None` with neither.
pub(crate) fn pipeline_file_in(dir: &Path, name: &str) -> Option<PathBuf> {
    PIPELINE_EXTS
        .iter()
        .map(|ext| dir.join(format!("{name}.{ext}")))
        .find(|path| path.is_file())
}

/// Where `pipeline copy` and `prompt copy` write: `local/pipelines/`,
/// `local/prompts/` and `local/templates/tasks/` in repo mode, or the
/// tracked directories themselves in home mode, where
/// [`crate::config::setup_dir_in`] already resolves those to the
/// workspace's own `config/` — the whole setup there being private already,
/// there is no second private layer to add. See [`crate::local`].
fn copy_target_dirs(repo: &Repo) -> (PathBuf, PathBuf) {
    if crate::local::is_repo_mode(&repo.checkout) {
        let local = repo.local_dir();
        (
            crate::local::pipelines_dir(&local),
            crate::local::task_templates_dir(&local),
        )
    } else {
        (Pipelines::dir_in(&repo.checkout), repo.task_templates_dir())
    }
}

/// Refuses `pipeline copy`, `prompt copy` and `pipeline rename` in a lane,
/// naming what each would have written or changed: `local/` in repo mode,
/// the workspace's own setup folders in home mode, the same split
/// [`copy_target_dirs`] draws.
fn refuse_copy_in_lane(repo: &Repo, command: &crate::commands::LaneRefusal) -> Result<()> {
    let owner = if crate::local::is_repo_mode(&repo.checkout) {
        "the private `local/` folder"
    } else {
        "this workspace's setup"
    };
    repo.refuse_in_lane(command, owner)
}

/// Where `prompt copy <from> <to>` writes: `local/prompts/<to>/PROMPT.md`
/// in repo mode, or the tracked directory shape itself in home mode —
/// [`crate::prompt::directory_form`], never `repo.prompts_dir().join(…)`
/// built by hand, which
/// `commands::tests::nothing_builds_a_prompt_path_except_the_one_function_that_should`
/// refuses outright.
fn prompt_copy_dest(repo: &Repo, to: &str) -> PathBuf {
    if crate::local::is_repo_mode(&repo.checkout) {
        crate::local::prompts_dir(&repo.local_dir())
            .join(to)
            .join(crate::assets::PROMPT_FILE)
    } else {
        crate::prompt::directory_form(repo, to)
    }
}

/// Refuse `name` as a destination that already names a pipeline — tracked in
/// either the checkout a lane runs from or the main checkout, or private,
/// `.yml` or `.yaml`. `arg` is the argument the person typed it as, `<to>`
/// for `pipeline copy` and `<new>` for `pipeline rename`, so the advice to
/// choose another names an argument that command has.
///
/// A linked worktree reads the same private `local/` as the main checkout,
/// but its own tracked `.spoolway/` can sit on an older or newer branch.
/// Commands run in the main checkout, and the dispatcher, load the main
/// checkout's tracked files, so a private name clashing with them breaks
/// those — even though the worktree this copy runs in reads its own tracked
/// files and may not have the clashing commit at all. For example: `extra`
/// committed to `.spoolway/pipelines/` on `main`, then `pipeline copy
/// default extra` run from a worktree that has never fetched that commit.
fn refuse_pipeline_clash(repo: &Repo, name: &str, arg: &str) -> Result<()> {
    if let Some(path) = pipeline_file_in(&Pipelines::dir_in(&repo.checkout), name)
        .or_else(|| pipeline_file_in(&Pipelines::dir_in(&repo.root), name))
    {
        bail!(
            "`{name}` already exists — {} — see `spoolway pipeline list` and choose a \
             different `{arg}`",
            path.display()
        );
    }
    if crate::local::is_repo_mode(&repo.checkout)
        && let Some(path) = pipeline_file_in(&crate::local::pipelines_dir(&repo.local_dir()), name)
    {
        bail!(
            "`{name}` already exists — {} — see `spoolway pipeline list` and choose a \
             different `{arg}`",
            path.display()
        );
    }
    Ok(())
}

/// Where the tracked `<name>.md` skeleton lives for `root` — [`Repo`]'s own
/// `task_templates_dir`, resolved from a bare checkout path for the second
/// checkout `refuse_skeleton_clash` has to check (the main checkout) with no
/// second `Repo` to build for it.
fn tracked_skeleton_path_in(root: &Path, name: &str) -> PathBuf {
    crate::config::under_setup(
        &crate::config::setup_dir_in(root),
        crate::config::TASK_TEMPLATES_DIR,
    )
    .join(format!("{name}.md"))
}

/// Refuse `name` as a destination whose skeleton already exists — tracked
/// `<name>.md`, checked in both the checkout a lane runs from and the main
/// checkout (see [`refuse_pipeline_clash`] for why), or, in repo mode, a
/// private `local/templates/tasks/<name>.md` — the clash
/// `refuse_pipeline_clash` cannot see, since a skeleton is a file of its own
/// that can exist with no pipeline of that name at all (the task's own
/// repro: `echo MINE > local/templates/tasks/foo.md` with no `foo` pipeline
/// anywhere). Checked before `pipeline_copy` writes anything, so a person's
/// skeleton is never silently replaced. `arg` is as for
/// [`refuse_pipeline_clash`].
fn refuse_skeleton_clash(repo: &Repo, name: &str, arg: &str) -> Result<()> {
    let tracked = repo.task_templates_dir().join(format!("{name}.md"));
    let tracked = if tracked.is_file() {
        Some(tracked)
    } else {
        let root_tracked = tracked_skeleton_path_in(&repo.root, name);
        root_tracked.is_file().then_some(root_tracked)
    };
    if let Some(tracked) = tracked {
        bail!(
            "a skeleton for `{name}` already exists — {} — choose a different `{arg}`",
            tracked.display()
        );
    }
    if crate::local::is_repo_mode(&repo.checkout) {
        let private =
            crate::local::task_templates_dir(&repo.local_dir()).join(format!("{name}.md"));
        if private.is_file() {
            bail!(
                "a skeleton for `{name}` already exists — {} — choose a different `{arg}`",
                private.display()
            );
        }
    }
    Ok(())
}

/// [`crate::prompt::path_for_tracked`], resolved from a bare checkout path
/// rather than a [`Repo`] — for the second checkout `refuse_prompt_clash`
/// has to check (the main checkout) with no second `Repo` to build for it.
/// Nested shape first, falling back to the legacy flat `<name>.md`, same
/// order as `path_for_tracked` itself.
fn tracked_prompt_path_in(root: &Path, name: &str) -> PathBuf {
    let nested = crate::prompt::directory_form_in(root, name);
    if nested.is_file() {
        return nested;
    }
    crate::config::under_setup(
        &crate::config::setup_dir_in(root),
        crate::config::PROMPTS_DIR,
    )
    .join(format!("{name}.md"))
}

/// Refuse `name` as a `<to>` that already names a prompt — tracked (nested
/// or the legacy flat shape, same as [`crate::prompt::path_for_tracked`]),
/// checked in both the checkout a lane runs from and the main checkout (see
/// [`refuse_pipeline_clash`] for why), or private.
fn refuse_prompt_clash(repo: &Repo, name: &str) -> Result<()> {
    let tracked = crate::prompt::path_for_tracked(repo, name);
    let tracked = if tracked.is_file() {
        Some(tracked)
    } else {
        let root_tracked = tracked_prompt_path_in(&repo.root, name);
        root_tracked.is_file().then_some(root_tracked)
    };
    if let Some(tracked) = tracked {
        bail!(
            "`{name}` already exists — {} — see `spoolway prompt list` and choose a different \
             `<to>`",
            tracked.display()
        );
    }
    if crate::local::is_repo_mode(&repo.checkout) {
        let private = crate::local::prompts_dir(&repo.local_dir())
            .join(name)
            .join(crate::assets::PROMPT_FILE);
        if private.is_file() {
            bail!(
                "`{name}` already exists — {} — see `spoolway prompt list` and choose a \
                 different `<to>`",
                private.display()
            );
        }
    }
    Ok(())
}

/// The `wrote    <path>` lines `pipeline copy` and `prompt copy` print, `~`
/// standing in for home — both write under a project's home (`local/`) or a
/// home-mode workspace's own folder, never inside the checkout, so
/// [`crate::fmt::relative`] (repo-relative) would only draw a `../..`
/// nobody wants to read; [`crate::repo::shorten_home`] is the same shortening
/// the `checkout:` note itself uses.
fn print_wrote(json: bool, paths: &[&Path]) -> Result<()> {
    if json {
        let payload = serde_json::json!({
            "wrote": paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    for path in paths {
        println!("{:<9}{}", "wrote", crate::repo::shorten_home(path));
    }
    Ok(())
}

/// `spoolway pipeline copy <from> <to>`.
///
/// `from` may be tracked or already private — the tracked directory checked
/// first, the private one only once that is confirmed absent, the same
/// order every other private-layer reader in this project uses. The
/// skeleton copied alongside it is whatever
/// [`crate::task_template::resolve_for`] would hand a task queued on `from`
/// right now, following the identical fallback chain a queued task gets —
/// `from`'s own file if it has one, down to the built-in — so a pipeline
/// copied from one with no skeleton of its own still gets a real file to
/// diverge from, not an empty one.
///
/// Only a `from` with no `task_template:` of its own gets a skeleton
/// written, as `<to>.md` — the name its copy resolves through once it takes
/// `to`'s identity. `raw` is copied byte for byte, so a `from` that names an
/// explicit `task_template:` leaves the copy naming that identical skeleton:
/// the two share it, exactly as the YAML says, and nothing is written —
/// `<to>.md` would be a file neither reads, and rewriting the shared file
/// would change what `from` reads too.
pub fn pipeline_copy(repo: &Repo, from: &str, to: &str, json: bool) -> Result<()> {
    refuse_copy_in_lane(repo, &crate::commands::refusal::PIPELINE_COPY)?;
    if let Some(note) = repo.checkout_note()? {
        note.print(json)?;
    }

    // Caught before `from` is ever looked up or `to` ever joined onto a
    // directory — see `crate::local::refuse_unless_plain_name`.
    crate::local::refuse_unless_plain_name("pipeline", from)?;
    crate::local::refuse_unless_plain_name("pipeline", to)?;

    let source = pipeline_file_in(&Pipelines::dir_in(&repo.checkout), from)
        .or_else(|| {
            crate::local::is_repo_mode(&repo.checkout)
                .then(|| pipeline_file_in(&crate::local::pipelines_dir(&repo.local_dir()), from))
                .flatten()
        })
        .with_context(|| format!("no pipeline named `{from}` — see `spoolway pipeline list`"))?;
    let raw = std::fs::read_to_string(&source)
        .with_context(|| format!("reading {}", source.display()))?;
    // Unchecked, the same trust level `Pipelines::load` itself gives every
    // file before `assemble`/`validate` run on the whole set — read only
    // for `task_template:`, never run, so an unrelated broken pipeline file
    // elsewhere must not stop this copy the way loading the full set would.
    let from_pipeline = crate::pipeline::parse_unchecked(from, &raw)
        .with_context(|| format!("parsing {}", source.display()))?;

    // An explicit `task_template:` is shared, not copied — see the doc
    // comment above.
    let shares_skeleton = from_pipeline.task_template.is_some();

    refuse_pipeline_clash(repo, to, "<to>")?;
    if !shares_skeleton {
        refuse_skeleton_clash(repo, to, "<to>")?;
    }

    let (pipelines_dir, templates_dir) = copy_target_dirs(repo);
    let pipeline_dest = pipelines_dir.join(format!("{to}.yml"));
    write_atomic(&pipeline_dest, &raw)?;
    if shares_skeleton {
        return print_wrote(json, &[&pipeline_dest]);
    }

    let skeleton = crate::task_template::resolve_for(repo, &from_pipeline);
    let skeleton_dest = templates_dir.join(format!("{to}.md"));
    write_atomic(&skeleton_dest, &skeleton)?;

    print_wrote(json, &[&pipeline_dest, &skeleton_dest])
}

/// The stages a task can sit on while its pipeline's file is renamed under
/// it: waiting in the queue, stopped for a person, or finished. Any other
/// stage is a step, and a lane or a command run is working it.
///
/// `paused` and `blocked` do not mean nothing is alive: a lane parked
/// mid-turn can still report. The move is safe all the same, because it is
/// made under the task's lock and a report rereads the task under that lock,
/// so it finds the same steps under the new name. `done` is here because the
/// dispatcher archives a finished task only after it has routed it, so a task
/// that finished just before a clash appeared still sits in the queue naming
/// the pipeline, and nothing will run for it again.
const STILL_STAGES: &[&str] = &[
    crate::pipeline::QUEUED,
    crate::pipeline::PAUSED,
    crate::pipeline::BLOCKED,
    crate::pipeline::HOOK_FAILED,
    crate::pipeline::DONE,
];

/// `spoolway pipeline rename <old> <new>`.
///
/// Renames the private file `local/pipelines/<old>.yml` and moves everything
/// naming `<old>` onto `<new>`: the tasks in the queue, the tasks drafted in
/// `pending/`, and the jobs in the user's own `jobs.toml`. This is how a name
/// clash with a tracked pipeline is settled: the tracked pipeline keeps the
/// name, and whatever was queued on the private one follows its pipeline, so
/// each keeps the steps it was queued with. Left behind, a task or a job
/// would silently run the tracked pipeline's steps under the old name.
///
/// Only a private pipeline can be renamed. A tracked one is shared with the
/// whole team, and renaming it here would break every other checkout. For the
/// same reason a job in the tracked `.spoolway/jobs.toml` is named in the
/// output but left alone.
///
/// A task on a step may have a lane or a command run working it, and its file
/// is rewritten by that run's own report. So nothing is changed while one
/// task naming `<old>` is on a step. A queue or pending file that will not
/// parse, and might name `<old>`, stops the rename the same way, since it
/// can be neither moved nor skipped safely.
///
/// The tasks, drafts and jobs are moved before the pipeline file. Until the
/// file is renamed the clash holds `<old>`, so a rename that stops half way
/// leaves the moved ones on a name nothing runs and the rest held, never on
/// the tracked pipeline's steps. If anything cannot be moved, the file stays
/// where it is, the error names each one with the line that moves it by
/// hand, and running the command again picks up from there. The task's
/// skeleton, `<old>.md` under `local/templates/tasks/`, is the file a
/// pipeline with no `task_template:` of its own resolves by name, so it moves
/// with the pipeline.
pub fn pipeline_rename(repo: &Repo, old: &str, new: &str, json: bool) -> Result<()> {
    refuse_copy_in_lane(repo, &crate::commands::refusal::PIPELINE_RENAME)?;
    if let Some(note) = repo.checkout_note()? {
        note.print(json)?;
    }
    crate::local::refuse_unless_plain_name("pipeline", old)?;
    crate::local::refuse_unless_plain_name("pipeline", new)?;

    if !crate::local::is_repo_mode(&repo.checkout) {
        bail!(
            "`pipeline rename` renames a private pipeline under `local/pipelines/`, and this \
             workspace keeps its whole setup private, so no pipeline name here can clash with a \
             tracked one. Rename the file in {} by hand if you want another name.",
            Pipelines::dir_in(&repo.checkout).display()
        );
    }

    let local_pipelines = crate::local::pipelines_dir(&repo.local_dir());
    let source = pipeline_file_in(&local_pipelines, old).with_context(|| {
        format!(
            "no private pipeline named `{old}` in {} — only a private pipeline can be renamed; \
             see `spoolway pipeline list`",
            local_pipelines.display()
        )
    })?;
    refuse_pipeline_clash(repo, new, "<new>")?;

    let raw = std::fs::read_to_string(&source)
        .with_context(|| format!("reading {}", source.display()))?;
    let pipeline = crate::pipeline::parse_unchecked(old, &raw)
        .with_context(|| format!("parsing {}", source.display()))?;

    let skeleton_from =
        crate::local::task_templates_dir(&repo.local_dir()).join(format!("{old}.md"));
    let moves_skeleton = pipeline.task_template.is_none() && skeleton_from.is_file();
    if moves_skeleton {
        refuse_skeleton_clash(repo, new, "<new>")?;
    }

    // Everything that names `old` is found, and everything that blocks the
    // rename is refused, before the first file is touched.
    let (tasks, problems) = repo.tasks_and_problems()?;
    let pending = super::pending::files_naming_pipeline(&repo.pending_dir(), old)?;
    let unreadable: Vec<&Path> = problems
        .iter()
        .map(|problem| problem.path.as_path())
        .filter(|path| super::pending::unparsed_file_may_name_pipeline(path, old))
        .chain(pending.unparsed.iter().map(PathBuf::as_path))
        .collect();
    if !unreadable.is_empty() {
        let files: Vec<String> = unreadable
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        bail!(
            "did not rename `{old}`: {} cannot be read as a task and may name it, so it would \
             keep the old name and run the tracked pipeline's steps. Mend or remove it, then \
             run this again. Nothing was changed.",
            files.join(", ")
        );
    }
    let on_it: Vec<&crate::task::Task> = tasks
        .iter()
        .filter(|task| task.front.pipeline.as_deref().map(str::trim) == Some(old))
        .collect();
    let running: Vec<String> = on_it
        .iter()
        .filter(|task| !STILL_STAGES.contains(&task.stage()))
        .map(|task| format!("`{}` (at `{}`)", task.id(), task.stage()))
        .collect();
    if !running.is_empty() {
        bail!(
            "did not rename `{old}`: task {} is on a step of it, and a lane may be working it \
             now. Let it finish, or stop it, then run this again. Nothing was changed.",
            running.join(", ")
        );
    }
    let jobs = crate::jobs::load(repo).with_context(|| {
        format!(
            "did not rename `{old}`: a job store cannot be read, so the jobs naming it cannot be \
             found. Mend it (see `spoolway doctor`), then run this again. Nothing was changed"
        )
    })?;
    let (own_jobs, shared_jobs): (Vec<&crate::jobs::Job>, Vec<&crate::jobs::Job>) = jobs
        .iter()
        .filter(|job| job.spec.pipeline.trim() == old)
        .partition(|job| job.scope == crate::jobs::Scope::User);

    // Reread under each task's own lock: a task that moved onto a step since
    // the check above is left alone and named, not rewritten under a lane.
    let mut moved = Vec::new();
    let mut moved_pending = Vec::new();
    let mut moved_jobs = Vec::new();
    let mut stuck = Vec::new();
    for listed in &on_it {
        let id = listed.id();
        let lock = crate::lock::TaskLock::acquire(&repo.task_lock_file(id));
        let moved_one = lock.and_then(|_lock| {
            let mut task = repo.task(id)?;
            if task.front.pipeline.as_deref().map(str::trim) != Some(old) {
                return Ok(false);
            }
            if !STILL_STAGES.contains(&task.stage()) {
                bail!("moved onto the step `{}` meanwhile", task.stage());
            }
            task.front.pipeline = Some(new.to_string());
            task.save()?;
            Ok(true)
        });
        match moved_one {
            Ok(true) => moved.push(id.to_string()),
            Ok(false) => {}
            Err(err) => stuck.push(format!(
                "task `{id}` ({err:#}) — set `pipeline: {new}` in its file when it can be \
                 changed"
            )),
        }
    }
    for path in &pending.parsed {
        let name = path.display().to_string();
        let rewritten = std::fs::read_to_string(path)
            .with_context(|| format!("reading {name}"))
            .map(|doc| super::queue::with_frontmatter_field(&doc, "pipeline", new))
            .and_then(|doc| crate::task::write_atomic(path, doc));
        match rewritten {
            Ok(()) => moved_pending.push(name),
            Err(err) => stuck.push(format!(
                "drafted task {name} ({err:#}) — set `pipeline: {new}` in it"
            )),
        }
    }
    for job in &own_jobs {
        let spec = crate::jobs::JobSpec {
            pipeline: new.to_string(),
            ..job.spec.clone()
        };
        match crate::jobs::write(repo, job.scope, &job.name, &spec) {
            Ok(()) => moved_jobs.push(job.name.clone()),
            Err(err) => stuck.push(format!(
                "job `{}` ({err:#}) — set `pipeline = \"{new}\"` in {}",
                job.name,
                job.source.display()
            )),
        }
    }
    if !stuck.is_empty() {
        bail!(
            "did not finish renaming `{old}`: {}. The private file keeps the name `{old}`, so \
             what was left on it still means the private pipeline, or stays held while the \
             clash lasts; none of it runs the tracked pipeline's steps. What already moved ({} in \
             all) stays on `{new}`. Run this again once these are settled.",
            stuck.join("; "),
            moved.len() + moved_pending.len() + moved_jobs.len()
        );
    }

    let ext = source
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("yml");
    let dest = local_pipelines.join(format!("{new}.{ext}"));
    std::fs::rename(&source, &dest).with_context(|| {
        format!(
            "renaming {} to {} — what named `{old}` is already on `{new}`; rename the file by \
             hand",
            source.display(),
            dest.display()
        )
    })?;
    if moves_skeleton {
        let skeleton_to =
            crate::local::task_templates_dir(&repo.local_dir()).join(format!("{new}.md"));
        std::fs::rename(&skeleton_from, &skeleton_to).with_context(|| {
            format!(
                "renaming {} to {} — the pipeline file is already renamed; move the skeleton by \
                 hand",
                skeleton_from.display(),
                skeleton_to.display()
            )
        })?;
    }

    let dispatching = crate::lock::Lock::holder(&repo.lock_file())?;
    let shared: Vec<&str> = shared_jobs.iter().map(|job| job.name.as_str()).collect();
    if json {
        let payload = rename_json(&source, &dest, &moved, &moved_pending, &moved_jobs, &shared);
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        let name = |path: &Path| {
            format!(
                "local/pipelines/{}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )
        };
        println!("renamed {} → {}", name(&source), name(&dest));
        match moved.len() {
            0 => println!("moved no task: none was queued on `{old}`"),
            1 => println!("moved 1 queued task onto `{new}`: {}", moved[0]),
            n => println!("moved {n} queued tasks onto `{new}`: {}", moved.join(", ")),
        }
        if !moved_pending.is_empty() {
            println!(
                "moved {} drafted task{} onto `{new}`: {}",
                moved_pending.len(),
                if moved_pending.len() == 1 { "" } else { "s" },
                moved_pending.join(", ")
            );
        }
        if !moved_jobs.is_empty() {
            println!(
                "moved {} job{} onto `{new}`: {}",
                moved_jobs.len(),
                if moved_jobs.len() == 1 { "" } else { "s" },
                moved_jobs.join(", ")
            );
        }
        if !shared.is_empty() {
            println!(
                "left the tracked job{} {} on `{old}`: the file is shared with the team, so \
                 change `pipeline` in it yourself if {} meant the private one",
                if shared.len() == 1 { "" } else { "s" },
                shared.join(", "),
                if shared.len() == 1 { "it" } else { "they" }
            );
        }
        if let Some(pid) = dispatching {
            println!(
                "the running dispatcher (pid {pid}) loaded the old name; restart it to run \
                 `{new}`"
            );
        }
    }
    Ok(())
}

/// The `--json` payload of `pipeline rename`: the two paths, then what moved
/// onto the new name, by kind, and the tracked jobs left alone because their
/// file is shared. Scripts read these keys, so a new kind of thing that
/// follows the rename gets a key of its own.
fn rename_json(
    from: &Path,
    to: &Path,
    moved: &[String],
    moved_pending: &[String],
    moved_jobs: &[String],
    shared_jobs_left: &[&str],
) -> serde_json::Value {
    serde_json::json!({
        "renamed": {
            "from": from.display().to_string(),
            "to": to.display().to_string(),
        },
        "moved": moved,
        "moved_pending": moved_pending,
        "moved_jobs": moved_jobs,
        "shared_jobs_left": shared_jobs_left,
    })
}

/// `spoolway prompt copy <from> <to>`.
///
/// Locates the tracked or already-private source the same way
/// `commands::prompt_override` forks a tracked prompt into the patch layer —
/// never through [`crate::prompt::path_for`], which would also consult the
/// override layer, a different question from "what does `from` name,
/// tracked or private" this command answers. For the nested shape it then
/// copies the whole prompt folder the source's `PROMPT.md` sits in —
/// `assets/` included, the same as [`pipeline_promote`] moves a prompt
/// whole; the legacy flat `<name>.md` shape has no folder of its own, so it
/// is copied as the single file it is.
pub fn prompt_copy(repo: &Repo, from: &str, to: &str, json: bool) -> Result<()> {
    refuse_copy_in_lane(repo, &crate::commands::refusal::PROMPT_COPY)?;
    if let Some(note) = repo.checkout_note()? {
        note.print(json)?;
    }

    // Caught before `from` is ever looked up or `to` ever joined onto a
    // directory — see `crate::local::refuse_unless_plain_name`.
    crate::local::refuse_unless_plain_name("prompt", from)?;
    crate::local::refuse_unless_plain_name("prompt", to)?;

    let tracked = crate::prompt::path_for_tracked(repo, from);
    let source = if tracked.is_file() {
        tracked
    } else if crate::local::is_repo_mode(&repo.checkout) {
        let private = crate::local::prompts_dir(&repo.local_dir())
            .join(from)
            .join(crate::assets::PROMPT_FILE);
        if !private.is_file() {
            bail!("no prompt named `{from}` — see `spoolway prompt list`");
        }
        private
    } else {
        bail!("no prompt named `{from}` — see `spoolway prompt list`");
    };

    refuse_prompt_clash(repo, to)?;

    let dest = prompt_copy_dest(repo, to);
    // `source` is `PROMPT.md` itself. In the nested shape that file sits in
    // a folder of its own — `assets/` included, the archivist prompt's own
    // folder being the case that matters — so the whole folder is copied,
    // the way `pipeline_promote` already moves a prompt whole rather than
    // just its `PROMPT.md`. The legacy flat `<name>.md` shape has no folder
    // of its own; it is still copied as the one file it is.
    if source.file_name().and_then(|n| n.to_str()) == Some(crate::assets::PROMPT_FILE) {
        let source_dir = source
            .parent()
            .with_context(|| format!("resolving the folder holding {}", source.display()))?;
        // Refused here, before anything is written — `copy_dir_all` cannot
        // copy a symlinked directory correctly (it hands a symlink to
        // `std::fs::copy`, which errors out on one pointing at a
        // directory), and failing partway would leave a half-written
        // `local/prompts/<to>/`, with a retry then refused by
        // `refuse_prompt_clash` as a clash with the very files this copy
        // failed to finish writing. The same guard `pipeline_promote` runs
        // on a private prompt folder before moving it.
        if dir_contains_symlinked_directory(source_dir)
            .with_context(|| format!("checking {} for symlinks", source_dir.display()))?
        {
            bail!(
                "`{from}` holds a symlinked directory — {} — prompt copy cannot copy it; move \
                 the symlink's target in by hand first",
                source_dir.display()
            );
        }
        let dest_dir = dest
            .parent()
            .with_context(|| format!("resolving the folder holding {}", dest.display()))?;
        let mut written = copy_dir_all(source_dir, dest_dir)?;
        written.sort();
        return print_wrote(
            json,
            &written.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
        );
    }

    let body = std::fs::read_to_string(&source)
        .with_context(|| format!("reading {}", source.display()))?;
    write_atomic(&dest, &body)?;

    print_wrote(json, &[&dest])
}

/// One file or directory `pipeline promote` moved.
struct Moved {
    from: PathBuf,
    to: PathBuf,
    dir: bool,
}

/// Copy `from`'s whole text to `to` — a copy built from a read and an
/// atomic write rather than [`std::fs::copy`], so a reader never sees a
/// half-written `to`, and rather than [`std::fs::rename`], because `from`
/// (under a project's home) and `to` (under the checkout) are not
/// guaranteed to share a filesystem, and `rename` refuses across one.
///
/// This only copies — it never touches `from`. [`pipeline_promote`] runs
/// every item's copy first and only deletes the private sources once every
/// one of them has landed, so a copy failing partway through only ever has
/// to remove the copies already made ([`undo_copy`]) — the private sources
/// are all still there. A *delete* failing later is a different case,
/// handled with [`undo_delete`]: by then some private sources are already
/// gone, and those have to be restored from their own tracked copy before
/// that copy, too, can be removed.
fn copy_file(from: &Path, to: &Path) -> Result<()> {
    let body = std::fs::read(from).with_context(|| format!("reading {}", from.display()))?;
    write_atomic(to, body)
}

/// A plain recursive copy, every file under `from` landing at the same
/// relative path under `to`, handing back every plain file it wrote —
/// `to`'s own path for each one, `assets/` included — so a caller like
/// [`prompt_copy`] can report every file it copies rather than only the
/// top-level folder.
fn copy_dir_all(from: &Path, to: &Path) -> Result<Vec<PathBuf>> {
    let mut written = Vec::new();
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    for entry in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let entry = entry.with_context(|| format!("reading {}", from.display()))?;
        let dest = to.join(entry.file_name());
        if entry
            .file_type()
            .with_context(|| format!("reading {}", entry.path().display()))?
            .is_dir()
        {
            written.extend(copy_dir_all(&entry.path(), &dest)?);
        } else {
            std::fs::copy(entry.path(), &dest).with_context(|| {
                format!("copying {} to {}", entry.path().display(), dest.display())
            })?;
            written.push(dest);
        }
    }
    Ok(written)
}

/// Whether `dir`, or anything nested under it, holds a symlink that points
/// at a directory — or at nothing at all.
///
/// `copy_dir_all` walks a directory with [`std::fs::read_dir`] and, for
/// anything that is not itself a directory, hands it to [`std::fs::copy`].
/// That call follows a symlink to a regular file and copies its contents
/// correctly, so a plain file symlink is left for it to handle exactly as
/// before this check existed — this is not the "changing what promote
/// moves" the task ruled out. A symlink to a directory is different:
/// `std::fs::copy` cannot copy a directory at all, and fails partway
/// through a copy that `pipeline_promote` has otherwise already committed
/// to. A dangling symlink fails the same way, with nothing to follow to
/// find out it would have been a problem. Both are checked up front, before
/// the plan is executed at all, so a prompt folder holding one is refused
/// outright rather than copied halfway.
fn dir_contains_symlinked_directory(dir: &Path) -> Result<bool> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
        let file_type = entry
            .file_type()
            .with_context(|| format!("reading {}", entry.path().display()))?;
        if file_type.is_symlink() {
            // `metadata` (unlike the `symlink_metadata` that `file_type`
            // above already reads) follows the link. `is_dir()` false here
            // also covers a dangling symlink, where `metadata` errors out —
            // treated the same as a directory target, since there is
            // nothing for `std::fs::copy` to copy either way.
            let points_at_dir = std::fs::metadata(entry.path())
                .map(|meta| meta.is_dir())
                .unwrap_or(true);
            if points_at_dir {
                return Ok(true);
            }
            continue;
        }
        if file_type.is_dir() && dir_contains_symlinked_directory(&entry.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Copy a [`Moved`] plan item forward, directory or plain file alike.
///
/// `pipeline_promote` moves whole prompt and pipeline files as one step in
/// its own plan and reports that step, not each file beneath it, so the
/// per-file list [`copy_dir_all`] hands back is dropped here.
fn copy_item(item: &Moved) -> Result<()> {
    if item.dir {
        copy_dir_all(&item.from, &item.to)?;
        Ok(())
    } else {
        copy_file(&item.from, &item.to)
    }
}

/// Remove a plan item's private source, once its copy has already landed —
/// the second half of a move.
fn delete_source(item: &Moved) -> Result<()> {
    if item.dir {
        std::fs::remove_dir_all(&item.from)
            .with_context(|| format!("removing {}", item.from.display()))
    } else {
        std::fs::remove_file(&item.from)
            .with_context(|| format!("removing {}", item.from.display()))
    }
}

/// Undo a copy already made — removes `item.to`, leaving `item.from`
/// untouched. Used to roll back the copies a failed promote already wrote,
/// so a part that finished is not left behind by a part that did not.
fn undo_copy(item: &Moved) -> Result<()> {
    if !item.to.exists() {
        return Ok(());
    }
    if item.dir {
        std::fs::remove_dir_all(&item.to).with_context(|| format!("removing {}", item.to.display()))
    } else {
        std::fs::remove_file(&item.to).with_context(|| format!("removing {}", item.to.display()))
    }
}

/// Undo a delete — copies back from `item.to` whatever [`delete_source`]
/// actually removed from `item.from`, and nothing else.
///
/// Only what is missing is written. A delete that failed may have removed
/// nothing at all: with `local/pipelines` read-only, `remove_file` on the
/// pipeline file fails and leaves it in place. Re-copying it anyway wrote a
/// temporary file into that same read-only folder, failed, and stopped the
/// rollback with tracked copies left beside the private ones — the clash
/// that breaks every command (seen in review, 2026-10-01). A file still
/// present is intact, because `remove_file` removes a file whole or not at
/// all.
fn undo_delete(item: &Moved) -> Result<()> {
    if item.dir {
        restore_missing(&item.to, &item.from)
    } else if item.from.symlink_metadata().is_ok() {
        Ok(())
    } else {
        copy_file(&item.to, &item.from)
    }
}

/// Copy every file under `from` that is missing at the same relative path
/// under `to`, leaving the ones already there alone — [`undo_delete`]'s
/// half for a directory that `remove_dir_all` only partly removed.
fn restore_missing(from: &Path, to: &Path) -> Result<()> {
    if !to.is_dir() {
        std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    }
    for entry in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let entry = entry.with_context(|| format!("reading {}", from.display()))?;
        let dest = to.join(entry.file_name());
        if entry
            .file_type()
            .with_context(|| format!("reading {}", entry.path().display()))?
            .is_dir()
        {
            restore_missing(&entry.path(), &dest)?;
        } else if dest.symlink_metadata().is_err() {
            std::fs::copy(entry.path(), &dest).with_context(|| {
                format!("copying {} to {}", entry.path().display(), dest.display())
            })?;
        }
    }
    Ok(())
}

/// The `moved    <from>  ->  <to>` lines `pipeline promote` prints.
///
/// `from` is shown relative to `repo.home` — `local/pipelines/impl-strict.yml`,
/// the mockup's own spelling — and `to` relative to `write_root` —
/// `.spoolway/pipelines/impl-strict.yml`. The two sides never share a root
/// to be relative to together: the private layer lives under a project's
/// home ([`crate::local::dir_for`]), the tracked control plane under the
/// checkout `pipeline_promote` wrote into, which is a worktree's own when
/// it ran in one.
fn print_moved(repo: &Repo, write_root: &Path, json: bool, moved: &[Moved]) -> Result<()> {
    if json {
        let payload = serde_json::json!({
            "moved": moved.iter().map(|m| serde_json::json!({
                "from": crate::fmt::relative(&repo.home, &m.from),
                "to": crate::fmt::relative(write_root, &m.to),
            })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    let rows: Vec<(String, String)> = moved
        .iter()
        .map(|m| {
            let suffix = if m.dir { "/" } else { "" };
            (
                format!("{}{suffix}", crate::fmt::relative(&repo.home, &m.from)),
                format!("{}{suffix}", crate::fmt::relative(write_root, &m.to)),
            )
        })
        .collect();
    let from_w = rows
        .iter()
        .map(|(f, _)| f.chars().count())
        .max()
        .unwrap_or(0);
    for (from, to) in &rows {
        println!("{:<9}{from:<from_w$}  ->  {to}", "moved");
    }
    Ok(())
}

/// The line `pipeline promote` prints after the `moved` lines when it wrote a
/// worktree's own setup. It does not reuse [`crate::repo::TrackedWrite::note`]:
/// that one says the main checkout "keeps its own copy", true of a setting
/// written in two places, but promote deletes the private files, so the main
/// checkout has no copy of the pipeline at all until the branch merges.
fn promoted_note(branch: &str) -> String {
    format!("  the main checkout runs without these files until {branch} merges")
}

/// The line naming an override file that waited on a private pipeline or
/// prompt. In the main checkout it applies from the next load; from a
/// worktree the dispatcher still reads a checkout without the pipeline, so it
/// applies only once `branch` merges.
fn applying_note(path: &str, branch: Option<&str>) -> String {
    match branch {
        None => format!("  {path} already exists and will start applying now that it is tracked"),
        Some(branch) => {
            format!("  {path} already exists and will start applying once {branch} merges")
        }
    }
}

/// `spoolway pipeline promote <name>`.
///
/// Moves the private pipeline, every private prompt it names, and its own
/// private skeleton into the tracked control plane, then deletes the
/// private files — the reverse of `pipeline copy`.
///
/// [`Repo::tracked_write_root`] decides where the files land. In a worktree
/// on its own branch that is the worktree's `.spoolway/`, so the move can be
/// committed and opened as a pull request; the dispatcher keeps reading the
/// main checkout, which runs without the pipeline until the branch merges.
/// Names are checked against the main checkout's tracked files too, since a
/// private pipeline clashing with one of those holds its tasks at load. A borrowed
/// or lane worktree is refused by that function. Home mode is refused
/// outright, where [`crate::local::is_repo_mode`] is false because the whole
/// setup is already private and there is nothing to promote into.
pub fn pipeline_promote(repo: &Repo, name: &str, json: bool) -> Result<()> {
    let write = repo.tracked_write_root(
        &crate::commands::refusal::PIPELINE_PROMOTE,
        "pipelines",
        &format!("pipeline promote {name}"),
    )?;
    let write_root: &Path = &write.root;
    if !crate::local::is_repo_mode(&repo.checkout) {
        bail!(
            "this setup is already private — there is nothing for `pipeline promote` to move \
             into"
        );
    }

    let local = repo.local_dir();
    let source = match pipeline_file_in(&crate::local::pipelines_dir(&local), name) {
        Some(source) => source,
        None => {
            // `name` may be missing outright, or it may already be the
            // tracked pipeline a person meant to promote something *into* —
            // the two read very differently to the person typing the
            // command, so the generic "no private pipeline" message is
            // wrong for the second one.
            if let Some(tracked) = pipeline_file_in(&Pipelines::dir_in(write_root), name)
                .or_else(|| pipeline_file_in(&Pipelines::dir_in(&repo.root), name))
            {
                bail!(
                    "`{name}` is already tracked — {} — nothing to promote",
                    tracked.display()
                );
            }
            bail!("no private pipeline named `{name}` — see `spoolway pipeline list`");
        }
    };
    // Both checkouts: a worktree's own tracked files can lack a commit the
    // main checkout has, and a private pipeline named like a tracked one in
    // the main checkout is refused at load there.
    if let Some(clash) = pipeline_file_in(&Pipelines::dir_in(write_root), name)
        .or_else(|| pipeline_file_in(&Pipelines::dir_in(&repo.root), name))
    {
        bail!(
            "`{name}` already exists in the tracked pipelines — {} — rename one of the two",
            clash.display()
        );
    }

    // Loaded, not merely read off disk: the private prompts this pipeline
    // names are read off its own parsed steps, the same source
    // `crate::pipeline::merge_private`'s own refusal reads, and loading
    // also proves the pipeline is one that would actually work once
    // promoted, rather than moving a file nothing has ever validated.
    let pipelines = Pipelines::load(&repo.checkout, &repo.config)?;
    let pipeline = pipelines
        .pipelines
        .get(name)
        .filter(|p| p.private_file.is_some())
        .with_context(|| {
            format!("no private pipeline named `{name}` — see `spoolway pipeline list`")
        })?;

    // Every destination this promote would touch, clash-checked in full
    // before anything is moved — see
    // `pipeline_promote_refuses_a_skeleton_clash_without_moving_anything_first`.
    // A clash on the private prompt or the skeleton used to surface only
    // after the pipeline file (and any prompt checked before it) had
    // already landed under `.spoolway/`, leaving a half-promoted pipeline
    // behind a refusal and a re-run that could no longer find it privately
    // either. Building the whole plan first, and moving only once every
    // entry in it is known to be clash-free, is what keeps a refusal here
    // exactly as inert as every other refusal in this command.
    let mut plan = Vec::new();

    let ext = source.extension().and_then(|e| e.to_str()).unwrap_or("yml");
    let pipeline_dest = Pipelines::dir_in(write_root).join(format!("{name}.{ext}"));
    plan.push(Moved {
        from: source,
        to: pipeline_dest,
        dir: false,
    });

    let mut prompt_names: Vec<&str> = pipeline
        .steps
        .iter()
        .filter(|s| s.kind() == StepKind::Agent)
        .map(|s| s.prompt_name())
        .collect();
    prompt_names.sort_unstable();
    prompt_names.dedup();

    // The subset of `prompt_names` this promote actually moves — the ones
    // with no private directory of their own (a tracked prompt the pipeline
    // already named, nothing to move) never reach `plan`, so they are kept
    // out of this list too: an override waiting on one of those was never
    // waiting on this promote to begin with.
    let mut promoted_prompt_names: Vec<&str> = Vec::new();

    for prompt_name in prompt_names {
        // Read off the pipeline's own parsed steps rather than typed at a
        // prompt, so nothing before this ever checked it — unlike
        // `pipeline_copy`/`prompt_copy`'s own `<from>`/`<to>`, caught before
        // either is ever joined onto a directory. The same refusal, run
        // here before `prompt_name` is joined onto `local/prompts/` at all:
        // a private pipeline naming `prompt: ../../evil` would otherwise
        // move a directory from outside `local/prompts/` straight into (or
        // out of) the tracked control plane.
        crate::local::refuse_unless_plain_name("prompt", prompt_name)?;
        let private_dir = crate::local::prompts_dir(&local).join(prompt_name);
        if !private_dir.is_dir() {
            continue;
        }
        promoted_prompt_names.push(prompt_name);
        // `directory_form_in`'s own parent, read from `write_root`, not
        // `repo.prompts_dir().join(…)` —
        // `commands::tests::nothing_builds_a_prompt_path_except_the_one_function_that_should`
        // refuses that shape outright, `crate::prompt::path_for` being the
        // one function meant to join a prompt's directory onto its name.
        let tracked_dir = crate::prompt::directory_form_in(write_root, prompt_name)
            .parent()
            .expect("directory_form always nests PROMPT_FILE under a name directory")
            .to_path_buf();
        if tracked_dir.is_dir() {
            bail!(
                "`{prompt_name}` already exists in the tracked prompts — {} — rename the \
                 private one first",
                tracked_dir.display()
            );
        }
        // The main checkout's prompt, nested or the legacy flat file: in a
        // worktree, the same clash seen from the other checkout.
        let root_tracked = tracked_prompt_path_in(&repo.root, prompt_name);
        if root_tracked.is_file() {
            bail!(
                "`{prompt_name}` already exists in the tracked prompts — {} — rename the \
                 private one first",
                root_tracked.display()
            );
        }
        // Refused here, before anything is moved — `copy_dir_all` cannot
        // copy a symlinked directory correctly (it hands a symlink to
        // `std::fs::copy`, which errors out on one pointing at a
        // directory), and failing mid-copy after the pipeline file above
        // has already landed is exactly the half-promoted state this
        // command exists to avoid. A symlink to a plain file is unaffected
        // — `std::fs::copy` follows and copies those correctly, so it is
        // left to do exactly that, the same as before this check existed.
        if dir_contains_symlinked_directory(&private_dir)
            .with_context(|| format!("checking {} for symlinks", private_dir.display()))?
        {
            bail!(
                "`{prompt_name}` holds a symlinked directory — {} — promote cannot copy it; move \
                 the symlink's target in by hand first",
                private_dir.display()
            );
        }
        plan.push(Moved {
            from: private_dir,
            to: tracked_dir,
            dir: true,
        });
    }

    // The skeleton this pipeline actually names — `task_template:` when it
    // sets one, its own name otherwise, exactly what
    // `crate::task_template::resolve` would read a task's body from — never
    // the hardcoded `<name>.md` a promote used to move regardless of
    // `task_template:`, which left a pipeline naming a differently-named
    // private skeleton with that file still private after promote, and the
    // promoted pipeline now depending on it from across the tracked/private
    // line.
    let skel_name = pipeline.task_template_name();
    // `task_template:` is raw YAML the pipeline parser never validates as a
    // filename — unlike `prompt_name` just above, read off a parsed step
    // rather than typed free text, this is read straight from the
    // pipeline's own frontmatter. Refused here, before it is ever joined
    // onto `local/` or the tracked tree, for the identical reason the
    // prompt loop refuses one above: a private pipeline naming
    // `task_template: ../../../x` must not move an arbitrary `.md` from
    // outside `local/` into, or out of, the tracked control plane.
    crate::local::refuse_unless_plain_name("task template", skel_name)?;
    let skeleton_source = crate::local::task_templates_dir(&local).join(format!("{skel_name}.md"));
    if skeleton_source.is_file() {
        // A skeleton another private pipeline also names is not this
        // promote's alone to move — doing so would silently pull it out
        // from under whichever private pipeline still needs it there.
        if let Some(sharer) = pipelines.pipelines.values().find(|p| {
            p.name != name && p.private_file.is_some() && p.task_template_name() == skel_name
        }) {
            bail!(
                "`{skel_name}` is also the skeleton for the private pipeline `{}` — rename one \
                 of the two before promoting `{name}`",
                sharer.name
            );
        }
        let skeleton_dest = tracked_skeleton_path_in(write_root, skel_name);
        let root_skeleton = tracked_skeleton_path_in(&repo.root, skel_name);
        if let Some(clash) = [&skeleton_dest, &root_skeleton]
            .into_iter()
            .find(|p| p.is_file())
        {
            bail!(
                "`{skel_name}` already has a tracked skeleton — {} — rename the private one \
                 first",
                clash.display()
            );
        }
        plan.push(Moved {
            from: skeleton_source,
            to: skeleton_dest,
            dir: false,
        });
    }

    // Every destination above is now known clash-free, so nothing past this
    // point ever refuses on a name — but the filesystem itself can still
    // fail partway (a read-only tracked prompts directory, a read-only
    // private one), and a promote that fails here must not leave some of
    // the plan tracked and the rest still private. Copy every item first;
    // only once every copy has landed are the private sources deleted.
    for (done, item) in plan.iter().enumerate() {
        if let Err(err) = copy_item(item) {
            // `..=done`, not `..done` — a directory copy that fails partway
            // through (a permission-denied file three entries in, say) has
            // already created the destination and copied whatever came
            // before it, so the failing item's own half-made copy needs
            // undoing too, not just the ones that finished cleanly before
            // it. Every destination here was checked absent while the plan
            // was built, so removing any of them, however much of it
            // exists, only ever gets back to that starting state.
            for item in &plan[..=done] {
                let _ = undo_copy(item);
            }
            return Err(err);
        }
    }

    // Every copy is down. Delete the private sources, in the same order.
    for (done, item) in plan.iter().enumerate() {
        if let Err(err) = delete_source(item) {
            // `delete_source` can fail partway through a directory too
            // (`remove_dir_all` stops at the first entry it cannot remove),
            // so the failing item's own source may now be incomplete —
            // `..=done` restores it, from its still-intact tracked copy,
            // right alongside every delete that had already finished.
            let mut unrestored = Vec::new();
            for item in plan[..=done].iter().rev() {
                if undo_delete(item).is_err() {
                    unrestored.push(item.from.display().to_string());
                }
            }
            if !unrestored.is_empty() {
                // A source could not be put back, and its tracked copy is
                // now the only surviving copy of it — removing that copy
                // too, the way the clean path below does, would lose the
                // data outright. Stop here and say so, rather than finish
                // the rollback and make that worse.
                let paths = unrestored.join(", ");
                bail!(
                    "{err:#}\n\nand restoring what that delete removed also failed for: \
                     {paths} — part of them now exists only in its tracked copy under \
                     `.spoolway`; copy the missing files back by hand before trying `pipeline \
                     promote` again"
                );
            }
            // Every private source is confirmed back in place, so it is now
            // safe to remove every tracked copy this promote made —
            // including the ones past `done` that were copied but never
            // reached the delete loop at all.
            for item in &plan {
                let _ = undo_copy(item);
            }
            return Err(err);
        }
    }

    print_moved(repo, write_root, json, &plan)?;
    if !json && let Some(branch) = &write.branch {
        println!("{}", promoted_note(branch));
    }

    // Only a tracked pipeline or prompt is ever patched by the override
    // layer — see `merge_private`'s own comment. A patch or fork written
    // while `name` (or one of its prompts) was still private was already
    // named as such — `Ignored::private_pipeline`/`private_prompt`, not
    // silence — by every `override list` and every load since it was
    // written. Promoting in the main checkout is the moment it stops being
    // merely named and starts actually applying, which is worth a line of
    // its own, here, rather than left for the next load to notice as a quiet
    // behaviour change. From a worktree the dispatcher still reads the main
    // checkout, which does not have the pipeline yet, so the patch keeps
    // being named as ignored there until the branch merges; the line says so
    // rather than promise an effect that has not happened. `json` output stays exactly what `print_moved` wrote above —
    // a second, differently-shaped line appended after it would not parse
    // as the same document.
    if !json {
        let mut starting = Vec::new();
        if crate::overrides::read_pipeline_patch(&repo.overrides_dir(), name)?.is_some() {
            starting.push(
                crate::overrides::pipeline_patch_path(&repo.overrides_dir(), name)
                    .display()
                    .to_string(),
            );
        }
        for prompt_name in &promoted_prompt_names {
            if crate::overrides::prompt_override(&repo.overrides_dir(), prompt_name).is_some() {
                starting.push(
                    crate::overrides::prompt_patch_path(&repo.overrides_dir(), prompt_name)
                        .display()
                        .to_string(),
                );
            }
        }
        if !starting.is_empty() {
            println!();
            for path in &starting {
                println!("{}", applying_note(path, write.branch.as_deref()));
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch checkout with a repo's config loaded — shared by every
    /// command test below that needs a real `Repo` to run against.
    fn repo_for(name: &str) -> (Repo, crate::scratch::ScratchRoot) {
        let root = crate::scratch::root(&format!("pipeline-cmd-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "main"]);
        init_at(&root);
        let config = Config::default();
        // A scratch home beside the checkout, the same as every other
        // command test's — nothing here touches the real `~/.spoolway/`.
        let home = root.join(".home");
        (
            Repo {
                borrowed: false,
                started_in_lane: false,
                lane_env: false,
                checkout: root.to_path_buf(),
                root: root.to_path_buf(),
                config,
                home,
            },
            root,
        )
    }

    /// `init` now claims a name under the real `~/.spoolway/`, so every test
    /// below that calls it for real does so with `$HOME` swapped for a
    /// scratch directory — see `crate::platform::test_home`. Without this a
    /// test run would write into whoever ran it's real home directory, and
    /// could spuriously fail if that machine already has a project by this
    /// scratch root's basename.
    fn init_at(root: &Path) {
        let home = root.parent().unwrap().join(format!(
            "{}-home",
            root.file_name().unwrap().to_string_lossy()
        ));
        crate::platform::test_home::with_home(&home, || {
            init(
                root,
                &InitArgs {
                    // `--yes` lets this run with no terminal write — a
                    // default `InitArgs` writes nothing. See
                    // `commands::init`'s own `confirmed` helper.
                    yes: true,
                    ..InitArgs::default()
                },
            )
            .expect("init")
        });
    }

    /// A live task standing on a pipeline the project dropped, or on a step
    /// its pipeline renamed, is named by the check, in every field that can
    /// record a step. The reserved stages are never reported as missing.
    #[test]
    fn live_task_problems_name_a_dropped_pipeline_and_each_renamed_step() {
        let (repo, _root_guard) = repo_for("live-task-problems");
        let pipelines = Pipelines::load(&repo.checkout, &repo.config).unwrap();
        let pipeline = pipelines.get("default").unwrap();
        let task = |id: &str, pipeline: &str, extra: &str| {
            crate::task::Task::parse(
                std::path::PathBuf::from(format!("{id}.md")),
                &format!("---\nid: {id}\npipeline: {pipeline}\n{extra}---\n"),
            )
            .unwrap()
        };
        let tasks = vec![
            task("gone", "nowhere", "stage: implement\n"),
            task(
                "renamed",
                "default",
                "stage: old-a\npaused_at: old-b\nblocked_from: old-c\nparked_from: old-d\n",
            ),
            task("fine", "default", &format!("stage: {}\n", pipeline.entry())),
            task("held", "default", "stage: blocked\nblocked_from: blocked\n"),
        ];

        let problems = live_task_problems(&tasks, &pipelines, false);

        assert!(
            problems
                .iter()
                .any(|p| p.contains("`gone`") && p.contains("nowhere")),
            "{problems:?}"
        );
        for (field, step) in [
            ("stage", "old-a"),
            ("paused_at", "old-b"),
            ("blocked_from", "old-c"),
            ("parked_from", "old-d"),
        ] {
            assert!(
                problems.iter().any(|p| p.contains("`renamed`")
                    && p.contains(&format!("{field}: {step}"))
                    && p.contains("`default`")),
                "{problems:?}"
            );
        }
        assert_eq!(problems.len(), 5, "{problems:?}");
    }

    /// Judged from a task's own branch, a task naming a pipeline the branch
    /// lacks is "not yet" there, not dropped by the project. Fails before the
    /// `on_branch` wording: both read "no longer defines".
    #[test]
    fn live_task_problems_word_a_missing_pipeline_by_where_they_are_asked() {
        let (repo, _root_guard) = repo_for("live-task-on-branch");
        let pipelines = Pipelines::load(&repo.checkout, &repo.config).unwrap();
        let tasks = vec![
            crate::task::Task::parse(
                std::path::PathBuf::from("l2.md"),
                "---\nid: l2\npipeline: newp\nstage: implement\n---\n",
            )
            .unwrap(),
        ];

        let on_branch = live_task_problems(&tasks, &pipelines, true);
        assert_eq!(
            on_branch,
            ["live task `l2` names pipeline `newp`, which this branch does not have yet"]
        );
        let elsewhere = live_task_problems(&tasks, &pipelines, false);
        assert_eq!(
            elsewhere,
            [
                "live task `l2` names pipeline `newp`, which this project no longer defines — \
                 the run holds it; set `pipeline:` in its task file to one that exists"
            ]
        );
    }

    /// A queued task whose `gate_at:` names a step its pipeline lacks is named
    /// by the check, with the gate and the way to fix it; a gate that matches
    /// a step is not. Fails without the `gate_at` read: no problem is listed.
    #[test]
    fn live_task_problems_name_a_gate_at_no_step_has() {
        let (repo, _root_guard) = repo_for("live-task-stale-gate");
        let pipelines = Pipelines::load(&repo.checkout, &repo.config).unwrap();
        let task = |id: &str, gate: &str| {
            crate::task::Task::parse(
                std::path::PathBuf::from(format!("{id}.md")),
                &format!("---\nid: {id}\npipeline: default\nstage: queued\ngate_at: {gate}\n---\n"),
            )
            .unwrap()
        };
        let entry = pipelines.get("default").unwrap().entry().to_string();
        let tasks = vec![task("stale", "review-renamed"), task("fine", &entry)];

        let problems = live_task_problems(&tasks, &pipelines, false);

        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("queued task `stale`")
                && problems[0].contains("`gate_at: review-renamed`")
                && problems[0].contains(
                    "does not define.\n    change `gate_at:` in the task to a step `default` has."
                ),
            "{problems:?}"
        );
        assert!(!problems[0].contains('('), "no step list: {problems:?}");

        // A task at `done` that still sits in the queue directory is past
        // every gate and is not reported.
        let finished = crate::task::Task::parse(
            std::path::PathBuf::from("finished.md"),
            "---\nid: finished\npipeline: default\nstage: done\ngate_at: gone\n---\n",
        )
        .unwrap();
        assert!(live_task_problems(&[finished], &pipelines, false).is_empty());
    }

    /// A queued task whose `gate_at:` names a command step is named by the
    /// check with the step's kind and the fix, and `blocked` is not. Fails
    /// without `command_gate_at` in `stale_gate_at`: nothing is listed.
    #[test]
    fn live_task_problems_name_a_gate_at_a_command_step_has() {
        let (repo, _root_guard) = repo_for("live-task-command-gate");
        let pipelines = Pipelines::load(&repo.checkout, &repo.config).unwrap();
        let task = |id: &str, gate: &str| {
            crate::task::Task::parse(
                std::path::PathBuf::from(format!("{id}.md")),
                &format!("---\nid: {id}\npipeline: default\nstage: queued\ngate_at: {gate}\n---\n"),
            )
            .unwrap()
        };
        let mut pipelines = pipelines;
        let yaml = "steps:\n  \
                     - id: publish\n    run: make\n    on_pass: announce\n  \
                     - id: announce\n    agent: pi\n    on_pass: done\n  \
                     - id: blocked\n    agent: pi\n    session: true\n";
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse("default", yaml).unwrap(),
        );
        let command = "publish";
        let tasks = vec![task("stale", command), task("fine", "blocked")];

        let problems = live_task_problems(&tasks, &pipelines, false);

        assert_eq!(
            problems,
            [format!(
                "queued task `stale` has `gate_at: {command}`, which runs a command in pipeline \
                 `default` — only an agent step can be held for a person. its exit is not \
                 held.\n    change `gate_at:` in the task to an agent step, or delete it."
            )]
        );
    }

    // -----------------------------------------------------------------
    // `pipeline copy`, `prompt copy` and `pipeline promote`.
    // -----------------------------------------------------------------

    /// `pipeline copy` writes both the pipeline and its resolved task
    /// skeleton under `local/`, byte for byte what the tracked source
    /// holds — the acceptance shape's first sentence.
    #[test]
    fn pipeline_copy_writes_the_pipeline_and_its_skeleton_into_the_private_layer() {
        let (repo, _root_guard) = repo_for("copy-writes");

        pipeline_copy(&repo, "default", "default-strict", false).expect("copy");

        let tracked_raw =
            std::fs::read_to_string(Pipelines::file_in(&repo.checkout, "default")).unwrap();
        let private_raw = std::fs::read_to_string(
            crate::local::pipelines_dir(&repo.local_dir()).join("default-strict.yml"),
        )
        .unwrap();
        assert_eq!(private_raw, tracked_raw);

        let skeleton = std::fs::read_to_string(
            crate::local::task_templates_dir(&repo.local_dir()).join("default-strict.md"),
        )
        .unwrap();
        assert_eq!(skeleton, crate::task_template::resolve(&repo, "default"));
    }

    /// `from` naming an explicit `task_template:` used to get copied with a
    /// skeleton written as `<to>.md` — a file the copied YAML, which still
    /// names the original `task_template:`, would never actually read. The
    /// copy now shares the named skeleton and writes none: not refused when
    /// that skeleton exists, private or tracked, and the existing file left
    /// as it was.
    #[test]
    fn pipeline_copy_shares_an_explicit_task_template_it_names() {
        for tracked in [false, true] {
            let (repo, _root_guard) = repo_for(&format!("copy-explicit-task-template-{tracked}"));

            let default_raw = std::fs::read_to_string(
                crate::pipeline::Pipelines::dir_in(&repo.checkout).join("default.yml"),
            )
            .unwrap();
            std::fs::create_dir_all(crate::local::pipelines_dir(&repo.local_dir())).unwrap();
            std::fs::write(
                crate::local::pipelines_dir(&repo.local_dir()).join("withtemplate.yml"),
                format!("task_template: myskel\n{default_raw}"),
            )
            .unwrap();
            let skel_dir = if tracked {
                repo.task_templates_dir()
            } else {
                crate::local::task_templates_dir(&repo.local_dir())
            };
            std::fs::create_dir_all(&skel_dir).unwrap();
            std::fs::write(skel_dir.join("myskel.md"), "MINE\n").unwrap();

            pipeline_copy(&repo, "withtemplate", "copy1", false).unwrap();

            let copy_raw = std::fs::read_to_string(
                crate::local::pipelines_dir(&repo.local_dir()).join("copy1.yml"),
            )
            .unwrap();
            assert!(copy_raw.contains("task_template: myskel"), "{copy_raw}");
            assert_eq!(
                std::fs::read_to_string(skel_dir.join("myskel.md")).unwrap(),
                "MINE\n",
                "the shared skeleton must be left as it was"
            );
            assert!(
                !crate::local::task_templates_dir(&repo.local_dir())
                    .join("copy1.md")
                    .exists(),
                "nothing must be written under `copy1.md`, which nobody reads"
            );

            let copy1 = Pipeline::parse("copy1", &copy_raw).unwrap();
            assert_eq!(crate::task_template::resolve_for(&repo, &copy1), "MINE\n");
        }
    }

    /// Both spellings of a clash are refused: a `<to>` that already names a
    /// tracked pipeline, and one that already names a private one.
    #[test]
    fn pipeline_copy_refuses_a_to_that_already_exists_tracked_or_private() {
        let (repo, _root_guard) = repo_for("copy-clash");

        let err = pipeline_copy(&repo, "default", "default", false).unwrap_err();
        assert!(format!("{err:#}").contains("already exists"), "{err:#}");
        assert!(
            format!("{err:#}").contains("choose a different `<to>`"),
            "{err:#}"
        );

        pipeline_copy(&repo, "default", "default-strict", false).unwrap();
        let err = pipeline_copy(&repo, "default", "default-strict", false).unwrap_err();
        assert!(format!("{err:#}").contains("already exists"), "{err:#}");
    }

    /// `refuse_pipeline_clash` only checks for a `<to>` that already names a
    /// pipeline — never for a `<to>` whose skeleton already exists on its
    /// own, private or tracked. `pipeline copy` must refuse that too, rather
    /// than silently overwriting a skeleton nobody asked to replace. See the
    /// task's "How to see it": `echo MINE > local/templates/tasks/foo.md;
    /// spoolway pipeline copy default foo` currently replaces the file with
    /// no warning.
    // covers: pipeline copy refuses when the destination skeleton already exists, private or tracked
    #[test]
    fn pipeline_copy_refuses_when_the_destination_skeleton_already_exists() {
        let (repo, _root_guard) = repo_for("copy-skeleton-clash");

        let private_skeleton = crate::local::task_templates_dir(&repo.local_dir()).join("foo.md");
        std::fs::create_dir_all(private_skeleton.parent().unwrap()).unwrap();
        std::fs::write(&private_skeleton, "MINE\n").unwrap();

        let err = pipeline_copy(&repo, "default", "foo", false).unwrap_err();
        assert!(format!("{err:#}").contains("already exists"), "{err:#}");

        assert_eq!(
            std::fs::read_to_string(&private_skeleton).unwrap(),
            "MINE\n",
            "pipeline copy must not overwrite an existing private skeleton"
        );
    }

    /// A private pipeline may itself be `from` — copying a copy.
    #[test]
    fn pipeline_copy_reads_from_an_already_private_pipeline() {
        let (repo, _root_guard) = repo_for("copy-from-private");
        pipeline_copy(&repo, "default", "default-strict", false).unwrap();

        pipeline_copy(&repo, "default-strict", "default-stricter", false).unwrap();

        assert!(
            crate::local::pipelines_dir(&repo.local_dir())
                .join("default-stricter.yml")
                .is_file()
        );
    }

    /// `pipeline copy` on a name nothing has is refused by name.
    #[test]
    fn pipeline_copy_refuses_an_unknown_from() {
        let (repo, _root_guard) = repo_for("copy-unknown");
        let err = pipeline_copy(&repo, "nosuchpipeline", "x", false).unwrap_err();
        assert!(format!("{err:#}").contains("no pipeline named"), "{err:#}");
    }

    /// A linked worktree reads the same private `local/` as the main
    /// checkout, but its own tracked files can be an older or newer branch
    /// than the main checkout's — so a `<to>` the main checkout already
    /// tracks must still be refused even when the worktree's own checkout
    /// has never heard of it. See the task's "How to see it": `extra.yml`
    /// committed on `main` must still block `pipeline copy default extra`
    /// run from a worktree that has not picked up that commit.
    #[test]
    fn pipeline_copy_refuses_a_to_the_main_checkout_tracks_even_run_from_a_worktree() {
        let (repo, _root_guard) = repo_for("copy-worktree-clash");
        // The main checkout already tracks `extra`.
        std::fs::write(
            Pipelines::file_in(&repo.root, "extra"),
            std::fs::read_to_string(Pipelines::file_in(&repo.root, "default")).unwrap(),
        )
        .unwrap();

        // A linked worktree: its own tracked checkout, which never got
        // that commit, so `extra` is not among its own tracked pipelines.
        let (other, _other_guard) = repo_for("copy-worktree-clash-wt");
        let mut worktree = repo.clone();
        worktree.checkout = other.checkout;

        let err = pipeline_copy(&worktree, "default", "extra", false).unwrap_err();
        assert!(format!("{err:#}").contains("already exists"), "{err:#}");
    }

    /// `prompt copy` writes the tracked prompt's own body under
    /// `local/prompts/<to>/PROMPT.md`.
    #[test]
    fn prompt_copy_writes_the_prompt_into_the_private_layer() {
        let (repo, _root_guard) = repo_for("prompt-copy-writes");

        prompt_copy(&repo, "implementer", "implementer-strict", false).expect("copy");

        let tracked =
            std::fs::read_to_string(crate::prompt::path_for_tracked(&repo, "implementer")).unwrap();
        let private = std::fs::read_to_string(
            crate::local::prompts_dir(&repo.local_dir())
                .join("implementer-strict")
                .join(crate::assets::PROMPT_FILE),
        )
        .unwrap();
        assert_eq!(private, tracked);
    }

    /// The same clash refusal `pipeline copy` gives, on the prompt side.
    #[test]
    fn prompt_copy_refuses_a_to_that_already_exists_tracked_or_private() {
        let (repo, _root_guard) = repo_for("prompt-copy-clash");

        let err = prompt_copy(&repo, "implementer", "implementer", false).unwrap_err();
        assert!(format!("{err:#}").contains("already exists"), "{err:#}");

        prompt_copy(&repo, "implementer", "implementer-strict", false).unwrap();
        let err = prompt_copy(&repo, "implementer", "implementer-strict", false).unwrap_err();
        assert!(format!("{err:#}").contains("already exists"), "{err:#}");
    }

    /// The same cross-checkout clash `pipeline copy` must refuse, on the
    /// prompt side: a `<to>` the main checkout already tracks must still
    /// be refused when run from a worktree whose own checkout has never
    /// heard of it.
    #[test]
    fn prompt_copy_refuses_a_to_the_main_checkout_tracks_even_run_from_a_worktree() {
        let (repo, _root_guard) = repo_for("prompt-copy-worktree-clash");
        // The main checkout already tracks `arch2`.
        let tracked_dir = crate::prompt::directory_form(&repo, "arch2")
            .parent()
            .unwrap()
            .to_path_buf();
        std::fs::create_dir_all(&tracked_dir).unwrap();
        std::fs::write(tracked_dir.join(crate::assets::PROMPT_FILE), "whatever\n").unwrap();

        // A linked worktree: its own tracked checkout, which never got
        // that commit.
        let (other, _other_guard) = repo_for("prompt-copy-worktree-clash-wt");
        let mut worktree = repo.clone();
        worktree.checkout = other.checkout;

        let err = prompt_copy(&worktree, "implementer", "arch2", false).unwrap_err();
        assert!(format!("{err:#}").contains("already exists"), "{err:#}");
    }

    /// `prompt copy` must bring a prompt's whole directory, not just its
    /// `PROMPT.md` — the archivist's own prompt refers to its `assets/`
    /// folder, and a copy that drops it points at files that are not
    /// there. See the task's "How to see it": `spoolway prompt copy
    /// archivist arch2` currently writes only
    /// `local/prompts/arch2/PROMPT.md`.
    #[test]
    fn prompt_copy_copies_the_whole_prompt_folder_assets_included() {
        let (repo, _root_guard) = repo_for("prompt-copy-assets");

        prompt_copy(&repo, "archivist", "arch2", false).expect("copy");

        let dest_dir = crate::local::prompts_dir(&repo.local_dir()).join("arch2");
        assert!(
            dest_dir.join(crate::assets::PROMPT_FILE).is_file(),
            "the prompt's own PROMPT.md must still be there"
        );
        assert!(
            dest_dir
                .join(crate::assets::PROMPT_ASSETS)
                .join("document.md")
                .is_file(),
            "prompt copy must bring the prompt's assets/ folder with it"
        );
        assert!(
            dest_dir
                .join(crate::assets::PROMPT_ASSETS)
                .join("landing-page.md")
                .is_file(),
            "prompt copy must bring every file under the prompt's assets/"
        );
    }

    /// `prompt copy`'s own report comes from `copy_dir_all`'s return value,
    /// not from the one top-level folder path it used to report alone — a
    /// folder copied but never listed reads as though only `PROMPT.md` was
    /// written. Every file `copy_dir_all` actually wrote must come back,
    /// `assets/` included.
    #[test]
    fn copy_dir_all_reports_every_file_it_writes_assets_included() {
        let (repo, _root_guard) = repo_for("copy-dir-all-lists-files");
        let source_dir = crate::prompt::path_for_tracked(&repo, "archivist")
            .parent()
            .unwrap()
            .to_path_buf();
        let dest_dir = repo.checkout.join("copy-dest");

        let mut written = copy_dir_all(&source_dir, &dest_dir).expect("copy");
        written.sort();

        assert!(
            written.contains(&dest_dir.join(crate::assets::PROMPT_FILE)),
            "{written:?}"
        );
        assert!(
            written.contains(
                &dest_dir
                    .join(crate::assets::PROMPT_ASSETS)
                    .join("document.md")
            ),
            "{written:?}"
        );
        assert!(
            written.contains(
                &dest_dir
                    .join(crate::assets::PROMPT_ASSETS)
                    .join("landing-page.md")
            ),
            "{written:?}"
        );
        // Every path reported is a file this call actually wrote — no
        // directory entries standing in for the files beneath them.
        for path in &written {
            assert!(path.is_file(), "{}", path.display());
        }
    }

    /// `prompt copy` must refuse a source folder holding a symlinked
    /// directory rather than copy it partway — the same guard
    /// `pipeline_promote` already runs on a private prompt folder before
    /// moving it, see `dir_contains_symlinked_directory`. Without this,
    /// `copy_dir_all` fails mid-copy on the symlink, leaving a half-written
    /// `local/prompts/<to>/` that a retry's own `refuse_prompt_clash` then
    /// refuses as a clash with the very files the failed copy left behind.
    #[test]
    fn prompt_copy_refuses_a_prompt_holding_a_symlinked_directory() {
        let (repo, _root_guard) = repo_for("prompt-copy-symlink");

        let source_assets = crate::prompt::path_for_tracked(&repo, "archivist")
            .parent()
            .unwrap()
            .join(crate::assets::PROMPT_ASSETS);
        let target_dir = source_assets.parent().unwrap().join("elsewhere");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::os::unix::fs::symlink(&target_dir, source_assets.join("linked")).unwrap();

        let err = prompt_copy(&repo, "archivist", "arch2", false)
            .expect_err("a symlinked directory inside the prompt must be refused");
        assert!(format!("{err:#}").contains("archivist"), "{err:#}");

        assert!(
            !crate::local::prompts_dir(&repo.local_dir())
                .join("arch2")
                .exists(),
            "a refused copy must leave nothing behind"
        );
    }

    /// A `<to>` that is empty, absolute, or holds `/`, `\` or `..` must be
    /// refused — not joined onto the private directory, which is what lets
    /// it write outside `local/`. See the task's "How to see it": `..` walks
    /// out to `$HOME`, an absolute path writes wherever it points, `""`
    /// writes `local/pipelines/.yml`, and `a/b` writes a nested file the
    /// loader never reads.
    #[test]
    fn pipeline_copy_refuses_a_to_that_is_not_one_plain_name() {
        let (repo, _root_guard) = repo_for("copy-bad-to");
        let pipelines_dir = crate::local::pipelines_dir(&repo.local_dir());
        let templates_dir = crate::local::task_templates_dir(&repo.local_dir());

        for bad in [
            "",
            "/etc/passwd",
            "a/b",
            "..",
            "../../../../escaped",
            "a\\b",
        ] {
            let err = pipeline_copy(&repo, "default", bad, false)
                .expect_err(&format!("`{bad}` should have been refused"));
            assert!(
                format!("{err:#}").to_lowercase().contains("name"),
                "refusal for `{bad}` should name the problem: {err:#}"
            );
        }

        // Nothing was written anywhere a bad `<to>` could have reached —
        // not even inside the private directory itself.
        assert!(
            !pipelines_dir.exists() || std::fs::read_dir(&pipelines_dir).unwrap().next().is_none()
        );
        assert!(
            !templates_dir.exists() || std::fs::read_dir(&templates_dir).unwrap().next().is_none()
        );
        assert!(!repo.home.join("escaped.yml").exists());
        assert!(!PathBuf::from("/etc/passwd.yml").exists());
    }

    /// The same refusal, on the prompt side — a bad `<to>` must not reach
    /// `prompt_copy_dest`, which `repo_for` runs in repo mode, where it
    /// joins `<to>` straight onto `local/prompts/`. `prompt_copy`'s own
    /// `refuse_unless_plain_name` call runs before `prompt_copy_dest` is
    /// ever reached at all, so the same refusal holds in home mode too,
    /// where that function instead joins onto the tracked directory shape
    /// through `crate::prompt::directory_form` — untested here, since
    /// nothing about the join itself differs by mode.
    #[test]
    fn prompt_copy_refuses_a_to_that_is_not_one_plain_name() {
        let (repo, _root_guard) = repo_for("prompt-copy-bad-to");
        let prompts_dir = crate::local::prompts_dir(&repo.local_dir());

        for bad in [
            "",
            "/etc/passwd",
            "nest/inner",
            "..",
            "../../../../../evilp",
            "a\\b",
        ] {
            let err = prompt_copy(&repo, "implementer", bad, false)
                .expect_err(&format!("`{bad}` should have been refused"));
            assert!(
                format!("{err:#}").to_lowercase().contains("name"),
                "refusal for `{bad}` should name the problem: {err:#}"
            );
        }

        assert!(!prompts_dir.exists() || std::fs::read_dir(&prompts_dir).unwrap().next().is_none());
    }

    /// The end-to-end shape the task's own acceptance criteria name: copy a
    /// pipeline and a prompt, point the copy at the private prompt, promote
    /// it, and find the pipeline, the prompt and the skeleton under
    /// `.spoolway/` with `local/` left empty of all three.
    ///
    /// `pipeline_promote` reads the private pipeline back through
    /// `Pipelines::load`, which resolves the project's home path-based
    /// (`crate::local::dir_for`, through `crate::mux::project_home`) rather
    /// than off this test's own `Repo::home` field — so the whole body runs
    /// inside the one `with_home` that both `repo_for`'s `init` and that
    /// resolution have to agree on, unlike every test above that only ever
    /// writes and reads through `repo.local_dir()` itself.
    #[test]
    fn pipeline_promote_moves_the_pipeline_its_private_prompt_and_its_skeleton() {
        let (repo, home, _root_guard) = repo_for_home_aware("promote-e2e");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            prompt_copy(&repo, "implementer", "implementer-strict", false).unwrap();

            // Point the private pipeline's `implement` step at the private
            // prompt, the way a person editing it after `pipeline copy`
            // would.
            let pipeline_path =
                crate::local::pipelines_dir(&repo.local_dir()).join("default-strict.yml");
            let raw = std::fs::read_to_string(&pipeline_path).unwrap();
            let raw = raw.replace("prompt: implementer", "prompt: implementer-strict");
            // Guard against `default.yml`'s own shape drifting out from
            // under this rewrite and silently promoting the untouched
            // tracked prompt.
            assert!(raw.contains("implementer-strict"), "{raw}");
            std::fs::write(&pipeline_path, raw).unwrap();

            pipeline_promote(&repo, "default-strict", false).expect("promote");

            assert!(
                Pipelines::file_in(&repo.root, "default-strict").is_file(),
                "the pipeline must land in the tracked directory"
            );
            assert!(
                crate::prompt::path_for_tracked(&repo, "implementer-strict").is_file(),
                "the private prompt it names must move too"
            );
            assert!(
                repo.task_templates_dir()
                    .join("default-strict.md")
                    .is_file(),
                "its own skeleton must move too"
            );

            assert!(
                !crate::local::pipelines_dir(&repo.local_dir())
                    .join("default-strict.yml")
                    .exists(),
                "the private pipeline file must be gone"
            );
            assert!(
                !crate::local::prompts_dir(&repo.local_dir())
                    .join("implementer-strict")
                    .exists(),
                "the private prompt directory must be gone"
            );
            assert!(
                !crate::local::task_templates_dir(&repo.local_dir())
                    .join("default-strict.md")
                    .exists(),
                "the private skeleton must be gone"
            );

            // Nothing else was ever written under `local/` by this test, so
            // an empty (or absent) directory here is the whole layer gone,
            // not just these three files.
            let remaining: Vec<_> = walk_files(&repo.local_dir());
            assert!(remaining.is_empty(), "{remaining:?}");
        });
    }

    /// Every file still under `dir`, recursively — for asserting an
    /// emptied-out private layer without caring how many nested directories
    /// `pipeline promote` left behind.
    fn walk_files(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return found;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(walk_files(&path));
            } else {
                found.push(path);
            }
        }
        found
    }

    /// A promote that fails partway through must undo everything it already
    /// moved, rather than leave the project with some of a pipeline tracked
    /// and the rest still private.
    ///
    /// Here the pipeline file itself is the one item in the plan whose copy
    /// finishes before the failure: `pipeline_promote`'s copy loop copies
    /// the pipeline file tracked first, then reaches the private prompt it
    /// names. Making the tracked prompts directory read-only — the same "a
    /// read-only `.spoolway/prompts`" shape the task's own "how to see it"
    /// names — makes that prompt's own `copy_dir_all` fail at its
    /// `create_dir_all` outright, before either private source has been
    /// deleted.
    ///
    /// A correct promote leaves every file exactly where it was before it
    /// ran once any part of it fails: the pipeline file back under
    /// `local/`, nothing of the prompt ever landing tracked, every pipeline
    /// still loadable, and the same `pipeline promote` runnable again
    /// afterward. `pipeline_promote`'s copy loop undoes exactly that —
    /// removing the pipeline file's already-made tracked copy, since
    /// nothing was ever deleted privately to put back — once the prompt's
    /// own copy fails.
    #[test]
    fn a_promote_that_fails_partway_leaves_every_file_exactly_where_it_was() {
        use std::os::unix::fs::PermissionsExt;

        let (repo, home, _root_guard) = repo_for_home_aware("promote-atomic");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            prompt_copy(&repo, "implementer", "worker", false).unwrap();

            let pipeline_path =
                crate::local::pipelines_dir(&repo.local_dir()).join("default-strict.yml");
            let raw = std::fs::read_to_string(&pipeline_path).unwrap();
            let raw = raw.replace("prompt: implementer", "prompt: worker");
            assert!(raw.contains("prompt: worker"), "{raw}");
            std::fs::write(&pipeline_path, &raw).unwrap();

            let tracked_prompts_dir = repo.prompts_dir();
            let mut perms = std::fs::metadata(&tracked_prompts_dir)
                .unwrap()
                .permissions();
            let writable = perms.clone();
            perms.set_mode(0o555);
            std::fs::set_permissions(&tracked_prompts_dir, perms).unwrap();

            let err = pipeline_promote(&repo, "default-strict", false);

            // Restored before any assertion, so a failed one does not leave
            // a directory this test's own cleanup cannot remove.
            std::fs::set_permissions(&tracked_prompts_dir, writable).unwrap();

            let err = err.expect_err("the read-only tracked prompts directory must fail the move");
            assert!(
                format!("{err:#}").contains("worker"),
                "the failure should be the prompt move: {err:#}"
            );

            // The pipeline file must be back where it was, not left tracked
            // with nothing having caught up to it.
            assert!(
                !Pipelines::file_in(&repo.root, "default-strict").is_file(),
                "a failed promote must undo a part that already finished — the pipeline file \
                 must not be left tracked"
            );
            assert!(
                crate::local::pipelines_dir(&repo.local_dir())
                    .join("default-strict.yml")
                    .is_file(),
                "the private pipeline file must be restored so a retry has something to work \
                 from"
            );

            // Nothing of the prompt should have landed tracked, and the
            // private copy must still be there.
            assert!(
                !crate::prompt::directory_form(&repo, "worker").is_file(),
                "the prompt move itself never finished, so nothing should be tracked"
            );
            assert!(
                crate::local::prompts_dir(&repo.local_dir())
                    .join("worker")
                    .join(crate::assets::PROMPT_FILE)
                    .is_file(),
                "the private prompt must still be there"
            );

            // The project must still be able to load every pipeline.
            Pipelines::load(&repo.checkout, &repo.config)
                .expect("a failed promote must leave the project loadable");

            // And the same promote must be runnable again.
            pipeline_promote(&repo, "default-strict", false)
                .expect("a failed promote must leave something to retry from");
        });
    }

    /// A copy that fails partway *through* a directory must undo the
    /// partial copy it already made, not just the copies that finished
    /// before it.
    ///
    /// `worker` holds a file with no read permission, so `copy_dir_all`
    /// creates `worker`'s tracked directory, copies `PROMPT.md` into it,
    /// then fails reading `blocked.txt` — `worker`'s own destination is
    /// left half-populated rather than merely absent, unlike the
    /// read-only-tracked-prompts-dir case above where `create_dir_all`
    /// itself never gets anywhere. A correct promote removes that partial
    /// directory along with the pipeline file's own already-made copy,
    /// leaving nothing tracked and every private file untouched — nothing
    /// was ever deleted, since the copy loop runs in full before any
    /// delete does.
    #[test]
    fn a_promote_removes_its_own_partial_copy_when_a_directory_copy_fails_midway() {
        use std::os::unix::fs::PermissionsExt;

        let (repo, home, _root_guard) = repo_for_home_aware("promote-copy-rollback");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            prompt_copy(&repo, "implementer", "worker", false).unwrap();

            let pipeline_path =
                crate::local::pipelines_dir(&repo.local_dir()).join("default-strict.yml");
            let raw = std::fs::read_to_string(&pipeline_path).unwrap();
            let raw = raw.replace("prompt: implementer", "prompt: worker");
            assert!(raw.contains("prompt: worker"), "{raw}");
            std::fs::write(&pipeline_path, &raw).unwrap();

            let worker_dir = crate::local::prompts_dir(&repo.local_dir()).join("worker");
            let blocked = worker_dir.join("blocked.txt");
            std::fs::write(&blocked, b"private data").unwrap();
            let mut perms = std::fs::metadata(&blocked).unwrap().permissions();
            let writable = perms.clone();
            perms.set_mode(0o000);
            std::fs::set_permissions(&blocked, perms).unwrap();

            let err = pipeline_promote(&repo, "default-strict", false);

            std::fs::set_permissions(&blocked, writable).unwrap();

            let err = err.expect_err("the unreadable file must fail the directory copy");
            assert!(format!("{err:#}").contains("blocked.txt"), "{err:#}");

            let tracked_worker_dir = crate::prompt::directory_form(&repo, "worker")
                .parent()
                .unwrap()
                .to_path_buf();
            assert!(
                !tracked_worker_dir.exists(),
                "the partial tracked copy must be removed entirely, not left half-populated: {}",
                tracked_worker_dir.display()
            );
            assert!(!Pipelines::file_in(&repo.root, "default-strict").is_file());

            assert!(
                crate::local::pipelines_dir(&repo.local_dir())
                    .join("default-strict.yml")
                    .is_file()
            );
            assert!(worker_dir.join(crate::assets::PROMPT_FILE).is_file());
            assert!(blocked.is_file(), "nothing private was ever touched");

            pipeline_promote(&repo, "default-strict", false)
                .expect("a failed promote must leave something to retry from");
        });
    }

    /// A delete failing *after* an earlier delete in the same promote has
    /// already succeeded must undo both — not just the one that failed.
    ///
    /// Two prompts, `aaa` and `zzz`, sort in that order, so `aaa`'s delete
    /// runs and finishes before `zzz`'s is ever attempted. `zzz` holds a
    /// subdirectory made read-only, so `remove_dir_all` on it fails partway
    /// through — a real file inside is left behind. (A read-only
    /// `local/pipelines`, where the delete removes nothing at all, is a
    /// different case — see
    /// `a_promote_whose_first_delete_removes_nothing_rolls_back_cleanly`.)
    /// A correct promote restores `zzz`'s own source from its
    /// tracked copy, restores `aaa`'s too even though its own delete never
    /// failed, and then removes every tracked copy, leaving nothing
    /// promoted and every private file back.
    #[test]
    fn a_promote_undoes_an_earlier_delete_when_a_later_one_fails() {
        use std::os::unix::fs::PermissionsExt;

        let (repo, home, _root_guard) = repo_for_home_aware("promote-delete-rollback");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            prompt_copy(&repo, "implementer", "aaa", false).unwrap();
            prompt_copy(&repo, "reviewer", "zzz", false).unwrap();

            let pipeline_path =
                crate::local::pipelines_dir(&repo.local_dir()).join("default-strict.yml");
            let raw = std::fs::read_to_string(&pipeline_path).unwrap();
            let raw = raw
                .replace("prompt: implementer", "prompt: aaa")
                .replace("prompt: reviewer", "prompt: zzz");
            assert!(
                raw.contains("prompt: aaa") && raw.contains("prompt: zzz"),
                "{raw}"
            );
            std::fs::write(&pipeline_path, &raw).unwrap();

            let zzz_dir = crate::local::prompts_dir(&repo.local_dir()).join("zzz");
            let locked_dir = zzz_dir.join("locked");
            std::fs::create_dir_all(&locked_dir).unwrap();
            std::fs::write(locked_dir.join("inside.txt"), b"private data").unwrap();
            let mut locked_perms = std::fs::metadata(&locked_dir).unwrap().permissions();
            let locked_writable = locked_perms.clone();
            locked_perms.set_mode(0o555);
            std::fs::set_permissions(&locked_dir, locked_perms).unwrap();

            let err = pipeline_promote(&repo, "default-strict", false);

            // Restored before any assertion, same as the read-only-tracked-
            // prompts-dir test above — a failed assertion must not leave a
            // directory this test's own cleanup cannot remove.
            std::fs::set_permissions(&locked_dir, locked_writable).unwrap();

            let err = err.expect_err("the undeletable `locked` subdirectory must fail the move");
            assert!(format!("{err:#}").contains("zzz"), "{err:#}");

            // Nothing is left tracked — not the pipeline, not either prompt.
            assert!(!Pipelines::file_in(&repo.root, "default-strict").is_file());
            assert!(!crate::prompt::directory_form(&repo, "aaa").is_file());
            assert!(!crate::prompt::directory_form(&repo, "zzz").is_file());

            // Every private file is back — the pipeline, `aaa` (whose own
            // delete had already finished), and `zzz` (whose delete failed
            // partway through), including the file under the read-only
            // subdirectory.
            assert!(
                crate::local::pipelines_dir(&repo.local_dir())
                    .join("default-strict.yml")
                    .is_file()
            );
            assert!(
                crate::local::prompts_dir(&repo.local_dir())
                    .join("aaa")
                    .join(crate::assets::PROMPT_FILE)
                    .is_file(),
                "aaa's already-finished delete must be undone too"
            );
            assert!(
                locked_dir.join("inside.txt").is_file(),
                "zzz's own partially-deleted source must be fully restored"
            );

            Pipelines::load(&repo.checkout, &repo.config)
                .expect("a failed promote must leave the project loadable");

            pipeline_promote(&repo, "default-strict", false)
                .expect("a failed promote must leave something to retry from");
        });
    }

    /// A read-only `local/pipelines` — the task's own "the delete fails
    /// after the copy" case — rolls back to nothing tracked.
    ///
    /// The pipeline file is the first item deleted, and `remove_file` fails
    /// on it without removing anything. Nothing private is missing, so the
    /// rollback must not try to write the file back into that read-only
    /// folder. It used to, failed, and stopped with the pipeline and its
    /// prompt both tracked and private, so every command refused to load.
    #[test]
    fn a_promote_whose_first_delete_removes_nothing_rolls_back_cleanly() {
        use std::os::unix::fs::PermissionsExt;

        let (repo, home, _root_guard) = repo_for_home_aware("promote-readonly-private");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            prompt_copy(&repo, "implementer", "worker", false).unwrap();

            let private_pipelines = crate::local::pipelines_dir(&repo.local_dir());
            let pipeline_path = private_pipelines.join("default-strict.yml");
            let raw = std::fs::read_to_string(&pipeline_path).unwrap();
            let raw = raw.replace("prompt: implementer", "prompt: worker");
            assert!(raw.contains("prompt: worker"), "{raw}");
            std::fs::write(&pipeline_path, &raw).unwrap();

            let mut perms = std::fs::metadata(&private_pipelines).unwrap().permissions();
            let writable = perms.clone();
            perms.set_mode(0o555);
            std::fs::set_permissions(&private_pipelines, perms).unwrap();

            let err = pipeline_promote(&repo, "default-strict", false);

            // Restored before any assertion, same as the tests above.
            std::fs::set_permissions(&private_pipelines, writable).unwrap();

            let err = err.expect_err("the read-only private pipelines folder must fail the move");
            assert!(format!("{err:#}").contains("default-strict.yml"), "{err:#}");
            assert!(
                !format!("{err:#}").contains("restoring"),
                "nothing was removed, so nothing needed restoring: {err:#}"
            );

            assert!(!Pipelines::file_in(&repo.root, "default-strict").is_file());
            assert!(!crate::prompt::directory_form(&repo, "worker").is_file());
            assert!(pipeline_path.is_file());
            assert!(
                crate::local::prompts_dir(&repo.local_dir())
                    .join("worker")
                    .join(crate::assets::PROMPT_FILE)
                    .is_file()
            );

            Pipelines::load(&repo.checkout, &repo.config)
                .expect("a failed promote must leave the project loadable");

            pipeline_promote(&repo, "default-strict", false)
                .expect("a failed promote must leave something to retry from");
        });
    }

    /// A private prompt folder holding a symlinked directory is refused
    /// before `pipeline_promote` moves anything — `copy_dir_all` cannot
    /// copy one correctly (`std::fs::copy` errors out on a symlink that
    /// points at a directory), so the whole promote must bail out while the
    /// pipeline file is still private, rather than land it tracked and then
    /// fail on the prompt that names it.
    #[test]
    fn pipeline_promote_refuses_a_prompt_holding_a_symlinked_directory() {
        let (repo, home, _root_guard) = repo_for_home_aware("promote-symlink");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            prompt_copy(&repo, "implementer", "worker", false).unwrap();

            let pipeline_path =
                crate::local::pipelines_dir(&repo.local_dir()).join("default-strict.yml");
            let raw = std::fs::read_to_string(&pipeline_path).unwrap();
            let raw = raw.replace("prompt: implementer", "prompt: worker");
            assert!(raw.contains("prompt: worker"), "{raw}");
            std::fs::write(&pipeline_path, &raw).unwrap();

            let worker_dir = crate::local::prompts_dir(&repo.local_dir()).join("worker");
            let target_dir = worker_dir.parent().unwrap().join("elsewhere");
            std::fs::create_dir_all(&target_dir).unwrap();
            std::os::unix::fs::symlink(&target_dir, worker_dir.join("assets")).unwrap();

            let err = pipeline_promote(&repo, "default-strict", false)
                .expect_err("a symlinked directory inside the prompt must be refused");
            assert!(format!("{err:#}").contains("worker"), "{err:#}");

            // Refused before anything moved — the pipeline file must still
            // be private, not land tracked ahead of the prompt's own
            // refusal.
            assert!(
                !Pipelines::file_in(&repo.root, "default-strict").is_file(),
                "nothing should have moved yet"
            );
            assert!(
                crate::local::pipelines_dir(&repo.local_dir())
                    .join("default-strict.yml")
                    .is_file()
            );
        });
    }

    /// `pipeline promote` on a name with no private pipeline is refused by
    /// name.
    #[test]
    fn pipeline_promote_refuses_an_unknown_name() {
        let (repo, _root_guard) = repo_for("promote-unknown");
        let err = pipeline_promote(&repo, "nosuchpipeline", false).unwrap_err();
        assert!(
            format!("{err:#}").contains("no private pipeline named"),
            "{err:#}"
        );
    }

    /// `promote <tracked name>` — a name that is already tracked, with no
    /// private file of its own at all — says plainly that the name is
    /// already tracked, rather than the generic "no private pipeline named"
    /// a person reads the same way whether the name is missing outright or
    /// already promoted.
    #[test]
    fn pipeline_promote_on_an_already_tracked_name_says_so() {
        let (repo, _root_guard) = repo_for("promote-already-tracked");
        let err = pipeline_promote(&repo, "default", false).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("already tracked"), "{message}");
    }

    /// A private pipeline whose name already belongs to a tracked one is
    /// refused rather than overwriting it — `pipeline copy` already
    /// prevents this from `copy`'s own side, but `promote` checks again in
    /// case the tracked file arrived afterwards.
    #[test]
    fn pipeline_promote_refuses_a_clash_with_a_tracked_pipeline() {
        let (repo, _root_guard) = repo_for("promote-tracked-clash");
        pipeline_copy(&repo, "default", "default-strict", false).unwrap();
        // Land a tracked pipeline by this name after the private copy was
        // made, so `pipeline copy` itself never got a chance to refuse it.
        std::fs::write(
            Pipelines::file_in(&repo.root, "default-strict"),
            "steps:\n  - id: solo\n    agent: pi\n    model: m\n    on_pass: done\n",
        )
        .unwrap();

        let err = pipeline_promote(&repo, "default-strict", false).unwrap_err();
        assert!(format!("{err:#}").contains("already exists"), "{err:#}");
    }

    /// A private pipeline's own `prompt:` is never typed through
    /// `pipeline_copy`'s or `prompt_copy`'s `<from>`/`<to>`, so nothing
    /// catches it earlier — a name like `../evil` walking outside
    /// `local/prompts/` must still be refused the moment `pipeline_promote`
    /// goes to resolve it privately, before anything is moved.
    ///
    /// `pipeline_promote` reads the private pipeline back through
    /// `Pipelines::load`, path-based, so this needs the same `with_home`
    /// `repo_for_home_aware` sets up for the clash tests below.
    #[test]
    fn pipeline_promote_refuses_a_pipeline_naming_a_non_plain_prompt() {
        let (repo, home, _root_guard) = repo_for_home_aware("promote-bad-prompt-name");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            let pipeline_path =
                crate::local::pipelines_dir(&repo.local_dir()).join("default-strict.yml");
            let raw = std::fs::read_to_string(&pipeline_path).unwrap();
            let raw = raw.replace("prompt: implementer", "prompt: ../evil");
            assert!(raw.contains("../evil"), "{raw}");
            std::fs::write(&pipeline_path, &raw).unwrap();

            let err = pipeline_promote(&repo, "default-strict", false).unwrap_err();
            assert!(
                format!("{err:#}").contains("is not a valid prompt name"),
                "{err:#}"
            );

            assert!(
                !Pipelines::file_in(&repo.root, "default-strict").is_file(),
                "a refused prompt name must leave the pipeline file exactly where it was"
            );
            assert!(
                pipeline_path.is_file(),
                "the private pipeline file must still be there to retry from"
            );
            assert_eq!(
                std::fs::read_to_string(&pipeline_path).unwrap(),
                raw,
                "nothing in the private pipeline itself was touched"
            );
        });
    }

    /// `task_template:` is raw YAML the pipeline parser never validates as
    /// a filename, and `pipeline_promote` joins it straight onto both
    /// `local/templates/tasks/` and the tracked templates directory. A
    /// private pipeline naming `task_template: ../../../evil` must be
    /// refused the same way a non-plain `prompt:` already is, before
    /// either join ever happens — see `refuse_unless_plain_name`.
    // covers: standards — path traversal through an unvalidated task_template:
    #[test]
    fn pipeline_promote_refuses_a_pipeline_naming_a_non_plain_task_template() {
        let (repo, home, _root_guard) = repo_for_home_aware("promote-bad-task-template-name");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            let pipeline_path =
                crate::local::pipelines_dir(&repo.local_dir()).join("default-strict.yml");
            let raw = std::fs::read_to_string(&pipeline_path).unwrap();
            let raw = format!("task_template: ../../../evil\n{raw}");
            std::fs::write(&pipeline_path, &raw).unwrap();

            let err = pipeline_promote(&repo, "default-strict", false).unwrap_err();
            assert!(
                format!("{err:#}").contains("is not a valid task template name"),
                "{err:#}"
            );

            assert!(
                !Pipelines::file_in(&repo.root, "default-strict").is_file(),
                "a refused task_template name must leave the pipeline file exactly where it was"
            );
            assert!(
                pipeline_path.is_file(),
                "the private pipeline file must still be there to retry from"
            );
        });
    }

    /// A clash found only on the *last* destination `pipeline_promote`
    /// checks — the skeleton, after the pipeline itself (and any private
    /// prompt) would already have passed their own checks — must still
    /// refuse before anything is moved. `default`'s own `implement` step
    /// names the tracked prompt `implementer`, so nothing here ever reaches
    /// the prompt loop at all: the whole plan is just the pipeline and its
    /// skeleton, and the skeleton is the one entry planted to clash.
    ///
    /// Like the end-to-end test above, `pipeline_promote` reads the private
    /// pipeline back through `Pipelines::load`, path-based, so the whole
    /// body has to run inside the one `with_home` `repo_for_home_aware`
    /// and that resolution agree on.
    #[test]
    fn pipeline_promote_refuses_a_skeleton_clash_without_moving_anything_first() {
        let (repo, home, _root_guard) = repo_for_home_aware("promote-skeleton-clash");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            // Land a tracked skeleton by this name after the private copy
            // was made — the pipeline file itself has no tracked
            // counterpart, so only this last check in the plan ever fires.
            std::fs::write(
                repo.task_templates_dir().join("default-strict.md"),
                "the tracked skeleton\n",
            )
            .unwrap();

            let err = pipeline_promote(&repo, "default-strict", false).unwrap_err();
            assert!(
                format!("{err:#}").contains("already has a tracked skeleton"),
                "{err:#}"
            );

            assert!(
                !Pipelines::file_in(&repo.root, "default-strict").exists(),
                "a later clash must leave the pipeline file exactly where it was, not \
                 half-moved"
            );
            assert!(
                crate::local::pipelines_dir(&repo.local_dir())
                    .join("default-strict.yml")
                    .is_file(),
                "the private pipeline file must still be there to retry from"
            );
            assert_eq!(
                std::fs::read_to_string(repo.task_templates_dir().join("default-strict.md"))
                    .unwrap(),
                "the tracked skeleton\n",
                "the tracked skeleton that caused the refusal must be untouched"
            );
        });
    }

    /// `pipeline_promote` used to move `<name>.md` regardless of what the
    /// pipeline's own `task_template:` named, which left a pipeline naming
    /// a differently-named private skeleton still depending on it privately
    /// after promote. It must move the skeleton the pipeline actually
    /// names instead.
    // covers: promote moves the skeleton the pipeline actually names
    #[test]
    fn pipeline_promote_moves_the_skeleton_task_template_names_not_the_pipelines_own_name() {
        let (repo, home, _root_guard) = repo_for_home_aware("promote-task-template-name");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();

            let pipeline_path =
                crate::local::pipelines_dir(&repo.local_dir()).join("default-strict.yml");
            let raw = std::fs::read_to_string(&pipeline_path).unwrap();
            std::fs::write(&pipeline_path, format!("task_template: myskel\n{raw}")).unwrap();

            let skeleton_dir = crate::local::task_templates_dir(&repo.local_dir());
            std::fs::rename(
                skeleton_dir.join("default-strict.md"),
                skeleton_dir.join("myskel.md"),
            )
            .unwrap();

            pipeline_promote(&repo, "default-strict", false).expect("promote");

            assert!(
                repo.task_templates_dir().join("myskel.md").is_file(),
                "the skeleton `task_template:` names must move, not `default-strict.md`"
            );
            assert!(
                !repo.task_templates_dir().join("default-strict.md").exists(),
                "nothing must be written under the pipeline's own name instead"
            );
            assert!(
                !skeleton_dir.join("myskel.md").exists(),
                "the private skeleton must be gone"
            );
        });
    }

    /// A skeleton another private pipeline also names is not this promote's
    /// alone to move — doing so would silently pull it out from under the
    /// private pipeline still depending on it.
    // covers: promote refuses when that skeleton is shared
    #[test]
    fn pipeline_promote_refuses_a_skeleton_shared_with_another_private_pipeline() {
        let (repo, home, _root_guard) = repo_for_home_aware("promote-skeleton-shared");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            pipeline_copy(&repo, "default", "default-stricter", false).unwrap();

            let local = repo.local_dir();
            let skeleton_dir = crate::local::task_templates_dir(&local);
            std::fs::remove_file(skeleton_dir.join("default-stricter.md")).unwrap();
            std::fs::rename(
                skeleton_dir.join("default-strict.md"),
                skeleton_dir.join("myskel.md"),
            )
            .unwrap();

            for to in ["default-strict", "default-stricter"] {
                let pipeline_path = crate::local::pipelines_dir(&local).join(format!("{to}.yml"));
                let raw = std::fs::read_to_string(&pipeline_path).unwrap();
                std::fs::write(&pipeline_path, format!("task_template: myskel\n{raw}")).unwrap();
            }

            let err = pipeline_promote(&repo, "default-strict", false).unwrap_err();
            assert!(format!("{err:#}").contains("also the skeleton"), "{err:#}");
            assert!(
                !Pipelines::file_in(&repo.root, "default-strict").exists(),
                "the refusal must leave nothing moved"
            );
            assert!(
                skeleton_dir.join("myskel.md").is_file(),
                "the shared skeleton must still be private"
            );
        });
    }

    /// A main checkout with a private `default-strict` pipeline, its prompt
    /// and its skeleton, plus a second [`Repo`] for a self-made linked
    /// worktree of it on `task/x` — returned as `(main, worktree, home,
    /// guard)`. Both share one project home, so the private layer is the
    /// same one a person would see from either checkout.
    fn promote_worktree_fixture(name: &str) -> (Repo, Repo, PathBuf, crate::scratch::ScratchRoot) {
        let (repo, home, guard) = repo_for_home_aware(name);
        let git = |dir: &Path, args: &[&str]| {
            crate::repo::run(dir, "git", args)
                .unwrap_or_else(|e| panic!("git {args:?} in {dir:?}: {e:#}"))
        };
        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            prompt_copy(&repo, "implementer", "implementer-strict", false).unwrap();
            let path = crate::local::pipelines_dir(&repo.local_dir()).join("default-strict.yml");
            let raw = std::fs::read_to_string(&path).unwrap();
            let raw = raw.replace("prompt: implementer", "prompt: implementer-strict");
            assert!(raw.contains("implementer-strict"), "{raw}");
            std::fs::write(&path, raw).unwrap();
        });
        git(&repo.root, &["config", "user.email", "t@example.com"]);
        git(&repo.root, &["config", "user.name", "t"]);
        git(&repo.root, &["add", "-A"]);
        git(&repo.root, &["commit", "-q", "-m", "init"]);
        let wt = repo.root.parent().unwrap().join(format!(
            "{}-wt",
            repo.root.file_name().unwrap().to_string_lossy()
        ));
        git(
            &repo.root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/x",
                wt.to_str().unwrap(),
            ],
        );
        let mut worktree = repo.clone();
        worktree.checkout = crate::platform::PathExt::canonical(&wt).unwrap();
        (repo, worktree, home, guard)
    }

    /// In a self-made worktree every destination is the worktree's own
    /// `.spoolway/`, the private files are gone, and the main checkout's
    /// tracked files are untouched.
    #[test]
    fn pipeline_promote_in_a_worktree_writes_the_worktrees_own_setup() {
        let (repo, worktree, home, _guard) = promote_worktree_fixture("promote-wt");

        crate::platform::test_home::with_home(&home, || {
            pipeline_promote(&worktree, "default-strict", false).expect("promote")
        });

        assert!(Pipelines::file_in(&worktree.checkout, "default-strict").is_file());
        assert!(
            crate::prompt::directory_form_in(&worktree.checkout, "implementer-strict").is_file()
        );
        assert!(
            tracked_skeleton_path_in(&worktree.checkout, "default-strict").is_file(),
            "the skeleton must land in the worktree"
        );
        assert!(
            !Pipelines::file_in(&repo.root, "default-strict").exists()
                && !crate::prompt::directory_form_in(&repo.root, "implementer-strict").exists()
                && !tracked_skeleton_path_in(&repo.root, "default-strict").exists(),
            "the main checkout's tracked files must not change"
        );
        assert!(
            !crate::local::pipelines_dir(&repo.local_dir())
                .join("default-strict.yml")
                .exists(),
            "the private pipeline must be gone"
        );
        assert!(
            !crate::local::prompts_dir(&repo.local_dir())
                .join("implementer-strict")
                .exists(),
            "the private prompt must be gone"
        );
    }

    /// A name only the main checkout tracks is refused before anything
    /// moves — the worktree's own branch may not have that commit — and the
    /// refusal names the clashing file.
    #[test]
    fn pipeline_promote_in_a_worktree_refuses_what_only_the_main_checkout_tracks() {
        let (repo, worktree, home, _guard) = promote_worktree_fixture("promote-wt-clash");
        let root_pipeline = Pipelines::file_in(&repo.root, "default-strict");
        let root_prompt = crate::prompt::directory_form_in(&repo.root, "implementer-strict");
        let root_skeleton = tracked_skeleton_path_in(&repo.root, "default-strict");
        let write = |path: &Path| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        };

        for clash in [&root_skeleton, &root_prompt, &root_pipeline] {
            write(clash);
            let err = crate::platform::test_home::with_home(&home, || {
                pipeline_promote(&worktree, "default-strict", false)
            })
            .unwrap_err();
            assert!(
                format!("{err:#}").contains(&clash.display().to_string()),
                "{err:#}"
            );
            assert!(
                !Pipelines::file_in(&worktree.checkout, "default-strict").exists()
                    && !tracked_skeleton_path_in(&worktree.checkout, "default-strict").exists()
                    && !crate::prompt::directory_form_in(&worktree.checkout, "implementer-strict")
                        .exists(),
                "a refusal must move nothing"
            );
            assert!(
                crate::local::pipelines_dir(&repo.local_dir())
                    .join("default-strict.yml")
                    .is_file(),
                "the private pipeline must stay"
            );
            std::fs::remove_file(clash).unwrap();
        }
    }

    /// A worktree promote tells the reader the main checkout has no copy of
    /// the pipeline until the branch merges, in the words the shared
    /// `TrackedWrite::note` does not use.
    #[test]
    fn promoted_note_says_the_main_checkout_runs_without_the_files() {
        assert_eq!(
            promoted_note("task/x"),
            "  the main checkout runs without these files until task/x merges"
        );
    }

    /// The override line promises an effect only when the main checkout, the
    /// one the dispatcher reads, now has the pipeline.
    #[test]
    fn applying_note_waits_for_the_merge_from_a_worktree() {
        assert_eq!(
            applying_note("p.yml", None),
            "  p.yml already exists and will start applying now that it is tracked"
        );
        assert_eq!(
            applying_note("p.yml", Some("task/x")),
            "  p.yml already exists and will start applying once task/x merges"
        );
    }

    /// Writes a queue file for the rename tests: a task on `pipeline`,
    /// standing at `stage`.
    fn queue_task(repo: &Repo, id: &str, pipeline: &str, stage: &str) {
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        crate::task::Task::parse(
            repo.queue_dir().join(format!("{id}.md")),
            &format!("---\nid: {id}\nstage: {stage}\npipeline: {pipeline}\n---\n## Goal\nx\n"),
        )
        .unwrap()
        .save()
        .unwrap();
    }

    /// The pipeline a queued task names right now.
    fn pipeline_of(repo: &Repo, id: &str) -> String {
        repo.task(id).unwrap().front.pipeline.unwrap()
    }

    /// The whole settling of a clash: a private `default` beside the tracked
    /// one holds only its own tasks, `pipeline rename` moves them onto the
    /// new name, and that task then routes on the private pipeline's steps,
    /// not the tracked pipeline's. Fails before the change at the first
    /// `load`, which refused the whole set.
    #[test]
    fn pipeline_rename_settles_a_clash_and_the_task_keeps_its_private_steps() {
        let (repo, home, _root_guard) = repo_for_home_aware("rename-clash");
        crate::platform::test_home::with_home(&home, || {
            let dir = crate::local::pipelines_dir(&repo.local_dir());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("default.yml"),
                "steps:\n  - id: solo\n    agent: pi\n    model: m\n    on_pass: done\n",
            )
            .unwrap();
            pipeline_copy(&repo, "default", "other", false).unwrap();
            queue_task(&repo, "mine", "default", "queued");
            queue_task(&repo, "theirs", "other", "queued");

            let set = Pipelines::load(&repo.checkout, &repo.config).unwrap();
            assert!(set.clashes.contains_key("default"));
            let held = set.for_task(&repo.task("mine").unwrap()).unwrap_err();
            assert!(
                format!("{held:#}").contains("spoolway pipeline rename default <new-name>"),
                "{held:#}"
            );
            assert!(set.for_task(&repo.task("theirs").unwrap()).is_ok());

            pipeline_rename(&repo, "default", "default-mine", false).unwrap();

            assert!(!dir.join("default.yml").exists());
            assert!(dir.join("default-mine.yml").is_file());
            assert_eq!(pipeline_of(&repo, "mine"), "default-mine");
            assert_eq!(pipeline_of(&repo, "theirs"), "other");
            let set = Pipelines::load(&repo.checkout, &repo.config).unwrap();
            assert!(set.clashes.is_empty());
            let steps = &set.for_task(&repo.task("mine").unwrap()).unwrap().steps;
            assert_eq!(
                steps.len(),
                2,
                "the private pipeline's steps, solo and blocked"
            );
            assert_eq!(steps[0].id, "solo");
        });
    }

    /// A paused task follows its pipeline too, and the private skeleton
    /// moves with it, so `queue add` on the new name finds it.
    #[test]
    fn pipeline_rename_moves_a_stopped_task_and_the_private_skeleton() {
        let (repo, _root_guard) = repo_for("rename-moves");
        pipeline_copy(&repo, "default", "mine", false).unwrap();
        queue_task(&repo, "waiting", "mine", "paused");
        let templates = crate::local::task_templates_dir(&repo.local_dir());

        pipeline_rename(&repo, "mine", "mine-2", false).unwrap();

        assert_eq!(pipeline_of(&repo, "waiting"), "mine-2");
        assert!(templates.join("mine-2.md").is_file());
        assert!(!templates.join("mine.md").exists());
    }

    /// A new name that is already taken, tracked or private, is refused and
    /// nothing is touched.
    #[test]
    fn pipeline_rename_refuses_a_taken_new_name() {
        let (repo, _root_guard) = repo_for("rename-taken");
        pipeline_copy(&repo, "default", "mine", false).unwrap();
        pipeline_copy(&repo, "default", "yours", false).unwrap();
        queue_task(&repo, "t", "mine", "queued");

        for taken in ["default", "yours"] {
            let err = pipeline_rename(&repo, "mine", taken, false).unwrap_err();
            let said = format!("{err:#}");
            assert!(said.contains("already exists"), "{said}");
            assert!(
                said.contains("choose a different `<new>`") && !said.contains("<to>"),
                "rename has no `<to>` argument: {said}"
            );
        }

        let templates = crate::local::task_templates_dir(&repo.local_dir());
        std::fs::write(templates.join("fresh.md"), "MINE\n").unwrap();
        let said = format!(
            "{:#}",
            pipeline_rename(&repo, "mine", "fresh", false).unwrap_err()
        );
        assert!(
            said.contains("choose a different `<new>`") && !said.contains("<to>"),
            "{said}"
        );

        assert!(
            crate::local::pipelines_dir(&repo.local_dir())
                .join("mine.yml")
                .is_file()
        );
        assert_eq!(pipeline_of(&repo, "t"), "mine");
    }

    /// A task on a step may have a lane working it, so the rename waits for
    /// it and changes nothing — not the file, not the tasks beside it.
    #[test]
    fn pipeline_rename_refuses_while_a_task_on_it_is_on_a_step() {
        let (repo, _root_guard) = repo_for("rename-running");
        pipeline_copy(&repo, "default", "mine", false).unwrap();
        queue_task(&repo, "idle", "mine", "queued");
        queue_task(&repo, "busy", "mine", "implement");

        let err = pipeline_rename(&repo, "mine", "mine-2", false).unwrap_err();
        assert!(
            format!("{err:#}").contains("`busy` (at `implement`)"),
            "{err:#}"
        );

        assert!(
            crate::local::pipelines_dir(&repo.local_dir())
                .join("mine.yml")
                .is_file()
        );
        assert_eq!(pipeline_of(&repo, "idle"), "mine");
        assert_eq!(pipeline_of(&repo, "busy"), "mine");
    }

    /// A task that finished just before the clash appeared still sits in the
    /// queue at `done`, and nothing runs for it again, so it is moved like a
    /// queued one. Before the change `done` counted as a step and the rename
    /// refused, leaving the person to edit files by hand.
    #[test]
    fn pipeline_rename_moves_a_task_that_is_done() {
        let (repo, _root_guard) = repo_for("rename-done");
        pipeline_copy(&repo, "default", "mine", false).unwrap();
        queue_task(&repo, "finished", "mine", "done");

        pipeline_rename(&repo, "mine", "mine-2", false).unwrap();

        assert_eq!(pipeline_of(&repo, "finished"), "mine-2");
    }

    /// A task drafted in `pending/` and a job in the user's own `jobs.toml`
    /// name the pipeline the same way a queued task does, and would run the
    /// tracked pipeline's steps once queued or fired. Both follow the rename;
    /// a job in the tracked store is shared, so it stays and is named. Fails
    /// before the change: neither was looked at.
    #[test]
    fn pipeline_rename_moves_drafted_tasks_and_user_jobs_and_names_tracked_ones() {
        let (repo, _root_guard) = repo_for("rename-pending-jobs");
        pipeline_copy(&repo, "default", "mine", false).unwrap();
        let pending = repo.pending_dir();
        std::fs::write(
            pending.join("draft.md"),
            "---\nid: draft\ngroup: g\npipeline: mine\n---\n## Goal\nx\n",
        )
        .unwrap();
        std::fs::write(
            pending.join("other.md"),
            "---\nid: other\ngroup: g\npipeline: default\n---\n## Goal\nx\n",
        )
        .unwrap();
        let job = |pipeline: &str| {
            format!(
                "[jobs.nightly]\nschedule = \"0 3 * * *\"\npipeline = \"{pipeline}\"\n\
                 routine = \"nightly\"\n"
            )
        };
        std::fs::write(repo.user_jobs_file(), job("mine")).unwrap();
        std::fs::create_dir_all(repo.jobs_file().parent().unwrap()).unwrap();
        std::fs::write(
            repo.jobs_file(),
            job("mine")
                .replace("nightly]", "shared]")
                .replace("\"nightly\"", "\"shared\""),
        )
        .unwrap();

        pipeline_rename(&repo, "mine", "mine-2", false).unwrap();

        let draft = std::fs::read_to_string(pending.join("draft.md")).unwrap();
        assert!(draft.contains("pipeline: mine-2\n"), "{draft}");
        assert!(draft.contains("## Goal\nx\n"), "{draft}");
        let other = std::fs::read_to_string(pending.join("other.md")).unwrap();
        assert!(other.contains("pipeline: default\n"), "{other}");
        let jobs = crate::jobs::load(&repo).unwrap();
        let pipeline_of_job = |name: &str| {
            jobs.iter()
                .find(|job| job.name == name)
                .map(|job| job.spec.pipeline.clone())
        };
        assert_eq!(pipeline_of_job("nightly").as_deref(), Some("mine-2"));
        assert_eq!(pipeline_of_job("shared").as_deref(), Some("mine"));
    }

    /// A queue or pending file that will not parse and may name the pipeline
    /// stops the rename before anything changes: left alone, it would keep
    /// the old name and run the tracked pipeline's steps once mended. A broken
    /// file that names another pipeline is none of its business. Fails before
    /// the change: such files were skipped without a word.
    #[test]
    fn pipeline_rename_refuses_an_unreadable_file_that_may_name_it() {
        let (repo, _root_guard) = repo_for("rename-unreadable");
        pipeline_copy(&repo, "default", "mine", false).unwrap();
        queue_task(&repo, "fine", "mine", "queued");
        let broken_queue = repo.queue_dir().join("broken.md");
        std::fs::write(
            &broken_queue,
            "---\nid: broken\nstage: [\npipeline: mine\n---\n",
        )
        .unwrap();
        let unrelated = repo.queue_dir().join("unrelated.md");
        std::fs::write(
            &unrelated,
            "---\nid: unrelated\nstage: [\npipeline: other\n---\n",
        )
        .unwrap();

        let said = format!(
            "{:#}",
            pipeline_rename(&repo, "mine", "mine-2", false).unwrap_err()
        );
        assert!(said.contains(&broken_queue.display().to_string()), "{said}");
        assert!(!said.contains("unrelated.md"), "{said}");
        assert!(said.contains("Nothing was changed"), "{said}");
        assert_eq!(pipeline_of(&repo, "fine"), "mine");

        std::fs::remove_file(&broken_queue).unwrap();
        let broken_draft = repo.pending_dir().join("draft.md");
        std::fs::write(
            &broken_draft,
            "---\nid: draft\ngroup: [\npipeline: \"mine\"\n---\n",
        )
        .unwrap();
        let said = format!(
            "{:#}",
            pipeline_rename(&repo, "mine", "mine-2", false).unwrap_err()
        );
        assert!(said.contains(&broken_draft.display().to_string()), "{said}");

        std::fs::remove_file(&broken_draft).unwrap();
        pipeline_rename(&repo, "mine", "mine-2", false).unwrap();
        assert_eq!(pipeline_of(&repo, "fine"), "mine-2");
    }

    /// When a task cannot be moved, the private file keeps its name, so the
    /// tasks still on it stay with the private pipeline instead of falling
    /// onto the tracked one, the error names the one left, and running the
    /// command again finishes the job. Fails before the change: the file was
    /// renamed first and the loop aborted part way, stranding the rest on the
    /// old name with no way to run the command again.
    #[test]
    fn pipeline_rename_keeps_the_file_when_a_task_cannot_be_moved() {
        use std::os::unix::fs::PermissionsExt;
        let (repo, _root_guard) = repo_for("rename-stuck");
        pipeline_copy(&repo, "default", "mine", false).unwrap();
        queue_task(&repo, "t", "mine", "queued");
        let queue = repo.queue_dir();
        std::fs::set_permissions(&queue, std::fs::Permissions::from_mode(0o555)).unwrap();
        let restore = || std::fs::set_permissions(&queue, std::fs::Permissions::from_mode(0o755));
        if std::fs::write(queue.join(".probe"), "").is_ok() {
            // Running as a user the mode does not bind: nothing can fail.
            std::fs::remove_file(queue.join(".probe")).unwrap();
            restore().unwrap();
            return;
        }

        let outcome = pipeline_rename(&repo, "mine", "mine-2", false);
        restore().unwrap();

        let said = format!("{:#}", outcome.unwrap_err());
        assert!(said.contains("task `t`"), "{said}");
        assert!(said.contains("pipeline: mine-2"), "{said}");
        let pipelines = crate::local::pipelines_dir(&repo.local_dir());
        assert!(pipelines.join("mine.yml").is_file());
        assert!(!pipelines.join("mine-2.yml").exists());
        assert_eq!(pipeline_of(&repo, "t"), "mine");

        pipeline_rename(&repo, "mine", "mine-2", false).unwrap();
        assert_eq!(pipeline_of(&repo, "t"), "mine-2");
        assert!(pipelines.join("mine-2.yml").is_file());
    }

    /// Home mode keeps the whole setup private, so no name there can clash
    /// with a tracked one and there is no `local/pipelines/` to rename in.
    /// The refusal says so and points at the file to rename by hand.
    #[test]
    fn pipeline_rename_is_refused_in_home_mode() {
        let root = crate::scratch::root("pipeline-cmd-rename-home-mode");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "main"]);
        let fake_home = root.parent().unwrap().join(format!(
            "{}-realhome",
            root.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&fake_home);

        crate::platform::test_home::with_home(&fake_home, || {
            let clone = crate::repo::create_workspace(&root).unwrap();
            let pipelines_dir = clone.config_dir().join("pipelines");
            std::fs::create_dir_all(&pipelines_dir).unwrap();
            std::fs::write(
                pipelines_dir.join("mine.yml"),
                "steps:\n  - id: solo\n    agent: pi\n    model: m\n    on_pass: done\n",
            )
            .unwrap();
            let repo = Repo {
                borrowed: false,
                started_in_lane: false,
                lane_env: false,
                checkout: root.to_path_buf(),
                root: root.to_path_buf(),
                config: Config::default(),
                home: crate::mux::project_home(&root).unwrap(),
            };

            let said = format!(
                "{:#}",
                pipeline_rename(&repo, "mine", "mine-2", false).unwrap_err()
            );
            assert!(said.contains("keeps its whole setup private"), "{said}");
            assert!(
                said.contains(&pipelines_dir.display().to_string()),
                "{said}"
            );
            assert!(pipelines_dir.join("mine.yml").is_file());
        });

        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&fake_home).ok();
    }

    /// `--json pipeline rename` carries the two paths and what moved, by kind
    /// — scripts read these keys. Fails before the change: the payload was
    /// built inline in the command and could not be checked.
    #[test]
    fn pipeline_rename_json_names_the_files_and_the_moved_tasks() {
        let value = rename_json(
            Path::new("/p/mine.yml"),
            Path::new("/p/mine-2.yml"),
            &["a".to_string(), "b".to_string()],
            &["/pending/draft.md".to_string()],
            &["nightly".to_string()],
            &["shared"],
        );
        assert_eq!(
            value,
            serde_json::json!({
                "renamed": {"from": "/p/mine.yml", "to": "/p/mine-2.yml"},
                "moved": ["a", "b"],
                "moved_pending": ["/pending/draft.md"],
                "moved_jobs": ["nightly"],
                "shared_jobs_left": ["shared"],
            })
        );
    }

    /// `pipeline list` shows a clashed name, held, with the line that settles
    /// it: the name leaves the loaded set, and a list without it would hide
    /// the name the rename refusals send the person to look up. Fails before
    /// the change: `build_list` had no `clashes`.
    #[test]
    fn build_list_carries_a_name_clash() {
        let mut pipelines = Pipelines::builtin();
        pipelines.clashes.insert(
            "hotfix".to_string(),
            crate::pipeline::Clash {
                tracked: PathBuf::from("/r/.spoolway/pipelines/hotfix.yml"),
                private: PathBuf::from("/h/local/pipelines/hotfix.yml"),
            },
        );

        let value = serde_json::to_value(build_list(&pipelines)).unwrap();

        let clashes = value["clashes"].as_array().expect("a clashes array");
        assert_eq!(clashes.len(), 1, "{value}");
        assert_eq!(clashes[0]["name"], "hotfix");
        assert_eq!(clashes[0]["tracked"], "/r/.spoolway/pipelines/hotfix.yml");
        assert_eq!(clashes[0]["private"], "/h/local/pipelines/hotfix.yml");
        assert!(
            clashes[0]["held"]
                .as_str()
                .unwrap()
                .contains("spoolway pipeline rename hotfix <new-name>"),
            "{value}"
        );
    }

    /// Only a private pipeline is renamed: a tracked one is shared with the
    /// team, and an unknown name has nothing to rename.
    #[test]
    fn pipeline_rename_refuses_a_tracked_or_unknown_old_name() {
        let (repo, _root_guard) = repo_for("rename-old");
        for old in ["default", "nosuch"] {
            let err = pipeline_rename(&repo, old, "x", false).unwrap_err();
            assert!(
                format!("{err:#}").contains("no private pipeline named"),
                "{err:#}"
            );
        }
    }

    /// A lane does not change the person's setup, so it cannot rename a
    /// private pipeline either.
    #[test]
    fn pipeline_rename_refuses_in_a_lane() {
        let (repo, _root_guard) = repo_for("rename-lane");
        pipeline_copy(&repo, "default", "mine", false).unwrap();
        let lane_dir = repo.worktree_root().join("lane");
        crate::repo::run(
            &repo.root,
            "git",
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/lane",
                lane_dir.to_str().unwrap(),
            ],
        )
        .unwrap();
        let mut lane = repo.clone();
        lane.checkout = lane_dir;

        let err = pipeline_rename(&lane, "mine", "mine-2", false).unwrap_err();
        assert!(
            format!("{err:#}").contains("a lane does not change the project's setup"),
            "{err:#}"
        );
        assert!(
            crate::local::pipelines_dir(&repo.local_dir())
                .join("mine.yml")
                .is_file()
        );
    }

    /// A borrowed worktree and a lane worktree are refused with the shared
    /// function's messages, and nothing moves.
    #[test]
    fn pipeline_promote_refuses_a_borrowed_and_a_lane_worktree() {
        let (repo, worktree, _home, _guard) = promote_worktree_fixture("promote-wt-refuse");

        let mut borrowed = worktree.clone();
        borrowed.checkout = repo.root.clone();
        borrowed.borrowed = true;
        let err = pipeline_promote(&borrowed, "default-strict", false).unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            format!(
                "this worktree's branch has no .spoolway/ of its own, so there is no setup \
                 here to write.\n  spoolway -C {} pipeline promote default-strict",
                repo.root.display()
            )
        );

        let lane_dir = repo.worktree_root().join("lane");
        crate::repo::run(
            &repo.root,
            "git",
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/lane",
                lane_dir.to_str().unwrap(),
            ],
        )
        .unwrap();
        let mut lane = repo.clone();
        lane.checkout = lane_dir;
        let err = pipeline_promote(&lane, "default-strict", false).unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "the dispatcher reads the project's pipelines, not this worktree's.\n  \
             a lane does not change the project's setup. write the\n  \
             setting you wanted into your report, and a person\n  \
             will make the change."
        );
        assert!(
            crate::local::pipelines_dir(&repo.local_dir())
                .join("default-strict.yml")
                .is_file(),
            "a refusal must leave the private pipeline in place"
        );
    }

    /// Home mode has no private layer of its own: `pipeline copy` writes
    /// straight into the workspace's `config/`, and `pipeline promote`
    /// refuses outright, saying why.
    #[test]
    fn home_mode_writes_copies_straight_in_and_refuses_to_promote() {
        let root = crate::scratch::root("pipeline-cmd-home-mode");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "main"]);
        let fake_home = root.parent().unwrap().join(format!(
            "{}-realhome",
            root.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&fake_home);

        crate::platform::test_home::with_home(&fake_home, || {
            let clone = crate::repo::create_workspace(&root).unwrap();
            let pipelines_dir = clone.config_dir().join("pipelines");
            std::fs::create_dir_all(&pipelines_dir).unwrap();
            std::fs::write(
                pipelines_dir.join("default.yml"),
                "steps:\n  - id: solo\n    agent: pi\n    model: m\n    on_pass: done\n",
            )
            .unwrap();

            let home = crate::mux::project_home(&root).unwrap();
            let repo = Repo {
                borrowed: false,
                started_in_lane: false,
                lane_env: false,
                checkout: root.to_path_buf(),
                root: root.to_path_buf(),
                config: Config::default(),
                home,
            };

            pipeline_copy(&repo, "default", "default-strict", false).expect("copy");
            assert!(
                pipelines_dir.join("default-strict.yml").is_file(),
                "home mode writes straight into the workspace's config/"
            );
            assert!(
                !repo.local_dir().exists(),
                "home mode has no private layer to write into"
            );

            let err = pipeline_promote(&repo, "default-strict", false).unwrap_err();
            assert!(format!("{err:#}").contains("already private"), "{err:#}");
        });

        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&fake_home).ok();
    }

    /// [`repo_for`], but with `Repo::home` resolved the real way — through
    /// `crate::mux::project_home`, inside the scratch `$HOME` `init` just
    /// stamped the project under — and that `$HOME` handed back alongside
    /// it. For a test that goes on to call something, like
    /// `pipeline_promote`, that resolves the project's home itself,
    /// path-based, rather than asking this `Repo`'s own field: the caller
    /// must re-enter the same `crate::platform::test_home::with_home` for
    /// the two resolutions to agree, since [`repo_for`]'s own placeholder
    /// `root.join(".home")` never would.
    fn repo_for_home_aware(name: &str) -> (Repo, PathBuf, crate::scratch::ScratchRoot) {
        let root = crate::scratch::root(&format!("pipeline-cmd-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "main"]);
        let home = root.parent().unwrap().join(format!(
            "{}-home",
            root.file_name().unwrap().to_string_lossy()
        ));
        let repo = crate::platform::test_home::with_home(&home, || {
            init(
                &root,
                &InitArgs {
                    yes: true,
                    ..InitArgs::default()
                },
            )
            .expect("init");
            Repo {
                borrowed: false,
                started_in_lane: false,
                lane_env: false,
                checkout: root.to_path_buf(),
                root: root.to_path_buf(),
                config: Config::default(),
                home: crate::mux::project_home(&root).unwrap(),
            }
        });
        (repo, home, root)
    }

    /// Every pipeline's name and description are printed, and nothing more —
    /// nothing here should ever open a step, an agent or a prompt the way
    /// `pipeline show` does.
    #[test]
    fn pipeline_list_prints_every_pipeline_and_succeeds() {
        let (repo, _root_guard) = repo_for("list");
        let pipelines = Pipelines::builtin();
        assert!(!pipelines.pipelines.is_empty(), "nothing to list against");
        pipeline_list(&repo, &pipelines, false).expect("listing names alone cannot fail");
    }

    /// `--json pipeline list` carries, per pipeline, its name and
    /// description — the same facts the prose form prints, as fields a
    /// script can read without parsing English — and no default marker,
    /// since spoolway routes on nothing but each task's own `pipeline:`.
    #[test]
    fn build_list_carries_name_and_description_per_pipeline_with_no_default() {
        let pipelines = Pipelines::builtin();
        let value: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&build_list(&pipelines)).unwrap()).unwrap();
        assert!(value.get("default").is_none(), "{value}");
        let entries = value["pipelines"].as_array().expect("a pipelines array");
        assert_eq!(entries.len(), pipelines.pipelines.len());
        for entry in entries {
            assert!(entry.get("name").is_some(), "missing `name`: {entry}");
            assert!(
                entry.get("default").is_none(),
                "unexpected `default`: {entry}"
            );
            assert!(
                entry.get("description").is_some(),
                "missing `description`: {entry}"
            );
        }
    }

    /// `--json pipeline list` carries a private pipeline's file under
    /// `source`/`file`, and a tracked one's `source: "tracked"` with no
    /// `file` — acceptance criterion 4's json half.
    #[test]
    fn build_list_carries_source_and_file_for_a_private_pipeline() {
        let tracked = Pipeline::parse(
            "impl",
            "steps:\n  - id: a\n    agent: pi\n    model: m\n    on_pass: done\n",
        )
        .unwrap();
        let mut private = Pipeline::parse(
            "impl-strict",
            "steps:\n  - id: a\n    agent: pi\n    model: m\n    on_pass: done\n",
        )
        .unwrap();
        private.private_file = Some(std::path::PathBuf::from(
            "/home/x/.spoolway/proj/local/pipelines/impl-strict.yml",
        ));

        let pipelines = Pipelines {
            pipelines: [
                ("impl".to_string(), tracked),
                ("impl-strict".to_string(), private),
            ]
            .into_iter()
            .collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        let value: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&build_list(&pipelines)).unwrap()).unwrap();
        let entries: std::collections::BTreeMap<String, serde_json::Value> = value["pipelines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| (entry["name"].as_str().unwrap().to_string(), entry.clone()))
            .collect();

        assert_eq!(entries["impl"]["source"], "tracked");
        assert!(entries["impl"]["file"].is_null(), "{:?}", entries["impl"]);

        assert_eq!(entries["impl-strict"]["source"], "private");
        assert_eq!(
            entries["impl-strict"]["file"],
            "/home/x/.spoolway/proj/local/pipelines/impl-strict.yml"
        );
    }

    /// `--json pipeline show` honours `--json`: before this fix
    /// `pipeline_show` took the flag only to decide whether to print the
    /// checkout note, and always printed the prose flow regardless.
    #[test]
    fn build_show_carries_every_pipeline_and_step() {
        let pipelines = Pipelines::builtin();
        let value: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&build_show(&pipelines)).unwrap()).unwrap();
        let entries = value["pipelines"].as_array().expect("a pipelines array");
        assert_eq!(entries.len(), pipelines.pipelines.len());
        for entry in entries {
            let name = entry["name"].as_str().expect("a name");
            let pipeline = pipelines.get(name).unwrap();
            assert_eq!(entry["entry"], pipeline.entry());
            let steps = entry["steps"].as_array().expect("a steps array");
            assert_eq!(steps.len(), pipeline.steps.len());
            for (step_json, step) in steps.iter().zip(&pipeline.steps) {
                assert_eq!(step_json["id"], step.id);
                assert_eq!(step_json["kind"], step.kind().as_str());
            }
        }
    }

    /// `private_marker` — the text `pipeline list` and `pipeline show` both
    /// print after a private pipeline's name — is empty for a tracked
    /// pipeline and names the file for a private one.
    #[test]
    fn private_marker_is_empty_for_tracked_and_names_the_file_for_private() {
        let tracked = Pipeline::parse(
            "impl",
            "steps:\n  - id: a\n    agent: pi\n    model: m\n    on_pass: done\n",
        )
        .unwrap();
        assert_eq!(private_marker(&tracked), "");

        let mut private = tracked.clone();
        private.private_file = Some(std::path::PathBuf::from(
            "/x/local/pipelines/impl-strict.yml",
        ));
        assert_eq!(
            private_marker(&private),
            "  private · /x/local/pipelines/impl-strict.yml"
        );
    }

    /// `pipeline show`'s marker for a step that reads differently for
    /// two tasks on the same pipeline — `last:` and `first:` are refused
    /// together at load, so a step is marked for at most one of them.
    #[test]
    fn chain_marker_names_first_or_last_or_neither() {
        let neither = Pipeline::parse(
            "p",
            "steps:\n  - id: a\n    run: make\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        assert_eq!(chain_marker(neither.step("a").unwrap()), "");

        let last = Pipeline::parse(
            "p",
            "steps:\n  - id: a\n    run: make\n    last: true\n    on_pass: z\n  \
             - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        assert_eq!(chain_marker(last.step("a").unwrap()), " last-of-chain");

        let first = Pipeline::parse(
            "p",
            "steps:\n  - id: a\n    run: make\n    first: true\n    on_pass: z\n  \
             - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        assert_eq!(chain_marker(first.step("a").unwrap()), " first-of-chain");
    }

    /// A name with a `/` and no `..` runs today and must not be failed; any
    /// `..` or an absolute path is refused.
    #[test]
    fn prompt_name_problem_leaves_a_nested_name_alone() {
        assert!(prompt_name_problem("team/worker").is_none());
        assert!(prompt_name_problem("implementer").is_none());
        for bad in [
            "../implementer",
            "a/../../b",
            "team/../worker",
            "/etc/passwd",
        ] {
            assert!(prompt_name_problem(bad).is_some(), "`{bad}`");
        }
    }

    /// `prompt: ../implementer` resolves to a file that exists outside the
    /// prompts directory, so only the name itself can be refused. The step's
    /// other problems, here a blank model, still come out in the same pass.
    #[test]
    fn pipeline_check_refuses_a_prompt_path_leaving_the_prompts_directory() {
        let root = crate::scratch::root("commands-check-escaping-prompt");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);
        std::fs::write(root.join(".spoolway/implementer.md"), "outside\n").unwrap();
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
            home: root.join(".home"),
        };
        assert!(
            crate::prompt::path_for(&repo, "../implementer").exists(),
            "the escaped file must be reachable, or the old code would report it missing"
        );
        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: a\n    agent: pi\n    prompt: ../implementer\n    \
             model: \"\"\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };
        let problems = step_problems(&repo, &pipelines, &repo.config);
        assert!(
            problems.iter().any(|p| p.contains("holds `..`")),
            "{problems:#?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("names no model")),
            "{problems:#?}"
        );
        assert!(
            !problems.iter().any(|p| p.contains("missing")),
            "{problems:#?}"
        );
    }

    /// A `session:` step whose agent profile runs a kind spoolway cannot
    /// point back at a session — no established resume flag — is a lane
    /// that would silently open a fresh conversation every time. `pipeline
    /// check` catches it, and only that: `implementer` is the prompt
    /// `init` writes, and `model:` is set, so a failure here can only be the
    /// session check.
    #[test]
    fn pipeline_check_refuses_a_session_step_whose_kind_cannot_resume() {
        let root = crate::scratch::root("commands-session-check-refuses");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);

        let mut config = Config::default();
        let mut flaky = crate::config::AgentProfile::defaults()["pi"].clone();
        flaky.kind = "gemini".into();
        config.agents.insert("flaky".into(), flaky);
        let home = root.join(".home");
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config,
            home,
        };

        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: a\n    agent: flaky\n    prompt: implementer\n    \
             model: m\n    session: true\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        // Two: the profile's own unknown kind, and the step's `session:` that no
        // adapter row can carry.
        let err = pipeline_check(&repo, Ok(pipelines)).unwrap_err();
        assert!(err.to_string().contains("2 problem"), "{err}");
    }

    /// The same shape, on a kind that does resume — `pi`, what `pi`
    /// already runs — which should pass cleanly.
    #[test]
    fn pipeline_check_accepts_a_session_step_whose_kind_resumes() {
        let root = crate::scratch::root("commands-session-check-accepts");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);

        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };

        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: a\n    agent: pi\n    prompt: implementer\n    \
             model: m\n    session: true\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        pipeline_check(&repo, Ok(pipelines)).expect("pi resumes, so this should pass");
    }

    /// Two routine files holding one task id are one routine to the
    /// dispatcher, so `pipeline check` refuses them like `doctor` does.
    #[test]
    fn pipeline_check_refuses_one_task_id_in_two_routine_folders() {
        let root = crate::scratch::root("commands-pipeline-check-routine-id");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };
        let solo = || {
            let pipeline =
                Pipeline::parse("solo", "steps:\n  - id: z\n    run: x\n    on_pass: done\n")
                    .unwrap();
            Pipelines {
                pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
                ignored_overrides: Vec::new(),
                clashes: Default::default(),
            }
        };
        pipeline_check(&repo, Ok(solo())).expect("no routines, no clash");

        for dir in ["frontend", "backend"] {
            let folder = repo.routines_dir().join(dir);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join("lint.md"),
                "---\nid: lint\nstage: queued\n---\n## Goal\nok\n",
            )
            .unwrap();
        }

        let err = pipeline_check(&repo, Ok(solo()))
            .expect_err("one id in two routine folders is a problem");
        assert!(err.to_string().contains("1 problem(s) found"), "{err}");
    }

    /// `pipeline check` is the command you run to find out which pipeline
    /// file does not parse, so a load failure is reported as a problem
    /// rather than aborting the command before it starts — and nothing else
    /// is derived once it has failed: there is no loaded set left to check a
    /// step, a skip or a prompt against, and the embedded samples are
    /// `src/assets.rs`'s own release-time proof, never this project's.
    #[test]
    fn pipeline_check_reports_a_load_failure_instead_of_refusing_to_run() {
        let root = crate::scratch::root("commands-pipeline-check-load-failure");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);

        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };

        let err = pipeline_check(&repo, Err(anyhow::anyhow!("unknown field priority")))
            .expect_err("a pipeline that will not load is a problem");
        assert!(
            err.to_string().contains("1 problem(s) found"),
            "the load failure is the only counted problem — nothing from the embedded \
             samples is appended behind it: {err}"
        );
    }

    /// A project carrying one of the four retired step shapes — refused by
    /// name, never rewritten for it — hears about every occurrence at once
    /// — across every pipeline file — rather than only the first one
    /// `Pipelines::load` itself stopped at.
    #[test]
    fn pipeline_check_lists_every_retired_shape_refusal_not_just_the_first() {
        let root = crate::scratch::root("commands-pipeline-check-retired-shapes");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);

        let dir = crate::pipeline::Pipelines::dir_in(&root);
        std::fs::write(
            dir.join("default.yml"),
            "steps:\n  \
             - id: implement\n    agent: pi\n    on_pass: checks\n  \
             - id: checks\n    run: gh pr checks\n    loop:\n      checks: 3\n    \
             on_pass: done\n    on_fail: checks\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("bugfix.yml"),
            "steps:\n  \
             - id: fix\n    agent: pi\n    on_pass: review\n  \
             - id: review\n    agent: pi\n    loop:\n      fix: 2\n    on_pass: done\n    \
             on_fail: fix\n",
        )
        .unwrap();

        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };

        let err = pipeline_check(&repo, Err(anyhow::anyhow!("stale error, superseded below")))
            .expect_err("both files still carry a retired shape");
        let message = err.to_string();
        let count: usize = message.split_whitespace().next().unwrap().parse().unwrap();
        // default.yml: `checks` self-routes and its own `loop:` is a map — two.
        // bugfix.yml: `review`'s `loop:` is a map, naming `fix` — one more.
        assert_eq!(count, 3, "{message}");
    }

    /// The bug this task fixed: a project that owns no `bugfix.yml` of its
    /// own, and dropped the `reproducer` prompt that only that shipped
    /// sample ever calls for, used to fail `pipeline check` anyway — the
    /// command validated the binary's own embedded copy of `bugfix.yml`
    /// against this project's config regardless of what the project
    /// actually loaded, and would have pushed "shipped pipeline
    /// `bugfix`/`reproduce` needs prompt …" into `problems`. A project's own
    /// `solo` pipeline, naming neither, has to pass clean instead — `Ok`
    /// here is the proof, since `pipeline_check` bails whenever `problems`
    /// is non-empty.
    ///
    /// `config.agents.remove("pi")` is not what made the old code fail —
    /// every shipped `agent:` line is already `claude`, and the deleted
    /// `shipped_step_config` pinned that profile regardless of a project's
    /// own config — but it does put the project in the exact shape the
    /// acceptance criteria describe: local files naming no `pi` profile at
    /// all, so a `pi`-sourced finding leaking in would be as visible as any
    /// other.
    #[test]
    fn pipeline_check_derives_findings_only_from_the_loaded_set() {
        let root = crate::scratch::root("commands-pipeline-check-project-owned-only");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "main"]);
        init_at(&root);

        let mut config = Config::default();
        config.agents.remove("pi");

        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config,
        };

        // Only the shipped `bugfix` sample calls for this prompt — `solo`,
        // below, never does.
        std::fs::remove_file(crate::prompt::path_for(&repo, "reproducer")).unwrap();

        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: a\n    agent: claude\n    prompt: implementer\n    \
             model: m\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        pipeline_check(&repo, Ok(pipelines))
            .expect("a prompt only the embedded bugfix sample needs must not leak in");
    }

    /// A profile naming a kind spoolway has no adapter for is kept in the
    /// config, so the check a person runs before dispatching has to refuse a
    /// step on it, naming the kinds that do launch. Otherwise the step passes
    /// here and is refused only when its lane is launched.
    #[test]
    fn pipeline_check_refuses_a_step_on_a_profile_with_an_unknown_kind() {
        let (repo, _root_guard) = repo_for("check-unknown-kind");
        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: a\n    agent: typo\n    prompt: implementer\n    \
             model: m\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };
        let config: Config = toml::from_str("[agents.typo]\nkind = \"Claude\"\n").unwrap();

        let problems = step_problems(&repo, &pipelines, &config);
        assert!(
            problems
                .iter()
                .any(|p| p.contains("`typo` names kind `Claude`")
                    && p.contains("`pi`, `codex` or `claude`")),
            "{problems:?}"
        );
    }

    /// `step_problems` used to look for a `task_template:` skeleton in the
    /// tracked directory only, so a pipeline naming a private one — exactly
    /// what `task_contract` and a queued task both resolve through
    /// `crate::task_template::resolve` — was reported missing even though it
    /// was right there, privately. `pipeline check` must agree with the
    /// resolver it is checking, not its own separate, tracked-only lookup.
    // covers: pipeline check and the task commands resolve a pipeline's skeleton through one shared function
    #[test]
    fn pipeline_check_sees_a_private_skeleton_a_pipeline_names() {
        let (repo, _root_guard) = repo_for("check-private-skeleton");

        let private_skeleton =
            crate::local::task_templates_dir(&repo.local_dir()).join("myskel.md");
        std::fs::create_dir_all(private_skeleton.parent().unwrap()).unwrap();
        std::fs::write(&private_skeleton, "our private skeleton\n").unwrap();

        let pipeline = Pipeline::parse(
            "solo",
            "task_template: myskel\n\
             steps:\n  - id: a\n    agent: claude\n    prompt: implementer\n    \
             model: m\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        pipeline_check(&repo, Ok(pipelines))
            .expect("the private skeleton `myskel` names must satisfy the check");
    }

    /// The reverse of the test above: a pipeline that is genuinely tracked
    /// (a real `.yml` file on disk, not just an in-memory one `pipeline
    /// check` happens to be handed) naming `task_template: foo`, where
    /// `foo` is private and not itself a tracked pipeline, must still be
    /// reported — never silently satisfied by the private file.
    /// `exists_for` used to decide trackedness from `task_template_name()`
    /// (`foo`, not a tracked pipeline) rather than the pipeline's own name
    /// (`impl`, which is), so it passed exactly the case AC4 forbids.
    // covers: a tracked pipeline never resolves to a private skeleton
    #[test]
    fn pipeline_check_still_reports_a_tracked_pipelines_private_skeleton_missing() {
        let (repo, _root_guard) = repo_for("check-tracked-pipeline-private-skeleton");

        std::fs::write(
            Pipelines::dir_in(&repo.checkout).join("impl.yml"),
            "task_template: foo\n\
             steps:\n  - id: a\n    agent: claude\n    prompt: implementer\n    \
             model: m\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();

        let private_skeleton = crate::local::task_templates_dir(&repo.local_dir()).join("foo.md");
        std::fs::create_dir_all(private_skeleton.parent().unwrap()).unwrap();
        std::fs::write(&private_skeleton, "an unrelated private foo\n").unwrap();

        // Only `impl` itself is handed to `pipeline_check` — the shipped
        // `default`/`bugfix` samples this project's own `init_at` writes
        // carry unrelated problems (no `model:` on their steps) that would
        // otherwise drown out the one count assertion below is checking.
        let pipeline = Pipeline::parse(
            "impl",
            "task_template: foo\n\
             steps:\n  - id: a\n    agent: claude\n    prompt: implementer\n    \
             model: m\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("impl".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        let err = pipeline_check(&repo, Ok(pipelines)).unwrap_err();
        assert!(err.to_string().contains("1 problem"), "{err}");
    }

    /// A gate with no `on_fail` is a warning, not a refusal: `Pipeline::validate`
    /// already accepts the shape, and `pipeline_check` must not start failing a
    /// pipeline that has always been legal just because it now also names the
    /// gap.
    #[test]
    fn pipeline_check_warns_but_passes_a_gate_with_no_on_fail() {
        let root = crate::scratch::root("commands-gate-warning-check-passes");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);

        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };

        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: verify\n    agent: pi\n    prompt: implementer\n    \
             model: m\n    gate: true\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        pipeline_check(&repo, Ok(pipelines))
            .expect("a gate with no on_fail is legal — only worth a warning");
    }

    /// A prompt naming `spoolway report` (or one of its flags) must never
    /// turn a clean `pipeline check` into a failing one — `Ok` here is the
    /// proof, since `pipeline_check` bails whenever `problems` is
    /// non-empty, and the restated-report-contract rule is warnings-only.
    #[test]
    fn pipeline_check_warns_but_passes_a_prompt_restating_the_report_contract() {
        let root = crate::scratch::root("commands-restated-report-check-passes");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);

        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };

        std::fs::write(
            crate::prompt::path_for(&repo, "implementer"),
            "# implementer\n\nFinish with `spoolway report --pass -m \"<verdict>\"`.\n",
        )
        .unwrap();

        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: a\n    agent: claude\n    prompt: implementer\n    \
             model: m\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        pipeline_check(&repo, Ok(pipelines))
            .expect("naming `spoolway report` is a warning, never a problem");
    }

    /// A command step starts no lane, so `skills:` on one is a key written
    /// in the belief that it does something — the same reasoning
    /// `Pipeline::validate` already refuses `prompt:`, `model:`, `effort:`
    /// and `session:` by, just reported here instead. Model and prompt are
    /// left off entirely, since neither is a command step's to set.
    #[test]
    fn pipeline_check_refuses_skills_on_a_command_step() {
        let root = crate::scratch::root("commands-skills-check-refuses-command-step");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);

        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };

        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: a\n    run: make\n    skills: code-review\n    on_pass: z\n  \
             - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        let err = pipeline_check(&repo, Ok(pipelines)).unwrap_err();
        assert!(err.to_string().contains("1 problem"), "{err}");
    }

    /// A `skills:` on a kind with no skills directory would launch and
    /// quietly load none — the same silent no-op `session:` on a kind that
    /// cannot resume would be. `flaky` names a kind spoolway has no adapter
    /// row for at all, the same trick the session test above uses.
    #[test]
    fn pipeline_check_refuses_skills_on_a_kind_that_loads_none() {
        let root = crate::scratch::root("commands-skills-check-refuses-kind");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);

        let mut config = Config::default();
        let mut flaky = crate::config::AgentProfile::defaults()["pi"].clone();
        flaky.kind = "gemini".into();
        config.agents.insert("flaky".into(), flaky);
        let home = root.join(".home");
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config,
            home,
        };

        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: a\n    agent: flaky\n    prompt: implementer\n    \
             model: m\n    skills: code-review\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        // Two: the profile's own unknown kind, and the step's `skills:` that no
        // adapter row can carry.
        let err = pipeline_check(&repo, Ok(pipelines)).unwrap_err();
        assert!(err.to_string().contains("2 problem"), "{err}");
    }

    /// A pi step that sets `add_dirs:` is refused with the fix named, while a
    /// pipeline's own list on a pi step is no problem. Fails before the check
    /// reads `add_dirs:`, when nothing is reported.
    // covers: step.add_dirs — pipeline check refuses it on a pi step, and the pipeline's list skips pi
    #[test]
    fn pipeline_check_refuses_add_dirs_on_a_pi_step_only() {
        let root = crate::scratch::root("commands-add-dirs-check-pi");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };
        let load = |yaml: &str| Pipelines {
            pipelines: [("solo".to_string(), Pipeline::parse("solo", yaml).unwrap())]
                .into_iter()
                .collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        let step_level = load(
            "steps:\n  - id: a\n    agent: pi\n    prompt: implementer\n    model: m\n    \
             add_dirs: ../o\n    on_pass: done\n",
        );
        let problems = step_problems(&repo, &step_level, &repo.config);
        assert!(
            problems.iter().any(|p| p.contains(
                "`solo`/`a` sets `add_dirs:`, but its agent kind `pi` has no way to grant a \
                 folder — run the step on a claude or codex profile, or drop `add_dirs:` from it"
            )),
            "{problems:?}"
        );

        let pipeline_level = load(
            "add_dirs: ../o\nsteps:\n  - id: a\n    agent: pi\n    prompt: implementer\n    \
             model: m\n    on_pass: done\n",
        );
        let problems = step_problems(&repo, &pipeline_level, &repo.config);
        assert!(
            !problems.iter().any(|p| p.contains("add_dirs")),
            "{problems:?}"
        );
    }

    /// A name found in neither place spoolway can see — a project's own
    /// skills directory, or the user's — is still accepted, because a plugin
    /// installs its skills where spoolway has no way to enumerate them.
    /// Refusing on those two lookups would fail every pipeline naming a
    /// plugin skill. Both homes here are scratch directories, so a real
    /// `~/.pi/skills` on the machine running this test cannot make it pass
    /// for the wrong reason.
    #[test]
    fn pipeline_check_accepts_a_skill_it_cannot_find_on_disk() {
        let root = crate::scratch::root("commands-skills-check-accepts-unfound-skill");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);

        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };

        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: a\n    agent: pi\n    prompt: implementer\n    \
             model: m\n    skills: code-reveiw\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        let home = crate::scratch::root("commands-skills-check-accepts-unfound-skill-home");
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();

        crate::platform::test_home::with_home(&home, || {
            pipeline_check(&repo, Ok(pipelines))
                .expect("a skill spoolway cannot see is not a problem");
        });
    }

    /// Inside a task's worktree, another live task's missing pipeline and bad
    /// `skip:` are warnings and the check passes; the same two findings fail
    /// it in the main checkout (see the test above).
    #[test]
    fn pipeline_check_warns_about_other_tasks_inside_a_lane_worktree() {
        let root = crate::scratch::root("commands-lane-check-warns");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);
        let main = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };
        let lane = main.worktree_root().join("task-demo");
        std::fs::create_dir_all(lane.parent().unwrap()).unwrap();
        let added = std::process::Command::new("git")
            .current_dir(&root)
            .args(["worktree", "add", "-b", "task/demo"])
            .arg(&lane)
            .output()
            .unwrap();
        assert!(added.status.success(), "{added:?}");
        let repo = Repo {
            checkout: lane,
            ..main
        };
        assert!(repo.in_lane_worktree());

        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: a\n    run: x\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        for (id, front) in [
            ("newer", "pipeline: newp"),
            ("skipper", "pipeline: solo\nskip: [nosuch]"),
        ] {
            crate::task::Task::parse(
                repo.queue_dir().join(format!("{id}.md")),
                &format!("---\nid: {id}\nstage: queued\n{front}\n---\n## Goal\nx\n"),
            )
            .unwrap()
            .save()
            .unwrap();
        }

        pipeline_check(&repo, Ok(pipelines)).expect("other tasks' findings only warn in a lane");
    }

    /// A lane in home mode reads the workspace's pipelines, the ones the
    /// dispatcher reads, so another task naming a pipeline it does not have
    /// is stranded for real and fails the check, as it does for the person.
    /// Fails if `on_branch` asks `in_lane_worktree`, which counts a home-mode
    /// lane by where it started: the finding is softened to a warning that
    /// blames the lane's branch.
    #[test]
    fn pipeline_check_fails_a_stranded_task_in_a_home_mode_lane() {
        let root = crate::scratch::root("commands-home-lane-check-fails");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);
        let person = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };
        let lane = Repo {
            started_in_lane: true,
            lane_env: false,
            ..person.clone()
        };
        assert!(lane.in_lane_worktree());
        assert!(!lane.checkout_in_lane_dir());

        let pipeline =
            Pipeline::parse("solo", "steps:\n  - id: a\n    run: x\n    on_pass: done\n").unwrap();
        std::fs::create_dir_all(person.queue_dir()).unwrap();
        crate::task::Task::parse(
            person.queue_dir().join("newer.md"),
            "---\nid: newer\nstage: queued\npipeline: newp\n---\n## Goal\nx\n",
        )
        .unwrap()
        .save()
        .unwrap();

        for repo in [&person, &lane] {
            let pipelines = Pipelines {
                pipelines: [("solo".to_string(), pipeline.clone())]
                    .into_iter()
                    .collect(),
                ignored_overrides: Vec::new(),
                clashes: Default::default(),
            };
            pipeline_check(repo, Ok(pipelines)).expect_err("a stranded task fails the check");
        }
    }

    /// A task's own `skip:` names steps by hand — a replay's copy, or one a
    /// person edited in — and a pipeline's steps can be renamed out from
    /// under it. `pipeline check` is where that mismatch is caught, not left
    /// for the dispatch pass that would otherwise silently do nothing with a
    /// name that never matches.
    #[test]
    fn pipeline_check_refuses_a_skip_naming_a_step_the_pipeline_does_not_have() {
        let root = crate::scratch::root("commands-skip-check-refuses");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        init_at(&root);

        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };

        let pipeline = Pipeline::parse(
            "solo",
            "steps:\n  - id: a\n    agent: pi\n    prompt: implementer\n    \
             model: m\n    on_pass: z\n  - id: z\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("solo".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        let task = crate::task::Task::parse(
            repo.queue_dir().join("demo.md"),
            "---\nid: demo\nstage: queued\npipeline: solo\nskip: [not-a-step]\n---\n## Goal\ndo \
             the thing\n",
        )
        .unwrap();
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        task.save().unwrap();

        let err = pipeline_check(&repo, Ok(pipelines)).unwrap_err();
        assert!(err.to_string().contains("1 problem"), "{err}");
    }

    /// The name of every field declared directly on `pub struct <name> {` in
    /// `pipeline.rs`, in source order — the same technique `task.rs`'s own
    /// `frontmatter_field_names` uses, so a field added there and forgotten
    /// here fails the build instead of silently going missing from the
    /// contract. `r#loop` is returned as `loop`: the raw-identifier prefix is
    /// only there because `loop` is a Rust keyword, and it names nothing
    /// about the pipeline file's own key.
    fn struct_field_names(struct_name: &str) -> Vec<&'static str> {
        const SRC: &str = include_str!("../pipeline.rs");
        let marker = format!("pub struct {struct_name} {{\n");
        let struct_start = SRC
            .find(&marker)
            .unwrap_or_else(|| panic!("`{marker}` not found in pipeline.rs"));
        let body = &SRC[struct_start + marker.len()..];
        let struct_end = body
            .find("\n}")
            .unwrap_or_else(|| panic!("{struct_name}'s closing brace not found"));
        let body = &body[..struct_end];

        body.lines()
            .filter_map(|line| line.trim().strip_prefix("pub "))
            .filter_map(|rest| rest.split(':').next())
            .map(str::trim)
            .map(|name| name.strip_prefix("r#").unwrap_or(name))
            .collect()
    }

    /// Every public field of `Step` and `Pipeline` has to show up in one of
    /// the three groups bare `pipeline contract` prints — read off
    /// `pipeline.rs`'s own source rather than a hand-copied list, the way
    /// `task.rs`'s `every_frontmatter_field_is_in_some_contract_group` holds
    /// `Frontmatter` to the same standard.
    #[test]
    fn every_pipeline_field_is_in_some_contract_group() {
        let mut known = std::collections::BTreeSet::new();
        known.extend(PIPELINE_KEYS.iter().copied());
        known.extend(STEP_KEYS.iter().copied());
        known.extend(REFUSED_KEYS.iter().copied());

        for field in struct_field_names("Step")
            .into_iter()
            .chain(struct_field_names("Pipeline"))
        {
            assert!(
                known.contains(field),
                "`{field}` is a public field of Step or Pipeline but is in none of \
                 pipeline_contract's contract groups — add it to one"
            );
        }
    }

    /// A key a pipeline file may actually set — `PIPELINE_KEYS` or
    /// `STEP_KEYS` — has to carry one sentence in `fields` on how to fill it.
    #[test]
    fn every_settable_key_has_a_fields_entry() {
        let fields: std::collections::BTreeMap<&str, &str> =
            FIELD_SENTENCES.iter().copied().collect();
        for key in PIPELINE_KEYS.iter().chain(STEP_KEYS.iter()) {
            assert!(
                fields.contains_key(key),
                "`{key}` may be set in a pipeline file but has no `fields` entry — add one"
            );
        }
    }

    /// `rules` is the one place a format rule is stated to every caller at
    /// once — a script preference belongs there, not only in a reviewer's
    /// head.
    #[test]
    fn rules_prefer_a_script_over_a_multi_command_run() {
        assert!(
            rules().iter().any(|rule| rule.contains("script")),
            "`rules` should tell a caller to prefer a script over a multi-command `run:`: \
             {:?}",
            rules()
        );
    }

    /// `loop`'s own sentence in `fields` states a recommended ceiling —
    /// stated, not enforced: `pipeline check` still refuses nothing over it,
    /// per this task's own non-goals.
    #[test]
    fn loop_field_states_a_recommended_ceiling() {
        let fields: std::collections::BTreeMap<&str, &str> =
            FIELD_SENTENCES.iter().copied().collect();
        assert!(
            fields["loop"].contains("Three"),
            "`loop`'s sentence should recommend a ceiling: {}",
            fields["loop"]
        );
    }

    /// The `run` sentence states the portability rule, naming every variable
    /// section 4 of the prompt contract prints. The six names are copied by
    /// hand, so this is what notices `ENVIRONMENT` growing a seventh.
    #[test]
    fn run_field_states_the_portability_rule() {
        let fields: std::collections::BTreeMap<&str, &str> =
            FIELD_SENTENCES.iter().copied().collect();
        for (name, _) in crate::prompt::ENVIRONMENT {
            assert!(
                fields["run"].contains(name),
                "`run`'s sentence should ban `{name}`: {}",
                fields["run"]
            );
        }
        assert!(
            fields["run"].contains("spoolway report"),
            "`run`'s sentence should mention `spoolway report`: {}",
            fields["run"]
        );
        assert!(
            !fields["run"].contains("exception"),
            "`run`'s sentence should state no exception: {}",
            fields["run"]
        );
    }

    /// The annotated template carries the rule beside its command step, and
    /// that step runs a plain script rather than a spoolway command.
    #[test]
    fn template_comments_the_portability_rule_on_its_command_step() {
        let template = template();
        assert!(
            template.contains("nothing it calls reads one"),
            "the template should state the portability rule"
        );
        assert!(template.contains("run: ./scripts/check.sh"));
        assert!(!template.contains("spoolway stack"));
    }

    /// The top-level `description` sentence asks for one sentence, not the
    /// multi-sentence prose a pipeline file may still get away with.
    #[test]
    fn description_field_asks_for_one_sentence() {
        let fields: std::collections::BTreeMap<&str, &str> =
            FIELD_SENTENCES.iter().copied().collect();
        assert!(
            fields["description"].contains("one sentence"),
            "`description`'s sentence should ask for one sentence: {}",
            fields["description"]
        );
    }

    /// The template and the `description` field sentence ship inside one
    /// `pipeline contract` payload, so they cannot ask for different sizes —
    /// the template's own prose has to want the one sentence too.
    #[test]
    fn the_template_asks_for_the_same_one_sentence_description() {
        let template = template();
        assert!(
            !template.to_lowercase().contains("a few sentences"),
            "the template should not still ask for a few sentences: {template}"
        );
        assert!(
            template.contains("One sentence on what this pipeline is for"),
            "the template's `description:` placeholder should ask for one sentence: {template}"
        );
    }

    /// The `template` field is not decoration: written to a real project's
    /// `.spoolway/pipelines/<name>.yml`, it has to load and pass the exact
    /// validation `pipeline check` runs, and every key `pipeline contract`
    /// lists under `keys.step` has to actually appear in it — live or
    /// commented — or a reader copying it would never learn that key exists.
    #[test]
    fn the_template_is_a_valid_pipeline_covering_every_step_key() {
        let root = crate::scratch::root("commands-pipeline-contract-template");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "main"]);
        init_at(&root);

        // Fresh scaffolds deliberately carry blank model choices and therefore
        // fail `pipeline check` until a person fills them in. This test is
        // about the runnable annotated template, so keep only the file it is
        // about rather than asking those fresh scaffold files to be runnable.
        for (name, _) in crate::pipeline::BUILTIN_PIPELINES {
            std::fs::remove_file(Pipelines::file_in(&root, name)).unwrap();
        }

        let text = template();
        for key in STEP_KEYS {
            assert!(
                text.contains(key),
                "`{key}` is listed under `keys.step` but never appears in `template`"
            );
        }

        std::fs::write(Pipelines::file_in(&root, "default"), &text).unwrap();

        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };
        let pipelines = Pipelines::load(&repo.root, &repo.config).expect("template must load");
        pipeline_check(&repo, Ok(pipelines)).expect("template must pass `pipeline check`");
    }

    /// Bare `pipeline contract` prints one JSON object carrying every section
    /// the acceptance criteria names, and this project's own pipelines,
    /// agents and prompts rather than an invented example.
    #[test]
    fn bare_contract_prints_every_section_as_json() {
        let (repo, _root_guard) = repo_for("pipeline-contract-bare");
        let pipelines = Pipelines::builtin();
        let value: serde_json::Value = serde_json::from_str(
            &serde_json::to_string(&build_contract(&repo, &pipelines)).unwrap(),
        )
        .unwrap();
        for key in [
            "path",
            "keys",
            "fields",
            "rules",
            "agents",
            "prompts",
            "task_skeletons",
            "existing",
            "template",
        ] {
            assert!(value.get(key).is_some(), "missing `{key}`: {value}");
        }
        assert!(value["keys"]["reserved_ids"].is_array(), "{value}");
        assert!(
            value["agents"]["pi"]["kind"] == "pi",
            "this project's own agent profiles should be named directly: {value}"
        );
    }

    /// A repo with a tracked `.spoolway/pipelines/<name>.yml` on disk, and a
    /// scratch machine home behind it — for `pipeline_override`, which
    /// reads the tracked file rather than the built-in fixture
    /// [`Pipelines::builtin`] stands in for elsewhere.
    ///
    /// Faking `$HOME` matters here for the same reason it does in
    /// `commands::override::tests::with_repo`: `repo.overrides_dir()` and
    /// `overrides::dir_for` both resolve through
    /// [`crate::mux::project_home`], so a test that leaves the real home in
    /// place has `pipeline_override`'s own `Pipelines::load` reading a
    /// layer under the developer's real `~/.spoolway/…` while the write
    /// lands in the scratch one — two different directories agreeing by
    /// accident, or not agreeing at all, rather than by construction.
    fn with_repo_and_pipeline<T>(
        name: &str,
        pipeline: &str,
        body: &str,
        f: impl FnOnce(&Repo) -> T,
    ) -> T {
        let root = crate::scratch::root(&format!("pipeline-override-{name}"));
        let fake_home = crate::scratch::root(&format!("pipeline-override-{name}-home"));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&fake_home);
        crate::scratch::stamped(&root);
        std::fs::create_dir_all(root.join(".spoolway/pipelines")).unwrap();
        std::fs::write(
            root.join(format!(".spoolway/pipelines/{pipeline}.yml")),
            body,
        )
        .unwrap();

        let result = crate::platform::test_home::with_home(&fake_home, || {
            let home = crate::mux::project_home(&root).unwrap();
            let config = Config::default();
            let repo = Repo {
                borrowed: false,
                started_in_lane: false,
                lane_env: false,
                checkout: root.to_path_buf(),
                root: root.to_path_buf(),
                config,
                home,
            };
            f(&repo)
        });

        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&fake_home).ok();
        result
    }

    const DEMO_PIPELINE: &str =
        "steps:\n  - id: implement\n    agent: pi\n    model: claude-sonnet-5\n    on_pass: done\n";

    #[test]
    fn pipeline_override_writes_the_layer_and_leaves_the_tracked_file_alone() {
        with_repo_and_pipeline("happy", "demo", DEMO_PIPELINE, |repo| {
            let tracked_before =
                std::fs::read_to_string(Pipelines::file_in(&repo.checkout, "demo")).unwrap();

            pipeline_override(repo, "demo", "implement.model=claude-opus-5").unwrap();

            assert_eq!(
                std::fs::read_to_string(Pipelines::file_in(&repo.checkout, "demo")).unwrap(),
                tracked_before,
            );
            let patch = crate::overrides::read_pipeline_patch(&repo.overrides_dir(), "demo")
                .unwrap()
                .unwrap();
            assert_eq!(
                patch.steps["implement"]["model"].as_str(),
                Some("claude-opus-5")
            );
        });
    }

    #[test]
    fn pipeline_override_refuses_a_step_the_pipeline_does_not_have() {
        with_repo_and_pipeline("bad-step", "demo", DEMO_PIPELINE, |repo| {
            let err =
                pipeline_override(repo, "demo", "nosuchstep.model=claude-opus-5").unwrap_err();
            assert!(
                err.to_string().contains("has no step `nosuchstep`"),
                "{err}"
            );
            assert!(
                crate::overrides::read_pipeline_patch(&repo.overrides_dir(), "demo")
                    .unwrap()
                    .is_none(),
                "nothing should be written on a refusal"
            );
        });
    }

    /// A `gate:` value load would refuse is refused before the patch is
    /// written, naming the step and the three values.
    #[test]
    fn pipeline_override_refuses_a_gate_load_would_refuse() {
        with_repo_and_pipeline("bad-gate", "demo", DEMO_PIPELINE, |repo| {
            let step = Pipelines::load_tracked(&repo.checkout, &repo.config)
                .unwrap()
                .pipelines["demo"]
                .steps[0]
                .id
                .clone();
            let err = pipeline_override(repo, "demo", &format!("{step}.gate=nope")).unwrap_err();
            let msg = format!("{err:#}");
            assert!(
                msg.contains(&format!("step `{step}` declares `gate: nope`"))
                    && msg.contains("`on_pass`, `on_fail` or `always`"),
                "{msg}"
            );
            assert!(
                crate::overrides::read_pipeline_patch(&repo.overrides_dir(), "demo")
                    .unwrap()
                    .is_none(),
                "nothing should be written on a refusal"
            );
            pipeline_override(repo, "demo", &format!("{step}.gate=always")).unwrap();
        });
    }

    /// A `gate:` on a command step is refused before the patch is written,
    /// naming both fixes, so it cannot drop the step's other patched fields
    /// when load later refuses it.
    #[test]
    fn pipeline_override_refuses_a_gate_on_a_command_step() {
        let pipeline = "steps:\n  - id: publish\n    run: make publish\n    on_pass: announce\n  \
                        - id: announce\n    agent: pi\n    model: claude-sonnet-5\n    \
                        on_pass: done\n";
        with_repo_and_pipeline("command-gate", "demo", pipeline, |repo| {
            pipeline_override(repo, "demo", "publish.timeout=5m").unwrap();
            let err = pipeline_override(repo, "demo", "publish.gate=true").unwrap_err();
            let msg = format!("{err:#}");
            assert!(
                msg.contains("step `publish` runs a command but declares `gate:`")
                    && msg.contains("put it on the agent step after `publish`"),
                "{msg}"
            );
            let patch = crate::overrides::read_pipeline_patch(&repo.overrides_dir(), "demo")
                .unwrap()
                .unwrap();
            assert!(
                patch.steps["publish"].get("gate").is_none(),
                "the refused gate should not be written: {:?}",
                patch.steps["publish"]
            );
            assert!(patch.steps["publish"].get("timeout").is_some());
            pipeline_override(repo, "demo", "announce.gate=always").unwrap();
        });
    }

    /// `session: false` on `blocked` reads as "left out" at load and is
    /// refilled from `[unattended]`, so a patch saying it must be refused
    /// while config says `true`, not reported active and then ignored.
    #[test]
    fn pipeline_override_refuses_blocked_session_false_while_config_says_true() {
        with_repo_and_pipeline("blocked-session", "demo", DEMO_PIPELINE, |repo| {
            assert!(repo.config.unattended.blocked_session);
            let err = pipeline_override(repo, "demo", "blocked.session=false").unwrap_err();
            assert!(
                format!("{err:#}").contains("unattended.blocked_session"),
                "{err:#}"
            );
            assert!(
                crate::overrides::read_pipeline_patch(&repo.overrides_dir(), "demo")
                    .unwrap()
                    .is_none(),
                "nothing should be written on a refusal"
            );
        });
    }

    #[test]
    fn pipeline_override_refuses_a_description_on_blocked() {
        with_repo_and_pipeline("blocked-description", "demo", DEMO_PIPELINE, |repo| {
            let err = pipeline_override(repo, "demo", "blocked.description=hello").unwrap_err();
            assert!(format!("{err:#}").contains("description"), "{err:#}");
            assert!(
                crate::overrides::read_pipeline_patch(&repo.overrides_dir(), "demo")
                    .unwrap()
                    .is_none(),
                "nothing should be written on a refusal"
            );
        });
    }

    #[test]
    fn pipeline_override_refuses_the_id_key() {
        with_repo_and_pipeline("id-key", "demo", DEMO_PIPELINE, |repo| {
            let err = pipeline_override(repo, "demo", "implement.id=other").unwrap_err();
            assert!(format!("{err:#}").contains("rename"), "{err:#}");
        });
    }

    /// The retired key, refused at `--set` rather than accepted and then
    /// ignored for the life of the layer. It is the probe above that catches
    /// it — the same `apply_step_patch` the loader runs — which is what keeps
    /// the promise that nothing accepted here is rejected, or silently
    /// dropped, the next time the pipelines are loaded.
    #[test]
    fn pipeline_override_refuses_the_retired_on_loop_max_key() {
        with_repo_and_pipeline("retired-key", "demo", DEMO_PIPELINE, |repo| {
            let err = pipeline_override(repo, "demo", "implement.on_loop_max=blocked").unwrap_err();
            let message = format!("{err:#}");
            assert!(message.contains("`on_loop_max:`"), "{message}");
            assert!(message.contains("`blocked`"), "{message}");
            assert!(
                crate::overrides::read_pipeline_patch(&repo.overrides_dir(), "demo")
                    .unwrap()
                    .is_none(),
                "a refused `--set` must leave no patch behind"
            );
        });
    }

    /// `--set <step>.headless=…` writes nothing, so `sync` has nothing to
    /// rename: the refusal points at `--set <step>.hide=…` instead.
    #[test]
    fn pipeline_override_refuses_headless_and_names_hide_not_sync() {
        with_repo_and_pipeline("retired-headless", "demo", DEMO_PIPELINE, |repo| {
            let err = pipeline_override(repo, "demo", "implement.headless=true").unwrap_err();
            let message = format!("{err:#}");
            assert!(message.contains("--set implement.hide=true"), "{message}");
            assert!(!message.contains("spoolway sync"), "{message}");
            assert!(
                crate::overrides::read_pipeline_patch(&repo.overrides_dir(), "demo")
                    .unwrap()
                    .is_none(),
                "a refused `--set` must leave no patch behind"
            );
        });
    }

    #[test]
    fn pipeline_override_refuses_an_unknown_pipeline() {
        with_repo_and_pipeline("unknown-pipeline", "demo", DEMO_PIPELINE, |repo| {
            let err = pipeline_override(repo, "nosuchpipeline", "implement.model=x").unwrap_err();
            assert!(err.to_string().contains("no pipeline named"), "{err}");
        });
    }

    /// `pipeline override` probes `Pipelines::load_tracked` alone, so a
    /// private pipeline — one `pipeline list` and `pipeline show` both find —
    /// is refused as "no pipeline named", exactly as if it did not exist.
    #[test]
    fn pipeline_override_accepts_a_private_pipeline() {
        with_repo_and_pipeline("private-pipeline", "demo", DEMO_PIPELINE, |repo| {
            let local = crate::local::dir_for(&repo.root).unwrap();
            let dir = crate::local::pipelines_dir(&local);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("strict.yml"),
                "steps:\n  - id: implement\n    agent: pi\n    model: base-model\n    on_pass: \
                 done\n",
            )
            .unwrap();

            pipeline_override(repo, "strict", "implement.model=x")
                .expect("a private pipeline must patch, not be refused");
            let patch = crate::overrides::read_pipeline_patch(&repo.overrides_dir(), "strict")
                .unwrap()
                .unwrap();
            assert_eq!(patch.steps["implement"]["model"].as_str(), Some("x"));
        });
    }

    /// `promote` is what starts a private pipeline's waiting patch applying
    /// — see `pipeline_override_accepts_a_private_pipeline` above, which
    /// only writes it. Before `promote`, `Pipelines::load` carries the patch
    /// as waiting (`Ignored::private_pipeline`, not silence); after, the
    /// same load actually carries the patched value.
    #[test]
    fn pipeline_promote_starts_an_override_file_applying() {
        let (repo, home, _root_guard) = repo_for_home_aware("promote-starts-applying");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            pipeline_override(&repo, "default-strict", "implement.model=claude-opus-5").unwrap();

            // Still waiting: the tracked load never even reaches the patch,
            // since `load_tracked` never merges the private pipeline it
            // targets in the first place.
            let before = Pipelines::load(&repo.checkout, &repo.config).unwrap();
            assert!(
                before.ignored_overrides.iter().any(
                    |i| i.notice().contains("default-strict") && i.notice().contains("private")
                ),
                "{:?}",
                before
                    .ignored_overrides
                    .iter()
                    .map(|i| i.notice())
                    .collect::<Vec<_>>()
            );
            assert_ne!(
                before.pipelines["default-strict"]
                    .step("implement")
                    .unwrap()
                    .model
                    .as_deref(),
                Some("claude-opus-5"),
            );

            pipeline_promote(&repo, "default-strict", false).unwrap();

            let after = Pipelines::load(&repo.checkout, &repo.config).unwrap();
            assert!(
                !after
                    .ignored_overrides
                    .iter()
                    .any(|i| i.notice().contains("default-strict")),
                "{:?}",
                after
                    .ignored_overrides
                    .iter()
                    .map(|i| i.notice())
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                after.pipelines["default-strict"]
                    .step("implement")
                    .unwrap()
                    .model
                    .as_deref(),
                Some("claude-opus-5"),
            );
        });
    }

    /// The prompt twin of the test above: a fork of a *private* prompt also
    /// waits on the promote of the pipeline that runs it, named rather than
    /// silent while it waits, and starts applying once that promote lands.
    #[test]
    fn pipeline_promote_starts_a_prompt_fork_applying_too() {
        let (repo, home, _root_guard) = repo_for_home_aware("promote-starts-prompt-applying");

        crate::platform::test_home::with_home(&home, || {
            pipeline_copy(&repo, "default", "default-strict", false).unwrap();
            prompt_copy(&repo, "implementer", "implementer-strict", false).unwrap();
            let pipeline_path =
                crate::local::pipelines_dir(&repo.local_dir()).join("default-strict.yml");
            let raw = std::fs::read_to_string(&pipeline_path).unwrap();
            let raw = raw.replace("prompt: implementer", "prompt: implementer-strict");
            assert!(raw.contains("implementer-strict"), "{raw}");
            std::fs::write(&pipeline_path, raw).unwrap();

            prompt_override(&repo, "implementer-strict").expect("a private prompt must fork");
            std::fs::write(
                crate::overrides::prompt_patch_path(&repo.overrides_dir(), "implementer-strict"),
                "the patched prose",
            )
            .unwrap();

            // Still waiting: `prompt::path_for` never applies a fork onto a
            // private prompt, only a tracked one.
            assert_ne!(
                std::fs::read_to_string(crate::prompt::path_for(&repo, "implementer-strict"))
                    .unwrap(),
                "the patched prose",
            );

            pipeline_promote(&repo, "default-strict", false).expect("promote");

            assert_eq!(
                std::fs::read_to_string(crate::prompt::path_for(&repo, "implementer-strict"))
                    .unwrap(),
                "the patched prose",
            );
        });
    }
}
