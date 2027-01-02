//! The task contract, and checking a task against it before it
//! is queued.
//!
//! `spoolway task contract` is the whole interface a producer needs. Printed
//! bare, it is the branch the checkout it ran in has out — the `base` a
//! task takes by default — every key a task may set, every key it may not, a
//! sentence on how to size a breakdown, and — per pipeline — its longest
//! agent step, the steps `gate_at` accepts, its own `description:`, which step is
//! `last-of-chain`, and the
//! body skeleton itself; under `output` it is the directory a finished
//! task is written to, what to name it there, and the two commands that
//! check it and send it. One call, so a producer never has to be told
//! anything a person read somewhere else: a model handed this JSON and a
//! goal has everything it needs to leave a queueable task on disk. Under
//! `routines` it is the routines directory and the routine shape itself —
//! a folder of finished tasks, `depends_on` between siblings, folder-
//! versus-single-file queueing and the fresh ids each mints — the other
//! shape a producer may be asked to write, never a second task contract
//! with its own placeholders. Run with `--from`, it is the exact validation
//! `queue add --from` runs, with nothing written at the end of it.
//!
//! Both modes are read straight off [`super::queue::RESERVED_KEYS`],
//! [`super::queue::longest_agent_step`], [`super::queue::gather_tasks`]
//! and [`super::queue::validate_submission`] — the functions that actually
//! enforce the contract — so this can never say something the enforcement
//! does not, or the other way round.

use super::*;

/// Keys a task must set — refused by `parse_submission` when blank or
/// absent.
const REQUIRED_KEYS: &[&str] = &["id", "title", "group", "pipeline"];

/// Keys a task may set, and spoolway keeps exactly what it wrote.
const OPTIONAL_KEYS: &[&str] = &[
    "source",
    "plan",
    "depends_on",
    "gate_at",
    "epic",
    "ticket",
    "tracking",
    "base",
    "starts_from",
    "group_description",
    "labels",
    "complexity",
];

/// The keys spoolway's own dispatcher machinery throws away unconditionally
/// once a task reaches `parse_submission`, whatever value the task
/// gave them. Distinct from [`super::queue::RESERVED_KEYS`]: setting one of
/// *these* is not refused, it is simply thrown away, because a task
/// cannot know the run id, the worktree path or the launch counters before
/// any of them exist.
///
/// Most of these are overwritten by one of the `front.<field> = ...`
/// assignments in `parse_submission` — everything but `hook_skipped` and the
/// five quota-park keys at the end, which have no `Frontmatter` field left
/// to assign: a task still carrying one of those six is a task file that
/// predates their retirement, and `RETIRED_HOOK_KEYS` and
/// `RETIRED_PARK_KEYS` (`src/task.rs`) strip it out of `extra` instead, the
/// same way `Task::parse` drops one already queued.
const IGNORED_KEYS: &[&str] = &[
    "borrowed",
    "last_report",
    "blocked_from",
    "parked_from",
    "escalated",
    "loop_spent",
    "parked_by_stop",
    "person_resumed",
    "resume",
    "restart",
    "patch",
    "replay_of",
    "worktree_path",
    "workspace_id",
    "pane_id",
    "tab_id",
    "spare_pane",
    "paused_at",
    "paused_by",
    "hook_paused",
    "hook_error",
    "missing_start_branch",
    "parent_work_tip",
    "launched_at",
    "steps",
    "rounds",
    "arrivals",
    "launch_failures",
    "launch_busy_since",
    "unblock_laps",
    "held_pass_to",
    "unblocked_from",
    "cleanup_hold",
    "held_tip",
    "arrived_from",
    "usage_limit_hold",
    "quota_retries",
    "parked_until",
    "parked_window",
    "parked_at",
    "hook_skipped",
];

/// What a task does with a key none of the four groups above name.
const PASSTHROUGH: &str = "any key not named here survives untouched, for a project's own \
     metadata — except one that reads as a named key once case, `-` and `_` are \
     ignored (`gate-at`, `ID`, `gateAt`), which is refused with the key it means";

/// The named key `key` is a misspelling of, if it is one, and whether that
/// key is one a task may set.
///
/// A misspelling is the same letters in any case, with `-` and `_` anywhere
/// or nowhere: `gate-at`, `Gate_At` and `gateAt` are all `gate_at`. Left
/// alone they land in the task's passthrough metadata and the intent behind
/// them is lost without a word. A key spelt exactly right, or one that reads as none of
/// the four groups, gives `None`, so a project's own metadata key is never
/// refused.
///
/// Built from the same four groups the contract prints, so the check cannot
/// know a key the contract does not name.
pub(crate) fn misspelt_key(key: &str) -> Option<(&'static str, bool)> {
    // Both sides lose `-` and `_`, so `gateAt` (which has neither) meets
    // `gate_at`. The `!= key` test keeps the exact spelling accepted.
    let fold = |s: &str| s.to_ascii_lowercase().replace(['-', '_'], "");
    let folded = fold(key);
    let named = |group: &'static [&'static str], settable: bool| {
        group
            .iter()
            .find(|known| fold(known) == folded && **known != key)
            .map(|known| (*known, settable))
    };
    named(REQUIRED_KEYS, true)
        .or_else(|| named(OPTIONAL_KEYS, true))
        .or_else(|| named(super::queue::RESERVED_KEYS, false))
        .or_else(|| named(IGNORED_KEYS, false))
}

