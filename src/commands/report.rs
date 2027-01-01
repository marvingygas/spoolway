//! `spoolway report`, and the verb that moves a settled or stuck task:
//! `resume`.

use super::*;

/// Advance a task according to what the step reported.
///
/// The prompt names an outcome; this resolves the destination from the
/// pipeline. That indirection is what keeps role prompts free of any
/// knowledge of the pipeline's shape.
///
/// `started_for` is the step the dispatcher started this lane for — read once
/// at the CLI boundary and handed in, never read from the environment here.
/// The environment is process-wide and a report is not: reading it inside this
/// function let any other spoolway in the same process decide what this task
/// was judged against, which under `cargo test` meant whichever task reported
/// while a sibling had the variable set. `None` means nobody started this — a
/// person running `spoolway report` by hand, reporting on the task as it
/// stands.
pub fn report(
    repo: &Repo,
    pipelines: &Pipelines,
    args: &ReportArgs,
    started_for: Option<&str>,
) -> Result<()> {
    let id = resolve_task_id(args.task.as_deref())?;

    // A report refused to a lane goes to the problem log under the command
    // the lane typed. A person's own `spoolway report` has no `started_for`
    // and is a typo to fix at the prompt, not a lane to find a prompt for.
    let refused = |command: &str, why: &str| {
        if let Some(step) = started_for {
            note_lane_refused(repo, command, why, Some(&id), Some(step));
        }
    };

    // Held across this whole read-modify-write, so a dispatcher pass that
    // read this task file before the report cannot write a stale copy back
    // after it — the lost report of review finding 2. There is no
    // multiplexer call anywhere in `report`, so the one rule this lock has
    // is kept here.
    //
    // The one slow thing under the lock is `commit_lane_work` below — a
    // local `git add -A` + `git commit` in the lane's worktree, well inside
    // `TaskLock::WAIT` in normal use. If it ever does run long, a waiting
    // dispatcher's `persist` still reload-checks `last_report` once its own
    // wait times out, so the worst case is a slower pass, not a lost report.
    //
    // Best effort: a lock a live process still holds after the wait is
    // logged, and the report proceeds unlocked rather than being refused.
    let task_lock = crate::lock::TaskLock::acquire(&repo.task_lock_file(&id));
    if task_lock.is_err() {
        crate::problem_log::append(
            repo,
            &crate::problem_log::Problem::new(
                crate::problem_log::Kind::LockTaskHeld,
                "task lock still held, reporting without it",
            )
            .task(&id),
        );
    }

    let mut task = repo.task(&id)?;
    let pipeline = pipelines.for_task(&task)?;
    let mut current = task.stage().to_string();

    // A lane started for a step that a person's own Escape (or the board's
    // `pause`) parked mid-turn, with no idea any of that happened, reports in
    // against the step it actually ran — not `paused`, which is all the
    // task's own stage says now. This report is itself proof the lane is
    // alive and working, the same fact `dispatch::auto_restore_parked`
    // otherwise waits for the next pass to see off the lane list — so it is
    // undone here, ahead of the `started_for` guard below, rather than left
    // for that pass to catch. Left alone for a gate (`paused_at` set —
    // waiting on a decision, not a lane) or an escalated park
    // (`tear_down_and_escalate`'s own road), where `started_for` still
    // answers "no" below and the report is refused the way it always was.
    if current == crate::pipeline::PAUSED
        && !task.front.escalated
        && task.front.paused_at.is_none()
        && started_for.is_some_and(|step| task.front.parked_from.as_deref() == Some(step))
    {
        let parked_from = task.front.parked_from.clone().expect("checked above");
        task.front.parked_from = None;
        task.front.escalated = false;
        task.front.resume = None;
        // A stop's mark is spent by any resume, whoever sends it — see
        // `back_onto_its_step`'s own clear of the same field. The stop
        // popup's interrupt parks with `parked_from` set exactly like a person's
        // own Escape does, so this shape can be either; left set, the next
        // `spoolway start` would read `resume_stop_parked` and carry this
        // task through a gate with nobody there to answer it.
        task.front.parked_by_stop = false;
        task.set_stage_unbanked(
            &parked_from,
            "a late report landed on the step it parked from",
        );
        current = parked_from;
    }

    // A lane may only report on the step it was started for.
    //
    // Without this, a second report from one lane is applied to whatever step
    // the task moved to on the first — which advances it again, and the step in
    // between never starts a lane at all. Every report says `pass`, the task
    // reaches `done`, and the only trace is a missing log file.
    //
    // Found in a live run: an archivist reported twice at `document`, so the
    // step after it was credited with a pass it never ran. That step is
    // `handover` — the one that opens the pull request and, on the plan's last
    // open task, merges the stack — so the change was archived with nothing
    // pushed anywhere, the same damage as `handover` skipping the work, from a
    // step that never ran it.
    //
    // `started_for` is the dispatcher's own word for what this lane is, set
    // for every lane it starts. Absent means nobody started this: a person
    // running `spoolway report` by hand is reporting on the task as it stands,
    // which is exactly what the stage says.
    if let Some(started_for) = started_for
        && !started_for.is_empty()
        && started_for != current
    {
        refused(
            "spoolway report",
            &format!("the lane was started for `{started_for}` and the task is at `{current}`"),
        );
        bail!(
            "this lane was started for `{started_for}`, but task `{id}` is at \
                 `{current}` now — so this report is about a step the task has already \
                 left, and applying it would advance the task past `{current}` without \
                 anything having run it.\n\n\
                 a lane reports once, at the end of its turn. if you have already \
                 reported, your turn is over and there is nothing more to do."
        );
    }

    // The four flags share one clap `group` (see `cli::ReportArgs`), so clap
    // refuses any command line that gives more than one of them before this
    // runs. The ordered match is therefore dead defence, not a precedence
    // rule anyone relies on — it is kept only so that loosening that group
    // later fails closed on a known order rather than on a random arm. When
    // exactly one is set the order does not matter; when none is, the last
    // arm reports the omission.
    let outcome = match (args.pass, args.fail, args.block, args.pause) {
        (true, _, _, _) => Outcome::Pass,
        (_, true, _, _) => Outcome::Fail,
        (_, _, true, _) => Outcome::Block,
        (_, _, _, true) => Outcome::Pause,
        _ => {
            refused("spoolway report", "it named no outcome");
            bail!("say what happened: --pass, --fail, --block, or --pause")
        }
    };

    // `--pause` says nothing short of a person can clear this, which only
    // means anything on `blocked` itself — every other step still has
    // `--fail` and `--block` for exactly that fact. Refused here, at the top,
    // rather than left to fall through to whatever `step.destination` would
    // have made of an outcome no other step's graph was ever asked to draw an
    // edge for.
    if outcome == Outcome::Pause && current != crate::pipeline::BLOCKED {
        refused(
            "spoolway report --pause",
            &format!("the task is at `{current}`, not `blocked`"),
        );
        bail!(
            "--pause only means anything on `{blocked}` — task `{id}` is at `{current}`, which \
             still has `--fail` and `--block` to say the same thing",
            blocked = crate::pipeline::BLOCKED,
        );
    }

    // `--stage` names where a pass from `blocked` lands, in place of
    // `cleared_block_target`'s own answer — refused the same way `--pause`
    // is, by name, on every step but `blocked`, and only for a `--pass`:
    // naming a destination for `--fail`, `--block` or `--pause` off
    // `blocked` would be asking a report that already has nowhere to go
    // (see `paused_from_blocked` in [`route`]) to pick one anyway.
    //
    // Two distinct ways to trip this, told apart so neither refusal reads
    // as contradicting itself: off `blocked` entirely, naming the step this
    // report actually is at gives a lane somewhere to go from here (a plain
    // `--pass`, same as `--pause`'s own refusal above); on `blocked` itself
    // with anything but a `--pass`, naming the step again would read as
    // "you are at blocked, but --stage only works from blocked" — so this
    // one names the *outcome* that is wrong instead.
    if args.stage.is_some() && current != crate::pipeline::BLOCKED {
        refused(
            "spoolway report --stage",
            &format!("the task is at `{current}`, not `blocked`"),
        );
        bail!(
            "--stage only means anything on a `--pass` from `{blocked}` — task `{id}` is at \
             `{current}`, which has no `--stage` to give: report a plain `--pass` instead",
            blocked = crate::pipeline::BLOCKED,
        );
    }
    if args.stage.is_some() && current == crate::pipeline::BLOCKED && outcome != Outcome::Pass {
        refused(
            "spoolway report --stage",
            &format!("the report is a `--{outcome}`, not a `--pass`"),
        );
        bail!(
            "--stage only means anything on a `--pass` from `{blocked}` — this report is a \
             `--{outcome}`, not a `--pass`",
            blocked = crate::pipeline::BLOCKED,
        );
    }
    // Closing a task skips every step it has left, some of which may hand
    // work over, so it is a person's call alone — see `close_as_done`. The
    // unblocker is told where a person does it, since that is what it should
    // advise when it judges a task cannot go on.
    if args.stage.as_deref() == Some(crate::pipeline::DONE) {
        refused(
            "spoolway report --stage",
            "closing a task as `done` is a person's call",
        );
        bail!(
            "only a person can close a task as `{done}`. pass, block, or name a step to run \
             instead; a person can close it from the board's resume popup or with \
             `spoolway resume {id} --stage {done}`.",
            done = crate::pipeline::DONE,
        );
    }

    // What this step wants the next one to know, credited to the step that
    // said it — written whatever the outcome, since a lane that blocked can
    // still have learned something worth leaving behind. Appended one line
    // per non-blank `--handoff`, in the same save that routes the task, so a
    // dependent task's `spoolway queue show` never finds the note without the
    // routing that made it current.
    //
    // Normalised once, here, and read again by the held report's refusal and
    // its pane below, so what the person reads and what `## Handoff` keeps
    // are the same list. A blank `--handoff` says nothing, so it is left out
    // of all three rather than written as an empty bullet.
    let handoffs: Vec<String> = args
        .handoff
        .iter()
        .map(|handoff| handoff.trim().replace('\n', " "))
        .filter(|handoff| !handoff.is_empty())
        .collect();
    for handoff in &handoffs {
        task.append_to_section("## Handoff", &format!("- `{current}` — {handoff}\n"));
    }

    // Nothing here checks what a lane wrote against a path list any more —
    // `blocked_on_write` and `blocked_on_overreach` are retired: both only
    // ever matched this project's own tracked files, since
    // `git status --porcelain` never lists anything git-ignored, and every
    // runtime file either check named was git-ignored. Confinement is now
    // the person's own agent settings, outside this repository — see
    // `docs/concepts.md`'s Reach section.

    // A lane can report from outside a worktree that was deleted under it,
    // for instance by running `spoolway report` from the repository. Its
    // `--pass` would carry the step on as though its work had survived, so
    // the report is read as a `--block` instead, with the vanished worktree
    // as the reason. `--block` is left alone, and so is `blocked`, whose
    // lane is the one clearing a block. The dispatcher makes the same
    // judgement for a lane it finds still running.
    let outcome = match task.front.worktree_path.as_deref() {
        Some(vanished)
            if !vanished.is_dir()
                && current != crate::pipeline::BLOCKED
                && matches!(outcome, Outcome::Pass | Outcome::Fail) =>
        {
            let reason = crate::dispatch::vanished_worktree_reason(&current, vanished);
            task.append_to_section("## Blocker", &format!("- {reason}\n"));
            task.log_status(&format!(
                "`{current}` reported `{outcome}`, but its worktree is gone — read as `--block`"
            ));
            Outcome::Block
        }
        _ => outcome,
    };

    let dependents = crate::dispatch::queue_dependents(repo, pipelines, &task)?;
    // `route` is where a `--stage` the task cannot take, and a report from
    // `blocked` with nowhere to go, are refused. Its refusal is the lane's to
    // read like any other, so it is written down here, under the flag the
    // lane typed.
    let routed = route(
        &mut task,
        pipeline,
        &current,
        outcome,
        args.stage.as_deref(),
        dependents,
    )
    .inspect_err(|err| {
        refused(
            match args.stage {
                Some(_) => "spoolway report --stage",
                None => "spoolway report",
            },
            &format!("{err:#}"),
        );
    })?;
    let mut destination = routed.destination;
    let gated = routed.gated;
    let pause_note = routed.pause_note;
    let resumed = routed.resumed;
    let paused_from_blocked = routed.paused_from_blocked;
    let lap_limited = routed.lap_limited;
    let gated_at = routed.gated_at;
    let loop_spent = routed.loop_spent;

    // A held report is read by a person who opens this pane cold, so it must
    // carry an account for them: the contract asks for one (see
    // `compose::report_contract`), and a lane that skips it is refused here.
    // Refused now, after `route` has only touched `task` in memory and before
    // the worktree is committed or the task saved, so nothing of a refused
    // report is recorded: no commit, no Status Log line, no moved stage.
    // `gated_at` names the step whose gate holds an unblocker's pass. A
    // `UsageRefusal`, since the lane corrects it by reporting again, so it
    // reads under `error:` with its lines broken as given.
    if gated && handoffs.is_empty() {
        refused(
            "spoolway report",
            "a report held for a person carried no `--handoff`",
        );
        return Err(UsageRefusal(format!(
            "this {outcome} is held at `{}`'s gate for a person, and carries no\n\
             handoff for them. report again with at least one --handoff: what this step\n\
             did, in plain words, then how to verify it. nothing was recorded.",
            gated_at.as_deref().unwrap_or(&current),
        ))
        .into());
    }

    // Committing is deterministic, so it is not left to a model. Every lane
    // goes through this command — that is the pipeline's central contract,
    // not a convention — which makes it the one place that covers a change
    // however it was made: an edit, a `sed -i`, a formatter, a generated
    // file. A hook on the editing tools would miss everything Bash does,
    // and a hook at end of turn would have to be written once per agent
    // kind.
    let commit_note = commit_lane_work(repo, &id, &current);
    if let Some(note) = commit_note.as_ref().and_then(AutoCommit::note) {
        task.log_status(note);
    }

    // Reaching the reserved `done` stage tears the worktree down on arrival
    // (see `dispatch::route_reserved_stage`). It must not run while the tree
    // holds work `auto_commit` above could not record: that terminal "cannot
    // delete work that was never recorded" (review finding 4), and a git
    // failure leaves exactly that. Held at `blocked` instead, so a person
    // sees the worktree before it is gone, or on `paused` when an unblocker
    // already passed without recording it ([`cleanup_hold_repeated`]).
    //
    // Only `Unrecorded` — not residue a lane deliberately left, which is named
    // in the status log and backed up nowhere. Cleanup knowingly discards that
    // residue rather than committing files the lane excluded or stranding the
    // task. `dispatch::Dispatcher::clean_up` makes
    // the same check for the road every shipped pipeline actually takes to
    // `done`, from a command step rather than from this report; this covers a
    // pipeline whose agent step routes `on_pass: done` directly.
    let routes_to_cleanup = destination == crate::pipeline::DONE;
    let held_dirty =
        routes_to_cleanup && commit_note.as_ref().is_some_and(AutoCommit::is_unrecorded);
    if held_dirty {
        // The unblocker was sent for this once already and the work is still
        // unrecordable: parked for a person, not held for another unblocker.
        let repeated = cleanup_hold_repeated(&mut task, Some(pipeline), UNRECORDED_HOLD_REASON);
        let held_at = if repeated {
            crate::pipeline::PAUSED
        } else {
            crate::pipeline::BLOCKED
        };
        if repeated {
            // The checkout the failed commit ran in, which is the one holding
            // the work: `commit_lane_work` takes it from the same variable.
            let worktree = crate::platform::env_var("SPOOLWAY_WORKTREE")
                .map(std::path::PathBuf::from)
                .unwrap_or_default();
            let advice = unrecorded_hold_advice(&task, &worktree);
            task.log_status(&format!(
                "{id}: parked at `{held_at}` — {UNRECORDED_HOLD_REASON}\n  {advice}"
            ));
        } else {
            task.log_status(&format!(
                "`{current}` reported `{outcome}`, but the worktree holds work that could \
                 not be committed — holding at `{held_at}` rather than letting \
                 `{destination}` tear it down",
            ));
        }
        destination = held_at.to_string();
        set_blocked_from(&mut task, &current);
        // An unblocker's own pass leaves `current` as `blocked`, which the
        // line above refuses to record. Any other step's report has a record
        // of its own to keep, and a leftover `unblocked_from` describes
        // nothing it did.
        let stopped = task.front.unblocked_from.take();
        if current == crate::pipeline::BLOCKED && stopped.is_some() {
            task.front.blocked_from = stopped;
        }
        task.front.cleanup_hold = true;
        if repeated {
            park_repeated_hold(&mut task, &current);
        }
    }

    // Left for the dispatcher to bank into this lane's ledger line. Recorded
    // with the step it belongs to, so that a later lane which dies without
    // reporting is banked as having no outcome rather than inheriting this one.
    let now = jiff::Timestamp::now();
    task.front.last_report = Some(crate::task::LastReport {
        step: current.clone(),
        outcome: outcome.as_str().to_string(),
        at: now.as_second(),
        at_ms: now.as_millisecond(),
        blocked: destination == crate::pipeline::BLOCKED,
    });

    // The lap bound's park is the one arrival whose note is not an arrival
    // line: it is an entry of its own, two lines long, and `set_stage` would
    // prefix it with the arrow and flatten the second line into the first.
    // The arrival is written bare, with neither the note nor the lane's `-m`
    // on it, and the note follows it as drawn. The `-m` still lands once,
    // credited to `current`, below.
    let arrival = crate::dispatch::with_walk_note(
        pause_note
            .as_deref()
            .or(args.message.as_deref())
            .filter(|_| !lap_limited),
        routed.walked_past,
    );
    task.set_stage(&destination, arrival.as_deref());
    if lap_limited && let Some(note) = pause_note.as_deref() {
        task.log_status(note);
    }
    // The line `set_stage` just wrote is spoolway's own arrival note, credited
    // to no step, the same as every other arrival. A gate is the one road
    // where that note replaces the lane's own `-m` rather than carrying it —
    // and the lane's account of its own pass is real work, so it is not
    // thrown away: it lands as a second line here, credited to `current`,
    // the step it reported from.
    if pause_note.is_some()
        && let Some(message) = args.message.as_deref()
        && !message.trim().is_empty()
    {
        task.log_status(&format!(
            "`{current}`: {}",
            message.trim().replace('\n', " ")
        ));
    }
    task.save()?;
    // Written once the move is on disk, like the note below: a refused or
    // failed report moves nothing, so it has spent no budget to log.
    for problem in &loop_spent {
        crate::problem_log::append(repo, problem);
    }
    // The lane's own `--block` in an unattended run with nobody on `blocked`
    // is sent back the same way the dispatcher sends a stopped lane back, and
    // is logged under the same kind. Written after the save for the same
    // reason: a report that failed to save has sent nothing back.
    if let Some(target) = &resumed {
        crate::problem_log::append(
            repo,
            &crate::dispatch::sent_back(
                &id,
                &current,
                target,
                &format!("`{current}` reported `{outcome}`"),
            ),
        );
    }

    // Printed only now the task file is on disk: a note about a commit that
    // was made, next to a save that then failed, would be a lie in the log
    // (review finding 40).
    if let Some(note) = commit_note.as_ref().and_then(AutoCommit::note) {
        println!("{note}");
    }

    match &resumed {
        // Named for what it is, rather than printed as an ordinary transition.
        // `implement --block--> implement` in a log reads as a step that routed
        // to itself, which is not a thing a pipeline can even declare — what
        // happened is that the run had nobody to stop for.
        Some(target) => println!(
            "{id}: {current} --{outcome}--> resumed at {target} (unattended: \
             nobody to block for)"
        ),
        // Said in full, because the lane that reported is about to read this
        // and has no other way of knowing why the task did not move on. It is
        // not a refusal of the report and there is nothing to do about it —
        // true of a caught fail or block exactly as it is of a caught pass,
        // since `gate_at` holds this step's whole outcome, not only a pass.
        //
        // `current` alone does not say which step's gate this is when the
        // hold came from an unblocker's pass — `current` is `blocked` there,
        // not the step the person actually has to answer for — so
        // `gated_at` names it.
        //
        // The lane's own handoffs follow, indented, and nothing after them:
        // they are the account the person opening this pane reads, so they
        // come last, where the pane leaves off. The board already offers
        // resuming, opening and parking on this task's row, so a hold prints
        // no `stop_choices`.
        None if gated => println!(
            "{}",
            held_pane_lines(&id, &current, outcome, gated_at.as_deref(), &handoffs)
        ),
        // `blocked` had nowhere else to send this — see `paused_from_blocked`
        // above — so the lane that reported it, and anyone reading the log
        // afterwards, needs telling why the destination is `paused` rather
        // than another lap of `blocked`.
        None if paused_from_blocked => println!(
            "{id}: {current} --{outcome}--> {} - nothing here could clear it{}",
            crate::pipeline::PAUSED,
            stop_choices(&id, &crate::mux::lane_name(&current, &task))
        ),
        // The unblocker passed and the lap bound parked the task anyway —
        // see `UNBLOCK_LAP_LIMIT`. The lane that reported reads this next
        // and has no other way of knowing why a pass did not move the task
        // on, so the arrival note that says why is printed in full.
        None if lap_limited => println!(
            "{id}: {current} --{outcome}--> {} - {}{}",
            crate::pipeline::PAUSED,
            pause_note
                .as_deref()
                .unwrap_or_default()
                .replace(PARK_NOTE_BREAK, " "),
            stop_choices(&id, &crate::mux::lane_name(&current, &task))
        ),
        // The routed destination was a cleanup terminal, and the worktree
        // still has uncommitted work in it — see `held_dirty` above.
        None if held_dirty => println!(
            "{id}: {current} --{outcome}--> {} — the worktree still has uncommitted work; \
             a person should look before it is cleaned up",
            crate::pipeline::BLOCKED
        ),
        None => println!("{id}: {current} --{outcome}--> {destination}"),
    }
    Ok(())
}

/// What [`route`] decided, for [`report`] to act on once it is back with a
/// `Repo` and a clock to finish the turn with.
pub struct Routed {
    /// The step the task now sits on.
    pub destination: String,
    /// Whether a gate — the step's own `gate:` or the task's own
    /// `gate_at` — is what parked this at `paused` rather than the ordinary
    /// graph. See [`gate_hold`].
    pub gated: bool,
    /// The status-log wording a gate wants for the arrival line, in place of
    /// the lane's own `-m` message there, if one caught this report — the
    /// lane's own message still lands as a second line; see [`report`].
    pub pause_note: Option<String>,
    /// The step this run resumed itself onto, when nobody was staffing
    /// `blocked` to park in front of. `None` on every other road out.
    pub resumed: Option<String>,
    /// Whether `current` was `blocked` itself and the outcome was anything
    /// but a pass — the one case with no second destination, parked on
    /// `paused` instead. [`report`]'s own final message tells this apart
    /// from an ordinary park.
    pub paused_from_blocked: bool,
    /// Whether an unblocker's pass was parked on `paused` by the unattended
    /// lap bound ([`UNBLOCK_LAP_LIMIT`]) instead of sent back onto the
    /// command step. [`report`]'s final message tells the lane why, since a
    /// pass is not otherwise refused.
    pub lap_limited: bool,
    /// The step whose own gate held an unblocker's `--pass`, when that is
    /// what `gated` above means — `None` for every other kind of gate, an
    /// ordinary step's own pass among them, where the pane a person reads is
    /// already that step's own and needs no further naming. [`report`]'s
    /// final message adds the clause this names; nothing else reads it.
    pub gated_at: Option<String>,
    /// The Status Log wording for the hidden steps this move followed
    /// `on_pass` past on its way to `destination`, if it passed any — see
    /// [`crate::dispatch::land_past_hidden`]. [`report`] puts it on the
    /// arrival line, after any message the move carries.
    pub walked_past: Option<String>,
    /// A `route.loop-spent` line for each spent `loop:` this move was cut
    /// short by, for [`report`] to write. [`route`] has no `Repo` to write
    /// them with.
    pub loop_spent: Vec<crate::problem_log::Problem>,
}

/// How many times an unattended unblocker's `--pass` may send the task back
/// towards a command step before the next such pass parks it on `paused` for a
/// person. Three laps is enough for an unblocker to fix a flaky or fixable
/// failure, and it cuts off a command that no pass can repair at the cost of
/// four unblocker turns in all rather than one per lap for ever.
pub const UNBLOCK_LAP_LIMIT: u32 = 3;

/// Where the lap-limit park's note breaks into the sentence and the way to
/// resume, indented under it in the Status Log. The lane's printed line joins
/// the two with a space, so both writers read this one constant.
const PARK_NOTE_BREAK: &str = "\n    ";

/// The routing decision, lifted out of [`report`] so a test can walk every
/// outcome at every step through the same function `spoolway report` itself
/// calls — no `Repo`, no filesystem, no clock, so the walk that proves it
/// bounded can run entirely in `cargo test`.
///
/// `task` is mutated in place: routing is not only a lookup, it is also
/// where leaving `blocked` starts every loop count again
/// ([`Task::reset_loop_counts`]), where
/// a spent loop logs why it gave up (`apply_loop_budget`), and where a gate
/// stamps `paused_at`/`paused_by`. All of that belongs to the routing
/// decision and moves with it — only the parts of [`report`] that need a
/// real repository (committing the worktree, saving the file, firing the
/// tracking hook) stay behind.
///
/// `dependents` is how many open tasks above this one in its group hold a
/// `last:` step back ([`crate::dispatch::same_group_dependents`]). Routing has
/// no repository to count them in, so the caller does. The destination is
/// followed past every step this task does not run, before the `loop:` check,
/// so it is the step the task lands on that spends the arrival.
pub fn route(
    task: &mut Task,
    pipeline: &Pipeline,
    current: &str,
    outcome: Outcome,
    stage: Option<&str>,
    dependents: usize,
) -> Result<Routed> {
    // `queued`, `paused` and `hook_failed` are held states no lane works
    // at, so a report filed from one has no step to settle. Said outright:
    // the step lookup below would answer that "`queued` is not a step", which
    // reads as a typo in a name the reporter never typed.
    if current == crate::pipeline::QUEUED
        || current == crate::pipeline::PAUSED
        || current == crate::pipeline::HOOK_FAILED
    {
        let instead = match current {
            crate::pipeline::QUEUED => {
                "it starts on its own when the dispatcher reaches it".to_string()
            }
            crate::pipeline::HOOK_FAILED => format!(
                "to run its hook again, run `spoolway resume {}` or press `r` on the board",
                task.id()
            ),
            _ => format!(
                "to release it, run `spoolway resume {}` or press `r` on the board",
                task.id()
            ),
        };
        bail!(
            "task `{}` is {current}, which no lane works at, so there is no step to report \
             on — {instead}",
            task.id()
        );
    }
    let step = pipeline.require_step(current).with_context(|| {
        format!(
            "task `{}` is on a step that this pipeline does not define",
            task.id()
        )
    })?;

    // `blocked` itself is never reported on by the ordinary graph below: a
    // pass is special-cased, and everything else — `--fail`, `--block`, and
    // the new `--pause` — is "not a pass" here, and used to have nowhere else
    // to go but back onto `blocked`, unbounded. There is nobody left to hand a
    // repeat of that to but a person, so it borrows `gate:`'s own shape: see
    // the branch below.
    let paused_from_blocked = current == crate::pipeline::BLOCKED && outcome != Outcome::Pass;
    let mut gated_at = None;
    let mut walked_past = None;
    let mut to_bank: Vec<String> = Vec::new();
    let mut loop_spent = Vec::new();

    let mut destination = if current == crate::pipeline::BLOCKED && outcome == Outcome::Pass {
        // A pass from a lane that was already running when the pipeline lost
        // the step the task stopped at has no origin to stand in for, and
        // `resume_target` would answer with the entry: every step that already
        // passed would run again. The dispatcher leaves such a task alone
        // while that lane lives, and parks it before starting another, so the
        // lane's own report is what meets this refusal.
        if let Some(missing) = stranded_step(task, pipeline) {
            bail!(
                "task `{}` stopped at `{missing}`, which pipeline `{}` no longer defines, so a \
                 pass has no step to carry it to. report `--block` instead, and a person sends it \
                 on with `spoolway resume {0} --stage <step>`.",
                task.id(),
                pipeline.name
            );
        }
        // Where this task actually stopped, read once before anything below
        // mutates the fields that answer it — the step whose work this pass
        // stands in for, and so the step whose gate answers for it, never
        // `blocked`'s own. Both the `--stage` refusal and the gate hold
        // below need it.
        let origin = resume_target(task, pipeline);

        // `blocked` declares no `on_pass` of its own — where its pass goes is
        // read from the task's own record of where it stopped, by
        // `cleared_block_target`. For an agent step, that is one step *past*
        // there rather than back onto it: the unblocker did that step's work,
        // so arriving back on it would pay for the work twice — a `--pass`
        // from `blocked` is taken at its word, unconditionally, which is what
        // the `true` below means. A command step has no such trade — see
        // `cleared_block_target`'s own doc for why it is always handed back
        // to itself.
        //
        // Either way this goes through the same `resume_at` that
        // `spoolway resume` performs by hand, and both start every `loop:`
        // count again before anything is checked (`resume_at` itself refunds
        // nothing; leaving `blocked` is what does). What the two share is the
        // mark: the lane that originally hit the
        // block — which had often already read the tree and done most of the
        // work — is continued rather than replaced by a cold one.
        //
        // `stage` overrides `cleared_block_target`'s own answer when the
        // unblocker names one — bounded by `steps_run`, the steps this task
        // has actually run a lane at, so a `--stage` can send it back onto
        // ground already covered but never somewhere it was never staffed.
        // The one exception is `origin`, the step the task is blocked at.
        // And never past a gate: `gate_between` follows the route from
        // `origin` (each step's `on_pass`), not the order the file lists
        // steps in. Only a step off that route, such as an `on_fail` branch,
        // is placed by file order instead. The gate step itself may still be
        // named (it runs again and its own gate holds its own pass), and so
        // may a step that is itself gated, which is never refused for being
        // past its own gate. Checked first, ahead of `steps_run`'s own bound
        // below: a `--stage` naming a step this task has genuinely never run
        // is still a step past an unanswered gate, and the gate is the more
        // useful refusal to give — it says what is actually in the way, where
        // "has never been at" would read as a typo rather than a wall.
        let target = match stage {
            Some(named) => {
                let run = steps_run(task, pipeline);
                if let Some(gate_step) = gate_between(pipeline, &origin, named) {
                    // Only the steps at or before the gate itself — a step
                    // past it is exactly what this refusal exists to keep
                    // `--stage` from naming, so listing it back as an
                    // alternative would contradict the refusal in the same
                    // breath.
                    let allowed: Vec<&String> = run
                        .iter()
                        .filter(|s| !is_past_gate(pipeline, &origin, &gate_step, s))
                        .collect();
                    // `origin` is what this task's pass stands in for;
                    // `gate_step` is whose gate answers for it — the same
                    // step whenever `origin` is itself gated, which is the
                    // common case, but not always: an ungated `origin` can
                    // still have a gate further on, between it and `named`.
                    let subject = if origin == gate_step {
                        format!("task `{}` stopped at `{origin}`, which is gated", task.id())
                    } else {
                        format!(
                            "task `{}` stopped at `{origin}`, and `{gate_step}` after it is \
                             gated",
                            task.id()
                        )
                    };
                    // Nothing to list when the task has run no step at or before
                    // the gate: ending on "before it: " with nothing after it
                    // reads as a message cut off.
                    let options = match allowed.is_empty() {
                        true => format!(
                            "this task has not run `{gate_step}` or any step before it, so \
                             there is none to name — report a plain `--pass` without \
                             `--stage` instead"
                        ),
                        false => format!(
                            "name `{gate_step}` or a step before it: {}",
                            allowed
                                .iter()
                                .map(|s| format!("`{s}`"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    };
                    bail!(
                        "{subject} - a pass from `{blocked}` may not name a step past it. \
                         {options}",
                        blocked = crate::pipeline::BLOCKED,
                    );
                }
                // `origin` is exempt from the `steps_run` bound: a step whose
                // launch failed every attempt blocks the task without ever
                // having run, and the unblocker's brief names exactly that
                // step to rerun. Refusing it sent the unblocker to a plain
                // `--pass`, which skips the step instead.
                if named != origin && !run.iter().any(|s| s == named) {
                    bail!(
                        "task `{}` has never been at `{named}` - a pass from `{blocked}` may \
                         name a step this task has already run: {}",
                        task.id(),
                        run.iter()
                            .map(|s| format!("`{s}`"))
                            .collect::<Vec<_>>()
                            .join(", "),
                        blocked = crate::pipeline::BLOCKED,
                    );
                }
                named.to_string()
            }
            // Cleanup held the task at `done`, after every step had passed,
            // so a pass goes back there to run cleanup again: not onto
            // `origin`'s gate, and not onto `origin` itself when it is a
            // command.
            None if task.front.cleanup_hold => crate::pipeline::DONE.to_string(),
            // No `--stage` named: the unblocker's pass is taken at its word
            // for `origin` itself, so `origin`'s own gate is what answers for
            // it — not the step `cleared_block_target` would carry it to,
            // which has done no work yet for any gate to hold. Read before
            // `cleared_block_target` runs: that call reads `blocked_from` too,
            // through the same `resume_target`, and nothing between here and
            // there changes what it would answer.
            //
            // Only an agent step is held this way. A command step has no work
            // for the unblocker to stand in for, so `cleared_block_target`
            // hands it back to itself; holding it here would let `resume` read
            // the pause as a caught pass and send a command that never exited
            // 0 down its `on_pass`.
            None if pipeline.step(&origin).is_some_and(|step| {
                step.gates_pass() && step.kind() == crate::pipeline::StepKind::Agent
            }) =>
            {
                task.front.paused_at = Some(origin.clone());
                task.front.paused_by = Some(Gate::Step.as_str().to_string());
                task.front.blocked_from = None;
                gated_at = Some(origin.clone());
                crate::pipeline::PAUSED.to_string()
            }
            None => cleared_block_target(task, pipeline, true),
        };
        // The unblocker's destination is a move like any other, so it lands
        // past the steps this task does not run.
        let landing = crate::dispatch::land_past_hidden(pipeline, task, target, dependents);
        // An unblocker that keeps passing a command that keeps failing has
        // no end of its own: leaving `blocked` wipes every `loop:` count just
        // below, so none of them can trip on this cycle. Spoolway bounds it
        // here instead, on a counter of its own (`Task::unblock_laps`): each
        // unattended pass that sends the task back towards a failing command
        // step is a lap, wherever the pass lands, and the pass after
        // `UNBLOCK_LAP_LIMIT` of them parks the task on `paused` instead. The
        // unblocker lane that makes that last pass has already run; the bound
        // spares the lane after it.
        //
        // The count watches the command that failed, not the unblocker's
        // route, so a `--stage` is a lap like a plain `--pass` whenever the
        // road from the step it lands on leads back to that command. The
        // count has to sit on that command and not on a step the unblocker
        // names, because the dispatcher ends a command's count when that
        // command passes: a count left on `prep` is gone the moment `prep`
        // passes on the way back to the `build` that keeps failing. The
        // command is, in order:
        //
        // - a command still failing: a `run:` step other than `origin` with
        //   a failure hop in `rounds` and no pass hop, whose road the landing
        //   reaches; the first in file order is taken. `origin` may be a
        //   command or an agent step. A loop that ends on `origin`, such as
        //   a `clean` between two runs of `build`, stops the task on `clean`
        //   although `build` is the one failing, and an agent step ahead of
        //   `build` can be the one whose arrival at `build` is refused.
        //   `rounds` keeps only the hops since the task last left `blocked`.
        //   On the first block it holds the whole history, so a command that
        //   both passed and failed in it is skipped, and the count can fall
        //   through to the branches below for one lap;
        // - `origin`, when it is a command and the landing's road reaches it
        //   again;
        // - the command a gate failed back from, when `origin` is the agent
        //   step that gate's `on_fail` names, `rounds` holds that hop, and
        //   the landing's road reaches the gate. A plain pass from that agent
        //   step is carried past it onto the gate, so the gate is what
        //   `cleared_block_target` answers;
        // - the landing, when it is a command.
        //
        // Any other pass is not the cycle and ends every count: an agent step
        // that blocked on its own, or a `--stage` to a step whose road never
        // returns to the command, so the entry would otherwise outlive its
        // cycle. The count also ends when the command passes (the dispatcher
        // clears that command's entry) and when a person resumes.
        let is_command = |id: &str| {
            pipeline
                .step(id)
                .is_some_and(|step| step.kind() == crate::pipeline::StepKind::Command)
        };
        // A command that has failed since the task last left `blocked` and has
        // not passed since: `rounds` holds its failure hop and no pass hop.
        // The road from there back to `origin` can run through any number of
        // other commands that pass, so this is not limited to a command whose
        // `on_fail` names `origin`.
        let still_failing = |command: &crate::pipeline::Step| {
            let hop = |to: &Option<String>| {
                to.as_deref().is_some_and(|to| {
                    task.front
                        .rounds
                        .contains_key(&crate::task::route_key(&command.id, to))
                })
            };
            command.kind() == crate::pipeline::StepKind::Command
                && command.id != origin
                && hop(&command.on_fail)
                && !hop(&command.on_pass)
        };
        let failed_back_to_origin = || {
            pipeline
                .steps
                .iter()
                .filter(|step| still_failing(step))
                .map(|step| step.id.clone())
                .find(|command| road_reaches(pipeline, &landing.destination, command))
        };
        let counted = failed_back_to_origin()
            .or_else(|| {
                Some(origin.clone())
                    .filter(|origin| is_command(origin))
                    .filter(|origin| road_reaches(pipeline, &landing.destination, origin))
            })
            .or_else(|| {
                Some(cleared_block_target(task, pipeline, true))
                    .filter(|gate| {
                        is_command(gate)
                            && pipeline.step(gate).is_some_and(|step| {
                                step.on_fail.as_deref() == Some(origin.as_str())
                            })
                            && task
                                .front
                                .rounds
                                .contains_key(&crate::task::route_key(gate, &origin))
                    })
                    .filter(|gate| road_reaches(pipeline, &landing.destination, gate))
            })
            .or_else(|| Some(landing.destination.clone()).filter(|step| is_command(step)));
        if let Some(counted) = counted {
            let laps = task.front.unblock_laps.get(&counted).copied().unwrap_or(0);
            if laps >= UNBLOCK_LAP_LIMIT {
                // Parked the way a pause raised from `blocked` is, and for the
                // same reason: `blocked_from` stays, so the person's resume
                // reaches `origin` through `cleared_block_target`. Leaving
                // `blocked` still starts the `loop:` counts again.
                task.reset_loop_counts();
                task.front.unblock_laps.clear();
                task.front.paused_at = Some(origin.clone());
                return Ok(Routed {
                    destination: crate::pipeline::PAUSED.to_string(),
                    gated: false,
                    pause_note: Some(format!(
                        "`{step}` still fails after {laps} unblocker laps — parked on \
                         `paused`.{PARK_NOTE_BREAK}Make `{step}` pass, then: spoolway \
                         resume {id}",
                        step = counted,
                        id = task.id()
                    )),
                    resumed: None,
                    paused_from_blocked: false,
                    lap_limited: true,
                    gated_at: None,
                    walked_past: None,
                    loop_spent: Vec::new(),
                });
            }
            task.front.unblock_laps.insert(counted, laps + 1);
        } else {
            task.front.unblock_laps.clear();
        }
        walked_past = landing.note();
        let target = landing.destination;
        // Leaving `blocked` starts every `loop:` count again. A spent limit is
        // what sent the task here, and the unblocker's pass is its answer, so
        // the round it opens must start with its rounds to spend: otherwise
        // the first fail in it would meet the counts that got the task
        // stopped, and go straight back to `blocked`. A `loop:` never parks a
        // task from here, so the unblocker's judgement decides — with one
        // exception, above: an unattended run parks a task whose unblocker
        // keeps sending it back onto a command step that keeps failing.
        task.reset_loop_counts();
        // `gate_at: blocked` is about to hold this pass, and the resume that
        // lets it go finds the step the task stopped at through
        // `blocked_from`. Clearing it here would leave that resume nothing to
        // read, so it would fall back to the pipeline's entry and take the
        // entry's `on_pass` whatever step the task actually stopped at.
        let held_here = task.front.gate_at.as_deref() == Some(crate::pipeline::BLOCKED);
        // The hold's resume cannot work the target out again: a `--stage` is
        // written nowhere else. Set on every pass from `blocked` that the lap
        // bound does not park, so a value left by an earlier hold never
        // reaches a later one's resume.
        task.front.held_pass_to = (gated_at.is_none() && held_here).then(|| target.clone());
        if gated_at.is_none() && !held_here {
            resume_at(task, &target);
        }
        // A pass that goes to `done` is cleaned up, and work that cannot be
        // committed holds it on `blocked` again — here in `report`, or in
        // cleanup itself. By then `blocked_from` is gone, and the fallback
        // would tell the next unblocker the task stopped at the pipeline's
        // entry, so the step is kept for that hold to put back. Written
        // after `resume_at`, which does not clear it.
        task.front.unblocked_from =
            (gated_at.is_none() && target == crate::pipeline::DONE).then(|| origin.clone());
        target
    } else if paused_from_blocked {
        // No second destination once the lane on `blocked` cannot clear the
        // task itself. `blocked` declares no `on_fail`, and `Outcome::Block`
        // (and now `Outcome::Pause`) always resolve to `blocked` by
        // definition — which is the loop this whole task exists to close, and
        // an unbounded one: the archive holds a run where four tasks looped
        // there twelve, seven, six and two times.
        //
        // So this parks on `paused` instead, exactly as a gated pass does,
        // and — unlike an ordinary block, which calls `set_blocked_from`
        // below — leaves `blocked_from` untouched rather than clearing it.
        // `spoolway resume` needs it later to know which step to hand the
        // task back to — through the same `cleared_block_target` above, but
        // with `takes_over: false`, since nothing here claimed that step's
        // work was done; clearing `blocked_from` here would leave that
        // resume nothing to read and no better fallback than the pipeline's
        // entry.
        //
        // Parking is still leaving `blocked`, so every `loop:` count starts
        // again here too: the person's resume from `paused` must not walk the
        // task straight back into the limit that sent it to `blocked`. The
        // unblocker laps end for the same reason: this unblocker gave up, so
        // the person's resume starts a new run of them.
        task.reset_loop_counts();
        task.front.unblock_laps.clear();
        // A step the pipeline dropped is named as it stands, so the parked
        // task reads as stranded and its resume asks for a `--stage`, rather
        // than `resume_target` quietly answering with the entry.
        let origin = task
            .front
            .blocked_from
            .clone()
            .or_else(|| stranded_step(task, pipeline))
            .unwrap_or_else(|| resume_target(task, pipeline));
        task.front.paused_at = Some(origin);
        crate::pipeline::PAUSED.to_string()
    } else {
        let landing = crate::dispatch::land_past_hidden(
            pipeline,
            task,
            step.destination(outcome)
                .unwrap_or(crate::pipeline::BLOCKED)
                .to_string(),
            dependents,
        );
        to_bank = walked_past_budgets(pipeline, &landing);
        walked_past = landing.note();
        landing.destination
    };

    // A pass is never turned aside for a `loop:`, so only a fail asks. The
    // steps it walked past are counted after the answer, as the dispatcher
    // does, so one rule holds on both roads.
    if outcome != crate::pipeline::Outcome::Pass {
        destination = apply_loop_budget(
            pipeline,
            task,
            current,
            destination,
            Move::Fail { walked: &to_bank },
            &mut loop_spent,
        );
    }
    bank_walked_past(task, &to_bank);

    // Record the step it stopped on, exactly as the dispatcher's own escalation
    // does, whatever put it there — an explicit `--block`, an `on_fail` that
    // routes to `blocked`, or the spent budget above. Both roads out of here
    // read it: `spoolway resume` resumes from it, and so does the unattended
    // resume below. Without it a task restarts at the pipeline's entry, and one
    // that blocked at `pr` already has a branch pushed and a pull request open,
    // so re-running the steps that did that opens a second one.
    if destination == crate::pipeline::BLOCKED {
        set_blocked_from(task, current);
    }

    // A gated step's pass is not spoolway's to act on. The work is done and it
    // went well; whether the task goes past this step is the person's, which is
    // the whole of what `gate:` says — so the task lands on `paused` and waits
    // for `spoolway resume`.
    //
    // Held here rather than asked of the lane. The lane is told that a person
    // will read its pane — see `dispatch::policy` and `dispatch::situating` —
    // but told nothing it could act on to change this decision: it cannot
    // approve its own work, so the only thing knowing changes is what it
    // leaves running and what it writes for that person, not where the pass
    // parks. The old arrangement asked it to stop and print a question
    // instead, and that request was the entire enforcement — three plan runs
    // against a small local model, three gates, and not one of them held. A
    // mechanism that needs no cooperation cannot be argued with.
    //
    // `gate: on_pass` holds a pass and `gate: on_fail` a fail, so which of the
    // two this branch catches is `gate_hold`'s to say. Without `on_fail` or
    // `always`, a `--fail` goes round the loop the pipeline drew, which is not
    // the thing a pass gate is protecting, and a `--block` already stops in
    // front of a person with the reason attached —
    // turning that into an approval would throw the blocker away and offer to
    // let unfinished work past instead. A task's own `gate_at` — the `if
    // scheduled` branch below — answers a different question and holds
    // whatever this step reports: a person reaching for it mid-turn wants to
    // see what actually came back, not only a pass.
    //
    // Holds in an unattended run too. `unattended` skips the checks that only
    // exist to catch a *lane* going wrong without a person to escalate to —
    // the launch ceiling becomes a backoff, and a `blocked` with nobody
    // staffing it resumes the lane instead of parking. A gate is not one of
    // those: it is a person's decision by design, and a run with nobody in it
    // is not a reason to make that decision unattended — it is a reason to
    // wait longer for the person who will.
    // Two ways a step earns this, not one: the pipeline's own `gate:`,
    // which holds every task that reaches the step and only ever catches the
    // outcome it names, and a task's own `gate_at`, set by whoever wrote its task to
    // hold this one task without giving it a pipeline of its own — and which
    // catches this step's outcome whatever it was, `destination` already
    // carrying whatever `apply_loop_budget` and the `blocked` check above made
    // of it. `spoolway resume` is what tells a caught pass from a caught fail
    // or block apart again, from `last_report` and `blocked_from` — see
    // `resume_road`.
    let mut hold = gate_hold(task, step, outcome, &destination);
    // The stopped step's own gate already holds this pass in front of a
    // person, at that step, so a `gate_at: blocked` has what it asked for.
    // Holding it again at `blocked` would overwrite `paused_at` and lose the
    // step whose `on_pass` the resume must take. The schedule is spent, as
    // any that fires is.
    if gated_at.is_some() && hold == Some(Gate::Schedule) {
        hold = None;
        task.front.gate_at = None;
    }
    let gated = hold.is_some() || gated_at.is_some();
    // What the status log's arrival line says, in place of the lane's own
    // `-m` message — the Mockup draws this note on the arrival, not the
    // lane's own account of its pass, which `report` writes back in as a
    // second line credited to `current` once `set_stage` has banked this
    // one. What the lane leaves the person who answers the gate is its
    // `--handoff`, which `report` requires of a held report and prints under
    // the held line, credited to `current` in `## Handoff` the same as any
    // other step's, where a step after the gate still reads it.
    let mut pause_note = None;
    if let Some(kind) = hold {
        task.front.paused_at = Some(current.to_string());
        task.front.paused_by = Some(kind.as_str().to_string());
        destination = crate::pipeline::PAUSED.to_string();
        // Held where it is: the resume that lets it go lands past hidden
        // steps itself, so nothing was walked past here.
        walked_past = None;
        pause_note = Some(match kind {
            Gate::Schedule => "held by this task's own schedule".to_string(),
            Gate::Step => "held by this step's own gate".to_string(),
        });
        // Spent, not standing, whoever wrote it — the board's pause panel is
        // the example, but a `gate_at` typed by hand into the task fires and
        // clears exactly the same way. A step's own `gate:` is the one
        // that holds every task that ever reaches it. Left set, a later
        // route that brought this task back onto the same step — a loop, a
        // `--stage` reroute — would gate it a second time nobody asked for.
        if kind == Gate::Schedule {
            task.front.gate_at = None;
        }
    }
    // The origin-gate hold above already stamped `paused_at`/`paused_by`
    // itself, naming the step this pass stands in for rather than `blocked`
    // — `hold` never fires for it (`step` here is `blocked`'s own, and
    // `blocked` is never gated), so the note is written here instead, next
    // to the one `hold` would have written for an ordinary gate.
    if let Some(origin) = &gated_at {
        pause_note = Some(format!("held by `{origin}`'s gate"));
    }

    // And in an unattended run, that is as far towards `blocked` as it gets.
    // There is nobody to park in front of, so the task goes back to the step it
    // stopped on to have another go — the same lane, continued, with the
    // blocker it wrote sitting in its own `## Blocker` for it to read.
    //
    // *Why* it stopped is deliberately not consulted. An explicit `--block`, a
    // fail that fell through, a spent round limit: all three say this task is
    // not moving without help, and in a run with nobody in it the only help
    // there is is another go by the lane that knows what happened.
    //
    // A gated *pass* never reaches here: it is turned into `paused` above,
    // before `destination` can equal `blocked`, and unattended does not
    // change that — see [`crate::config::UnattendedConfig`]. A `--block` from
    // a step whose only gate is `gate:` is a different report, though, and
    // does reach this resume like any other block; a `gate:` only holds the
    // outcome it names, not the work that stopped short of it. A task's own
    // `gate_at` is not that step: it holds a `--block` the same as a pass, so
    // one caught by a schedule never reaches this resume at all — see the
    // `if scheduled` branch above.
    // Skipped whenever the pipeline stages `blocked` and so staffs it — see
    // `Pipeline::blocked_is_staffed`. There, going to `blocked`
    // starts an ordinary lane on it rather than resuming this one.
    let mut resumed = None;
    if destination == crate::pipeline::BLOCKED && !pipeline.blocked_is_staffed() {
        let target = resume_target(task, pipeline);
        // The task never sits on `blocked` in this configuration, so nothing
        // resets the counts here and the budgets stay spent. A spent budget
        // never arrives here in the first place: `apply_loop_budget` skips a
        // limit whose exit is `blocked` in exactly this configuration, rather
        // than handing the task a wall it can only walk into again.
        resume_at(task, &target);
        let landing = crate::dispatch::land_past_hidden(pipeline, task, target, dependents);
        walked_past = landing.note();
        destination = landing.destination.clone();
        resumed = Some(landing.destination);
    }

    Ok(Routed {
        destination,
        gated,
        pause_note,
        resumed,
        paused_from_blocked,
        lap_limited: false,
        gated_at,
        walked_past,
        loop_spent,
    })
}

/// What kind of move is asking [`apply_loop_budget`]. A pass is not one: an
/// agent's `--pass`, a command's exit 0 and a walk-past always go through, so
/// they never ask. A `loop:` limit is the trigger that hands a *failing* round
/// to the unblocker, and a fixer that passes back into a review that has had
/// its rounds leaves nothing for the unblocker to fix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move<'a> {
    /// A fail: the lane's `--fail`, or a command's non-zero exit. It escalates
    /// when its destination has used its `loop:`, and also when its route
    /// leads back to a step already *over* its `loop:` (more arrivals than the
    /// limit, which only a pass can make). A route that cannot reach one is
    /// left alone, so a later, unrelated round is not parked for an earlier
    /// step's count.
    ///
    /// `walked` names the steps this move walks past that carry a `loop:`
    /// (see [`walked_past_budgets`]). Their arrival is counted once the move
    /// is written, which is after this is asked, so it is added to the count
    /// here. Without it a hidden step on the road back would be found one
    /// arrival short, and the round would get a lap more than the same round
    /// through a step that is not hidden.
    Fail { walked: &'a [String] },
    /// A lane that could not be started, or whose pane never came free. It
    /// answers only to the destination's own `loop:`: no round failed, so
    /// there is no escalation to carry forward.
    Start,
}

/// A fail that would spend a step's `loop:` past its limit escalates instead
/// of landing there, rather than a task landing on `destination`
/// unconditionally. Counting is what makes this a lookup rather than a
/// judgement call about whether progress is being made. Which moves it turns
/// aside is [`Move`]'s: a fail when it lands on, or leads back to, a step out
/// of rounds, and a failed start when it lands on one.
///
/// The budget belongs to the step arrived at, not the one sending the task
/// there: `loop: 2` on `fix` is read here as "`fix` may be arrived at twice
/// in all, and a fail that would make a third arrival is turned aside" — the
/// same count [`Task::rounds_at`] banks and the board draws as `↻`, passes
/// included. Bounding the sender's own route instead — which is what this
/// did — let a step reached from more than one place run once per sender
/// times its own limit, and let a hand `spoolway resume --stage` reach a
/// spent step by a route no counter was watching.
///
/// Every move that lands a task on a step and can be turned aside goes
/// through here, so no road round the limit is left. [`report`] asks it for a
/// lane's own fail, and the dispatcher asks it for the other two: a `run:`
/// step's non-zero exit (a mechanical gate failing back to the agent step
/// behind it is exactly that case), and a lane that could not be started or
/// whose pane never came free. A walk-past is counted at the step it lands on
/// and at each bounded step it skips ([`walked_past_budgets`]), and is never
/// turned aside.
///
/// What it counts is laps, not conversations: a step with `session: true` may
/// be re-prompted as often as its session survives, with an optional separate
/// bound — `session_reuse_ctx` on the agent profile.
///
/// The exit is `blocked`, almost always — a loop that will not converge is a
/// request for a person, and a pipeline no longer gets to say otherwise. A
/// report made from `blocked` itself never arrives with a spent count: every
/// road out of it resets them first (see [`Task::reset_loop_counts`]), so this
/// never has to park a task on `paused` for a counter's sake.
///
/// And an unattended run with nobody staffing `blocked` has nothing to park
/// the task in front of: the run answers that exit itself, sending the task
/// straight back to the step it stopped on, and the budget would then be
/// spent again on the very next transition, and every one after it, with
/// nobody to clear it — the same loop, one lane more expensive per lap. The
/// bound is skipped outright in that one configuration, so the task file does
/// not fill with arrivals bought by a wall the run can only walk into.
/// [`resume_at`] refunds nothing itself, but a task leaving `blocked` has its
/// counts reset before this is asked, so this is the whole of the carve-out.
///
/// When the budget turns the move aside, a `route.loop-spent` problem is added
/// to `spent` as well as the Status Log line. The caller writes it: routing
/// holds no `Repo`. A caller that only asks the question, such as the route
/// simulation, hands in a list it drops.
pub fn apply_loop_budget(
    pipeline: &Pipeline,
    task: &mut Task,
    current: &str,
    destination: String,
    kind: Move<'_>,
    spent: &mut Vec<crate::problem_log::Problem>,
) -> String {
    let Some(refusal) = loop_refusal(pipeline, task, &destination, kind) else {
        return destination;
    };
    let exit = &refusal.exit;
    let step = &refusal.step;
    let limit = match refusal.cause {
        Cause::Spent { limit, .. } | Cause::Over { limit } => limit,
    };
    let sentence = match (kind, refusal.cause) {
        // A fail names the step that failed and the limit it reached, which
        // the unblocker's brief repeats from `Frontmatter::loop_spent`.
        //
        // A step can fail back onto itself: its fixer is skipped or walked
        // past, so `land_past_hidden` follows the fixer's `on_pass` back round
        // to it. That is `Spent` when it used its limit and `Over` when it is
        // past it. Both are worded by the step's own arrivals.
        (Move::Fail { .. }, _) if current == step => format!(
            "`{current}` failed on its {} round — `{step}` has `loop: {limit}`; carrying on \
             to `{exit}`",
            ordinal(task.rounds_at(step))
        ),
        (Move::Fail { .. }, Cause::Spent { .. }) => format!(
            "`{current}` failed, and `{step}` has had its `loop: {limit}` rounds; carrying on \
             to `{exit}`"
        ),
        (Move::Fail { .. }, Cause::Over { .. }) => format!(
            "`{current}` failed, and its route leads back to `{step}`, which is past its \
             `loop: {limit}`; carrying on to `{exit}`"
        ),
        // No round failed: the lane never ran, so there is no failed step to
        // name and nothing for the brief to record.
        (Move::Start, Cause::Spent { count, .. }) => format!(
            "`{current}` may not send this to `{destination}` a {} time — `{destination}` \
             has `loop: {limit}`; carrying on to `{exit}`",
            ordinal(count + 1)
        ),
        (Move::Start, Cause::Over { .. }) => format!(
            "`{current}` may not send this to `{destination}` — its route leads back to \
             `{step}`, which is past its `loop: {limit}`; carrying on to `{exit}`"
        ),
    };
    if matches!(kind, Move::Fail { .. }) {
        task.front.loop_spent = Some(crate::task::LoopSpent {
            failed: current.to_string(),
            step: step.clone(),
            limit,
        });
    }
    task.log_status(&sentence);
    spent.push(loop_spent_problem(task.id(), &refusal.step, exit, sentence));
    refusal.exit
}

/// The `route.loop-spent` line for `step`, whose `loop:` is spent, sending
/// its task on to `exit`. The sentence is the Status Log's, which leads with
/// the step the move came from. `step=` names the step whose budget is spent,
/// so it is set as a field and not through [`Problem::step`], which would
/// take a leading mention of the wrong step off the sentence.
fn loop_spent_problem(
    task: &str,
    step: &str,
    exit: &str,
    sentence: String,
) -> crate::problem_log::Problem {
    crate::problem_log::Problem::new(crate::problem_log::Kind::RouteLoopSpent, sentence)
        .task(task)
        .field("step", step)
        .field("to", exit)
}

/// Where a move to `destination` really goes: its [`Step::loop_exit`] when
/// its `loop:` turns the move aside, `destination` itself otherwise. The same
/// answer [`apply_loop_budget`] acts on, with nothing written to the task, for
/// a reader — the board's NEXT column — that only names the step.
pub(crate) fn budgeted_destination(
    pipeline: &Pipeline,
    task: &Task,
    destination: String,
    kind: Move<'_>,
) -> String {
    match loop_refusal(pipeline, task, &destination, kind) {
        Some(refusal) => refusal.exit,
        None => destination,
    }
}

/// Why a move is turned aside.
enum Cause {
    /// The destination has used its `loop:`.
    Spent { limit: u32, count: u32 },
    /// A fail's route leads back to the step, which is past its `loop:`.
    Over { limit: u32 },
}

/// A move turned aside: the step whose budget did it, why, and where the task
/// goes instead.
struct Refusal {
    step: String,
    cause: Cause,
    exit: String,
}

/// Whether `kind`'s move to `destination` is turned aside, and why. `None`
/// when nothing in the way is out of rounds.
fn loop_refusal(
    pipeline: &Pipeline,
    task: &Task,
    destination: &str,
    kind: Move<'_>,
) -> Option<Refusal> {
    if let Some(dest_step) = pipeline.step(destination)
        && let Some((limit, count)) = spent_budget(pipeline, task, dest_step)
    {
        return Some(Refusal {
            step: destination.to_string(),
            cause: Cause::Spent { limit, count },
            exit: dest_step.loop_exit().to_string(),
        });
    }
    let Move::Fail { walked } = kind else {
        return None;
    };
    if !pipeline.blocked_is_staffed() {
        return None;
    }
    // Steps in pipeline order, so the one named is the same on every run.
    let reachable = pipeline.reachable_from(destination);
    pipeline
        .steps
        .iter()
        .filter(|step| reachable.contains(&step.id))
        .find_map(|step| {
            let limit = step.arrival_limit()?;
            let arrivals = task.rounds_at(&step.id) + u32::from(walked.contains(&step.id));
            (arrivals > limit).then(|| Refusal {
                step: step.id.clone(),
                cause: Cause::Over { limit },
                exit: step.loop_exit().to_string(),
            })
        })
}

/// The `loop:` limit and arrival count of `step` when its budget is spent,
/// or `None` when it has no budget or has room left. The one test
/// [`apply_loop_budget`] asks, for the destination of every move it can turn
/// aside.
fn spent_budget(pipeline: &Pipeline, task: &Task, step: &Step) -> Option<(u32, u32)> {
    let limit = step
        .arrival_limit()
        .filter(|_| pipeline.blocked_is_staffed())?;
    let count = task.rounds_at(&step.id);
    (count >= limit).then_some((limit, count))
}

/// The steps a move walked past that carry a `loop:` — the arrivals
/// [`bank_walked_past`] must count once the move is actually written.
///
/// [`apply_loop_budget`] only ever sees the step a move lands on. A cycle
/// whose one `loop:` sits on a step the task walks past (`skip:`, `first:`,
/// `last:`) would otherwise have no counter anywhere: the task never arrives
/// at the bounded step, so a fail could never find it over its limit. A pass
/// over such a step stands in for the arrival it never made. The walk itself
/// is never refused, for the reason a pass never is (see [`Move::Pass`]): the
/// next fail that can reach the step escalates instead.
///
/// This counts no arrival: that is [`bank_walked_past`]'s, because a
/// move onto an agent step is not written until its lane starts, and a start
/// that is refused leaves the old stage on disk to be routed again: an
/// arrival banked now would be counted once per attempt.
///
/// Steps without a `loop:` are left uncounted, so a walk-past still leaves
/// no arrival on a step that has no budget to spend.
pub(crate) fn walked_past_budgets(
    pipeline: &Pipeline,
    landing: &crate::dispatch::Landing,
) -> Vec<String> {
    if !pipeline.blocked_is_staffed() {
        return Vec::new();
    }
    landing
        .passed
        .iter()
        .filter(|(id, _)| {
            pipeline
                .step(id)
                .is_some_and(|step| step.arrival_limit().is_some())
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// Count one arrival on each of `ids`, in the map [`apply_loop_budget`]
/// reads. Called where the move's stage is written.
pub(crate) fn bank_walked_past(task: &mut Task, ids: &[String]) {
    for id in ids {
        *task.front.arrivals.entry(id.clone()).or_insert(0) += 1;
    }
}

/// [`walked_past_budgets`] and [`bank_walked_past`] in one, for the moves
/// that write their stage in the same call.
pub(crate) fn spend_walked_past(
    pipeline: &Pipeline,
    task: &mut Task,
    landing: &crate::dispatch::Landing,
) {
    bank_walked_past(task, &walked_past_budgets(pipeline, landing));
}

/// `3` → `3rd`, for the one sentence that counts the move a spent budget is
/// refusing. The teens are the carve-out every English ordinal has: 11, 12
/// and 13 take `th` however they end.
fn ordinal(n: u32) -> String {
    let suffix = match (n % 100, n % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// Record where a task stopped, guarded so a block reported *from* `blocked`
/// itself never overwrites the step it originally stopped on.
///
/// Two writers now agree on this: `spoolway report`'s ordinary route to
/// `blocked`, and the dispatcher's own `escalate`. A watchdog killing a
/// staffed `blocked` lane reports (or is escalated) with `current ==
/// blocked`, and without the guard that
/// overwrites `blocked_from` with `blocked` — the one place `resume_target`
/// would then never find its way back from.
pub fn set_blocked_from(task: &mut Task, current: &str) {
    if current != crate::pipeline::BLOCKED {
        task.front.blocked_from = Some(current.to_string());
    }
}

/// The reason both holds for work cleanup could not record give, so a hold
/// met at report time and one met by the dispatcher count as the same fault.
pub const UNRECORDED_HOLD_REASON: &str = "uncommitted work could not be recorded before cleanup";

/// Whether a cleanup hold for `reason` has met this task before, and note it
/// for the next meeting.
///
/// Three places hold a task on `blocked` because cleanup found something it
/// must not tear down over: the two in `teardown` and the one in `report`.
/// An unattended run sends the unblocker to the first. If that unblocker
/// passes without fixing the git state, cleanup meets the same fault, holds
/// again, and starts another unblocker, every lap, with no limit. The reason
/// line left under `## Blocker` is how the second meeting is told from the
/// first, as the dependency hold in `dispatch` does for its own reason. Only
/// a line below the last cleared mark counts: a person's resume puts the task
/// back and ends that stop, so the same fault met after it is a first meeting
/// and gets its unblocker.
///
/// `true` only when somebody could have fixed it and did not: an unattended
/// run whose pipeline staffs `blocked`. Otherwise the task rests on `blocked`
/// for a person, which is no loop. The caller then parks it with
/// [`park_repeated_hold`].
pub fn cleanup_hold_repeated(task: &mut Task, pipeline: Option<&Pipeline>, reason: &str) -> bool {
    let entry = format!("- {reason}");
    let repeated = task.blocker_has_open(&entry);
    if !repeated {
        task.append_to_section("## Blocker", &format!("{entry}\n"));
    }
    repeated && pipeline.is_some_and(Pipeline::blocked_is_staffed)
}

/// What a person does about a park for [`UNRECORDED_HOLD_REASON`]: the
/// task's own checkout holds work git would not record.
pub fn unrecorded_hold_advice(task: &Task, worktree: &std::path::Path) -> String {
    format!(
        "get the work in {} committed (a git hook may be rejecting it), then: \
         spoolway resume {}",
        worktree.display(),
        task.id(),
    )
}

/// Record where a task parked on `paused` by [`cleanup_hold_repeated`] goes
/// back to: the step `set_blocked_from` just named, or `fallback`.
pub fn park_repeated_hold(task: &mut Task, fallback: &str) {
    let origin = task
        .front
        .blocked_from
        .clone()
        .unwrap_or_else(|| fallback.to_string());
    task.front.paused_at = Some(origin);
}

/// Commit whatever the lane left uncommitted in its worktree, and say what had
/// to be picked up.
///
/// Only ever inside a lane: `SPOOLWAY_WORKTREE` is set by the dispatcher when it
/// starts one and by nothing else, so a person running `spoolway report` by hand
/// in their own checkout never has their working tree swept into a commit.
///
/// `None` when there is no lane worktree to act on. Otherwise the [`AutoCommit`]
/// says what happened.
fn commit_lane_work(repo: &Repo, task: &str, step: &str) -> Option<AutoCommit> {
    let worktree = std::path::PathBuf::from(crate::platform::env_var("SPOOLWAY_WORKTREE").ok()?);
    let head = crate::platform::env_var("SPOOLWAY_HEAD").unwrap_or_default();
    Some(auto_commit(repo, &worktree, &head, task, step))
}

/// What [`auto_commit`] did, or could not do — the difference a caller about to
/// tear a worktree down has to be able to tell.
#[derive(Debug)]
pub enum AutoCommit {
    /// The tree was clean. Nothing to record, nothing to say.
    Clean,
    /// The lane's leftovers are now in a `wip(...)` commit on its branch.
    Committed(String),
    /// Leftovers remain, and this lane recorded no work of its own: a git
    /// command failed, or `dispatch.auto_commit` is off. Tearing the worktree
    /// down now destroys this — see [`AutoCommit::is_unrecorded`].
    Unrecorded(String),
    /// Leftovers remain, but this lane did commit its own work — these are
    /// residue (a generated lockfile, a build artefact no `.gitignore`
    /// covers). Left uncommitted on purpose: sweeping it into a commit the
    /// lane did not intend gets the change failed in review for touching
    /// files the task's non-goals forbid. It is named in the status log and
    /// backed up nowhere; a later cleanup knowingly discards it rather than
    /// turning residue into task work.
    Residue(String),
}

impl AutoCommit {
    /// The line for `## Status Log`, if there is anything worth saying.
    pub fn note(&self) -> Option<&str> {
        match self {
            AutoCommit::Clean => None,
            AutoCommit::Committed(s) | AutoCommit::Unrecorded(s) | AutoCommit::Residue(s) => {
                Some(s)
            }
        }
    }

    /// Whether uncommitted work must prevent the worktree from being torn down.
    /// `Residue` is not this: it is named in the status log but backed up
    /// nowhere, and cleanup knowingly discards it because blocking for residue
    /// would strand every task that leaves a lockfile behind.
    pub fn is_unrecorded(&self) -> bool {
        matches!(self, AutoCommit::Unrecorded(_))
    }
}

/// The one git verb spoolway runs of its own accord: commit the lane's worktree
/// when its step settles, so that reaching `done` cannot delete work
/// that was never recorded anywhere.
///
/// Called from both ends of a step — `spoolway report`, which is how a lane that
/// finished settles, and the dispatcher's escalation and cleanup, which is how
/// one that died mid-run does. Both need the same behaviour, and a lane that
/// dies is the case where the work is least likely to have been committed by
/// hand.
///
/// `git add -A` honours `.gitignore`, so properly-ignored build output stays
/// out; anything else a step leaves behind is committed and visible in the diff,
/// which is a review question rather than something to add a setting for.
///
/// `started_at` is where the branch stood when the lane began; an empty one means
/// nobody recorded it, and the backstop then commits, because "I do not know"
/// must not mean "throw the work away".
///
/// The [`AutoCommit`] return is what a caller about to tear the worktree down
/// reads: only [`AutoCommit::Unrecorded`] is work that would be lost, and
/// [`report`] and [`crate::dispatch::Dispatcher::clean_up`] both hold the task
/// at `blocked` rather than clean up when they see it.
pub fn auto_commit(
    repo: &Repo,
    worktree: &std::path::Path,
    started_at: &str,
    task: &str,
    step: &str,
) -> AutoCommit {
    // Not a git worktree at all — an empty or already-gone borrowed checkout,
    // say. There is nothing git-tracked here to lose, so this is `Clean`, not
    // a git failure. The check below is for a real worktree that git then
    // refuses to act on.
    if !worktree.is_dir() || !worktree.join(".git").exists() {
        return AutoCommit::Clean;
    }

    // A git that will not answer is not a clean tree. Swallowed as "nothing to
    // commit" — the way `.ok()?` did — it means no status-log line, and a
    // cleanup terminal then deletes a worktree whose work was never recorded
    // (review finding 4). So a failure here is `Unrecorded`, not `Clean`.
    let dirty = match crate::repo::run(worktree, "git", &["status", "--porcelain"]) {
        Ok(out) => out,
        Err(e) => {
            return AutoCommit::Unrecorded(format!(
                "could not check `{step}`'s worktree for uncommitted work: {e}"
            ));
        }
    };
    let files = dirty.lines().filter(|l| !l.trim().is_empty()).count();
    if files == 0 {
        return AutoCommit::Clean;
    }

    // A real lane's `SPOOLWAY_TASK` names the task it was actually started
    // for, and `SPOOLWAY_WORKTREE` names its own worktree — the same one
    // `commit_lane_work` reads `worktree` from, and the same one `spoolway
    // stack` reads it from at `handover`. So whenever the worktree this call
    // was actually handed *is* that lane's own — the ordinary case, on every
    // real call — a `task` that disagrees with `SPOOLWAY_TASK` means this
    // call did not come from that lane's own turn at all. It came from this
    // module's own tests: `cargo test` runs inside a lane's real worktree, so
    // both variables are already set to *that* lane's own task when the suite
    // starts, and a test calling `report()` or `auto_commit` against that
    // same worktree with a fixture id commits into it under the real lane's
    // name instead of the fixture's. Seen for real: a run's own suite
    // committed two other lanes' branches as `wip(stuck): work` and
    // `wip(login): implement`.
    //
    // The worktree comparison is what keeps this from also catching the
    // dispatcher's own direct calls (`src/dispatch.rs`, tearing down a dead
    // lane or committing a person's round in a held pane): those name a
    // worktree out of the task file itself, which only happens to equal
    // `SPOOLWAY_WORKTREE` when the dispatcher's own process was started
    // inside a lane's shell — not the ordinary case, and not one this guard
    // needs to answer for.
    if let Ok(env_task) = crate::platform::env_var(crate::commands::TASK_ENV)
        && env_task != task
        && crate::platform::env_var("SPOOLWAY_WORKTREE")
            .is_ok_and(|w| std::path::Path::new(&w) == worktree)
    {
        return AutoCommit::Unrecorded(format!(
            "left {files} uncommitted file(s) behind — not committed, because this process's \
             `{}` names `{env_task}`, not `{task}`",
            crate::commands::TASK_ENV,
        ));
    }

    if !repo.config.dispatch.auto_commit {
        // Residue or lost work is still a real question with the backstop
        // off — the one place this answer is read is a cleanup about to
        // remove the worktree. A tracked file modified or deleted is work
        // a person would have to redo; a tree whose only leftovers are
        // untracked — a lockfile, a `target/`, a generated file — is
        // residue, and holding every such task at `blocked` (as 0.2.0's
        // first cut did) sent each one back round its last agent step and
        // `handover` for nothing. 0.1.0 archived these; so does this.
        let tracked = dirty
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with("??"))
            .count();
        if tracked == 0 {
            return AutoCommit::Residue(format!(
                "left {files} untracked file(s) behind — not committed, because \
                 `dispatch.auto_commit` is off, and nothing tracked was changed"
            ));
        }
        return AutoCommit::Unrecorded(format!(
            "left {files} uncommitted file(s) behind, {tracked} of them tracked — not \
             committed, because `dispatch.auto_commit` is off"
        ));
    }

    // Did this lane commit anything of its own? A HEAD that has moved since the
    // lane started means it did.
    //
    // This is the difference between a backstop and a nuisance. A lane that
    // committed nothing has its whole turn's work here, and losing it would be
    // the real failure. A lane that committed properly has left *residue* —
    // a `Cargo.lock` a test run generated, an artefact no `.gitignore` covers —
    // and sweeping that into a commit the lane did not intend gets the change
    // failed in review for touching files the task's non-goals forbid, which is
    // a loop nothing downstream can break. Observed doing exactly that.
    //
    // Residue is named in the status log and backed up nowhere. It comes back
    // as [`AutoCommit::Residue`], not `Unrecorded`, so cleanup knowingly
    // discards it rather than committing files the lane excluded; holding every
    // task that leaves a lockfile behind would be its own loop.
    let now = match crate::repo::run(worktree, "git", &["rev-parse", "HEAD"]) {
        Ok(out) => out,
        Err(e) => {
            return AutoCommit::Unrecorded(format!(
                "could not commit {files} file(s) the `{step}` step left — \
                 `git rev-parse HEAD` failed: {e}"
            ));
        }
    };
    if lane_committed(started_at, now.trim()) {
        return AutoCommit::Residue(format!(
            "left {files} uncommitted file(s) behind — not committed, because `{step}` \
             made its own commits and these were not among them"
        ));
    }

    if let Err(e) = crate::repo::run(worktree, "git", &["add", "-A"]) {
        return AutoCommit::Unrecorded(format!(
            "could not commit {files} file(s) the `{step}` step left: {e}"
        ));
    }
    // `wip(<task>): <step>` — shaped so that a reader scanning a stacked pull
    // request can tell spoolway's backstop commits from the ones a lane wrote on
    // purpose, and so `spoolway stack` can squash them without reading each one.
    let message = format!("wip({task}): {step}");
    // Bounded: the commit runs the person's commit hooks, and a hung one
    // would hold the dispatcher's pass at this teardown for ever.
    if let Err(e) = crate::repo::run_git_hooked(
        worktree,
        &["commit", "-q", "-m", &message],
        &[],
        &[
            "pre-commit",
            "prepare-commit-msg",
            "commit-msg",
            "post-commit",
        ],
    ) {
        return AutoCommit::Unrecorded(format!(
            "could not commit {files} file(s) the `{step}` step left: {e}"
        ));
    }

    AutoCommit::Committed(format!(
        "committed {files} file(s) the `{step}` step left uncommitted"
    ))
}

/// Whether the lane made commits of its own during its turn.
///
/// An empty `started_at` means nobody recorded where the branch stood — a lane
/// from a spoolway that predates the field, or one started outside a pass. The
/// backstop then behaves as it always did and commits, because "I do not know"
/// must not mean "throw the work away".
fn lane_committed(started_at: &str, head_now: &str) -> bool {
    !started_at.is_empty() && started_at != head_now
}

/// Where a task that stopped goes back to: the step it stopped on, or the
/// nearest thing to it anything still remembers.
///
/// Starting a half-finished task over is not the safe choice it looks like: a
/// task that blocked at `handover` already has a branch pushed and a pull
/// request open, and re-running the steps that did that opens a second one.
///
/// `blocked_from` is the real answer and is usually there. When it is not —
/// cleared by an earlier [`resume_at`], or naming a step the pipeline no longer
/// has — this used to fall straight through to the pipeline's entry, and that
/// was the single most expensive line in the file. Three of four tasks that hit
/// `blocked` in one run came back at `implement` and re-walked the whole
/// pipeline, one of them for about seven agent turns, over a suite run that had
/// been killed rather than failed.
///
/// So `last_report` is tried in between. It is a weaker signal — a lane that
/// died without reporting leaves it pointing at the step *before* the one that
/// matters — but being one step early is a different order of wrong from being
/// at the entry, and the entry is now only reached when a task has never
/// reported at all.
///
/// Neither candidate may be `blocked` itself. [`set_blocked_from`] already
/// refuses to write it for the reason its own comment gives — it is the one
/// origin there is no way back from — but `last_report` is written by whatever
/// last reported, and a staffed `blocked` step reports like any other. Once its
/// lane has been round once, an absent `blocked_from` would otherwise resolve to
/// `blocked`, whose `on_pass` is `None`, so [`cleared_block_target`] hands back
/// `blocked` again and every further pass loops there. The fallback is worth
/// nothing in exactly the case it exists for, so it skips `blocked` and lets the
/// entry have it.
///
/// That entry is still wrong for a task whose recorded steps are all gone:
/// every step before it already passed. The roads that would act on it ask
/// [`stranded_step`] first and stop for a person instead: the dispatcher's
/// park of a staffed `blocked`, [`restart_step`], [`resume_road`], and the
/// pass, the `--fail`/`--block`/`--pause` park and the escalation park from
/// `blocked`.
pub fn resume_target(task: &Task, pipeline: &Pipeline) -> String {
    // A task that never started — parked off `queued` by the board's `pause`
    // or `spoolway queue pause`, or stopped on `hook_failed` by its `queued`
    // or `started` hook — has no step to go back to, and the entry is the
    // wrong answer: it skips the dependency and hook gates only the `queued`
    // arm applies, so a resumed task would be launched off a dependency
    // still mid-work.
    // Back onto `queued`, where it is gated like any other (jobs review
    // finding 1). Nothing else leaves all four unset: a launch that failed
    // records `blocked_from`, a lane that ran records a checkout.
    if task.front.blocked_from.is_none()
        && task.front.last_report.is_none()
        && task.front.worktree_path.is_none()
        && task.front.workspace_id.is_none()
    {
        return crate::pipeline::QUEUED.to_string();
    }
    let known = |step: Option<&str>| {
        step.filter(|id| *id != crate::pipeline::BLOCKED)
            .filter(|id| pipeline.step(id).is_some())
            .map(str::to_string)
    };
    known(task.front.blocked_from.as_deref())
        .or_else(|| known(task.front.last_report.as_ref().map(|r| r.step.as_str())))
        .unwrap_or_else(|| pipeline.entry().to_string())
}

/// Whether `id` is a reserved stage rather than a step of any pipeline, so a
/// pipeline lacking it has lost nothing. It is the same set `pipeline check`
/// skips. `started` is not in it: a pipeline may name a step that, and a task
/// recorded on one that was then renamed is as stranded as any other.
fn is_stage_word(id: &str) -> bool {
    crate::pipeline::RESERVED.contains(&id)
}

/// The step a task recorded that its pipeline no longer has, when a plain
/// resume of it would otherwise land somewhere wrong.
///
/// A task standing on a step the pipeline renamed away has nothing to go
/// back to: its `stage:` is the step itself, and sending it to the entry or
/// to `last_report` would redo passed work or run a step early. A task
/// stopped by a block is the same when its `blocked_from` and `last_report`
/// both name steps the pipeline dropped, since [`resume_target`] would then
/// answer with the entry. `blocked` is skipped for the reason
/// [`resume_target`] gives. A recorded step that does still exist means
/// [`resume_target`] has a real answer, and nothing is stranded. A task that
/// never reported records nothing and rightly resumes at the entry.
pub fn stranded_step(task: &Task, pipeline: &Pipeline) -> Option<String> {
    let stage = task.stage();
    if !is_stage_word(stage) && pipeline.step(stage).is_none() {
        return Some(stage.to_string());
    }
    let recorded = [
        task.front.blocked_from.as_deref(),
        task.front.last_report.as_ref().map(|r| r.step.as_str()),
    ];
    let recorded = recorded
        .into_iter()
        .flatten()
        .filter(|id| *id != crate::pipeline::BLOCKED);
    let mut missing = None;
    for id in recorded {
        if pipeline.step(id).is_some() {
            return None;
        }
        missing.get_or_insert(id);
    }
    missing.map(str::to_string)
}

/// The refusal for a plain resume of a task whose recorded step `pipeline`
/// no longer has: it names the step and `--stage`, the way to say where the
/// task goes instead of guessing.
fn missing_step_refusal(task: &Task, pipeline: &Pipeline, missing: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "task `{id}` stopped at `{missing}`, which pipeline `{pipeline}` no longer defines, so a \
         plain resume has no step to send it back to. name one with `spoolway resume {id} \
         --stage <step>`.",
        id = task.front.id,
        pipeline = pipeline.name
    )
}

/// The line a task carries when it is parked on `paused` for a step its
/// pipeline no longer defines: the status-log entry and the dispatcher's
/// action line. The board's row words it separately, in `status`.
///
/// `--stage` is the way out, since a plain resume of such a task refuses
/// ([`missing_step_refusal`]) rather than guess a step.
pub fn missing_step_park_note(task: &Task, pipeline: &Pipeline, missing: &str) -> String {
    format!(
        "stopped at `{missing}`, which pipeline `{pipeline}` no longer defines — parked on \
         `paused`.{PARK_NOTE_BREAK}Send it on with: spoolway resume {id} --stage <step>",
        pipeline = pipeline.name,
        id = task.front.id
    )
}

/// The `gate_at:` of `task` when `pipeline` has no step of that name.
///
/// Both holds on a gate compare `gate_at` with a step id, so a name no step
/// has is never matched and the task runs past where its author asked it to
/// stop. `queue add` refuses such a name up front; this finds the one a
/// pipeline edit left behind afterwards, and is what a trial arm is judged by.
/// A task already at `done` is past every gate, and one still in the queue
/// directory for its `done` hook is not reported.
pub fn missing_gate_at<'a>(task: &'a Task, pipeline: &Pipeline) -> Option<&'a str> {
    if task.stage() == crate::pipeline::DONE {
        return None;
    }
    task.front
        .gate_at
        .as_deref()
        .filter(|gate_at| pipeline.step(gate_at).is_none())
}

/// The `gate_at:` of `task` when it names a step of `pipeline` that runs a
/// command.
///
/// Only an agent step can be held for a person: a command has no lane to say
/// what it did, so the dispatcher never holds its exit and the checkpoint
/// would be passed over without a word. `queue add` refuses such a name; this
/// finds the one a pipeline edit made, or a hand edit of a queued task file,
/// left behind. Past `done` it is not reported, as for [`missing_gate_at`].
pub fn command_gate_at<'a>(task: &'a Task, pipeline: &Pipeline) -> Option<&'a str> {
    if task.stage() == crate::pipeline::DONE {
        return None;
    }
    task.front.gate_at.as_deref().filter(|gate_at| {
        pipeline
            .step(gate_at)
            .is_some_and(|step| step.kind() == crate::pipeline::StepKind::Command)
    })
}

/// The `gate_at:` of `task` that no hold will ever honour: one naming no step
/// of `pipeline` ([`missing_gate_at`]) or a step that runs a command
/// ([`command_gate_at`]). What `pipeline check`, `doctor`, the board and the
/// dispatcher report, in the words of [`stale_gate_note`].
pub fn stale_gate_at<'a>(task: &'a Task, pipeline: &Pipeline) -> Option<&'a str> {
    missing_gate_at(task, pipeline).or_else(|| command_gate_at(task, pipeline))
}

/// The wording shared by every refusal of a `gate_at:` naming a command step:
/// the plan's panel, `queue add`'s refusal and [`stale_gate_note`] open the
/// same way, so a person meets one sentence wherever it is caught.
pub fn command_gate_at_reason(task_id: &str, gate_at: &str, pipeline: &str) -> String {
    format!(
        "task `{task_id}` has `gate_at: {gate_at}`, which runs a command in pipeline \
         `{pipeline}` — only an agent step can be held for a person."
    )
}

/// The note for a task whose `gate_at:` is [`stale_gate_at`]: the sentence
/// naming the gate, then the remedy on a line of its own, indented under it.
/// It is what `pipeline check`, `doctor` and the dispatcher's Status Log entry
/// print; the queue row and the dispatcher's action line join the two lines
/// with [`stale_gate_line`]. One wording, so they cannot disagree.
pub fn stale_gate_note(task: &Task, pipeline: &Pipeline, gate_at: &str) -> String {
    let kind = if task.stage() == crate::pipeline::QUEUED {
        "queued"
    } else {
        "live"
    };
    if command_gate_at(task, pipeline) == Some(gate_at) {
        let reason = command_gate_at_reason(&task.front.id, gate_at, &pipeline.name);
        return format!(
            "{kind} {reason} its exit is not held.{PARK_NOTE_BREAK}change `gate_at:` in the \
             task to an agent step, or delete it."
        );
    }
    format!(
        "{kind} task `{}` has `gate_at: {gate_at}`, which pipeline `{pipeline}` does not \
         define.{PARK_NOTE_BREAK}change `gate_at:` in the task to a step `{pipeline}` has.",
        task.front.id,
        pipeline = pipeline.name,
    )
}

/// [`stale_gate_note`] on one line, for a table cell or an action line.
pub fn stale_gate_line(task: &Task, pipeline: &Pipeline, gate_at: &str) -> String {
    stale_gate_note(task, pipeline, gate_at).replace(PARK_NOTE_BREAK, " ")
}

/// Which of the two roads holds a task at `step` for `outcome`/`destination`
/// — the one predicate every reader of a gate now shares, rather than each
/// deriving its own copy. `compose::report_contract` asks it of a
/// hypothetical pass, before a lane has run; [`report`] asks it of the real
/// outcome and the destination it just resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// A task's own `gate_at`, set by whoever wrote its task — catches
    /// this step's outcome whatever it was.
    Schedule,
    /// A step's own `gate:` — catches the outcome it names, and only one
    /// whose destination is not already `blocked`.
    Step,
}

impl Gate {
    /// The word this is recorded as in `paused_by` — see [`crate::task::
    /// Frontmatter::paused_by`].
    pub fn as_str(self) -> &'static str {
        match self {
            Gate::Schedule => "schedule",
            Gate::Step => "gate",
        }
    }
}

/// Whether `step` holds this task for `outcome`/`destination` — the two
/// roads [`report`] parks a report in front of a person for, carrying
/// both clauses a hand copy of this once dropped: a step's own `gate:`
/// only ever catches the outcome it names (`on_pass`, `on_fail` or `always`)
/// and only one whose destination is not already `blocked`, where a task's
/// own `gate_at` catches whatever is reported. `Schedule`
/// wins the ambiguity when a task carries both, since it answers a broader
/// question and is spent the moment it fires either way — see [`report`]'s
/// own use of this.
pub fn gate_hold(task: &Task, step: &Step, outcome: Outcome, destination: &str) -> Option<Gate> {
    if task.front.gate_at.as_deref() == Some(step.id.as_str()) {
        return Some(Gate::Schedule);
    }
    let held = step.gate.as_ref().is_some_and(|gate| match outcome {
        Outcome::Pass => gate.holds_pass(),
        Outcome::Fail => gate.holds_fail(),
        _ => false,
    });
    if held && destination != crate::pipeline::BLOCKED {
        return Some(Gate::Step);
    }
    None
}

/// The steps a pass from `origin` would run through, in the order `on_pass`
/// leads to them, starting with `origin` itself.
///
/// This is the route, which is not the order the steps are written in the
/// file: that order only schedules them, so a step listed last can still sit
/// in the middle of the route. The walk stops at a step with no `on_pass`, one
/// the pipeline does not define, `blocked`, or one it has already visited, so
/// a pipeline that loops back on itself still ends. Empty when `origin` is not
/// a step this pipeline has.
fn route_from<'a>(pipeline: &'a Pipeline, origin: &str) -> Vec<&'a Step> {
    let mut route: Vec<&Step> = Vec::new();
    let mut next = Some(origin);
    while let Some(id) = next {
        let Some(step) = pipeline.step(id) else {
            break;
        };
        if route.iter().any(|seen| seen.id == step.id) {
            break;
        }
        route.push(step);
        next = step
            .on_pass
            .as_deref()
            .filter(|id| *id != crate::pipeline::BLOCKED);
    }
    route
}

/// The first gated step on the route from `origin`, `origin` included — what
/// an unblocker's `--pass` may not be carried past, whether by the ordinary
/// `on_pass` road or by a `--stage` naming a step further on. `None` when
/// `origin` no longer names a step this pipeline has, or nothing on the
/// route from there on is gated.
///
/// Used directly by `compose::report_contract`, which names it in the
/// `--stage` form's own "never one past" clause before a lane has reported
/// anything at all, and indirectly by [`route`]'s own `--stage` refusal,
/// through [`gate_between`], which is built on this.
pub fn first_gated_from(pipeline: &Pipeline, origin: &str) -> Option<String> {
    route_from(pipeline, origin)
        .into_iter()
        .find(|step| step.gates_pass())
        .map(|step| step.id.clone())
}

/// [`first_gated_from`], bounded by `target` — the gate's id when `target` is
/// past that gate (see [`is_past_gate`]), and `None` otherwise: the gated step
/// itself or a step before it, including a step behind `origin` that the
/// route leads back through `origin`.
///
/// What [`route`] refuses a `--stage` for: naming a step this bounds is
/// naming one past a gate this task's pass has not answered for.
pub fn gate_between(pipeline: &Pipeline, origin: &str, target: &str) -> Option<String> {
    let gate_step = first_gated_from(pipeline, origin)?;
    is_past_gate(pipeline, origin, &gate_step, target).then_some(gate_step)
}

/// Whether `candidate` is past the gate at `gate_step`, the first gate on the
/// route from `origin` — the steps a `--stage` must not name, and a refusal
/// must not offer back.
///
/// A step on the route is past the gate when it comes after it there, whatever
/// order the file lists the two in. A step off the route, which only an
/// `on_fail` branch or an already-run step behind `origin` can be, has no
/// place on it to compare. If its own `on_pass` route reaches `origin` before
/// the gate, it is a step behind `origin` and runs before the gate, so it is
/// not past it, however the file lists it. Any other off-route step is
/// decided by the file order: past the gate when the file lists it after both
/// the gate and `origin`. That keeps a branch step such as a `fix-review`
/// loop refused when the pipeline is written in route order, where it always
/// sat after the gate, instead of letting it carry the task around the gate
/// on its own `on_pass`. When `origin` is itself the gate, a step behind it
/// and a branch that passes back to it look the same, so the file order
/// decides there too.
fn is_past_gate(pipeline: &Pipeline, origin: &str, gate_step: &str, candidate: &str) -> bool {
    let route = route_from(pipeline, origin);
    let gate_on_route = route.iter().position(|step| step.id == gate_step);
    let on_route = route.iter().position(|step| step.id == candidate);
    if let (Some(g), Some(i)) = (gate_on_route, on_route) {
        return i > g;
    }
    let from_candidate = route_from(pipeline, candidate);
    let reaches = |id: &str| from_candidate.iter().position(|step| step.id == id);
    if let (Some(o), Some(g)) = (reaches(origin), reaches(gate_step))
        && o < g
    {
        return false;
    }
    let file_idx = |id: &str| pipeline.steps.iter().position(|step| step.id == id);
    match (file_idx(candidate), file_idx(gate_step), file_idx(origin)) {
        (Some(c), Some(g), Some(o)) => c > g && c > o,
        _ => false,
    }
}

/// What a held report prints last in its pane: the held line, a blank line,
/// then each of `handoffs` on its own line, indented, in the order the lane
/// gave them. `gated_at` is the step whose gate held an unblocker's pass,
/// named because `current` is `blocked` there; `None` for every other hold.
fn held_pane_lines(
    id: &str,
    current: &str,
    outcome: Outcome,
    gated_at: Option<&str>,
    handoffs: &[String],
) -> String {
    let at = gated_at
        .map(|step| format!(", at `{step}`'s gate"))
        .unwrap_or_default();
    let lines: String = handoffs
        .iter()
        .map(|handoff| format!("\n  {handoff}"))
        .collect();
    format!(
        "{id}: {current} --{outcome}--> {} - held here for a person{at}\n{lines}",
        crate::pipeline::PAUSED,
    )
}

/// The three choices a stop offers, key first and then the command that does
/// the same thing, matching the board's own key line — `resume`, open the
/// pane, or park it in place. Printed once, straight into the pane a report
/// just landed on `paused`, the only place this particular moment is ever
/// seen: nothing rereads a task's own status log for it. A gate's hold is
/// the exception, which ends on the lane's handoffs instead — see the held
/// branch of [`report`].
///
/// `lane` is the lane of the step this report just settled — the one
/// `spoolway lane --attach` opens, since the same lane's pane is what stays
/// up once a report lands the task on a stop.
fn stop_choices(id: &str, lane: &str) -> String {
    format!(
        "\n\n  resume         [r]   spoolway resume {id}\n  \
         open the pane  [o]   spoolway lane '{}' --attach\n  \
         park it        [p]   spoolway queue pause {id}",
        lane
    )
}

/// The steps this task has ever launched a lane or a command run at, in the
/// pipeline's own order — what a `--stage` naming a step the task has never
/// been at is bounded by, and what its refusal names back.
///
/// Read off `steps:` (see [`Task::steps_at`]), the launch record — not
/// `rounds`, which forgets a bound `spoolway resume` already gave back, and
/// not the task's current stage alone, which says nothing about a step it
/// visited earlier and has since left. Pipeline order rather than the map's
/// own key order so the answer reads as the shape of the run, not an
/// alphabetised list of steps that happen to share no relation to each other.
///
/// `blocked` itself is excluded, whatever `steps:` says. A staffed
/// `blocked` bank a launch under its own arrival route the instant an
/// unblocker's lane starts (`finish_launch_bookkeeping`, the same as any other step), so
/// `blocked` is in that record on every real run this flag exists for — the
/// one where a lane is actually sitting on `blocked` to type `--stage` at
/// all. Left in the bound, `--stage blocked` would be accepted:
/// `resume_at` clears `blocked_from`, and the next plain `--pass` from
/// `blocked` falls through `resume_target` all the way to the pipeline's
/// own entry, restarting a task that may already have pushed a branch or
/// opened a pull request. `blocked` is also not a destination a `--stage`
/// makes any sense naming — clearing a block by sending it back to the
/// block is not a target this flag exists to reach.
fn steps_run(task: &Task, pipeline: &Pipeline) -> Vec<String> {
    pipeline
        .steps
        .iter()
        .filter(|step| step.id != crate::pipeline::BLOCKED && task.steps_at(&step.id) > 0)
        .map(|step| step.id.clone())
        .collect()
}

/// Whether following each step's `on_pass` from `from` arrives at `to`
/// (`from == to` counts). Bounded by the step count, so a cycle ends the walk.
fn road_reaches(pipeline: &Pipeline, from: &str, to: &str) -> bool {
    let mut at = from;
    for _ in 0..=pipeline.steps.len() {
        if at == to {
            return true;
        }
        match pipeline.step(at).and_then(|step| step.on_pass.as_deref()) {
            Some(next) => at = next,
            None => return false,
        }
    }
    false
}

/// Where clearing a block takes the task, which is not the same question as
/// where it stopped.
///
/// The unblocker prompt is told to do the blocked step's work — write the
/// code, fix the check, make the call, and say what it did. Taking that at its
/// word means its pass *is* that step's pass, so the task carries on from
/// wherever that step's `on_pass` pointed rather than arriving back at a step
/// whose work is already done. Handing it back costs a second full turn on the
/// same step to reach the same verdict.
///
/// **A command step is never carried past — it is handed back to itself.**
/// The unblocker's word is good for an agent step, whose whole output is the
/// claim it makes in its report. A command step's output is a `git push` or a
/// pull request opened, and "I did that step's work" from an unblocker does
/// not make either one exist; only running the command does. So a task
/// blocked on a command step resumes on that same step, whatever `takes_over`
/// says.
///
/// `takes_over` is the reported verb, not a setting: [`report`]'s own pass
/// from `blocked` passes `true` unconditionally, because a `--pass` is the
/// only outcome that reaches this function unheld — the work is done, on
/// the unblocker's word. So does [`resume_road`], and the board's `(next)`
/// row, for a pass `gate_at: blocked` held, see [`held_unblocker_pass`].
/// Resuming a cleared block any other way passes `false`, because it means a
/// person is resuming a task that landed on `paused` by `--pause`, `--fail`
/// or `--block` — none of which claim the step's work is done, so nothing
/// here is carried past it.
///
/// Two cases hand back whatever `takes_over` says, because there is nothing to
/// carry the task to: an origin the pipeline no longer has, and an origin that
/// declares no `on_pass` of its own.
pub fn cleared_block_target(task: &Task, pipeline: &Pipeline, takes_over: bool) -> String {
    let origin = resume_target(task, pipeline);
    if !takes_over {
        return origin;
    }
    let Some(step) = pipeline.step(&origin) else {
        return origin;
    };
    if step.kind() != crate::pipeline::StepKind::Agent {
        return origin;
    }
    step.on_pass.clone().unwrap_or(origin)
}

/// Where a pass held by `gate_at: blocked` goes once released: the step the
/// unblocker named with `--stage`, or else the `on_pass` of the step the task
/// stopped at, which is where the pass would have gone unheld.
///
/// [`resume_road`] and the board's `(next)` row both ask this, so the road and
/// the row name the same step.
pub fn held_pass_target(task: &Task, pipeline: &Pipeline) -> String {
    task.front
        .held_pass_to
        .clone()
        .filter(|step| pipeline.step(step).is_some())
        .unwrap_or_else(|| cleared_block_target(task, pipeline, true))
}

/// Whether `gated` is `blocked` and the pause holds its unblocker's `--pass`.
///
/// [`caught_at`] calls a `--block` from `blocked` a pass too, since it only
/// separates fails; the banked outcome is what tells them apart. A held
/// `--block` says the work could not be done, so it must not be carried past
/// the step it stopped at. [`resume_road`] and the board's `(next)` row both
/// ask this, so the road and the row name the same step.
pub fn held_unblocker_pass(task: &Task, gated: &str) -> bool {
    gated == crate::pipeline::BLOCKED
        && caught_at(task, gated) == Some(Caught::Pass)
        && task
            .front
            .last_report
            .as_ref()
            .is_some_and(|report| matches!(report.outcome.parse::<Outcome>(), Ok(Outcome::Pass)))
}

/// Whether `gated`, a command step, holds a pass its own command never gave.
///
/// No release files a hold on a command step's exit any more, but a task an
/// earlier one left on `paused` still carries it: that release held an
/// unblocker's `--pass` from `blocked` at the origin's gate whatever kind of
/// step the origin was, filing `last_report` from `blocked`. A pause filed
/// from the command step itself would have `last_report.step == gated`, so
/// any other step marks the unblocker's pass. Nothing ran at the step after
/// that pass, so letting it past down `on_pass` would send on a command that
/// never exited 0; such a task is handed back to the step instead, to run
/// again, which is where a pass from `blocked` takes it now. It reads only the
/// task, never the step's `gate:`, so it still answers once `gate:` is gone
/// from the command step.
/// [`resume_road`] and the board's `(next)` row both ask this, so the road
/// and the row name the same step.
pub fn command_pass_handed_back(task: &Task, step: &crate::pipeline::Step, gated: &str) -> bool {
    step.kind() == crate::pipeline::StepKind::Command
        && task
            .front
            .last_report
            .as_ref()
            .is_some_and(|report| report.step != gated)
        && caught_at(task, gated).is_some()
}

/// What a pause is holding, once it is known to be a catch at all — see
/// [`caught_at`], which is what tells a catch apart from a pause raised from
/// `blocked` itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caught {
    /// A plain pass, whatever gated it — a step's own `gate:` or a
    /// schedule that happened to catch one. Resuming takes the gated step's
    /// own `on_pass`. The exception is a schedule on `blocked`: it has no
    /// `on_pass`, so [`held_unblocker_pass`] sends the pass down
    /// [`cleared_block_target`] to the `on_pass` of the step the task stopped
    /// at.
    Pass,
    /// A fail a step's own `gate: on_fail` or `always`, or a schedule, caught
    /// before it could go round the loop the pipeline drew. Resuming takes
    /// the step's `on_fail`, the route the failure chose; a person who wants
    /// it waved through names the `on_pass` step.
    Fail,
    /// A destination that was already `blocked` before the gate stepped in —
    /// a `--block`, a step's own `on_fail: blocked`, or a spent loop's own
    /// exit. Resuming sends it to `blocked`, exactly where it would have
    /// landed unheld.
    Blocked,
}

/// What a paused task's schedule or gate caught, read back from `paused_by`
/// and `last_report` rather than guessed from the stage alone.
///
/// `None` for a pause `commands::report` raised from `blocked` itself: that
/// road's own report was filed *from* `blocked`, not from `gated`, and never
/// sets `paused_by` — see [`crate::task::Frontmatter::paused_by`], the key
/// that now records the road outright and is what decides the Some/None
/// answer once it is set. `report`'s own hold files `last_report` from
/// `gated` in the same save. The exception is the hold on an unblocker's
/// pass from `blocked` at a gated step: it sets `paused_by` with
/// `last_report` from `blocked`. `route` still makes it for a gated agent
/// step, and an earlier release made it for a command step too, which
/// [`command_pass_handed_back`] tells apart. A task already sitting on
/// `paused` from before `paused_by` existed carries none, so the fallback
/// this was built on outright — `last_report.step == gated`, filed only by a
/// road that actually caught something — still answers for it.
///
/// `last_report` still does the rest once a catch is confirmed: `paused_by`
/// says only *that* something was caught, not *what* — the Pass/Fail/Blocked
/// split below still reads the outcome it banked and `blocked_from`, exactly
/// as it always has.
///
/// [`Caught::Blocked`] stands for more than a raw `--block`: `blocked_from`
/// naming `gated` is what `report` leaves behind whenever the destination it
/// computed was already `blocked` before the gate caught it — see
/// `set_blocked_from` and `apply_loop_budget` in [`report`] — and that one
/// fact is all that survives to be read back here.
pub fn caught_at(task: &Task, gated: &str) -> Option<Caught> {
    let report = task.front.last_report.as_ref()?;
    let caught = task.front.paused_by.is_some() || report.step == gated;
    if !caught {
        return None;
    }
    let outcome = report.outcome.parse::<Outcome>().ok()?;
    if task.front.blocked_from.as_deref() == Some(gated) {
        return Some(Caught::Blocked);
    }
    Some(match outcome {
        Outcome::Fail => Caught::Fail,
        _ => Caught::Pass,
    })
}

/// Set a stopped task up to carry on from `target`.
///
/// The whole of what resuming *is*, in one place, because there are now four
/// callers who must agree to the letter: `spoolway resume` by hand, a pass
/// reported from `blocked`, a lane's own report in an unattended run, and the
/// dispatcher's own escalation in one. A version of this that drifted between
/// them would be a task that resumes and then stops again on the next
/// transition, or one whose second lane starts cold on work the first had
/// already finished.
///
/// Refunds nothing itself, on any of the four roads. A `loop:` limit is the
/// step's own count of every arrival it has taken — the same `↻` the board
/// draws — and a resume from a step that is not `blocked` has no lap to hand
/// back that would not also erase an arrival a lane genuinely made. The one
/// reset there is belongs to leaving `blocked` ([`Task::reset_loop_counts`]),
/// which the callers that leave it make before they get here: a spent limit's
/// exit is `blocked`, and once the unblocker or a person has answered it the
/// counts start again rather than walking the task into the same wall.
///
/// The lane that stopped is marked to be *continued* rather than replaced,
/// when the task is going back to where it actually stopped. That holds on a
/// step that declares `session: true`; on any other step the key this sets
/// still leads to a fresh conversation, since such a step opens fresh on
/// every visit. Whatever was in
/// the way was outside that lane's control — that is what a block is — so its
/// work stands, and it is often work that was already finished when it stopped.
/// A task being sent somewhere else has been rerouted rather than resumed, and
/// the lane at the far end has nothing to say about why it stopped — which is
/// the case a take-over lands in every time, and correctly: the step it is
/// carried to has a prompt of its own that was never in the room.
pub fn resume_at(task: &mut Task, target: &str) {
    if task.front.blocked_from.as_deref() == Some(target) {
        task.front.resume = Some(target.to_string());
    }
    task.front.blocked_from = None;
    task.front.held_pass_to = None;
    // Every unblocker's pass comes through here, and a person's resume sets
    // the mark again right after its own call: the mark only survives when
    // the person was the last to move the task.
    task.front.person_resumed = false;
}

/// Which road a bare `spoolway resume <task>` takes out of a stop, and the
/// stage it lands the task on — see [`resume_road`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeRoad {
    /// Waiting at a gate (`paused_at`): let past it, by [`past_the_gate`].
    Gate {
        /// The step the task paused at.
        gated: String,
        /// What the pause caught — see [`caught_at`].
        caught: Option<Caught>,
        /// A pause raised from `blocked` itself rather than a catch at
        /// `gated`, which resumes through [`cleared_block_target`], or a
        /// gated command step held on an unblocker's pass by an earlier
        /// release, which [`command_pass_handed_back`] sends straight back
        /// onto `gated`.
        cleared_block: bool,
        destination: String,
    },
    /// A `pause` park (`parked_from`): back onto the step it never left, by
    /// [`unpark`].
    Unpark(String),
    /// A hook that failed on `done`: straight back to `done`.
    HookDone,
    /// A cleanup hold at `done`: straight back to `done`, where only cleanup
    /// is left to run.
    HeldDone,
    /// A task that never started: back onto `queued`.
    Queued,
    /// The ordinary road: back onto the step [`resume_target`] names.
    Step(String),
}

impl ResumeRoad {
    /// The stage this road names. A gate's and the ordinary road's then land
    /// past any step the task walks past — see [`ResumeRoad::landing`].
    pub fn destination(&self) -> &str {
        match self {
            ResumeRoad::Gate { destination, .. } => destination,
            ResumeRoad::Unpark(step) | ResumeRoad::Step(step) => step,
            ResumeRoad::HookDone | ResumeRoad::HeldDone => crate::pipeline::DONE,
            ResumeRoad::Queued => crate::pipeline::QUEUED,
        }
    }

    /// The stage [`resume`] writes for this road, before any `loop:` check:
    /// a gate's and the ordinary road's [`ResumeRoad::destination`] landed
    /// past the steps `task` walks past, as `resume_checked` and
    /// `back_onto_its_step` land them. A park goes back onto its own step and
    /// the other two onto `done` or `queued`, none of which is moved.
    /// `dependents` is [`crate::dispatch::same_group_dependents`]'s count.
    pub(crate) fn landing(&self, pipeline: &Pipeline, task: &Task, dependents: usize) -> String {
        let destination = self.destination().to_string();
        match self {
            ResumeRoad::Gate { .. } | ResumeRoad::Step(_) => {
                crate::dispatch::land_past_hidden(pipeline, task, destination, dependents)
                    .destination
            }
            ResumeRoad::Unpark(_)
            | ResumeRoad::HookDone
            | ResumeRoad::HeldDone
            | ResumeRoad::Queued => destination,
        }
    }
}

/// Where a bare `spoolway resume <task>` — the board's `r` — sends `task`,
/// read without moving it.
///
/// [`resume`] acts on this and `spoolway queue route` prints it, so the two
/// cannot disagree about where a resume goes: a route that named one step
/// while the resume landed on another would have a person approve a gate on
/// the strength of a destination that was never the real one. `--stage` is
/// not a road here; naming a step by hand is a person overriding all of this.
///
/// A cleanup hold is answered first, since a hold met twice parks with
/// `paused_at` set and the gate would run its step again. The rest are tried
/// in the order [`resume`] has always tried them: a gate, then a park, then a
/// hook stop on `done`, then [`resume_target`], whose `queued` answer is a
/// task that never started.
///
/// A task whose recorded step the pipeline no longer has, whether it stands
/// on it, is parked on it, is held at its gate or blocked on it, is refused
/// rather than sent to the entry, which would redo passed work, or put back
/// on a stage nothing can run. The message names the step and `--stage`, the
/// way to resume at a step by hand.
///
/// Where a gate goes is read out of `pipelines` at resume time, from the step
/// recorded in `paused_at`, rather than out of anything the pass wrote down.
/// `pipelines` is the graph the resuming command routes on: the running
/// dispatcher's own copy while one runs — see [`crate::pipeline_snapshot`] —
/// and the files otherwise. So a pipeline edited while a task sat on `paused`
/// routes it the edited way once no dispatcher is running, or once the
/// running one restarts; until then the edit waits, since a step it added is
/// one that dispatcher could never start.
pub fn resume_road(task: &Task, pipelines: &Pipelines) -> Result<ResumeRoad> {
    // Cleanup held the task at `done`, so cleanup is all that is left. Ahead
    // of the gate: a hold met twice parks with `paused_at` naming the step
    // it stopped at, and resuming that park would run the step again.
    if task.front.cleanup_hold {
        return Ok(ResumeRoad::HeldDone);
    }
    if let Some(gated) = task.front.paused_at.clone() {
        let pipeline = pipelines.for_task(task)?;
        let Some(step) = pipeline.step(&gated) else {
            return Err(missing_step_refusal(task, pipeline, &gated));
        };
        // What this pause actually caught — `None` for a pause raised from
        // `blocked` itself, which is not a catch of anything.
        let caught = caught_at(task, &gated);
        // A pause raised from `blocked` itself, told apart from an intercepted
        // catch at `gated` by `caught` above: both leave `blocked_from` naming
        // the very step `paused_at` does, but only `blocked`'s own road leaves
        // no report filed from `gated` to read. Its own pass never runs
        // `blocked`'s absent `on_pass` — it takes `blocked_from`'s, through the
        // same `cleared_block_target` a pass from `blocked` reads — so accepting
        // it here has to reach exactly there too, rather than the plain
        // `on_pass` below, which is what an ordinary gate means and is not what
        // a person clearing this one is answering.
        //
        // `handed_back` is the same answer for a task an earlier release held
        // at a gated command step on an unblocker's pass: it carries a catch,
        // but one `blocked` filed rather than the command, so it too goes
        // back onto the step to run, not down the `on_pass` of a command that
        // never exited 0. The block it clears is the same one, so it is
        // reported as a cleared block.
        let handed_back = command_pass_handed_back(task, step, &gated);
        let cleared_block = handed_back
            || (caught.is_none() && task.front.blocked_from.as_deref() == Some(gated.as_str()));
        let destination = if handed_back {
            gated.clone()
        } else if cleared_block {
            cleared_block_target(task, pipeline, false)
        } else if held_unblocker_pass(task, &gated) {
            // `gate_at: blocked` held the unblocker's own pass. `blocked` has
            // no `on_pass` to read, so the plain branch below would send the
            // task back onto `blocked` for a second unblocker lane. The pass
            // goes where it would have gone unheld: the step the unblocker
            // named, or what a pass from `blocked` reads.
            held_pass_target(task, pipeline)
        } else if caught == Some(Caught::Blocked) {
            // What `set_blocked_from` already ran for on the way here — a
            // `--block`, a step's own `on_fail: blocked`, or a spent loop's
            // own exit — a plain `resume` sends exactly where it would have
            // landed unheld.
            crate::pipeline::BLOCKED.to_string()
        } else if caught == Some(Caught::Fail) {
            // A held failure resumes down the route the failure chose, for an
            // agent step and, for a task an earlier release held, a command
            // step alike. Sending it down `on_pass`
            // would carry a failed review or a red suite on as if it passed;
            // a person who means to wave it through picks the `on_pass` step
            // by hand.
            step.destination(Outcome::Fail)
                .unwrap_or(crate::pipeline::BLOCKED)
                .to_string()
        } else {
            step.destination(Outcome::Pass)
                .unwrap_or(crate::pipeline::BLOCKED)
                .to_string()
        };
        return Ok(ResumeRoad::Gate {
            gated,
            caught,
            cleared_block,
            destination,
        });
    }
    // A `pause` park is answered differently from a real stop: nothing was ever
    // in the way, so putting it back is not a lap — see `unpark`.
    if let Some(step) = &task.front.parked_from {
        // A park needs no pipeline to resume, so a pipeline that is gone
        // altogether is left alone here; one that lost this step would put
        // the task back on a stage nothing can run.
        if let Ok(pipeline) = pipelines.for_task(task)
            && !is_stage_word(step)
            && pipeline.step(step).is_none()
        {
            return Err(missing_step_refusal(task, pipeline, step));
        }
        return Ok(ResumeRoad::Unpark(step.clone()));
    }
    // `done` has no later step to carry the task past, and is not a stage
    // `resume_target` can name, so a hook stop there goes straight back.
    if task.front.hook_paused.as_deref() == Some(crate::pipeline::DONE) {
        return Ok(ResumeRoad::HookDone);
    }
    let pipeline = pipelines.for_task(task)?;
    if let Some(missing) = stranded_step(task, pipeline) {
        return Err(missing_step_refusal(task, pipeline, &missing));
    }
    let target = resume_target(task, pipeline);
    Ok(match target == crate::pipeline::QUEUED {
        true => ResumeRoad::Queued,
        false => ResumeRoad::Step(target),
    })
}

/// One verb over every road out of a stop, so the person does not have to
/// know which one a task is on before naming it.
///
/// `repo.task()` already reads `task.front.paused_at` before anything else
/// here does, so the fact that decides which body applies is known before
/// the person is asked for anything. A task carrying `paused_at` finished a
/// gated step and is waiting to be let past it; `--stage` is still honoured
/// there, since naming a step by hand is a person overriding the route on
/// purpose. Anything else resumes the step that stopped it — a real block,
/// through `back_onto_its_step`'s ordinary road, or a `pause` park, through
/// `unpark` beside it.
///
/// `from_step` is the calling lane's own step, read from `SPOOLWAY_STEP` at
/// the CLI boundary the same way `report`'s own `started_for` is — `None`
/// for a person typing at their own shell. A lane on `blocked` is the one
/// exception to [`refuse_from_lane`]: clearing a block is often a question
/// about another stopped task, and `blocked` already reads three of them
/// through [`crate::compose::toolbox`]. Even there, `--stage` stays refused
/// — rerouting a task is a decision about what the work is for, not about
/// what is in its way — and a task waiting on a gate (`paused_at`) stays
/// refused whoever asks, so nothing a person was asked to approve can be
/// approved by a lane. A lane on `blocked` also may not resume its own task
/// — the one `SPOOLWAY_TASK` names — since that would answer its own block.
///
/// Whoever asks, a task that is not stopped is refused: one still `queued`,
/// one standing on an agent or command step, or one on `blocked` with its
/// unblocker lane live. `--stage done` is the exception to that last one: it
/// closes the task and stops the live lane, and is refused only while the
/// dispatcher is still booting a lane for it. An archived task is refused for
/// everyone, the board's `r` included. And `--stage` is refused while a task in `depends_on` has not
/// finished, so a child cannot run ahead of its parent. The board's `r` goes
/// through [`resume_held_row`], which skips the not-stopped and live-unblocker
/// refusals; `spoolway queue resume` calls this one first for a task that is
/// queued or has something running on its step.
pub fn resume(
    repo: &Repo,
    pipelines: &Pipelines,
    args: &ResumeArgs,
    from_step: Option<&str>,
) -> Result<()> {
    resume_checked(repo, pipelines, args, from_step, false)
}

/// [`resume`] for the board's `r` and `spoolway queue resume`, which may also
/// restart a row holding a person-answered question: it stands on its own
/// live step with nothing marking it stopped, so the "not stopped" refusal
/// that `spoolway resume` makes would turn that restart away. The board only
/// offers `r` on a row that is resumable, which `spoolway resume` cannot see.
pub(crate) fn resume_held_row(repo: &Repo, pipelines: &Pipelines, args: &ResumeArgs) -> Result<()> {
    resume_checked(repo, pipelines, args, None, true)
}

fn resume_checked(
    repo: &Repo,
    pipelines: &Pipelines,
    args: &ResumeArgs,
    from_step: Option<&str>,
    restart_held_row: bool,
) -> Result<()> {
    let from_blocked = from_step == Some(crate::pipeline::BLOCKED);
    if !from_blocked {
        refuse_from_lane(repo, &refusal::RESUME, from_step.is_some(), from_step)?;
    } else if args.stage.is_some()
        && refusal::RESUME_STAGE_ON_BLOCKED.applies_on(crate::pipeline::BLOCKED)
    {
        note_lane_refused(
            repo,
            &refusal::RESUME_STAGE_ON_BLOCKED.spoken(),
            "a task is rerouted by a lane on `blocked`",
            None,
            from_step,
        );
        bail!(
            "a lane on `blocked` may resume another stopped task, but never with `--stage` — \
             that is a person's to decide."
        );
    }
    let mut task = repo.task(&args.task)?;
    // The lane on `blocked` is working on its own task's block; clearing it
    // would answer its own question for it. It may unblock others only.
    if from_blocked && crate::platform::env_var(TASK_ENV).is_ok_and(|own| own == args.task) {
        note_lane_refused(
            repo,
            &refusal::RESUME.spoken(),
            "a lane on `blocked` resumed its own task",
            Some(&args.task),
            from_step,
        );
        bail!(
            "task `{}` is this lane's own — a lane on `blocked` may resume other stopped \
             tasks, never its own.",
            args.task
        );
    }
    refuse_if_archived(repo, &task)?;
    if args.skip_hook {
        refuse_from_lane(
            repo,
            &refusal::RESUME_SKIP_HOOK,
            from_step.is_some(),
            from_step,
        )?;
        return skip_hook(repo, pipelines, task, args);
    }
    // `--stage done` closes the task rather than resuming it: a live
    // unblocker lane is stopped by the close, not a reason to refuse it. A
    // lane the dispatcher is still booting is not listed yet, so the close
    // could not stop it; that gap stays refused.
    let closing = args.stage.as_deref() == Some(crate::pipeline::DONE);
    if !restart_held_row {
        refuse_if_not_stopped(&task, pipelines)?;
        if closing {
            refuse_if_claimed(repo, &task)?;
        } else {
            refuse_if_unblocker_live(repo, pipelines, &task)?;
        }
    }
    if args.stage.is_some() {
        refuse_while_dependencies_unfinished(repo, &task)?;
    }
    if from_blocked && task.front.paused_at.is_some() {
        bail!(
            "task `{}` is waiting on a gate — that is a person's to answer, not a lane's.",
            args.task
        );
    }
    if closing {
        let mux = crate::mux::backend(repo).ok();
        return close_as_done(repo, pipelines, task, args, mux.as_deref());
    }
    // A person who names a stage has decided what to do about the work a
    // cleanup hold was protecting, so the hold's record of it ends. A close
    // does the same inside `close_as_done`, after its fingerprint of the task
    // as read: clearing it here would make `persist_task` see a task changed
    // under it and refuse the close.
    if args.stage.is_some() {
        task.front.held_tip = None;
    }

    // A gate is the one road out of `paused` that answers a *question*
    // rather than a stop — `paused_at` is what tells the two apart, not the
    // stage alone: a `pause` park and a resumed block both land on `paused`
    // too, and neither has a gate to answer. `--stage` is checked first: a
    // person names one to reroute a genuine gate, or a park, on purpose, and it
    // always takes the ordinary road onto the step it names.
    let road = match &args.stage {
        Some(stage) => {
            let pipeline = pipelines.for_task(&task)?;
            let dependents = crate::dispatch::queue_dependents(repo, pipelines, &task)?;
            // A step the task walks past is never written as its stage, so
            // naming one by hand is refused rather than accepted and walked
            // past on the next tick.
            if let Some(why) =
                crate::dispatch::walk_past(pipeline.require_step(stage)?, &task, dependents)
            {
                bail!(
                    "`{stage}` does not run for `{}`: {}. nothing was resumed.",
                    task.front.id,
                    why.refusal()
                );
            }
            ResumeRoad::Step(stage.clone())
        }
        None => resume_road(&task, pipelines)?,
    };
    match road {
        ResumeRoad::Gate {
            gated,
            caught,
            cleared_block,
            destination,
        } => {
            // Only the roads that land on a step need the pipeline: a parked
            // task or one stopped by a failed done hook resumes without it,
            // even when its pipeline is no longer defined.
            let pipeline = pipelines.for_task(&task)?;
            let dependents = crate::dispatch::queue_dependents(repo, pipelines, &task)?;
            let landing =
                crate::dispatch::land_past_hidden(pipeline, &task, destination, dependents);
            let (destination, walked_past) = land_resume(pipeline, &mut task, landing);
            let task = past_the_gate(
                task,
                args,
                &gated,
                caught,
                cleared_block,
                destination,
                walked_past,
            )?;
            // The gate road lands the task on a step a settled lane of its
            // own may already sit on, the same as the other roads out of a
            // stop, and the dispatcher would wait on that lane forever. It
            // frees under the same conditions they do, `blocked` included.
            free_stale_lanes(repo, pipelines, &task);
            Ok(())
        }
        road => back_onto_its_step(repo, pipelines, task, args, road),
    }
}

/// Carry a task stopped on `hook_failed` past the hook that stopped it, without
/// running that hook: `spoolway resume <task> --skip-hook`.
///
/// The failed run is not simply forgotten, as a plain resume forgets it. A
/// forgotten run reads as never started, so the dispatcher's next pass would
/// fire the same hook again and stop the task a second time.
/// [`crate::tracking::skip`] records the event as having exited cleanly
/// instead, which is what the dispatcher's gate waits for before it lets the
/// task through. Only this one event is skipped: a task skipped at `queued`
/// still meets its `started` and `done` hooks, and writes no `tracking: off`.
///
/// At `done` the task goes back to `done`, and the dispatcher's next pass
/// archives it and removes its worktree. At `queued` or `started` the task goes
/// back to `queued`, and the next pass moves it on to its first step: the hook
/// event it skipped is spent, so that hook no longer holds it there.
///
/// Prints what it did; the board's `k` calls [`skip_hook_quietly`] instead,
/// since a line printed under the board lands on top of its frame.
fn skip_hook(repo: &Repo, pipelines: &Pipelines, task: Task, args: &ResumeArgs) -> Result<()> {
    let skipped = skip_hook_quietly(repo, pipelines, task, args.message.as_deref())?;
    let (id, event) = (&skipped.id, &skipped.event);
    println!("skipped the {event} hook for {id}");
    match &skipped.then {
        SkipThen::Archive { ticket: None } => println!("archived {id}"),
        SkipThen::Archive {
            ticket: Some(ticket),
        } => println!("archived {id}; ticket {ticket} left as it was"),
        SkipThen::Start { entry } => println!("{id} goes on to {entry}"),
    }
    Ok(())
}

/// What [`skip_hook_quietly`] did, for its caller to say.
pub(crate) struct HookSkipped {
    pub(crate) id: String,
    /// The hook event skipped: `queued`, `started` or `done`.
    pub(crate) event: String,
    pub(crate) then: SkipThen,
}

/// Where a skip sends its task — see [`skip_then`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SkipThen {
    /// A `done` hook was skipped: the dispatcher's next pass archives the
    /// task. `ticket` is its `ticket:` as stored, `None` when it has none.
    Archive { ticket: Option<String> },
    /// A `queued` or `started` hook was skipped: the task starts on `entry`.
    Start { entry: String },
}

/// Where skipping the hook that stopped `task` on `event` sends it, read the
/// way [`skip_hook_quietly`] reads it, so the board's confirm panel names the
/// same step the skip goes on to.
pub(crate) fn skip_then(
    repo: &Repo,
    pipelines: &Pipelines,
    task: &Task,
    event: &str,
) -> Result<SkipThen> {
    if event == crate::pipeline::DONE {
        let ticket = task.extra_str("ticket");
        return Ok(SkipThen::Archive {
            ticket: (!ticket.is_empty()).then(|| ticket.to_string()),
        });
    }
    let pipeline = pipelines.for_task(task)?;
    let dependents = crate::dispatch::queue_dependents(repo, pipelines, task)?;
    let entry =
        crate::dispatch::land_past_hidden(pipeline, task, pipeline.entry().to_string(), dependents)
            .destination;
    Ok(SkipThen::Start { entry })
}

/// [`skip_hook`] without a word printed: the skip itself, shared by
/// `spoolway resume --skip-hook` and the board's `k`. `message` is the note
/// `-m` appends to the status log line.
pub(crate) fn skip_hook_quietly(
    repo: &Repo,
    pipelines: &Pipelines,
    mut task: Task,
    message: Option<&str>,
) -> Result<HookSkipped> {
    let id = task.front.id.clone();
    let stage = task.stage().to_string();
    if stage != crate::pipeline::HOOK_FAILED {
        // Only a stopped task is offered a plain resume: on any other stage
        // that command refuses too, so the refusal says why instead.
        let instead = match stage.as_str() {
            crate::pipeline::BLOCKED | crate::pipeline::PAUSED => {
                format!("to carry it on from the step it stopped on:\n  spoolway resume {id}")
            }
            crate::pipeline::QUEUED => {
                "it starts on its own when the dispatcher reaches it.".to_string()
            }
            _ => "it is not stopped, so there is nothing to carry on.".to_string(),
        };
        return Err(UsageRefusal(format!(
            "{id} is on `{stage}`, not `hook_failed`, so there is no hook to skip.\n{instead}"
        ))
        .into());
    }
    let Some(event) = task.front.hook_paused.clone() else {
        bail!(
            "task `{id}` is on `hook_failed` but does not record which hook failed, so there \
             is none to skip. run `spoolway resume {id}` to start it again from its step."
        );
    };
    let then = skip_then(repo, pipelines, &task, &event)?;
    let note = message
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| format!(". Note: {m}"))
        .unwrap_or_default();
    let line = match &then {
        SkipThen::Archive { .. } => {
            format!("skipped {event} hook by `spoolway resume --skip-hook`, archiving{note}")
        }
        SkipThen::Start { entry } => format!(
            "skipped {event} hook by `spoolway resume --skip-hook`, moves on to {entry}{note}"
        ),
    };

    let mut seen = std::collections::HashMap::from([(
        task.front.id.clone(),
        crate::dispatch::file_fingerprint(&task),
    )]);
    let stale = || {
        anyhow::anyhow!(
            "task `{id}` changed while its hook was being skipped, so it was not moved. check \
             `spoolway queue show {id}` and run it again if it still applies."
        )
    };
    // A write that would be dropped is found before the record is made: the
    // record is what lets the dispatcher archive or start the task without
    // the hook, so one left behind a task nobody moved would skip a hook the
    // person never skipped.
    if crate::dispatch::write_is_stale(&task, &seen) {
        return Err(stale());
    }
    // Recorded before the stage moves, so the dispatcher never sees the task
    // back on the stage with the failed run still standing.
    crate::tracking::skip(repo, &task, &event)?;
    task.front.hook_error = None;
    task.front.hook_paused = None;
    task.front.parked_by_stop = false;
    task.mark_blocker_cleared();
    match then {
        SkipThen::Archive { .. } => task.set_stage(crate::pipeline::DONE, Some(&line)),
        SkipThen::Start { .. } => task.set_stage_unbanked(crate::pipeline::QUEUED, &line),
    }
    if !crate::dispatch::persist_task(repo, &mut task, &mut seen)? {
        // A change landed between the check above and this write. The task
        // is not on the stage the record was made for, so take it back:
        // `hook_failed` fires nothing, and a forgotten run is what a plain
        // resume expects to find.
        crate::tracking::forget(repo, &task, &event);
        return Err(stale());
    }
    Ok(HookSkipped { id, event, then })
}

/// Close a stopped task as `done` by hand, skipping the steps it has left:
/// `spoolway resume <task> --stage done`, and the `done` row of the board's
/// resume popup.
///
/// A task whose last step can never pass has no way to finish. A plain resume
/// runs that step again, and `spoolway queue unqueue` takes the task
/// out of the queue to start it over, where this closes it as done. Only a
/// person reaches this: [`resume_checked`] refuses `--stage` to every lane, and [`report`]
/// refuses an unblocker's `--pass --stage done`, so no agent can skip work
/// it was sent to do. What is skipped is named in the output and in the
/// Status Log, since a skipped step may be the one that hands work over.
///
/// Only a task on `blocked`, `paused` or `hook_failed` is closed. Every mark of
/// its stop is cleared, as a resume clears it, so a `done` task carries no stop
/// it is no longer in. The task file is written before any lane is touched, for
/// the reason [`restart_with`] gives. Then a lane still working on the task is
/// interrupted and stopped, the way a restart stops one, so no turn goes on
/// spending on a finished task. Its settled lanes, the `done` hook, the
/// teardown, the archive and its dependents are left to the dispatcher, which
/// does each for any task that reaches `done`. `mux` is the backend the lanes
/// are listed and stopped through; with none, there are no lanes to stop.
fn close_as_done(
    repo: &Repo,
    pipelines: &Pipelines,
    mut task: Task,
    args: &ResumeArgs,
    mux: Option<&dyn crate::mux::Mux>,
) -> Result<()> {
    let id = task.front.id.clone();
    let stage = task.stage().to_string();
    if stage == crate::pipeline::DONE {
        bail!("task `{id}` is already `done`, so there is nothing to close.");
    }
    if stage != crate::pipeline::BLOCKED
        && stage != crate::pipeline::PAUSED
        && stage != crate::pipeline::HOOK_FAILED
    {
        bail!(
            "task `{id}` is on `{stage}`, and only a task on `blocked`, `paused` or \
             `hook_failed` can be closed as `done`. to stop it first, run `spoolway queue \
             pause {id}`."
        );
    }
    let pipeline = pipelines.for_task(&task)?;
    let dependents = crate::dispatch::queue_dependents(repo, pipelines, &task)?;
    let skipped = steps_a_close_skips(&task, pipelines, pipeline, dependents);
    let skipped = match skipped.is_empty() {
        true => "none".to_string(),
        false => skipped.join(", "),
    };
    let at = crate::status::stopped_at(&task, pipeline)
        .map(|step| format!(" at `{step}`"))
        .unwrap_or_default();
    let note = args
        .message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| format!(". Note: {m}"))
        .unwrap_or_default();
    let line = format!("resumed from `{stage}`{at} with --stage done; skipped: {skipped}{note}");
    // Listed before the task file is written, as `restart_with` lists them:
    // a backend that cannot list its lanes cannot stop one either, and a
    // close that went ahead regardless would leave a working lane spending
    // on a `done` task without a word.
    let lanes = match mux {
        Some(mux) => task_lanes(
            repo,
            pipelines,
            &task,
            mux.list_lanes().with_context(|| {
                format!(
                    "task `{id}` is not closed: its lanes could not be listed, so a lane \
                     still working on it could not be stopped. check that the `{}` backend \
                     answers, then run it again",
                    mux.name()
                )
            })?,
        ),
        None => Vec::new(),
    };

    let mut seen = std::collections::HashMap::from([(
        task.front.id.clone(),
        crate::dispatch::file_fingerprint(&task),
    )]);

    task.front.held_tip = None;
    task.front.parked_by_stop = false;
    task.front.missing_start_branch = None;
    task.front.paused_at = None;
    task.front.paused_by = None;
    task.front.parked_from = None;
    task.front.blocked_from = None;
    task.front.resume = None;
    task.front.person_resumed = false;
    task.front.restart = None;
    task.front.escalated = false;
    task.front.unblock_laps.clear();
    task.mark_blocker_cleared();
    // A failed hook run is forgotten, as `back_onto_its_step` forgets it, so
    // the `done` hook this close leads to is fired afresh rather than read
    // back as the failure that paused the task.
    task.front.hook_error = None;
    if let Some(hooked) = task.front.hook_paused.take() {
        crate::tracking::forget(repo, &task, &hooked);
    }
    task.set_stage(crate::pipeline::DONE, Some(&line));
    if !crate::dispatch::persist_task(repo, &mut task, &mut seen)? {
        bail!(
            "task `{id}` changed while it was being closed — a report landed first, so it was \
             not closed and no lane was touched. check `spoolway queue show {id}` and run it \
             again if it still applies."
        );
    }
    if let Some(mux) = mux {
        for lane in lanes {
            // Spelled out rather than `is_busy()`, as in `restart_with`: a
            // lane parked on a permission prompt is still spending.
            if !matches!(
                lane.status,
                crate::mux::LaneStatus::Working | crate::mux::LaneStatus::Blocked
            ) {
                continue;
            }
            let _ = mux.interrupt_lane(&lane.name);
            mux.stop_lane(&lane.name, &lane.pane_id).with_context(|| {
                format!(
                    "task `{id}` is closed as `done`, but lane `{}` could not be stopped — \
                     the dispatcher stops every lane of a `done` task when it tears it down",
                    lane.name
                )
            })?;
            println!("  stopped lane `{}`", lane.name);
        }
    }
    println!("{id}: -> {} (skipped: {skipped})", crate::pipeline::DONE);
    Ok(())
}

/// The steps closing `task` as `done` skips: the step a plain resume lands
/// it on, and every step that step's `on_pass` chain runs after it, in that
/// order, leaving out the steps the task walks past anyway.
///
/// Read off the same [`resume_road`] a plain resume takes, so the list names
/// what would have run had the person resumed instead. A road that lands on
/// `blocked`, a caught block, starts from the step it blocked at, which is
/// where clearing it would go; one onto `queued` starts from the entry; and
/// one onto `done` skips nothing. A road that cannot be read, for a step the
/// pipeline no longer has, falls back on [`resume_target`].
fn steps_a_close_skips(
    task: &Task,
    pipelines: &Pipelines,
    pipeline: &Pipeline,
    dependents: usize,
) -> Vec<String> {
    let start = resume_road(task, pipelines)
        .map(|road| road.landing(pipeline, task, dependents))
        .unwrap_or_else(|_| resume_target(task, pipeline));
    let start = match start.as_str() {
        crate::pipeline::BLOCKED => resume_target(task, pipeline),
        crate::pipeline::QUEUED => pipeline.entry().to_string(),
        _ => start,
    };
    let mut skipped: Vec<String> = Vec::new();
    let mut at = pipeline.step(&start);
    // Bounded by the step count, so an `on_pass` cycle ends the walk.
    for _ in 0..pipeline.steps.len() {
        let Some(step) = at else { break };
        if skipped.contains(&step.id) {
            break;
        }
        if step.id != crate::pipeline::BLOCKED
            && crate::dispatch::walk_past(step, task, dependents).is_none()
        {
            skipped.push(step.id.clone());
        }
        at = step.on_pass.as_deref().and_then(|next| pipeline.step(next));
    }
    skipped
}

/// Land a resume on `landing.destination`, counting the arrival of each
/// bounded step it walked past. A resume is a pass, so a `loop:` never turns
/// it aside: the landing step is reached whatever its count.
///
/// A resume that passed nothing writes its target exactly as it always has:
/// it refunds nothing and counts nothing. One that walked past a hidden step
/// is the move the dispatcher's fall-through used to make a tick later.
fn land_resume(
    pipeline: &Pipeline,
    task: &mut Task,
    landing: crate::dispatch::Landing,
) -> (String, Option<String>) {
    if landing.passed.is_empty() {
        return (landing.destination, None);
    }
    spend_walked_past(pipeline, task, &landing);
    let note = landing.note();
    (landing.destination, note)
}

/// Refuse a task whose record is in the archive: it has finished and left the
/// queue, so no lane will ever pick it up.
///
/// [`Repo::task`] reads the archive too, so without this a resume would
/// rewrite the archived record, print success and start nothing. Running the
/// work again is a new task, not a resume. Both of `spoolway queue resume`'s
/// roads reach it: one through [`resume`], the other through
/// [`resume_held_row`].
fn refuse_if_archived(repo: &Repo, task: &Task) -> Result<()> {
    if task.path.starts_with(repo.archive_dir()) {
        bail!(
            "task `{id}` is archived — it finished and left the queue, so there is nothing to \
             resume. to run the work again, queue a new task with `spoolway queue add`.",
            id = task.front.id
        );
    }
    Ok(())
}

/// Refuse to close a task the dispatcher is booting a lane for right now.
///
/// The lane is not listed until its boot returns, so a close in that gap
/// would find nothing to stop. `finish_launch_bookkeeping` then keeps the
/// lane even though its own write was dropped, and the lane is briefed on a
/// task that is already `done` and spends a turn on it. Once the boot has
/// returned, the lane is listed and the close stops it.
fn refuse_if_claimed(repo: &Repo, task: &Task) -> Result<()> {
    if let Some(step) = crate::claim::live(repo).get(task.id()) {
        bail!(
            "task `{id}` is not closed: the dispatcher is starting its `{step}` lane right \
             now, and a lane still starting cannot be stopped yet. run \
             `spoolway resume {id} --stage done` again in a moment; the close then stops \
             that lane.",
            id = task.front.id
        );
    }
    Ok(())
}

/// Refuse a `blocked` task whose unblocker lane is live, or about to be.
///
/// An unattended run staffs `blocked` with a lane that reads why the task
/// stopped and reports its verdict. Resuming the task under it would start a
/// second lane in the same worktree and throw that verdict away. The way to
/// take the task from the unblocker is to pause the task, then resume it with
/// `--stage` naming the step it blocked on: a bare resume of that park puts it
/// back on `blocked` under a second unblocker.
///
/// A task cleanup holds is the exception. The step it stopped on already
/// passed, so naming it would run that step a second time. Two roads lead to
/// `done`. A pause, then a plain resume, keeps the held commit, and teardown
/// still checks that `task/<id>` reaches it. `--stage done` drops the held
/// work, so it is the road only when that is what the person wants; [`resume`]
/// lets it past this refusal and its close stops the unblocker.
///
/// A task the dispatcher has claimed is refused as well. The claim is written
/// before the unblocker's lane exists, and a resume in that gap would move the
/// task off `blocked` just as the dispatcher boots a lane for it. The lane
/// counts whatever its status, so one whose turn ended without a report is
/// refused too: it is still the step's lane until it is paused.
fn refuse_if_unblocker_live(repo: &Repo, pipelines: &Pipelines, task: &Task) -> Result<()> {
    if task.stage() != crate::pipeline::BLOCKED {
        return Ok(());
    }
    let tasks = repo.tasks()?;
    let Some(idx) = tasks.iter().position(|t| t.id() == task.id()) else {
        return Ok(());
    };
    let lanes = crate::mux::backend(repo)?.list_lanes().unwrap_or_default();
    if crate::claim::live(repo).contains_key(task.id())
        || crate::status::live_agent_lane_tasks(repo, &tasks, pipelines, &lanes).contains(&idx)
    {
        if task.front.cleanup_hold {
            bail!(
                "task `{id}` is held at cleanup and has a live unblocker lane — resuming it \
                 now would start a second lane in the same worktree and lose the unblocker's \
                 verdict. to keep the held work and finish, run `spoolway queue pause {id}`, \
                 then `spoolway resume {id}` once the work is back on its task branch. to \
                 drop the held work instead, run `spoolway resume {id} --stage done`: that \
                 stops the unblocker and closes the task without the held commit.",
                id = task.front.id
            );
        }
        let step = pipelines
            .for_task(task)
            .map(|pipeline| resume_target(task, pipeline))
            .unwrap_or_else(|_| "<step>".to_string());
        bail!(
            "task `{id}` is blocked and has a live unblocker lane — resuming it now would \
             start a second lane in the same worktree and lose the unblocker's verdict. to \
             take it from the unblocker, run `spoolway queue pause {id}`, then \
             `spoolway resume {id} --stage {step}`. a resume without `--stage` would put \
             it back on `blocked`.",
            id = task.front.id
        );
    }
    Ok(())
}

/// Refuse a task that is not stopped: one waiting in the queue, or one whose
/// lane is running a pipeline step.
///
/// Resuming a running task rewinds it, and its lane's own later report is then
/// refused. Resuming a queued task with `--stage` would skip the steps in front
/// of the one named. A stage no pipeline defines is left resumable: a pipeline
/// edited while a task sat on a removed step must still be rescued by hand.
fn refuse_if_not_stopped(task: &Task, pipelines: &Pipelines) -> Result<()> {
    let stage = task.stage();
    let running = stage != crate::pipeline::BLOCKED
        && stage != crate::pipeline::PAUSED
        && pipelines
            .for_task(task)
            .is_ok_and(|pipeline| pipeline.step(stage).is_some());
    if stage == crate::pipeline::QUEUED {
        bail!(
            "task `{}` is {stage}, not stopped — it starts on its own when the dispatcher \
             reaches it, so there is nothing to resume.",
            task.front.id
        );
    }
    if running {
        bail!(
            "task `{id}` is {stage}, not stopped — there is nothing to resume. to stop it \
             where it is, run `spoolway queue pause {id}`.",
            id = task.front.id
        );
    }
    Ok(())
}

/// Refuse `resume --stage` while a task in `depends_on` has not finished, that
/// is reached `done` and been archived.
///
/// The dispatcher gates a dependency only on `queued`, so a child sent to a
/// later step by hand would otherwise run and finish ahead of its parent. The
/// check is [`crate::graph::Graph::waiting_on`], the one the dispatcher uses:
/// a dependency that left the queue counts as done only if it is in the
/// archive, so one unqueued back to pending, or misspelled, is refused too.
fn refuse_while_dependencies_unfinished(repo: &Repo, task: &Task) -> Result<()> {
    let tasks = repo.tasks()?;
    let graph = crate::graph::Graph::build(&tasks, &repo.archive_dir());
    let Some(dep) = graph.waiting_on(&task.front.id).into_iter().next() else {
        return Ok(());
    };
    let id = &task.front.id;
    let Some(parent) = tasks.iter().find(|t| t.id() == dep) else {
        bail!(
            "{id} depends on {dep}, which is not a task in the queue or the archive — \
             correct or remove {dep} in {id}'s `depends_on`"
        );
    };
    let state = parent.stage();
    // Only a stopped parent can be resumed; telling a person to resume one
    // that is running or queued would lead to a second refusal.
    let held = [
        crate::pipeline::BLOCKED,
        crate::pipeline::PAUSED,
        crate::pipeline::HOOK_FAILED,
    ];
    let advice = match held.contains(&state) {
        true => format!("resume {dep} first"),
        false => format!("wait for {dep} to finish"),
    };
    // A dependency on `done` is not archived until cleanup and the `done`
    // hook have run; saying only "which is done" would read as a contradiction.
    let state = match state == crate::pipeline::DONE {
        true => "done but not yet cleaned up and archived".to_string(),
        false => state.to_string(),
    };
    bail!("{id} depends on {dep}, which is {state} — {advice}");
}

/// Every road out of a stop but a gate's, once [`resume`] has chosen it.
fn back_onto_its_step(
    repo: &Repo,
    pipelines: &Pipelines,
    mut task: Task,
    args: &ResumeArgs,
    road: ResumeRoad,
) -> Result<()> {
    // A stop's mark is spent by any resume, whoever sends it: left set on a
    // task a person resumed by hand, the next start would find it again —
    // see `crate::status::resume_stop_parked`. Every road below saves.
    task.front.parked_by_stop = false;
    // Whatever stopped it is over once it is sent back. Every road below
    // saves, so the mark lands with the move. A park taken on a blocked task
    // goes back onto `blocked` with its stop still standing, so that road
    // leaves the newest entry unmarked.
    if road.destination() != crate::pipeline::BLOCKED {
        task.mark_blocker_cleared();
    }

    // A `pause` park runs none of `resume_at`'s bookkeeping — see `unpark`.
    // Ahead of the hook stop below, which a park leaves standing.
    if let ResumeRoad::Unpark(step) = &road {
        return unpark(repo, pipelines, task, step.clone());
    }

    // A pause over a start branch that did not exist is answered by sending
    // the task back to `queued`, which `resume_target` already does for a task
    // that never started. The marker only says why it paused, so it goes
    // either way: left set, a later pause would read as this one.
    task.front.missing_start_branch = None;

    // A hook stop is neither a block nor a park: nothing inside the
    // pipeline failed a check, a hook exited non-zero on `queued`, `started`
    // or `done`, or was killed three times in a row without an exit code —
    // see `crate::dispatch::Dispatcher::stop_on_hook_failure`. Forgetting
    // the failed run is always right, whichever road the rest of this
    // function takes, so it happens ahead of everything else — `resume` is
    // the one place a hook stop is ever undone, with or without the hook
    // (`--skip-hook`, see `skip_hook`). For a kill stop this
    // forget is also what resets the kill count, so the hook is fired afresh.
    task.front.hook_error = None;
    if let Some(stage) = task.front.hook_paused.take() {
        crate::tracking::forget(repo, &task, &stage);
    }
    if road == ResumeRoad::HookDone {
        task.set_stage(
            crate::pipeline::DONE,
            Some("hook run forgotten by `spoolway resume`"),
        );
        task.save()?;
        free_stale_lanes(repo, pipelines, &task);
        println!("{}: -> {}", args.task, crate::pipeline::DONE);
        return Ok(());
    }
    if road == ResumeRoad::HeldDone {
        // Back to `done` to run cleanup again. The step the hold names in
        // `blocked_from` already passed, so nothing sends the task to it.
        // The marks of every stop the hold can have met are spent as on the
        // ordinary road: a `pause` taken on the held task leaves
        // `parked_from`, and a lane `escalate_clock` gave up on leaves
        // `escalated`. Left set, a second hold would read as that park, or
        // show on the board as an escalation.
        resume_at(&mut task, crate::pipeline::DONE);
        task.front.paused_at = None;
        task.front.paused_by = None;
        task.front.parked_from = None;
        task.front.escalated = false;
        task.front.unblock_laps.clear();
        let message = args
            .message
            .clone()
            .unwrap_or_else(|| "unblocked by hand".to_string());
        task.set_stage(crate::pipeline::DONE, Some(&message));
        task.save()?;
        println!("{}: -> {}", args.task, crate::pipeline::DONE);
        return Ok(());
    }

    // Lands past the steps this task does not run. `queued` is not a step,
    // so a task that never started lands as it is.
    let pipeline = pipelines.for_task(&task)?;
    let dependents = crate::dispatch::queue_dependents(repo, pipelines, &task)?;
    let landing = crate::dispatch::land_past_hidden(
        pipeline,
        &task,
        road.destination().to_string(),
        dependents,
    );
    let target = landing.destination.clone();

    // A park off `queued` itself lands here too — `park` records no
    // `parked_from` for it — and it is the same kind of round trip as
    // `unpark`'s: the task never left `queued`, so sending it back is not a
    // lap of anything the pipeline routed. `queued` is also not a step any
    // pipeline declares, so `resume_at` and `set_stage` below — built for a
    // real step's `on_pass`/loop bookkeeping — are the wrong road for it
    // regardless.
    if road == ResumeRoad::Queued {
        task.front.paused_at = None;
        task.front.paused_by = None;
        task.set_stage_unbanked(crate::pipeline::QUEUED, "put back from the board");
        task.save()?;
        free_stale_lanes(repo, pipelines, &task);
        println!("{}: -> {target}", args.task);
        return Ok(());
    }

    let message = args
        .message
        .clone()
        .unwrap_or_else(|| "unblocked by hand".to_string());
    // A person's resume of a task held on `blocked` is a road out of it like
    // the unblocker's pass: the counts that stopped it start again, so the
    // step it goes back to is not walked straight into a spent limit. The
    // unblocker laps end wherever a person steps in, so the resume starts
    // them from zero.
    if task.front.stage == crate::pipeline::BLOCKED {
        task.reset_loop_counts();
    }
    task.front.unblock_laps.clear();
    let (target, walked_past) = land_resume(pipeline, &mut task, landing);
    resume_at(&mut task, &target);
    // After `resume_at`, which clears it: this lane is told a person cleared
    // its block, not that an unblocker ran.
    task.front.person_resumed = true;
    // Whatever gate it was waiting on, it is not waiting on it here any more.
    task.front.paused_at = None;
    task.front.paused_by = None;
    // A `--stage` reroute past a park leaves this ordinary road instead of
    // `unpark`'s, but the park is answered all the same — left set, this
    // would still name the step on a later, ordinary retry, and
    // `finish_launch_bookkeeping` would read that retry as a continued park rather than what it is.
    task.front.parked_from = None;
    task.front.escalated = false;
    let arrival = crate::dispatch::with_walk_note(Some(&message), walked_past);
    task.set_stage(&target, arrival.as_deref());
    task.save()?;

    free_stale_lanes(repo, pipelines, &task);

    println!("{}: -> {target}", args.task);
    Ok(())
}

/// Put a `parked_from` task back on the step it never left — the road
/// `back_onto_its_step` takes instead of `resume_at` when nothing actually
/// failed a check: a person's own keypress or Escape, or a lane
/// `escalate_clock` gave up on. One code path either way in: the `(next)`
/// row of the board's `r` picker calls this same `resume` with no `--stage`
/// of its own, the same as a bare `spoolway resume <task>` does, and
/// [`resume_road`] is what finds `parked_from` and sends it here.
///
/// `parked_from` (and `escalated` beside it) are left in the task file rather
/// than cleared here — the launch that actually continues this step is what
/// learns whether a session was there to carry, and `finish_launch_bookkeeping`
/// in `src/dispatch.rs` is what spends both once that answer is known, the
/// same moment it spends `resume`.
fn unpark(repo: &Repo, pipelines: &Pipelines, mut task: Task, step: String) -> Result<()> {
    // On a step that declares `session: true` a continuing lane picks up its
    // own session rather than opening a fresh one; any other step opens
    // fresh. Either way it is the same one-shot flag a real resume sets, so
    // the launch cannot tell a park from a block apart any other way.
    task.front.resume = Some(step.clone());
    task.set_stage_unbanked(&step, "put back from the board");
    task.save()?;

    free_stale_lanes(repo, pipelines, &task);

    println!("{}: -> {step}", task.front.id);
    Ok(())
}

/// The settled lane on the step a resume sends this task to, closed, so the
/// dispatcher does not mistake one left over from before a stop for a lane
/// still waiting on an answer — the task would wait on it forever and no fresh
/// lane would ever start. Shared by `back_onto_its_step`, `unpark` and the gate
/// road in `resume_checked`, the roads that put a task back on a step a lane of
/// its own might already be sitting settled on.
///
/// Only that one lane. The task's other lanes belong to steps it has already
/// run, and each stays open, idle, until the task is done; closing them here
/// would throw away the very screen a person resumed the task to read. A
/// resume that sends the task somewhere with no lane yet closes nothing.
///
/// Only a lane working in this project's directories — the same ownership
/// rules a pass applies. A busy one is left alone: work that is genuinely
/// running is the dispatcher's to watch, not ours to kill.
fn free_stale_lanes(repo: &Repo, pipelines: &Pipelines, task: &Task) {
    let Ok(mux) = crate::mux::backend(repo) else {
        return;
    };
    if let Ok(lanes) = mux.list_lanes() {
        let step_ids = pipelines.all_step_ids();
        for lane in task_lanes(repo, pipelines, task, lanes) {
            let on_the_resumed_step = crate::mux::parse_lane_name(&lane.name, &step_ids)
                .is_some_and(|(step, _)| step == task.stage());
            if on_the_resumed_step && lane.status.is_settled() {
                let _ = mux.stop_lane(&lane.name, &lane.pane_id);
                println!("  freed stale lane `{}`", lane.name);
            }
        }
    }
}

/// The lanes in `lanes` that belong to `task`: named for it, and working in
/// this project's directories. The one ownership rule `free_stale_lanes` and
/// `spoolway restart` share, so a lane one of them would end is a lane the
/// other would too.
fn task_lanes(
    repo: &Repo,
    pipelines: &Pipelines,
    task: &Task,
    lanes: Vec<crate::mux::Lane>,
) -> Vec<crate::mux::Lane> {
    let step_ids = pipelines.all_step_ids();
    lanes
        .into_iter()
        .filter(|lane| {
            let ours =
                lane.cwd == repo.root || Some(&lane.cwd) == task.front.worktree_path.as_ref();
            let this_task = crate::mux::parse_lane_name(&lane.name, &step_ids).is_some()
                && crate::mux::lane_of_task(&lane.name, task);
            ours && this_task
        })
        .collect()
}

/// The step `spoolway restart` starts over for `task`, or the reason there is
/// none.
///
/// A running task is on its step. A task on `blocked` or `paused` is held
/// *off* the step it stopped on, and the step is read the way a resume reads
/// it: a park's `parked_from`, a gate's `paused_at`, otherwise
/// [`resume_target`]. A task that never started has no step to start over,
/// and neither has one held by a hook, whose stop is on `queued` or `done`.
/// A task held at cleanup has none either: every step passed, and a resume
/// sends it to `done`. A step that runs a command is found like any other:
/// it holds no conversation, but it can be stopped and run again.
///
/// `pub(crate)` for the board's `restart`, which opens its panel only where
/// this finds a step, so the panel never offers a restart this would refuse.
pub(crate) fn restart_step(task: &Task, pipeline: &Pipeline) -> Result<String> {
    let id = &task.front.id;
    let stage = task.stage();
    if stage == crate::pipeline::QUEUED {
        bail!(
            "task `{id}` is {stage}, so no step has started — it starts on its own when the \
             dispatcher reaches it. to hold it back, run `spoolway queue pause {id}`."
        );
    }
    if task.front.hook_paused.is_some() {
        bail!(
            "task `{id}` is held by a hook, not on a step — run `spoolway resume {id}` to \
             forget the hook run."
        );
    }
    // Cleanup held the task after every step passed, so no step is left to run
    // again, and the step `resume_target` would name is one that already did.
    if task.front.cleanup_hold {
        bail!(
            "task `{id}` is held at cleanup, after every step passed, so a restart has no \
             step to start over. run `spoolway resume {id}` to finish it."
        );
    }
    // `resume_target` answers a stopped step the pipeline dropped with its
    // entry, and starting the entry over would run every step that already
    // passed again. A restart takes no `--stage`, so the refusal sends the
    // person to the resume that does. A task the dispatcher parked for the
    // same reason names the lost step in `paused_at`, and gets the same
    // refusal rather than the generic one below.
    let lost = |missing: &str| {
        anyhow::anyhow!(
            "task `{id}` stopped at `{missing}`, which pipeline `{}` no longer defines, so a \
             restart has no step to start over. send it to a step that exists:\n  spoolway \
             resume {id} --stage <step>",
            pipeline.name
        )
    };
    let stopped_step = || -> Result<String> {
        match stranded_step(task, pipeline) {
            Some(missing) => Err(lost(&missing)),
            None => Ok(resume_target(task, pipeline)),
        }
    };
    let step = match stage {
        crate::pipeline::PAUSED => match task
            .front
            .parked_from
            .clone()
            .or_else(|| task.front.paused_at.clone())
        {
            Some(step) if !is_stage_word(&step) && pipeline.step(&step).is_none() => {
                return Err(lost(&step));
            }
            Some(step) => step,
            None => stopped_step()?,
        },
        crate::pipeline::BLOCKED => stopped_step()?,
        running => running.to_string(),
    };
    if step == crate::pipeline::QUEUED {
        bail!(
            "task `{id}` is {stage} but never started a step, so there is no conversation to \
             start over — run `spoolway resume {id}` to put it back."
        );
    }
    // `done` is a reserved stage no pipeline declares, so it must be told apart
    // from a step that was removed from the pipeline before the lookup below
    // calls a finished task undefined.
    if step == crate::pipeline::DONE {
        bail!(
            "task `{id}` is {step}, which has finished — there is no step left to start \
             over. a finished task cannot run again; queue a new task with `spoolway queue \
             add`."
        );
    }
    if pipeline.step(&step).is_none() {
        bail!(
            "task `{id}` is on `{step}`, which pipeline `{}` does not define — run \
             `spoolway resume {id} --stage <step>` to send it to one that exists.",
            pipeline.name
        );
    }
    Ok(step)
}

/// Start the step a task is on over with a fresh conversation: the road onto a
/// step that ends the step's session rather than continuing it. A step that
/// runs a command has no conversation, so there the command is stopped and
/// the step runs again from the start.
///
/// On a step that declares `session: true`, every other road back onto it
/// continues the conversation the step already has, so a conversation that is
/// itself the problem is walked back into by a resume and by the next retry
/// alike. Any other step opens fresh on a resume anyway. On a step that holds a
/// conversation, this writes `restart:` for the dispatcher's next launch of
/// the step to read. Either way it sends the task back to the step it was
/// already on.
///
/// Whatever lane the task owns is ended first, [`restart_with`] explains how.
/// The worktree is left exactly as it is.
///
/// With `--step`, the restart happens only if the task is on that step now.
/// A restart typed a moment late would otherwise start whatever step the task
/// had just moved to.
pub fn restart(
    repo: &Repo,
    pipelines: &Pipelines,
    args: &RestartArgs,
    from_step: Option<&str>,
) -> Result<()> {
    refuse_from_lane(repo, &refusal::RESTART, from_step.is_some(), from_step)?;
    let mux = crate::mux::backend(repo)?;
    restart_with(repo, pipelines, args, mux.as_ref())
}

/// [`restart`] over the backend it is handed.
///
/// The task file is written before any lane is touched. A dispatcher pass
/// lists lanes and reads tasks, and one that landed between a teardown and a
/// later write would see the task on its step with no lane and relaunch it
/// from a snapshot that has no `restart:`, carrying the very conversation
/// being abandoned. Written first, a pass that still sees the old lane working
/// leaves it alone, and one that sees it gone reads `restart:` and opens
/// fresh. The same order is `status::interrupt_for_stop`'s: park, then abort.
///
/// The write goes through [`crate::dispatch::persist_task`], which refuses it
/// when the task file changed since it was read. A lane's `spoolway report`
/// landing in that gap is the newer fact, and overwriting it would put the
/// task back on a step the report has already moved it off. So this refuses and
/// says so, with every lane still as it was, instead of printing a restart that
/// did not happen.
///
/// Then the lane on the restarted step is ended, and the lane on the step the
/// task stands on when that is another one, such as a blocked task's
/// unblocker: one that is mid-turn or waiting on a prompt is interrupted
/// first, and both are stopped. The task's lanes on steps it has already run
/// are kept, as a resume keeps them, until the task is done. Stopping is not
/// conditioned on `resident_while_waiting()`, the way an escalation's teardown
/// is: under a backend that keeps a stopped pane, the pane holds the very
/// conversation being discarded, and keeping it would leave a second session
/// running on the same task.
///
/// A command step goes the same road with three differences. No `restart:` is
/// written, since there is no conversation for it to name. A running command
/// is stopped by [`crate::command_step::Runs::stop_in_place`] before the write,
/// which keeps the run reading as running until the write has cleared it. The
/// write would stop it too, but only by clearing the run first and then
/// waiting for the group, and a dispatcher pass landing in that wait would see
/// a step with nothing running and start the next run beside the dying one.
/// Nor does a pass between the stop and the write see the run interrupted,
/// which would count a kill against the command and start it again.
/// The task is not parked meanwhile: a task on `paused` is announced to the
/// issue tracker as paused, for a restart that is not a pause. The stop is
/// preceded by the same staleness check [`crate::dispatch::persist_task`]
/// makes, so a report that landed first leaves the command running. And the
/// run's elapsed time and pane are read before anything is touched, because
/// stopping the run removes the first, and the pane is closed only once the
/// restart is written, so a refused restart leaves the pane as it was.
pub(crate) fn restart_with(
    repo: &Repo,
    pipelines: &Pipelines,
    args: &RestartArgs,
    mux: &dyn crate::mux::Mux,
) -> Result<()> {
    let mut task = repo.task(&args.task)?;
    let pipeline = pipelines.for_task(&task)?;
    let step = restart_step(&task, pipeline)?;
    if let Some(wanted) = args.step.as_deref()
        && wanted != step
    {
        bail!(
            "{id} is on `{step}` now, not `{wanted}`; nothing was restarted. run \
             `spoolway restart {id} --step {step}` to restart `{step}`, or look at it first \
             with `spoolway queue route {id}`.",
            id = args.task
        );
    }
    let mut seen = std::collections::HashMap::from([(
        task.front.id.clone(),
        crate::dispatch::file_fingerprint(&task),
    )]);

    // Read before the lane goes: the dispatcher's own record of it is dropped
    // once the lane is gone, and the ledger is what outlives that.
    let on_command = pipeline
        .step(&step)
        .is_some_and(|declared| declared.kind() == crate::pipeline::StepKind::Command);
    let session = (!on_command)
        .then(|| abandoned_session(repo, &step, &task))
        .flatten();
    let runs = crate::command_step::Runs::new(&repo.commands_dir());
    let run_key = crate::command_step::Runs::key(&step, task.id());
    let stopped_run = (on_command
        && runs.state(&run_key) == crate::command_step::RunState::Running)
        .then(|| runs.elapsed(&run_key).unwrap_or_default());
    let old_pane = if on_command {
        runs.pane(&run_key)
    } else {
        None
    };
    let step_ids = pipelines.all_step_ids();
    let lanes: Vec<_> = task_lanes(repo, pipelines, &task, mux.list_lanes()?)
        .into_iter()
        .filter(|lane| {
            crate::mux::parse_lane_name(&lane.name, &step_ids)
                .is_some_and(|(on, _)| on == step || on == task.stage())
        })
        .collect();

    // A stop's marks are spent by a restart as by a resume: left set, they
    // would describe a stop the task is no longer in.
    task.front.parked_by_stop = false;
    task.front.missing_start_branch = None;
    task.front.paused_at = None;
    task.front.paused_by = None;
    task.front.parked_from = None;
    // The unblocker's own restart stays on `blocked`, so the block is still
    // standing: `blocked_from` is the only record of where a pass from it
    // goes, and `## Blocker` is what the fresh unblocker session reads. Cleared,
    // `resume_target` falls back to the last report's step, which after an
    // unblocker's own report is `blocked` and skipped, so to the pipeline's
    // entry, and the steps already passed run again. Marking the entries past
    // would tell that session the very block it was started for is over. Any
    // other step is a fresh run of the step itself, which has no block to keep.
    if step != crate::pipeline::BLOCKED {
        task.mark_blocker_cleared();
        task.front.blocked_from = None;
        // Both describe an unblocker's pass, which this fresh run supersedes.
        task.front.held_pass_to = None;
        task.front.unblocked_from = None;
    }
    task.front.escalated = false;
    // `restart` supersedes `resume`: both set would name a continuation and an
    // abandonment for the same launch.
    task.front.resume = None;
    // Leaving `blocked` starts the loop counts again, as a resume does, so the
    // step is not walked straight into the limit that stopped it. The
    // unblocker laps end here too: a restart is a person stepping in.
    if task.front.stage == crate::pipeline::BLOCKED {
        task.reset_loop_counts();
    }
    task.front.unblock_laps.clear();
    task.front.restart = (!on_command).then(|| step.clone());
    let fresh = if on_command { "run" } else { "session" };
    let message = args
        .message
        .clone()
        .unwrap_or_else(|| format!("restarted by hand — fresh {fresh}"));
    let refused = || {
        anyhow::anyhow!(
            "task `{}` changed while the restart was being written — a report landed first, so \
             the restart was not written and no lane was touched. check `spoolway queue show {}` \
             and run it again if it still applies.",
            args.task,
            args.task
        )
    };
    if stopped_run.is_some() {
        // Checked before the command is touched, so a restart refused for a
        // report that landed first leaves it running. The write below checks
        // again under the task lock, and a change between the two leaves the
        // command stopped, which its message says.
        if crate::dispatch::write_is_stale(&task, &seen) {
            return Err(refused());
        }
    }
    // Held to the end of this function, so the run reads as running until the
    // write below has cleared it. A refused write lets it go with the error,
    // and the stopped run then reads as interrupted, as any killed run does.
    let _stopping = stopped_run.map(|_| runs.stop_in_place(&run_key));
    task.set_stage_unbanked(&step, &message);
    if !crate::dispatch::persist_task(repo, &mut task, &mut seen)? {
        if stopped_run.is_some() {
            bail!(
                "the command `{step}` of task `{}` was stopped, but the task changed before the \
                 restart could be written, so it was not. check `spoolway queue show {}` and \
                 run `spoolway restart {}` again if it still applies.",
                args.task,
                args.task,
                args.task
            );
        }
        return Err(refused());
    }

    // The pane the old run landed in would otherwise sit beside the new run's.
    // Only the pane is closed: its record is left for the dispatcher's next
    // start of the step, which closes and forgets whatever pane it finds
    // recorded. Forgetting it here as well would race that start, which may
    // have recorded the new run's pane over the old one between a read and the
    // removal, and the new run's pane would go untracked.
    if let Some(pane) = &old_pane {
        let _ = mux.close_pane(pane);
    }
    if let Some(ran) = stopped_run {
        println!(
            "  stopped command `{step}` ({})",
            crate::status::human_secs(ran.as_secs() as i64)
        );
    }
    for lane in lanes {
        // Spelled out rather than `is_busy()`, as in the dispatcher's own
        // teardown: a lane parked on a permission prompt is still spending.
        if matches!(
            lane.status,
            crate::mux::LaneStatus::Working | crate::mux::LaneStatus::Blocked
        ) {
            let _ = mux.interrupt_lane(&lane.name);
        }
        mux.stop_lane(&lane.name, &lane.pane_id).with_context(|| {
            format!(
                "the restart is written, but lane `{}` could not be stopped — run \
                 `spoolway restart {}` again to stop it",
                lane.name, args.task
            )
        })?;
        println!("  tore down lane `{}`", lane.name);
    }
    if let Some(session) = &session {
        println!("  session {}", session.describe());
    }
    println!("{}: -> {step} (fresh {fresh})", args.task);
    Ok(())
}

/// The conversation a restart of `step` on `task` throws away, if one is on
/// record.
///
/// Shared by `spoolway restart`'s own report and the board's `restart` panel,
/// so the session a person confirms is the one the command says it abandoned.
pub(crate) fn abandoned_session(repo: &Repo, step: &str, task: &Task) -> Option<AbandonedSession> {
    let ledger =
        crate::usage::LedgerTotals::read_at(&crate::usage::ledger_path(repo)).unwrap_or_default();
    let lane = crate::mux::lane_name(step, task);
    let key = crate::mux::run_key(step, task.id());
    let (_, session) = crate::dispatch::lane_session_in(repo, &ledger, &lane, &key)?;
    let banked = ledger.sessions().contains_key(&session);
    Some(AbandonedSession {
        id: session,
        banked,
    })
}

/// See [`abandoned_session`].
pub(crate) struct AbandonedSession {
    /// The session id in full.
    pub(crate) id: String,
    /// Whether the usage ledger already holds this session, so what it spent
    /// is counted even though the conversation is gone.
    pub(crate) banked: bool,
}

impl AbandonedSession {
    /// `32b0d7bd — abandoned, already banked`: the id cut to its first
    /// eight characters, and `already banked` only when the ledger holds it.
    pub(crate) fn describe(&self) -> String {
        format!(
            "{} — abandoned{}",
            self.id.chars().take(8).collect::<String>(),
            if self.banked { ", already banked" } else { "" }
        )
    }
}

/// The person's half of a gate: let a paused task past its gated step, or send
/// it back round.
///
/// This is the answer `crate::pipeline::Step::gate` waits for. The task's work
/// is done and committed — a gated lane reports like any other, and its report
/// went through [`report`] in full — so nothing here runs, rebuilds or checks
/// anything. All that is left is the routing decision the pass was not allowed
/// to take on its own, which [`resume_road`] has already made.
///
/// Returns the task as saved, so the caller can free the lane left on the step
/// it was sent to.
fn past_the_gate(
    mut task: Task,
    args: &ResumeArgs,
    gated: &str,
    caught: Option<Caught>,
    cleared_block: bool,
    destination: String,
    walked_past: Option<String>,
) -> Result<Task> {
    // A held unblocker pass kept `blocked_from` for this resume to read — see
    // `route`'s `held_here`. Letting it go is the resume an unheld pass from
    // `blocked` makes there, so it clears the field the same way; left
    // standing, it would read as a caught block at that step's next gate.
    if cleared_block || held_unblocker_pass(&task, gated) {
        resume_at(&mut task, &destination);
        // An unblocker's pause leaves the task on this road, so it is the one
        // a person's answer to a paused block almost always takes. After
        // `resume_at`, which clears the mark. Not for a released unblocker
        // pass: there the unblocker cleared the block, its work is the entry
        // the lane should read, and the person only opened the gate.
        task.front.person_resumed = cleared_block;
    }
    // A person answering the gate is stepping in, so the unblocker laps start
    // from zero. `route` counts a pass before `gate_at: blocked` holds it,
    // which means a held pass has already used one lap by the time it gets
    // here.
    task.front.unblock_laps.clear();
    // A gate can sit over a caught block, whose entry is over once a person
    // answers. Answered onto `blocked` itself, the stop is still standing.
    if destination != crate::pipeline::BLOCKED {
        task.mark_blocker_cleared();
    }

    // `blocked_from` naming `gated` stops describing where this task is
    // stopped the moment it moves anywhere but `blocked` itself — left
    // standing, it would outlive this answer and read as a caught block the
    // next time this same step is gated and passes cleanly (review finding
    // 4). Only a destination of `blocked` itself still needs it; `resume_at`,
    // for `cleared_block`, already clears it on its own road.
    if destination != crate::pipeline::BLOCKED && task.front.blocked_from.as_deref() == Some(gated)
    {
        task.front.blocked_from = None;
    }

    let note = args.message.clone().unwrap_or_else(|| match cleared_block {
        true => format!("block cleared by hand; nothing was done at `{gated}`"),
        false => format!("`{gated}` released at the gate"),
    });

    task.front.paused_at = None;
    task.front.paused_by = None;
    let arrival = crate::dispatch::with_walk_note(Some(&note), walked_past);
    task.set_stage(&destination, arrival.as_deref());
    task.save()?;

    // A cleared block usually lands on `gated` itself, and the plain
    // `{gated} --resume--> {destination}` phrasing below would then print a
    // step arrowing to itself, reading like a pass that ran and landed
    // nowhere rather than a block being cleared. When the task walks past
    // `gated`, `destination` is a later step; the Status Log names the walk,
    // and this line still says only that the block was cleared.
    if cleared_block {
        println!("{}: {gated}: block cleared by hand", args.task);
    } else {
        // `resume` rather than `outcome`'s own `pass`: this names the
        // person's answer, while the label retains the outcome the schedule
        // caught. A plain gated pass still reads as it always has.
        let label = match caught {
            Some(Caught::Blocked) => format!("{gated} {}", crate::pipeline::BLOCKED),
            Some(Caught::Fail) => format!("{gated} failed"),
            _ => gated.to_string(),
        };
        println!("{}: {label} --resume--> {destination}", args.task);
    }
    Ok(task)
}

/// A task id from the argument, or from the environment every lane is given.
///
/// `report` is meant to run from inside a lane, so it cannot refuse a lane
/// environment wholesale the way `resume` and `queue add` do. But a `--task`
/// that names a *different* task than `SPOOLWAY_TASK` is a lane reporting on a
/// sibling's step — crediting it with a pass that never ran there (review
/// finding 10) — and is refused here, the same class of refusal as
/// [`crate::commands::refuse_from_lane`].
///
/// Whatever the id's source, it is run through [`crate::config::check_task_id`]
/// before it is handed on: `--task ../../other/queue/x` would otherwise be
/// joined into a path and the file outside the queue read and rewritten.
fn resolve_task_id(explicit: Option<&str>) -> Result<String> {
    let from_env = crate::platform::env_var(TASK_ENV)
        .ok()
        .filter(|v| !v.is_empty());
    let id = match (explicit, from_env.as_deref()) {
        (Some(explicit), Some(env)) if explicit != env => bail!(
            "this lane was started for `{env}`, but `--task {explicit}` names another task — \
             a lane may only report on its own task. ask the person watching the board."
        ),
        (Some(explicit), _) => explicit.to_string(),
        (None, Some(env)) => env.to_string(),
        (None, None) => {
            bail!("no task given and ${TASK_ENV} is not set — pass the task id explicitly")
        }
    };
    crate::config::check_task_id(&id)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::testutil::*;

    /// `abandoned_session` says `banked` from the ledger's totals. Checked
    /// against the full list in both cases: the lane's session on the ledger,
    /// and the lane's session known only from its record.
    #[test]
    fn an_abandoned_session_is_banked_exactly_when_the_ledger_holds_a_line_for_it() {
        let (repo, _root_guard) = fixture("abandoned-banked");
        add(&repo, "login", &[]);
        let task = queued(&repo, "login");
        let (lane, key) = (
            crate::mux::lane_name("implement", &task),
            crate::mux::run_key("implement", task.id()),
        );
        let line = crate::usage::Entry {
            task: "login".into(),
            step: "implement".into(),
            session: "abandoned-1".into(),
            ..crate::usage::Entry::neutral()
        };
        // The lane's record names the session; the ledger does not hold it yet.
        let known = crate::usage::LedgerTotals::from_entries([&line]);
        let record = crate::dispatch::LaneRecord::readopted(&repo, &lane, 0, &known);
        crate::dispatch::save_lane_records(&repo, &[(lane.clone(), record)].into()).unwrap();

        for banked in [false, true] {
            if banked {
                crate::usage::append(&repo, &line).unwrap();
            }
            let abandoned = abandoned_session(&repo, "implement", &task).expect("a session");
            let in_full_list = crate::usage::read(&repo)
                .unwrap()
                .iter()
                .any(|entry| entry.session == abandoned.id);
            assert_eq!(abandoned.id, "abandoned-1", "{key}");
            assert_eq!(abandoned.banked, in_full_list);
            assert_eq!(abandoned.banked, banked);
        }
    }

    /// Every choice a stop offers is printed key first, then the command
    /// that does the same thing, and no offered choice lacks a key —
    /// acceptance criterion 3, checked against the exact three lines a
    /// pause no gate made prints into the pane it just parked.
    #[test]
    fn stop_choices_prints_every_action_key_first() {
        let choices = stop_choices("confirm-dialog", "confirm-dialog · look");
        assert_eq!(
            choices,
            "\n\n  resume         [r]   spoolway resume confirm-dialog\n  \
             open the pane  [o]   spoolway lane 'confirm-dialog · look' --attach\n  \
             park it        [p]   spoolway queue pause confirm-dialog"
        );
        for line in choices.lines().filter(|l| l.contains("spoolway")) {
            assert!(
                line.trim_start().starts_with(char::is_alphabetic) && line.contains('['),
                "{line}"
            );
        }
    }

    /// The rule that decides whether leftovers in a worktree are work to rescue
    /// or residue to leave alone.
    ///
    /// Found end to end: a lane that had committed its work properly also left a
    /// `Cargo.lock` a test run generated, the backstop swept it into a commit,
    /// and the reviewer failed the change for touching a file the task's
    /// non-goals forbade — round after round, with nothing downstream able to
    /// break the loop.
    #[test]
    fn only_a_lane_that_committed_nothing_gets_its_worktree_committed_for_it() {
        // Committed something: whatever is left is residue.
        assert!(lane_committed("aaa111", "bbb222"));
        // Committed nothing all turn: this is the whole of its work.
        assert!(!lane_committed("aaa111", "aaa111"));
        // Nobody recorded where the branch started — commit, rather than risk
        // discarding a turn's work on a guess.
        assert!(!lane_committed("", "aaa111"));
    }

    /// The one behaviour spoolway takes on around git, end to end: an
    /// uncommitted worktree, and a commit whose subject says which task and
    /// which step left it there.
    ///
    /// The message shape is part of the contract, not decoration. A stacked pull
    /// request is read by a person, and `wip(<task>): <step>` is what tells them
    /// which commits the pipeline wrote from the ones a lane meant.
    #[test]
    fn a_settling_step_has_its_leftovers_committed_as_wip() {
        let (repo, _root_guard) = fixture("auto-commit");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "T"]);
        std::fs::write(repo.root.join("seed"), "seed").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "seed"]);
        let head = crate::repo::run(&repo.root, "git", &["rev-parse", "HEAD"]).unwrap();
        let head = head.trim().to_string();

        std::fs::write(repo.root.join("work"), "what the lane did").unwrap();
        let outcome = auto_commit(&repo, &repo.root, &head, "task-1", "implement");
        assert!(matches!(outcome, AutoCommit::Committed(_)), "{outcome:?}");
        assert!(
            outcome.note().unwrap().contains("committed 1 file"),
            "{outcome:?}"
        );

        let subject = crate::repo::run(&repo.root, "git", &["log", "-1", "--format=%s"]).unwrap();
        assert_eq!(subject.trim(), "wip(task-1): implement");

        // Nothing left to pick up, so nothing to report.
        let head = crate::repo::run(&repo.root, "git", &["rev-parse", "HEAD"]).unwrap();
        assert!(matches!(
            auto_commit(&repo, &repo.root, head.trim(), "task-1", "review"),
            AutoCommit::Clean
        ));
    }

    /// A lane may only report on its own task. `cargo test` runs inside a real
    /// lane's own environment, so `SPOOLWAY_TASK` is already set to *that*
    /// lane's task when `report()` runs from a test using a fixture id —
    /// standing in here for a lane at `implement` for `stuck` that calls
    /// `spoolway report --task task-1 --pass` to credit a sibling with a step
    /// that never ran on it (review finding 10). The report is refused
    /// outright, and nothing about `task-1` moves.
    #[test]
    fn a_report_is_refused_when_task_differs_from_spoolway_task() {
        let (repo, _root_guard) = fixture("report-wrong-task");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "task-1", &[]);
        let mut task = queued(&repo, "task-1");
        task.set_stage("implement", None);
        task.save().unwrap();

        // Thread-local, not `set_test_env`: `SPOOLWAY_TASK` is read on every
        // `report()` call, in a module whose own tests call `report()` from
        // dozens of other threads at once — a process-global set here would
        // hand a neighbour's call a task id it never asked for. See
        // `crate::platform::env_var`.
        let err = crate::platform::test_env::with_env(TASK_ENV, "stuck", || {
            report(
                &repo,
                &Pipelines::builtin(),
                &ReportArgs {
                    task: Some("task-1".into()),
                    stage: None,
                    pass: true,
                    fail: false,
                    block: false,
                    pause: false,
                    message: None,
                    handoff: vec![],
                },
                None,
            )
        })
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("stuck") && err.contains("task-1"), "{err}");

        // And `task-1` is exactly where it was: still at `implement`, no
        // report recorded.
        let task = queued(&repo, "task-1");
        assert_eq!(task.stage(), "implement");
        assert!(task.front.last_report.is_none());
    }

    /// Off, the residue is still named — the point of the setting is to stop
    /// spoolway writing history, not to stop it telling you what is there.
    #[test]
    fn auto_commit_off_reports_the_leftovers_and_commits_nothing() {
        let (mut repo, _root_guard) = fixture("auto-commit-off");
        repo.config.dispatch.auto_commit = false;
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "T"]);
        std::fs::write(repo.root.join("seed"), "seed").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "seed"]);
        let head = crate::repo::run(&repo.root, "git", &["rev-parse", "HEAD"]).unwrap();

        // A tracked file changed is work: held, not swept.
        std::fs::write(repo.root.join("seed"), "what the lane did").unwrap();
        let outcome = auto_commit(&repo, &repo.root, head.trim(), "task-1", "implement");
        assert!(outcome.is_unrecorded(), "{outcome:?}");
        let note = outcome
            .note()
            .expect("the leftovers are still worth naming");
        assert!(note.contains("auto_commit` is off"), "{note}");

        // Untracked leftovers alone are residue — lifecycle review finding
        // 4: a lockfile or a build artefact must not hold a finished task at
        // `blocked` with the backstop off, any more than it does with it on.
        std::fs::write(repo.root.join("seed"), "seed").unwrap();
        std::fs::write(repo.root.join("work.lock"), "generated").unwrap();
        let outcome = auto_commit(&repo, &repo.root, head.trim(), "task-1", "implement");
        assert!(!outcome.is_unrecorded(), "{outcome:?}");
        assert!(
            outcome
                .note()
                .is_some_and(|n| n.contains("untracked") && n.contains("auto_commit` is off")),
            "{outcome:?}"
        );
        assert_eq!(
            crate::repo::run(&repo.root, "git", &["rev-parse", "HEAD"])
                .unwrap()
                .trim(),
            head.trim(),
            "nothing should have been committed"
        );
    }

    /// The verdict a lane reports has to survive until the dispatcher banks
    /// that lane's usage, and the two run in different processes — so the task
    /// file is the only channel between them.
    ///
    /// Stored with the step it belongs to, because a lane that dies without
    /// reporting must be banked as having *no* outcome rather than inheriting
    /// the previous step's. A silent death recorded as a pass is worse than no
    /// record at all: it is the one shape of bad news the ledger exists to
    /// show.
    #[test]
    fn a_report_leaves_its_verdict_for_the_ledger_tagged_with_its_step() {
        let (repo, _root_guard) = fixture("report-leaves-verdict");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "login", &[]);

        let mut task = queued(&repo, "login");
        task.set_stage("review", None);
        task.save().unwrap();

        report(
            &repo,
            &Pipelines::builtin(),
            &ReportArgs {
                task: Some("login".into()),
                stage: None,
                pass: false,
                fail: true,
                block: false,
                pause: false,
                message: Some("the tests do not cover the new branch".into()),
                handoff: vec![],
            },
            None,
        )
        .unwrap();

        let left = queued(&repo, "login").front.last_report.unwrap();
        assert_eq!(left.outcome, "fail");
        assert_eq!(
            left.step, "review",
            "the step is what lets a later silent lane be told apart from this one"
        );
        assert!(
            left.at > 0 && (jiff::Timestamp::now().as_second() - left.at).abs() < 5,
            "at has to be stamped from the same clock the dispatcher reads a \
             lane's own started_at from: {}",
            left.at
        );
        // The millisecond clock is what tells a report from the lane before
        // this one in the same second. Left at 0 the dispatcher falls back
        // to whole seconds and the same-second bug returns.
        assert!(left.at_ms > 0, "at_ms has to be stamped");
        assert_eq!(left.at_ms / 1000, left.at, "both clocks name one instant");
    }

    /// `--handoff` is independent of the outcome: it lands under `##
    /// Handoff`, credited to the step that reported it, in the same save
    /// that routes the task — repeatable, one line per flag.
    #[test]
    fn a_report_appends_each_handoff_line_credited_to_its_step() {
        let (repo, _root_guard) = fixture("report-carries-handoff");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "login", &[]);

        let mut task = queued(&repo, "login");
        task.set_stage("implement", None);
        task.save().unwrap();

        report(
            &repo,
            &Pipelines::builtin(),
            &ReportArgs {
                task: Some("login".into()),
                stage: None,
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("done".into()),
                handoff: vec![
                    "the migration script wants a dry run first".into(),
                    "the ops runbook still names the old queue".into(),
                ],
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "login");
        let handoff = task.section("## Handoff").unwrap();
        assert!(
            handoff.contains("- `implement` — the migration script wants a dry run first"),
            "{handoff}"
        );
        assert!(
            handoff.contains("- `implement` — the ops runbook still names the old queue"),
            "{handoff}"
        );
    }

    /// A lane's `--block` must leave the same trail the dispatcher's own
    /// escalation leaves: the step it stopped on. `spoolway resume` resumes
    /// from that, and without it the task restarts at the pipeline's entry —
    /// which for a task that blocked at `pr` means a second branch push and a
    /// second pull request.
    #[test]
    fn a_reported_block_records_the_step_it_stopped_on() {
        // Both roads out of a block read this: `spoolway resume` by hand, and
        // the run's own resume. Read here on a pipeline that stages
        // `blocked`, where the task really does come to rest there and the
        // trail is the only thing that will ever say where it stopped.
        let (repo, _root_guard) = fixture("block-records-step");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.set_stage("handover", None);
        task.save().unwrap();

        report(
            &repo,
            &Pipelines::builtin(),
            &ReportArgs {
                task: Some("stuck".into()),
                stage: None,
                pass: false,
                fail: false,
                block: true,
                pause: false,
                message: Some("the forge is down".into()),
                handoff: vec![],
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), "blocked");
        assert_eq!(
            task.front.blocked_from.as_deref(),
            Some("handover"),
            "resume must be able to continue at `pr` rather than re-running the whole flow"
        );

        // And resuming really does resume there.
        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(queued(&repo, "stuck").stage(), "handover");
    }

    /// Writes an executable `.spoolway/hooks/<name>` — the fixture the two
    /// hook-pause resume tests below share. Mirrors `dispatch::tests::
    /// write_hook`, kept as its own copy rather than shared across modules
    /// for one private test helper.
    fn write_hook(repo: &Repo, name: &str, script: &str) {
        let dir = repo.checkout.join(".spoolway/hooks");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&path, perms).unwrap();
    }

    /// Polls `crate::tracking::exit_code` until the hook run for `event`
    /// settles — the hook is spawned detached, so nothing here waits on it
    /// directly.
    fn wait_for_exit_code(repo: &Repo, task: &Task, event: &str) -> i32 {
        for _ in 0..200 {
            if let Some(code) = crate::tracking::exit_code(repo, task, event) {
                return code;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("hook run for `{event}` never settled");
    }

    /// The text of every `spoolway doctor` row naming a failed task hook —
    /// the rows the "before dispatching" popup shows under `problems`.
    fn hook_rows(repo: &Repo) -> Vec<String> {
        crate::commands::doctor::issue_tracking_checks(repo, &repo.config.issue_tracking)
            .into_iter()
            .filter_map(|finding| match finding {
                crate::commands::doctor::Finding::Check(label, Err(err))
                    if label == crate::commands::doctor::HOOK_FAILURE_LABEL =>
                {
                    Some(format!("{err:#}"))
                }
                _ => None,
            })
            .collect()
    }

    /// Asserts the one hook row there is names `spoolway resume demo` as its
    /// remedy — what the three tests below then run, and prove clears it.
    fn assert_row_says_resume(repo: &Repo, event: &str) {
        let rows = hook_rows(repo);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(
            rows[0].starts_with(&format!(
                "demo stopped because its issue could not be marked as {event} ("
            )),
            "{rows:?}"
        );
        assert!(rows[0].contains("`spoolway resume demo`"), "{rows:?}");
    }

    /// Acceptance criterion: `spoolway resume` on a task a failing `queued`
    /// hook stopped forgets that run, so the very next `fire` starts it over
    /// rather than reading the same stale exit code and stopping the task
    /// right back.
    #[test]
    fn resume_forgets_a_failed_queued_hooks_run() {
        let (mut repo, _root_guard) = fixture("hook-resume-queued");
        write_hook(&repo, "fail.sh", "exit 1");
        add(&repo, "demo", &[]);
        repo.config.issue_tracking.hook = "fail.sh".into();

        let mut task = queued(&repo, "demo");
        crate::tracking::fire(&repo, &task, crate::pipeline::QUEUED, 1).unwrap();
        assert_eq!(wait_for_exit_code(&repo, &task, crate::pipeline::QUEUED), 1);

        // What `Dispatcher::stop_on_hook_failure` would have written.
        task.front.hook_paused = Some(crate::pipeline::QUEUED.to_string());
        task.front.hook_error = Some("error connecting to api.github.com".to_string());
        task.set_stage(
            crate::pipeline::HOOK_FAILED,
            Some("error connecting to api.github.com"),
        );
        task.save().unwrap();

        assert_row_says_resume(&repo, crate::pipeline::QUEUED);

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "demo".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "demo");
        assert_eq!(task.stage(), crate::pipeline::QUEUED);
        assert!(
            task.front.hook_paused.is_none(),
            "the marker must be spent by the resume that reads it"
        );
        assert_eq!(
            crate::tracking::exit_code(&repo, &task, crate::pipeline::QUEUED),
            None,
            "the failed run must be forgotten, or the very next pass stops it right back"
        );
        assert!(
            hook_rows(&repo).is_empty(),
            "the remedy the row names must clear it: {:?}",
            hook_rows(&repo)
        );
    }

    /// A failing `paused` hook only records its failure, so nothing holds the
    /// task for it and `spoolway resume` forgets nothing: the row says so
    /// rather than naming a resume, and is still there after one.
    #[test]
    fn resume_leaves_a_failed_paused_hooks_row_and_the_row_says_so() {
        let (mut repo, _root_guard) = fixture("hook-resume-paused");
        write_hook(&repo, "fail.sh", "exit 1");
        add(&repo, "demo", &[]);
        repo.config.issue_tracking.hook = "fail.sh".into();

        let mut task = queued(&repo, "demo");
        task.set_stage(crate::pipeline::PAUSED, Some("held by hand"));
        task.save().unwrap();
        crate::tracking::fire(&repo, &task, crate::pipeline::PAUSED, 1).unwrap();
        assert_eq!(wait_for_exit_code(&repo, &task, crate::pipeline::PAUSED), 1);

        let before = hook_rows(&repo);
        assert_eq!(before.len(), 1, "{before:?}");
        assert!(before[0].contains("the task is fine."), "{before:?}");
        assert!(!before[0].contains("`spoolway resume demo`"), "{before:?}");

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "demo".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(queued(&repo, "demo").stage(), crate::pipeline::QUEUED);
        assert_eq!(hook_rows(&repo), before, "resume does not clear it");
    }

    /// A task paused over a start branch that does not exist goes back to
    /// `queued` with the marker cleared, and prints the usual line.
    #[test]
    fn resume_puts_a_missing_start_branch_pause_back_on_queued() {
        let (repo, _root_guard) = fixture("resume-missing-start-branch");
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.front.missing_start_branch = Some("task/gone".to_string());
        task.set_stage(crate::pipeline::PAUSED, Some("start branch missing"));
        task.save().unwrap();

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "demo".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "demo");
        assert_eq!(task.stage(), crate::pipeline::QUEUED);
        assert!(task.front.missing_start_branch.is_none());
    }

    /// Acceptance criterion: a task paused on `started` — the task never
    /// left `queued`, so it has no worktree, no lane and no `last_report`
    /// — goes back to `queued`, exactly the road a `queued` hold already
    /// takes, and forgets `started`'s own run rather than `queued`'s.
    #[test]
    fn resume_forgets_a_failed_started_hooks_run_and_goes_back_to_queued() {
        let (mut repo, _root_guard) = fixture("hook-resume-started");
        write_hook(&repo, "fail.sh", "exit 1");
        add(&repo, "demo", &[]);
        repo.config.issue_tracking.hook = "fail.sh".into();

        let mut task = queued(&repo, "demo");
        crate::tracking::fire(&repo, &task, crate::pipeline::STARTED, 1).unwrap();
        assert_eq!(
            wait_for_exit_code(&repo, &task, crate::pipeline::STARTED),
            1
        );

        // What an older binary wrote over a failed hook: `paused`, with
        // `hook_paused:` naming it. It loads as `hook_failed`, so resuming
        // it still reruns the hook.
        task.front.hook_paused = Some(crate::pipeline::STARTED.to_string());
        task.set_stage(
            crate::pipeline::PAUSED,
            Some("error connecting to api.github.com"),
        );
        task.save().unwrap();

        assert_row_says_resume(&repo, crate::pipeline::STARTED);

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "demo".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "demo");
        assert_eq!(
            task.stage(),
            crate::pipeline::QUEUED,
            "a task paused on `started` never left `queued`, so that is where it goes back to"
        );
        assert!(
            task.front.hook_paused.is_none(),
            "the marker must be spent by the resume that reads it"
        );
        assert_eq!(
            crate::tracking::exit_code(&repo, &task, crate::pipeline::STARTED),
            None,
            "the failed run must be forgotten, or the very next pass stops it right back"
        );
        assert!(
            hook_rows(&repo).is_empty(),
            "the remedy the row names must clear it: {:?}",
            hook_rows(&repo)
        );
    }

    /// Acceptance criterion: a task paused on `done` goes back to `done`,
    /// not to `queued` or a step — `resume_target`'s ordinary roads only
    /// know pipeline steps and `queued`, neither of which `done` is.
    #[test]
    fn resume_on_a_done_hook_pause_forgets_the_run_and_goes_back_to_done() {
        let (mut repo, _root_guard) = fixture("hook-resume-done");
        write_hook(&repo, "fail.sh", "exit 1");
        add(&repo, "demo", &[]);
        repo.config.issue_tracking.hook = "fail.sh".into();

        let mut task = queued(&repo, "demo");
        // A `done` hold happens only once the task has moved all the way
        // through its pipeline — `last_report` would otherwise steer
        // `resume_target` at whatever step reported last, exactly the
        // step-shaped road this task's `hook_paused` marker is for skipping.
        task.front.last_report = Some(crate::task::LastReport {
            step: "work".to_string(),
            ..crate::task::LastReport::neutral()
        });
        task.set_stage(crate::pipeline::DONE, None);
        crate::tracking::fire(&repo, &task, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(wait_for_exit_code(&repo, &task, crate::pipeline::DONE), 1);

        task.front.hook_paused = Some(crate::pipeline::DONE.to_string());
        task.front.hook_error = Some("error connecting to api.github.com".to_string());
        task.set_stage(
            crate::pipeline::HOOK_FAILED,
            Some("error connecting to api.github.com"),
        );
        task.save().unwrap();

        assert_row_says_resume(&repo, crate::pipeline::DONE);

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "demo".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "demo");
        assert_eq!(
            task.stage(),
            crate::pipeline::DONE,
            "a task held on `done` must go back to `done`, not `queued` or a step"
        );
        assert!(task.front.hook_paused.is_none());
        assert!(
            task.front.hook_error.is_none(),
            "the reason is spent with the marker it explains"
        );
        assert_eq!(
            crate::tracking::exit_code(&repo, &task, crate::pipeline::DONE),
            None,
            "the failed run must be forgotten so the hook fires again"
        );
        assert!(
            hook_rows(&repo).is_empty(),
            "the remedy the row names must clear it: {:?}",
            hook_rows(&repo)
        );
    }

    /// Put `demo` on `hook_failed` over a failed `event` hook, as the
    /// dispatcher leaves it.
    fn stop_on_failed_hook(repo: &Repo, event: &str) {
        let mut task = queued(repo, "demo");
        if event == crate::pipeline::DONE {
            task.set_stage(crate::pipeline::DONE, None);
        }
        crate::tracking::fire(repo, &task, event, 1).unwrap();
        assert_eq!(wait_for_exit_code(repo, &task, event), 1);
        task.front.hook_paused = Some(event.to_string());
        task.front.hook_error = Some("error connecting to api.github.com".to_string());
        task.set_stage(
            crate::pipeline::HOOK_FAILED,
            Some("error connecting to api.github.com"),
        );
        task.save().unwrap();
    }

    fn skip_args() -> crate::cli::ResumeArgs {
        crate::cli::ResumeArgs {
            task: "demo".into(),
            stage: None,
            message: None,
            skip_hook: true,
        }
    }

    /// `--skip-hook` at `done` moves the task to `done` and records the hook
    /// as passed, so no second run starts for it: forgetting the run instead
    /// would have `fire` start the failing hook again.
    #[test]
    fn skip_hook_at_done_goes_to_done_and_starts_no_second_run() {
        let (mut repo, _root_guard) = fixture("skip-hook-done");
        write_hook(&repo, "fail.sh", "exit 1");
        add(&repo, "demo", &[]);
        repo.config.issue_tracking.hook = "fail.sh".into();
        stop_on_failed_hook(&repo, crate::pipeline::DONE);

        resume(&repo, &Pipelines::builtin(), &skip_args(), None).unwrap();

        let task = queued(&repo, "demo");
        assert_eq!(task.stage(), crate::pipeline::DONE);
        assert!(task.front.hook_paused.is_none());
        assert!(task.front.hook_error.is_none());
        crate::tracking::fire(&repo, &task, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(
            crate::tracking::exit_code(&repo, &task, crate::pipeline::DONE),
            Some(0),
            "the skipped event reads as passed, and nothing started a run over it"
        );
        let log = std::fs::read_to_string(&task.path).unwrap();
        assert!(log.contains("skipped done hook"), "{log}");
    }

    /// At `queued` the task is put back on `queued` with that one event
    /// passed. Its `started` event is untouched and still fires.
    #[test]
    fn skip_hook_at_queued_spends_only_the_queued_event() {
        let (mut repo, _root_guard) = fixture("skip-hook-queued");
        write_hook(&repo, "fail.sh", "exit 1");
        add(&repo, "demo", &[]);
        repo.config.issue_tracking.hook = "fail.sh".into();
        stop_on_failed_hook(&repo, crate::pipeline::QUEUED);

        resume(&repo, &Pipelines::builtin(), &skip_args(), None).unwrap();

        let task = queued(&repo, "demo");
        assert_eq!(task.stage(), crate::pipeline::QUEUED);
        assert_eq!(
            crate::tracking::exit_code(&repo, &task, crate::pipeline::QUEUED),
            Some(0)
        );
        assert_eq!(
            crate::tracking::exit_code(&repo, &task, crate::pipeline::STARTED),
            None,
            "a later event is not skipped"
        );
        assert!(!task.tracking_off(), "the skip writes no `tracking: off`");
        let log = std::fs::read_to_string(&task.path).unwrap();
        assert!(log.contains("skipped queued hook"), "{log}");
    }

    /// At `started` the queued record is already 0 and the started one is
    /// the one skipped: the task lands on `queued`, the started event reads
    /// as passed, `queued` is untouched, and no run starts for `started`.
    #[test]
    fn skip_hook_at_started_spends_only_the_started_event() {
        let (mut repo, _root_guard) = fixture("skip-hook-started");
        write_hook(&repo, "fail.sh", "exit 1");
        add(&repo, "demo", &[]);
        repo.config.issue_tracking.hook = "fail.sh".into();
        let task = queued(&repo, "demo");
        crate::tracking::skip(&repo, &task, crate::pipeline::QUEUED).unwrap();
        stop_on_failed_hook(&repo, crate::pipeline::STARTED);

        resume(&repo, &Pipelines::builtin(), &skip_args(), None).unwrap();

        let task = queued(&repo, "demo");
        assert_eq!(task.stage(), crate::pipeline::QUEUED);
        crate::tracking::fire(&repo, &task, crate::pipeline::STARTED, 1).unwrap();
        assert_eq!(
            crate::tracking::exit_code(&repo, &task, crate::pipeline::STARTED),
            Some(0),
            "the skipped event reads as passed, and nothing started a run over it"
        );
        assert_eq!(
            crate::tracking::exit_code(&repo, &task, crate::pipeline::QUEUED),
            Some(0),
            "the queued record is left as it was"
        );
        let log = std::fs::read_to_string(&task.path).unwrap();
        assert!(log.contains("skipped started hook"), "{log}");
    }

    /// `-m` is the person's reason for skipping, and lands in the status log
    /// beside the skipped event.
    #[test]
    fn skip_hook_records_the_note() {
        let (mut repo, _root_guard) = fixture("skip-hook-note");
        write_hook(&repo, "fail.sh", "exit 1");
        add(&repo, "demo", &[]);
        repo.config.issue_tracking.hook = "fail.sh".into();
        stop_on_failed_hook(&repo, crate::pipeline::DONE);

        let args = crate::cli::ResumeArgs {
            message: Some("release has no task-branch pull request".into()),
            ..skip_args()
        };
        resume(&repo, &Pipelines::builtin(), &args, None).unwrap();

        let log = std::fs::read_to_string(&queued(&repo, "demo").path).unwrap();
        assert!(
            log.contains("Note: release has no task-branch pull request"),
            "{log}"
        );
    }

    /// A task file that changed after `skip_hook` loaded it is not moved, and
    /// the hook is not recorded as passed: left behind, that record would let
    /// the dispatcher archive the task without the hook the person never
    /// skipped.
    #[test]
    fn skip_hook_leaves_no_record_when_the_task_changed_under_it() {
        let (mut repo, _root_guard) = fixture("skip-hook-stale");
        write_hook(&repo, "fail.sh", "exit 1");
        add(&repo, "demo", &[]);
        repo.config.issue_tracking.hook = "fail.sh".into();
        stop_on_failed_hook(&repo, crate::pipeline::DONE);
        let loaded = queued(&repo, "demo");
        let mut other = queued(&repo, "demo");
        other.append_to_section("## Notes", "a report landed\n");
        other.save().unwrap();

        let err = skip_hook(&repo, &Pipelines::builtin(), loaded, &skip_args()).unwrap_err();

        assert!(format!("{err:#}").contains("changed while"), "{err:#}");
        let task = queued(&repo, "demo");
        assert_eq!(task.stage(), crate::pipeline::HOOK_FAILED);
        assert_eq!(
            crate::tracking::exit_code(&repo, &task, crate::pipeline::DONE),
            Some(1),
            "the failed run stays, and no exit-0 record replaces it"
        );
    }

    /// A task that is not on `hook_failed` is refused with the usage
    /// refusal, naming its stage and the command that carries it on.
    #[test]
    fn skip_hook_refuses_a_task_that_is_not_on_hook_failed() {
        let (repo, _root_guard) = fixture("skip-hook-refused");
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        let err = resume(&repo, &Pipelines::builtin(), &skip_args(), None).unwrap_err();

        let refusal = err.downcast_ref::<UsageRefusal>().expect("a usage refusal");
        assert_eq!(
            refusal.0,
            "demo is on `blocked`, not `hook_failed`, so there is no hook to skip.\n\
             to carry it on from the step it stopped on:\n  spoolway resume demo"
        );
        assert_eq!(queued(&repo, "demo").stage(), crate::pipeline::BLOCKED);
    }

    /// A task that is not stopped is not pointed at `spoolway resume`, which
    /// would refuse it too: the refusal says why there is nothing to carry on.
    #[test]
    fn skip_hook_refuses_a_task_that_is_not_stopped_without_offering_resume() {
        let (repo, _root_guard) = fixture("skip-hook-not-stopped");
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.set_stage(crate::pipeline::QUEUED, None);
        task.save().unwrap();

        let err = resume(&repo, &Pipelines::builtin(), &skip_args(), None).unwrap_err();
        let refusal = err.downcast_ref::<UsageRefusal>().expect("a usage refusal");
        assert_eq!(
            refusal.0,
            "demo is on `queued`, not `hook_failed`, so there is no hook to skip.\n\
             it starts on its own when the dispatcher reaches it."
        );

        let mut task = queued(&repo, "demo");
        task.set_stage(crate::pipeline::DONE, None);
        task.save().unwrap();

        let err = resume(&repo, &Pipelines::builtin(), &skip_args(), None).unwrap_err();
        let refusal = err.downcast_ref::<UsageRefusal>().expect("a usage refusal");
        assert_eq!(
            refusal.0,
            "demo is on `done`, not `hook_failed`, so there is no hook to skip.\n\
             it is not stopped, so there is nothing to carry on."
        );
    }

    /// A one-step pipeline, so a report's routing is the only thing under test.
    fn work_pipelines() -> Pipelines {
        let yaml = "steps:\n  - id: work\n    agent: pi\n    on_pass: done\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert("default".into(), pipeline);
        pipelines
    }

    /// `pipelines` with the `blocked` step `Pipelines::assemble` gives every
    /// pipeline a real run loads, which a pipeline parsed by hand lacks. Every
    /// run is unattended, so a block on one without it has no lane to go to.
    fn staffed(mut pipelines: Pipelines) -> Pipelines {
        for pipeline in pipelines.pipelines.values_mut() {
            crate::pipeline::materialise_blocked(pipeline, &Config::default().unattended);
        }
        pipelines
    }

    /// `implement`, `review` and `document` in a row ending on `done`, with
    /// `blocked` staffed, for the roads that hold an unblocker's pass.
    fn held_pass_pipelines() -> Pipelines {
        let yaml = "steps:\n  \
                     - id: implement\n    agent: pi\n    on_pass: review\n  \
                     - id: review\n    agent: pi\n    on_pass: document\n  \
                     - id: document\n    agent: pi\n    on_pass: done\n  \
                     - id: blocked\n    agent: pi\n    session: true\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert("default".into(), pipeline);
        pipelines
    }

    /// The same, with `blocked` declared as a staffed step of its own.
    fn staffed_pipelines() -> Pipelines {
        let yaml = "steps:\n  - id: work\n    agent: pi\n    on_pass: done\n  \
                     - id: blocked\n    agent: pi\n    session: true\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert("default".into(), pipeline);
        pipelines
    }

    fn report_outcome(repo: &Repo, pipelines: &Pipelines, id: &str, outcome: Outcome) {
        report_outcome_from(repo, pipelines, id, outcome, None)
    }

    /// The same, from a lane the dispatcher started for `started_for` — which
    /// is what turns on the stale-lane guard.
    fn report_outcome_from(
        repo: &Repo,
        pipelines: &Pipelines,
        id: &str,
        outcome: Outcome,
        started_for: Option<&str>,
    ) {
        report(
            repo,
            pipelines,
            &ReportArgs {
                task: Some(id.into()),
                stage: None,
                pass: outcome == Outcome::Pass,
                fail: outcome == Outcome::Fail,
                block: outcome == Outcome::Block,
                pause: outcome == Outcome::Pause,
                message: Some("test".into()),
                // A report a gate holds is refused without one.
                handoff: vec!["test".into()],
            },
            started_for,
        )
        .unwrap();
    }

    /// A `--pass` from a lane whose worktree was deleted under it is read as
    /// a `--block` naming the vanished folder, not routed on as a pass.
    #[test]
    fn a_pass_from_a_lane_whose_worktree_is_gone_blocks_the_task() {
        let (repo, _root_guard) = fixture("report-vanished-worktree");
        add(&repo, "gone", &[]);
        let pipelines = staffed(work_pipelines());
        let mut task = queued(&repo, "gone");
        task.set_stage("work", None);
        task.front.worktree_path = Some(repo.root.join("no-such-worktree"));
        task.save().unwrap();

        report_outcome_from(&repo, &pipelines, "gone", Outcome::Pass, Some("work"));

        let task = queued(&repo, "gone");
        assert_eq!(task.stage(), crate::pipeline::BLOCKED);
        let blocker = task.section("## Blocker").unwrap_or_default();
        assert!(blocker.contains("no-such-worktree"), "{blocker}");
    }

    /// A lane reports on the step it was started for, and on no other.
    ///
    /// The failure this closes is silent and total: a lane that reports twice
    /// has its second report applied to the step the first one moved the task
    /// to, which advances it again without that step ever starting a lane. Both
    /// reports say `pass`, the task reaches `done`, and the only evidence is a
    /// log file that was never written.
    ///
    /// Found in a live run, where an archivist reported twice at `document` and
    /// the step after it — `handover`, which opens the pull request and merges
    /// the plan's stack — was credited with a pass it never ran.
    #[test]
    fn a_lane_may_not_report_on_a_step_its_task_has_already_left() {
        let (repo, _root_guard) = fixture("report-from-a-stale-lane");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stale", &[]);
        let pipelines = work_pipelines();

        let mut task = queued(&repo, "stale");
        task.set_stage("work", None);
        task.save().unwrap();

        // The lane the dispatcher started: it is on `work`, and so is the task.
        report_outcome_from(&repo, &pipelines, "stale", Outcome::Pass, Some("work"));
        assert_eq!(
            queued(&repo, "stale").stage(),
            "done",
            "the first report advances the task off the step it was started for"
        );

        // The same lane, reporting a second time. The task has moved on, so
        // this report is about a step it has already left.
        let err = report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("stale".into()),
                stage: None,
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("again".into()),
                handoff: vec![],
            },
            Some("work"),
        )
        .expect_err("a second report from one lane must be refused");
        let message = err.to_string();
        assert!(message.contains("started for `work`"), "{message}");
        assert!(message.contains("reports once"), "{message}");

        // And by hand, with no lane around it, the same command still works:
        // a person reporting is reporting on the task as it stands.
        let mut task = queued(&repo, "stale");
        task.set_stage("work", None);
        task.save().unwrap();
        report_outcome(&repo, &pipelines, "stale", Outcome::Pass);
        assert_eq!(queued(&repo, "stale").stage(), "done");
    }

    /// A lane's refused `spoolway report` and a refused `spoolway resume` each
    /// leave a `lane.refused-command` line naming the lane's task and step and
    /// the command, and a person's own refused report leaves none. Before the
    /// kind existed the refusal reached the lane's stderr and nothing else.
    #[test]
    fn a_lane_s_refused_commands_are_written_to_the_problem_log() {
        let (repo, _root_guard) = fixture("report-lane-refusals-logged");
        add(&repo, "stale", &[]);
        let pipelines = work_pipelines();
        let mut task = queued(&repo, "stale");
        task.set_stage("work", None);
        task.save().unwrap();
        let args = ReportArgs {
            task: Some("stale".into()),
            stage: None,
            pass: false,
            fail: false,
            block: false,
            pause: true,
            message: None,
            handoff: vec![],
        };
        let log = || std::fs::read_to_string(crate::problem_log::path(&repo)).unwrap_or_default();

        // By hand: refused, and nobody to find a prompt for.
        report(&repo, &pipelines, &args, None).expect_err("--pause is refused off `blocked`");
        assert!(!log().contains("lane.refused-command"), "{}", log());

        report(&repo, &pipelines, &args, Some("work")).expect_err("a lane's --pause is refused");
        let line = log()
            .lines()
            .find(|line| line.contains("lane.refused-command"))
            .expect("the lane's refusal is written")
            .to_string();
        assert!(line.contains("task=stale step=work"), "{line}");
        assert!(line.contains("`spoolway report --pause`"), "{line}");

        let err = crate::platform::test_env::with_env(TASK_ENV, "stale", || {
            resume(
                &repo,
                &pipelines,
                &ResumeArgs {
                    task: "stale".into(),
                    stage: None,
                    message: None,
                    skip_hook: false,
                },
                Some("work"),
            )
        })
        .expect_err("a lane may not resume");
        assert!(err.to_string().contains("ask the person"), "{err}");
        let log = log();
        let line = log
            .lines()
            .find(|line| line.contains("`spoolway resume`"))
            .expect("the refused resume is written");
        assert!(line.contains("lane.refused-command"), "{line}");
        assert!(line.contains("task=stale step=work"), "{line}");
    }

    /// A lane started for `work` reports in after a person's own Escape (or
    /// the board's `pause`) has already parked its task on `paused`, with
    /// `parked_from: work` and `escalated: false`. The lane never knew any of
    /// that happened — it is still mid-turn when the park lands, and its
    /// report is for the step it was actually started on.
    ///
    /// Before `parked-task-resume`, the `started_for` guard read the task's
    /// bare stage, `paused`, and refused every such report outright — bug gh
    /// group `parked-task-resume`. A late report like this is applied as if
    /// the task were still on `work`: the park is spent, and the report
    /// routes the task on exactly as it would have without the park in the
    /// way.
    #[test]
    fn a_late_report_from_a_parked_steps_own_lane_is_applied_as_if_it_never_parked() {
        let (repo, _root_guard) = fixture("late-report-onto-a-park");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "late", &[]);
        let pipelines = work_pipelines();

        let mut task = queued(&repo, "late");
        task.set_stage("work", None);
        crate::status::park(&mut task, "a person's own Escape ended the turn", false);
        task.save().unwrap();
        assert_eq!(task.stage(), "paused");
        assert_eq!(task.front.parked_from.as_deref(), Some("work"));
        assert!(!task.front.escalated);
        assert!(task.front.paused_at.is_none());

        report_outcome_from(&repo, &pipelines, "late", Outcome::Pass, Some("work"));

        let task = queued(&repo, "late");
        assert_eq!(
            task.stage(),
            "done",
            "a late report from the step it parked on must still route the task on"
        );
        assert_eq!(
            task.front.parked_from, None,
            "the park is spent by the report"
        );
        assert!(!task.front.escalated);
    }

    /// The same late report, but the park it lands on is the stop popup's
    /// own — `park_under_lock`'s `ParkedBy::Stop` road, which leaves `parked_from`
    /// set exactly like a person's own Escape does, plus `parked_by_stop`.
    /// `back_onto_its_step` already clears that mark on every ordinary road
    /// out of `paused` — see its own doc on "a stop's mark is spent by any
    /// resume, whoever sends it" — and a late report has to spend it the
    /// same way: left set, the next `spoolway start` would read
    /// `resume_stop_parked` and carry this task through a gate with nobody
    /// there to answer it.
    #[test]
    fn a_late_report_onto_a_stops_own_park_clears_its_mark_too() {
        let (repo, _root_guard) = fixture("late-report-onto-a-stop-park");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stopped", &[]);
        let pipelines = work_pipelines();

        let mut task = queued(&repo, "stopped");
        task.set_stage("work", None);
        crate::status::park(&mut task, "interrupted when dispatching stopped", false);
        task.front.parked_by_stop = true;
        task.save().unwrap();
        assert_eq!(task.stage(), "paused");
        assert_eq!(task.front.parked_from.as_deref(), Some("work"));
        assert!(task.front.parked_by_stop);

        report_outcome_from(&repo, &pipelines, "stopped", Outcome::Pass, Some("work"));

        let task = queued(&repo, "stopped");
        assert_eq!(task.stage(), "done");
        assert_eq!(task.front.parked_from, None);
        assert!(
            !task.front.parked_by_stop,
            "a late report spends a stop's mark the same way back_onto_its_step does"
        );
    }

    /// A pass that would route to a cleanup terminal is held at `blocked`
    /// while the lane's worktree still has uncommitted work in it —
    /// `auto_commit` off here, standing in for the git failure it now reports
    /// rather than swallows — so a `done` teardown cannot delete work that was
    /// never recorded (review finding 4).
    #[test]
    fn a_pass_to_a_cleanup_terminal_is_held_while_the_worktree_is_dirty() {
        let (mut repo, _root_guard) = fixture("held-dirty");
        repo.config.dispatch.auto_commit = false;
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.root.join("tracked"), "as committed").unwrap();
        git(&["add", "tracked"]);
        git(&["commit", "-q", "-m", "root"]);
        add(&repo, "dirtywork", &[]);
        let pipelines = work_pipelines();

        let mut task = queued(&repo, "dirtywork");
        task.set_stage("work", None);
        task.save().unwrap();

        // A tracked file changed: work, not residue — an untracked leftover
        // alone would be swept as residue, `auto_commit` off or on.
        std::fs::write(repo.root.join("tracked"), "uncommitted").unwrap();
        let worktree = repo.root.to_str().unwrap().to_string();

        crate::platform::test_env::with_env("SPOOLWAY_WORKTREE", &worktree, || {
            report(
                &repo,
                &pipelines,
                &ReportArgs {
                    task: Some("dirtywork".into()),
                    stage: None,
                    pass: true,
                    fail: false,
                    block: false,
                    pause: false,
                    message: None,
                    handoff: vec![],
                },
                Some("work"),
            )
        })
        .unwrap();

        let task = queued(&repo, "dirtywork");
        assert_eq!(
            task.stage(),
            crate::pipeline::BLOCKED,
            "a dirty worktree must not reach a cleanup terminal"
        );
        assert_eq!(task.front.blocked_from.as_deref(), Some("work"));
        assert!(
            task.section("## Status Log")
                .unwrap_or_default()
                .contains("could not be committed"),
            "the record must say why the pass did not land"
        );
        // The held step already passed, so a plain resume only runs cleanup.
        assert!(task.front.cleanup_hold);
        assert_eq!(
            resume_road(&task, &pipelines).unwrap(),
            ResumeRoad::HeldDone
        );
    }

    /// The hold at report time, met again after an unblocker passed without
    /// recording the work, parks the task on `paused` in an unattended run
    /// rather than handing it to another unblocker.
    #[test]
    fn a_dirty_hold_met_again_after_an_unblockers_pass_parks_on_paused() {
        let (mut repo, _root_guard) = fixture("held-dirty-twice");
        repo.config.dispatch.auto_commit = false;
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.root.join("tracked"), "as committed").unwrap();
        git(&["add", "tracked"]);
        git(&["commit", "-q", "-m", "root"]);
        add(&repo, "twice", &[]);
        let mut pipelines = work_pipelines();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse(
                "default",
                "steps:\n  - id: work\n    agent: pi\n    on_pass: done\n  \
                 - id: blocked\n    agent: pi\n    session: true\n",
            )
            .unwrap(),
        );

        let mut task = queued(&repo, "twice");
        task.set_stage("work", None);
        task.save().unwrap();
        std::fs::write(repo.root.join("tracked"), "uncommitted").unwrap();
        let worktree = repo.root.to_str().unwrap().to_string();

        let pass_from = |step: &str| {
            crate::platform::test_env::with_env("SPOOLWAY_WORKTREE", &worktree, || {
                report(
                    &repo,
                    &pipelines,
                    &ReportArgs {
                        task: Some("twice".into()),
                        stage: None,
                        pass: true,
                        fail: false,
                        block: false,
                        pause: false,
                        message: None,
                        handoff: vec![],
                    },
                    Some(step),
                )
            })
            .unwrap();
        };

        pass_from("work");
        assert_eq!(
            queued(&repo, "twice").stage(),
            crate::pipeline::BLOCKED,
            "the first time the hold is met the task goes to the unblocker"
        );

        // The unblocker passes without recording the work.
        pass_from(crate::pipeline::BLOCKED);
        let task = queued(&repo, "twice");
        assert_eq!(
            task.stage(),
            crate::pipeline::PAUSED,
            "the same hold met again parks the task: {}",
            task.body
        );
    }

    /// A hold met again after a person's resume is a first meeting: the
    /// reason line above the cleared mark belongs to a stop that is over, so
    /// the unblocker is sent, and the new stop's line goes below the mark.
    #[test]
    fn a_cleanup_hold_met_after_a_resume_is_a_first_meeting() {
        let (repo, _root_guard) = fixture("hold-after-resume");
        add(&repo, "again", &[]);
        // One that staffs `blocked`: a repeat is only counted where an
        // unblocker could have fixed the fault.
        let pipeline = crate::pipeline::Pipeline::parse(
            "default",
            "steps:\n  - id: work\n    agent: pi\n    on_pass: done\n  \
             - id: blocked\n    agent: pi\n    session: true\n",
        )
        .unwrap();
        let pipeline = &pipeline;
        let mut task = queued(&repo, "again");
        let reason = "worktree on a detached HEAD, not `task/again`";

        assert!(!cleanup_hold_repeated(&mut task, Some(pipeline), reason));
        assert!(
            cleanup_hold_repeated(&mut task, Some(pipeline), reason),
            "with no resume between, the second meeting is a repeat"
        );
        task.mark_blocker_cleared();
        assert!(
            !cleanup_hold_repeated(&mut task, Some(pipeline), reason),
            "after a resume the same fault is met for the first time: {}",
            task.body
        );
        assert!(
            task.blocker_has_open(&format!("- {reason}")),
            "and its line sits below the cleared mark: {}",
            task.body
        );
    }

    /// A leftover `unblocked_from` does not replace the step a dirty hold
    /// records for a report from any step other than `blocked`.
    #[test]
    fn a_stale_unblocked_from_does_not_override_a_dirty_holds_step() {
        let (mut repo, _root_guard) = fixture("held-dirty-stale");
        repo.config.dispatch.auto_commit = false;
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.root.join("tracked"), "as committed").unwrap();
        git(&["add", "tracked"]);
        git(&["commit", "-q", "-m", "root"]);
        add(&repo, "stale", &[]);
        let pipelines = work_pipelines();

        let mut task = queued(&repo, "stale");
        task.set_stage("work", None);
        task.front.unblocked_from = Some("document".into());
        task.save().unwrap();

        std::fs::write(repo.root.join("tracked"), "uncommitted").unwrap();
        let worktree = repo.root.to_str().unwrap().to_string();
        crate::platform::test_env::with_env("SPOOLWAY_WORKTREE", &worktree, || {
            report(
                &repo,
                &pipelines,
                &ReportArgs {
                    task: Some("stale".into()),
                    stage: None,
                    pass: true,
                    fail: false,
                    block: false,
                    pause: false,
                    message: None,
                    handoff: vec![],
                },
                Some("work"),
            )
        })
        .unwrap();

        let task = queued(&repo, "stale");
        assert_eq!(task.stage(), crate::pipeline::BLOCKED);
        assert_eq!(task.front.blocked_from.as_deref(), Some("work"));
        assert_eq!(task.front.unblocked_from, None);
    }

    /// An unblocker's pass that goes to `done` while the worktree holds work
    /// that cannot be committed is held on `blocked` with `blocked_from` still
    /// naming the step the task stopped at, so the next unblocker is briefed on
    /// `document` and its pass finishes the task. Run with `auto_commit` off,
    /// where any tracked change counts as work that could not be committed.
    #[test]
    fn a_held_dirty_unblocker_pass_keeps_the_step_the_task_stopped_at() {
        let (mut repo, _root_guard) = fixture("held-dirty-unblocker");
        repo.config.dispatch.auto_commit = false;
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.root.join("tracked"), "as committed").unwrap();
        git(&["add", "tracked"]);
        git(&["commit", "-q", "-m", "root"]);
        add(&repo, "dirtied", &[]);
        let pipelines = held_pass_pipelines();

        let mut task = queued(&repo, "dirtied");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("document".into());
        task.save().unwrap();

        std::fs::write(repo.root.join("tracked"), "uncommitted").unwrap();
        let worktree = repo.root.to_str().unwrap().to_string();
        let pass = |repo: &Repo| {
            crate::platform::test_env::with_env("SPOOLWAY_WORKTREE", &worktree, || {
                report(
                    repo,
                    &pipelines,
                    &ReportArgs {
                        task: Some("dirtied".into()),
                        stage: None,
                        pass: true,
                        fail: false,
                        block: false,
                        pause: false,
                        message: None,
                        handoff: vec![],
                    },
                    Some(crate::pipeline::BLOCKED),
                )
            })
            .unwrap()
        };
        pass(&repo);

        let task = queued(&repo, "dirtied");
        assert_eq!(task.stage(), crate::pipeline::BLOCKED);
        assert_eq!(task.front.blocked_from.as_deref(), Some("document"));
        assert_eq!(
            resume_target(&task, pipelines.for_task(&task).unwrap()),
            "document",
            "a second unblocker is told the task stopped at `document`"
        );

        git(&["checkout", "tracked"]);
        pass(&repo);
        assert_eq!(
            queued(&repo, "dirtied").stage(),
            crate::pipeline::DONE,
            "the second pass finishes the task; no passed step runs again"
        );
    }

    /// The whole unattended round trip through `report`: a block does not park
    /// the task at all, it puts it back on the step it blocked on with the lane
    /// that blocked marked to be continued.
    ///
    /// This is what a second, dedicated lane used to be sent to do, minus
    /// the second lane.
    #[test]
    fn an_unattended_block_resumes_the_step_instead_of_reaching_a_person() {
        let (repo, _root_guard) = fixture("unattended-roundtrip");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);
        let pipelines = work_pipelines();

        let mut task = queued(&repo, "stuck");
        task.set_stage("work", None);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Block);
        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), "work", "a block never reaches `blocked` here");
        assert_eq!(
            task.front.resume.as_deref(),
            Some("work"),
            "the lane that blocked is continued, not replaced by a cold one"
        );
        assert_eq!(
            task.front.blocked_from, None,
            "nothing is waiting on anybody"
        );
    }

    /// A staffed `blocked` step's own pass carries the task *past* the step it
    /// blocked on, because the unblocker was asked to do that step's work and
    /// is taken at its word. `blocked` declares no `on_pass` of its own; where
    /// it goes is `blocked_from`'s `on_pass`.
    #[test]
    fn a_staffed_blocked_steps_pass_carries_the_task_past_where_it_blocked() {
        let (repo, _root_guard) = fixture("staffed-blocked-pass");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);
        let pipelines = staffed_pipelines();

        let mut task = queued(&repo, "stuck");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("work".into());
        task.front.rounds.insert("queued->work".into(), 2);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Pass);
        let task = queued(&repo, "stuck");
        assert_eq!(
            task.stage(),
            "done",
            "the pass takes `work`'s own `on_pass`, not `work` again"
        );
        assert_eq!(
            task.front.resume, None,
            "`done` has no lane of `work`'s to continue"
        );
        assert_eq!(task.front.blocked_from, None, "nothing is blocked any more");
    }

    /// The same shape, but the step that blocked is a command step rather
    /// than an agent one. A command step is never eligible for the
    /// take-over a `--pass` from `blocked` otherwise gets: the unblocker's
    /// word is not what a `git push` or a pull request needs, so the pass
    /// hands the task back to the step itself rather than past it.
    #[test]
    fn a_staffed_blocked_steps_pass_hands_a_command_step_back_to_itself() {
        let (repo, _root_guard) = fixture("staffed-blocked-command-pass");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);
        let yaml = "steps:\n  - id: work\n    run: 'true'\n    on_pass: done\n  \
                     - id: blocked\n    agent: pi\n    session: true\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert("default".into(), pipeline);

        let mut task = queued(&repo, "stuck");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("work".into());
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Pass);
        let task = queued(&repo, "stuck");
        assert_eq!(
            task.stage(),
            "work",
            "a command step is handed back to itself, never past it: {task:?}"
        );
        assert_eq!(task.front.blocked_from, None, "nothing is blocked any more");
    }

    /// A pipeline whose `work` is a command step that always fails and whose
    /// `check` is an agent step, followed by another agent step, so a pass
    /// from `blocked` at `check` lands on an agent step (`review`).
    const DIRECT_LAPS: &str = "steps:\n  - id: work\n    run: 'false'\n    on_pass: check\n  \
         - id: check\n    agent: pi\n    on_pass: review\n  \
         - id: review\n    agent: pi\n    on_pass: done\n  \
         - id: blocked\n    agent: pi\n    session: true\n";

    /// The shape of a mechanical gate behind an agent step: `gate` fails back
    /// to `build`, and `build`'s pass spends `gate`'s `loop:` and stops the
    /// task on `blocked` with `build` as the step it stopped at.
    const GATE_LAPS: &str = "steps:\n  - id: build\n    agent: pi\n    on_pass: gate\n  \
         - id: gate\n    run: 'false'\n    loop: 1\n    on_pass: done\n    \
         on_fail: build\n  - id: blocked\n    agent: pi\n    session: true\n";

    /// A task that stopped at `origin`, resting on `blocked`.
    fn blocked_task_for_unblock_laps(yaml: &str, origin: &str) -> (Task, Pipeline) {
        let pipeline = Pipeline::parse("default", yaml).unwrap();
        let mut task = Task::parse(
            std::path::PathBuf::new(),
            &format!("---\nid: laps\nstage: blocked\nblocked_from: {origin}\n---\n"),
        )
        .unwrap();
        task.set_stage(crate::pipeline::BLOCKED, None);
        (task, pipeline)
    }

    /// One lap as the dispatcher writes it: the unblocker passes, and the task
    /// lands on `routed.destination`, takes the steps in `back` (the way the
    /// failure runs round to `blocked` again) and rests on `blocked` with
    /// `origin` as the step it stopped at. A pass that parks the task has no
    /// such road back, so nothing more is written for it.
    fn one_failing_lap(
        task: &mut Task,
        pipeline: &Pipeline,
        origin: &str,
        back: &[&str],
    ) -> Routed {
        let routed = route(task, pipeline, "blocked", Outcome::Pass, None, 0).unwrap();
        task.set_stage(&routed.destination, None);
        if routed.destination != crate::pipeline::PAUSED {
            walk_road_to_blocked(task, pipeline, origin, back);
        }
        routed
    }

    /// A command that fails on every run and an unblocker that passes every
    /// time stop on `paused` once the pass has sent the task back onto the
    /// command `UNBLOCK_LAP_LIMIT` times. Before the counter, `route` sent the
    /// task back to `work` on every lap, so the last assertions saw `work`.
    #[test]
    fn an_unattended_failing_command_is_parked_after_the_lap_limit() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(DIRECT_LAPS, "work");
        for lap in 1..=UNBLOCK_LAP_LIMIT {
            let routed = one_failing_lap(&mut task, &pipeline, "work", &[]);
            assert_eq!(routed.destination, "work", "lap {lap} is still handed back");
            assert!(!routed.lap_limited);
        }
        let routed = one_failing_lap(&mut task, &pipeline, "work", &[]);
        assert_eq!(routed.destination, crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("work"));
        assert_eq!(task.front.blocked_from.as_deref(), Some("work"));
        assert!(routed.lap_limited, "report() prints the note to the lane");
        let note = routed.pause_note.expect("the stop says why");
        assert!(
            note.contains("`work`") && note.contains(&UNBLOCK_LAP_LIMIT.to_string()),
            "the note names the step and the laps: {note}"
        );
        assert!(task.front.unblock_laps.is_empty(), "paused ends the count");
    }

    /// A pipeline whose `build` command fails after a `prep` command that
    /// passes, with an unblocker that answers `--pass --stage prep`.
    const EARLIER_COMMAND_LAPS: &str = "steps:\n  - id: prep\n    run: 'true'\n    on_pass: build\n  \
         - id: build\n    run: 'false'\n    on_pass: done\n  \
         - id: blocked\n    agent: pi\n    session: true\n";

    /// The unblocker lap is counted against the command that failed, not the
    /// earlier command the unblocker sent the task back to. A pass with
    /// `--stage prep` after `build` failed leaves its lap on `build`, where
    /// the passing of `prep` on the way back cannot end it.
    #[test]
    fn a_stage_back_to_an_earlier_command_counts_the_lap_on_the_command_that_failed() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(EARLIER_COMMAND_LAPS, "build");
        task.front.steps.insert("queued->prep".into(), 1);

        let routed = route(
            &mut task,
            &pipeline,
            "blocked",
            Outcome::Pass,
            Some("prep"),
            0,
        )
        .unwrap();

        assert_eq!(routed.destination, "prep");
        assert_eq!(
            task.front.unblock_laps.get("build"),
            Some(&1),
            "the lap must sit on `build`, the command that failed: {:?}",
            task.front.unblock_laps
        );
        assert!(
            !task.front.unblock_laps.contains_key("prep"),
            "the lap must not sit on the earlier command: {:?}",
            task.front.unblock_laps
        );
    }

    /// Writes the road a lap takes after the unblocker's pass, the way the
    /// dispatcher does: the task takes each step in `road`, a command that
    /// passes on to its `on_pass` ends its own laps through
    /// [`crate::task::Frontmatter::end_unblock_laps`], and the task rests on
    /// `blocked` with `origin` as the step it stopped at. `route` alone never
    /// runs that clear, which is how a bound this crate called tested went
    /// unmet.
    fn walk_road_to_blocked(task: &mut Task, pipeline: &Pipeline, origin: &str, road: &[&str]) {
        for step in road {
            let before = task.stage().to_string();
            task.set_stage(step, None);
            let passed = pipeline
                .step(&before)
                .is_some_and(|s| s.run.is_some() && s.on_pass.as_deref() == Some(*step));
            if passed {
                task.front.end_unblock_laps(&before);
            }
        }
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some(origin.to_string());
    }

    /// Drives an unattended unblocker that answers `stage` every time. The
    /// task first fails along `first_failure` and rests on `blocked`. Each of
    /// the `UNBLOCK_LAP_LIMIT` passes sends it back, and the pass after them
    /// parks it, so four unblocker lanes run in all.
    fn assert_parked_after_the_lap_limit(
        yaml: &str,
        origin: &str,
        stage: Option<&str>,
        first_failure: &[&str],
        road: &[&str],
    ) {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(yaml, origin);
        // A `--stage` may only name a step the task has run.
        if let Some(stage) = stage {
            task.front.steps.insert(format!("queued->{stage}"), 1);
        }
        walk_road_to_blocked(&mut task, &pipeline, origin, first_failure);
        let mut lanes = 0;
        loop {
            lanes += 1;
            let routed = route(&mut task, &pipeline, "blocked", Outcome::Pass, stage, 0).unwrap();
            if routed.destination == crate::pipeline::PAUSED {
                assert!(routed.lap_limited, "{:?}", routed.pause_note);
                break;
            }
            assert!(
                lanes <= UNBLOCK_LAP_LIMIT + 1,
                "lane {lanes} still started: {:?}",
                task.front.unblock_laps
            );
            task.set_stage(&routed.destination, None);
            // The landing is the first step of the road, so it is not taken
            // twice.
            walk_road_to_blocked(&mut task, &pipeline, origin, road);
        }
        assert_eq!(lanes, UNBLOCK_LAP_LIMIT + 1, "four unblocker lanes in all");
        assert!(task.front.unblock_laps.is_empty(), "paused ends the count");
    }

    /// Road A: the unblocker names an earlier command, and that command
    /// passes on the way back to the one that keeps failing.
    ///
    /// Fails before the fix: the lap was counted on `prep`, which the
    /// dispatcher's clear then ended, so no lane count was ever reached.
    #[test]
    fn a_stage_to_an_earlier_command_is_parked_after_the_lap_limit() {
        assert_parked_after_the_lap_limit(
            EARLIER_COMMAND_LAPS,
            "build",
            Some("prep"),
            &[],
            &["build"],
        );
    }

    /// Road B: the unblocker names an earlier agent step, and a command that
    /// passes sits between it and the one that keeps failing.
    ///
    /// Fails before the fix: `fmt` passing cleared the whole count.
    #[test]
    fn a_stage_past_a_passing_command_is_parked_after_the_lap_limit() {
        let yaml = "steps:\n  - id: implement\n    agent: pi\n    on_pass: fmt\n  \
             - id: fmt\n    run: 'true'\n    on_pass: test\n  \
             - id: test\n    run: 'false'\n    on_pass: done\n  \
             - id: blocked\n    agent: pi\n    session: true\n";
        assert_parked_after_the_lap_limit(yaml, "test", Some("implement"), &[], &["fmt", "test"]);
    }

    /// Road C: a plain pass, with two gates failing back to one agent step,
    /// the first of which passes on every lap (the tail of `impl.yml`).
    ///
    /// Fails before the fix: `test` passing cleared the whole count.
    #[test]
    fn a_plain_pass_past_a_passing_gate_is_parked_after_the_lap_limit() {
        let yaml = "steps:\n  - id: e2e\n    agent: pi\n    loop: 2\n    on_pass: test\n  \
             - id: test\n    run: 'true'\n    on_pass: suite\n    on_fail: e2e\n  \
             - id: suite\n    run: 'false'\n    on_pass: done\n    on_fail: e2e\n  \
             - id: blocked\n    agent: pi\n    session: true\n";
        assert_parked_after_the_lap_limit(yaml, "suite", None, &[], &["e2e", "test", "suite"]);
    }

    /// Road D: commands only. `build` fails into `clean`, whose pass goes
    /// back to `build`, and the task stops on `clean` because `build`'s
    /// `loop:` is spent. The count has to sit on `build`; on `clean` it ends
    /// the moment `clean` passes.
    ///
    /// Fails before the fix: the lap was counted on `clean`.
    #[test]
    fn a_command_only_cycle_is_parked_after_the_lap_limit() {
        let yaml = "steps:\n  - id: build\n    run: 'false'\n    loop: 3\n    on_pass: done\n    \
             on_fail: clean\n  - id: clean\n    run: 'true'\n    on_pass: build\n  \
             - id: blocked\n    agent: pi\n    session: true\n";
        assert_parked_after_the_lap_limit(
            yaml,
            "clean",
            None,
            &["build", "clean"],
            &["build", "clean"],
        );
    }

    /// Road E: a failure that reaches the step the task stops at through a
    /// command that passes. `build` fails into `clean`, `clean` and `prep`
    /// pass on to `build`, and the task stops on `prep` when `build`'s `loop:`
    /// is spent. `build` is the command that failed, though neither
    /// command that passes between names it in an `on_fail`.
    ///
    /// Fails before the fix: the lap was counted on `prep`, whose pass ended
    /// the count on every lap.
    #[test]
    fn a_failure_behind_two_passing_commands_is_parked_after_the_lap_limit() {
        let yaml = "steps:\n  - id: build\n    run: 'false'\n    loop: 3\n    on_pass: done\n    \
             on_fail: clean\n  - id: clean\n    run: 'true'\n    on_pass: prep\n  \
             - id: prep\n    run: 'true'\n    on_pass: build\n  \
             - id: blocked\n    agent: pi\n    session: true\n";
        assert_parked_after_the_lap_limit(
            yaml,
            "prep",
            None,
            &["build", "clean", "prep"],
            &["build", "clean", "prep"],
        );
    }

    /// Road F: the task stops on an agent step. `build` fails back to
    /// `implement`, `review` follows it, and `build`'s `loop:` refuses the
    /// arrival from `review`, so the task stops on `review`, which is no
    /// command. The unblocker answers `--stage implement`.
    ///
    /// Fails before the fix: nothing was counted when the step the task
    /// stopped at was an agent step, and the pass cleared the map.
    #[test]
    fn a_stage_back_when_the_task_stopped_on_an_agent_is_parked_after_the_lap_limit() {
        let yaml = "steps:\n  - id: implement\n    agent: pi\n    on_pass: review\n  \
             - id: review\n    agent: pi\n    on_pass: build\n  \
             - id: build\n    run: 'false'\n    loop: 3\n    on_pass: done\n    \
             on_fail: implement\n  - id: blocked\n    agent: pi\n    session: true\n";
        assert_parked_after_the_lap_limit(
            yaml,
            "review",
            Some("implement"),
            &["implement", "review", "build", "implement", "review"],
            &["review", "build", "implement", "review"],
        );
    }

    /// Two commands failed back during the lap, but the first in file order
    /// has since passed. The count goes on the one still failing, or the
    /// first one's pass would end it.
    #[test]
    fn a_command_that_failed_and_then_passed_does_not_take_the_lap() {
        let yaml = "steps:\n  - id: lint\n    run: 'true'\n    loop: 2\n    on_pass: build\n    \
             on_fail: fix\n  - id: build\n    run: 'false'\n    loop: 3\n    \
             on_pass: done\n    on_fail: fix\n  \
             - id: fix\n    run: 'true'\n    on_pass: lint\n  \
             - id: blocked\n    agent: pi\n    session: true\n";
        let (mut task, pipeline) = blocked_task_for_unblock_laps(yaml, "fix");
        // `lint` failed once and passed on the next run; `build` is failing.
        for step in ["lint", "fix", "lint", "build", "fix"] {
            task.set_stage(step, None);
        }
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("fix".into());

        route(&mut task, &pipeline, "blocked", Outcome::Pass, None, 0).unwrap();

        assert_eq!(task.front.unblock_laps.get("build"), Some(&1));
        assert!(!task.front.unblock_laps.contains_key("lint"));
    }

    /// A command that is fixed ends its own count, and only its own.
    #[test]
    fn a_passing_command_ends_only_its_own_laps() {
        let mut front = Task::parse(
            std::path::PathBuf::new(),
            "---\nid: laps\nstage: queued\nunblock_laps:\n  build: 2\n  prep: 1\n---\n",
        )
        .unwrap()
        .front;
        front.end_unblock_laps("prep");
        assert_eq!(front.unblock_laps.get("build"), Some(&2));
        assert!(!front.unblock_laps.contains_key("prep"));
    }

    /// The park is worded the way the Status Log shows it: the command, the
    /// laps, where the task went and the command to resume it with.
    #[test]
    fn the_park_note_names_the_command_the_laps_and_the_resume() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(DIRECT_LAPS, "work");
        task.front
            .unblock_laps
            .insert("work".into(), UNBLOCK_LAP_LIMIT);
        let routed = route(&mut task, &pipeline, "blocked", Outcome::Pass, None, 0).unwrap();
        assert_eq!(
            routed.pause_note.as_deref(),
            Some(
                "`work` still fails after 3 unblocker laps — parked on `paused`.\n    \
                 Make `work` pass, then: spoolway resume laps"
            )
        );
    }

    /// The same cycle through a gate that fails back to the agent step behind
    /// it. The task stops on `build`, so the pass is carried past it onto
    /// `gate`, and `gate`'s failure runs through `build` before the task is
    /// blocked again. The count has to be kept on `gate` across that.
    #[test]
    fn a_gate_that_fails_back_to_an_agent_is_parked_after_the_lap_limit() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(GATE_LAPS, "build");
        for lap in 1..=UNBLOCK_LAP_LIMIT {
            let routed = one_failing_lap(&mut task, &pipeline, "build", &["gate", "build"]);
            assert_eq!(routed.destination, "gate", "lap {lap} is still handed back");
        }
        let routed = one_failing_lap(&mut task, &pipeline, "build", &["gate", "build"]);
        assert_eq!(routed.destination, crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("build"));
        assert_eq!(task.front.blocked_from.as_deref(), Some("build"));
        let note = routed.pause_note.expect("the stop says why");
        assert!(
            note.contains("`gate`") && note.contains(&UNBLOCK_LAP_LIMIT.to_string()),
            "the note names the failing command and the laps: {note}"
        );
        assert!(task.front.unblock_laps.is_empty(), "paused ends the count");
    }

    /// An unblocker that always answers `--stage <the failing command>` is
    /// parked after the same three laps as one that answers plain `--pass`.
    /// Before the count watched the command, every `--stage` pass cleared it
    /// and the loop below never ended.
    #[test]
    fn a_stage_back_onto_the_failing_command_is_parked_after_the_lap_limit() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(DIRECT_LAPS, "work");
        // A `--stage` may only name a step the task has run.
        task.front.steps.insert("queued->work".into(), 1);
        let pass = |task: &mut Task| {
            route(task, &pipeline, "blocked", Outcome::Pass, Some("work"), 0).unwrap()
        };
        for lap in 1..=UNBLOCK_LAP_LIMIT {
            let routed = pass(&mut task);
            assert_eq!(routed.destination, "work", "lap {lap} is still handed back");
            task.set_stage("work", None);
            task.set_stage(crate::pipeline::BLOCKED, None);
            task.front.blocked_from = Some("work".into());
        }
        let routed = pass(&mut task);
        assert_eq!(routed.destination, crate::pipeline::PAUSED);
        assert!(routed.lap_limited);
        let note = routed.pause_note.expect("the stop says why");
        assert!(note.contains("`work`") && note.contains(&UNBLOCK_LAP_LIMIT.to_string()));
    }

    /// An agent step that runs before a command that always fails, with the
    /// command's pass going on to a later agent step.
    const BEFORE_LAPS: &str = "steps:\n  - id: implement\n    agent: pi\n    on_pass: work\n  \
         - id: work\n    run: 'false'\n    on_pass: review\n  \
         - id: review\n    agent: pi\n    on_pass: done\n  \
         - id: blocked\n    agent: pi\n    session: true\n";

    /// An unblocker that routes back through an earlier agent step with
    /// `--stage` is counted too, against the command the task stopped at: the
    /// task runs `implement` and reaches `work` again.
    #[test]
    fn a_stage_back_through_an_agent_step_is_counted_against_the_command() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(BEFORE_LAPS, "work");
        task.front.steps.insert("queued->implement".into(), 1);
        task.front.steps.insert("implement->work".into(), 1);
        let pass = |task: &mut Task| {
            route(
                task,
                &pipeline,
                "blocked",
                Outcome::Pass,
                Some("implement"),
                0,
            )
            .unwrap()
        };
        for _ in 0..UNBLOCK_LAP_LIMIT {
            let routed = pass(&mut task);
            assert_eq!(routed.destination, "implement");
            task.set_stage("implement", None);
            task.set_stage("work", None);
            task.set_stage(crate::pipeline::BLOCKED, None);
            task.front.blocked_from = Some("work".into());
        }
        assert_eq!(
            task.front.unblock_laps.get("work"),
            Some(&UNBLOCK_LAP_LIMIT)
        );
        let routed = pass(&mut task);
        assert_eq!(routed.destination, crate::pipeline::PAUSED);
        assert!(routed.lap_limited);
    }

    /// A `--stage` to a step whose road never returns to the command is not
    /// the cycle: the command is not run again, so the lap it would have
    /// counted must not outlive the move and be inherited by a later failure.
    #[test]
    fn a_stage_past_the_command_does_not_leave_a_lap_behind() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(DIRECT_LAPS, "work");
        task.front.unblock_laps.insert("work".into(), 2);
        task.front.steps.insert("work->check".into(), 1);
        let routed = route(
            &mut task,
            &pipeline,
            "blocked",
            Outcome::Pass,
            Some("check"),
            0,
        )
        .unwrap();
        assert_eq!(routed.destination, "check");
        assert!(task.front.unblock_laps.is_empty());
    }

    /// An agent step that blocked on its own, ahead of a command that never
    /// failed, is not a failing command: `--stage <that agent>` must not count
    /// laps against the command after it.
    #[test]
    fn a_stage_back_to_an_agent_that_blocked_on_its_own_is_not_counted() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(BEFORE_LAPS, "implement");
        task.front.steps.insert("queued->implement".into(), 1);
        for _ in 0..=UNBLOCK_LAP_LIMIT + 2 {
            let routed = route(
                &mut task,
                &pipeline,
                "blocked",
                Outcome::Pass,
                Some("implement"),
                0,
            )
            .unwrap();
            assert_eq!(routed.destination, "implement");
            task.set_stage("implement", None);
            task.set_stage(crate::pipeline::BLOCKED, None);
            task.front.blocked_from = Some("implement".into());
        }
        assert!(task.front.unblock_laps.is_empty());
    }

    /// `build` blocked on its own, so the gate behind it never failed: with no
    /// `gate->build` hop since the last unblocker pass, `--stage build` is not
    /// a lap against the gate. Dropping the hop check makes this count.
    #[test]
    fn a_stage_back_to_a_gate_agent_that_blocked_on_its_own_is_not_counted() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(GATE_LAPS, "build");
        task.front.steps.insert("queued->build".into(), 1);
        for _ in 0..=UNBLOCK_LAP_LIMIT + 2 {
            let routed = route(
                &mut task,
                &pipeline,
                "blocked",
                Outcome::Pass,
                Some("build"),
                0,
            )
            .unwrap();
            assert_eq!(routed.destination, "build");
            task.set_stage("build", None);
            task.set_stage(crate::pipeline::BLOCKED, None);
            task.front.blocked_from = Some("build".into());
        }
        assert!(task.front.unblock_laps.is_empty());
    }

    /// A gate failure from an earlier lap is spent once an unblocker pass has
    /// answered it. If `build` then blocks on its own, the next `--stage build`
    /// must not count against a gate that did not fail this time. Reading the
    /// lifetime launch history instead of this lap's hops makes this count.
    #[test]
    fn a_gate_failure_an_unblocker_pass_already_answered_is_not_counted_again() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(GATE_LAPS, "build");
        task.front.rounds.insert("gate->build".into(), 1);
        task.front.steps.insert("queued->build".into(), 1);
        task.front.steps.insert("gate->build".into(), 1);
        let pass = |task: &mut Task| {
            route(task, &pipeline, "blocked", Outcome::Pass, Some("build"), 0).unwrap()
        };
        pass(&mut task);
        assert_eq!(task.front.unblock_laps.get("gate"), Some(&1));
        // The gate passes later, which clears its count, and `build` blocks on
        // its own without the gate failing again.
        task.front.unblock_laps.clear();
        task.set_stage("build", None);
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("build".into());
        pass(&mut task);
        assert!(task.front.unblock_laps.is_empty());
    }

    /// The same for a gate that fails back to the agent behind it: the task
    /// stops on that agent, so `--stage <that agent>` has an agent for both
    /// origin and landing, and the lap is counted against the gate.
    #[test]
    fn a_stage_back_to_the_agent_behind_a_failing_gate_is_counted() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(GATE_LAPS, "build");
        task.front.steps.insert("queued->build".into(), 1);
        // The gate's failure that sent the task back to `build`.
        task.front.rounds.insert("gate->build".into(), 1);
        for _ in 0..UNBLOCK_LAP_LIMIT {
            let routed = route(
                &mut task,
                &pipeline,
                "blocked",
                Outcome::Pass,
                Some("build"),
                0,
            )
            .unwrap();
            assert_eq!(routed.destination, "build");
            task.set_stage("build", None);
            task.set_stage("gate", None);
            task.set_stage("build", None);
            task.set_stage(crate::pipeline::BLOCKED, None);
            task.front.blocked_from = Some("build".into());
        }
        assert_eq!(
            task.front.unblock_laps.get("gate"),
            Some(&UNBLOCK_LAP_LIMIT)
        );
        let routed = route(
            &mut task,
            &pipeline,
            "blocked",
            Outcome::Pass,
            Some("build"),
            0,
        )
        .unwrap();
        assert_eq!(routed.destination, crate::pipeline::PAUSED);
        let note = routed.pause_note.expect("the stop says why");
        assert!(
            note.contains("`gate`"),
            "the note names the command: {note}"
        );
    }

    /// A pass onto an agent step is the unblocker standing in for that step's
    /// work, not another lap onto a command, so it is not counted however
    /// often it happens.
    #[test]
    fn an_unblocker_pass_onto_an_agent_step_is_not_counted() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(DIRECT_LAPS, "check");
        for _ in 0..=UNBLOCK_LAP_LIMIT + 2 {
            let routed = one_failing_lap(&mut task, &pipeline, "check", &[]);
            assert_eq!(routed.destination, "review");
            task.set_stage(crate::pipeline::BLOCKED, None);
            task.front.blocked_from = Some("check".into());
        }
        assert!(task.front.unblock_laps.is_empty());
    }

    /// A pass that does not land on a command step ends the count, so laps
    /// from an earlier failure of the command do not carry over to a later
    /// one.
    #[test]
    fn a_pass_onto_an_agent_step_ends_the_unblock_lap_count() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(DIRECT_LAPS, "work");
        for _ in 0..UNBLOCK_LAP_LIMIT {
            one_failing_lap(&mut task, &pipeline, "work", &[]);
        }
        assert_eq!(
            task.front.unblock_laps.get("work"),
            Some(&UNBLOCK_LAP_LIMIT)
        );
        task.front.blocked_from = Some("check".into());
        let routed = one_failing_lap(&mut task, &pipeline, "check", &[]);
        assert_eq!(routed.destination, "review");
        assert!(task.front.unblock_laps.is_empty());
        task.set_stage("work", None);
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("work".into());
        let routed = one_failing_lap(&mut task, &pipeline, "work", &[]);
        assert_eq!(routed.destination, "work", "the count started over");
    }

    /// An unblocker that gives up (`--block` from `blocked` parks the task on
    /// `paused`) ends the count, so the person's resume gets the full
    /// `UNBLOCK_LAP_LIMIT` laps again. Before the count was cleared there, the
    /// entry for `work` survived the park and the last assertion saw it.
    #[test]
    fn an_unblocker_that_gives_up_ends_the_unblock_lap_count() {
        let (mut task, pipeline) = blocked_task_for_unblock_laps(DIRECT_LAPS, "work");
        one_failing_lap(&mut task, &pipeline, "work", &[]);
        assert_eq!(task.front.unblock_laps.get("work"), Some(&1));
        let routed = route(&mut task, &pipeline, "blocked", Outcome::Block, None, 0).unwrap();
        assert_eq!(routed.destination, crate::pipeline::PAUSED);
        assert!(
            task.front.unblock_laps.is_empty(),
            "the give-up ends the count"
        );
    }

    /// A three-step forward chain, each step reached by exactly one hop, plus
    /// a staffed `blocked` — enough steps for a `--stage` naming an
    /// already-run one to land somewhere other than where it started.
    fn three_step_staffed_pipelines() -> Pipelines {
        let yaml = "steps:\n  \
                     - id: implement\n    agent: pi\n    on_pass: review\n  \
                     - id: review\n    agent: pi\n    on_pass: look\n  \
                     - id: look\n    agent: pi\n    on_pass: done\n  \
                     - id: blocked\n    agent: pi\n    session: true\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert("default".into(), pipeline);
        pipelines
    }

    /// The mockup itself: a `--pass --stage implement` off `blocked` lands
    /// exactly on `implement`, one of the steps this task's own `steps:`
    /// says it has already run — not carried one step past it the way a
    /// plain `--pass` would be, since naming a step by hand is the
    /// unblocker choosing where this goes, not vouching for its work.
    #[test]
    fn a_staged_pass_from_blocked_lands_on_the_named_step_the_task_has_run() {
        let (repo, _root_guard) = fixture("staged-pass-lands");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "confirm-dialog", &[]);
        let pipelines = three_step_staffed_pipelines();

        let mut task = queued(&repo, "confirm-dialog");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.bank_launch("implement", "review");
        task.bank_launch("review", "look");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("look".into());
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("confirm-dialog".into()),
                stage: Some("implement".into()),
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("the finding is real; the fix belongs to the implementer".into()),
                handoff: vec![],
            },
            None,
        )
        .unwrap();

        assert_eq!(queued(&repo, "confirm-dialog").stage(), "implement");
    }

    /// A step whose launch failed never ran a lane, yet it is where the task
    /// was blocked. The unblocker's brief names that step, so a staged pass
    /// naming it lands on it. A later step the task never ran stays refused.
    #[test]
    fn a_staged_pass_naming_the_step_blocked_at_lands_there_though_it_never_launched() {
        let (repo, _root_guard) = fixture("staged-pass-unlaunched");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "confirm-dialog", &[]);
        let pipelines = three_step_staffed_pipelines();

        let mut task = queued(&repo, "confirm-dialog");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("review".into());
        task.save().unwrap();
        assert_eq!(task.steps_at("review"), 0, "review never launched");

        let args = |stage: &str| ReportArgs {
            task: Some("confirm-dialog".into()),
            stage: Some(stage.into()),
            pass: true,
            fail: false,
            block: false,
            pause: false,
            message: Some("the launch failed; run it again".into()),
            handoff: vec![],
        };

        let err = report(&repo, &pipelines, &args("look"), None).unwrap_err();
        assert!(
            format!("{err:#}").contains("has never been at `look`"),
            "{err:#}"
        );
        assert_eq!(
            queued(&repo, "confirm-dialog").stage(),
            crate::pipeline::BLOCKED
        );

        report(&repo, &pipelines, &args("review"), None).unwrap();
        assert_eq!(queued(&repo, "confirm-dialog").stage(), "review");
    }

    /// An unblocker's own `--pass --stage` into a step that had spent its
    /// `loop:` lands there: leaving `blocked` starts every count again, so the
    /// step is not refused for the arrivals that got the task stopped.
    #[test]
    fn a_staged_pass_from_blocked_into_a_spent_step_lands_there() {
        let (repo, _root_guard) = fixture("staged-pass-spent");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "confirm-dialog", &[]);

        let yaml = "steps:\n  \
                     - id: implement\n    agent: pi\n    loop: 1\n    on_pass: review\n  \
                     - id: review\n    agent: pi\n    on_pass: look\n  \
                     - id: look\n    agent: pi\n    on_pass: done\n  \
                     - id: blocked\n    agent: pi\n    session: true\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert("default".into(), pipeline);

        let mut task = queued(&repo, "confirm-dialog");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.bank_launch("implement", "review");
        task.bank_launch("review", "look");
        // `implement`'s one allowed arrival is already spent, by the cold
        // start `bank_launch` alone does not bank.
        task.front.arrivals.insert("implement".into(), 1);
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("look".into());
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("confirm-dialog".into()),
                stage: Some("implement".into()),
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("the finding is real; the fix belongs to the implementer".into()),
                handoff: vec![],
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "confirm-dialog");
        assert_eq!(task.stage(), "implement");
        assert_eq!(
            task.rounds_at("implement"),
            1,
            "the counts were reset on the way out, so this is the first arrival again"
        );
    }

    /// An unblocker may not close a task as `done`: that skips every step
    /// left, so it is a person's call. The refusal says where a person makes
    /// it, and nothing is written — not even the lane's `--handoff`.
    #[test]
    fn a_staged_pass_to_done_from_blocked_is_left_to_a_person() {
        let (repo, _root_guard) = fixture("staged-pass-done");
        add(&repo, "b-noop", &[]);
        let pipelines = three_step_staffed_pipelines();

        let mut task = queued(&repo, "b-noop");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("look".into());
        task.save().unwrap();
        let before = std::fs::read_to_string(&task.path).unwrap();

        let err = report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("b-noop".into()),
                stage: Some(crate::pipeline::DONE.into()),
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("work already on main".into()),
                handoff: vec!["nothing left to do".into()],
            },
            None,
        )
        .unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "only a person can close a task as `done`. pass, block, or name a step to run \
             instead; a person can close it from the board's resume popup or with \
             `spoolway resume b-noop --stage done`."
        );
        assert_eq!(std::fs::read_to_string(&task.path).unwrap(), before);
    }

    /// A lane's `--stage` that `route` refuses is written to the problem log
    /// like the refusals before it. Before this, only the checks ahead of
    /// `route` wrote `lane.refused-command`, and this one reached the lane's
    /// stderr alone.
    #[test]
    fn a_lane_s_refused_stage_is_written_to_the_problem_log() {
        let (repo, _root_guard) = fixture("staged-pass-refused-logged");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "confirm-dialog", &[]);
        let pipelines = three_step_staffed_pipelines();

        let mut task = queued(&repo, "confirm-dialog");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("implement".into());
        task.save().unwrap();
        let args = ReportArgs {
            task: Some("confirm-dialog".into()),
            stage: Some("handover".into()),
            pass: true,
            fail: false,
            block: false,
            pause: false,
            message: Some("done".into()),
            handoff: vec![],
        };
        let log = || std::fs::read_to_string(crate::problem_log::path(&repo)).unwrap_or_default();

        report(&repo, &pipelines, &args, None).expect_err("a stage never run is refused");
        assert!(!log().contains("lane.refused-command"), "{}", log());

        report(&repo, &pipelines, &args, Some(crate::pipeline::BLOCKED))
            .expect_err("a lane's stage never run is refused");
        let log = log();
        let line = log
            .lines()
            .find(|line| line.contains("lane.refused-command"))
            .expect("the lane's refusal is written");
        assert!(line.contains("task=confirm-dialog step=blocked"), "{line}");
        assert!(line.contains("`spoolway report --stage`"), "{line}");
        assert!(line.contains("has never been at `handover`"), "{line}");
    }

    /// The other half of the mockup: naming a step this task has never run a
    /// lane at is refused, and the refusal names exactly the steps `steps:`
    /// says it has — in pipeline order, not the map's own key order.
    #[test]
    fn a_staged_pass_naming_a_step_never_run_is_refused() {
        let (repo, _root_guard) = fixture("staged-pass-refused");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "confirm-dialog", &[]);
        let pipelines = three_step_staffed_pipelines();

        let mut task = queued(&repo, "confirm-dialog");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.bank_launch("implement", "review");
        task.bank_launch("review", "look");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("look".into());
        task.save().unwrap();

        let err = report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("confirm-dialog".into()),
                stage: Some("handover".into()),
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("done".into()),
                handoff: vec![],
            },
            None,
        )
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(
            err.contains("has never been at `handover`")
                && err.contains("`implement`, `review`, `look`"),
            "{err}"
        );

        // Refused outright: the task never moved off `blocked`.
        assert_eq!(
            queued(&repo, "confirm-dialog").stage(),
            crate::pipeline::BLOCKED
        );
    }

    /// Three steps, the middle one gated — so a plain `--pass` off `blocked`,
    /// a `--stage` naming the gate itself, and a `--stage` naming a step past
    /// it can all be told apart against the same graph.
    fn gated_middle_staffed_pipelines() -> Pipelines {
        let yaml = "steps:\n  \
                     - id: implement\n    agent: pi\n    on_pass: review\n  \
                     - id: review\n    agent: pi\n    on_pass: look\n  \
                     - id: look\n    agent: pi\n    gate: true\n    on_pass: e2e\n  \
                     - id: e2e\n    agent: pi\n    on_pass: done\n  \
                     - id: blocked\n    agent: pi\n    session: true\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert("default".into(), pipeline);
        pipelines
    }

    /// An unblocker's pass held at its origin's gate answers to the same
    /// rule as a lane's own: refused bare, naming the origin's gate, with
    /// the task file untouched, and taken once it carries a handoff, which
    /// lands in `## Handoff` credited to `blocked`.
    #[test]
    fn an_unblockers_held_pass_needs_a_handoff_too() {
        let (repo, _root_guard) = fixture("blocked-pass-held-handoff");
        add(&repo, "tab-shell", &[]);
        let pipelines = gated_middle_staffed_pipelines();
        let mut task = queued(&repo, "tab-shell");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.bank_launch("implement", "review");
        task.bank_launch("review", "look");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("look".into());
        task.save().unwrap();
        let before = std::fs::read_to_string(&task.path).unwrap();

        let refusal = report_with_handoffs(&repo, &pipelines, "tab-shell", Outcome::Pass, &[])
            .unwrap_err()
            .to_string();
        assert!(
            refusal.starts_with("this pass is held at `look`'s gate for a person"),
            "{refusal}"
        );
        assert_eq!(std::fs::read_to_string(&task.path).unwrap(), before);

        report_with_handoffs(&repo, &pipelines, "tab-shell", Outcome::Pass, &["fixed it"]).unwrap();
        let task = queued(&repo, "tab-shell");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("look"));
        assert_eq!(
            task.section("## Handoff").unwrap().trim(),
            "- `blocked` — fixed it"
        );
    }

    /// The decision the task is named for: the gate belongs to the step,
    /// whoever does its work. A task blocked at `look` — which `look`'s own
    /// `gate: true` would have held had its own lane reported the pass — is
    /// held exactly the same way once an unblocker's `--pass` stands in for
    /// that step instead, on `paused` at `look`'s own gate rather than
    /// carried on to `e2e`. A later `spoolway resume` takes `look`'s own
    /// `on_pass`, not `look` itself — the unblocker's pass is still taken at
    /// its word, the same as an ungated one would be.
    #[test]
    fn a_pass_from_blocked_is_held_at_the_origins_own_gate() {
        let (repo, _root_guard) = fixture("blocked-pass-origin-gate");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "tab-shell", &[]);
        let pipelines = gated_middle_staffed_pipelines();

        let mut task = queued(&repo, "tab-shell");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.bank_launch("implement", "review");
        task.bank_launch("review", "look");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("look".into());
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "tab-shell", Outcome::Pass);

        let task = queued(&repo, "tab-shell");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("look"));
        assert_eq!(task.front.paused_by.as_deref(), Some("gate"));
        assert_eq!(
            task.front.blocked_from, None,
            "cleared the same way an ordinary gate hold leaves it — nothing here is a \
             caught block for `spoolway resume` to hand back to `blocked`"
        );

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "tab-shell".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(
            queued(&repo, "tab-shell").stage(),
            "e2e",
            "`look`'s own `on_pass`, not `look` itself — the unblocker's pass still stands \
             in for finished work"
        );
    }

    /// A task whose own `gate_at` names `blocked` is held after its unblocker
    /// passes, and resuming it carries it where that pass would have gone
    /// unheld: the `on_pass` of the step it stopped at, not back onto
    /// `blocked` for a second unblocker lane. `resume_road`, which `queue
    /// route` and the board's `(next)` row read, names the same step.
    #[test]
    fn a_caught_unblocker_pass_resumes_where_the_pass_would_have_gone() {
        let (repo, _root_guard) = fixture("gate-at-blocked-pass");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "tab-shell", &[]);
        let pipelines = gated_middle_staffed_pipelines();

        let mut task = queued(&repo, "tab-shell");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("implement".into());
        task.front.gate_at = Some(crate::pipeline::BLOCKED.into());
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "tab-shell", Outcome::Pass);

        let task = queued(&repo, "tab-shell");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(
            task.front.paused_at.as_deref(),
            Some(crate::pipeline::BLOCKED)
        );
        assert_eq!(
            resume_road(&task, &pipelines).unwrap().destination(),
            "review",
            "an unheld pass from `blocked` at `implement` goes to its `on_pass`"
        );

        resume(&repo, &pipelines, &resume_args("tab-shell", None), None).unwrap();
        let task = queued(&repo, "tab-shell");
        assert_eq!(task.stage(), "review");
        assert_eq!(task.front.paused_at, None);
    }

    /// The held pass keeps the step the task stopped at, so a task blocked
    /// past the entry resumes to that step's `on_pass`, not the entry's.
    #[test]
    fn a_caught_unblocker_pass_keeps_a_stopped_step_past_the_entry() {
        let (repo, _root_guard) = fixture("gate-at-blocked-mid");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "tab-shell", &[]);
        let pipelines = gated_middle_staffed_pipelines();

        let mut task = queued(&repo, "tab-shell");
        task.bank_launch(crate::pipeline::QUEUED, "review");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("review".into());
        task.front.gate_at = Some(crate::pipeline::BLOCKED.into());
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "tab-shell", Outcome::Pass);

        let task = queued(&repo, "tab-shell");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(
            resume_road(&task, &pipelines).unwrap().destination(),
            "look",
            "an unheld pass from `blocked` at `review` goes to its `on_pass`"
        );

        resume(&repo, &pipelines, &resume_args("tab-shell", None), None).unwrap();
        let task = queued(&repo, "tab-shell");
        assert_eq!(task.stage(), "look");
        assert_eq!(
            task.front.blocked_from, None,
            "the resume clears `blocked_from` as an unheld pass from `blocked` does"
        );
    }

    /// An unblocker that answers `--pass --stage review` on a `gate_at:
    /// blocked` task is held on `paused`, and the resume goes to `review`, the
    /// step it named, rather than to `review`'s `on_pass` where the task never
    /// runs that review again.
    #[test]
    fn a_held_unblocker_pass_resumes_on_the_step_it_named() {
        let (repo, _root_guard) = fixture("gate-at-blocked-stage");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "named", &[]);
        let pipelines = held_pass_pipelines();

        let mut task = queued(&repo, "named");
        task.bank_launch(crate::pipeline::QUEUED, "review");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("review".into());
        task.front.gate_at = Some(crate::pipeline::BLOCKED.into());
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("named".into()),
                stage: Some("review".into()),
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: None,
                handoff: vec!["what it did".into()],
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "named");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(
            resume_road(&task, &pipelines).unwrap().destination(),
            "review",
            "the road names the step the unblocker asked for"
        );

        resume(&repo, &pipelines, &resume_args("named", None), None).unwrap();
        let task = queued(&repo, "named");
        assert_eq!(task.stage(), "review");
        assert_eq!(
            task.front.held_pass_to, None,
            "the resume spends the record"
        );
        assert!(
            !task.front.person_resumed,
            "the unblocker cleared the block; the person only opened the gate"
        );
    }

    /// A held unblocker pass whose stopped step has its own `gate: true` waits
    /// at that step's gate, as the unheld pass does, rather than at `blocked`.
    /// Held at `blocked`, the resume lost the stopped step and took the
    /// entry's `on_pass`.
    #[test]
    fn a_caught_unblocker_pass_at_a_gated_step_waits_at_that_gate() {
        let (repo, _root_guard) = fixture("gate-at-blocked-gated");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "tab-shell", &[]);
        let pipelines = gated_middle_staffed_pipelines();

        let mut task = queued(&repo, "tab-shell");
        task.bank_launch(crate::pipeline::QUEUED, "look");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("look".into());
        task.front.gate_at = Some(crate::pipeline::BLOCKED.into());
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "tab-shell", Outcome::Pass);

        let task = queued(&repo, "tab-shell");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("look"));
        assert_eq!(task.front.gate_at, None, "the schedule is spent");
        assert_eq!(resume_road(&task, &pipelines).unwrap().destination(), "e2e");

        resume(&repo, &pipelines, &resume_args("tab-shell", None), None).unwrap();
        assert_eq!(queued(&repo, "tab-shell").stage(), "e2e");
    }

    /// An unblocker that reports `--block` under `gate_at: blocked` said the
    /// work could not be done, so resuming that pause must not carry the task
    /// past the step it stopped at. It goes back onto `blocked`, as it did
    /// before a held pass had a road of its own.
    #[test]
    fn a_caught_unblocker_block_is_not_carried_past_the_stopped_step() {
        let (repo, _root_guard) = fixture("gate-at-blocked-block");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "tab-shell", &[]);
        let pipelines = gated_middle_staffed_pipelines();

        let mut task = queued(&repo, "tab-shell");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("implement".into());
        task.front.gate_at = Some(crate::pipeline::BLOCKED.into());
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "tab-shell", Outcome::Block);

        let task = queued(&repo, "tab-shell");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(
            resume_road(&task, &pipelines).unwrap().destination(),
            crate::pipeline::BLOCKED,
        );
    }

    /// A pipeline whose `deploy` is a `run:` step that goes on to `done` on a
    /// pass, with `blocked` staffed. It carries no `gate:` — load refuses one
    /// on a command step — because the state under test is a task an earlier
    /// release left on `paused`, which is read from the task alone.
    fn deploy_pipelines() -> Pipelines {
        let yaml = "steps:\n  \
                     - id: deploy\n    run: 'exit 1'\n    on_pass: done\n  \
                     - id: blocked\n    agent: pi\n    session: true\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert("default".into(), pipeline);
        pipelines
    }

    /// A task paused at `deploy` with `last_report` filed from
    /// `reported_from`, as an earlier release's gate left it: from `deploy`
    /// for the command's own exit, from `blocked` for an unblocker's pass.
    fn held_at_deploy(repo: &Repo, reported_from: &str) -> Task {
        add(repo, "tab-shell", &[]);
        let mut task = queued(repo, "tab-shell");
        task.set_stage(crate::pipeline::PAUSED, None);
        task.front.paused_at = Some("deploy".into());
        task.front.paused_by = Some(Gate::Step.as_str().to_string());
        task.front.last_report = Some(crate::task::LastReport {
            step: reported_from.into(),
            ..crate::task::LastReport::neutral()
        });
        task.save().unwrap();
        task
    }

    /// A task an earlier release left held at a command step, from an
    /// unblocker's pass, is resumed back onto the step rather than down its
    /// `on_pass`: the command never exited 0. `resume_road`, which `queue
    /// route` and the board's `(next)` row read, names the step too. Fails
    /// without the `command_pass_handed_back` branch of `resume_road`, which
    /// sends it to `done`.
    #[test]
    fn a_command_pass_an_unblocker_gave_is_resumed_onto_the_step() {
        let (repo, _root_guard) = fixture("held-unblocker-command-pass");
        let pipelines = deploy_pipelines();
        let task = held_at_deploy(&repo, crate::pipeline::BLOCKED);

        assert_eq!(
            resume_road(&task, &pipelines).unwrap().destination(),
            "deploy"
        );

        resume(&repo, &pipelines, &resume_args("tab-shell", None), None).unwrap();
        let task = queued(&repo, "tab-shell");
        assert_eq!(task.stage(), "deploy");
        assert_eq!(task.front.paused_at, None);
        assert_eq!(task.front.paused_by, None);
    }

    /// A pause filed from the command step itself is not an unblocker's pass,
    /// and still takes `on_pass` on resume.
    #[test]
    fn a_command_pass_the_command_gave_still_takes_on_pass() {
        let (repo, _root_guard) = fixture("held-command-own-pass");
        let pipelines = deploy_pipelines();
        let task = held_at_deploy(&repo, "deploy");

        assert_eq!(
            resume_road(&task, &pipelines).unwrap().destination(),
            "done"
        );
    }

    /// Blocks `tab-shell` at `stopped` on `gated_middle_staffed_pipelines`,
    /// after banking `banked` (each `(from, to)` in order), and returns the
    /// error a `--pass --stage <stage>` from `blocked` is refused with —
    /// asserting nothing was written.
    fn staged_pass_refusal(
        name: &str,
        stopped: &str,
        banked: &[(&str, &str)],
        stage: &str,
    ) -> String {
        let (repo, _root_guard) = fixture(name);
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "tab-shell", &[]);
        let pipelines = gated_middle_staffed_pipelines();

        let mut task = queued(&repo, "tab-shell");
        for (from, to) in banked {
            task.bank_launch(from, to);
        }
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some(stopped.into());
        task.save().unwrap();

        let err = report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("tab-shell".into()),
                stage: Some(stage.into()),
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("done".into()),
                handoff: vec![],
            },
            None,
        )
        .unwrap_err();
        assert_eq!(queued(&repo, "tab-shell").stage(), crate::pipeline::BLOCKED);
        format!("{err:#}")
    }

    /// The other half: `--stage` may not carry the task past a gate it never
    /// answered. Naming `e2e`, past `look`'s own gate, is refused by name,
    /// and the steps it offers instead stop at the gate — `e2e` has been run,
    /// but offering it back would contradict the refusal.
    #[test]
    fn a_staged_pass_from_blocked_may_not_name_a_step_past_a_gate() {
        let err = staged_pass_refusal(
            "staged-pass-past-a-gate",
            "look",
            &[
                (crate::pipeline::QUEUED, "implement"),
                ("implement", "review"),
                ("review", "look"),
                ("look", "e2e"),
            ],
            "e2e",
        );
        assert!(err.contains("stopped at `look`, which is gated"), "{err}");
        assert!(
            err.ends_with("name `look` or a step before it: `implement`, `review`, `look`"),
            "{err}"
        );
    }

    /// A task that has run nothing at or before the gate has no step to offer
    /// back, and the refusal says so rather than ending on its own colon.
    #[test]
    fn a_staged_pass_refusal_with_no_step_to_name_does_not_end_on_an_empty_list() {
        let err = staged_pass_refusal("staged-pass-empty-list", "look", &[], "e2e");
        assert!(err.contains("stopped at `look`, which is gated"), "{err}");
        assert!(
            err.ends_with(
                "this task has not run `look` or any step before it, so there is none to name — report a plain `--pass` without `--stage` instead"
            ),
            "{err}"
        );
    }

    /// A report filed from `queued` is refused for what it is, not as a step
    /// name that is not in the pipeline.
    #[test]
    fn a_report_from_queued_says_no_lane_works_there() {
        let pipelines = gated_middle_staffed_pipelines();
        let pipeline = pipelines.pipelines.get("default").unwrap();
        let (repo, _root_guard) = fixture("report-from-queued");
        add(&repo, "tab-shell", &[]);
        let mut task = queued(&repo, "tab-shell");
        let err = route(
            &mut task,
            pipeline,
            crate::pipeline::QUEUED,
            Outcome::Pass,
            None,
            0,
        )
        .err()
        .expect("a report from queued is refused");
        let err = format!("{err:#}");
        assert!(err.contains("which no lane works at"), "{err}");
        assert!(!err.contains("is not a step"), "{err}");
        assert!(err.contains("starts on its own"), "{err}");

        task.set_stage(crate::pipeline::PAUSED, None);
        let err = route(
            &mut task,
            pipeline,
            crate::pipeline::PAUSED,
            Outcome::Pass,
            None,
            0,
        )
        .err()
        .expect("a report from paused is refused");
        let err = format!("{err:#}");
        assert!(err.contains("`spoolway resume tab-shell`"), "{err}");
    }

    /// A report filed from `hook_failed` is refused for the held stage it
    /// is, and names the resume that runs the failed hook again rather than
    /// the release a plain pause is told to use.
    #[test]
    fn a_report_from_hook_failed_names_the_hook_rerun() {
        let pipelines = gated_middle_staffed_pipelines();
        let pipeline = pipelines.pipelines.get("default").unwrap();
        let (repo, _root_guard) = fixture("report-from-hook-failed");
        add(&repo, "tab-shell", &[]);
        let mut task = queued(&repo, "tab-shell");
        task.front.hook_paused = Some(crate::pipeline::QUEUED.into());
        task.set_stage(crate::pipeline::HOOK_FAILED, None);
        let err = route(
            &mut task,
            pipeline,
            crate::pipeline::HOOK_FAILED,
            Outcome::Pass,
            None,
            0,
        )
        .err()
        .expect("a report from hook_failed is refused");
        assert_eq!(
            format!("{err:#}"),
            "task `tab-shell` is hook_failed, which no lane works at, so there is no step to \
             report on — to run its hook again, run `spoolway resume tab-shell` or press `r` \
             on the board"
        );
    }

    /// A step past the gate that this task never ran is still refused for
    /// the gate, not for being unrun — the gate is what is in the way.
    #[test]
    fn a_staged_pass_past_a_gate_to_an_unrun_step_names_the_gate() {
        let err = staged_pass_refusal(
            "staged-pass-past-a-gate-unrun",
            "look",
            &[
                (crate::pipeline::QUEUED, "implement"),
                ("implement", "review"),
                ("review", "look"),
            ],
            "e2e",
        );
        assert!(!err.contains("has never been at"), "{err}");
        assert_eq!(
            err,
            "task `tab-shell` stopped at `look`, which is gated - a pass from `blocked` may \
             not name a step past it. name `look` or a step before it: `implement`, `review`, \
             `look`"
        );
    }

    /// Stopped short of the gate: the refusal names the gate further on as
    /// the gated step, not the step the task stopped at.
    #[test]
    fn a_staged_pass_stopped_short_of_the_gate_names_the_gate_after_it() {
        let err = staged_pass_refusal(
            "staged-pass-short-of-a-gate",
            "review",
            &[
                (crate::pipeline::QUEUED, "implement"),
                ("implement", "review"),
                ("review", "look"),
                ("look", "e2e"),
            ],
            "e2e",
        );
        assert!(
            err.starts_with("task `tab-shell` stopped at `review`, and `look` after it is gated"),
            "{err}"
        );
        assert!(
            err.ends_with("name `look` or a step before it: `implement`, `review`, `look`"),
            "{err}"
        );
    }

    /// Naming the gated step itself is not naming a step past it — it runs
    /// again, and its own gate holds its own pass, same as any other visit.
    #[test]
    fn a_staged_pass_may_name_the_gated_step_itself() {
        let (repo, _root_guard) = fixture("staged-pass-names-the-gate");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "tab-shell", &[]);
        let pipelines = gated_middle_staffed_pipelines();

        let mut task = queued(&repo, "tab-shell");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.bank_launch("implement", "review");
        task.bank_launch("review", "look");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("look".into());
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("tab-shell".into()),
                stage: Some("look".into()),
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("send it back for another look".into()),
                handoff: vec![],
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "tab-shell");
        assert_eq!(
            task.stage(),
            "look",
            "staged onto the gate step to run again, not held in front of it — the person \
             asked for this by name"
        );
        assert_eq!(task.front.paused_at, None);
    }

    /// A pipeline with the route `implement -> review (gate) -> ship` whose
    /// file lists `implement, ship, review`, or with the route `implement ->
    /// test -> review (gate) -> ship` whose file lists `implement, review,
    /// test, ship`. `route_first` picks which.
    fn out_of_order_pipelines(route_first: bool) -> Pipelines {
        let yaml = if route_first {
            "steps:\n  \
              - id: implement\n    agent: pi\n    on_pass: review\n  \
              - id: ship\n    agent: pi\n    on_pass: done\n  \
              - id: review\n    agent: pi\n    gate: true\n    on_pass: ship\n  \
              - id: blocked\n    agent: pi\n    session: true\n"
        } else {
            "steps:\n  \
              - id: implement\n    agent: pi\n    on_pass: test\n  \
              - id: review\n    agent: pi\n    gate: true\n    on_pass: ship\n  \
              - id: test\n    agent: pi\n    on_pass: review\n  \
              - id: ship\n    agent: pi\n    on_pass: done\n  \
              - id: blocked\n    agent: pi\n    session: true\n"
        };
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert("default".into(), pipeline);
        pipelines
    }

    /// A pipeline with the route `implement -> review (gate) -> ship` and a
    /// step `prepare` that passes to `implement`, listed after the gate.
    fn prepare_pipelines() -> Pipelines {
        let yaml = "steps:\n  \
              - id: implement\n    agent: pi\n    on_pass: review\n  \
              - id: review\n    agent: pi\n    gate: true\n    on_pass: ship\n  \
              - id: prepare\n    agent: pi\n    on_pass: implement\n  \
              - id: ship\n    agent: pi\n    on_pass: done\n  \
              - id: blocked\n    agent: pi\n    session: true\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert("default".into(), pipeline);
        pipelines
    }

    /// Blocks `tab-shell` at `implement` after banking `banked`, then reports
    /// an unblocker's `--pass --stage <stage>` against `pipelines`. Returns
    /// the result and the task's stage afterwards.
    fn staged_pass_result(
        name: &str,
        pipelines: &Pipelines,
        banked: &[(&str, &str)],
        stage: &str,
    ) -> (anyhow::Result<()>, String) {
        let (repo, _root_guard) = fixture(name);
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "tab-shell", &[]);

        let mut task = queued(&repo, "tab-shell");
        for (from, to) in banked {
            task.bank_launch(from, to);
        }
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("implement".into());
        task.save().unwrap();

        let result = report(
            &repo,
            pipelines,
            &ReportArgs {
                task: Some("tab-shell".into()),
                stage: Some(stage.into()),
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("done".into()),
                handoff: vec![],
            },
            None,
        );
        (result, queued(&repo, "tab-shell").stage().to_string())
    }

    /// Which steps lie past a gate is decided by the route the steps' `on_pass`
    /// names, not by the order the file lists them in. Here the route is
    /// `implement -> review (gate) -> ship`, so `ship` is past `review`'s
    /// gate however far up the file it is written, and the task stays on
    /// `blocked`.
    #[test]
    fn a_staged_pass_may_not_name_a_step_past_a_gate_on_the_route_whatever_the_file_order() {
        let (result, stage) = staged_pass_result(
            "staged-pass-route-past-gate",
            &out_of_order_pipelines(true),
            &[
                (crate::pipeline::QUEUED, "implement"),
                ("implement", "review"),
                ("review", "ship"),
            ],
            "ship",
        );
        let err = format!("{:#}", result.expect_err("`ship` is past `review`'s gate"));
        assert!(err.contains("`review` after it is gated"), "{err}");
        assert!(err.contains("may not name a step past it"), "{err}");
        assert_eq!(stage, crate::pipeline::BLOCKED);
    }

    /// The other direction: a step the route runs before the gate may be
    /// named, even when the file lists it after the gate. Here the route is
    /// `implement -> test -> review (gate) -> ship`, so `test` is accepted.
    #[test]
    fn a_staged_pass_may_name_a_step_before_a_gate_on_the_route_whatever_the_file_order() {
        let (result, stage) = staged_pass_result(
            "staged-pass-route-before-gate",
            &out_of_order_pipelines(false),
            &[
                (crate::pipeline::QUEUED, "implement"),
                ("implement", "test"),
            ],
            "test",
        );
        result.expect("`test` lies before `review`'s gate on the route");
        assert_eq!(stage, "test");
    }

    /// A pipeline written in route order whose gate has an `on_fail` branch
    /// listed after it: `implement -> review (gate) -> ship`, with `review`
    /// failing to `branch`. `rejoin_gate` makes the branch's pass go back to
    /// `review`; otherwise it goes straight to `ship`, around the gate.
    fn branch_pipelines(rejoin_gate: bool) -> Pipelines {
        let on_pass = if rejoin_gate { "review" } else { "ship" };
        let yaml = format!(
            "steps:\n  \
              - id: implement\n    agent: pi\n    on_pass: review\n  \
              - id: review\n    agent: pi\n    gate: true\n    on_pass: ship\n    \
              on_fail: branch\n  \
              - id: branch\n    agent: pi\n    loop: 3\n    on_pass: {on_pass}\n  \
              - id: ship\n    agent: pi\n    on_pass: done\n  \
              - id: blocked\n    agent: pi\n    session: true\n"
        );
        let pipeline = crate::pipeline::Pipeline::parse("default", &yaml).unwrap();
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert("default".into(), pipeline);
        pipelines
    }

    /// In a pipeline written in route order, a step only an `on_fail` branch
    /// reaches is still refused when it is listed after the gate, as it was
    /// when the guard read the file order. Reading the route alone would call
    /// it off the route and let it through, and a branch whose pass skips the
    /// gate would then carry the task around it. The refusal also keeps
    /// offering only the steps at or before the gate.
    #[test]
    fn a_staged_pass_may_not_name_an_on_fail_branch_listed_after_the_gate() {
        for rejoin_gate in [true, false] {
            let (result, stage) = staged_pass_result(
                "staged-pass-branch-after-gate",
                &branch_pipelines(rejoin_gate),
                &[
                    (crate::pipeline::QUEUED, "implement"),
                    ("implement", "review"),
                    ("review", "branch"),
                ],
                "branch",
            );
            let err = format!(
                "{:#}",
                result.expect_err("`branch` is listed after the gate")
            );
            assert!(err.contains("`review` after it is gated"), "{err}");
            assert!(
                err.contains("name `review` or a step before it: `implement`, `review`"),
                "{err}"
            );
            assert_eq!(stage, crate::pipeline::BLOCKED);
        }
    }

    /// A step that sits behind the origin on the route is before the gate,
    /// even when the file lists it after the gate: `prepare` passes to
    /// `implement`, the step the task was blocked at, so it may be named. The
    /// refusal for naming `ship` offers it back, too. Without the route check
    /// the file order alone called `prepare` past `review`'s gate.
    #[test]
    fn a_staged_pass_may_name_a_step_behind_the_origin_listed_after_the_gate() {
        let banked = [
            (crate::pipeline::QUEUED, "prepare"),
            ("prepare", "implement"),
        ];
        let (result, stage) = staged_pass_result(
            "staged-pass-behind-origin",
            &prepare_pipelines(),
            &banked,
            "prepare",
        );
        result.expect("`prepare` runs before `implement` and the gate");
        assert_eq!(stage, "prepare");

        let (result, _) = staged_pass_result(
            "staged-pass-behind-origin-offered",
            &prepare_pipelines(),
            &banked,
            "ship",
        );
        let err = format!("{:#}", result.expect_err("`ship` is past `review`'s gate"));
        assert!(
            err.contains("name `review` or a step before it: `implement`, `prepare`"),
            "{err}"
        );
    }

    /// `--stage` is bounded to `--pass` off `blocked` itself, the same as
    /// `--pause` — named and refused rather than silently ignored off any
    /// other step.
    #[test]
    fn a_staged_pass_is_refused_off_blocked() {
        let (repo, _root_guard) = fixture("staged-pass-off-blocked");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "confirm-dialog", &[]);
        let pipelines = three_step_staffed_pipelines();

        let mut task = queued(&repo, "confirm-dialog");
        task.set_stage("implement", None);
        task.save().unwrap();

        let err = report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("confirm-dialog".into()),
                stage: Some("review".into()),
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("done".into()),
                handoff: vec![],
            },
            None,
        )
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(
            err.contains("--stage only means anything on a `--pass` from `blocked`"),
            "{err}"
        );
        assert_eq!(queued(&repo, "confirm-dialog").stage(), "implement");
    }

    /// A staffed `blocked` banks its own arrival route the moment an
    /// unblocker's lane starts, the same as any other step — so on a real
    /// unattended run, `blocked` itself sits in `steps:` by the time
    /// `--stage` could ever be typed at all. `steps_run` excludes it
    /// anyway: naming `blocked` is refused, never accepted as a step this
    /// task has run, because a `--stage blocked` would clear `blocked_from`
    /// and leave the *next* plain `--pass` from `blocked` with nothing to
    /// carry it but the pipeline's own entry — restarting a task that may
    /// already have pushed a branch or opened a pull request.
    #[test]
    fn a_staged_pass_naming_blocked_itself_is_refused_even_though_blocked_banked_its_own_launch() {
        let (repo, _root_guard) = fixture("staged-pass-excludes-blocked");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "confirm-dialog", &[]);
        let pipelines = three_step_staffed_pipelines();

        let mut task = queued(&repo, "confirm-dialog");
        task.bank_launch(crate::pipeline::QUEUED, "implement");
        task.bank_launch("implement", "review");
        task.bank_launch("review", "look");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("look".into());
        // The staffed unblocker's own lane banking its own arrival — exactly
        // what `finish_launch_bookkeeping` does for any staffed step, `blocked` included.
        task.bank_launch("look", crate::pipeline::BLOCKED);
        task.save().unwrap();

        let err = report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("confirm-dialog".into()),
                stage: Some(crate::pipeline::BLOCKED.into()),
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("done".into()),
                handoff: vec![],
            },
            None,
        )
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(
            err.contains("has never been at `blocked`"),
            "`blocked` must be refused as a `--stage` target even though it is in `steps:`: {err}"
        );
        assert!(
            !err.contains("`blocked`,") && !err.contains(", `blocked`"),
            "`blocked` must not be named among the steps this task has run: {err}"
        );
        assert!(
            err.contains("`implement`, `review`, `look`"),
            "the three real steps should still be named: {err}"
        );
        assert_eq!(
            queued(&repo, "confirm-dialog").stage(),
            crate::pipeline::BLOCKED
        );
    }

    /// A `--block` reported from `blocked` parks on `paused` first (see
    /// `a_staffed_blocked_steps_fail_block_or_pause_lands_on_paused`), and
    /// resuming it hands the task back to the step it blocked on rather than
    /// past it: `past_the_gate`'s own `cleared_block` branch always passes
    /// `takes_over: false` to `cleared_block_target`, because a `--block`
    /// never claims the step's work is done the way a `--pass` from
    /// `blocked` does. The lane that blocked is continued, not replaced by a
    /// cold one, the same as a take-over would leave it.
    #[test]
    fn a_block_reported_from_blocked_hands_the_task_back_to_where_it_blocked_once_resumed() {
        let (repo, _root_guard) = fixture("blocked-hands-back-block");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);
        let pipelines = staffed_pipelines();

        let mut task = queued(&repo, "stuck");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("work".into());
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Block);
        let task = queued(&repo, "stuck");
        assert_eq!(
            task.stage(),
            crate::pipeline::PAUSED,
            "parks for a person first"
        );

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(
            task.stage(),
            "work",
            "a block is never taken as the unblocker's word for the step's work — it goes \
             back, never past it"
        );
        assert_eq!(
            task.front.resume.as_deref(),
            Some("work"),
            "the lane that blocked is continued, not replaced by a cold one"
        );
        assert_eq!(task.front.blocked_from, None, "nothing is blocked any more");
        let log = task.section("## Status Log").unwrap();
        assert!(
            log.contains("block cleared by hand; nothing was done at `work`"),
            "{log}"
        );
    }

    /// The same, for `--pause` — the one outcome from `blocked` the old tests
    /// never covered here, since a `--pause` from anywhere but `blocked` did
    /// not exist before this rule.
    #[test]
    fn a_pause_reported_from_blocked_also_hands_the_task_back_to_where_it_blocked_once_resumed() {
        let (repo, _root_guard) = fixture("blocked-hands-back-pause");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);
        let pipelines = staffed_pipelines();

        let mut task = queued(&repo, "stuck");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("work".into());
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Pause);
        let task = queued(&repo, "stuck");
        assert_eq!(
            task.stage(),
            crate::pipeline::PAUSED,
            "parks for a person first"
        );

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(
            task.stage(),
            "work",
            "nothing here could clear it, so a person's resume hands it back rather than \
             carrying it past"
        );
        assert_eq!(
            task.front.resume.as_deref(),
            Some("work"),
            "the lane that blocked is continued, not replaced by a cold one"
        );
        assert_eq!(task.front.blocked_from, None, "nothing is blocked any more");
    }

    /// A task whose `blocked_from` was lost does not restart at the pipeline's
    /// entry. That fallback is what sent three of four tasks in one run back to
    /// `implement` to re-walk a pipeline nothing had questioned; `last_report`
    /// is consulted first, and it knows where the task actually was.
    #[test]
    fn a_lost_origin_falls_back_to_the_last_report_not_the_entry() {
        let (repo, _root_guard) = fixture("lost-origin");
        let pipelines = staffed_pipelines();
        let pipeline = pipelines.pipelines.get("default").unwrap();
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.front.blocked_from = None;
        task.front.last_report = Some(crate::task::LastReport {
            step: "work".into(),
            outcome: "block".into(),
            at: 1,
            ..crate::task::LastReport::neutral()
        });

        assert_eq!(
            resume_target(&task, pipeline),
            "work",
            "the last step that reported beats the entry"
        );

        // A task that ran but never reported has nothing better than the
        // entry; one that never ran at all goes back to `queued`, where the
        // dependency and hook gates apply again (jobs review finding 1).
        task.front.last_report = None;
        task.front.worktree_path = Some("/tmp/spoolway-fake-worktree".into());
        assert_eq!(
            resume_target(&task, pipeline),
            pipeline.entry(),
            "a task that never reported has nothing better than the entry"
        );
        task.front.worktree_path = None;
        assert_eq!(
            resume_target(&task, pipeline),
            crate::pipeline::QUEUED,
            "a task that never started is gated again, not launched off the entry"
        );
    }

    /// `last_report` naming `blocked` is no fallback at all. A staffed
    /// `blocked` step reports like any other, so once its lane has been round
    /// once that is what `last_report` holds — and an origin of `blocked` is
    /// the one `set_blocked_from` refuses to write, because `blocked` has no
    /// `on_pass` for `cleared_block_target` to read. Taking it would hand the
    /// task back to `blocked` on every pass, for ever. The entry is a worse
    /// answer than a real origin and a far better one than a loop.
    #[test]
    fn a_last_report_naming_blocked_is_skipped_rather_than_resumed_into() {
        let (repo, _root_guard) = fixture("blocked-last-report");
        let pipelines = staffed_pipelines();
        let pipeline = pipelines.pipelines.get("default").unwrap();
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.front.blocked_from = None;
        task.front.last_report = Some(crate::task::LastReport {
            step: crate::pipeline::BLOCKED.into(),
            outcome: "block".into(),
            at: 1,
            ..crate::task::LastReport::neutral()
        });

        assert_eq!(
            resume_target(&task, pipeline),
            pipeline.entry(),
            "`blocked` is the one origin there is no way back from"
        );
        assert_ne!(
            cleared_block_target(&task, pipeline, true),
            crate::pipeline::BLOCKED,
            "so clearing the block never hands the task back to `blocked`"
        );

        task.front.blocked_from = Some(crate::pipeline::BLOCKED.into());
        assert_eq!(
            resume_target(&task, pipeline),
            pipeline.entry(),
            "an old task file carrying `blocked_from: blocked` is refused the same way"
        );
    }

    /// A task blocked on a step its pipeline has since renamed has nothing
    /// to resume at but the entry, and the entry would redo passed work. A
    /// plain resume is refused, naming the step and `--stage`. Naming a step
    /// by hand still rescues it. A task that ran but never reported keeps
    /// resuming at the entry as it always did.
    #[test]
    fn a_plain_resume_of_a_task_on_a_renamed_step_is_refused_and_stage_rescues_it() {
        let (repo, _root_guard) = fixture("renamed-step");
        let pipelines = staffed_pipelines();
        let pipeline = pipelines.pipelines.get("default").unwrap();
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("old-name".into());
        task.front.last_report = Some(crate::task::LastReport {
            step: "older-name".into(),
            outcome: "block".into(),
            at: 1,
            ..crate::task::LastReport::neutral()
        });
        task.save().unwrap();

        let err = resume(&repo, &pipelines, &resume_args("stuck", None), None)
            .expect_err("a step the pipeline dropped is not a resume target");
        let said = format!("{err:#}");
        assert!(
            said.contains("old-name") && said.contains("--stage"),
            "{said}"
        );
        assert_eq!(queued(&repo, "stuck").stage(), crate::pipeline::BLOCKED);

        resume(
            &repo,
            &pipelines,
            &resume_args("stuck", Some(pipeline.entry())),
            None,
        )
        .expect("--stage still rescues it");
        assert_eq!(queued(&repo, "stuck").stage(), pipeline.entry());

        let mut task = queued(&repo, "stuck");
        task.front.blocked_from = None;
        task.front.last_report = None;
        task.front.worktree_path = Some("/tmp/spoolway-fake-worktree".into());
        match resume_road(&task, &pipelines).expect("nothing recorded, nothing stranded") {
            ResumeRoad::Step(step) => assert_eq!(step, pipeline.entry()),
            _ => panic!("a task that ran but never reported resumes at the entry"),
        }
    }

    /// Every way a task can stand on a step its pipeline renamed away is
    /// refused by a plain resume with the same message, naming the step and
    /// `--stage`: running there (`stage:`), parked there, and held at its
    /// gate. Before, the first landed on the entry, the second wrote the
    /// dead step back as its stage, and the third never named `--stage`.
    #[test]
    fn a_plain_resume_is_refused_for_a_stage_a_park_and_a_gate_on_a_dropped_step() {
        let pipelines = staffed_pipelines();
        let pipeline = pipelines.pipelines.get("default").unwrap();
        for case in ["stage", "parked", "paused"] {
            let (repo, _root_guard) = fixture(&format!("dropped-{case}"));
            add(&repo, "stuck", &[]);
            let mut task = queued(&repo, "stuck");
            task.front.worktree_path = Some("/tmp/spoolway-fake-worktree".into());
            match case {
                "stage" => task.set_stage("old-name", None),
                "parked" => {
                    task.set_stage(crate::pipeline::PAUSED, None);
                    task.front.parked_from = Some("old-name".into());
                }
                _ => {
                    task.set_stage(crate::pipeline::PAUSED, None);
                    task.front.paused_at = Some("old-name".into());
                }
            }
            task.save().unwrap();

            let err = resume(&repo, &pipelines, &resume_args("stuck", None), None)
                .expect_err("a step the pipeline dropped is not a resume target");
            let said = format!("{err:#}");
            assert!(
                said.contains("old-name") && said.contains("--stage"),
                "{case}: {said}"
            );
            assert_eq!(queued(&repo, "stuck").stage(), task.stage(), "{case}");

            resume(
                &repo,
                &pipelines,
                &resume_args("stuck", Some(pipeline.entry())),
                None,
            )
            .unwrap_or_else(|err| panic!("{case}: --stage should rescue it: {err:#}"));
            assert_eq!(queued(&repo, "stuck").stage(), pipeline.entry(), "{case}");
        }
    }

    /// `started` is a hook event, not a reserved stage, so a pipeline may name
    /// a step that. A task parked on one that was then renamed is stranded
    /// like any other, and a plain resume refuses it rather than writing the
    /// dead step back as its stage.
    #[test]
    fn a_plain_resume_is_refused_for_a_park_on_a_dropped_step_named_started() {
        let (repo, _root_guard) = fixture("dropped-started");
        let pipelines = staffed_pipelines();
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.set_stage(crate::pipeline::PAUSED, None);
        task.front.parked_from = Some(crate::pipeline::STARTED.into());
        task.save().unwrap();

        let err = resume(&repo, &pipelines, &resume_args("stuck", None), None)
            .expect_err("a step the pipeline dropped is not a resume target");
        let said = format!("{err:#}");
        assert!(
            said.contains("`started`") && said.contains("--stage"),
            "{said}"
        );
        assert_eq!(queued(&repo, "stuck").stage(), crate::pipeline::PAUSED);
    }

    /// A fail, a block or a pause from that same staffed step never lands back
    /// on `blocked` itself any more — there is no escalation past it, so it
    /// parks on `paused` instead, naming the step it originally blocked on and
    /// keeping `blocked_from` for a later resume to read.
    #[test]
    fn a_staffed_blocked_steps_fail_block_or_pause_lands_on_paused() {
        for outcome in [Outcome::Fail, Outcome::Block, Outcome::Pause] {
            let (repo, _root_guard) = fixture(&format!("staffed-blocked-{outcome}"));
            let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
            git(&["config", "user.email", "t@example.com"]);
            git(&["config", "user.name", "t"]);
            git(&["commit", "-q", "--allow-empty", "-m", "root"]);
            add(&repo, "stuck", &[]);
            let pipelines = staffed_pipelines();

            let mut task = queued(&repo, "stuck");
            task.set_stage(crate::pipeline::BLOCKED, None);
            task.front.blocked_from = Some("work".into());
            task.save().unwrap();

            report_outcome(&repo, &pipelines, "stuck", outcome);
            let task = queued(&repo, "stuck");
            assert_eq!(task.stage(), crate::pipeline::PAUSED, "{outcome}");
            assert_eq!(
                task.front.paused_at.as_deref(),
                Some("work"),
                "{outcome}: paused_at names the step it originally blocked on"
            );
            assert_eq!(
                task.front.blocked_from.as_deref(),
                Some("work"),
                "{outcome}: the origin survives, for a resume to know which step to hand the \
                 task back to"
            );
        }
    }

    /// A pause `commands::report` raises from `blocked` itself leaves the very
    /// same `blocked_from == paused_at` shape a schedule's own caught block at
    /// that step would — the ambiguity `commands::caught_at` exists to
    /// resolve, by reading `last_report.step` instead: `blocked`'s own road
    /// files its report from `blocked`, never from the step `paused_at`
    /// names, so `caught_at` reads `None` and `spoolway resume` still reaches
    /// `cleared_block_target` for it. The newer hand-back rule passes
    /// `takes_over: false`, because the failed report did not claim that the
    /// blocked step's work was done.
    #[test]
    fn resuming_a_pause_raised_from_blocked_itself_still_clears_the_block() {
        let (repo, _root_guard) = fixture("blocked-pause-resume");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);
        let pipelines = staffed_pipelines();

        let mut task = queued(&repo, "stuck");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("work".into());
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Fail);
        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("work"));
        assert_eq!(task.front.blocked_from.as_deref(), Some("work"));

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(
            queued(&repo, "stuck").stage(),
            "work",
            "a pause raised from `blocked` itself still reaches cleared_block_target, \
             handing the task back to its blocked step rather than treating the failed report \
             as completed work"
        );
    }

    /// `--pause` only means anything on `blocked` itself — every other step
    /// still has `--fail` and `--block` to say the same thing, so this is
    /// refused rather than silently read as one of them.
    #[test]
    fn a_pause_reported_anywhere_but_blocked_is_refused() {
        let (repo, _root_guard) = fixture("pause-elsewhere");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.set_stage("implement", None);
        task.save().unwrap();

        let err = report(
            &repo,
            &Pipelines::builtin(),
            &ReportArgs {
                task: Some("stuck".into()),
                stage: None,
                pass: false,
                fail: false,
                block: false,
                pause: true,
                message: Some("waiting on the owner".into()),
                handoff: vec![],
            },
            None,
        )
        .expect_err("--pause anywhere but `blocked` must be refused");
        let message = err.to_string();
        assert!(message.contains("blocked"), "{message}");
        assert_eq!(
            queued(&repo, "stuck").stage(),
            "implement",
            "a refused report must not have moved the task"
        );
    }

    /// Every road to `blocked` resumes, not only an explicit `--block`. A fail
    /// that falls through is the same fact about the task — it is not moving
    /// without help — and with nobody to fetch, the only help available is
    /// another go by the lane that knows what happened.
    #[test]
    fn an_unattended_fail_that_falls_through_to_blocked_resumes_too() {
        let (repo, _root_guard) = fixture("unattended-fail");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);
        let pipelines = work_pipelines();

        let mut task = queued(&repo, "stuck");
        task.set_stage("work", None);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Fail);
        assert_eq!(queued(&repo, "stuck").stage(), "work");
    }

    /// A spent budget is a request for a person — its exit is `blocked` from
    /// every step — on a pipeline that does not stage `blocked` itself, which
    /// is what this test strips out of the shipped set. Unattended there is no
    /// person to hand the task to, only the run's own resume straight back
    /// onto `review` — which hands nothing back, so the same wall would be hit
    /// on every transition after this one. The bound is skipped outright
    /// instead, and the task file does not fill up with rounds bought against
    /// a wall nothing can clear.
    #[test]
    fn a_budget_bound_for_a_person_does_not_bind_an_unattended_run_with_no_staffed_blocked_step() {
        let (repo, _root_guard) = fixture("unattended-rounds");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);

        // The shipped `default` pipeline, minus its `blocked` step — the case
        // this test is about, and the shape every project's pipeline had
        // before this one could declare it.
        let mut pipelines = Pipelines::builtin();
        for pipeline in pipelines.pipelines.values_mut() {
            pipeline.steps.retain(|s| s.id != crate::pipeline::BLOCKED);
        }

        // Spent right up to `implement`'s own limit: with `blocked` stripped
        // out, the bound is skipped and the next failure goes round again.
        let spent = implement_limit(&pipelines);
        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.front.arrivals.insert("implement".into(), spent);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Fail);
        let task = queued(&repo, "stuck");
        assert_eq!(
            task.stage(),
            "implement",
            "the loop goes round rather than stopping"
        );
        assert_eq!(
            task.rounds_at("implement"),
            spent + 1,
            "the bound is skipped outright, not spent and refunded, so this move banks an \
             arrival exactly as an unbounded one would"
        );
    }

    /// A spent `loop:` escalates to `blocked`, and the lane staffing `blocked`
    /// clearing the task is the end of that escalation: its pass lands on the
    /// step it was cleared for, not on `paused`, and every arrival count
    /// starts again from the one that pass makes.
    #[test]
    fn an_unblockers_pass_lands_on_the_step_whose_loop_was_spent() {
        let (repo, _root_guard) = fixture("unblocker-pass-spent-loop");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "spent", &[]);

        let yaml = "steps:\n  \
                    - id: review\n    agent: pi\n    on_pass: e2e\n  \
                    - id: e2e\n    agent: pi\n    loop: 2\n    on_pass: done\n  \
                    - id: blocked\n    agent: pi\n    session: true\n";
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse("default", yaml).unwrap(),
        );

        let mut task = queued(&repo, "spent");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("review".into());
        task.front.arrivals.insert("e2e".into(), 2);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "spent", Outcome::Pass);

        let task = queued(&repo, "spent");
        assert_eq!(
            task.stage(),
            "e2e",
            "the unblocker cleared this task; spoolway's own counter must not park it"
        );
        assert_eq!(
            task.rounds_at("e2e"),
            1,
            "the count starts again at the arrival"
        );
    }

    /// The unblocker's own `--block` parks the task on `paused`, but that is
    /// still leaving `blocked`: every count starts again there, so the
    /// person's resume goes back to `review` and the pass on to the
    /// once-spent `e2e` lands instead of being refused.
    #[test]
    fn an_unblockers_block_resets_the_counts_before_a_person_resumes() {
        let (repo, _root_guard) = fixture("unblocker-block-spent-loop");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "spent", &[]);

        let yaml = "steps:\n  \
                    - id: review\n    agent: pi\n    on_pass: e2e\n  \
                    - id: e2e\n    agent: pi\n    loop: 2\n    on_pass: done\n  \
                    - id: blocked\n    agent: pi\n    session: true\n";
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse("default", yaml).unwrap(),
        );

        let mut task = queued(&repo, "spent");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("review".into());
        task.front.arrivals.insert("e2e".into(), 2);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "spent", Outcome::Block);
        let task = queued(&repo, "spent");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.rounds_at("e2e"), 0, "parking is leaving `blocked`");

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "spent".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(queued(&repo, "spent").stage(), "review");

        report_outcome(&repo, &pipelines, "spent", Outcome::Pass);
        assert_eq!(queued(&repo, "spent").stage(), "e2e");
    }

    /// A person's `spoolway resume` of a task on `blocked` starts the unblocker
    /// laps from zero, so the run after it gets all `UNBLOCK_LAP_LIMIT` laps.
    /// Before the resume cleared the count, the entry survived and the last
    /// assertion saw it.
    #[test]
    fn a_resume_starts_the_unblock_lap_count_again() {
        let (repo, _root_guard) = fixture("resume-ends-unblock-laps");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "laps", &[]);

        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            Pipeline::parse("default", DIRECT_LAPS).unwrap(),
        );
        let mut task = queued(&repo, "laps");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("work".into());
        task.front.unblock_laps.insert("work".into(), 2);
        task.save().unwrap();

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "laps".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        assert!(queued(&repo, "laps").front.unblock_laps.is_empty());
    }

    /// The park is an entry of its own in the Status Log: the sentence on one
    /// line, the way to resume on an indented line under it, and no arrow
    /// prefix on either. The arrival to `paused` is its own bare line.
    ///
    /// Fails if the note goes through the arrival line, which prefixes it with
    /// `→ \`paused\`:` and joins the two lines.
    #[test]
    fn the_lap_limit_park_is_written_to_the_status_log_as_two_lines() {
        let (repo, _root_guard) = fixture("lap-park-status-log");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "laps", &[]);

        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            Pipeline::parse("default", DIRECT_LAPS).unwrap(),
        );
        let mut task = queued(&repo, "laps");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("work".into());
        task.front
            .unblock_laps
            .insert("work".into(), UNBLOCK_LAP_LIMIT);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "laps", Outcome::Pass);

        let task = queued(&repo, "laps");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        let log = task.section("## Status Log").unwrap_or_default();
        assert!(
            log.contains(
                " `work` still fails after 3 unblocker laps — parked on `paused`.\n    \
                 Make `work` pass, then: spoolway resume laps\n"
            ),
            "{log}"
        );
        assert!(
            !log.contains("→ `paused`: `work`"),
            "the note is not an arrival line: {log}"
        );
        assert_eq!(
            log.matches("test").count(),
            1,
            "the lane's own message is written once: {log}"
        );
        assert!(log.contains("→ `paused`\n"), "the arrival is bare: {log}");
    }

    /// Releasing a pass that `gate_at: blocked` held is a person stepping in
    /// too. The pass was counted as a lap before it was held, so the count
    /// has to end on the gate's road out as it does on a plain resume. Before
    /// `past_the_gate` cleared it, the held pass's lap survived the release
    /// and the last assertion saw it.
    #[test]
    fn releasing_a_held_unblocker_pass_starts_the_unblock_lap_count_again() {
        let (repo, _root_guard) = fixture("gate-release-ends-unblock-laps");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "laps", &[]);

        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            Pipeline::parse("default", DIRECT_LAPS).unwrap(),
        );
        let mut task = queued(&repo, "laps");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("work".into());
        task.front.gate_at = Some(crate::pipeline::BLOCKED.into());
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "laps", Outcome::Pass);
        let held = queued(&repo, "laps");
        assert_eq!(held.stage(), crate::pipeline::PAUSED);
        assert_eq!(
            held.front.unblock_laps.get("work"),
            Some(&1),
            "the held pass was counted as a lap"
        );

        resume(&repo, &pipelines, &resume_args("laps", None), None).unwrap();
        let released = queued(&repo, "laps");
        assert_ne!(released.stage(), crate::pipeline::PAUSED);
        assert!(
            released.front.unblock_laps.is_empty(),
            "the release starts the count from zero: {:?}",
            released.front.unblock_laps
        );
    }

    /// The same spent budget, on the shipped pipeline as it actually ships —
    /// staffing `blocked` with its own sample prompt. The exit is a real
    /// destination again, staffed by a lane rather than a person, and the
    /// limit binds.
    #[test]
    fn a_budget_bound_does_bind_an_unattended_run_that_staffs_blocked() {
        let (repo, _root_guard) = fixture("unattended-rounds-staffed");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);

        let pipelines = Pipelines::builtin();

        let spent = implement_limit(&pipelines);
        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.front.arrivals.insert("implement".into(), spent);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Fail);
        let task = queued(&repo, "stuck");
        assert_eq!(
            task.stage(),
            crate::pipeline::BLOCKED,
            "a lane is staffed there now, so the budget really does stop the loop"
        );
    }

    /// The whole of what a budget counts, walked end to end on the pipeline
    /// that ships: `implement` carries `loop: 2`, counting every arrival by
    /// any route — the cold start included — so it is `review`'s *second*
    /// failure that takes the exit, not its third. Under the old, retired
    /// rule a *passing* `implement` was redirected before `review` ever saw
    /// the fix it had just reported on; this pipeline accepts that trade the
    /// other way now, on the steps a pass and a fail both reach.
    #[test]
    fn the_second_failure_takes_the_exit_now_the_cold_start_counts() {
        let (repo, _root_guard) = fixture("two-arrivals");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "spinner", &[]);

        let pipelines = Pipelines::builtin();
        assert_eq!(
            implement_limit(&pipelines),
            2,
            "the shipped budget this walks lap by lap"
        );

        let mut task = queued(&repo, "spinner");
        task.set_stage("implement", None);
        task.save().unwrap();

        // The cold start already banked one arrival, so `implement` may take
        // exactly one more: the first failure's retry lands.
        report_outcome(&repo, &pipelines, "spinner", Outcome::Pass);
        assert_eq!(queued(&repo, "spinner").stage(), "review");
        report_outcome(&repo, &pipelines, "spinner", Outcome::Fail);
        let task = queued(&repo, "spinner");
        assert_eq!(task.stage(), "implement", "the first retry still lands");
        assert!(
            !task.front.last_report.as_ref().unwrap().blocked,
            "a retry that lands is not a block"
        );
        assert_eq!(task.rounds_at("implement"), 2);

        // The budget is spent now, so the second failure is the one over —
        // one hop earlier than under the retired per-route count.
        report_outcome(&repo, &pipelines, "spinner", Outcome::Pass);
        assert_eq!(queued(&repo, "spinner").stage(), "review");
        report_outcome(&repo, &pipelines, "spinner", Outcome::Fail);
        let task = queued(&repo, "spinner");
        assert_eq!(
            task.stage(),
            crate::pipeline::BLOCKED,
            "a spent budget parks on `blocked`, never back on `implement`"
        );
        let left = task.front.last_report.as_ref().unwrap();
        assert_eq!(left.outcome, "fail", "the lane's own verdict is untouched");
        assert!(
            left.blocked,
            "the fail the spent loop sent to `blocked` is left marked for the ledger"
        );
        let log = task.section("## Status Log").unwrap_or_default();
        assert!(
            log.contains(
                "`review` failed, and `implement` has had its `loop: 2` rounds; carrying on \
                 to `blocked`"
            ),
            "{log}"
        );
    }

    /// A pass reported from `blocked` starts every step's `loop:` count again:
    /// the spent limit is what sent the task there, and carrying on past it
    /// into the same wall would only park it. The reset reaches the saved file
    /// too — `Task::parse` backfills `arrivals` from `rounds`, so the old
    /// counts must not come back on the re-read `queued` does.
    #[test]
    fn a_pass_reported_from_blocked_resets_the_arrivals() {
        let (repo, _root_guard) = fixture("blocked-pass-keeps-arrivals");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);
        let pipelines = Pipelines::builtin();
        let spent = implement_limit(&pipelines);

        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.front.arrivals.insert("implement".into(), spent);
        task.front.blocked_from = Some("review".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Pass);

        let task = queued(&repo, "stuck");
        assert_eq!(
            task.stage(),
            "document",
            "the pass takes `review`'s own `on_pass`, past the step that blocked"
        );
        assert_eq!(
            task.rounds_at("implement"),
            0,
            "leaving `blocked` starts every count again"
        );
        // Only the one lap this move itself banked: the history before it is gone.
        assert_eq!(task.front.rounds.len(), 1, "{:?}", task.front.rounds);
    }

    /// And the same for the other self-resume: an unattended run with nobody
    /// staffing `blocked` sends the task straight back to the step it stopped
    /// on, and that road hands nothing back either. Blocked below the limit
    /// here on purpose — a *spent* budget never reaches this road at all, by
    /// `apply_loop_budget`'s own carve-out — so what is under test is the
    /// refund, not the escalation.
    #[test]
    fn the_unattended_self_resume_leaves_the_rounds_spent() {
        let (repo, _root_guard) = fixture("unattended-resume-keeps-rounds");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);

        // Unstaffed, so the block is answered by the run itself.
        let mut pipelines = Pipelines::builtin();
        for pipeline in pipelines.pipelines.values_mut() {
            pipeline.steps.retain(|s| s.id != crate::pipeline::BLOCKED);
        }

        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.front.rounds.insert("review->implement".into(), 1);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Block);

        let task = queued(&repo, "stuck");
        assert_eq!(
            task.stage(),
            "review",
            "the run resumed it where it stopped"
        );
        assert_eq!(
            task.rounds_via("review", "implement"),
            1,
            "nobody decided this loop deserved another go, so its one spent round stands"
        );
    }

    /// A lane's own `--block` in an unattended run with nobody on `blocked` is
    /// answered by sending the task back to its step. The problem log says so
    /// as a `route.sent-back` naming the task and the step it stopped on, the
    /// same line the dispatcher writes for a lane it stopped itself.
    #[test]
    fn a_lane_block_the_run_answers_itself_logs_route_sent_back() {
        let (repo, _root_guard) = fixture("unattended-sent-back-logged");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);

        let mut pipelines = Pipelines::builtin();
        for pipeline in pipelines.pipelines.values_mut() {
            pipeline.steps.retain(|s| s.id != crate::pipeline::BLOCKED);
        }
        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Block);

        let log = std::fs::read_to_string(crate::problem_log::path(&repo)).unwrap();
        let lines: Vec<_> = log
            .lines()
            .filter(|l| l.contains("route.sent-back"))
            .collect();
        assert_eq!(lines.len(), 1, "{log}");
        assert!(
            lines[0].contains(" task=stuck step=review ")
                && lines[0].contains("went back to `review`"),
            "{}",
            lines[0]
        );
    }

    /// `gate: on_pass` only turns a *pass* into `paused` — a `--block` from a gated
    /// step is still an ordinary block, and unattended it resumes like any
    /// other: there is nobody to park in front of.
    #[test]
    fn a_gated_step_blocks_like_any_other_when_nobody_is_there() {
        let (repo, _root_guard) = fixture("unattended-gate");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);

        let yaml = "steps:\n  \
             - id: work\n    agent: pi\n    gate: true\n    on_pass: done\n";
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse("default", yaml).unwrap(),
        );

        let mut task = queued(&repo, "stuck");
        task.set_stage("work", None);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Block);
        assert_eq!(queued(&repo, "stuck").stage(), "work");
    }

    /// A pipeline for one bounded loop — `work` fails to `retry`, `retry`
    /// passes back — with `retry`'s own arrival limit spelled out. The budget
    /// sits on `retry` because `retry` is what `work` arrives back at; the
    /// counter it reads is `retry`'s own `arrivals`. Where the spent budget
    /// lands is not the file's to say: it is `blocked`.
    fn looping_pipelines(limit: u32) -> Pipelines {
        let yaml = format!(
            "steps:\n  \
             - id: work\n    agent: pi\n    \
             on_pass: ship\n    on_fail: retry\n  \
             - id: retry\n    agent: pi\n    loop: {limit}\n    on_pass: work\n  \
             - id: ship\n    run: x\n    on_pass: done\n"
        );
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse("default", &yaml).unwrap(),
        );
        pipelines
    }

    /// The whole point of a loop budget: a loop that will not converge stops,
    /// and stops on `blocked`, where a person reads what it could not settle.
    /// `work`'s own `on_pass` is `ship`, and a spent budget does not take it —
    /// which is the change this replaced a per-step `on_loop_max:` with.
    #[test]
    fn a_spent_budget_parks_the_task_on_blocked() {
        let (repo, _root_guard) = fixture("on-max-routes");
        add(&repo, "stuck", &[]);
        let pipelines = staffed(looping_pipelines(1));

        let mut task = queued(&repo, "stuck");
        task.set_stage("work", None);
        task.front.arrivals.insert("retry".into(), 1);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Fail);

        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), crate::pipeline::BLOCKED);
        assert_eq!(
            task.front.blocked_from.as_deref(),
            Some("work"),
            "a person picking this up resumes at the step that could not settle it"
        );
        assert!(
            task.section("## Status Log").unwrap_or_default().contains(
                "`work` failed, and `retry` has had its `loop: 1` rounds; carrying on to \
                 `blocked`"
            ),
            "the move it refused, and what carried it on, have to travel with it"
        );
    }

    /// A review and its fixer, and a test and its own fixer in a later round
    /// that can never come back to the review. The review's `loop: 2` is what
    /// the tests below push past.
    fn review_and_test_pipelines() -> Pipelines {
        let yaml = "steps:\n  \
             - id: review\n    agent: pi\n    loop: 2\n    \
             on_pass: test\n    on_fail: fix\n  \
             - id: fix\n    agent: pi\n    on_pass: review\n  \
             - id: test\n    agent: pi\n    on_pass: done\n    on_fail: e2e\n  \
             - id: e2e\n    agent: pi\n    loop: 2\n    on_pass: test\n";
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse("default", yaml).unwrap(),
        );
        staffed(pipelines)
    }

    /// A task on `stage` that has arrived at `review` `reviews` times.
    fn after_reviews(repo: &Repo, id: &str, stage: &str, reviews: u32) {
        add(repo, id, &[]);
        let mut task = queued(repo, id);
        task.set_stage(stage, None);
        task.front.arrivals.insert("review".into(), reviews);
        task.save().unwrap();
    }

    /// A fixer that passes back into a review that has had its `loop: 2`
    /// rounds still reaches it, and the arrival is counted: the third round is
    /// the one the next failure escalates on.
    #[test]
    fn a_pass_onto_a_review_with_its_loop_spent_goes_through() {
        let (repo, _root_guard) = fixture("pass-spent-review");
        let pipelines = review_and_test_pipelines();
        after_reviews(&repo, "round", "fix", 2);

        report_outcome(&repo, &pipelines, "round", Outcome::Pass);

        let task = queued(&repo, "round");
        assert_eq!(task.stage(), "review");
        assert_eq!(task.rounds_at("review"), 3, "{:?}", task.front.arrivals);
        assert!(
            !task
                .section("## Status Log")
                .unwrap_or_default()
                .contains("may not send"),
            "a pass is never turned aside"
        );
        assert!(
            !task
                .section("## Status Log")
                .unwrap_or_default()
                .contains("carrying on to"),
            "a pass is never turned aside"
        );
    }

    /// A review that fails with rounds to spare sends the task to its fixer,
    /// even though its route leads back to a review on its last allowed round.
    #[test]
    fn a_review_failing_within_its_limit_goes_to_the_fixer() {
        let (repo, _root_guard) = fixture("fail-within-limit");
        let pipelines = review_and_test_pipelines();
        after_reviews(&repo, "round", "review", 2);

        report_outcome(&repo, &pipelines, "round", Outcome::Fail);

        assert_eq!(queued(&repo, "round").stage(), "fix");
    }

    /// A review that fails on a third round, past its `loop: 2`, escalates:
    /// its route leads back to itself, and it is over its limit.
    #[test]
    fn a_review_failing_past_its_limit_parks_the_task_on_blocked() {
        let (repo, _root_guard) = fixture("fail-past-limit");
        let pipelines = review_and_test_pipelines();
        after_reviews(&repo, "round", "review", 3);

        report_outcome(&repo, &pipelines, "round", Outcome::Fail);

        let task = queued(&repo, "round");
        assert_eq!(task.stage(), crate::pipeline::BLOCKED);
        assert_eq!(task.front.blocked_from.as_deref(), Some("review"));
        assert!(
            task.section("## Status Log").unwrap_or_default().contains(
                "`review` failed on its 3rd round — `review` has `loop: 2`; carrying on to \
                 `blocked`"
            ),
            "{}",
            task.body
        );
        // The brief reads it back: one sentence naming the step that failed
        // and the limit, for a fail leading back round to a review past it.
        assert_eq!(
            task.front.loop_spent,
            Some(crate::task::LoopSpent {
                failed: "review".into(),
                step: "review".into(),
                limit: 2,
            })
        );
        let pipeline = pipelines.get("default").unwrap();
        let brief = crate::compose::policy(
            &repo,
            &task,
            pipeline,
            pipeline.step(crate::pipeline::BLOCKED).unwrap(),
        );
        assert!(
            brief.contains(
                "`review` failed, and `review` has had its `loop: 2` rounds. This is \
                 escalated to you."
            ),
            "{brief}"
        );
    }

    /// A review whose fixer is skipped fails back onto the review itself, and
    /// that is worded as the review's own round, not as a fail into a fixer.
    /// It would fail on a `Spent` arm that names the step twice.
    #[test]
    fn a_review_failing_onto_itself_past_a_skipped_fixer_is_worded_as_its_own_round() {
        let (repo, _root_guard) = fixture("fail-skipped-fixer");
        let pipelines = review_and_test_pipelines();
        after_reviews(&repo, "round", "review", 2);
        let mut task = queued(&repo, "round");
        task.front.skip = vec!["fix".into()];
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "round", Outcome::Fail);

        let task = queued(&repo, "round");
        assert_eq!(task.stage(), crate::pipeline::BLOCKED);
        assert!(
            task.section("## Status Log").unwrap_or_default().contains(
                "`review` failed on its 2nd round — `review` has `loop: 2`; carrying on to \
                 `blocked`"
            ),
            "{}",
            task.body
        );
    }

    /// A limit-parked task a person restarts carries no record of that stop
    /// into the next one: a later `--block` is briefed as a `--block`.
    #[test]
    fn a_block_after_a_restart_off_a_limit_stop_is_not_briefed_as_the_limit() {
        let (repo, _root_guard) = fixture("restart-then-block");
        let pipelines = review_and_test_pipelines();
        after_reviews(&repo, "round", "review", 3);
        report_outcome(&repo, &pipelines, "round", Outcome::Fail);
        let mut task = queued(&repo, "round");
        assert!(task.front.loop_spent.is_some());
        task.set_stage_unbanked("review", "restarted");
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "round", Outcome::Block);

        let task = queued(&repo, "round");
        assert_eq!(task.stage(), crate::pipeline::BLOCKED);
        let pipeline = pipelines.get("default").unwrap();
        let brief = crate::compose::policy(
            &repo,
            &task,
            pipeline,
            pipeline.step(crate::pipeline::BLOCKED).unwrap(),
        );
        assert!(brief.contains("`review` reported `--block`"), "{brief}");
        assert!(!brief.contains("escalated to you"), "{brief}");
    }

    /// A fail that falls back onto a step the task skips counts that step's
    /// arrival the same way a step it does not skip would: `a` allows two
    /// arrivals, so the third failure is the one turned aside. The arrival is
    /// counted after the check, so the check has to add it or the round gets
    /// a lap more than a step that is not skipped.
    #[test]
    fn a_fail_into_a_skipped_step_escalates_on_its_third_round() {
        let (repo, _root_guard) = fixture("fail-skipped-step");
        let yaml = "steps:\n  \
             - id: a\n    agent: pi\n    loop: 2\n    on_pass: b\n  \
             - id: b\n    agent: pi\n    on_pass: done\n    on_fail: a\n";
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse("default", yaml).unwrap(),
        );
        let pipelines = staffed(pipelines);
        add(&repo, "round", &[]);
        let mut task = queued(&repo, "round");
        task.set_stage("b", None);
        task.front.skip = vec!["a".into()];
        task.save().unwrap();

        let mut fails = 0;
        while queued(&repo, "round").stage() == "b" {
            report_outcome(&repo, &pipelines, "round", Outcome::Fail);
            fails += 1;
            assert!(fails < 10, "never escalated");
        }

        assert_eq!(fails, 3);
        assert_eq!(queued(&repo, "round").stage(), crate::pipeline::BLOCKED);
    }

    /// A fail in a later round is not parked for an earlier step's count:
    /// `test` failing back to `e2e` cannot reach the review that went over.
    #[test]
    fn a_fail_that_cannot_reach_the_step_over_its_limit_is_routed_as_usual() {
        let (repo, _root_guard) = fixture("fail-unrelated-round");
        let pipelines = review_and_test_pipelines();
        after_reviews(&repo, "round", "test", 3);

        report_outcome(&repo, &pipelines, "round", Outcome::Fail);

        assert_eq!(queued(&repo, "round").stage(), "e2e");
    }

    /// A resumed lane is still a prompt, but sending the task back is what a
    /// lap costs now — so a loop on a `session:` step is bounded by how many
    /// times it sends work back, not by how many of the lanes that did so
    /// opened a conversation.
    #[test]
    fn backward_moves_not_conversations_spend_the_budget() {
        let (repo, _root_guard) = fixture("warm-loop");
        add(&repo, "stuck", &[]);
        let pipelines = looping_pipelines(2);

        let mut task = queued(&repo, "stuck");
        task.set_stage("work", None);
        // Six lanes on the `work->retry` route, but only one arrival at `retry`.
        task.front.steps.insert("work->retry".into(), 6);
        task.front.arrivals.insert("retry".into(), 1);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Fail);

        assert_eq!(
            queued(&repo, "stuck").stage(),
            "retry",
            "six retried prompts on the same lap must not spend a budget of two laps"
        );
    }

    /// A spent budget parks on `blocked`, which is a request for a person, so
    /// an unattended run with nobody staffing `blocked` skips the budget
    /// outright rather than spending it against a wall the run's own resume
    /// can only walk back into — it hands nothing back now. The other half,
    /// where a lane does staff `blocked` and the bound binds, is
    /// `a_budget_bound_does_bind_an_unattended_run_that_staffs_blocked`.
    #[test]
    fn an_unattended_run_skips_a_budget_whose_exit_is_a_person() {
        let (repo, _root_guard) = fixture("unattended-on-max-blocked");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);
        let pipelines = looping_pipelines(1);

        let mut task = queued(&repo, "stuck");
        task.set_stage("work", None);
        task.front.arrivals.insert("retry".into(), 1);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "stuck", Outcome::Fail);

        let task = queued(&repo, "stuck");
        assert_eq!(
            task.stage(),
            "retry",
            "the loop goes round rather than parking"
        );
        assert_eq!(
            task.rounds_at("retry"),
            2,
            "the bound is skipped outright, not spent and refunded, so this move still \
             banks an arrival exactly as an unbounded one would"
        );
    }

    /// A pipeline with one gated step, and a plain one after it to be let
    /// through to. Nothing shipped gates, so a gate test builds its own.
    fn gate_pipelines() -> Pipelines {
        let yaml = "steps:\n  \
             - id: build\n    agent: pi\n    prompt: implementer\n    \
               model: test-model\n    on_pass: deploy\n  \
             - id: deploy\n    agent: pi\n    prompt: implementer\n    \
               model: test-model\n    gate: true\n    loop: 2\n    on_pass: announce\n    \
               on_fail: build\n  \
             - id: announce\n    agent: pi\n    prompt: implementer\n    \
               model: test-model\n    on_pass: done\n";
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse("default", yaml).unwrap(),
        );
        pipelines
    }

    /// `report` with the lane's own `--handoff` lines, returning its answer
    /// rather than unwrapping it, so a refusal can be read.
    fn report_with_handoffs(
        repo: &Repo,
        pipelines: &Pipelines,
        id: &str,
        outcome: Outcome,
        handoff: &[&str],
    ) -> Result<()> {
        report(
            repo,
            pipelines,
            &ReportArgs {
                task: Some(id.into()),
                stage: None,
                pass: outcome == Outcome::Pass,
                fail: outcome == Outcome::Fail,
                block: outcome == Outcome::Block,
                pause: outcome == Outcome::Pause,
                message: Some("deployed".into()),
                handoff: handoff.iter().map(|h| h.to_string()).collect(),
            },
            None,
        )
    }

    /// A pass a gate would hold, with no handoff or only blank ones, is
    /// refused as a usage refusal, in the words and lines a person reads, and
    /// the task file is left byte for byte as it was: no Status Log line, no
    /// handoff, no stage.
    #[test]
    fn a_bare_held_report_is_refused_and_records_nothing() {
        let (repo, _root_guard) = fixture("bare-held-report");
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.set_stage("deploy", None);
        task.save().unwrap();
        let before = std::fs::read_to_string(&task.path).unwrap();

        for handoff in [&[][..], &["", "   "][..]] {
            let err = report_with_handoffs(&repo, &pipelines, "ship", Outcome::Pass, handoff)
                .unwrap_err();
            let refusal = err.downcast_ref::<UsageRefusal>().expect("a usage refusal");
            assert_eq!(
                refusal.to_string(),
                "this pass is held at `deploy`'s gate for a person, and carries no\n\
                 handoff for them. report again with at least one --handoff: what this step\n\
                 did, in plain words, then how to verify it. nothing was recorded."
            );
            assert_eq!(std::fs::read_to_string(&task.path).unwrap(), before);
            assert_eq!(queued(&repo, "ship").stage(), "deploy");
        }

        // Following the refusal's own advice is what gets the report taken.
        report_with_handoffs(&repo, &pipelines, "ship", Outcome::Pass, &["it deployed"]).unwrap();
        assert_eq!(queued(&repo, "ship").stage(), crate::pipeline::PAUSED);
    }

    /// A held report's handoffs land in `## Handoff`, in order and credited
    /// to the step, where a step after the gate reads them, and the Status
    /// Log gets the two lines it always did. No section is added, and a
    /// blank handoff is left out of the file as it is out of the pane.
    #[test]
    fn a_held_reports_handoffs_land_in_the_handoff_section() {
        let (repo, _root_guard) = fixture("held-report-handoffs");
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.set_stage("deploy", None);
        task.save().unwrap();
        let headings = |task: &Task| -> Vec<String> {
            std::fs::read_to_string(&task.path)
                .unwrap()
                .lines()
                .filter(|line| line.starts_with("## "))
                .map(str::to_string)
                .collect()
        };
        let mut before = headings(&task);

        report_with_handoffs(
            &repo,
            &pipelines,
            "ship",
            Outcome::Pass,
            &[
                "shipped the build",
                "  ",
                "open https://example.test and log in",
            ],
        )
        .unwrap();

        let task = queued(&repo, "ship");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(
            task.section("## Handoff").unwrap().trim(),
            "- `deploy` — shipped the build\n\
             - `deploy` — open https://example.test and log in"
        );
        let log = task.section("## Status Log").unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert!(
            lines[lines.len() - 2].ends_with("→ `paused`: held by this step's own gate"),
            "{log}"
        );
        assert!(
            lines[lines.len() - 1].ends_with("`deploy`: deployed"),
            "{log}"
        );
        if !before.iter().any(|heading| heading == "## Handoff") {
            before.push("## Handoff".into());
        }
        let mut after = headings(&task);
        before.sort();
        after.sort();
        assert_eq!(after, before);
    }

    /// The held pane's last lines: the held line, a blank line, then each
    /// handoff indented in the order given, and no key lines after them. An
    /// unblocker's hold names the gate it is held at.
    #[test]
    fn a_held_pane_ends_on_the_lanes_handoffs() {
        let handoffs = vec!["what it did".to_string(), "how to check it".to_string()];
        assert_eq!(
            held_pane_lines("ship", "deploy", Outcome::Fail, None, &handoffs),
            "ship: deploy --fail--> paused - held here for a person\n\n  what it did\n  \
             how to check it"
        );
        assert_eq!(
            held_pane_lines(
                "tab",
                "blocked",
                Outcome::Pass,
                Some("look"),
                &handoffs[..1]
            ),
            "tab: blocked --pass--> paused - held here for a person, at `look`'s gate\n\n  \
             what it did"
        );
    }

    /// A task parked on the gate, as `report` would have left it.
    fn paused_at_deploy(repo: &Repo, id: &str) {
        add(repo, id, &[]);
        let mut task = queued(repo, id);
        task.set_stage("deploy", None);
        task.front.paused_at = Some("deploy".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();
    }

    /// A lane can no longer answer its own gate: `spoolway resume` run with
    /// `from_step: Some(...)` — what the CLI boundary passes when
    /// `SPOOLWAY_STEP` is set — is refused before it ever reads the task,
    /// naming why, unless that step is `blocked`.
    #[test]
    fn resume_refuses_from_inside_a_lanes_own_environment() {
        let (repo, _root_guard) = fixture("gate-jumper");
        let pipelines = gate_pipelines();
        paused_at_deploy(&repo, "ship");

        let err = resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            Some("deploy"),
        )
        .expect_err("a lane must not be able to answer its own gate");
        let said = format!("{err:#}");
        assert!(said.contains("lane's own environment"), "{said}");
        assert!(said.contains("ask the person watching the board"), "{said}");

        // Refused before anything moved.
        let task = queued(&repo, "ship");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
    }

    /// The one exception to the refusal above: a lane on `blocked` may put
    /// another stopped task back on its step, since clearing a block is
    /// often a question about another task.
    #[test]
    fn a_lane_on_blocked_may_resume_another_stopped_task() {
        let (repo, _root_guard) = fixture("blocked-lane-resumes-sibling");
        let pipelines = gate_pipelines();
        add(&repo, "sibling", &[]);
        let mut task = queued(&repo, "sibling");
        task.front.blocked_from = Some("build".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "sibling".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            Some(crate::pipeline::BLOCKED),
        )
        .unwrap();

        let task = queued(&repo, "sibling");
        assert_eq!(task.stage(), "build");
    }

    fn resume_args(task: &str, stage: Option<&str>) -> crate::cli::ResumeArgs {
        crate::cli::ResumeArgs {
            task: task.into(),
            stage: stage.map(str::to_string),
            message: None,
            skip_hook: false,
        }
    }

    /// A task whose lane is running a step is not stopped, so there is
    /// nothing to resume. Rewinding it would leave the lane's own later
    /// report refused.
    #[test]
    fn a_running_task_is_refused_by_resume_and_stays_where_it_is() {
        let (repo, _root_guard) = fixture("resume-running");
        let pipelines = gate_pipelines();
        add(&repo, "busy", &[]);
        let mut task = queued(&repo, "busy");
        task.set_stage("deploy", None);
        task.save().unwrap();

        for stage in [None, Some("build")] {
            let err = resume(&repo, &pipelines, &resume_args("busy", stage), None)
                .expect_err("a running task is not resumable");
            let said = format!("{err:#}");
            assert!(said.contains("busy") && said.contains("deploy"), "{said}");
        }
        assert_eq!(queued(&repo, "busy").stage(), "deploy");
    }

    /// A task still waiting in the queue has not started, so `--stage` may
    /// not skip it past the steps in front of the one it names.
    #[test]
    fn a_still_queued_task_is_refused_by_resume_stage_and_skips_no_steps() {
        let (repo, _root_guard) = fixture("resume-queued");
        let pipelines = gate_pipelines();
        add(&repo, "waiting", &[]);

        let err = resume(
            &repo,
            &pipelines,
            &resume_args("waiting", Some("announce")),
            None,
        )
        .expect_err("a queued task is not resumable");
        let said = format!("{err:#}");
        assert!(
            said.contains("waiting") && said.contains("queued"),
            "{said}"
        );
        assert_eq!(queued(&repo, "waiting").stage(), crate::pipeline::QUEUED);
    }

    /// A parent stopped by its hook is held for a person like a blocked one,
    /// so the child's refusal says to resume it: waiting for it to finish
    /// would wait for something that never happens on its own.
    #[test]
    fn resume_stage_while_a_parent_is_hook_failed_says_to_resume_it() {
        let (repo, _root_guard) = fixture("resume-hook-failed-dependency");
        let pipelines = gate_pipelines();
        add(&repo, "parent", &[]);
        let mut parent = queued(&repo, "parent");
        parent.front.hook_paused = Some(crate::pipeline::QUEUED.into());
        parent.set_stage(crate::pipeline::HOOK_FAILED, None);
        parent.save().unwrap();
        add(&repo, "child", &["parent"]);
        let mut child = queued(&repo, "child");
        child.front.blocked_from = Some("build".into());
        child.set_stage(crate::pipeline::BLOCKED, None);
        child.save().unwrap();

        let err = resume(
            &repo,
            &pipelines,
            &resume_args("child", Some("deploy")),
            None,
        )
        .expect_err("a child must wait for its parent");
        assert_eq!(
            format!("{err:#}"),
            "child depends on parent, which is hook_failed — resume parent first"
        );
    }

    /// A child may not be resumed onto a step while a task it depends on has
    /// not finished. The refusal names that task and its state.
    #[test]
    fn resume_stage_is_refused_while_a_task_it_depends_on_is_not_done() {
        let (repo, _root_guard) = fixture("resume-unmet-dependency");
        let pipelines = gate_pipelines();
        add(&repo, "parent", &[]);
        let mut parent = queued(&repo, "parent");
        parent.front.blocked_from = Some("build".into());
        parent.set_stage(crate::pipeline::BLOCKED, None);
        parent.save().unwrap();
        add(&repo, "child", &["parent"]);
        let mut child = queued(&repo, "child");
        child.front.blocked_from = Some("build".into());
        child.set_stage(crate::pipeline::BLOCKED, None);
        child.save().unwrap();

        let err = resume(
            &repo,
            &pipelines,
            &resume_args("child", Some("deploy")),
            None,
        )
        .expect_err("a child must wait for its parent");
        let said = format!("{err:#}");
        assert!(
            said.contains("parent") && said.contains(crate::pipeline::BLOCKED),
            "{said}"
        );
        assert_eq!(queued(&repo, "child").stage(), crate::pipeline::BLOCKED);
    }

    /// A task on a stage no pipeline defines is not running anything: a
    /// pipeline edited under it must still be reachable by hand.
    #[test]
    fn a_task_on_an_unknown_stage_stays_resumable() {
        let pipelines = looping_pipelines(2);
        let (id, stage) = ("gone", "removed-step");
        let (repo, _root_guard) = fixture(&format!("resume-unknown-stage-{id}"));
        add(&repo, id, &[]);
        let mut task = queued(&repo, id);
        task.set_stage_unbanked(stage, "test setup");
        task.save().unwrap();

        resume(&repo, &pipelines, &resume_args(id, Some("work")), None)
            .unwrap_or_else(|e| panic!("`{id}` on `{stage}` must resume: {e:#}"));
        assert_eq!(queued(&repo, id).stage(), "work");
    }

    /// A dependency that is neither queued nor archived is unknown, which
    /// the dispatcher holds a task for, so `--stage` may not go past it.
    #[test]
    fn resume_stage_is_refused_for_a_dependency_that_is_not_a_task() {
        let (repo, _root_guard) = fixture("resume-unknown-dependency");
        let pipelines = gate_pipelines();
        add(&repo, "lgoin", &[]);
        add(&repo, "child", &["lgoin"]);
        // Queueing refuses an unknown dependency, so the parent leaves the
        // queue afterwards without being archived.
        std::fs::remove_file(repo.queue_dir().join("lgoin.md")).unwrap();
        let mut child = queued(&repo, "child");
        child.front.blocked_from = Some("build".into());
        child.set_stage(crate::pipeline::BLOCKED, None);
        child.save().unwrap();

        let err = resume(
            &repo,
            &pipelines,
            &resume_args("child", Some("deploy")),
            None,
        )
        .expect_err("an unknown dependency holds the child");
        let said = format!("{err:#}");
        assert!(
            said.contains("lgoin") && said.contains("not a task"),
            "{said}"
        );
    }

    /// A parent that is running rather than stopped cannot be resumed, so the
    /// refusal tells the person to wait instead of to resume it.
    #[test]
    fn resume_stage_tells_a_person_to_wait_for_a_running_parent() {
        let (repo, _root_guard) = fixture("resume-running-parent");
        let pipelines = gate_pipelines();
        add(&repo, "parent", &[]);
        let mut parent = queued(&repo, "parent");
        parent.set_stage("build", None);
        parent.save().unwrap();
        add(&repo, "child", &["parent"]);
        let mut child = queued(&repo, "child");
        child.front.blocked_from = Some("build".into());
        child.set_stage(crate::pipeline::BLOCKED, None);
        child.save().unwrap();

        let err = resume(
            &repo,
            &pipelines,
            &resume_args("child", Some("deploy")),
            None,
        )
        .expect_err("a running parent holds the child");
        let said = format!("{err:#}");
        assert!(said.contains("wait for parent"), "{said}");
        assert!(!said.contains("resume parent"), "{said}");
    }

    /// A parent on `done` is still in the queue until cleanup archives it, and
    /// it holds the child. The refusal says why, rather than calling a `done`
    /// task unfinished without explanation.
    #[test]
    fn resume_stage_explains_a_parent_that_is_done_but_not_archived() {
        let (repo, _root_guard) = fixture("resume-done-parent");
        let pipelines = gate_pipelines();
        add(&repo, "parent", &[]);
        add(&repo, "child", &["parent"]);
        let mut parent = queued(&repo, "parent");
        parent.set_stage(crate::pipeline::DONE, None);
        parent.save().unwrap();
        let mut child = queued(&repo, "child");
        child.front.blocked_from = Some("build".into());
        child.set_stage(crate::pipeline::BLOCKED, None);
        child.save().unwrap();

        let err = resume(
            &repo,
            &pipelines,
            &resume_args("child", Some("deploy")),
            None,
        )
        .expect_err("a parent still in the queue holds the child");
        let said = format!("{err:#}");
        assert!(
            said.contains("done but not yet cleaned up and archived"),
            "{said}"
        );
        assert!(said.contains("wait for parent"), "{said}");
    }

    /// A lane on `blocked` may unblock other stopped tasks but never the task
    /// it is itself working on.
    #[test]
    fn a_lane_on_blocked_may_not_resume_its_own_task() {
        let (repo, _root_guard) = fixture("blocked-lane-resumes-itself");
        let pipelines = gate_pipelines();
        add(&repo, "mine", &[]);
        let mut task = queued(&repo, "mine");
        task.front.blocked_from = Some("build".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        let err = crate::platform::test_env::with_env(TASK_ENV, "mine", || {
            resume(
                &repo,
                &pipelines,
                &resume_args("mine", None),
                Some(crate::pipeline::BLOCKED),
            )
        })
        .expect_err("a lane may not unblock its own task");
        let said = format!("{err:#}");
        assert!(said.contains("mine") && said.contains("own"), "{said}");
        assert_eq!(queued(&repo, "mine").stage(), crate::pipeline::BLOCKED);
    }

    /// Bounded even from `blocked`: a task waiting on a gate is a person's to
    /// answer, and `--stage` is not a lane's to hand it either.
    #[test]
    fn a_lane_on_blocked_may_not_resume_past_a_gate_or_reroute() {
        let (repo, _root_guard) = fixture("blocked-lane-cannot-cross-a-gate");
        let pipelines = gate_pipelines();
        paused_at_deploy(&repo, "ship");

        let gate = resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            Some(crate::pipeline::BLOCKED),
        )
        .expect_err("a lane must not answer a gate on another task's behalf");
        assert!(format!("{gate:#}").contains("waiting on a gate"));

        // Depends on `ship`: both share `add`'s own `group: demo`, and a
        // group is one chain now — this test has no stake in the two being
        // unrelated, only in `sibling` itself being a second, distinct task.
        add(&repo, "sibling", &["ship"]);
        let mut task = queued(&repo, "sibling");
        task.front.blocked_from = Some("build".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        let rerouted = resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "sibling".into(),
                stage: Some("announce".into()),
                message: None,
                skip_hook: false,
            },
            Some(crate::pipeline::BLOCKED),
        )
        .expect_err("a lane must not reroute another task by hand");
        assert!(format!("{rerouted:#}").contains("--stage"));
    }

    /// The whole of what a gate is: spoolway does not act on a gated step's
    /// pass, and a person's `resume` is the thing that does.
    ///
    /// The old arrangement asked the *lane* to stop and ask, which is a request
    /// rather than a mechanism — three plan runs against a small local model,
    /// three gated steps, and every one of them reported a pass and walked
    /// straight through.
    #[test]
    fn a_gated_steps_pass_waits_for_a_person_and_resume_lets_it_past() {
        let (repo, _root_guard) = fixture("gate-release");
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.set_stage("deploy", None);
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("ship".into()),
                stage: None,
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("deployed".into()),
                handoff: vec!["what it did".into()],
            },
            Some("deploy"),
        )
        .unwrap();

        let task = queued(&repo, "ship");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("deploy"));
        assert_eq!(task.front.paused_by.as_deref(), Some("gate"));

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: None,
                message: Some("looks right".into()),
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "ship");
        assert_eq!(task.stage(), "announce", "resume takes the `on_pass` route");
        assert_eq!(task.front.paused_at, None);
        assert_eq!(task.front.paused_by, None, "cleared alongside paused_at");
    }

    /// `deploy` from [`gate_pipelines`], gated with `gate`, reports `outcome`;
    /// the stage the task lands on and the step it is held at.
    fn landing_after(gate: &str, outcome: Outcome) -> (String, Option<String>) {
        let (repo, _root_guard) = fixture(&format!("gate-value-{gate}-{outcome:?}"));
        let yaml = "steps:\n  \
             - id: build\n    agent: pi\n    on_pass: deploy\n  \
             - id: deploy\n    agent: pi\n    gate: GATE\n    loop: 2\n    on_pass: announce\n    \
               on_fail: build\n  \
             - id: announce\n    agent: pi\n    on_pass: done\n"
            .replace("GATE", gate);
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse("default", &yaml).unwrap(),
        );
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.set_stage("deploy", None);
        task.save().unwrap();
        report_outcome(&repo, &pipelines, "ship", outcome);
        let task = queued(&repo, "ship");
        (task.stage().to_string(), task.front.paused_at.clone())
    }

    /// `gate:` names what it holds. `on_pass` holds a pass and lets a fail
    /// round the loop, `on_fail` the reverse, `always` holds both, and
    /// `true`, the spelling every pipeline written before the names carries,
    /// holds a pass as it always did.
    #[test]
    fn a_gate_holds_the_outcome_it_names() {
        let held = |at: &str| (crate::pipeline::PAUSED.to_string(), Some(at.to_string()));
        assert_eq!(landing_after("on_pass", Outcome::Pass), held("deploy"));
        assert_eq!(landing_after("on_pass", Outcome::Fail).0, "build");
        assert_eq!(landing_after("on_fail", Outcome::Fail), held("deploy"));
        assert_eq!(landing_after("on_fail", Outcome::Pass).0, "announce");
        assert_eq!(landing_after("always", Outcome::Pass), held("deploy"));
        assert_eq!(landing_after("always", Outcome::Fail), held("deploy"));
        assert_eq!(landing_after("true", Outcome::Pass), held("deploy"));
        assert_eq!(landing_after("true", Outcome::Fail).0, "build");
        assert_eq!(landing_after("false", Outcome::Pass).0, "announce");
    }

    /// A fail held by a step's own `gate: on_fail` resumes down that step's
    /// `on_fail`, as a fail a task's `gate_at` caught does, rather than on
    /// by `on_pass`.
    #[test]
    fn a_held_fail_resumes_down_the_steps_on_fail() {
        let (repo, _root_guard) = fixture("gate-on-fail-resume");
        let mut pipelines = gate_pipelines();
        pipelines
            .pipelines
            .get_mut("default")
            .unwrap()
            .steps
            .iter_mut()
            .find(|step| step.id == "deploy")
            .unwrap()
            .gate = Some(crate::pipeline::GateOn::OnFail);
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.set_stage("deploy", None);
        task.save().unwrap();

        report_outcome(&repo, &pipelines, "ship", Outcome::Fail);
        assert_eq!(queued(&repo, "ship").stage(), crate::pipeline::PAUSED);

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(queued(&repo, "ship").stage(), "build");
    }

    /// An unblocker's `--pass` from `blocked` is held at the gate of the
    /// step the task blocked on only when that gate holds a pass. A `gate:
    /// on_fail` there holds nothing the unblocker reports, so reading it as
    /// a pass gate would park a pass nobody asked to see.
    #[test]
    fn only_a_gate_that_holds_a_pass_holds_an_unblockers_pass() {
        let route = |gate: &str| {
            let yaml = format!(
                "steps:\n  - id: look\n    agent: pi\n    gate: {gate}\n    \
                 on_pass: e2e\n    on_fail: look2\n  \
                 - id: look2\n    agent: pi\n    on_pass: e2e\n  \
                 - id: e2e\n    agent: pi\n    on_pass: done\n"
            );
            crate::pipeline::Pipeline::parse("default", &yaml).unwrap()
        };
        for (gate, held) in [("on_pass", true), ("always", true), ("on_fail", false)] {
            assert_eq!(
                first_gated_from(&route(gate), "look").as_deref(),
                held.then_some("look"),
                "{gate}"
            );
            assert_eq!(
                gate_between(&route(gate), "look", "e2e").as_deref(),
                held.then_some("look"),
                "{gate}"
            );
        }
    }

    /// A gated pass writes two status-log lines, not one: spoolway's own
    /// arrival note, credited to no step, and the lane's own `-m` right
    /// under it, credited to the step it reported from — the Mockup's own
    /// shape. `set_stage`'s arrival line used to be the only one, and the
    /// lane's account of its own pass was thrown away entirely.
    #[test]
    fn a_gated_pass_writes_the_arrival_note_and_the_lanes_own_message() {
        let (repo, _root_guard) = fixture("gate-hands-over-status-log");
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.set_stage("deploy", None);
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("ship".into()),
                stage: None,
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("Rendering matches the mockup exactly.".into()),
                handoff: vec!["what it did".into()],
            },
            Some("deploy"),
        )
        .unwrap();

        let task = queued(&repo, "ship");
        let log = task.section("## Status Log").unwrap_or_default();
        let arrival = log
            .lines()
            .find(|line| line.contains("held by this step's own gate"))
            .unwrap_or_else(|| panic!("no gate arrival line: {log}"));
        assert!(
            arrival.contains("→ `paused`"),
            "the arrival line is spoolway's own: {log}"
        );
        let own_message = log
            .lines()
            .find(|line| line.contains("Rendering matches the mockup exactly."))
            .unwrap_or_else(|| panic!("the lane's own message never reached the log: {log}"));
        assert!(
            own_message.contains("`deploy`:") && !own_message.contains('→'),
            "credited to the step it reported from, with no arrow — it is not a transition: {log}"
        );
    }

    /// `caught_at` — read by `resume` and the board alike — must still tell a
    /// gate catch from a pause raised at `blocked` itself for a task that
    /// paused before `paused_by` existed: `report` strips it here rather than
    /// setting it, the same shape a task file written before this key would
    /// carry. The fallback is `last_report.step == gated`, exactly what
    /// `caught_at` always inferred this from.
    #[test]
    fn a_gated_pass_with_no_paused_by_still_resumes_by_the_old_inference() {
        let (repo, _root_guard) = fixture("gate-release-no-paused-by");
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.set_stage("deploy", None);
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("ship".into()),
                stage: None,
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("deployed".into()),
                handoff: vec!["what it did".into()],
            },
            Some("deploy"),
        )
        .unwrap();

        let mut task = queued(&repo, "ship");
        assert_eq!(task.front.paused_by.as_deref(), Some("gate"));
        task.front.paused_by = None;
        task.save().unwrap();

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "ship");
        assert_eq!(
            task.stage(),
            "announce",
            "resume still takes the on_pass route"
        );
    }

    /// `paused_by` is what actually decides `caught_at` now, not a second
    /// check against `last_report.step` that happens to agree with it on
    /// every real report — a task whose `last_report` names a step other
    /// than the one it paused at (never written by `report` itself, but
    /// nothing stops a hand edit) still reads as a catch once `paused_by` is
    /// set, which the old `last_report.step == gated` check alone would
    /// have refused.
    #[test]
    fn paused_by_alone_is_enough_for_caught_at_to_read_a_catch() {
        let (repo, _root_guard) = fixture("caught-at-paused-by-alone");
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.front.paused_at = Some("deploy".into());
        task.front.paused_by = Some("schedule".into());
        task.front.last_report = Some(crate::task::LastReport {
            step: "build".into(),
            ..crate::task::LastReport::neutral()
        });
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        assert_eq!(
            caught_at(&task, "deploy"),
            Some(Caught::Pass),
            "paused_by alone should be enough, whatever last_report.step names"
        );
    }

    /// The other road to the same pause: a task's own `gate_at`, set by
    /// whoever wrote its task, holds it after a step the pipeline never
    /// declared `gate: true` on — `build` here, which routes straight to
    /// `deploy` for every other task on this pipeline.
    #[test]
    fn a_tasks_own_gate_at_pauses_a_step_the_pipeline_never_gated() {
        let (repo, _root_guard) = fixture("gate-at");
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.front.gate_at = Some("build".into());
        task.set_stage("build", None);
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("ship".into()),
                stage: None,
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("built".into()),
                handoff: vec!["what it did".into()],
            },
            Some("build"),
        )
        .unwrap();

        let task = queued(&repo, "ship");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("build"));
        assert_eq!(task.front.paused_by.as_deref(), Some("schedule"));
        // Spent the moment it fired, unlike a pipeline's own `gate: true`,
        // which never comes off — a later route back onto `build` must not
        // find it still armed.
        assert_eq!(task.front.gate_at, None);

        // `resume` reads `paused_at` exactly as it does for a pipeline's own
        // gate — nothing downstream needed to learn a second way to get here.
        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        let task = queued(&repo, "ship");
        assert_eq!(task.stage(), "deploy", "resume takes `build`'s on_pass");

        // A later route back onto `build` — `deploy` failing round-trips
        // here through its own `on_fail` — passes straight through this
        // time: the schedule was a one-time answer, not a standing gate.
        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("ship".into()),
                stage: None,
                pass: false,
                fail: true,
                block: false,
                pause: false,
                message: Some("needs another pass".into()),
                handoff: vec![],
            },
            Some("deploy"),
        )
        .unwrap();
        assert_eq!(queued(&repo, "ship").stage(), "build");

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("ship".into()),
                stage: None,
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("built again".into()),
                handoff: vec![],
            },
            Some("build"),
        )
        .unwrap();
        let task = queued(&repo, "ship");
        assert_eq!(
            task.stage(),
            "deploy",
            "the second arrival at `build` is not gated again"
        );
        assert_eq!(task.front.paused_at, None);
    }

    /// A schedule is not choosy about what it catches — a fail holds the task
    /// on `paused` exactly as a pass would, rather than being let round
    /// `deploy`'s own `on_fail` loop back to `build`. `spoolway resume` then
    /// sends the caught fail down `deploy`'s own `on_fail`, the route the
    /// failure chose, even though `deploy` is an agent step. `deploy` rather
    /// than `build`, whose own `on_fail` is the default `blocked` — a caught
    /// fail bound for `blocked` anyway is
    /// `a_tasks_own_gate_at_catches_a_block_and_resume_sends_it_to_blocked`'s
    /// own case, not this one.
    #[test]
    fn a_tasks_own_gate_at_catches_a_failing_step_and_resume_takes_on_fail() {
        let (repo, _root_guard) = fixture("gate-at-fail");
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.front.gate_at = Some("deploy".into());
        task.set_stage("deploy", None);
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("ship".into()),
                stage: None,
                pass: false,
                fail: true,
                block: false,
                pause: false,
                message: Some("the migration failed".into()),
                handoff: vec!["what it did".into()],
            },
            Some("deploy"),
        )
        .unwrap();

        let task = queued(&repo, "ship");
        assert_eq!(
            task.stage(),
            crate::pipeline::PAUSED,
            "a schedule catches a fail, not only a pass"
        );
        assert_eq!(task.front.paused_at.as_deref(), Some("deploy"));
        assert_eq!(task.front.gate_at, None, "spent the moment it fired");
        assert_eq!(
            task.front.blocked_from, None,
            "`deploy`'s own on_fail is not `blocked`, so nothing here should have set it"
        );

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(
            queued(&repo, "ship").stage(),
            "build",
            "a caught fail at an agent step goes down its `on_fail`, not on by `on_pass`"
        );
    }

    /// A schedule catches a block too, and everything a raw `--block` already
    /// carries survives the catch: `set_blocked_from` still runs ahead of it,
    /// so `blocked_from` names the step it stopped on. `spoolway resume` reads
    /// that back and sends a caught block straight to `blocked` — exactly
    /// where it would have landed unheld.
    #[test]
    fn a_tasks_own_gate_at_catches_a_block_and_resume_sends_it_to_blocked() {
        let (repo, _root_guard) = fixture("gate-at-block");
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.front.gate_at = Some("build".into());
        task.set_stage("build", None);
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("ship".into()),
                stage: None,
                pass: false,
                fail: false,
                block: true,
                pause: false,
                message: Some("needs a credential no lane can mint".into()),
                handoff: vec!["what it did".into()],
            },
            Some("build"),
        )
        .unwrap();

        let task = queued(&repo, "ship");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("build"));
        assert_eq!(
            task.front.blocked_from.as_deref(),
            Some("build"),
            "set_blocked_from still runs ahead of the catch"
        );
        assert_eq!(task.front.gate_at, None);

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(
            queued(&repo, "ship").stage(),
            crate::pipeline::BLOCKED,
            "a caught block goes to `blocked`, exactly where it would have landed unheld"
        );
    }

    /// The bug review finding 4 caught: `caught_at` read a *stale*
    /// `blocked_from` as a caught block, because nothing cleared it once the
    /// task moved past the step it named without landing on `blocked`. Spend
    /// exactly the road that used to leave it standing — a caught block,
    /// rerouted with `--stage` to a step other than `blocked` — then send
    /// the same step round again with a fresh schedule and a clean pass, and
    /// the pass must still read as a pass.
    #[test]
    fn a_caught_pass_is_not_read_as_a_block_because_an_old_blocked_from_still_names_the_step() {
        let (repo, _root_guard) = fixture("gate-at-stale-blocked-from");
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.front.gate_at = Some("deploy".into());
        task.set_stage("deploy", None);
        task.save().unwrap();

        // A caught block, rerouted with `--stage` onto `build` — which is
        // what used to leave `blocked_from: deploy` standing.
        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("ship".into()),
                stage: None,
                pass: false,
                fail: false,
                block: true,
                pause: false,
                message: Some("the forge is down".into()),
                handoff: vec!["what it did".into()],
            },
            Some("deploy"),
        )
        .unwrap();
        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: Some("build".into()),
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(queued(&repo, "ship").stage(), "build");
        assert_eq!(queued(&repo, "ship").front.blocked_from, None);

        // Back to `deploy`, freshly scheduled, and this time it passes clean.
        let mut task = queued(&repo, "ship");
        task.front.gate_at = Some("deploy".into());
        task.set_stage("deploy", None);
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("ship".into()),
                stage: None,
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("deployed".into()),
                handoff: vec!["what it did".into()],
            },
            Some("deploy"),
        )
        .unwrap();
        let task = queued(&repo, "ship");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(
            task.front.blocked_from, None,
            "nothing blocked this time, so nothing should have set it"
        );

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(
            queued(&repo, "ship").stage(),
            "announce",
            "a clean pass must go on by `on_pass`, not to `blocked` off a stale `blocked_from`"
        );
    }

    /// `gate:` is not one of the checks unattended skips. A run with nobody
    /// in it still has no one to approve a gate, so the pass parks on
    /// `paused`, and waits for `spoolway resume` regardless of who is
    /// watching.
    #[test]
    fn an_unattended_gated_pass_still_parks_on_paused() {
        let (repo, _root_guard) = fixture("gate-unattended");
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);
        let mut task = queued(&repo, "ship");
        task.set_stage("deploy", None);
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("ship".into()),
                stage: None,
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("deployed".into()),
                handoff: vec!["what it did".into()],
            },
            Some("deploy"),
        )
        .unwrap();

        let task = queued(&repo, "ship");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("deploy"));
    }

    /// `resume` reads which of the two questions a paused task is asking, so
    /// the person naming it never has to: with no override it goes past the
    /// gate, the same as `release` used to.
    #[test]
    fn resuming_a_paused_task_with_no_stage_lets_it_past_the_gate() {
        let (repo, _root_guard) = fixture("gate-unblock");
        let pipelines = gate_pipelines();
        paused_at_deploy(&repo, "ship");

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        let task = queued(&repo, "ship");
        assert_eq!(task.stage(), "announce", "`deploy`'s on_pass route");
        assert_eq!(task.front.paused_at, None);
    }

    /// Naming a step by hand is still a person overriding the route, even on
    /// a paused task — `--stage` reroutes it instead of letting it past the
    /// gate.
    #[test]
    fn resuming_a_paused_task_with_a_stage_reroutes_it_instead() {
        let (repo, _root_guard) = fixture("gate-unblock");
        let pipelines = gate_pipelines();
        paused_at_deploy(&repo, "ship");

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "ship".into(),
                stage: Some("build".into()),
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();
        let task = queued(&repo, "ship");
        assert_eq!(task.stage(), "build");
        assert_eq!(task.front.paused_at, None);
    }

    /// A person's resume of a task held on `blocked` starts every count
    /// again, like the unblocker's pass: the step it goes back to is not
    /// walked straight into the limit that sent the task there.
    #[test]
    fn a_hand_resume_from_blocked_resets_every_arrival_count() {
        let (repo, _root_guard) = fixture("unblock-keeps-arrivals-spent");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);

        let pipelines = Pipelines::builtin();

        // Spent right up to `implement`'s own limit, and one arrival at the
        // other end of the pipeline that nobody has looked at.
        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.front
            .arrivals
            .insert("implement".into(), implement_limit(&pipelines));
        task.front.arrivals.insert("refresh".into(), 1);
        task.front.blocked_from = Some("review".into());
        task.set_stage("blocked", None);
        task.save().unwrap();

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), "review");
        assert_eq!(
            task.rounds_at("implement"),
            0,
            "the spent budget starts again"
        );
        assert_eq!(
            task.rounds_at("refresh"),
            0,
            "and so does every other step's"
        );
        // Only the one lap this move itself banked: the history before it is gone.
        assert_eq!(task.front.rounds.len(), 1, "{:?}", task.front.rounds);

        report_outcome(&repo, &pipelines, "stuck", Outcome::Fail);
        assert_eq!(
            queued(&repo, "stuck").stage(),
            "implement",
            "the next failure is the first arrival at `implement` again, not a refusal"
        );
    }

    /// The board's STEP column reads `Task::rounds_at`, which answers off
    /// `Frontmatter::arrivals` — a map of its own, banked beside `rounds` in
    /// `Task::set_stage`. `resume_at` refunds nothing, so a resume from a step
    /// that is not `blocked` keeps what a task has genuinely stood at: here a
    /// task held on `paused` after standing at `implement` twice keeps showing
    /// `↻2` when a person resumes it.
    #[test]
    fn a_hand_resume_not_from_blocked_does_not_erase_a_steps_arrival_count() {
        let (repo, _root_guard) = fixture("unblock-keeps-arrivals");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.set_stage("implement", None); // queued->implement: 1
        task.set_stage("review", None); // implement->review: 1
        task.set_stage("implement", None); // review->implement: 1
        task.set_stage("review", None); // implement->review: 2
        task.save().unwrap();

        let before = queued(&repo, "stuck");
        assert_eq!(
            before.rounds_at("implement"),
            2,
            "two genuine arrivals at `implement` before anything is resumed"
        );

        let mut task = before;
        task.front.blocked_from = Some("review".into());
        task.set_stage("paused", None);
        task.save().unwrap();

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), "review");
        assert_eq!(
            task.rounds_at("implement"),
            2,
            "a hand resume touches neither `rounds` nor `arrivals` — `implement` was \
             still visited twice"
        );
    }

    /// The lane that blocked did the reading, the exploring and usually the
    /// work; a fresh session on the same step pays for all of it again to get
    /// back where that one already was. Resuming marks the step to be
    /// continued instead, and names the step so that a launch of any *other*
    /// one cannot pick the mark up by accident.
    #[test]
    fn resuming_marks_the_step_it_resumes_to_be_continued() {
        let (repo, _root_guard) = fixture("unblock-marks-resume");
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.front.blocked_from = Some("review".into());
        task.set_stage("blocked", None);
        task.save().unwrap();

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        assert_eq!(
            queued(&repo, "stuck").front.resume.as_deref(),
            Some("review")
        );
    }

    /// A task parked before it ever started — `pause` on a `queued` row, which
    /// records no `parked_from` — goes back onto `queued`, not the entry
    /// step: it is the `queued` arm that applies the dependency and hook
    /// gates, and a resume that lands past it launches the task off a
    /// dependency still mid-work (jobs review finding 1).
    ///
    /// The round trip banks nothing, the same as `unpark`'s own: the task
    /// never left `queued`, so `paused->queued` is a lap no pipeline routed,
    /// not one to count against a `loop:` budget.
    #[test]
    fn resuming_a_task_parked_off_queued_lands_it_back_on_queued() {
        let (repo, _root_guard) = fixture("unpark-from-queued");
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        crate::status::park(&mut task, "paused from the board", false);
        task.save().unwrap();
        assert_eq!(
            task.front.parked_from, None,
            "what `park` leaves on `queued`"
        );
        let arrived_from_before = task.front.arrived_from.clone();

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), crate::pipeline::QUEUED);
        assert_eq!(task.front.paused_at, None);
        assert!(task.front.rounds.is_empty(), "{:?}", task.front.rounds);
        assert_eq!(task.front.arrived_from, arrived_from_before);
    }

    /// A bare `spoolway resume` on a `pause`-parked task reaches `unpark`, not
    /// `resume_at`: the round trip banks no lap, gives nothing back (there
    /// was nothing to give back), and marks the step to be continued the
    /// same way a real resume does.
    #[test]
    fn resuming_a_parked_task_puts_it_back_without_banking_a_lap() {
        let (repo, _root_guard) = fixture("unpark-round-trip");
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.set_stage("implement", None);
        let rounds_before = task.front.rounds.clone();
        let arrivals_before = task.front.arrivals.clone();
        let prompts_before = task.front.steps.clone();
        let arrived_from_before = task.front.arrived_from.clone();
        task.front.parked_from = Some("implement".into());
        task.set_stage_unbanked(crate::pipeline::PAUSED, "paused from the board");
        task.save().unwrap();

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), "implement");
        assert_eq!(task.front.rounds, rounds_before);
        assert_eq!(task.front.arrivals, arrivals_before);
        assert_eq!(task.front.steps, prompts_before);
        assert_eq!(task.front.arrived_from, arrived_from_before);
        assert_eq!(task.front.blocked_from, None);
        assert_eq!(task.front.resume.as_deref(), Some("implement"));
        let log = task.section("## Status Log").unwrap();
        assert!(log.contains("put back from the board"), "{log}");
        assert!(!log.to_lowercase().contains("unblocked"), "{log}");
    }

    /// The way out the held line names works: a task blocked on a pipeline
    /// that was since deleted cannot be resumed, the refusal says to correct
    /// `pipeline:` and why, and once the key names a pipeline that exists a
    /// bare resume carries it on from the step it stood on, with its branch
    /// and commits untouched. Fails before the change only on the refusal's
    /// words; the second half pins that the way out keeps the step.
    #[test]
    fn a_blocked_task_on_a_deleted_pipeline_resumes_once_its_pipeline_is_corrected() {
        let (repo, _root_guard) = fixture("resume-after-pipeline-fix");
        add(&repo, "stranded", &[]);
        let mut task = queued(&repo, "stranded");
        task.front.pipeline = Some("retired".into());
        task.front.branch = Some("task/stranded".into());
        task.set_stage("implement", None);
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("implement".into());
        task.save().unwrap();
        let pipelines = Pipelines::builtin();

        let err = resume(&repo, &pipelines, &resume_args("stranded", None), None).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("task `stranded` is held"), "{message}");
        assert!(message.contains("`retired` is gone"), "{message}");
        assert!(message.contains("then resume it"), "{message}");
        assert!(
            message.contains("set `pipeline:` in the task file"),
            "{message}"
        );
        assert_eq!(queued(&repo, "stranded").stage(), crate::pipeline::BLOCKED);

        let mut task = queued(&repo, "stranded");
        task.front.pipeline = Some("default".into());
        task.save().unwrap();
        resume(&repo, &pipelines, &resume_args("stranded", None), None).unwrap();

        let task = queued(&repo, "stranded");
        assert_eq!(task.stage(), "implement");
        assert_eq!(task.front.branch.as_deref(), Some("task/stranded"));
    }

    /// Pausing a command step and resuming it runs the command again in full:
    /// the exit code its last run left on disk is not the answer to the new
    /// visit, so the run reads as never started rather than as `Exited`.
    #[test]
    fn resuming_a_paused_command_step_forgets_the_exit_code_of_its_old_run() {
        use crate::command_step::{RunState, Runs};

        let (repo, _root_guard) = fixture("unpark-command-rerun");
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.set_stage("handover", None);
        task.save().unwrap();

        // The run exited while nothing was reading it, so only its code is left.
        let dir = repo.commands_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let key = Runs::key("handover", "stuck");
        std::fs::write(
            crate::runfiles::RunFiles::new(dir.clone()).exit_path(&key),
            "1",
        )
        .unwrap();
        let runs = Runs::new(&dir);
        assert_eq!(runs.state(&key), RunState::Exited(1));

        crate::status::park_under_lock(&repo, "stuck", crate::status::ParkedBy::QueuePause)
            .unwrap();
        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        assert_eq!(queued(&repo, "stuck").stage(), "handover");
        assert_eq!(
            runs.state(&key),
            RunState::Fresh,
            "the command must run again in full, not be routed on the old exit code"
        );
    }

    /// A `--stage` reroute past a park leaves `back_onto_its_step`'s ordinary
    /// road rather than `unpark`'s, but the park is answered all the same —
    /// `parked_from` must not survive it, or a later, ordinary retry of the
    /// step it once named would read at launch as a park nobody asked for.
    #[test]
    fn rerouting_a_parked_task_with_a_stage_clears_parked_from_too() {
        let (repo, _root_guard) = fixture("unpark-stage-reroute");
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.set_stage("implement", None);
        task.front.parked_from = Some("implement".into());
        task.set_stage_unbanked(crate::pipeline::PAUSED, "paused from the board");
        task.save().unwrap();

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: Some("review".into()),
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), "review");
        assert_eq!(
            task.front.parked_from, None,
            "a reroute past a park has answered it just as much as putting it \
             back would — left set, `finish_launch_bookkeeping` would read the step's \
             next ordinary retry as a continued park"
        );
    }

    /// The same race a real resume closes for its own lane, closed for a
    /// park too: a stale settled lane left on the step a park just put the
    /// task back on would otherwise read as a lane still waiting for an
    /// answer, and no fresh one would ever start.
    #[test]
    fn unparking_frees_the_stale_lane_it_left_behind() {
        let (repo, _root_guard) = fixture("unpark-stale-lane");
        crate::mux::force_headless_for_test();
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.set_stage("implement", None);
        task.front.parked_from = Some("implement".into());
        task.set_stage_unbanked(crate::pipeline::PAUSED, "paused from the board");
        task.save().unwrap();

        let headless = crate::headless::Headless::new(&repo.root, &repo.home, repo.headless_dir());
        headless
            .start_lane(
                &crate::mux::LaneSpec {
                    name: &crate::mux::run_key("implement", "stuck"),
                    key: &crate::mux::run_key("implement", "stuck"),
                    label: "implementer",
                    kind: "pi",
                    pane_id: "p1",
                    args: &[],
                    env: &std::collections::BTreeMap::new(),
                    path_prefix: None,
                },
                &mut || {},
            )
            .unwrap();

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        assert_eq!(queued(&repo, "stuck").stage(), "implement");
        assert!(
            headless.list_lanes().unwrap().is_empty(),
            "the stale lane must be freed, or the next pass waits on it forever"
        );
    }

    /// Resuming a task past a gate closes the settled lane on the step it is
    /// sent to, the same as every other road out of a stop. A task an unblocker
    /// paused from `blocked` goes back onto the gated step, whose old lane is
    /// still open and idle; left there, the dispatcher would take it for a lane
    /// still waiting on an answer and never start a fresh one.
    #[test]
    fn resuming_past_a_gate_frees_the_stale_lane_on_the_step_it_goes_to() {
        let (repo, _root_guard) = fixture("gate-resume-stale-lane");
        crate::mux::force_headless_for_test();
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);

        let mut task = queued(&repo, "ship");
        task.set_stage("deploy", None);
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("deploy".into());
        task.front.paused_at = Some("deploy".into());
        task.set_stage_unbanked(crate::pipeline::PAUSED, "paused by the unblocker");
        task.save().unwrap();

        let headless = crate::headless::Headless::new(&repo.root, &repo.home, repo.headless_dir());
        for step in ["build", "deploy"] {
            headless
                .start_lane(
                    &crate::mux::LaneSpec {
                        name: &crate::mux::run_key(step, "ship"),
                        key: &crate::mux::run_key(step, "ship"),
                        label: step,
                        kind: "pi",
                        pane_id: "p1",
                        args: &[],
                        env: &std::collections::BTreeMap::new(),
                        path_prefix: None,
                    },
                    &mut || {},
                )
                .unwrap();
        }

        resume(&repo, &pipelines, &resume_args("ship", None), None).unwrap();

        assert_eq!(queued(&repo, "ship").stage(), "deploy");
        let left: Vec<String> = headless
            .list_lanes()
            .unwrap()
            .into_iter()
            .map(|lane| lane.name)
            .collect();
        assert_eq!(
            left,
            [crate::mux::run_key("build", "ship")],
            "the lane on the step the gate sent the task to is closed, the one on another step stays"
        );
    }

    /// A gate answered onto `blocked` frees the settled lane on `blocked`
    /// like every other road, and leaves the lane on the gated step open: the
    /// step the task is sent to is the only one whose lane closes, and the
    /// gated step's screen is what a person resuming it reads to see why it
    /// stopped.
    #[test]
    fn resuming_a_gate_onto_blocked_frees_only_the_blocked_lane() {
        let (repo, _root_guard) = fixture("gate-resume-onto-blocked");
        crate::mux::force_headless_for_test();
        let pipelines = gate_pipelines();
        add(&repo, "ship", &[]);

        let mut task = queued(&repo, "ship");
        task.set_stage("deploy", None);
        task.front.blocked_from = Some("deploy".into());
        task.front.paused_at = Some("deploy".into());
        task.front.paused_by = Some(Gate::Step.as_str().to_string());
        task.front.last_report = Some(crate::task::LastReport {
            step: "deploy".into(),
            outcome: "block".into(),
            at: 1,
            ..crate::task::LastReport::neutral()
        });
        task.set_stage_unbanked(crate::pipeline::PAUSED, "held at the gate");
        task.save().unwrap();

        let headless = crate::headless::Headless::new(&repo.root, &repo.home, repo.headless_dir());
        for step in ["deploy", crate::pipeline::BLOCKED] {
            headless
                .start_lane(
                    &crate::mux::LaneSpec {
                        name: &crate::mux::run_key(step, "ship"),
                        key: &crate::mux::run_key(step, "ship"),
                        label: step,
                        kind: "pi",
                        pane_id: "p1",
                        args: &[],
                        env: &std::collections::BTreeMap::new(),
                        path_prefix: None,
                    },
                    &mut || {},
                )
                .unwrap();
        }

        resume(&repo, &pipelines, &resume_args("ship", None), None).unwrap();

        assert_eq!(queued(&repo, "ship").stage(), crate::pipeline::BLOCKED);
        let left: Vec<String> = headless
            .list_lanes()
            .unwrap()
            .into_iter()
            .map(|lane| lane.name)
            .collect();
        assert_eq!(
            left,
            [crate::mux::run_key("deploy", "ship")],
            "only the lane on `blocked` closes; the gated step's lane stays"
        );
    }

    /// A resume closes the settled lane on the step it sends the task to, and
    /// no other. The task's lanes on steps it has already run are kept open
    /// until it is done, so a person can read what they said; closing them
    /// with every resume would throw that away.
    #[test]
    fn resuming_closes_only_the_lane_on_the_step_it_resumes() {
        let (repo, _root_guard) = fixture("unpark-only-resumed-lane");
        crate::mux::force_headless_for_test();
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.set_stage("implement", None);
        task.front.parked_from = Some("implement".into());
        task.set_stage_unbanked(crate::pipeline::PAUSED, "paused from the board");
        task.save().unwrap();

        let headless = crate::headless::Headless::new(&repo.root, &repo.home, repo.headless_dir());
        for step in ["implement", "review"] {
            headless
                .start_lane(
                    &crate::mux::LaneSpec {
                        name: &crate::mux::run_key(step, "stuck"),
                        key: &crate::mux::run_key(step, "stuck"),
                        label: step,
                        kind: "pi",
                        pane_id: "p1",
                        args: &[],
                        env: &std::collections::BTreeMap::new(),
                        path_prefix: None,
                    },
                    &mut || {},
                )
                .unwrap();
        }

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let left: Vec<String> = headless
            .list_lanes()
            .unwrap()
            .into_iter()
            .map(|lane| lane.name)
            .collect();
        assert_eq!(
            left,
            [crate::mux::run_key("review", "stuck")],
            "the lane on the resumed step is closed, the one on another step stays"
        );
    }

    /// A person who names a stage has rerouted the task rather than resumed it.
    /// The step they chose may have run hours and several steps ago, and
    /// reopening that conversation to answer a decision it never heard is not
    /// what they asked for — that one starts fresh.
    #[test]
    fn resuming_to_a_named_stage_starts_that_step_fresh() {
        let (repo, _root_guard) = fixture("unblock-elsewhere");
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.front.blocked_from = Some("review".into());
        task.set_stage("blocked", None);
        task.save().unwrap();

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: Some("implement".into()),
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), "implement");
        assert_eq!(
            task.front.resume, None,
            "a reroute is not a continuation: nothing of the old lane's is \
             carried into a step the person picked"
        );
    }

    /// A person closes a task whose last step can never pass with `resume
    /// --stage done`: it lands on `done` with every mark of its stop cleared,
    /// and the Status Log names where it stopped, what it skipped and the
    /// person's `-m` as its Note.
    #[test]
    fn resuming_a_blocked_task_at_done_closes_it_and_logs_what_it_skipped() {
        let (repo, _root_guard) = fixture("close-blocked");
        crate::mux::force_headless_for_test();
        add(&repo, "b-noop", &[]);
        let mut task = queued(&repo, "b-noop");
        task.set_stage("handover", None);
        task.front.blocked_from = Some("handover".into());
        task.front.unblock_laps.insert("handover".into(), 2);
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "b-noop".into(),
                stage: Some(crate::pipeline::DONE.into()),
                message: Some("work already on main (#71)".into()),
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "b-noop");
        assert_eq!(task.stage(), crate::pipeline::DONE);
        assert_eq!(task.front.blocked_from, None);
        assert!(task.front.unblock_laps.is_empty());
        assert!(
            task.section("## Status Log").unwrap().contains(
                "→ `done`: resumed from `blocked` at `handover` with --stage done; skipped: \
                 handover. Note: work already on main (#71)"
            ),
            "{}",
            task.section("## Status Log").unwrap()
        );
    }

    /// A gate that caught a failed `review` would resume down its `on_fail`
    /// onto `implement`, so closing it skips that step and every one after
    /// it. With no `-m` the line carries no Note.
    #[test]
    fn closing_a_caught_fail_names_every_step_its_resume_would_run() {
        let (repo, _root_guard) = fixture("close-caught-fail");
        crate::mux::force_headless_for_test();
        add(&repo, "g1", &[]);
        let mut task = queued(&repo, "g1");
        task.set_stage("review", None);
        task.front.last_report = Some(crate::task::LastReport {
            step: "review".into(),
            outcome: "fail".into(),
            ..crate::task::LastReport::neutral()
        });
        task.front.paused_at = Some("review".into());
        task.front.paused_by = Some("schedule".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "g1".into(),
                stage: Some(crate::pipeline::DONE.into()),
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "g1");
        assert_eq!(task.stage(), crate::pipeline::DONE);
        assert_eq!(task.front.paused_at, None);
        assert_eq!(task.front.paused_by, None);
        let log = task.section("## Status Log").unwrap();
        assert!(
            log.trim_end().ends_with(
                "→ `done`: resumed from `paused` at `review` with --stage done; skipped: \
                 implement, review, document, handover"
            ),
            "{log}"
        );
    }

    /// Closing stops a lane still working on the task, interrupting its turn
    /// first, the way a restart stops one; a settled lane is left for the
    /// dispatcher's teardown of the `done` task.
    #[test]
    fn closing_a_task_stops_a_working_lane_and_leaves_a_settled_one() {
        for (status, stopped) in [
            (crate::mux::LaneStatus::Working, true),
            (crate::mux::LaneStatus::Done, false),
        ] {
            let (repo, _root_guard) = fixture("close-stops-lane");
            add(&repo, "stuck", &[]);
            let mut task = queued(&repo, "stuck");
            task.set_stage("implement", None);
            task.front.blocked_from = Some("implement".into());
            task.set_stage(crate::pipeline::BLOCKED, None);
            task.save().unwrap();
            let mux = RestartMux::with_lane(&repo, "stuck", status);

            close_as_done(
                &repo,
                &Pipelines::builtin(),
                queued(&repo, "stuck"),
                &resume_args("stuck", Some(crate::pipeline::DONE)),
                Some(&mux),
            )
            .unwrap();

            let lane = crate::mux::run_key("implement", "stuck");
            let expected: Vec<String> = match stopped {
                true => vec![format!("interrupt {lane}"), format!("stop {lane}")],
                false => Vec::new(),
            };
            assert_eq!(mux.calls(), expected, "{status:?}");
            assert_eq!(queued(&repo, "stuck").stage(), crate::pipeline::DONE);
        }
    }

    /// `resume --stage done` on a `blocked` task whose unblocker is mid-turn
    /// closes it rather than refusing, as a plain resume would, and stops
    /// the unblocker's lane.
    #[test]
    fn closing_a_blocked_task_with_a_live_unblocker_stops_its_lane() {
        let (repo, _root_guard) = fixture("close-blocked-live");
        crate::mux::force_headless_for_test();
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.front.blocked_from = Some("implement".into());
        task.set_stage_unbanked(crate::pipeline::BLOCKED, "test setup");
        task.save().unwrap();
        let (mux, name) = crate::status::testutil::live_headless_lane_at(
            &repo,
            "stuck",
            crate::pipeline::BLOCKED,
            "unblocker",
        );

        resume(
            &repo,
            &Pipelines::builtin(),
            &resume_args("stuck", Some(crate::pipeline::DONE)),
            None,
        )
        .unwrap();

        assert_eq!(queued(&repo, "stuck").stage(), crate::pipeline::DONE);
        assert!(
            !mux.list_lanes()
                .unwrap()
                .iter()
                .any(|lane| lane.name == name),
            "the unblocker must be stopped, or it spends a turn on a `done` task"
        );
    }

    /// A close in the gap where the dispatcher has claimed a `blocked` task
    /// but its unblocker's lane is not listed yet is refused: there is no
    /// lane to stop, and the lane would boot on a `done` task.
    #[test]
    fn closing_a_blocked_task_the_dispatcher_has_claimed_is_refused() {
        let (repo, _root_guard) = fixture("close-blocked-claimed");
        crate::mux::force_headless_for_test();
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.front.blocked_from = Some("implement".into());
        task.set_stage_unbanked(crate::pipeline::BLOCKED, "test setup");
        task.save().unwrap();
        let before = std::fs::read_to_string(&task.path).unwrap();
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        let mut claims = crate::claim::Claims::new(&repo);
        claims.claim("stuck", crate::pipeline::BLOCKED);

        let err = resume(
            &repo,
            &Pipelines::builtin(),
            &resume_args("stuck", Some(crate::pipeline::DONE)),
            None,
        )
        .unwrap_err();

        assert_eq!(
            format!("{err:#}"),
            "task `stuck` is not closed: the dispatcher is starting its `blocked` lane right \
             now, and a lane still starting cannot be stopped yet. run \
             `spoolway resume stuck --stage done` again in a moment; the close then stops \
             that lane."
        );
        assert_eq!(std::fs::read_to_string(&task.path).unwrap(), before);
    }

    /// A backend that cannot list the task's lanes cannot stop one either,
    /// so the close is refused before the task file is written, rather than
    /// reporting `done` with a lane possibly still working.
    #[test]
    fn closing_a_task_whose_lanes_cannot_be_listed_is_refused() {
        let (repo, _root_guard) = fixture("close-unlistable");
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.set_stage("implement", None);
        task.front.blocked_from = Some("implement".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();
        let before = std::fs::read_to_string(&task.path).unwrap();
        let mut mux = RestartMux::with_lane(&repo, "stuck", crate::mux::LaneStatus::Working);
        mux.unlistable = true;

        let err = close_as_done(
            &repo,
            &Pipelines::builtin(),
            queued(&repo, "stuck"),
            &resume_args("stuck", Some(crate::pipeline::DONE)),
            Some(&mux),
        )
        .unwrap_err();

        assert_eq!(
            format!("{err:#}"),
            "task `stuck` is not closed: its lanes could not be listed, so a lane still \
             working on it could not be stopped. check that the `restart-fake` backend \
             answers, then run it again: the backend did not answer"
        );
        assert_eq!(std::fs::read_to_string(&task.path).unwrap(), before);
        assert!(mux.calls().is_empty(), "no lane was touched");
    }

    /// A task whose `done` hook failed is closed like any held task, and the
    /// close spends the hook's stop with it: `hook_paused` and `hook_error`
    /// are cleared and the failed run is forgotten, so the `done` hook the
    /// close leads to fires afresh rather than reading back as the failure.
    #[test]
    fn closing_a_hook_failed_task_forgets_the_failed_hook() {
        let (mut repo, _root_guard) = fixture("close-hook-failed");
        crate::mux::force_headless_for_test();
        write_hook(&repo, "fail.sh", "exit 1");
        add(&repo, "hooked", &[]);
        repo.config.issue_tracking.hook = "fail.sh".into();
        let mut task = queued(&repo, "hooked");
        task.set_stage(crate::pipeline::DONE, None);
        crate::tracking::fire(&repo, &task, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(wait_for_exit_code(&repo, &task, crate::pipeline::DONE), 1);
        task.front.hook_paused = Some(crate::pipeline::DONE.into());
        task.front.hook_error = Some("error connecting to api.github.com".into());
        task.set_stage(crate::pipeline::HOOK_FAILED, None);
        task.save().unwrap();

        close_as_done(
            &repo,
            &Pipelines::builtin(),
            queued(&repo, "hooked"),
            &resume_args("hooked", Some(crate::pipeline::DONE)),
            None,
        )
        .unwrap();

        let task = queued(&repo, "hooked");
        assert_eq!(task.stage(), crate::pipeline::DONE);
        assert_eq!(task.front.hook_paused, None);
        assert_eq!(task.front.hook_error, None);
        assert_eq!(
            crate::tracking::exit_code(&repo, &task, crate::pipeline::DONE),
            None,
            "the failed run must be forgotten so the `done` hook fires again"
        );
    }

    /// Only a task held on `blocked`, `paused` or `hook_failed` is closed.
    /// The board's own road skips the not-stopped refusal for a row holding
    /// a question, so the close makes its own, and moves nothing.
    #[test]
    fn closing_a_task_standing_on_a_step_is_refused() {
        let (repo, _root_guard) = fixture("close-running");
        add(&repo, "busy", &[]);
        let mut task = queued(&repo, "busy");
        task.set_stage("implement", None);
        task.save().unwrap();

        let err = resume_held_row(
            &repo,
            &Pipelines::builtin(),
            &resume_args("busy", Some(crate::pipeline::DONE)),
        )
        .unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "task `busy` is on `implement`, and only a task on `blocked`, `paused` or \
             `hook_failed` can be closed as `done`. to stop it first, run `spoolway queue \
             pause busy`."
        );
        assert_eq!(queued(&repo, "busy").stage(), "implement");
    }

    /// What the shipped `implement` step allows itself to arrive at, read
    /// rather than written down twice.
    fn implement_limit(pipelines: &Pipelines) -> u32 {
        pipelines
            .get("default")
            .unwrap()
            .step("implement")
            .unwrap()
            .arrival_limit()
            .unwrap()
    }

    /// The race `resume` has to close itself: the lane that reported the
    /// block is still sitting settled in its pane until a dispatch pass frees
    /// it — and once the task is back on that lane's step, a pass reads the
    /// stale lane as "waiting for an answer" and never starts a fresh one. A
    /// person who resumes between two passes (ten minutes apart by default)
    /// would wedge the task forever.
    #[test]
    fn resuming_frees_the_stale_lane_that_blocked() {
        let (repo, _root_guard) = fixture("unblock-stale-lane");
        crate::mux::force_headless_for_test();
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);

        let mut task = queued(&repo, "stuck");
        task.front.blocked_from = Some("handover".into());
        task.set_stage("blocked", None);
        task.save().unwrap();

        // The lane that blocked, exactly as it survives a report: settled in
        // its pane, never yet freed by a pass.
        let headless = crate::headless::Headless::new(&repo.root, &repo.home, repo.headless_dir());
        headless
            .start_lane(
                &crate::mux::LaneSpec {
                    name: "stuck · handover",
                    key: "stuck · handover",
                    label: "github",
                    kind: "pi",
                    pane_id: "p1",
                    args: &[],
                    env: &std::collections::BTreeMap::new(),
                    path_prefix: None,
                },
                &mut || {},
            )
            .unwrap();

        resume(
            &repo,
            &Pipelines::builtin(),
            &crate::cli::ResumeArgs {
                task: "stuck".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        assert_eq!(queued(&repo, "stuck").stage(), "handover");
        assert!(
            headless.list_lanes().unwrap().is_empty(),
            "the stale lane must be freed, or the next pass waits on it forever"
        );
    }

    /// A pane-keeping backend (`resident_while_waiting()` is true) with one
    /// scripted lane, recording what `restart` does to it. `on_list` runs when
    /// lanes are listed, standing in for a report that lands before the
    /// restart is written; `on_stop` runs when a lane is stopped. With
    /// `unlistable` set, listing the lanes fails, as a backend that does not
    /// answer does.
    struct RestartMux {
        lanes: Vec<crate::mux::Lane>,
        calls: std::sync::Mutex<Vec<String>>,
        on_list: Box<dyn Fn() + Send + Sync>,
        on_stop: Box<dyn Fn() + Send + Sync>,
        unlistable: bool,
    }

    impl RestartMux {
        fn with_lane(repo: &Repo, task: &str, status: crate::mux::LaneStatus) -> Self {
            Self {
                lanes: vec![crate::mux::Lane {
                    name: crate::mux::run_key("implement", task),
                    kind: "pi".into(),
                    status,
                    pane_id: "p1".into(),
                    tab_id: "t1".into(),
                    workspace_id: "w1".into(),
                    cwd: repo.root.clone(),
                    launch_pending: None,
                    interactive_ready: None,
                }],
                calls: std::sync::Mutex::new(Vec::new()),
                on_list: Box::new(|| {}),
                on_stop: Box::new(|| {}),
                unlistable: false,
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl crate::mux::Mux for RestartMux {
        fn name(&self) -> &'static str {
            "restart-fake"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn unavailable(&self) -> String {
            String::new()
        }
        fn resident_while_waiting(&self) -> bool {
            true
        }
        fn list_lanes(&self) -> Result<Vec<crate::mux::Lane>> {
            (self.on_list)();
            if self.unlistable {
                bail!("the backend did not answer");
            }
            Ok(self.lanes.clone())
        }
        fn create_workspace(
            &self,
            _cwd: &Path,
            _branch: &str,
            _base: &str,
            _label: &str,
        ) -> Result<crate::mux::Workspace> {
            unimplemented!()
        }
        fn remove_workspace(&self, _workspace_id: &str) -> Result<()> {
            unimplemented!()
        }
        fn close_workspace(&self, _workspace_id: &str) -> Result<()> {
            unimplemented!()
        }
        fn close_tab(&self, _tab_id: &str) -> Result<()> {
            unimplemented!()
        }
        fn create_pane(&self, _cwd: &Path, _label: &str) -> Result<crate::mux::Workspace> {
            unimplemented!()
        }
        fn split_pane(&self, _tab_id: &str, _cwd: &Path) -> Result<String> {
            unimplemented!()
        }
        fn close_pane(&self, pane_id: &str) -> Result<()> {
            self.calls.lock().unwrap().push(format!("close {pane_id}"));
            Ok(())
        }
        fn start_lane(
            &self,
            _spec: &crate::mux::LaneSpec<'_>,
            _tick: &mut dyn FnMut(),
        ) -> Result<()> {
            unimplemented!()
        }
        fn prompt(&self, _name: &str, _text: &str) -> Result<()> {
            unimplemented!()
        }
        fn read(&self, _name: &str, _lines: usize) -> Result<String> {
            unimplemented!()
        }
        fn interrupt_lane(&self, name: &str) -> Result<()> {
            self.calls.lock().unwrap().push(format!("interrupt {name}"));
            Ok(())
        }
        fn stop_lane(&self, name: &str, _pane_id: &str) -> Result<()> {
            self.calls.lock().unwrap().push(format!("stop {name}"));
            (self.on_stop)();
            Ok(())
        }
        fn focus_lane(&self, _name: &str) -> Result<()> {
            unimplemented!()
        }
        fn rename_pane(&self, _pane_id: &str, _label: &str) -> Result<()> {
            unimplemented!()
        }
    }

    fn restart_args(task: &str) -> crate::cli::RestartArgs {
        crate::cli::RestartArgs {
            task: task.into(),
            step: None,
            message: None,
        }
    }

    /// The teardown the dispatcher's escalation skips on a pane-keeping
    /// backend: a working lane is interrupted and then stopped anyway, because
    /// the pane holds the conversation being discarded. The task lands on the
    /// step it was already on, asking for a fresh session.
    #[test]
    fn restarting_stops_a_working_lane_even_on_a_pane_keeping_backend() {
        let (repo, _root_guard) = fixture("restart-working");
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.set_stage("implement", None);
        task.front.attempts = 2;
        task.front.resume = Some("implement".into());
        task.save().unwrap();
        let mux = RestartMux::with_lane(&repo, "stuck", crate::mux::LaneStatus::Working);
        assert!(crate::mux::Mux::resident_while_waiting(&mux));

        restart_with(&repo, &Pipelines::builtin(), &restart_args("stuck"), &mux).unwrap();

        let lane = crate::mux::run_key("implement", "stuck");
        assert_eq!(
            mux.calls(),
            [format!("interrupt {lane}"), format!("stop {lane}")]
        );
        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), "implement");
        assert_eq!(task.front.restart.as_deref(), Some("implement"));
        assert_eq!(task.front.resume, None, "a restart continues nothing");
        assert_eq!(task.front.attempts, 0);
        assert!(
            task.section("## Status Log")
                .unwrap()
                .contains("→ `implement`: restarted by hand")
        );
    }

    /// A settled lane has no turn to interrupt, but is still stopped.
    #[test]
    fn restarting_stops_a_settled_lane_without_interrupting_it() {
        let (repo, _root_guard) = fixture("restart-settled");
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.set_stage("implement", None);
        task.save().unwrap();
        let mux = RestartMux::with_lane(&repo, "stuck", crate::mux::LaneStatus::Done);

        restart_with(&repo, &Pipelines::builtin(), &restart_args("stuck"), &mux).unwrap();

        assert_eq!(
            mux.calls(),
            [format!(
                "stop {}",
                crate::mux::run_key("implement", "stuck")
            )]
        );
    }

    /// A restart ends the lane on the step it starts over and no other. The
    /// lane on a step the task already ran keeps its pane until the task is
    /// done, as it does after a resume.
    #[test]
    fn restarting_keeps_the_lane_of_a_step_already_run() {
        let (repo, _root_guard) = fixture("restart-keeps-finished");
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.save().unwrap();
        let mut mux = RestartMux::with_lane(&repo, "stuck", crate::mux::LaneStatus::Done);
        let mut review = mux.lanes[0].clone();
        review.name = crate::mux::run_key("review", "stuck");
        review.status = crate::mux::LaneStatus::Working;
        mux.lanes.push(review);

        restart_with(&repo, &Pipelines::builtin(), &restart_args("stuck"), &mux).unwrap();

        let lane = crate::mux::run_key("review", "stuck");
        assert_eq!(
            mux.calls(),
            [format!("interrupt {lane}"), format!("stop {lane}")]
        );
    }

    /// A blocked task is restarted on the step that blocked, with its loop
    /// counts reset and the block's marks cleared; `-m` is what the status
    /// log records.
    #[test]
    fn restarting_a_blocked_task_resets_its_loop_counts() {
        let (repo, _root_guard) = fixture("restart-blocked");
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.front.blocked_from = Some("review".into());
        task.set_stage("blocked", None);
        task.save().unwrap();
        assert!(!task.front.rounds.is_empty());
        let mux = RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        };

        let args = crate::cli::RestartArgs {
            task: "stuck".into(),
            step: None,
            message: Some("the conversation looped".into()),
        };
        restart_with(&repo, &Pipelines::builtin(), &args, &mux).unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), "review");
        assert_eq!(task.front.restart.as_deref(), Some("review"));
        assert_eq!(task.front.blocked_from, None);
        assert!(task.front.rounds.is_empty() && task.front.arrivals.is_empty());
        assert!(
            task.section("## Status Log")
                .unwrap()
                .contains("→ `review`: the conversation looped")
        );
    }

    /// A restart is a person stepping in, so it starts the unblocker laps
    /// from zero like a resume. Before `restart_with` cleared them, the entry
    /// survived and the last assertion saw it.
    #[test]
    fn restarting_a_blocked_task_ends_the_unblock_lap_count() {
        let (repo, _root_guard) = fixture("restart-ends-unblock-laps");
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.front.blocked_from = Some("review".into());
        task.set_stage("blocked", None);
        task.front.unblock_laps.insert("review".into(), 2);
        task.save().unwrap();
        let mux = RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        };

        restart_with(&repo, &Pipelines::builtin(), &restart_args("stuck"), &mux).unwrap();

        assert!(queued(&repo, "stuck").front.unblock_laps.is_empty());
    }

    /// A task that is not on a step has nothing to start over, and the refusal
    /// says what to do instead; nothing is written.
    #[test]
    fn restarting_refuses_a_queued_or_finished_task() {
        let (repo, _root_guard) = fixture("restart-refuses");
        add(&repo, "waiting", &[]);
        add(&repo, "finished", &["waiting"]);
        let mut finished = queued(&repo, "finished");
        finished.set_stage("done", None);
        finished.save().unwrap();
        let mux = RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        };

        let err = restart_with(&repo, &Pipelines::builtin(), &restart_args("waiting"), &mux)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("queued") && err.contains("queue pause waiting"),
            "{err}"
        );
        let err = restart_with(
            &repo,
            &Pipelines::builtin(),
            &restart_args("finished"),
            &mux,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("is done, which has finished")
                && err.contains("queue add")
                && !err.contains("--stage"),
            "{err}"
        );
        assert_eq!(queued(&repo, "waiting").front.restart, None);
        assert!(mux.calls().is_empty());
    }

    /// An archived task is refused by `resume`, with or without `--stage`, and
    /// its archive record is left as it was.
    #[test]
    fn resuming_an_archived_task_is_refused_and_leaves_the_archive_alone() {
        let (repo, _root_guard) = fixture("resume-archived");
        add(&repo, "old", &[]);
        let mut task = queued(&repo, "old");
        task.set_stage("done", None);
        task.save().unwrap();
        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        let archived = repo.archive_dir().join("old.md");
        std::fs::rename(&task.path, &archived).unwrap();
        let before = std::fs::read_to_string(&archived).unwrap();

        for stage in [None, Some("implement".to_string())] {
            let args = crate::cli::ResumeArgs {
                task: "old".into(),
                stage,
                message: None,
                skip_hook: false,
            };
            let err = resume(&repo, &Pipelines::builtin(), &args, None).unwrap_err();
            let said = format!("{err:#}");
            assert!(said.contains("nothing to resume"), "{said}");
            assert_eq!(std::fs::read_to_string(&archived).unwrap(), before);
        }
    }

    /// A `blocked` task whose unblocker is mid-turn is refused by `resume`,
    /// naming `queue pause`, and its file is unchanged.
    #[test]
    fn resuming_a_blocked_task_with_a_live_unblocker_is_refused() {
        let (repo, _root_guard) = fixture("resume-blocked-live");
        crate::mux::force_headless_for_test();
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.front.blocked_from = Some("implement".into());
        task.set_stage_unbanked(crate::pipeline::BLOCKED, "test setup");
        task.save().unwrap();
        let before = std::fs::read_to_string(&task.path).unwrap();
        let (mux, name) = crate::status::testutil::live_headless_lane_at(
            &repo,
            "stuck",
            crate::pipeline::BLOCKED,
            "unblocker",
        );
        let args = crate::cli::ResumeArgs {
            task: "stuck".into(),
            stage: None,
            message: None,
            skip_hook: false,
        };

        let err = resume(&repo, &Pipelines::builtin(), &args, None).unwrap_err();
        let _ = mux.interrupt_lane(&name);

        let said = format!("{err:#}");
        assert!(said.contains("queue pause stuck"), "{said}");
        assert_eq!(std::fs::read_to_string(&task.path).unwrap(), before);
    }

    /// The dispatcher claims a `blocked` task before its unblocker's lane is
    /// listed. A resume in that gap is refused too, or the dispatcher would
    /// boot the unblocker on a task that is no longer blocked.
    #[test]
    fn resuming_a_blocked_task_the_dispatcher_has_claimed_is_refused() {
        let (repo, _root_guard) = fixture("resume-blocked-claimed");
        crate::mux::force_headless_for_test();
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.front.blocked_from = Some("implement".into());
        task.set_stage_unbanked(crate::pipeline::BLOCKED, "test setup");
        task.save().unwrap();
        let before = std::fs::read_to_string(&task.path).unwrap();
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        let mut claims = crate::claim::Claims::new(&repo);
        claims.claim("stuck", crate::pipeline::BLOCKED);
        let args = crate::cli::ResumeArgs {
            task: "stuck".into(),
            stage: None,
            message: None,
            skip_hook: false,
        };

        let err = resume(&repo, &Pipelines::builtin(), &args, None).unwrap_err();

        let said = format!("{err:#}");
        assert!(said.contains("queue pause stuck"), "{said}");
        assert_eq!(std::fs::read_to_string(&task.path).unwrap(), before);
    }

    /// A report that lands before the restart is written is the newer fact. The
    /// restart refuses rather than overwrite it, touches no lane, and does not
    /// claim success.
    #[test]
    fn restarting_refuses_when_a_report_lands_first() {
        let (repo, _root_guard) = fixture("restart-dropped");
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.set_stage("implement", None);
        task.save().unwrap();
        let path = task.path.clone();
        let mut mux = RestartMux::with_lane(&repo, "stuck", crate::mux::LaneStatus::Working);
        mux.on_list = Box::new(move || {
            let mut reported = Task::load(&path).unwrap();
            reported.set_stage("review", Some("reported"));
            reported.save().unwrap();
        });

        let err = restart_with(&repo, &Pipelines::builtin(), &restart_args("stuck"), &mux)
            .unwrap_err()
            .to_string();

        assert!(err.contains("a report landed first"), "{err}");
        assert!(
            mux.calls().is_empty(),
            "no lane is touched: {:?}",
            mux.calls()
        );
        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), "review", "the report stands");
        assert_eq!(task.front.restart, None);
    }

    /// The restart is on disk before any lane is touched, so a dispatcher pass
    /// that finds the lane gone reads `restart:` instead of relaunching the
    /// abandoned conversation.
    #[test]
    fn restarting_writes_the_task_before_it_stops_a_lane() {
        let (repo, _root_guard) = fixture("restart-order");
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.set_stage("implement", None);
        task.save().unwrap();
        let path = task.path.clone();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let record = seen.clone();
        let mut mux = RestartMux::with_lane(&repo, "stuck", crate::mux::LaneStatus::Working);
        mux.on_stop = Box::new(move || {
            *record.lock().unwrap() = Some(Task::load(&path).unwrap().front.restart);
        });

        restart_with(&repo, &Pipelines::builtin(), &restart_args("stuck"), &mux).unwrap();

        assert_eq!(
            *seen.lock().unwrap(),
            Some(Some("implement".to_string())),
            "`restart:` was already written when the lane was stopped"
        );
    }

    /// A park and a gate pause each land back on the step they hold, with the
    /// marks that described the stop cleared and `restart:` set.
    #[test]
    fn restarting_a_paused_task_lands_on_the_step_it_holds() {
        let (repo, _root_guard) = fixture("restart-paused");
        add(&repo, "parked", &[]);
        add(&repo, "gated", &["parked"]);
        let mux = RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        };

        let mut parked = queued(&repo, "parked");
        parked.set_stage("review", None);
        parked.front.parked_from = Some("review".into());
        parked.front.escalated = true;
        parked.set_stage_unbanked(crate::pipeline::PAUSED, "paused from the board");
        parked.save().unwrap();
        let mut gated = queued(&repo, "gated");
        gated.set_stage("implement", None);
        gated.front.paused_at = Some("implement".into());
        gated.set_stage_unbanked(crate::pipeline::PAUSED, "gate");
        gated.save().unwrap();

        for (id, step) in [("parked", "review"), ("gated", "implement")] {
            restart_with(&repo, &Pipelines::builtin(), &restart_args(id), &mux).unwrap();
            let task = queued(&repo, id);
            assert_eq!(task.stage(), step, "{id}");
            assert_eq!(task.front.restart.as_deref(), Some(step), "{id}");
            assert_eq!(task.front.parked_from, None, "{id}");
            assert_eq!(task.front.paused_at, None, "{id}");
            assert!(!task.front.escalated, "{id}");
        }
    }

    fn idle_restart_mux() -> RestartMux {
        RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        }
    }

    /// A task parked from its unblocker restarts the unblocker, and keeps the
    /// step the block came from, and its `## Blocker` entries stay unmarked,
    /// since the block is still standing. Cleared, the unblocker's pass would
    /// resolve to the pipeline's entry, `implement`, and carry the task on to
    /// `review`, which had already run, instead of `look`.
    #[test]
    fn restarting_a_parked_unblocker_keeps_where_the_task_stopped() {
        let (repo, _root_guard) = fixture("restart-parked-unblocker");
        let git = |args: &[&str]| crate::repo::run(&repo.root, "git", args).unwrap();
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "root"]);
        add(&repo, "stuck", &[]);
        let pipelines = gated_middle_staffed_pipelines();
        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.front.blocked_from = Some("review".into());
        task.front.parked_from = Some(crate::pipeline::BLOCKED.into());
        task.front.escalated = true;
        task.set_stage_unbanked(crate::pipeline::PAUSED, "paused");
        task.append_to_section("## Blocker", "- `review` failed: the build is red\n");
        task.save().unwrap();

        restart_with(
            &repo,
            &pipelines,
            &restart_args("stuck"),
            &idle_restart_mux(),
        )
        .unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), crate::pipeline::BLOCKED);
        assert!(
            !task.section("## Blocker").unwrap().contains("Cleared"),
            "the unblocker's fresh session must still read the block as standing"
        );
        assert_eq!(task.front.blocked_from.as_deref(), Some("review"));
        assert_eq!(task.front.parked_from, None);
        report_outcome(&repo, &pipelines, "stuck", Outcome::Pass);
        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), "look");
    }

    /// A pass held by `gate_at: blocked` restarts the unblocker too, and the
    /// resume that follows still lands on the stopped step's road.
    #[test]
    fn restarting_a_held_unblocker_pass_keeps_where_the_task_stopped() {
        let (repo, _root_guard) = fixture("restart-held-unblocker");
        add(&repo, "stuck", &[]);
        let pipelines = gated_middle_staffed_pipelines();
        let mut task = queued(&repo, "stuck");
        task.set_stage("review", None);
        task.front.blocked_from = Some("review".into());
        task.front.gate_at = Some(crate::pipeline::BLOCKED.into());
        task.front.paused_at = Some(crate::pipeline::BLOCKED.into());
        task.set_stage_unbanked(crate::pipeline::PAUSED, "gate");
        task.save().unwrap();

        restart_with(
            &repo,
            &pipelines,
            &restart_args("stuck"),
            &idle_restart_mux(),
        )
        .unwrap();

        let task = queued(&repo, "stuck");
        assert_eq!(task.stage(), crate::pipeline::BLOCKED);
        assert_eq!(task.front.paused_at, None);
        assert_eq!(task.front.blocked_from.as_deref(), Some("review"));
        assert_eq!(
            resume_target(&task, pipelines.for_task(&task).unwrap()),
            "review",
            "not the entry or `queued`, which would run `implement` again"
        );
    }

    /// The way out the live-unblocker refusal advises: a task paused off
    /// `blocked` and resumed with `--stage` lands on that step, with no second
    /// unblocker. A bare resume of the same park goes back onto `blocked`,
    /// which is why the refusal names `--stage`.
    #[test]
    fn a_stage_resume_of_a_paused_unblocker_leaves_blocked() {
        let (repo, _root_guard) = fixture("resume-stage-off-park");
        add(&repo, "stuck", &[]);
        let pipelines = Pipelines::builtin();
        let mut task = queued(&repo, "stuck");
        task.front.blocked_from = Some("implement".into());
        task.front.parked_from = Some(crate::pipeline::BLOCKED.into());
        task.set_stage_unbanked(crate::pipeline::PAUSED, "paused");
        task.save().unwrap();
        assert_eq!(
            resume_road(&task, &pipelines).unwrap().destination(),
            crate::pipeline::BLOCKED
        );

        resume(
            &repo,
            &pipelines,
            &resume_args("stuck", Some("implement")),
            None,
        )
        .unwrap();

        assert_eq!(queued(&repo, "stuck").stage(), "implement");
    }

    /// `--step` restarts the step the task is on and nothing else. Naming
    /// another step is refused with the step the task is on, and the task
    /// file is untouched. Before `--step` existed the flag was not accepted.
    #[test]
    fn restarting_with_a_step_refuses_a_task_that_moved_on() {
        let (repo, _root_guard) = fixture("restart-step-guard");
        add(&repo, "r1", &[]);
        let mut task = queued(&repo, "r1");
        task.set_stage("review", None);
        task.save().unwrap();
        let before = std::fs::read_to_string(&task.path).unwrap();
        let pipelines = Pipelines::builtin();
        let mut args = restart_args("r1");
        args.step = Some("implement".into());

        let err = restart_with(&repo, &pipelines, &args, &idle_restart_mux()).unwrap_err();

        let said = format!("{err:#}");
        assert!(
            said.contains("r1 is on `review` now, not `implement`"),
            "{said}"
        );
        assert!(said.contains("nothing was restarted"), "{said}");
        assert!(said.contains("restart r1 --step review"), "{said}");
        assert_eq!(std::fs::read_to_string(&task.path).unwrap(), before);

        args.step = Some("review".into());
        restart_with(&repo, &pipelines, &args, &idle_restart_mux()).unwrap();
        assert_eq!(queued(&repo, "r1").front.restart.as_deref(), Some("review"));
    }

    /// A hook-held task has no step to start over. It is refused, and nothing
    /// is written.
    #[test]
    fn restarting_refuses_a_hook_held_task() {
        let (repo, _root_guard) = fixture("restart-no-conversation");
        add(&repo, "hooked", &[]);
        let mux = RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        };
        let mut hooked = queued(&repo, "hooked");
        hooked.set_stage("implement", None);
        hooked.front.hook_paused = Some("done".into());
        hooked.set_stage_unbanked(crate::pipeline::HOOK_FAILED, "held by a hook");
        hooked.save().unwrap();

        let err = restart_with(&repo, &Pipelines::builtin(), &restart_args("hooked"), &mux)
            .unwrap_err()
            .to_string();
        assert!(err.contains("held by a hook"), "{err}");
        assert_eq!(
            queued(&repo, "hooked").stage(),
            crate::pipeline::HOOK_FAILED
        );
        assert_eq!(queued(&repo, "hooked").front.restart, None);
        assert!(mux.calls().is_empty());
    }

    /// A command step is restartable whether the task runs it, is paused on
    /// it or is blocked off it, and a restart names no conversation for it.
    #[test]
    fn restarting_accepts_a_command_step_task_in_any_holding_state() {
        let (repo, _root_guard) = fixture("restart-command-states");
        let pipelines = Pipelines::builtin();
        add(&repo, "running", &[]);
        let mut running = queued(&repo, "running");
        running.set_stage_unbanked("handover", "test setup");
        let pipeline = pipelines.for_task(&running).unwrap();
        assert_eq!(restart_step(&running, pipeline).unwrap(), "handover");

        let mut paused = running;
        paused.front.parked_from = Some("handover".into());
        paused.set_stage_unbanked(crate::pipeline::PAUSED, "paused");
        assert_eq!(restart_step(&paused, pipeline).unwrap(), "handover");

        let mut blocked = queued(&repo, "running");
        blocked.set_stage_unbanked("handover", "test setup");
        blocked.front.blocked_from = Some("handover".into());
        blocked.set_stage_unbanked(crate::pipeline::BLOCKED, "blocked");
        assert_eq!(restart_step(&blocked, pipeline).unwrap(), "handover");
    }

    /// A task held at cleanup whose unblocker is live is refused a plain
    /// resume with advice that ends on `done`: the held step already passed,
    /// so naming it would run it a second time, and a resume without `--stage`
    /// does not put the task back on `blocked`.
    #[test]
    fn a_cleanup_held_task_with_a_live_unblocker_is_told_to_resume_at_done() {
        let (repo, _root_guard) = fixture("resume-advice-cleanup-hold");
        crate::mux::force_headless_for_test();
        add(&repo, "held", &[]);
        let mut task = queued(&repo, "held");
        task.front.blocked_from = Some("implement".into());
        task.front.cleanup_hold = true;
        task.set_stage_unbanked(crate::pipeline::BLOCKED, "test setup");
        task.save().unwrap();
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        let mut claims = crate::claim::Claims::new(&repo);
        claims.claim("held", crate::pipeline::BLOCKED);

        let err = resume(
            &repo,
            &Pipelines::builtin(),
            &resume_args("held", None),
            None,
        )
        .unwrap_err();

        let message = format!("{err:#}");
        assert!(
            message.contains("`spoolway resume held --stage done`"),
            "{message}"
        );
        assert!(
            message.contains("`spoolway queue pause held`")
                && message.contains("then `spoolway resume held`"),
            "the road that keeps the held work is named: {message}"
        );
        assert!(
            !message.contains("back on `blocked`"),
            "a resume of a cleanup hold goes to `done`, not back to `blocked`: {message}"
        );
    }

    /// A task blocked at a step keeps the advice that names that step.
    #[test]
    fn a_blocked_task_with_a_live_unblocker_is_told_to_resume_at_its_step() {
        let (repo, _root_guard) = fixture("resume-advice-blocked");
        crate::mux::force_headless_for_test();
        add(&repo, "stuck", &[]);
        let mut task = queued(&repo, "stuck");
        task.front.blocked_from = Some("implement".into());
        task.set_stage_unbanked(crate::pipeline::BLOCKED, "test setup");
        task.save().unwrap();
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        let mut claims = crate::claim::Claims::new(&repo);
        claims.claim("stuck", crate::pipeline::BLOCKED);

        let err = resume(
            &repo,
            &Pipelines::builtin(),
            &resume_args("stuck", None),
            None,
        )
        .unwrap_err();

        let message = format!("{err:#}");
        assert!(
            message.contains("`spoolway resume stuck --stage implement`"),
            "{message}"
        );
        assert!(message.contains("back on `blocked`"), "{message}");
    }

    /// A restart of a task held at cleanup never starts a pipeline step over:
    /// the held step already passed, so it goes to `done` or is refused with
    /// the resume that does.
    #[test]
    fn restarting_a_cleanup_held_task_does_not_rerun_a_step() {
        let (repo, _root_guard) = fixture("restart-cleanup-hold");
        let pipelines = Pipelines::builtin();
        add(&repo, "held", &[]);
        let mut task = queued(&repo, "held");
        task.set_stage_unbanked("implement", "test setup");
        task.front.blocked_from = Some("implement".into());
        task.front.cleanup_hold = true;
        task.set_stage_unbanked(crate::pipeline::BLOCKED, "blocked");
        let pipeline = pipelines.for_task(&task).unwrap();

        match restart_step(&task, pipeline) {
            Ok(step) => assert_eq!(step, crate::pipeline::DONE),
            Err(err) => assert!(err.to_string().contains("spoolway resume held"), "{err:#}"),
        }
    }

    /// A blocked task whose stopped step the pipeline dropped is refused,
    /// because `resume_target` would answer with the entry and the restart
    /// would run every passed step again. The refusal names the resume that
    /// takes a step.
    #[test]
    fn restarting_a_block_whose_step_is_gone_refuses_instead_of_taking_the_entry() {
        let (repo, _root_guard) = fixture("restart-stranded-block");
        let pipelines = Pipelines::builtin();
        add(&repo, "lost", &[]);
        let mut task = queued(&repo, "lost");
        task.set_stage_unbanked("implement", "test setup");
        task.front.blocked_from = Some("renamed-away".into());
        task.set_stage_unbanked(crate::pipeline::BLOCKED, "blocked");
        let pipeline = pipelines.for_task(&task).unwrap();

        let err = restart_step(&task, pipeline).unwrap_err().to_string();
        assert!(err.contains("stopped at `renamed-away`"), "{err}");
        assert!(
            err.ends_with("exists:\n  spoolway resume lost --stage <step>"),
            "{err}"
        );
    }

    /// The task the dispatcher parked for a lost step is refused the same
    /// way, rather than with "is on `renamed-away`", which a paused task is
    /// not.
    #[test]
    fn restarting_a_parked_task_whose_step_is_gone_gives_the_same_refusal() {
        let (repo, _root_guard) = fixture("restart-stranded-park");
        let pipelines = Pipelines::builtin();
        add(&repo, "lost", &[]);
        let mut task = queued(&repo, "lost");
        task.set_stage_unbanked("implement", "test setup");
        task.front.paused_at = Some("renamed-away".into());
        task.set_stage_unbanked(crate::pipeline::PAUSED, "parked");
        let pipeline = pipelines.for_task(&task).unwrap();

        let err = restart_step(&task, pipeline).unwrap_err().to_string();
        assert!(err.contains("stopped at `renamed-away`"), "{err}");
        assert!(
            err.contains("so a restart has no step to start over"),
            "{err}"
        );
        assert!(
            err.ends_with("exists:\n  spoolway resume lost --stage <step>"),
            "{err}"
        );
    }

    /// A `--block` from `blocked` on a task with no `blocked_from` and a last
    /// report on a dropped step parks on that step, not on the entry, so the
    /// resume asks for a `--stage` instead of running passed steps again.
    #[test]
    fn a_block_from_blocked_on_a_lost_step_parks_on_that_step() {
        let (repo, _root_guard) = fixture("block-stranded-block");
        let pipelines = Pipelines::builtin();
        add(&repo, "lost", &[]);
        let mut task = queued(&repo, "lost");
        task.set_stage_unbanked("implement", "test setup");
        task.front.last_report = Some(crate::task::LastReport {
            step: "renamed-away".into(),
            outcome: "block".into(),
            at: 1,
            ..crate::task::LastReport::neutral()
        });
        task.set_stage_unbanked(crate::pipeline::BLOCKED, "blocked");
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &crate::cli::ReportArgs {
                task: Some("lost".into()),
                stage: None,
                pass: false,
                fail: false,
                block: true,
                pause: false,
                message: None,
                handoff: vec![],
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "lost");
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("renamed-away"));
    }

    /// An unblocker lane that started before the pipeline lost the stopped
    /// step cannot pass the task on to the entry: it is refused, and the task
    /// stays on `blocked`.
    #[test]
    fn an_unblockers_pass_for_a_step_that_is_gone_is_refused() {
        let (repo, _root_guard) = fixture("pass-stranded-block");
        let pipelines = Pipelines::builtin();
        add(&repo, "lost", &[]);
        let mut task = queued(&repo, "lost");
        task.set_stage_unbanked("implement", "test setup");
        task.front.blocked_from = Some("renamed-away".into());
        task.set_stage_unbanked(crate::pipeline::BLOCKED, "blocked");
        task.save().unwrap();

        let err = report(
            &repo,
            &pipelines,
            &crate::cli::ReportArgs {
                task: Some("lost".into()),
                stage: None,
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: None,
                handoff: vec![],
            },
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("`renamed-away`"), "{err}");
        assert!(err.contains("--stage <step>"), "{err}");
        assert_eq!(queued(&repo, "lost").stage(), crate::pipeline::BLOCKED);
    }

    /// Restarting a task whose command is running stops its whole process
    /// group, leaves the step with no pid or exit code, and writes no
    /// `restart:`.
    #[test]
    fn restarting_a_running_command_step_stops_it() {
        let (repo, _root_guard) = fixture("restart-command-running");
        add(&repo, "solo", &[]);
        let mut task = queued(&repo, "solo");
        task.set_stage_unbanked("handover", "test setup");
        task.save().unwrap();
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "solo");
        let pid = runs
            .start(
                &key,
                "sleep 20",
                &repo.checkout,
                &std::collections::BTreeMap::new(),
            )
            .unwrap();
        assert_eq!(runs.state(&key), crate::command_step::RunState::Running);
        let mux = RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        };

        restart_with(&repo, &Pipelines::builtin(), &restart_args("solo"), &mux).unwrap();

        let task = queued(&repo, "solo");
        assert_eq!(task.stage(), "handover");
        assert_eq!(task.front.restart, None, "a command holds no conversation");
        assert_eq!(runs.state(&key), crate::command_step::RunState::Fresh);
        assert!(
            !crate::headless::alive(pid),
            "the process must be gone, not just forgotten"
        );
    }

    /// A report that lands before the restart is written leaves the running
    /// command running, with its pane still recorded.
    #[test]
    fn a_refused_command_restart_leaves_the_run_alone() {
        let (repo, _root_guard) = fixture("restart-command-refused");
        add(&repo, "solo", &[]);
        let mut task = queued(&repo, "solo");
        task.set_stage_unbanked("handover", "test setup");
        task.save().unwrap();
        let path = task.path.clone();
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "solo");
        let pid = runs
            .start(
                &key,
                "sleep 20",
                &repo.checkout,
                &std::collections::BTreeMap::new(),
            )
            .unwrap();
        runs.record_pane(&key, "pane-7").unwrap();
        let mut mux = RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        };
        mux.on_list = Box::new(move || {
            let mut reported = Task::load(&path).unwrap();
            reported.set_stage("review", Some("reported"));
            reported.save().unwrap();
        });

        let err = restart_with(&repo, &Pipelines::builtin(), &restart_args("solo"), &mux)
            .unwrap_err()
            .to_string();

        assert!(err.contains("a report landed first"), "{err}");
        assert_eq!(runs.state(&key), crate::command_step::RunState::Running);
        assert!(crate::headless::alive(pid), "the command is still running");
        assert_eq!(runs.pane(&key).as_deref(), Some("pane-7"));
        assert!(mux.calls().is_empty(), "{:?}", mux.calls());
        runs.stop(&key);
    }

    /// The pane a paned command ran in is closed by a restart, so it does not
    /// sit beside the new run's pane. Its record is left for the dispatcher's
    /// next start of the step to forget, so a new run's pane recorded in the
    /// meantime is never removed from under it.
    #[test]
    fn restarting_a_command_step_closes_its_pane() {
        let (repo, _root_guard) = fixture("restart-command-pane");
        add(&repo, "solo", &[]);
        let mut task = queued(&repo, "solo");
        task.set_stage_unbanked("handover", "test setup");
        task.save().unwrap();
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "solo");
        runs.record_pane(&key, "pane-7").unwrap();
        let mux = RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        };

        restart_with(&repo, &Pipelines::builtin(), &restart_args("solo"), &mux).unwrap();

        assert_eq!(mux.calls(), vec!["close pane-7".to_string()]);
        assert_eq!(runs.pane(&key).as_deref(), Some("pane-7"));
    }

    /// Wait for the file a run line touches right after installing its `TERM`
    /// trap. `Runs::start` returns once the wrapper has written its pid file,
    /// which is before the child shell has run the trap line, so a stop sent
    /// at once could land before any trap exists.
    fn wait_for_trap(ready: &std::path::Path) {
        let started = std::time::Instant::now();
        while !ready.exists() && started.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(ready.exists(), "the run never installed its TERM trap");
    }

    /// The command is stopped while the task still stands on its step and the
    /// run still reads as running: a dispatcher pass in that wait must neither
    /// start a second run (a pid file gone reads as a step with nothing
    /// running) nor see the task on `paused`, which the issue tracker would
    /// be told about. The command here catches `TERM` and records what the
    /// task file and the run's pid file look like at that moment.
    #[test]
    fn restarting_a_running_command_stops_it_in_place() {
        let (repo, _root_guard) = fixture("restart-command-in-place");
        add(&repo, "solo", &[]);
        let mut task = queued(&repo, "solo");
        task.set_stage_unbanked("handover", "test setup");
        task.save().unwrap();
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "solo");
        let pid_file = repo.commands_dir().join(format!("{key}.pid"));
        let quoted = |path: &std::path::Path| crate::platform::quote(&path.display().to_string());
        let stage_out = repo.checkout.join("stage-at-stop");
        let pid_out = repo.checkout.join("pid-file-at-stop");
        let mark_out = repo.checkout.join("mark-at-stop");
        let ready = repo.checkout.join("trap-installed");
        let run = format!(
            "trap \"grep -m1 '^stage:' {task} > {stage_out}; \
             [ -e {pid} ] && echo present > {pid_out}; \
             grep -qx started {pid} && echo marked > {mark_out}; exit 0\" TERM; \
             touch {ready}; sleep 20 & wait",
            task = quoted(&task.path),
            stage_out = quoted(&stage_out),
            pid = quoted(&pid_file),
            pid_out = quoted(&pid_out),
            mark_out = quoted(&mark_out),
            ready = quoted(&ready),
        );
        runs.start(
            &key,
            &run,
            &repo.checkout,
            &std::collections::BTreeMap::new(),
        )
        .unwrap();
        wait_for_trap(&ready);
        let mux = RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        };

        restart_with(&repo, &Pipelines::builtin(), &restart_args("solo"), &mux).unwrap();

        let at_stop = std::fs::read_to_string(&stage_out).unwrap();
        assert_eq!(at_stop.trim(), "stage: handover", "{at_stop}");
        assert!(
            pid_out.exists(),
            "the run read as gone while it was stopped"
        );
        assert!(
            !mark_out.exists(),
            "a command that catches TERM and exits 0 must not leave a code behind"
        );
        let task = queued(&repo, "solo");
        assert_eq!(task.stage(), "handover");
        assert_eq!(runs.state(&key), crate::command_step::RunState::Fresh);
    }

    /// A report that lands after the command was stopped but before the
    /// restart is written refuses the restart and says the command was
    /// stopped. The pane is left open and recorded, and the run reads as
    /// interrupted, as any killed run does, so the dispatcher starts it
    /// again if the task is still on the step. The command here catches
    /// `TERM` and changes the task file, which is that report.
    #[test]
    fn a_restart_refused_after_the_stop_says_the_command_was_stopped() {
        let (repo, _root_guard) = fixture("restart-command-refused-late");
        add(&repo, "solo", &[]);
        let mut task = queued(&repo, "solo");
        task.set_stage_unbanked("handover", "test setup");
        task.save().unwrap();
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "solo");
        let ready = repo.checkout.join("trap-installed");
        let run = format!(
            "trap \"printf -- '- reported while stopping\\n' >> {task}; exit 0\" TERM; \
             touch {ready}; sleep 20 & wait",
            task = crate::platform::quote(&task.path.display().to_string()),
            ready = crate::platform::quote(&ready.display().to_string()),
        );
        let pid = runs
            .start(
                &key,
                &run,
                &repo.checkout,
                &std::collections::BTreeMap::new(),
            )
            .unwrap();
        wait_for_trap(&ready);
        runs.record_pane(&key, "pane-7").unwrap();
        let mux = RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        };

        let err = restart_with(&repo, &Pipelines::builtin(), &restart_args("solo"), &mux)
            .unwrap_err()
            .to_string();

        assert!(err.contains("was stopped, but the task changed"), "{err}");
        assert!(!crate::headless::alive(pid), "the command was stopped");
        assert_eq!(runs.state(&key), crate::command_step::RunState::Interrupted);
        assert_eq!(runs.pane(&key).as_deref(), Some("pane-7"));
        assert!(mux.calls().is_empty(), "{:?}", mux.calls());
    }

    /// A lane's own environment never restarts a step.
    #[test]
    fn a_lane_cannot_restart_a_step() {
        let (repo, _root_guard) = fixture("restart-from-lane");
        let err = restart(
            &repo,
            &Pipelines::builtin(),
            &restart_args("stuck"),
            Some("implement"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("lane's own environment"), "{err}");
    }

    /// A pipeline `work → mid → after → done`, with `mid` a command step (the
    /// only kind `first:` and `last:` allow) given the `extra` keys that can
    /// hide it, `after` limited to `loop: 1`, and a staffed `blocked`.
    fn walk_past_pipeline(extra: &str) -> Pipeline {
        let yaml = format!(
            "steps:\n  \
             - id: work\n    agent: pi\n    on_pass: mid\n  \
             - id: mid\n    run: 'true'\n    {extra}\n    on_pass: after\n  \
             - id: after\n    agent: pi\n    loop: 1\n    on_pass: done\n  \
             - id: blocked\n    agent: pi\n    session: true\n"
        );
        Pipeline::parse("default", &yaml).unwrap()
    }

    /// Route a `--pass` from `work` for a task the `hide` closure sets up, and
    /// return the task with what `route` decided.
    fn pass_from_work(
        name: &str,
        pipeline: &Pipeline,
        dependents: usize,
        hide: impl FnOnce(&mut Task),
    ) -> (Task, Routed) {
        let (repo, _root_guard) = fixture(name);
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.set_stage("work", None);
        hide(&mut task);
        let routed = route(&mut task, pipeline, "work", Outcome::Pass, None, dependents).unwrap();
        (task, routed)
    }

    /// Each of the three rules that hide a step sends a pass past it, onto the
    /// step the task runs, and says which rule did it.
    #[test]
    fn a_pass_lands_past_a_step_the_task_walks_past() {
        let (_, skipped) = pass_from_work("route-skip", &walk_past_pipeline(""), 0, |t| {
            t.front.skip = vec!["mid".into()]
        });
        assert_eq!(skipped.destination, "after");
        assert_eq!(
            skipped.walked_past.as_deref(),
            Some("walked past `mid` (skip)")
        );

        let (_, not_root) =
            pass_from_work("route-first", &walk_past_pipeline("first: true"), 0, |t| {
                t.front.depends_on = vec!["parent".into()]
            });
        assert_eq!(not_root.destination, "after");
        assert_eq!(
            not_root.walked_past.as_deref(),
            Some("walked past `mid` (not first in its chain)")
        );

        let (_, not_last) =
            pass_from_work("route-last", &walk_past_pipeline("last: true"), 1, |_| {});
        assert_eq!(not_last.destination, "after");
        assert_eq!(
            not_last.walked_past.as_deref(),
            Some("walked past `mid` (not last in its chain)")
        );
    }

    /// A step that runs for the task is not walked past, and says nothing.
    #[test]
    fn a_pass_onto_a_step_the_task_runs_names_nothing() {
        let (_, routed) =
            pass_from_work("route-runs", &walk_past_pipeline("last: true"), 0, |_| {});
        assert_eq!(routed.destination, "mid");
        assert_eq!(routed.walked_past, None);
    }

    /// The arrival line the report writes keeps the lane's own message and
    /// names the hidden step after it, and the task file never names the
    /// hidden step as a stage.
    #[test]
    fn the_report_writes_the_landing_step_and_names_the_hidden_one_after_the_message() {
        let (repo, _root_guard) = fixture("report-walk-past");
        let mut pipelines = Pipelines::builtin();
        pipelines
            .pipelines
            .insert("default".into(), walk_past_pipeline(""));
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.front.skip = vec!["mid".into()];
        task.set_stage("work", None);
        task.save().unwrap();

        report(
            &repo,
            &pipelines,
            &ReportArgs {
                task: Some("demo".into()),
                stage: None,
                pass: true,
                fail: false,
                block: false,
                pause: false,
                message: Some("all green".into()),
                handoff: Vec::new(),
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "demo");
        assert_eq!(task.stage(), "after");
        assert_eq!(task.rounds_at("mid"), 0, "{:?}", task.front.arrivals);
        assert_eq!(task.rounds_at("after"), 1, "{:?}", task.front.arrivals);
        assert!(
            task.body
                .contains("→ `after`: all green — walked past `mid` (skip)"),
            "{}",
            task.body
        );
        assert!(!task.body.contains("→ `mid`"), "{}", task.body);
    }

    /// The step landed on has used its `loop:`, and a pass goes onto it all
    /// the same: a pass never parks a task on a limit. The walked-past step is
    /// named as well.
    #[test]
    fn a_pass_lands_on_a_step_with_its_loop_spent() {
        let (task, routed) = pass_from_work("route-spent", &walk_past_pipeline(""), 0, |t| {
            t.front.skip = vec!["mid".into()];
            t.front.arrivals.insert("after".into(), 1);
        });
        assert_eq!(routed.destination, "after");
        assert_eq!(
            routed.walked_past.as_deref(),
            Some("walked past `mid` (skip)")
        );
        assert_eq!(task.front.blocked_from, None);
    }

    /// A fail a limit turns aside leaves the failed step and the limit it
    /// reached on the task, for the unblocker's brief; a failed start, where
    /// no round failed, leaves nothing; and the record ends with the stop.
    /// It would fail before this change, which kept no such record.
    #[test]
    fn a_fail_turned_aside_records_the_step_and_its_limit_until_it_moves_on() {
        let pipeline = walk_past_pipeline("");
        let (repo, _root_guard) = fixture("route-loop-spent-record");
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.set_stage("work", None);
        task.front.arrivals.insert("after".into(), 1);
        let mut spent = Vec::new();

        apply_loop_budget(
            &pipeline,
            &mut task,
            "work",
            "after".into(),
            Move::Start,
            &mut spent,
        );
        assert_eq!(task.front.loop_spent, None, "no round failed");

        apply_loop_budget(
            &pipeline,
            &mut task,
            "work",
            "after".into(),
            Move::Fail { walked: &[] },
            &mut spent,
        );
        assert_eq!(
            task.front.loop_spent,
            Some(crate::task::LoopSpent {
                failed: "work".into(),
                step: "after".into(),
                limit: 1,
            })
        );

        task.set_stage(crate::pipeline::BLOCKED, None);
        assert!(task.front.loop_spent.is_some(), "the stop it describes");
        task.set_stage(crate::pipeline::PAUSED, None);
        assert!(task.front.loop_spent.is_some(), "a pause is the same stop");
        task.set_stage("work", None);
        assert_eq!(task.front.loop_spent, None, "spent when the task leaves");
    }

    /// A fail onto a step that has used its `loop:` budget goes to its loop
    /// exit, and says so as a `route.loop-spent` problem naming the task, the
    /// spent step and where the task went. A move with budget left adds none.
    #[test]
    fn a_spent_loop_budget_adds_a_route_loop_spent_problem() {
        let pipeline = walk_past_pipeline("");
        let (repo, _root_guard) = fixture("route-loop-spent-problem");
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.set_stage("work", None);
        task.front.arrivals.insert("after".into(), 1);
        let mut spent = Vec::new();

        let exit = apply_loop_budget(
            &pipeline,
            &mut task,
            "work",
            "after".into(),
            Move::Fail { walked: &[] },
            &mut spent,
        );

        assert_eq!(exit, crate::pipeline::BLOCKED);
        assert_eq!(spent.len(), 1, "{spent:?}");
        let line = spent[0].to_string();
        assert_eq!(spent[0].kind(), crate::problem_log::Kind::RouteLoopSpent);
        let fields: Vec<_> = spent[0]
            .fields()
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        assert_eq!(fields, ["task=demo", "step=after", "to=blocked"], "{line}");
        assert!(spent[0].contains("`work` failed, and `after` has had its `loop: 1` rounds"));

        let mut fresh = task.clone();
        fresh.front.arrivals.clear();
        let mut none = Vec::new();
        let kept = apply_loop_budget(
            &pipeline,
            &mut fresh,
            "work",
            "after".into(),
            Move::Fail { walked: &[] },
            &mut none,
        );
        assert_eq!(kept, "after");
        assert!(none.is_empty(), "{none:?}");
    }

    /// An unblocker's pass is carried one step past where the task stopped,
    /// and that step is walked past too when it is hidden.
    #[test]
    fn a_cleared_block_lands_past_a_hidden_step() {
        let (repo, _root_guard) = fixture("route-cleared-block");
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.set_stage("work", None);
        task.front.skip = vec!["mid".into()];
        task.front.blocked_from = Some("work".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        let routed = route(
            &mut task,
            &walk_past_pipeline(""),
            crate::pipeline::BLOCKED,
            Outcome::Pass,
            None,
            0,
        )
        .unwrap();
        assert_eq!(routed.destination, "after");
        assert_eq!(
            routed.walked_past.as_deref(),
            Some("walked past `mid` (skip)")
        );
    }

    /// Several hidden steps in a row are all named, in the order passed.
    #[test]
    fn every_hidden_step_in_a_row_is_named_in_order() {
        let yaml = "steps:\n  \
             - id: work\n    agent: pi\n    on_pass: one\n  \
             - id: one\n    agent: pi\n    on_pass: two\n  \
             - id: two\n    agent: pi\n    on_pass: three\n  \
             - id: three\n    agent: pi\n    on_pass: done\n";
        let pipeline = Pipeline::parse("default", yaml).unwrap();
        let (_, routed) = pass_from_work("route-several", &pipeline, 0, |t| {
            t.front.skip = vec!["one".into(), "two".into()]
        });
        assert_eq!(routed.destination, "three");
        assert_eq!(
            routed.walked_past.as_deref(),
            Some("walked past `one` (skip), `two` (skip)")
        );
    }

    /// Hidden steps wired in a cycle stop after one hop per step in the
    /// pipeline, and a hidden step with no `on_pass` is where the task lands.
    #[test]
    fn the_walk_is_bounded_and_a_hidden_step_with_no_way_on_is_where_it_lands() {
        let task = {
            let (repo, _root_guard) = fixture("walk-bounded");
            add(&repo, "demo", &[]);
            let mut task = queued(&repo, "demo");
            task.front.skip = vec!["a".into(), "b".into(), "end".into()];
            task
        };
        // A pipeline refuses to parse a cycle of passes alone, and the walk
        // follows `on_pass` only, so the cycle is closed after parsing.
        let mut cycle = Pipeline::parse(
            "default",
            "steps:\n  - id: a\n    agent: pi\n    loop: 5\n    on_pass: b\n  \
             - id: b\n    agent: pi\n    on_pass: done\n",
        )
        .unwrap();
        cycle.steps[1].on_pass = Some("a".into());
        let landing = crate::dispatch::land_past_hidden(&cycle, &task, "a".into(), 0);
        assert_eq!(landing.passed.len(), cycle.steps.len());

        // A pipeline refuses to parse a step with no `on_pass`, so the dead
        // end is made by taking it away afterwards.
        let mut dead_end = Pipeline::parse(
            "default",
            "steps:\n  - id: a\n    agent: pi\n    on_pass: end\n  \
             - id: end\n    agent: pi\n    on_pass: done\n",
        )
        .unwrap();
        dead_end.steps[1].on_pass = None;
        let landing = crate::dispatch::land_past_hidden(&dead_end, &task, "a".into(), 0);
        assert_eq!(landing.destination, "end");
        assert_eq!(landing.passed.len(), 1);
    }

    /// `spoolway resume --stage` on a step the task walks past moves nothing
    /// and names the rule.
    #[test]
    fn resume_stage_refuses_a_step_the_task_walks_past() {
        let (repo, _root_guard) = fixture("resume-stage-hidden");
        let mut pipelines = Pipelines::builtin();
        pipelines
            .pipelines
            .insert("default".into(), walk_past_pipeline("last: true"));
        add(&repo, "demo", &[]);
        add(&repo, "above", &["demo"]);
        let mut task = queued(&repo, "demo");
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.front.blocked_from = Some("work".into());
        task.save().unwrap();

        let err = resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "demo".into(),
                stage: Some("mid".into()),
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "`mid` does not run for `demo`: it is not last in its chain. nothing was resumed."
        );
        assert_eq!(queued(&repo, "demo").stage(), crate::pipeline::BLOCKED);

        let mut task = queued(&repo, "demo");
        task.front.skip = vec!["after".into()];
        task.save().unwrap();
        let err = resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "demo".into(),
                stage: Some("after".into()),
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "`after` does not run for `demo`: its own skip: names it. nothing was resumed."
        );
        assert_eq!(
            crate::dispatch::Hidden::NotRoot.refusal(),
            "it is not the root of its chain"
        );
    }

    /// A plain resume whose target the task walks past lands on the step it
    /// runs, and the Status Log names the one passed.
    #[test]
    fn a_resume_lands_past_a_step_the_task_walks_past() {
        let (repo, _root_guard) = fixture("resume-walks-past");
        let mut pipelines = Pipelines::builtin();
        pipelines
            .pipelines
            .insert("default".into(), walk_past_pipeline(""));
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.front.skip = vec!["mid".into()];
        task.front.blocked_from = Some("mid".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "demo".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "demo");
        assert_eq!(task.stage(), "after");
        assert!(
            task.body
                .contains("→ `after`: unblocked by hand — walked past `mid` (skip)"),
            "{}",
            task.body
        );
        assert!(!task.body.contains("→ `mid`"), "{}", task.body);
    }

    /// A gate answered by a resume that walks past a hidden step is a pass:
    /// with the landing step's `loop:` spent, the task still goes onto it.
    #[test]
    fn a_gate_resume_onto_a_landing_step_with_its_loop_spent_goes_through() {
        let (repo, _root_guard) = fixture("resume-gate-spent");
        let mut pipelines = Pipelines::builtin();
        pipelines
            .pipelines
            .insert("default".into(), walk_past_pipeline(""));
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.set_stage("work", None);
        task.front.skip = vec!["mid".into()];
        task.front.arrivals.insert("after".into(), 1);
        task.front.paused_at = Some("work".into());
        task.front.paused_by = Some("schedule".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "demo".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "demo");
        assert_eq!(task.stage(), "after");
        assert!(
            task.body.contains("walked past `mid` (skip)"),
            "{}",
            task.body
        );
    }

    /// A gate resume that walks past a hidden step whose own `loop:` is spent
    /// still lands on the step after it, and the walked-past step's arrival
    /// is counted.
    #[test]
    fn a_gate_resume_past_a_hidden_step_with_its_loop_spent_goes_through() {
        let (repo, _root_guard) = fixture("resume-gate-hidden-spent");
        let mut pipelines = Pipelines::builtin();
        pipelines
            .pipelines
            .insert("default".into(), walk_past_pipeline("loop: 1"));
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.set_stage("work", None);
        task.front.skip = vec!["mid".into()];
        task.front.arrivals.insert("mid".into(), 1);
        task.front.paused_at = Some("work".into());
        task.front.paused_by = Some("schedule".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        resume(
            &repo,
            &pipelines,
            &crate::cli::ResumeArgs {
                task: "demo".into(),
                stage: None,
                message: None,
                skip_hook: false,
            },
            None,
        )
        .unwrap();

        let task = queued(&repo, "demo");
        assert_eq!(task.stage(), "after");
        assert_eq!(task.rounds_at("mid"), 2, "{:?}", task.front.arrivals);
        assert!(!task.body.contains("may not send this"), "{}", task.body);
        assert!(!task.body.contains("carrying on to"), "{}", task.body);
    }

    /// A resume that walks past a step with its `loop:` spent writes no
    /// `route.loop-spent` line: a pass is never turned aside, so there is no
    /// refusal to record.
    #[test]
    fn a_resume_past_a_spent_step_logs_no_loop_spent_line() {
        let (repo, _root_guard) = fixture("resume-spent-no-line");
        let mut pipelines = Pipelines::builtin();
        pipelines
            .pipelines
            .insert("default".into(), walk_past_pipeline("loop: 1"));
        add(&repo, "demo", &[]);
        let mut task = queued(&repo, "demo");
        task.set_stage("work", None);
        task.front.skip = vec!["mid".into()];
        task.front.arrivals.insert("mid".into(), 1);
        task.front.paused_at = Some("work".into());
        task.front.paused_by = Some("schedule".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();
        let args = crate::cli::ResumeArgs {
            task: "demo".into(),
            stage: None,
            message: None,
            skip_hook: false,
        };

        resume(&repo, &pipelines, &args, None).unwrap();

        assert_eq!(queued(&repo, "demo").stage(), "after");
        let lines = std::fs::read_to_string(crate::problem_log::path(&repo)).unwrap_or_default();
        assert!(!lines.contains("  route.loop-spent  "), "{lines}");
    }

    /// Checking the budgets of the steps a move passes counts nothing: the
    /// arrival is banked where the stage is written, or a launch that is
    /// refused and retried would count it again on every pass.
    #[test]
    fn checking_a_walked_past_budget_banks_no_arrival() {
        let pipeline = walk_past_pipeline("loop: 2");
        let mut task = Task::parse(
            std::path::PathBuf::from("demo.md"),
            "---\nid: demo\nstage: work\nskip:\n- mid\n---\n",
        )
        .unwrap();
        let landing = crate::dispatch::land_past_hidden(&pipeline, &task, "mid".into(), 0);
        assert_eq!(landing.destination, "after");

        let ids = walked_past_budgets(&pipeline, &landing);

        assert_eq!(ids, vec!["mid".to_string()]);
        assert_eq!(task.rounds_at("mid"), 0);
        bank_walked_past(&mut task, &ids);
        assert_eq!(task.rounds_at("mid"), 1);
    }

    /// A task left stopped with an entry under `## Blocker`, as the dispatcher
    /// writes one when a lane stops.
    fn stopped_with_a_blocker_entry(repo: &Repo, id: &str, entry: &str) {
        add(repo, id, &[]);
        let mut task = queued(repo, id);
        task.set_stage("review", None);
        task.front.blocked_from = Some("review".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.append_to_section("## Blocker", entry);
        task.save().unwrap();
    }

    /// What a lane reading `## Blocker` finds after `entry`: the lines that
    /// follow it, which must say that stop was cleared and when.
    fn after_the_entry(repo: &Repo, id: &str, entry: &str) -> String {
        let task = queued(repo, id);
        let blocker = task.section("## Blocker").unwrap();
        let entry = entry.trim_end();
        let at = blocker
            .find(entry)
            .expect("the earlier entry is kept whole");
        blocker[at + entry.len()..].to_string()
    }

    /// The local dates on either side of `action`. A mark written just before
    /// midnight carries the earlier date, so a check against a date read only
    /// afterwards would fail on timing alone.
    fn dates_around(action: impl FnOnce()) -> Vec<String> {
        let today = || jiff::ZonedDateTime::now().strftime("%Y-%m-%d").to_string();
        let before = today();
        action();
        vec![before, today()]
    }

    /// Once a person puts a blocked task back, `## Blocker` says the entry
    /// above is a stop already cleared, and when. Anyone reading the section
    /// can then tell it is not a current blocker. The earlier entry itself is
    /// left exactly as it was written. `dates` is [`dates_around`] the move.
    fn assert_marked_cleared(repo: &Repo, id: &str, entry: &str, dates: &[String]) {
        let after = after_the_entry(repo, id, entry);
        assert!(
            after.to_lowercase().contains("cleared") && dates.iter().any(|d| after.contains(d)),
            "nothing under `## Blocker` marks the entry as a stop already cleared, with the \
             date; what follows it is {after:?}"
        );
    }

    /// `spoolway resume` on a blocked task marks its `## Blocker` entry as past.
    #[test]
    fn resuming_a_blocked_task_marks_its_blocker_entry_as_cleared() {
        let (repo, _root_guard) = fixture("blocker-past-resume");
        let entry = "- API Error: 400 Claude Code 2.1.220 does not support this model\n";
        stopped_with_a_blocker_entry(&repo, "stuck", entry);

        let dates = dates_around(|| {
            resume(
                &repo,
                &Pipelines::builtin(),
                &resume_args("stuck", None),
                None,
            )
            .unwrap();
        });

        assert_eq!(queued(&repo, "stuck").stage(), "review");
        assert_marked_cleared(&repo, "stuck", entry, &dates);
    }

    /// The board's `r` marks a blocked task's `## Blocker` entry as past, as
    /// `spoolway resume` does.
    #[test]
    fn resuming_a_blocked_row_from_the_board_marks_its_blocker_entry_as_cleared() {
        let (repo, _root_guard) = fixture("blocker-past-board-resume");
        let entry = "- API Error: 400 Claude Code 2.1.220 does not support this model\n";
        stopped_with_a_blocker_entry(&repo, "stuck", entry);

        let dates = dates_around(|| {
            resume_held_row(&repo, &Pipelines::builtin(), &resume_args("stuck", None)).unwrap();
        });

        assert_eq!(queued(&repo, "stuck").stage(), "review");
        assert_marked_cleared(&repo, "stuck", entry, &dates);
    }

    /// Restarting a blocked task from the board marks its `## Blocker` entry
    /// as past, as a resume does.
    #[test]
    fn restarting_a_blocked_task_marks_its_blocker_entry_as_cleared() {
        let (repo, _root_guard) = fixture("blocker-past-restart");
        let entry = "- API Error: 400 Claude Code 2.1.220 does not support this model\n";
        stopped_with_a_blocker_entry(&repo, "stuck", entry);
        let mux = RestartMux {
            lanes: Vec::new(),
            calls: std::sync::Mutex::new(Vec::new()),
            on_list: Box::new(|| {}),
            on_stop: Box::new(|| {}),
            unlistable: false,
        };

        let dates = dates_around(|| {
            restart_with(&repo, &Pipelines::builtin(), &restart_args("stuck"), &mux).unwrap();
        });

        assert_eq!(queued(&repo, "stuck").stage(), "review");
        assert_marked_cleared(&repo, "stuck", entry, &dates);
    }

    /// A task stopped again after it was put back shows the new entry as the
    /// current one: the mark for the first stop sits between the two entries,
    /// and nothing marks the second.
    #[test]
    fn a_task_stopped_again_after_being_put_back_shows_its_new_entry_as_current() {
        let (repo, _root_guard) = fixture("blocker-past-stopped-again");
        let first = "- API Error: 400 Claude Code 2.1.220 does not support this model\n";
        let second = "- llama-server unreachable\n";
        stopped_with_a_blocker_entry(&repo, "stuck", first);
        let dates = dates_around(|| {
            resume(
                &repo,
                &Pipelines::builtin(),
                &resume_args("stuck", None),
                None,
            )
            .unwrap();
        });

        let mut task = queued(&repo, "stuck");
        task.front.blocked_from = Some("review".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.append_to_section("## Blocker", second);
        task.save().unwrap();

        assert_marked_cleared(&repo, "stuck", first, &dates);
        let after_first = after_the_entry(&repo, "stuck", first);
        assert!(
            after_first.trim_end().ends_with(second.trim_end()),
            "the new entry is the last thing under `## Blocker`: {after_first:?}"
        );
        let after_second = after_the_entry(&repo, "stuck", second);
        assert!(
            after_second.trim().is_empty(),
            "nothing marks the new entry as past: {after_second:?}"
        );
    }

    /// A park taken on a blocked task goes back onto `blocked` with its stop
    /// still standing, so its newest `## Blocker` entry is not marked past.
    #[test]
    fn resuming_a_park_taken_on_a_blocked_task_leaves_its_blocker_entry_current() {
        let (repo, _root_guard) = fixture("blocker-park-on-blocked");
        let entry = "- timeout\n";
        stopped_with_a_blocker_entry(&repo, "stuck", entry);
        let mut task = queued(&repo, "stuck");
        task.front.parked_from = Some(crate::pipeline::BLOCKED.into());
        task.set_stage_unbanked(crate::pipeline::PAUSED, "paused from the board");
        task.save().unwrap();

        resume(
            &repo,
            &Pipelines::builtin(),
            &resume_args("stuck", None),
            None,
        )
        .unwrap();

        assert_eq!(queued(&repo, "stuck").stage(), crate::pipeline::BLOCKED);
        let after = after_the_entry(&repo, "stuck", entry);
        assert!(
            after.trim().is_empty(),
            "the live stop is marked: {after:?}"
        );
    }

    /// A task held at a gate over a block, as `spoolway resume` finds one: it
    /// paused at `deploy` with `blocked_from` naming it, and has an entry
    /// under `## Blocker`.
    fn gated_over_a_block(repo: &Repo, id: &str, entry: &str, report_outcome: Option<&str>) {
        add(repo, id, &[]);
        let mut task = queued(repo, id);
        task.set_stage("deploy", None);
        task.front.paused_at = Some("deploy".into());
        task.front.blocked_from = Some("deploy".into());
        task.front.last_report = report_outcome.map(|outcome| crate::task::LastReport {
            step: "deploy".into(),
            outcome: outcome.into(),
            ..crate::task::LastReport::neutral()
        });
        task.set_stage(crate::pipeline::PAUSED, None);
        task.append_to_section("## Blocker", entry);
        task.save().unwrap();
    }

    /// Answering a gate that stood over a block clears that block, so the
    /// gate road marks `## Blocker` as the other roads do.
    #[test]
    fn clearing_a_block_held_at_a_gate_marks_its_blocker_entry_as_cleared() {
        let (repo, _root_guard) = fixture("blocker-past-gate-cleared");
        let entry = "- deploy window closed\n";
        gated_over_a_block(&repo, "ship", entry, None);

        let dates = dates_around(|| {
            resume(&repo, &gate_pipelines(), &resume_args("ship", None), None).unwrap();
        });

        assert_ne!(queued(&repo, "ship").stage(), crate::pipeline::BLOCKED);
        assert_marked_cleared(&repo, "ship", entry, &dates);
    }

    /// A gate answered onto `blocked` leaves the stop standing, so its entry
    /// is not marked past.
    #[test]
    fn answering_a_gate_onto_blocked_leaves_its_blocker_entry_current() {
        let (repo, _root_guard) = fixture("blocker-gate-onto-blocked");
        let entry = "- deploy window closed\n";
        gated_over_a_block(&repo, "ship", entry, Some("block"));

        resume(&repo, &gate_pipelines(), &resume_args("ship", None), None).unwrap();

        assert_eq!(queued(&repo, "ship").stage(), crate::pipeline::BLOCKED);
        let after = after_the_entry(&repo, "ship", entry);
        assert!(
            after.trim().is_empty(),
            "the live stop is marked: {after:?}"
        );
    }
}