/// One sentence per settable key — [`REQUIRED_KEYS`] and [`OPTIONAL_KEYS`],
/// together — on how to fill it. Nothing here about sizing, non-goals or
/// acceptance criteria: that guidance belongs to the body skeleton, which
/// this same call ships under `pipelines.<name>.body`.
const FIELD_SENTENCES: &[(&str, &str)] = &[
    (
        "id",
        "A short, unique name for this task — becomes the filename, the branch \
         suffix and half a lane name, so it starts with a lowercase letter, holds \
         only lowercase letters, digits and hyphens, and is at most 100 characters \
         long.",
    ),
    (
        "title",
        "A Conventional Commits line: a type, the area of code in parentheses, a \
         colon, and one short present-tense sentence — `feat(queue): add a \
         --dry-run flag`. The type is one of `feat`, `fix`, `docs`, `refactor`, \
         `perf`, `test`, `build`, `ci` or `chore`; the parentheses come off when \
         no single area fits. Used verbatim — as the squashed commit's subject \
         and the pull request's title where nothing else sets one.",
    ),
    (
        "group",
        "The chain of work this task belongs to, read verbatim — required, since \
         a lane runs in the tab its group shares with its siblings.",
    ),
    (
        "source",
        "The URL of the tracker item this task came from — an issue, a pull \
         request or a Jira item — kept but never parsed. The item a planning \
         skill read through `spoolway issue show`, whenever there was one; a \
         plan page's path goes in `plan:` instead.",
    ),
    (
        "plan",
        "The plan page that argued this task's shape, as an absolute path — set \
         whenever a page was written, with or without an issue behind it. The \
         `o` menu's `open plan` opens it in the default browser. Kept but \
         never parsed, and never required.",
    ),
    (
        "depends_on",
        "Task ids that must finish before this one may start. A group is one \
         chain: every id named here must be in this task's own group, unless \
         this is that group's first task, in which case it may instead name \
         exactly one other group's own last task, stacking this group on top \
         of it.",
    ),
    (
        "pipeline",
        "Which pipeline to run this task on — required, and must name one of \
         the pipelines below.",
    ),
    (
        "gate_at",
        "A step id to pause the task on once it passes, for a person to \
         `spoolway resume` before it continues.",
    ),
    (
        "epic",
        "The `[issue_tracking]` open hook's own epic id for this task's group, \
         opaque and never parsed — write it by hand only when resuming a batch \
         a failed hook already opened one for.",
    ),
    (
        "ticket",
        "The `[issue_tracking]` open hook's own ticket id for this task, opaque \
         and never parsed. This is the key an inbound producer sets to hand a \
         task a ticket it already knows about, rather than have `open` mint \
         one — and, the same way, the resume path a failed batch leaves behind: a \
         task that already sets this is reported `kept` at `queue add` and \
         the hook never runs for it.",
    ),
    (
        "tracking",
        "Set to `off` — no other value is accepted — to run no \
         `[issue_tracking]` hook event for this task and never hold it \
         waiting on one. Written automatically on every task of a group \
         ticked on the issue question or named by `queue add --no-tracking`, \
         and on every task in a batch whose tool-requirements gate was \
         answered to decline tracking; write it by hand only to queue a task \
         the same way without any of those.",
    ),
    (
        "base",
        "The branch the plan lands in, by default the contract's own top-level \
         `base`, the branch the checkout it was printed in has out. A task with \
         no dependency is cut from it directly; a dependent is cut from its \
         first dependency's branch instead and must share that dependency's \
         `base`. Must name a branch the repository has locally or on `origin`. \
         Left unset, the submission's own `queue add --base` applies instead; \
         a submission that sets neither is refused, naming the task.",
    ),
    (
        "starts_from",
        "The branch this task's worktree is cut from, when it is not the \
         default — its first dependency's branch for a dependent (the branch \
         its pull request merged into, once it has merged), `base` \
         otherwise. Set it when that dependency's branch no longer exists \
         and GitHub cannot say where its pull request merged. Must name a \
         branch the repository has locally or on `origin` by the time the task starts, or the task pauses until a \
         person sets another and resumes it. Never picked for a task automatically.",
    ),
    (
        "group_description",
        "The group's own words for the issue a mirror opens above it — carried \
         verbatim into the open hook's `SPOOLWAY_GROUP_DESCRIPTION`. Only one \
         task of a group needs to set it; a submission is refused, naming \
         the group, when a hook is configured and none of the group's tasks \
         set it. Never required when no hook is configured.",
    ),
    (
        "labels",
        "Plain words for a hook to put on this task's own tracker issue and \
         its group's, beside whatever labels the hook adds itself. A label \
         may hold no whitespace and no comma — refused, naming the task and \
         the label — since a hook reads the whole list comma-joined in \
         `SPOOLWAY_LABELS`.",
    ),
    (
        "complexity",
        "The planner's estimate of how complex this task is, a \
         whole number from 1 to 100, 100 being extremely complex. There is no \
         rubric — weigh the task against the others cut beside it. Copied onto \
         every ledger row the task banks, so `spoolway eval --by task` shows it \
         beside what the run cost. Any other value is refused, naming the \
         task; a task without it runs as any other does.",
    ),
];

/// Rules `check_dependencies_set` and `validate_batch` enforce over a whole
/// submission, not any one task alone — worded for a reader with no
/// access to either function's source.
fn set_rules() -> Vec<String> {
    vec![
        "no two tasks in one submission may share an `id`, and none may name \
         an `id` already queued"
            .to_string(),
        "a `depends_on` may not name the task's own `id`".to_string(),
        "a `depends_on` must name a task already in the queue or the archive, or a \
         task in this same submission — not one queued nowhere at all"
            .to_string(),
        "a `depends_on` may not close a cycle, however many hops long".to_string(),
        "a dependency and its dependent must share the same `base` — a dependent's \
         worktree is cut from its dependency's branch, and that only ever merges \
         back into its own group's base"
            .to_string(),
        "when `issue_tracking.hook` is configured, every group must set \
         `group_description:` on at least one of its tasks — never required \
         with no hook configured"
            .to_string(),
    ]
}

/// Where a finished task goes, and what happens to it there — the half
/// of the contract that is not about a task's own content.
///
/// Read off [`Repo::pending_dir`] rather than spelled out as
/// `~/.spoolway/<project>/pending`, so a producer is handed the path this
/// machine actually resolves instead of a pattern it has to expand itself.
#[derive(Debug, serde::Serialize)]
struct ContractOutput {
    dir: String,
    filename: &'static str,
    verify: String,
    queue: &'static str,
}

/// One pipeline's own slice of the contract: its longest agent step, the
/// agent steps a `gate_at` may name, which of them are `last-of-chain` and
/// `first-of-chain`, this pipeline's own `description:`, and the body a task
/// on it is written from.
///
/// The `gate_at` list is every agent step of the pipeline (a command step
/// cannot be held for a person), not what any one task may
/// name: `queue add` refuses a step the task walks past, so a task with another
/// task above it in its group whose pipeline has a `last-of-chain` step may not
/// name its own, and a task that depends on another may not name its
/// `first-of-chain` step.
///
/// `longest_agent_step` no longer bounds a task id's length — see gh-359 and
/// [`crate::mux::check_task_id`] — but is kept here as information: every
/// lane starts in herdr as `<step>-<tag>`, so a task id's length never
/// reaches herdr's name, and it is the step id that is held to a limit. It
/// names the pipeline's longest step for a person who wants to know which
/// one that is.
#[derive(Debug, serde::Serialize)]
struct PipelineContract {
    longest_agent_step: String,
    gate_at: Vec<String>,
    /// The step a `run:` chain treats as the top of the chain — `None` when
    /// this pipeline marks no step `last: true`, the same case `pipeline
    /// show` renders by saying nothing rather than printing a placeholder.
    last_of_chain: Option<String>,
    /// The step only a chain's declared root runs — `None` when this pipeline
    /// marks no step `first: true`. Separate from `last_of_chain` because a
    /// pipeline may mark both, on different steps, and a producer sizing a
    /// chain needs to know which end each one lands on.
    first_of_chain: Option<String>,
    description: Option<String>,
    body: String,
}

#[derive(Debug, serde::Serialize)]
struct ContractKeys {
    required: &'static [&'static str],
    optional: &'static [&'static str],
    refused: &'static [&'static str],
    ignored: &'static [&'static str],
    passthrough: &'static str,
}

/// The routine shape, in prose — `spoolway jobs contract` is the format a
/// scheduled firing reads; this is the same shape read by hand, through
/// the routines tab's `enter` and `space`, or by `spoolway queue add --from`
/// pointed straight at a routine file. Kept here rather than only in
/// `docs/planning.md`, so a producer that writes a routine without ever
/// reading that page still gets `depends_on` and the id it will be queued
/// under right.
const ROUTINES_TEXT: &str = "One folder under this contract's own `dir`, nested however the \
                              project likes. Every `.md` at or below it is a finished task — one \
                              whole task per file, in exactly the shape the TASK contract above \
                              describes, never a skeleton with a placeholder left in it: a \
                              routine is read and queued whole, not filled in. A routine is never \
                              a task template: it does not live under, and needs none of, this \
                              contract's own `templates_dir` — writing a routine's own task into \
                              a `<pipeline>.md` skeleton there, in place of a plain finished task \
                              under `dir`, is exactly the confusion this section exists to \
                              prevent. A \
                              task may `depends_on` only a sibling in the same folder. Queuing the \
                              folder — `enter` on the routines tab, or a job whose `routine:` \
                              names a folder — mints a fresh id for every task under it and \
                              rewrites every `depends_on` naming a sibling onto the minted ids, so \
                              the same routine queues again without colliding with its own last \
                              run; queuing one `.md` file alone instead — `space` on the routines \
                              tab, or a job whose `routine:` names a file — mints that one task a \
                              fresh id too, with its `depends_on` emptied, since a lone task \
                              names no sibling in the batch it is about to join. The routine's own \
                              files on disk are never written to or consumed by any of this.";

/// The routine half of the contract: this project's own routines directory,
/// and [`ROUTINES_TEXT`] describing the shape found there.
#[derive(Debug, serde::Serialize)]
struct RoutinesContract {
    dir: String,
    /// The task templates directory a routine is not — named here, computed
    /// like `dir`, so [`ROUTINES_TEXT`] can point at it by field. It used to
    /// spell `.spoolway/templates/tasks/` out in the prose, which named a
    /// directory that does not exist in home mode (2026-10-02 review), where
    /// the setup folder is the workspace's `config/`.
    templates_dir: String,
    text: &'static str,
}

/// One sentence on how to size a breakdown — what `spoolway-tasks` used to
/// work out itself from a pipeline's model windows, before there was
/// anywhere to print it instead. Judgment, not arithmetic: see this task's
/// own non-goals for why no per-pipeline figure replaces it.
const SIZING: &str = "Cut a reasonable number of tasks for the shape at hand, each routed to \
                      one of the pipelines below. No arithmetic: split by subject first, then \
                      cut any subject that builds several standalone pieces along them, so a \
                      group's tasks come out roughly even in size. Keep each task's criteria \
                      under five bullets.";

/// The whole task contract, printed as JSON by bare `spoolway task
/// contract`.
#[derive(Debug, serde::Serialize)]
struct Contract {
    /// The branch the checkout this was run in has out — the base a
    /// producer writes on every task by default, since the branch somebody
    /// is on while planning says what the work builds on, and the board may
    /// be on another by the time it is sent. `null` on a detached checkout,
    /// which a producer takes as a reason to stop rather than guess one.
    base: Option<String>,
    sizing: &'static str,
    output: ContractOutput,
    keys: ContractKeys,
    set_rules: Vec<String>,
    fields: std::collections::BTreeMap<&'static str, &'static str>,
    pipelines: std::collections::BTreeMap<String, PipelineContract>,
    routines: RoutinesContract,
}

fn build_contract(repo: &Repo, pipelines: &Pipelines, cwd: &std::path::Path) -> Contract {
    let pipelines_out = pipelines
        .pipelines
        .iter()
        .map(|(name, pipeline)| {
            let longest = super::queue::longest_agent_step(pipeline);
            let body = crate::task_template::resolve_for(repo, pipeline);
            let last_of_chain = pipeline
                .steps
                .iter()
                .find(|step| step.last)
                .map(|step| step.id.clone());
            let first_of_chain = pipeline
                .steps
                .iter()
                .find(|step| step.first)
                .map(|step| step.id.clone());
            (
                name.clone(),
                PipelineContract {
                    longest_agent_step: longest.to_string(),
                    gate_at: pipeline
                        .steps
                        .iter()
                        .filter(|s| s.kind() == crate::pipeline::StepKind::Agent)
                        .map(|s| s.id.clone())
                        .collect(),
                    last_of_chain,
                    first_of_chain,
                    description: pipeline.description.clone(),
                    body,
                },
            )
        })
        .collect();

    let pending = repo.pending_dir();
    let pending = pending.display().to_string();

    Contract {
        // `cwd`, not `repo.checkout`: run from a worktree, the branch that
        // worktree has out is the one being planned on, not the main
        // checkout's.
        base: crate::repo::branch_at(cwd).ok(),
        sizing: SIZING,
        output: ContractOutput {
            verify: format!("spoolway task contract --from {pending}"),
            dir: pending,
            filename: "<id>.md, one task per file — this directory holds task \
                       tasks and nothing else",
            queue: "spoolway queue — writing a task does not queue it; a person \
                    selects a group there and sends it",
        },
        routines: RoutinesContract {
            dir: repo.routines_dir().display().to_string(),
            templates_dir: repo.task_templates_dir().display().to_string(),
            text: ROUTINES_TEXT,
        },
        keys: ContractKeys {
            required: REQUIRED_KEYS,
            optional: OPTIONAL_KEYS,
            refused: super::queue::RESERVED_KEYS,
            ignored: IGNORED_KEYS,
            passthrough: PASSTHROUGH,
        },
        set_rules: set_rules(),
        fields: FIELD_SENTENCES.iter().copied().collect(),
        pipelines: pipelines_out,
    }
}

/// Bare `spoolway task contract`: the contract, and nothing else on stdout —
/// see the acceptance criterion this exists to satisfy.
fn print_contract(repo: &Repo, pipelines: &Pipelines, cwd: &std::path::Path) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(&build_contract(repo, pipelines, cwd))?
    );
    Ok(())
}

/// `spoolway task contract --from`, once every task has passed: the same
/// four things a person would otherwise have to read the code to know were
/// checked, one line each, for every task in the batch.
fn print_check_report(tasks: &[Task], pipelines: &Pipelines) -> Result<()> {
    for task in tasks {
        if tasks.len() > 1 {
            println!("{}", task.id());
        }

        let pipeline_name = task
            .front
            .pipeline
            .as_deref()
            .expect("validate_batch refuses a task with no `pipeline:`");
        // Only checked for existing — `validate_batch` runs the same check
        // before ever writing a task, and this report exists to say what
        // that check already confirmed, not to run a second one.
        pipelines.get(pipeline_name)?;

        let rows = [
            (
                "frontmatter",
                "id, title, group and the body are present, and no key spoolway owns \
                 itself is set"
                    .to_string(),
            ),
            ("id", format!("`{}` is a path-safe task id", task.id())),
            (
                "depends_on",
                "every name resolves, in this set or in the queue".to_string(),
            ),
        ];
        for (label, text) in rows {
            println!("  {label:<12} {text}");
        }
        println!();
    }

    println!("no problems — nothing written");
    Ok(())
}

/// `spoolway task contract`: the contract itself with no arguments, or a
/// task checked against it with `--from` — the same validation `queue
/// add --from` runs, [`super::queue::validate_submission`] and all, with nothing
/// saved at the end of it. A refusal propagates exactly as `queue add
/// --from`'s own does, which is what gives the two the same wording: this is
/// not a second message written to match, it is the one error value both
/// commands return.
pub fn task_contract(
    repo: &Repo,
    pipelines: &Pipelines,
    args: &TaskContractArgs,
    // Read only by the bare contract, for its `base` — `--from` takes a
    // task's base from the task or `--base`, never from the checkout, the
    // same as `queue add --from` does.
    cwd: &std::path::Path,
) -> Result<()> {
    if args.from.is_empty() {
        return print_contract(repo, pipelines, cwd);
    }

    let tasks = super::queue::gather_tasks(&args.from)?;
    let mut asks = super::queue::OriginAsks::default();
    // `queue add` refuses a task whose start branch is missing right after
    // validating; the check has to run here too, or this says "no problems"
    // about a file `queue add` would turn away.
    let tasks = super::queue::validate_submission(
        repo,
        pipelines,
        args.base.as_deref(),
        &tasks,
        &[],
        &mut asks,
    )?;
    // A warning, not a refusal, as in `queue add`: the contract still holds.
    super::queue::warn_local_only_bases(repo, &tasks, &mut asks);
    print_check_report(&tasks, pipelines)
}

/// `spoolway task edit`: rewrite one section of a stopped task,
/// under its task lock.
///
/// A stopped task belongs to whoever is looking at its pane — see
/// `compose::situating`'s own bullet to that effect — and this is the tool
/// that makes good on it: nothing else in spoolway lets a lane, or a person
/// working alongside one, rewrite a queued task's body. Refused outright
/// against anything still moving, so a lane cannot use it to edit around
/// `spoolway report`'s own contract; a task on `paused` or `blocked` is not
/// moving until somebody who has read it says so.
///
/// Locked the same best-effort way [`super::report`] takes the lock for a
/// report: a lock a live process still holds after the wait is logged, and
/// the edit proceeds unlocked rather than being refused outright — the
/// person reading a stopped pane is exactly the reader this exists for, and
/// making them retry a benign race is a worse failure than the rare lost
/// update this guards against.
pub fn task_edit(repo: &Repo, args: &TaskEditArgs) -> Result<()> {
    crate::config::check_task_id(&args.task)?;

    let task_lock = crate::lock::TaskLock::acquire(&repo.task_lock_file(&args.task));
    if task_lock.is_err() {
        crate::problem_log::append(
            repo,
            &crate::problem_log::Problem::new(
                crate::problem_log::Kind::LockTaskHeld,
                "task lock still held, editing without it",
            )
            .task(&args.task),
        );
    }

    let mut task = repo.task(&args.task)?;
    let stage = task.stage();
    if stage != crate::pipeline::PAUSED
        && stage != crate::pipeline::BLOCKED
        && stage != crate::pipeline::HOOK_FAILED
    {
        bail!(
            "task `{}` is at `{stage}`, not `{}`, `{}` or `{}` — only a stopped task may \
             be rewritten this way.",
            args.task,
            crate::pipeline::PAUSED,
            crate::pipeline::BLOCKED,
            crate::pipeline::HOOK_FAILED
        );
    }

    let heading = format!("## {}", args.section);
    let content = read_section_content(&args.from)?;
    task.replace_section(&heading, &content)?;
    task.save()?;

    // The one action left once an edit lands: resuming, and only resuming —
    // `refuse_from_lane` still means a lane cannot type this itself, but the
    // person reading this pane can, and it is named key first, then the
    // command, exactly as every other choice a stop offers is now — see
    // `commands::report::stop_choices`, printed at the moment a report first
    // parks a task here rather than every time its task changes.
    println!(
        "{}: `{heading}` rewritten, {} lines\n\n  resuming it is still a person's:\n  resume   \
         [r]   spoolway resume {}",
        args.task,
        content.lines().count(),
        args.task
    );
    Ok(())
}

/// `--from`'s content: a file, or `-` for standard input — the same two
/// shapes `queue add --from` reads a task from, minus the directory and
/// stream-of-tasks cases neither makes sense for one section.
fn read_section_content(from: &str) -> Result<String> {
    if from == "-" {
        let mut body = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut body)
            .context("reading the new section from standard input")?;
        return Ok(body);
    }
    std::fs::read_to_string(from).with_context(|| format!("reading {from}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::testutil::*;

    /// A minimal, non-empty body — the shape most of these tests only need
    /// to exist, not to say anything in particular.
    const BODY: &str = "## Goal\n\nDo the thing.\n";

    /// A whole task, in the shape `--from` accepts: `id:` plus
    /// whatever else `extra` puts in the frontmatter, then `body`.
    /// `pipeline:` is required now, so this fills in the built-in `default`
    /// pipeline unless `extra` already names one.
    fn task_text(id: &str, extra: &str, body: &str) -> String {
        let pipeline = if extra.contains("pipeline:") {
            ""
        } else {
            "pipeline: default\n"
        };
        format!("---\nid: {id}\ntitle: {id}, done\n{pipeline}{extra}---\n{body}")
    }

    /// Write `text` under `repo.root` and hand back the path a `--from`
    /// entry would name.
    fn write_doc(repo: &Repo, name: &str, text: &str) -> String {
        let path = repo.root.join(name);
        std::fs::write(&path, text).unwrap();
        path.display().to_string()
    }

    /// The contract is all a plan writer reads about an id, so its sentence
    /// has to carry the length limit `task contract --from` enforces.
    #[test]
    fn the_contract_sentence_for_an_id_states_the_length_limit() {
        let sentence = FIELD_SENTENCES
            .iter()
            .find(|(key, _)| *key == "id")
            .map(|(_, sentence)| *sentence)
            .unwrap();
        assert!(
            sentence.contains(&format!("{} characters", crate::config::TASK_ID_MAX)),
            "{sentence}"
        );
    }

    /// `complexity` is an optional key, and its sentence tells a planner it
    /// is an estimate on a scale whose top means extremely complex, and does
    /// not call it experimental. Fails on the old sentence, which opened with
    /// "Experimental:".
    #[test]
    fn the_contract_lists_complexity_as_an_optional_key() {
        let (repo, _root_guard) = fixture("contract-complexity");
        let contract = build_contract(&repo, &Pipelines::builtin(), &repo.root);
        assert!(contract.keys.optional.contains(&"complexity"));
        let sentence = contract.fields["complexity"];
        for words in ["estimate", "1 to 100", "100 being extremely complex"] {
            assert!(sentence.contains(words), "{words}: {sentence}");
        }
        assert!(!sentence.contains("xperimental"), "{sentence}");
    }

    /// `task contract --from` refuses an out-of-range `complexity:` in the
    /// words `queue add --from` uses, since both reach `parse_submission`.
    /// Fails without the check: both accept it.
    #[test]
    fn from_refuses_a_complexity_out_of_range_the_same_way_add_does() {
        let (repo, _root_guard) = fixture("check-complexity");
        let text = task_text("hard", "group: demo\ncomplexity: 101\n", BODY);
        let path = write_doc(&repo, "hard.md", &text);

        let check_err = task_contract(
            &repo,
            &Pipelines::builtin(),
            &contract_args(&[&path]),
            &repo.root,
        )
        .unwrap_err();
        let said = format!("{check_err:#}");
        assert!(said.contains("hard.md"), "{said}");
        assert!(said.contains("`complexity: 101`"), "{said}");
        assert!(said.contains("from 1 to 100"), "{said}");

        let add_err = super::super::queue_add(
            &repo,
            &Pipelines::builtin(),
            &from_args(&[&path]),
            &repo.root,
            false,
        )
        .unwrap_err();
        assert_eq!(said, format!("{add_err:#}"));
        assert!(!repo.queue_dir().join("hard.md").exists());
    }

    /// `task contract --from` refuses a `starts_from:` naming a branch that
    /// does not exist, in the words `queue add` uses, and passes once the
    /// task names one that does. Fails without the check: it says "no
    /// problems" about the first.
    #[test]
    fn contract_refuses_a_start_branch_that_does_not_exist() {
        let (repo, _root_guard) = fixture("contract-missing-start");
        let pipelines = Pipelines::builtin();
        let gone = task_text("t", "group: demo\nstarts_from: no/such\n", BODY);
        let path = write_doc(&repo, "t.md", &gone);
        let err = task_contract(&repo, &pipelines, &contract_args(&[&path]), &repo.root)
            .expect_err("a start branch that is not there is reported");
        assert!(
            format!("{err:#}").contains(
                "t starts from no/such, which doesn't exist. set starts_from: in the task \
                 front matter and requeue."
            ),
            "{err:#}"
        );

        let set = task_text("t", "group: demo\nstarts_from: plan/demo\n", BODY);
        let path = write_doc(&repo, "t.md", &set);
        task_contract(&repo, &pipelines, &contract_args(&[&path]), &repo.root).unwrap();
    }

    /// `task contract --from` reports a task still holding the skeleton's
    /// placeholders, as `queue add` does. Fails without the check.
    #[test]
    fn contract_refuses_the_unfilled_skeleton() {
        let (repo, _root_guard) = fixture("contract-skeleton");
        let skeleton = crate::assets::task_template("default").unwrap();
        let path = write_doc(&repo, "t.md", &task_text("t", "group: demo\n", skeleton));
        let err = task_contract(
            &repo,
            &Pipelines::builtin(),
            &contract_args(&[&path]),
            &repo.root,
        )
        .expect_err("placeholders are reported");
        assert!(format!("{err:#}").contains("placeholder"), "{err:#}");
    }

    fn contract_args(paths: &[&str]) -> TaskContractArgs {
        TaskContractArgs {
            from: paths.iter().map(|p| p.to_string()).collect(),
            base: Some("plan/demo".to_string()),
        }
    }

    fn from_args(paths: &[&str]) -> QueueAddArgs {
        QueueAddArgs {
            from: paths.iter().map(|p| p.to_string()).collect(),
            base: None,
            dry_run: false,
            no_tracking: Vec::new(),
        }
    }

    /// The contract's `base` is the branch the directory it ran in has out:
    /// a worktree reports its own branch, not the main checkout's, and a
    /// detached checkout reports none at all.
    #[test]
    fn contract_base_is_the_branch_the_checkout_has_out() {
        let (repo, _root_guard) = fixture("contract-base");
        let json = |cwd: &std::path::Path| {
            serde_json::to_value(build_contract(&repo, &Pipelines::builtin(), cwd)).unwrap()
        };
        assert_eq!(json(&repo.root)["base"], "plan/demo");

        let worktree = crate::scratch::root("commands-contract-base-wt");
        let _ = std::fs::remove_dir_all(&worktree);
        let path = worktree.display().to_string();
        crate::repo::run(
            &repo.root,
            "git",
            &["worktree", "add", "-q", "-b", "feat/checkout", &path],
        )
        .unwrap();
        assert_eq!(json(&worktree)["base"], "feat/checkout");

        crate::repo::run(&worktree, "git", &["checkout", "-q", "--detach"]).unwrap();
        assert!(json(&worktree)["base"].is_null(), "{}", json(&worktree));
    }

    /// The `base` field's own description says what the field means for
    /// both kinds of task — a root task is cut from it directly, a
    /// dependent is cut from its first dependency's branch instead and
    /// must share its `base` — so a planner reading the contract does not
    /// take the field as naming where a dependent's worktree came from.
    #[test]
    fn base_field_explains_the_dependent_case() {
        let (repo, _root_guard) = fixture("contract-base-field-text");
        let contract = build_contract(&repo, &Pipelines::builtin(), &repo.root);
        let base = contract.fields["base"];
        assert!(
            base.contains("no dependency is cut from it"),
            "`base` should say a root task is cut from it directly: {base}"
        );
        assert!(
            base.contains("dependent is cut from its first dependency's branch")
                && base.contains("share"),
            "`base` should say a dependent is cut from its dependency's branch \
             and must share its `base`: {base}"
        );
    }

    /// The acceptance criterion this `routines` field exists for: the
    /// folder path, one finished task per file, folder-versus-single-file
    /// queueing, `depends_on` between siblings, fresh ids on every queue,
    /// and that a routine is never a task template.
    #[test]
    fn routines_section_names_every_fact_the_acceptance_criteria_list() {
        let (repo, _root_guard) = fixture("contract-routines-text");
        let contract = build_contract(&repo, &Pipelines::builtin(), &repo.root);
        assert_eq!(
            contract.routines.dir,
            repo.routines_dir().display().to_string()
        );
        assert_eq!(
            contract.routines.templates_dir,
            repo.task_templates_dir().display().to_string()
        );
        let text = contract.routines.text;
        for fact in [
            "finished task",
            "one whole task per file",
            "never a skeleton",
            "A routine is never a task template",
            "does not live under",
            "this contract's own `templates_dir`",
            "Queuing the folder",
            "mints a fresh id for every task",
            "queuing one `.md` file alone",
            "`depends_on` only a sibling in the same folder",
            "depends_on` emptied",
        ] {
            assert!(
                text.contains(fact),
                "routines contract drops `{fact}`: {text}"
            );
        }
    }

    /// Every public field [`crate::task::Frontmatter`] declares has to show up
    /// in one of the four groups bare `task contract` prints — read off
    /// `task.rs`'s own source rather than a hand-copied list, so a field added
    /// there and forgotten here fails the build instead of silently going
    /// missing from the contract.
    #[test]
    fn every_frontmatter_field_is_in_some_contract_group() {
        let (repo, _root_guard) = fixture("contract-groups");
        let contract = build_contract(&repo, &Pipelines::builtin(), &repo.root);
        let mut known = std::collections::BTreeSet::new();
        known.extend(contract.keys.required.iter().copied());
        known.extend(contract.keys.optional.iter().copied());
        known.extend(contract.keys.refused.iter().copied());
        known.extend(contract.keys.ignored.iter().copied());

        let fields = frontmatter_field_names();
        assert!(!fields.is_empty(), "found no fields to check at all");
        for field in fields {
            // `extra` is not a task key at all — it is the map every
            // unrecognised key round-trips through, which `keys.passthrough`
            // already describes in prose rather than by name.
            if field == "extra" {
                continue;
            }
            assert!(
                known.contains(field),
                "`{field}` is a public field of Frontmatter but is in none of \
                 task_contract's contract groups — add it to one"
            );
        }
    }

    /// A key a task may actually set — `required` or `optional` — has to
    /// carry one sentence in `fields` on how to fill it, read off the same
    /// contract rather than a hand-copied list: a key added to one group and
    /// forgotten in the other fails the build the same way a forgotten
    /// `Frontmatter` field does above.
    #[test]
    fn every_settable_key_has_a_fields_entry() {
        let (repo, _root_guard) = fixture("contract-fields");
        let contract = build_contract(&repo, &Pipelines::builtin(), &repo.root);
        let mut settable = std::collections::BTreeSet::new();
        settable.extend(contract.keys.required.iter().copied());
        settable.extend(contract.keys.optional.iter().copied());

        for key in settable {
            assert!(
                contract.fields.contains_key(key),
                "`{key}` may be set by a task but has no `fields` entry — add one"
            );
        }
    }

    /// The name of every field declared directly on `pub struct Frontmatter`
    /// in `task.rs`, in source order.
    fn frontmatter_field_names() -> Vec<&'static str> {
        const SRC: &str = include_str!("../task.rs");
        let struct_start = SRC
            .find("pub struct Frontmatter {\n")
            .expect("`pub struct Frontmatter {` not found in task.rs");
        // Past the declaration line itself, which would otherwise read as a
        // field named `struct Frontmatter {`.
        let body = &SRC[struct_start + "pub struct Frontmatter {\n".len()..];
        let struct_end = body
            .find("\n}")
            .expect("Frontmatter's closing brace not found");
        let body = &body[..struct_end];

        body.lines()
            .filter_map(|line| line.trim().strip_prefix("pub "))
            .filter_map(|rest| rest.split(':').next())
            .map(str::trim)
            .collect()
    }

    /// The sections the acceptance criteria names, all present, and the
    /// JSON on stdout with nothing else beside it.
    #[test]
    fn bare_contract_prints_only_the_contract_as_json() {
        let (repo, _root_guard) = fixture("contract-bare");
        let value: serde_json::Value = serde_json::from_str(
            &serde_json::to_string(&build_contract(&repo, &Pipelines::builtin(), &repo.root))
                .unwrap(),
        )
        .unwrap();
        assert!(
            value.get("default").is_none(),
            "no project default to advertise: {value}"
        );
        assert!(value["sizing"].is_string(), "{value}");
        assert!(value.get("keys").is_some());
        assert!(value.get("fields").is_some());
        assert!(value.get("pipelines").is_some());
        assert!(value.get("set_rules").is_some());
        assert!(value["keys"]["passthrough"].is_string(), "{value}");
        assert!(
            value["pipelines"]["default"]["longest_agent_step"].is_string(),
            "{value}"
        );
        assert!(
            !value["pipelines"]["default"]
                .as_object()
                .unwrap()
                .contains_key("id_budget"),
            "gh-359: no pipeline-dependent task-id budget to advertise: {value}"
        );
        assert!(
            value["pipelines"]["default"]["gate_at"].is_array(),
            "{value}"
        );
        assert!(value["pipelines"]["default"]["body"].is_string(), "{value}");
        assert!(
            !value["pipelines"]["default"]
                .as_object()
                .unwrap()
                .contains_key("window"),
            "no per-pipeline `window` — a caller judges sizing by subject first and size \
             second, not arithmetic: {value}"
        );
    }

    /// The `title` field names every Conventional Commits type this project
    /// actually uses — `assets/skills/*/spoolway-tasks/SKILL.md` hardcodes
    /// the same nine today, and this is the one place a caller should be
    /// able to read them from instead.
    #[test]
    fn title_field_names_all_nine_commit_types() {
        let (repo, _root_guard) = fixture("contract-title-types");
        let contract = build_contract(&repo, &Pipelines::builtin(), &repo.root);
        let title = contract.fields["title"];
        for kind in [
            "feat", "fix", "docs", "refactor", "perf", "test", "build", "ci", "chore",
        ] {
            assert!(
                title.contains(kind),
                "`title` should name the `{kind}` commit type: {title}"
            );
        }
    }

    /// `gate_at` lists agent steps only: a command step cannot be held for a
    /// person, so the contract does not offer one. Fails without the filter:
    /// the default pipeline's `handover` command is listed.
    #[test]
    fn pipeline_contract_lists_only_agent_steps_for_gate_at() {
        let pipelines = Pipelines::builtin();
        let (repo, _root_guard) = fixture("contract-gate-at-agents");
        let contract = build_contract(&repo, &pipelines, &repo.root);

        let gate_at = &contract.pipelines["default"].gate_at;
        assert!(
            gate_at.iter().any(|step| step == "implement"),
            "{gate_at:?}"
        );
        assert!(
            !gate_at.iter().any(|step| step == "handover"),
            "{gate_at:?}"
        );
    }

    /// Every pipeline carries its own `description:` and `last_of_chain` —
    /// the two facts a caller otherwise has to open `pipeline show` for.
    /// `last_of_chain` is `None` for a pipeline that marks no step
    /// `last: true`, and the step's own id for one that does.
    #[test]
    fn pipeline_contract_carries_description_and_last_of_chain() {
        let mut pipelines = Pipelines::builtin();
        let with_last = pipelines.pipelines.get_mut("default").unwrap();
        with_last.description = Some("a test pipeline".to_string());
        let last_step_id = with_last.steps.first().unwrap().id.clone();
        with_last.steps.first_mut().unwrap().last = true;

        let (repo, _root_guard) = fixture("contract-last-of-chain");
        let contract = build_contract(&repo, &pipelines, &repo.root);

        let default_out = &contract.pipelines["default"];
        assert_eq!(default_out.description.as_deref(), Some("a test pipeline"));
        assert_eq!(
            default_out.last_of_chain.as_deref(),
            Some(last_step_id.as_str())
        );

        // `bugfix` marks no step `last: true` in this fixture — `None`
        // rather than a made-up placeholder.
        let bugfix_out = &contract.pipelines["bugfix"];
        assert_eq!(bugfix_out.last_of_chain, None);
    }

    /// `first_of_chain` names the step only a chain's declared root runs, the
    /// same way `last_of_chain` names the one only its top runs. A pipeline
    /// may mark both, on different steps, so the two fields are read
    /// independently and neither shadows the other.
    #[test]
    fn pipeline_contract_carries_first_of_chain_beside_last_of_chain() {
        let mut pipelines = Pipelines::builtin();
        let with_both = pipelines.pipelines.get_mut("default").unwrap();
        let first_step_id = with_both.steps.first().unwrap().id.clone();
        let last_step_id = with_both.steps.last().unwrap().id.clone();
        with_both.steps.first_mut().unwrap().first = true;
        with_both.steps.last_mut().unwrap().last = true;

        let (repo, _root_guard) = fixture("contract-first-of-chain");
        let contract = build_contract(&repo, &pipelines, &repo.root);

        let default_out = &contract.pipelines["default"];
        assert_eq!(
            default_out.first_of_chain.as_deref(),
            Some(first_step_id.as_str())
        );
        assert_eq!(
            default_out.last_of_chain.as_deref(),
            Some(last_step_id.as_str())
        );

        // `bugfix` marks no step `first: true` in this fixture — `None`
        // rather than a made-up placeholder, the same as `last_of_chain`.
        let bugfix_out = &contract.pipelines["bugfix"];
        assert_eq!(bugfix_out.first_of_chain, None);
    }

    /// The contract names the directory a task is written to, and names
    /// the one this machine actually resolves — a producer that writes where
    /// `output.dir` says has written where `spoolway queue` reads, with no
    /// path pattern for it to expand on its own.
    #[test]
    fn the_contract_names_the_directory_tasks_are_written_to() {
        let (repo, _root_guard) = fixture("contract-output");
        let contract = build_contract(&repo, &Pipelines::builtin(), &repo.root);

        assert_eq!(
            std::path::Path::new(&contract.output.dir),
            repo.pending_dir()
        );
        assert!(
            contract.output.verify.contains(&contract.output.dir),
            "the check command has to name the directory: {}",
            contract.output.verify
        );
    }

    /// A task `queue add --from` would accept is reported with no
    /// problems, and nothing is written — the whole point of the command.
    #[test]
    fn from_accepts_a_good_task_and_writes_nothing() {
        let (repo, _root_guard) = fixture("check-good");
        let text = task_text(
            "checked",
            "group: demo\ntouches: [notes/checked.md]\n",
            BODY,
        );
        let path = write_doc(&repo, "checked.md", &text);

        assert!(
            task_contract(
                &repo,
                &Pipelines::builtin(),
                &contract_args(&[&path]),
                &repo.root
            )
            .is_ok()
        );
        assert!(
            !repo.queue_dir().join("checked.md").exists(),
            "a check must never write the task it validated"
        );
    }

    /// `task contract --from` runs `queue add --from`'s own base rule, not
    /// an ambient one of its own: a task with no `base:` and no
    /// `--base` is refused here exactly as `queue add` would refuse it,
    /// rather than checking out clean because this command reads the
    /// checkout's branch instead.
    #[test]
    fn from_refuses_a_task_with_no_base_and_no_flag() {
        let (repo, _root_guard) = fixture("check-no-base");
        let text = task_text("checked", "group: demo\n", BODY);
        let path = write_doc(&repo, "checked.md", &text);

        let err = task_contract(
            &repo,
            &Pipelines::builtin(),
            &TaskContractArgs {
                from: vec![path.clone()],
                base: None,
            },
            &repo.root,
        )
        .unwrap_err();
        assert!(err.to_string().contains("no `base:`"), "{err:#}");

        assert!(
            task_contract(
                &repo,
                &Pipelines::builtin(),
                &TaskContractArgs {
                    from: vec![path],
                    base: Some("plan/demo".to_string()),
                },
                &repo.root,
            )
            .is_ok(),
            "--base covers it exactly as queue add --base would"
        );
    }

    /// The same refusal `queue add --from` gives for a task setting a
    /// reserved key, word for word — because this reaches the very same
    /// `parse_submission` rather than a second copy of its checks.
    #[test]
    fn from_refuses_a_reserved_key_the_same_way_add_does() {
        // One repo and one path for both calls: `contract --from` writes
        // nothing, so `add` afterwards sees the very same task at the
        // very same path, and the two error strings can be compared for
        // real — a second fixture would only ever differ by its own temp
        // path.
        let (repo, _root_guard) = fixture("check-reserved");
        let text = task_text("bad", "group: demo\nrun: r00001\n", BODY);
        let path = write_doc(&repo, "bad.md", &text);

        let check_err = task_contract(
            &repo,
            &Pipelines::builtin(),
            &contract_args(&[&path]),
            &repo.root,
        )
        .unwrap_err();
        assert!(
            !repo.queue_dir().join("bad.md").exists(),
            "a refused check must not write anything either"
        );

        let add_err = super::super::queue_add(
            &repo,
            &Pipelines::builtin(),
            &from_args(&[&path]),
            &repo.root,
            false,
        )
        .unwrap_err();

        assert_eq!(format!("{check_err:#}"), format!("{add_err:#}"));
    }

    /// A task key written in camelCase is the same key spelt another way,
    /// so it is refused naming the key it means, the way `gate-at:` is —
    /// not passed along as the project's own metadata. A key spelt exactly
    /// right, and one that matches no known key, are still accepted.
    #[test]
    fn a_camelcase_spelling_of_a_task_key_is_refused_naming_the_key_it_means() {
        let (repo, _root_guard) = fixture("check-camelcase");
        for (spelt, means, value) in [
            ("gateAt", "gate_at", "review"),
            ("startsFrom", "starts_from", "main"),
            ("dependsOn", "depends_on", "other"),
            ("groupDescription", "group_description", "a chain of work"),
        ] {
            let text = task_text("bad", &format!("group: demo\n{spelt}: {value}\n"), BODY);
            let path = write_doc(&repo, "bad.md", &text);
            let err = task_contract(
                &repo,
                &Pipelines::builtin(),
                &contract_args(&[&path]),
                &repo.root,
            )
            .unwrap_err();
            let msg = format!("{err:#}");
            assert!(
                msg.contains(&format!(
                    "sets `{spelt}:`, which spoolway does not read — it means `{means}:`. \
                     rename it to `{means}:`."
                )),
                "{spelt}: should be refused naming {means}:, got: {msg}"
            );
        }

        let text = task_text(
            "good",
            "group: demo\ngate_at: review\nsomeOwnKey: kept\n",
            BODY,
        );
        let path = write_doc(&repo, "good.md", &text);
        task_contract(
            &repo,
            &Pipelines::builtin(),
            &contract_args(&[&path]),
            &repo.root,
        )
        .expect("a key spelt right and a key of the project's own are accepted");
    }

    /// Every known key is accepted spelt right, and every one with an
    /// underscore is refused only in its other spellings: a key that merely
    /// shares a prefix passes. Checking the plain keys too catches two known
    /// keys that fold alike, which would refuse one of them on every task.
    #[test]
    fn misspelt_key_refuses_only_the_spellings_of_each_underscore_key() {
        let groups: [&[&str]; 4] = [
            REQUIRED_KEYS,
            OPTIONAL_KEYS,
            super::super::queue::RESERVED_KEYS,
            IGNORED_KEYS,
        ];
        for known in groups.iter().flat_map(|g| g.iter()) {
            assert_eq!(misspelt_key(known), None, "{known} is spelt right");
        }
        let mut seen = 0;
        for known in groups
            .iter()
            .flat_map(|g| g.iter())
            .filter(|k| k.contains('_'))
        {
            seen += 1;
            let camel = known
                .split('_')
                .enumerate()
                .map(|(i, w)| {
                    if i == 0 {
                        w.to_string()
                    } else {
                        w[..1].to_ascii_uppercase() + &w[1..]
                    }
                })
                .collect::<String>();
            assert_eq!(misspelt_key(&camel).map(|m| m.0), Some(*known), "{camel}");
            assert_eq!(
                misspelt_key(&known.replace('_', "-")).map(|m| m.0),
                Some(*known)
            );
            assert_eq!(misspelt_key(known), None, "{known} is spelt right");
            assert_eq!(misspelt_key(&format!("{camel}Extra")), None, "{camel}Extra");
        }
        assert!(seen > 5, "the groups held {seen} underscore keys");
    }

    /// The whole point: a stopped task is rewritten in place, and
    /// the rest of the file — frontmatter, every other section — survives
    /// untouched.
    #[test]
    fn task_edit_rewrites_a_paused_tasks_named_section() {
        let (repo, _root_guard) = fixture("edit-paused");
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.front.paused_at = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.append_to_section("## Handoff", "keep me\n");
        task.save().unwrap();

        let from = write_doc(&repo, "mockup.txt", "line one\nline two\nline three\n");
        task_edit(
            &repo,
            &TaskEditArgs {
                task: "ship".into(),
                section: "Goal".into(),
                from,
            },
        )
        .unwrap();

        let task = queued(&repo, "ship");
        assert_eq!(
            task.section("## Goal").unwrap(),
            "line one\nline two\nline three"
        );
        assert_eq!(
            task.section("## Handoff").unwrap(),
            "keep me",
            "a section this edit did not name is untouched"
        );
        assert_eq!(task.stage(), crate::pipeline::PAUSED, "still paused");
    }

    /// Nothing still moving may be rewritten this way — the boundary the
    /// acceptance criteria draw between a lane's own report and a person (or
    /// a lane speaking for one) editing the task out from under it.
    #[test]
    fn task_edit_refuses_a_task_that_is_neither_paused_nor_blocked() {
        let (repo, _root_guard) = fixture("edit-not-stopped");
        add(&repo, "ship", &[]);

        let from = write_doc(&repo, "mockup.txt", "new goal\n");
        let err = task_edit(
            &repo,
            &TaskEditArgs {
                task: "ship".into(),
                section: "Goal".into(),
                from,
            },
        )
        .unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "task `ship` is at `queued`, not `paused`, `blocked` or `hook_failed` — only a \
             stopped task may be rewritten this way."
        );

        let task = queued(&repo, "ship");
        assert_eq!(
            task.section("## Goal").unwrap(),
            "Do the thing.",
            "refused, so the task is untouched"
        );
    }

    /// A `blocked` task is stopped exactly the same as a `paused` one.
    #[test]
    fn task_edit_accepts_a_blocked_task_too() {
        let (repo, _root_guard) = fixture("edit-blocked");
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        let from = write_doc(&repo, "mockup.txt", "fixed\n");
        task_edit(
            &repo,
            &TaskEditArgs {
                task: "ship".into(),
                section: "Goal".into(),
                from,
            },
        )
        .unwrap();

        assert_eq!(queued(&repo, "ship").section("## Goal").unwrap(), "fixed");
    }

    /// A task stopped by its hook is held for a person too, and an edit
    /// leaves its hook's marker in place, so `resume` still reruns the hook.
    #[test]
    fn task_edit_accepts_a_hook_failed_task_and_keeps_its_hook_marker() {
        let (repo, _root_guard) = fixture("edit-hook-failed");
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.front.hook_paused = Some(crate::pipeline::QUEUED.into());
        task.set_stage(crate::pipeline::HOOK_FAILED, None);
        task.save().unwrap();

        let from = write_doc(&repo, "mockup.txt", "fixed\n");
        task_edit(
            &repo,
            &TaskEditArgs {
                task: "ship".into(),
                section: "Goal".into(),
                from,
            },
        )
        .unwrap();

        let task = queued(&repo, "ship");
        assert_eq!(task.section("## Goal").unwrap(), "fixed");
        assert_eq!(task.stage(), crate::pipeline::HOOK_FAILED);
        assert_eq!(
            task.front.hook_paused.as_deref(),
            Some(crate::pipeline::QUEUED)
        );
    }

    /// A heading the body does not have is refused by name, rather than
    /// silently appended where `append_to_section` would have put it — an
    /// edit names a section the task's own template already put there.
    #[test]
    fn task_edit_refuses_a_heading_the_body_does_not_have() {
        let (repo, _root_guard) = fixture("edit-no-such-section");
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let from = write_doc(&repo, "mockup.txt", "text\n");
        let err = task_edit(
            &repo,
            &TaskEditArgs {
                task: "ship".into(),
                section: "Mockup".into(),
                from,
            },
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("## Mockup"), "{err:#}");
    }
}
