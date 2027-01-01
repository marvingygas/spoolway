//! Giving a task's checkout back: panes and workspaces closed, worktrees
//! removed, its branch deleted.
//!
//! Three moments call this, and they disagree on purpose. The ordinary one
//! is a task reaching `done`, which has finished, so its branch is spent
//! litter the moment nothing else still needs it — see
//! [`Dispatcher::clean_up`]. Stopping the dispatcher itself never reaches
//! here any more; [`Dispatcher::sweep_on_stop`] banks an interrupted lane's
//! spend and forgives its launch counter without touching its checkout,
//! since the task has not finished and the next run resumes it exactly where
//! it stood. Even a finished task's branch is spared while some remote still
//! lacks a commit of it — the keep is named on the run's problem list — see
//! the push check in [`Dispatcher::tear_down_checkout`] below.
//!
//! A removal can be cut short by a kill, and the half-removed tree must never
//! be committed as the task's work. So [`Dispatcher::clean_up`] writes a marker
//! naming the task's run under the project home before it removes a checkout
//! and clears it only once the checkout is gone; a pass that finds the marker
//! skips the commit and removes the checkout again. A removal that fails holds
//! the task at `done` and is named on the run's problem list, rather than
//! archiving a task whose worktree is still registered or on disk.
//!
//! Nothing is committed or removed while the worktree is off its task's
//! branch — a detached HEAD or another branch checked out — or midway through
//! a rebase, merge, cherry-pick or revert. [`Dispatcher::clean_up`] holds the
//! task on `blocked` instead. A commit made on a detached HEAD or another
//! branch lands where a dependent is not cut from, and one made mid-merge
//! concludes it with its conflict markers on the task's own branch.
//!
//! Another is [`Dispatcher::tear_down_stopped`], which `spoolway queue unqueue
//! --force` calls for a task that stopped on `paused`, `blocked` or
//! `hook_failed`. It tears the checkout down as done-cleanup does and banks
//! the lanes' spend, but commits nothing, archives nothing and deletes the
//! task's branch whatever it holds, because the task is queued again from
//! scratch.
//!
//! The last is [`discard_trial`], called from `spoolway eval --discard` for
//! a trial arm that has not finished and never will: a person has seen
//! enough and wants it gone now. [`Dispatcher::discard_arm`] shares
//! `tear_down_checkout` with the ordinary path, but nowhere near its care —
//! it commits nothing, refuses nothing, and deletes a branch whether or not
//! any remote ever saw it, because a trial arm's own answer is already
//! banked in the usage ledger and its worktree holds nothing this project
//! means to keep. What is common to both is that
//! [`Dispatcher::settle_trial_if_last_arm`] and [`discard_trial`] leave
//! exactly the same two things standing: the source group a trial forked,
//! and the usage rows every arm banked. Everything else below is which parts
//! of a checkout exist to give back, and in what order — ordinary care by
//! default, none of it for a trial arm being thrown away.
//!
//! Kept apart from the rest of [`crate::dispatch`] because this is the one
//! cluster of it that ends a task's residence in the queue rather than
//! moving it along a pipeline — reconciling stage against pipeline is
//! `dispatch`'s job, and undoing what a checkout holds is this module's.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::dispatch::{Dispatcher, LaneRecord, Report, measure_patch, now_secs, save_lane_records};
use crate::mux::{Lane, lane_name};
use crate::platform::PathExt;
use crate::problem_log::{Kind, Problem};
use crate::task::Task;

/// How long a task reaching `done` waits for a lane still mid-turn to make
/// progress before it stops the lane anyway. Two minutes is long enough for a
/// final report's last turn to finish and short enough that a hung agent does
/// not hold a worktree and branch for ever.
const CLEANUP_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// The file whose presence says a checkout's removal has begun. It lives in
/// the project home rather than in the task, which is renamed into the
/// archive and so would carry a stale flag with it. Removed again wherever a
/// task starts a step, since a task running one is not mid-removal.
pub(crate) fn removal_marker(repo: &crate::repo::Repo, task_id: &str) -> PathBuf {
    repo.home().join("removing").join(task_id)
}

/// What teardown found when a worktree is off its task's branch.
pub(crate) struct OffBranch {
    /// The clause for the dispatcher's problem line and the status log.
    pub(crate) found: String,
    /// The hold's own reason, which the board's NEXT column shows.
    pub(crate) reason: String,
    /// The commit HEAD stood on when the worktree was on another branch or a
    /// detached HEAD: the work the hold protects. `None` for an operation in
    /// progress, where HEAD is mid-way and no commit is meant to be kept, or
    /// when git cannot read HEAD.
    pub(crate) tip: Option<String>,
}

/// The `git.branch-left` line for a task branch cleanup found, decided to
/// delete, and could not. Only a delete that runs once git has confirmed
/// the branch exists is reported, by `show-ref` or by the listing the orphan
/// sweep walks: a branch that is already gone is not trouble. The branch
/// stays until a person deletes it, so the sentence says the command.
pub(crate) fn branch_left(task: &str, branch: &str, err: &anyhow::Error) -> Problem {
    Problem::new(
        Kind::GitBranchLeft,
        format!(
            "could not delete branch `{branch}`, so it stays: {err:#}. to remove it, run \
             `git branch -D {branch}`"
        ),
    )
    .task(task)
    .field("branch", branch)
}

/// The branch `task`'s worktree is meant to be on.
fn task_branch(task: &Task) -> String {
    task.front
        .branch
        .clone()
        .unwrap_or_else(|| crate::task::default_branch(task.id()))
}

/// `found` with the commit HEAD stands on recorded, and the way out named in
/// its reason. A bare `git checkout {expected}` would leave that commit on a
/// stray branch, or on no branch at all, so the reason says what must reach
/// `{expected}` rather than only where HEAD is. A HEAD git cannot read leaves
/// `found` as it was: there is no commit to protect.
fn held_tip(worktree: &Path, found: Option<OffBranch>, expected: &str) -> Option<OffBranch> {
    let mut off = found?;
    let Ok(tip) = crate::repo::run(worktree, "git", &["rev-parse", "HEAD"]) else {
        return Some(off);
    };
    let tip = tip.trim().to_string();
    off.reason = format!(
        "{}, holding commit {}: put the work back on `{expected}`{}",
        off.reason,
        short(&tip),
        reach_clause(&tip),
    );
    off.tip = Some(tip);
    Some(off)
}

/// What "put the work back" means for a held commit. The hold accepts only
/// the commit itself on the branch, not a copy of its changes under a new id
/// made by `git cherry-pick` or a rebase, so the texts say how to get it there.
fn reach_clause(tip: &str) -> String {
    format!(" (merge or fast-forward it to {})", short(tip))
}

/// The abbreviation of a commit id that a person can paste into `git show`.
fn short(tip: &str) -> &str {
    tip.get(..7).unwrap_or(tip)
}

/// What is wrong with `worktree`'s git state, or `None` when it is on the
/// task's branch with no rebase, merge, cherry-pick or revert under way.
/// Done-cleanup is the one road that commits a worktree's leftovers and then
/// removes it. Unqueuing a stopped task commits nothing, so it never asks. An
/// operation is named before the branch: a rebase also leaves HEAD detached,
/// and "rebase in progress" is the more useful half.
///
/// A conflicted merge, cherry-pick or revert is refused even on the right
/// branch, because the sweep's `git add -A` and `git commit` would conclude it
/// with its conflict markers committed onto `task/<id>`, which a dependent is
/// then cut from.
///
/// A borrowed checkout is never refused: it is a person's own, so what it has
/// out is theirs to choose, and it is never removed here anyway.
///
/// A git failure reads as `None`. A worktree git cannot read has nothing to
/// commit on any branch, and refusing here would hold a task whose checkout is
/// already gone for a reason nobody can act on.
pub(crate) fn off_branch(task: &Task, worktree: &Path) -> Option<OffBranch> {
    if task.front.borrowed {
        return None;
    }
    let git_dir = crate::repo::worktree_git_dir(worktree).ok()?;
    let off = |found: &str, reason: &str| {
        Some(OffBranch {
            found: found.to_string(),
            reason: reason.to_string(),
            tip: None,
        })
    };
    if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
        return off(
            "a rebase is in progress in the worktree",
            "rebase in progress in the worktree",
        );
    }
    if git_dir.join("MERGE_HEAD").exists() {
        return off(
            "a merge is in progress in the worktree",
            "merge in progress in the worktree",
        );
    }
    // Before `sequencer/`: a conflicted multi-commit revert leaves both
    // `REVERT_HEAD` and `sequencer/`, and the first would read as a cherry-pick.
    if git_dir.join("REVERT_HEAD").exists() {
        return off(
            "a revert is in progress in the worktree",
            "revert in progress in the worktree",
        );
    }
    if git_dir.join("CHERRY_PICK_HEAD").exists() || git_dir.join("sequencer").exists() {
        return off(
            "a cherry-pick is in progress in the worktree",
            "cherry-pick in progress in the worktree",
        );
    }
    let expected = task_branch(task);
    let on = crate::repo::current_branch_at(worktree).ok()?;
    match on {
        Some(branch) if branch == expected => None,
        Some(branch) => held_tip(
            worktree,
            off(
                &format!("the worktree is on `{branch}`, not `{expected}`"),
                &format!("worktree on `{branch}`, not `{expected}`"),
            ),
            &expected,
        ),
        None => held_tip(
            worktree,
            off(
                &format!("the worktree is on a detached HEAD, not `{expected}`"),
                &format!("worktree on a detached HEAD, not `{expected}`"),
            ),
            &expected,
        ),
    }
}

impl<'a> Dispatcher<'a> {
    /// Stop a lane, drop its record and bank what it spent, returning the
    /// record so its session home can be reclaimed once the task is archived.
    fn stop_and_bank(
        &mut self,
        task: &Task,
        step_id: &str,
        lane: &Lane,
        pipeline: &str,
    ) -> LaneRecord {
        let _ = self.mux.stop_lane(&lane.name, &lane.pane_id);
        let ledger = self.ledger();
        let record = self
            .lanes
            .remove(&lane.name)
            .unwrap_or_else(|| LaneRecord::readopted(self.repo, &lane.name, now_secs(), &ledger));
        self.record_usage(&record, task.id(), step_id, Some(task), pipeline);
        record
    }

    /// A task reached `done`: bank whatever its lanes
    /// spent, tear down its worktree and branch, and move its file out of the
    /// active queue.
    pub(crate) fn clean_up(
        &mut self,
        task: &mut Task,
        owned: &[(String, String, &Lane)],
        report: &mut Report,
    ) -> Result<bool> {
        let pipeline = self
            .pipelines
            .for_task(task)
            .map(|p| p.name.clone())
            .unwrap_or_default();

        // A lane mid-turn would go on writing through the commit below, and
        // what it wrote after it is lost with the worktree. It could also hold
        // git's index lock, which fails the commit and holds the task at
        // `blocked` for nothing. So a lane that is still making progress is
        // waited for: the task stays on its terminal step and the next pass
        // tries again once it has stopped talking.
        //
        // The wait is bounded by [`CLEANUP_WAIT`], because a lane can stop
        // reporting progress and never settle, and nothing else escalates a
        // task on a terminal step. A lane that is busy past it is stopped and
        // banked now, before the commit, as every busy lane was before panes
        // were kept. So is any busy lane on a backend whose lanes are not
        // panes: its process is the lane, so there is nothing for a person to
        // look at and nothing to wait for.
        let now = now_secs();
        let resident = self.mux.resident_while_waiting();
        let mut banked: Vec<LaneRecord> = Vec::new();
        let mut stopped: Vec<String> = Vec::new();
        for (_, task_id, lane) in owned {
            if task_id != task.id() || !lane.status.is_busy() {
                continue;
            }
            // Nothing refreshes a busy lane's clock between passes, so it is
            // read fresh here from the transcript. A lane with no record is
            // one this dispatcher cannot judge, and is stopped as before.
            if !resident || !self.lanes.contains_key(&lane.name) {
                continue;
            }
            if self.note_progress(lane, now) < CLEANUP_WAIT {
                report.actions.push(format!(
                    "{}: waiting for `{}` to finish its turn before cleaning up; \
                     close its pane to stop waiting",
                    task.id(),
                    lane.name
                ));
                return Ok(false);
            }
        }
        for (step_id, task_id, lane) in owned {
            if task_id == task.id() && lane.status.is_busy() {
                banked.push(self.stop_and_bank(task, step_id, lane, &pipeline));
                stopped.push(lane.name.clone());
            }
        }

        // A background command was left running on purpose, and the worktree
        // about to be removed is where it is running. Stopped before that
        // happens, or it spends the rest of its life writing into a directory
        // that no longer exists. A pane it landed in goes with it too, the
        // same as a pane a step's own `timeout:` stopped without touching —
        // `stop()` clears a run's pid and exit code but never its `.pane`
        // record, so that pane is still standing here with nothing left to
        // replace it, the task being gone for good.
        let runs = crate::command_step::Runs::new(&self.repo.commands_dir());
        for key in runs.keys_for_task(task.id()) {
            if let Some(pane) = runs.pane(&key) {
                let _ = self.mux.close_pane(&pane);
                runs.forget_pane(&key);
            }
            runs.stop(&key);
        }

        // A worktree cut that is still going is a run of the same kind, and
        // it is writing the checkout about to be removed.
        if let Err(e) = crate::cut::stop_and_reclaim(
            self.repo,
            task.id(),
            "carry on, because the task is archived either way",
        ) {
            report
                .problems
                .push(Problem::new(Kind::TeardownStopFailed, format!("{e:#}")).task(task.id()));
        }

        // The worktree is about to be removed. If it still holds work
        // `auto_commit` cannot record — a git command failing, or
        // `dispatch.auto_commit` off — tearing it down destroys that work,
        // against this function's own contract that a cleanup terminal
        // "cannot delete work that was never recorded" (review finding 4).
        // Held at `blocked` instead, or parked on `paused` when an unblocker
        // already passed without fixing it (see `hold_before_cleanup`).
        // Residue a lane deliberately left is not this: it is named in the
        // status log and backed up nowhere, and cleanup knowingly discards it
        // rather than turning it into task work.
        //
        // `""` for `started_at`: there is no lane record to read a launch HEAD
        // from by the time cleanup runs, and an unknown one makes `auto_commit`
        // sweep rather than treat the leftovers as residue — the same call
        // `spoolway stack` already makes at `handover`.
        //
        // Not when an earlier pass already began removing the checkout. A
        // dispatcher killed in the middle of `git worktree remove` leaves a
        // tree with most of its tracked files gone, and sweeping that up would
        // commit them as deletions on the task's branch, which a dependent is
        // then cut from. The work was committed before the removal began, so
        // there is nothing left in that tree to record.
        let removal_began = self.removal_began(task);
        if !removal_began && let Some(worktree) = task.front.worktree_path.clone() {
            let step = task
                .front
                .last_report
                .as_ref()
                .map(|r| r.step.clone())
                .unwrap_or_else(|| task.stage().to_string());
            // Before anything is committed: `auto_commit` runs `git add -A` and
            // `git commit` wherever HEAD is. Off `task/<id>` that commit lands
            // where the branch a dependent is cut from never sees it, and the
            // removal below then deletes the only checkout that shows it. The
            // check sits here and not inside `auto_commit` because `spoolway
            // report` shares that, and a step may legitimately report mid-way.
            if let Some(off) = off_branch(task, Path::new(&worktree)) {
                let found = &off.found;
                let log = format!(
                    "reached `{}` but {found} in {} — held at `{}` rather than \
                     committing or removing anything",
                    task.stage(),
                    worktree.display(),
                    crate::pipeline::BLOCKED,
                );
                let reach = off.tip.as_deref().map(reach_clause).unwrap_or_default();
                let advice = format!(
                    "put the work back on `{}`{reach} in {}, then: spoolway resume {}",
                    task_branch(task),
                    worktree.display(),
                    task.id(),
                );
                if off.tip.is_some() {
                    task.front.held_tip = off.tip.clone();
                }
                let parked = self.hold_before_cleanup(task, &log, &advice, &off.reason, None)?;
                let at = task.stage().to_string();
                report.problems.push(
                    Problem::new(
                        Kind::TeardownHeld,
                        format!(
                            "{found} — held on `{at}`{again}. nothing was committed or \
                             removed. put the work back on `{branch}`{reach} in {worktree}, \
                             then: spoolway resume {id}",
                            id = task.id(),
                            again = if parked {
                                ", the unblocker having already passed without fixing it"
                            } else {
                                ""
                            },
                            branch = task_branch(task),
                            worktree = worktree.display(),
                        ),
                    )
                    .task(task.id()),
                );
                return Ok(false);
            }
            // A hold for an off-branch tip ends when `task/<id>` reaches that
            // commit, not when HEAD merely sits on the branch again: a bare
            // `git checkout task/<id>` passes `off_branch` while the last
            // step's commits stay on a stray branch, or on none once the
            // worktree below is removed.
            //
            // Asked of the repository when the checkout is gone or unreadable:
            // `off_branch` lets such a worktree through, so a check that failed
            // there would read as "not reached" for a branch that holds the
            // commit, and hold the task for a worktree nobody can act on.
            let reached = |tip: &str| {
                let dir = match crate::repo::worktree_git_dir(Path::new(&worktree)) {
                    Ok(_) => Path::new(&worktree),
                    Err(_) => self.repo.root.as_path(),
                };
                crate::repo::run(
                    dir,
                    "git",
                    &["merge-base", "--is-ancestor", tip, &task_branch(task)],
                )
                .is_ok()
            };
            if let Some(tip) = task.front.held_tip.clone()
                && !reached(&tip)
            {
                let branch = task_branch(task);
                let reason = format!(
                    "commit {} is not on `{branch}`: merge it into `{branch}`, or resume \
                     with --stage done if the work is to be dropped",
                    short(&tip),
                );
                let log = format!(
                    "reached `{}` but `{branch}` does not hold commit {tip} — held at `{}` \
                     rather than committing or removing anything",
                    task.stage(),
                    crate::pipeline::BLOCKED,
                );
                let advice = format!(
                    "merge {tip} into `{branch}` in {}, then: spoolway resume {}. to drop it \
                     instead: spoolway resume {} --stage done",
                    worktree.display(),
                    task.id(),
                    task.id(),
                );
                // The first hold's line for this commit counts as an earlier
                // meeting: the unblocker it sent was told the same thing, and
                // a bare checkout that passed without it is the repeat the
                // park exists for.
                let earlier = format!("holding commit {}", short(&tip));
                let parked =
                    self.hold_before_cleanup(task, &log, &advice, &reason, Some(&earlier))?;
                let at = task.stage().to_string();
                report.problems.push(
                    Problem::new(
                        Kind::TeardownHeld,
                        format!(
                            "commit {tip} is not on `{branch}` — held on `{at}`{again}. \
                             nothing was committed or removed. merge it into `{branch}` in \
                             {worktree}, then: spoolway resume {id}",
                            id = task.id(),
                            again = if parked {
                                ", the unblocker having already passed without fixing it"
                            } else {
                                ""
                            },
                            worktree = worktree.display(),
                        ),
                    )
                    .task(task.id()),
                );
                return Ok(false);
            }
            let outcome =
                crate::commands::auto_commit(self.repo, Path::new(&worktree), "", task.id(), &step);
            if let Some(note) = outcome.note() {
                task.log_status(note);
            }
            if outcome.is_unrecorded() {
                let log = format!(
                    "reached `{}` with work that could not be committed — held at `{}` \
                     rather than tearing the worktree down",
                    task.stage(),
                    crate::pipeline::BLOCKED,
                );
                let advice = crate::commands::unrecorded_hold_advice(task, &worktree);
                let parked = self.hold_before_cleanup(
                    task,
                    &log,
                    &advice,
                    crate::commands::UNRECORDED_HOLD_REASON,
                    None,
                )?;
                let at = task.stage().to_string();
                // The reason travels with the line: a commit stopped by a
                // hung git hook is otherwise named only in the task's
                // `## Status Log`, and the dispatcher printed no cause.
                report.problems.push(
                    Problem::new(
                        Kind::TeardownHeld,
                        format!(
                            "held at `{at}`{} — uncommitted work could not be recorded before \
                             cleanup{}",
                            if parked {
                                ", the unblocker having already passed without fixing it"
                            } else {
                                ""
                            },
                            outcome
                                .note()
                                .map(|why| format!(": {why}"))
                                .unwrap_or_default()
                        ),
                    )
                    .task(task.id()),
                );
                return Ok(false);
            }
        }

        crate::fault::kill_at(&self.repo.root, crate::fault::TEARDOWN_AFTER_COMMIT);

        // Past the turn-back, the task is going for good: every lane it has run
        // stops, its pane closes, and its spend is banked once, after it stops.
        // Nothing is banked earlier. A task held at `blocked`, or parked on `paused`, above stays live
        // with every pane open and every record held, and the `clean_up` that
        // finally archives it banks then; banking on both paths would append a
        // second row repeating the lane's wall time. `record_usage` banks the
        // difference from what the ledger already holds, so a person's rounds
        // typed into a kept pane since its step moved on are counted too
        // (review finding 14).
        //
        // The step banked is the lane's own — `owned`'s first tuple element —
        // not `task.stage()`. By the time `clean_up` runs the task has
        // already been moved onto its terminal step, so `task.stage()` would
        // stamp the line `done` for tokens the previous agent step spent, and
        // `run_key(&entry.step, &entry.task)` — which `LaneRecord::readopted`
        // and `dispatch::lane_session` both reconstruct — would name a run
        // that never existed. The records are kept in hand rather than
        // dropped, because their per-session agent homes are reclaimed further
        // down, only once the task is actually archived.
        for (step_id, task_id, lane) in owned {
            if task_id == task.id() && !stopped.contains(&lane.name) {
                banked.push(self.stop_and_bank(task, step_id, lane, &pipeline));
            }
        }

        // The last instant the branch still exists to diff against — a task
        // with no `base_commit` (a borrowed checkout, or one archived before
        // this was recorded) has nothing to measure against and is left
        // without a `patch` rather than guessed at.
        //
        // Not on a retry after the removal began: the folder is half gone or
        // no longer registered, the measurement would come back empty, and
        // saving that would erase the patch the first pass recorded.
        if !removal_began
            && let (Some(base_commit), Some(worktree)) =
                (&task.front.base_commit, &task.front.worktree_path)
        {
            task.front.patch = measure_patch(worktree, base_commit);
            // The file on disk is what gets renamed into the archive below —
            // written here, or the patch just measured never leaves memory.
            task.save()?;
        }

        // Written before the removal and cleared only once it succeeded, so a
        // pass that finds it knows the tree may be half gone. Owned checkouts
        // only: a borrowed one is never removed here.
        if !task.front.borrowed && task.front.worktree_path.is_some() {
            self.mark_removal(task)?;
        }
        if !self.tear_down_checkout(task, report) {
            // Archiving now would report the task cleaned up with its worktree
            // still on disk or registered, and nothing would ever come back
            // for it. It stays on its terminal step instead, and the next pass
            // removes the checkout again without committing it.
            //
            // Said here and not in `tear_down_checkout`'s own problem line,
            // because that has other callers that do not hold the task:
            // `unqueue_stopped`, through `tear_down_stopped`, carries it to
            // pending (or, for a routine copy, deletes it) and
            // `discard_arm` deletes it, and nothing would try again for
            // either.
            report.problems.push(
                Problem::new(
                    Kind::TeardownRetry,
                    "stays at `done`; cleanup removes its worktree again on the next pass",
                )
                .task(task.id()),
            );
            //
            // The lanes were stopped and banked above and are gone from
            // `self.lanes`, so the retry cannot find their records again. The
            // per-session agent homes they were given are reclaimed here,
            // before the records are dropped, or nothing ever would.
            for record in &banked {
                record.reclaim_session_home();
            }
            return Ok(false);
        }
        let _ = std::fs::remove_file(removal_marker(self.repo, task.id()));
        crate::fault::kill_at(&self.repo.root, crate::fault::TEARDOWN_BEFORE_ARCHIVE);

        // The handover's log is deleted below, and it is the only place the
        // pull request's URL and the predicted conflicts were ever written.
        // Copied into the task file first, so the archive still answers
        // "where did this land".
        //
        // Replaced rather than appended to when the section is already there:
        // a pass that saved this and then failed to rename, or was killed
        // between the two, runs again on the same logs, and appending would
        // list the pull request twice.
        let handover = handover_summary(&self.repo.commands_dir(), task.id());
        if !handover.is_empty() {
            if task
                .body
                .lines()
                .any(|line| line.trim_end() == "## Handover")
            {
                task.replace_section("## Handover", &handover)?;
            } else {
                task.append_to_section("## Handover", &handover);
            }
            task.save()?;
        }

        // The lock spans the currency check, the rename and the record: the
        // rename moves the folder's modification time, and without the lock
        // another process's change could land between and be stamped as this
        // task's own. Whether the index matched the folder *before* this task
        // arrived decides whether adding this task's line keeps it correct.
        // With no lock the index is left to rebuild on its next read.
        let index_guard = crate::archive_index::lock(self.repo);
        let index_was_current = index_guard.as_ref().is_some_and(|guard| {
            crate::archive_index::ensure_current(self.repo, guard);
            crate::archive_index::is_current(self.repo)
        });
        let destination = self.repo.archive_dir().join(format!("{}.md", task.id()));
        std::fs::create_dir_all(self.repo.archive_dir())?;
        std::fs::rename(&task.path, &destination).with_context(|| {
            format!(
                "archiving {} to {}",
                task.path.display(),
                destination.display()
            )
        })?;

        // The folder of files is the record; the index is a copy of it that
        // rebuilds itself on its next read, so a failed index update is a problem
        // to name and not a reason to stop.
        if let Some(guard) = &index_guard
            && let Err(e) = crate::archive_index::record(
                self.repo,
                guard,
                index_was_current,
                task,
                crate::dispatch::now_secs(),
            )
        {
            report.problems.push(
                Problem::new(
                    Kind::ArchiveIndexStale,
                    format!("archive index not updated, so its next read rebuilds it: {e:#}"),
                )
                .task(task.id()),
            );
        }
        drop(index_guard);

        // The task has left the queue for good. Its hook and command run
        // files under `tracking/` and `commands/` are litter now, and left
        // in place `tracking::failures` would go on naming a failed hook of
        // a task nobody can reach any more (review finding 64).
        runs.reclaim_task(task.id());
        crate::tracking::reclaim(self.repo, task.id());
        self.forget_lane_names(task, report);

        // And now — past every early return — the per-session agent homes the
        // task's lanes were given: the ones just banked above, plus any older
        // lane record still held for it. A copied `auth.json` under one would
        // otherwise outlive every credential rotation (review finding 63).
        for record in &banked {
            record.reclaim_session_home();
        }
        let stale: Vec<String> = self
            .lanes
            .keys()
            .filter(|name| crate::mux::lane_of_task(name, task))
            .cloned()
            .collect();
        for name in stale {
            if let Some(record) = self.lanes.remove(&name) {
                record.reclaim_session_home();
            }
        }
        self.reclaim_freed_session_homes(task.id());

        // `task` itself just moved to the archive, so this reread is what
        // lets a branch retained for *its* sake, earlier in the chain, be
        // freed the moment it turns out nothing needs it any more.
        let remaining = self.repo.tasks().unwrap_or_default();
        self.sweep_orphaned_branches(&remaining, report);

        // A finished group is not on the board any more, and a name left in
        // the file would fold the next group to take it. Read again with the
        // queue's problems: a sibling task file that fails to parse is absent
        // from `remaining` yet may still be in this group, and dropping the
        // group then would lose it over a typo. A file that cannot be written
        // is not worth a problem line: the next dispatcher start drops every
        // group with no task left.
        if let Some(group) = &task.front.group
            && let Ok((left, problems)) = self.repo.tasks_and_problems()
            && problems.is_empty()
            && !left.iter().any(|t| t.front.group.as_ref() == Some(group))
        {
            let _ = crate::collapsed_groups::forget(self.repo, group);
        }

        report
            .actions
            .push(format!("{}: cleaned up and archived", task.id()));

        self.settle_trial_if_last_arm(task, &remaining, report);

        Ok(true)
    }

    /// Drop the herdr names `task`'s lanes were started under from
    /// `lane_aliases.json`. None of those lanes can come back once the task
    /// has left the queue, and nothing else ever prunes the file. A routine
    /// copy's lanes are named for its routine, so both are dropped.
    fn forget_lane_names(&self, task: &Task, report: &mut Report) {
        let owners: Vec<&str> = std::iter::once(task.id()).chain(task.routine()).collect();
        if let Err(e) = crate::lane_alias::remove_task(self.repo.home(), &owners) {
            report.problems.push(
                Problem::new(
                    Kind::LaneAliasesKept,
                    format!("its herdr lane names stay on record in lane_aliases.json: {e:#}"),
                )
                .task(task.id()),
            );
        }
    }

    /// Once a trial arm reaches `done`, ask whether it was the trial's last
    /// one still active — and if so, remove every arm's archive task
    /// rather than leave them for `retain.rs`'s own
    /// `housekeeping.archive_retention_days` to age out eventually.
    /// Everything else a settled trial disposes of (its worktrees,
    /// branches, panes, scratch directories, sessions and run files) is
    /// already gone by the time this runs: each arm's own `clean_up` already
    /// reclaimed its own, and [`Dispatcher::tear_down_checkout`] already
    /// drops a trial arm's branch whether or not it was ever pushed. What is left standing only for a
    /// trial is the archive copy itself, since an ordinary task's archive
    /// task is exactly the durable record cleanup means to keep.
    ///
    /// `remaining` is the queue read *after* `task`'s own file left it for
    /// the archive (see the rename above), so a sibling arm still on any
    /// active stage — including `paused` or `blocked`, per "active or paused
    /// trial tasks remain recoverable until settlement" — is read here
    /// exactly as it would be by `sweep_orphaned_branches` just above.
    fn settle_trial_if_last_arm(&self, task: &Task, remaining: &[Task], report: &mut Report) {
        let Some(trial) = task.front.trial.clone() else {
            return;
        };
        let still_active = remaining
            .iter()
            .any(|t| t.front.trial.as_deref() == Some(trial.as_str()));
        if still_active {
            return;
        }

        let Ok(entries) = std::fs::read_dir(self.repo.archive_dir()) else {
            return;
        };
        let mut removed = 0usize;
        // Held so that no index writer's stamp straddles these deletions and
        // bless them as its own; the index is left stale and rebuilds.
        let _index_guard = crate::archive_index::lock(self.repo);
        let mut source_group = trial_source_group(task);
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let Ok(arm) = Task::load(&path) else {
                continue;
            };
            if arm.front.trial.as_deref() != Some(trial.as_str()) {
                continue;
            }
            if source_group.is_empty() {
                source_group = trial_source_group(&arm);
            }
            if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        if removed == 0 {
            return;
        }

        let usage_tasks = crate::usage::trial_task_count(self.repo, &trial);
        report.actions.push(format!("trial {trial} settled"));
        report
            .actions
            .push(format!("  kept      source group {source_group}"));
        report.actions.push(format!(
            "  kept      usage rows for {usage_tasks} trial tasks"
        ));
        report.actions.push(format!(
            "  removed   {removed} tasks, worktrees and local branches"
        ));
        report.actions.push(format!(
            "  removed   {removed} panes, scratch dirs, sessions and run-file sets"
        ));
        report.actions.push(format!(
            "  read      spoolway eval --by task --trial {trial}"
        ));
    }

    /// Give back everything a task's checkout is holding: its workspace, the
    /// worktree under it, and — if its work is safe elsewhere — the local branch
    /// it was cut on. Safe is every commit on a remote, or with no remote at
    /// all, the task's base branch containing it; see
    /// [`Dispatcher::branch_keep_reason`].
    ///
    /// Called from [`Dispatcher::clean_up`], once a task has actually
    /// finished, from `discard_arm`, which tears a checkout down on purpose,
    /// and, through [`Dispatcher::tear_down_checkout_with`], from
    /// [`Dispatcher::tear_down_stopped`]. Stopping the dispatcher never
    /// reaches here any more, since [`Dispatcher::sweep_on_stop`] leaves an
    /// interrupted task's checkout exactly where it stood.
    ///
    /// `report` is where a branch kept because it is not fully pushed (or,
    /// with no remote, not yet in its base) gets named — see the comment on the delete itself, below. It is also where a
    /// worktree that could not be removed is named, in which case this returns
    /// `false` and leaves the branch alone, since git will not delete a branch
    /// that is still checked out.
    pub(crate) fn tear_down_checkout(&mut self, task: &mut Task, report: &mut Report) -> bool {
        self.tear_down_checkout_with(task, report, false)
    }

    /// [`Dispatcher::tear_down_checkout`], with `delete_branch` saying whether
    /// the task's own local branch goes whatever it holds. Unqueuing a stopped
    /// task sets it: the task is about to be queued again from scratch, and a
    /// branch left standing is what `queue add` refuses it over. It skips the
    /// push check and the dependents check, and a branch it cannot delete turns
    /// into a `false` answer, so the caller carries nothing to pending while the
    /// old branch is still there.
    fn tear_down_checkout_with(
        &mut self,
        task: &mut Task,
        report: &mut Report,
        delete_branch: bool,
    ) -> bool {
        // The checkout this task cut for itself, if it cut one. A borrowed
        // checkout is somebody else's and is never removed here, whatever else
        // happens below. Read from what was recorded when the lane was set up,
        // never probed now — a worktree we cut and one we borrowed look
        // identical from here.
        let own_checkout = match task.front.borrowed {
            true => None,
            false => task.front.worktree_path.clone(),
        };
        // The last error a removal call gave. It holds the task on its own, and
        // is named in the problem line whenever the removal is held.
        let mut removal_error: Option<anyhow::Error> = None;

        // A task an earlier release left in the shared dispatch workspace has
        // no workspace or tab of its own: both ids name ones every other
        // grouped task of every project is still using, so removing or
        // closing either would take their panes with it. Only the task's own
        // pane goes — `leave_shared_workspace` closes it — and its checkout,
        // which was cut for it alone, is removed below like any workspace-less
        // one.
        //
        // A lookup that fails is an unknown answer, not a `false`: acting on
        // `false` would run `remove_workspace` on ids that may be the shared
        // ones, which herdr refuses for want of a worktree, and the fallback
        // then closes the whole workspace. So an unknown answer is treated as
        // the shared case, and the failure is named for a person to see.
        let in_shared_workspace = match task.front.workspace_id.as_deref() {
            Some(workspace) => match self
                .mux
                .leave_shared_workspace(workspace, task.front.pane_id.as_deref())
            {
                Ok(shared) => shared,
                Err(err) => {
                    report.problems.push(
                        Problem::new(
                            Kind::WorkspaceSharedUnknown,
                            format!(
                                "could not tell whether workspace `{workspace}` is the shared \
                                 one, so it was left standing: {err:#}"
                            ),
                        )
                        .task(task.id()),
                    );
                    true
                }
            },
            None => false,
        };

        if let Some(workspace) = task
            .front
            .workspace_id
            .clone()
            .filter(|_| !in_shared_workspace)
        {
            // Which call this is matters more than it looks: one removes the
            // worktree under the workspace, and a borrowed workspace is pointed
            // at somebody's own checkout. Already gone is a fine outcome, not
            // an error.
            match task.front.borrowed {
                false => {
                    // `remove_workspace` is meant to take the worktree and the
                    // row above it in one call, and does whenever the
                    // multiplexer still holds the two together. It does not
                    // always: herdr binds a worktree to a workspace only for a
                    // workspace opened *onto* the checkout, so a row that
                    // reached the checkout any other way — an older build's
                    // resume, a row a person reopened by hand — comes back
                    // unbound and the call answers `not_linked_worktree`,
                    // removing nothing.
                    //
                    // So the answer is read rather than dropped. Dropping it is
                    // how a finished task used to leave both its worktree and a
                    // stray row standing, and both then outlived the whole run.
                    // What is left when it says no is taken apart by hand: the
                    // worktree with git, which needs no binding to remove, and
                    // then the row on its own.
                    if self.mux.remove_workspace(&workspace).is_err() {
                        if let Some(checkout) = &own_checkout {
                            removal_error = self.mux.remove_checkout(checkout).err();
                        }
                        let _ = self.mux.close_workspace(&workspace);
                    }
                }
                true => {
                    // The session may be shared with another task pointed at
                    // the very same borrowed checkout — see
                    // [`crate::mux::Mux::create_pane`] — so only this task's
                    // own tab is ours to close. Failing to close it means it
                    // was the workspace's only tab, which the multiplexer
                    // refuses to leave empty, and which means nobody else was
                    // sharing it — so the whole thing goes instead.
                    let tab_closed = task
                        .front
                        .tab_id
                        .as_deref()
                        .is_some_and(|tab| self.mux.close_tab(tab).is_ok());
                    if !tab_closed {
                        let _ = self.mux.close_workspace(&workspace);
                    }
                }
            }
        } else if let Some(checkout) = &own_checkout {
            // Nothing above took the checkout with it, and it is still
            // spoolway's own cut: the task holds a worktree with no workspace
            // of its own to go with — none recorded at all, which used to
            // leak for want of anywhere to hang the removal, or only the
            // shared one an earlier release grouped tasks into.
            removal_error = self.mux.remove_checkout(checkout).err();
        }

        // Three signs that the checkout is not gone, any one of which holds the
        // task. Git still lists a worktree on the branch. The folder is still
        // on disk, which git can leave behind after it has already dropped
        // its entry: `git worktree remove` unregisters the worktree before it
        // deletes the folder, so a read-only subdirectory fails the delete
        // with nothing listed any more. Or the last removal call gave an
        // error that no later call made good. A backend whose removal is a
        // no-op returns success without removing anything, which is why the
        // answer is read from git and the disk rather than from the calls. A
        // task that cut no checkout of its own has nothing to hold it.
        if let Some(checkout) = &own_checkout {
            // This checkout's own entry, not the branch: a person may have the
            // task's branch out in a checkout of theirs once the task's own is
            // gone, and that must not hold the task for ever.
            let still_listed = task.front.branch.as_deref().is_some_and(|branch| {
                match self.repo.worktree_for(branch) {
                    Ok(Some(listed)) => {
                        crate::platform::resolve_through_existing(&listed)
                            == crate::platform::resolve_through_existing(checkout)
                    }
                    _ => false,
                }
            });
            let still_on_disk = crate::platform::is_within(checkout, &self.repo.worktree_root())
                && checkout.exists();
            if still_listed || still_on_disk || removal_error.is_some() {
                let why = removal_error
                    .map(|e| format!(": {e:#}"))
                    .unwrap_or_default();
                report.problems.push(
                    Problem::new(
                        Kind::WorktreeRemoveFailed,
                        format!(
                            "its worktree {} could not be removed{why}. to do it by hand, run \
                             `{}`",
                            checkout.display(),
                            crate::mux::remove_by_hand_command(&self.repo.root, checkout)
                        ),
                    )
                    .task(task.id()),
                );
                return false;
            }
        }

        self.reclaim_scratch(task.id());

        // Only a branch spoolway made is spoolway's to delete, and only here,
        // where it was cut. A borrowed checkout's branch was cut by a person
        // and is theirs to remove — a closeout's `branch:` is the plan branch
        // it merged, and deleting that out from under whoever has it checked
        // out would be its own bug.
        //
        // Local only. The published branch belongs to the forge, which deletes
        // a merged pull request's head branch itself if the project asked it
        // to — a repository setting, and not something to reimplement one
        // `git push --delete` at a time. Under `person` the pull request may
        // still be open here, and deleting its branch would close it.
        // Something queued, or waiting in `pending/` to be queued again, still
        // has to be cut from this branch — see
        // `Dispatcher::branch_still_needed`. Deleting it now would leave that
        // dependent with nothing to start from;
        // `Dispatcher::sweep_orphaned_branches` is what frees it later, once
        // the last such task has been cut.
        let depended_on = self.branch_still_needed(task.id());
        let made_its_branch = !task.front.borrowed && (delete_branch || !depended_on);
        if let Some(branch) = task.front.branch.clone().filter(|_| made_its_branch) {
            // `-D` rather than `-d`: the branch may have been squash-merged, so
            // git considers it "not fully merged" even though its content is in
            // — and under `person` it may not be merged at all yet, which is
            // the deal that mode signs. That same squash-merge is why git's own
            // "is this merged" check cannot stand in for the question asked
            // here either: the branch is asked directly whether every commit
            // on it is reachable from some remote-tracking ref. With no
            // remote the question is ancestry in the task's base branch, so a
            // squash-merged branch reads as unmerged there and is kept, on the
            // safe side. A `handover` that never ran, or a push that failed
            // silently, is otherwise the last thing that happens to a
            // finished task being the deletion of the only copy of its work —
            // which is exactly how one task lost twelve commits to this path.
            //
            // A trial arm is exempt from that protection: its comparison is
            // already banked in the usage ledger by the time it reaches here
            // (see `Dispatcher::record_usage`, called above), so an unpushed
            // branch is not the only copy of anything worth keeping — it is
            // exactly the debris the trial boundary exists to remove.
            //
            // A branch that was never made is neither kept nor deleted:
            // `queue add` stamps `task/<id>` on a task before anything is cut,
            // so a task unqueued before its worktree existed still names one.
            // Reporting that as kept would send a person to rename or delete
            // a branch that is not there. Any ref git cannot resolve counts
            // as absent, since git could neither keep nor delete it; a branch
            // that resolves but whose push state cannot be read still takes
            // the keep path in `branch_keep_reason`.
            if self
                .repo
                .git(&[
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ])
                .is_err()
            {
                // Nothing to delete and nothing to keep.
            } else if delete_branch {
                if let Err(e) = self.repo.git(&["branch", "-D", &branch]) {
                    report.problems.push(
                        Problem::new(
                            Kind::GitBranchUndeletable,
                            format!(
                                "could not delete branch `{branch}`: {e:#}. it may be checked \
                                 out in another worktree; to do it by hand, run \
                                 `git branch -D {branch}`"
                            ),
                        )
                        .task(task.id()),
                    );
                    return false;
                }
            } else if task.front.trial.is_some() {
                if let Err(e) = self.repo.git(&["branch", "-D", &branch]) {
                    report.problems.push(branch_left(task.id(), &branch, &e));
                }
            } else if let Some(why) = self.branch_keep_reason(&branch, task.front.base.as_deref()) {
                report.problems.push(
                    Problem::new(
                        Kind::GitBranchKept,
                        format!("kept branch `{branch}` — {why}"),
                    )
                    .task(task.id()),
                );
            } else if let Err(e) = self.repo.git(&["branch", "-D", &branch]) {
                report.problems.push(branch_left(task.id(), &branch, &e));
            }
        }
        true
    }

    /// Park the task on `blocked`, because cleanup found something it must not
    /// tear down over. A plain resume sends it back to `done`, where only
    /// cleanup is left: the hold sets `cleanup_hold` for that.
    /// `blocked_from` records [`crate::commands::resume_target`]'s answer, the
    /// step the task last reported from or the pipeline's entry when the steps
    /// that carried it to `done` were commands, which report nothing. It is
    /// what the unblocker's brief names and what `--stage` can send back to.
    /// The log line goes in the status log and `reason` is the stage change's
    /// own.
    ///
    /// An unattended run that already sent an unblocker for this same `reason`
    /// parks the task on `paused` instead, and the answer is `true`: another
    /// unblocker would pass without fixing the git state and cleanup would
    /// hold again, every lap. `log` is the status line for a hold on
    /// `blocked`. The park writes "<id>: parked at paused — <reason>" with
    /// `advice`, what a person does about it, indented beneath.
    ///
    /// `earlier` is text an open `## Blocker` line of an earlier hold for the
    /// same fault holds, when that hold's reason is not `reason` itself: the
    /// second meeting with a held tip reads differently from the first, since
    /// the worktree is no longer off its branch. It counts as a repeat of
    /// that hold, with the same rule as for `reason`.
    fn hold_before_cleanup(
        &self,
        task: &mut Task,
        log: &str,
        advice: &str,
        reason: &str,
        earlier: Option<&str>,
    ) -> Result<bool> {
        let back = self
            .pipelines
            .for_task(task)
            .ok()
            .map(|pipeline| crate::commands::resume_target(task, pipeline))
            .or_else(|| task.front.last_report.as_ref().map(|r| r.step.clone()))
            .unwrap_or_else(|| task.stage().to_string());
        crate::commands::set_blocked_from(task, &back);
        // A pass from `blocked` that came here left no `blocked_from`
        // and a `last_report` filed from `blocked`, which `back` can
        // only answer with the pipeline's entry. It kept the step it
        // stood in for. A `last_report` from any other step makes
        // `back` the right answer, and a leftover record is dropped.
        let stopped = task.front.unblocked_from.take();
        if task
            .front
            .last_report
            .as_ref()
            .is_some_and(|r| r.step == crate::pipeline::BLOCKED)
            && stopped.is_some()
        {
            task.front.blocked_from = stopped;
        }
        task.front.cleanup_hold = true;
        let pipeline = self.pipelines.for_task(task).ok();
        let earlier_open = earlier.is_some_and(|text| task.blocker_open_mentions(text));
        let parked = crate::commands::cleanup_hold_repeated(task, pipeline, reason)
            || (earlier_open
                && pipeline.is_some_and(crate::pipeline::Pipeline::blocked_is_staffed));
        if parked {
            crate::commands::park_repeated_hold(task, &back);
            // The board's task panel counts this line as a pause by its
            // shape — see `moved_to` in `crate::status` — so a change to it
            // changes that count.
            let entry = format!(
                "{}: parked at `{}` — {reason}\n  {advice}",
                task.id(),
                crate::pipeline::PAUSED,
            );
            task.set_stage_with_entry(crate::pipeline::PAUSED, &entry);
        } else {
            task.log_status(log);
            task.set_stage(crate::pipeline::BLOCKED, Some(reason));
        }
        task.save()?;
        Ok(parked)
    }

    /// Whether an earlier pass of this task's life began removing its checkout.
    /// The marker holds the run it was written for, so one left behind by an
    /// earlier life of a task with the same id does not count.
    fn removal_began(&self, task: &Task) -> bool {
        std::fs::read_to_string(removal_marker(self.repo, task.id()))
            .is_ok_and(|written| written == task.front.run.as_deref().unwrap_or_default())
    }

    /// Record that the removal is about to begin. Refusing to go on without it
    /// is the point: with no marker a kill mid-removal would be committed as
    /// the task's work on the next pass.
    fn mark_removal(&self, task: &Task) -> Result<()> {
        let task_id = task.id();
        let marker = removal_marker(self.repo, task_id);
        if let Some(dir) = marker.parent() {
            std::fs::create_dir_all(dir).with_context(|| {
                format!(
                    "{task_id}: could not create {}, which cleanup needs to remember a half-done worktree removal; check the project home is writable",
                    dir.display()
                )
            })?;
        }
        std::fs::write(&marker, task.front.run.as_deref().unwrap_or_default()).with_context(|| {
            format!(
                "{task_id}: could not write {}, which cleanup needs to remember a half-done worktree removal; check the project home is writable",
                marker.display()
            )
        })
    }

    /// Why `branch` must be kept, or `None` when it may be deleted. The answer
    /// is the tail of the problem line, so a person reads what to do about it.
    ///
    /// With a remote, a branch may go once every commit reachable from it is
    /// also reachable from some remote-tracking ref — not necessarily the
    /// same-named upstream, just some `refs/remotes/*` ref, the way
    /// `sweep_orphaned_branches` below reads the same question for a branch
    /// this check already kept.
    ///
    /// Without one, `--remotes` matches nothing, so every commit would read as
    /// unpushed and the advice to push it could not be followed. The question
    /// becomes whether `base`, the branch the task was meant to land on,
    /// already contains the branch. Deleting an unmerged branch there would
    /// destroy the only copy of the work. A merge into `base` is the one way
    /// such a project ever has a second copy, and once it has happened the
    /// branch is debris, so a local-only project keeps only unmerged branches.
    /// That is plain ancestry, so a branch squash-merged into `base` reads as
    /// unmerged and is kept, on the safe side. A task with no recorded `base`,
    /// or one that no longer resolves, cannot be shown merged anywhere and is
    /// kept, with a line of its own for each.
    ///
    /// A git failure otherwise — no such branch, a corrupt ref — reads as
    /// "not safe" rather than propagating: this gates whether the only copy of
    /// a task's work gets deleted, so the safe side of any doubt is to keep it.
    fn branch_keep_reason(&self, branch: &str, base: Option<&str>) -> Option<String> {
        if !self.repo.has_remote() {
            return match base {
                // A base that is gone makes `merge-base` fail the same way an
                // unmerged branch does, and "`<base>` does not contain it"
                // would send a person to merge into a branch that is not there.
                Some(base)
                    if self
                        .repo
                        .git(&[
                            "rev-parse",
                            "--verify",
                            "--quiet",
                            &format!("{base}^{{commit}}"),
                        ])
                        .is_err() =>
                {
                    Some(format!(
                        "this repo has no remote, and its base `{base}` no longer exists"
                    ))
                }
                Some(base)
                    if self
                        .repo
                        .git(&["merge-base", "--is-ancestor", branch, base])
                        .is_ok() =>
                {
                    None
                }
                Some(base) => Some(format!(
                    "this repo has no remote, and `{base}` does not contain it yet"
                )),
                None => Some(
                    "this repo has no remote, and the task names no base branch to have \
                     merged it"
                        .to_string(),
                ),
            };
        }
        match self.repo.git(&["rev-list", branch, "--not", "--remotes"]) {
            Ok(unpushed) if unpushed.trim().is_empty() => None,
            _ => Some("it has commits no remote has".to_string()),
        }
    }

    /// Whether some task still in the queue, or waiting in `pending/`, names
    /// `id` in its own `depends_on` — the branch `id` was cut on is what that
    /// task's own worktree still has to be cut from, whatever stage `id`
    /// itself is on.
    fn branch_still_needed(&self, id: &str) -> bool {
        let queued = self.repo.tasks().unwrap_or_default();
        self.names_as_dependency(id, &queued, self.pending_drafts().as_deref())
    }

    /// Every draft waiting in `pending/`, or `None` when the folder cannot be
    /// read.
    ///
    /// `queue unqueue` moves a stopped task and every later task of its group
    /// here, and queueing one again cuts it from its first dependency's
    /// branch. That branch has to survive the wait, or `queue add` is refused
    /// for want of it. The folder is read fresh on every call, so deleting a
    /// draft frees the branch on the next sweep. A draft that will not parse
    /// is skipped — see [`crate::task::load_dir`] — rather than stopping the
    /// sweep.
    fn pending_drafts(&self) -> Option<Vec<Task>> {
        crate::task::load_dir(&self.repo.pending_dir())
            .ok()
            .map(|(drafts, _)| drafts)
    }

    /// Whether any of `queued`, or any of the `pending` drafts, lists `id` in
    /// its `depends_on`.
    ///
    /// `pending` of `None` — the folder could not be read — answers yes: a
    /// draft that cannot be seen may be the one that needs the branch, and
    /// deleting it is the one mistake that cannot be taken back.
    fn names_as_dependency(&self, id: &str, queued: &[Task], pending: Option<&[Task]>) -> bool {
        let names = |t: &Task| t.front.depends_on.iter().any(|dep| dep == id);
        queued.iter().any(names) || pending.is_none_or(|drafts| drafts.iter().any(names))
    }

    /// Delete every local `task/…` branch whose task has already finished —
    /// there is no `<id>.md` left in the queue — and that nothing still
    /// queued or pending names in `depends_on` any more. The branch is
    /// `task/<id>`, or `task/<slug>-<id>` when `issue_tracking.key_in_names`
    /// prefixed it; either way the owning task is found by an exact match
    /// against its recorded `branch:` field — see [`task_for_branch`] — not
    /// by taking the branch name apart.
    ///
    /// Reaching `done` retains a depended-on branch rather than deleting it,
    /// and nothing revisits that task once its file has moved to the
    /// archive — so the branch is only ever freed by *another* task's own
    /// cleanup finding it now unneeded. Cheap enough to run on every cleanup
    /// rather than tracked separately: one `for-each-ref`, one read of
    /// `pending/`, and a scan of the tasks already in hand.
    ///
    /// The same check `tear_down_checkout` used to spare this branch in the
    /// first place is asked again here, for the same reason: nothing about
    /// becoming orphaned makes an unpushed commit any less the only copy of
    /// the work it holds. Once it is pushed — or, with no remote, once its
    /// base branch contains it — this is what frees it; nothing re-visits an
    /// archived task's own cleanup to do it there.
    pub(super) fn sweep_orphaned_branches(&mut self, tasks: &[Task], report: &mut Report) {
        let Ok(listing) = self.repo.git(&[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads/task",
        ]) else {
            return;
        };
        // Read once, so every branch in this sweep sees the same drafts.
        let pending = self.pending_drafts();
        for branch in listing.lines() {
            // The task that recorded this exact branch, if any is still on
            // disk. A branch no queue or archive task claims — its task swept
            // from the archive by `housekeeping.archive_retention_days`, say —
            // is left alone.
            let Some(owner) = task_for_branch(self.repo, branch) else {
                continue;
            };
            let id = owner.id();
            // Still in the queue: this task owns its branch until it reaches
            // `done` itself, whatever else is going on around it.
            if self.repo.queue_dir().join(format!("{id}.md")).exists() {
                continue;
            }
            // Something still queued, or waiting in `pending/` to be queued
            // again, has not been cut from it yet.
            if self.names_as_dependency(id, tasks, pending.as_deref()) {
                continue;
            }
            // Only a branch spoolway made, for a task that actually
            // finished, is spoolway's to delete — the archived record is the
            // only place `borrowed` is still readable once the task's file
            // has moved, and `task_for_branch` found `owner` there.
            if owner.front.borrowed {
                continue;
            }
            // The same trial exemption `tear_down_checkout` applies
            // immediately: a trial arm's own branch is never the only copy
            // of anything, whether it is freed the moment its own task
            // archives or, as here, only once a dependent still queued at
            // that moment has finished with it too.
            if owner.front.trial.is_none()
                && self
                    .branch_keep_reason(branch, owner.front.base.as_deref())
                    .is_some()
            {
                continue;
            }
            // The listing above just named this branch, so a refusal here is
            // git's and not a branch already gone. This delete is the only
            // thing that ever frees it, so a refusal is said.
            if let Err(e) = self.repo.git(&["branch", "-D", branch]) {
                report.problems.push(branch_left(id, branch, &e));
            }
        }
    }

    /// Take back the scratch directory a step allowed to `rebase` was given.
    ///
    /// A rebase there is done in a worktree of its own, on a branch of its own,
    /// and both are registered in the repo the lane borrowed them from — so
    /// leaving them behind litters someone's branch list with one `-rebase`
    /// entry per task, forever. Only worktrees inside *this task's* scratch
    /// directory are removed.
    ///
    /// A branch those worktrees had checked out is deleted only when it was
    /// made after the scratch directory was first given to the lane. The
    /// directory carries a record of the branches that existed then (see
    /// [`record_prior_branches`]), and a branch on that record is a person's,
    /// whatever a lane did with it since: it stays, with every commit on it.
    /// A directory with no record, such as one a run made before records
    /// existed, keeps every branch, because there is no way to tell which of
    /// them the lane made.
    pub(crate) fn reclaim_scratch(&self, task_id: &str) {
        let scratch = self.repo.scratch_dir().join(task_id);
        if !scratch.exists() {
            return;
        }

        // Canonicalised once, ahead of the loop: `path` below is whatever git
        // registered for the worktree, which need not be spelled the same
        // way `scratch` is here — a symlink in the temp root a scratch
        // directory sits under is enough to make `starts_with` miss a real
        // match. A miss used to fall through silently to `remove_dir_all`
        // below, which deletes the worktree's checkout without ever telling
        // git to let go of it first — no `worktree remove`, so no `branch
        // -D` either, and the branch this function exists to clean up is
        // left behind, exactly the litter its own doc comment describes.
        let canonical_scratch = scratch.comparable();
        let prior = prior_branches(&scratch);

        let listing = self
            .repo
            .git(&["worktree", "list", "--porcelain"])
            .unwrap_or_default();

        let mut path: Option<&str> = None;
        for line in listing.lines() {
            if let Some(rest) = line.strip_prefix("worktree ") {
                path = Some(rest);
            } else if let Some(reference) = line.strip_prefix("branch ") {
                // `canonicalize` fails on a worktree whose checkout git still
                // lists but whose directory is already gone — the exact
                // "prunable" case this function exists to clean up after.
                // Falling back to `false` there, the way a first pass at this
                // fix did, refuses the match and leaves the branch behind
                // just as the uncanonicalised comparison this replaced did
                // for a symlinked path; falling back to the raw path instead
                // keeps a removed checkout matching, the same as
                // `canonical_scratch` above already falls back for `scratch`
                // itself.
                let inside = path
                    .map(|p| Path::new(p).comparable().starts_with(&canonical_scratch))
                    .unwrap_or(false);
                if !inside {
                    continue;
                }
                let branch = reference.trim_start_matches("refs/heads/");
                if let Some(p) = path {
                    let _ = self.repo.git(&["worktree", "remove", "--force", p]);
                }
                // Without a record every branch is kept: deleting one a
                // person made leaves its commits reachable from nothing.
                if prior.as_ref().is_some_and(|set| !set.contains(branch)) {
                    let _ = self.repo.git(&["branch", "-D", branch]);
                }
            }
        }

        let _ = std::fs::remove_dir_all(&scratch);
        let _ = self.repo.git(&["worktree", "prune"]);
    }

    /// Settle the books on what the run was still holding, because it is
    /// stopping — without touching any of it.
    ///
    /// A task that reached `done` tore its own checkout down already, so what
    /// is left here is whatever was still in flight when the run stopped. None
    /// of it is removed: no worktree, no workspace, no pane, no tab. The task
    /// stays exactly on the stage it was mid-step on, its checkout stays where
    /// it was cut, and its lane — agent and any `background: true` command
    /// alike — is left running, whatever backend it runs under. There is
    /// nothing here for the next run to resume *into*; it is already sitting
    /// in it.
    ///
    /// Two things still have to happen before the process exits, because they
    /// are not the checkout's to carry and nothing else will ever bank them
    /// for this turn. The lane's spend is banked, because an interrupted lane
    /// spent exactly as many tokens as one that finished and they would
    /// otherwise leave the accounting entirely. And the launch counter is
    /// forgiven — see [`Task::launch_landed`] — because the launch it counted
    /// is the one still running: without this, a task whose lane survives the
    /// stop is `blocked` the moment the next run starts, on a launch that
    /// never actually failed.
    ///
    /// **A task parked in front of a person** — `paused`, or `blocked` with
    /// nobody staffed to answer it — **is skipped outright.** Nothing about it
    /// is running, so there is nothing here to bank or forgive; see
    /// [`Dispatcher::parked_for_a_person`].
    pub fn sweep_on_stop(&mut self, report: &mut Report) -> Result<()> {
        let mut tasks = self.repo.tasks()?;
        let mut left_standing = 0usize;

        for task in &mut tasks {
            if self.parked_for_a_person(task) {
                continue;
            }
            if task.front.workspace_id.is_none() && task.front.worktree_path.is_none() {
                continue;
            }

            // `record_usage` reads the task for the plan and the step's own
            // verdict, and the step is the stage this task is still sitting on.
            let step_id = task.stage().to_string();
            let name = lane_name(&step_id, task);
            // Read rather than removed: the lane this record tracks is left
            // running, so its bookkeeping — `reminded_at` and the rest of
            // what the reminder loop reads — has to survive into the next
            // dispatcher's own `self.lanes`, the same as everything
            // `save_lane_records` below carries across for a lane nobody
            // touched at all this pass. `readopted` covers the one case a
            // plain lookup cannot: this stop's own dispatcher may itself be a
            // restart of one that died mid-pass, in which case `self.lanes`
            // never had this lane's record to begin with — see
            // `LaneRecord::readopted`. `record_usage` is a safe no-op either
            // way, on the blank session a lane the ledger has genuinely never
            // heard from still gets.
            let ledger = self.ledger();
            let record =
                self.lanes.get(&name).cloned().unwrap_or_else(|| {
                    LaneRecord::readopted(self.repo, &name, now_secs(), &ledger)
                });
            let pipeline = self
                .pipelines
                .for_task(task)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            let banked = self.record_usage(&record, task.id(), &step_id, Some(task), &pipeline);
            // The record above is a clone; the one still in `self.lanes`
            // under `name` is what `save_lane_records` below actually
            // writes out, and its `busy_s` has to be zeroed the same way
            // `Dispatcher::hold_for_block` zeroes its own kept record — or
            // this stop persists the busy time just banked straight back to
            // disk, and the next dispatcher banks it a second time once this
            // lane, left running, finally settles. Only on `true`: a call
            // that banked nothing must leave the accrued time standing.
            if banked && let Some(record) = self.lanes.get_mut(&name) {
                record.clear_busy_s();
            }

            // Under the task's own lock, and against a fresh read rather
            // than the copy taken at the top: the lane this forgives is
            // still running, and a stop is exactly the moment its own
            // `spoolway report` can land — `record_usage` above harvests a
            // whole transcript first, which is long enough for one to. The
            // same reload `persist_task` does in `src/dispatch.rs`, so a
            // report that landed in between is what gets written back, with
            // the forgiveness applied on top of it rather than instead.
            let lock = crate::lock::TaskLock::acquire(&self.repo.task_lock_file(task.id()));
            if lock.is_err() {
                crate::problem_log::append(
                    self.repo,
                    &Problem::new(
                        Kind::LockTaskHeld,
                        "task lock still held, saving without it",
                    )
                    .task(task.id()),
                );
            }
            let mut fresh = Task::load(&task.path).unwrap_or_else(|_| task.clone());
            fresh.launch_landed();
            fresh.save()?;
            drop(lock);
            // Only a lane `lanes.json` records is standing. A task that holds
            // a worktree between steps has nothing running, and counting it
            // told a person lanes were left when none were.
            if self.lanes.contains_key(&name) {
                left_standing += 1;
            }
        }

        // Whatever this pass banked, or any other lane's own bookkeeping —
        // untouched above — is what the next dispatcher reads. Nothing else
        // writes this file on this path: a stop happens between passes, and
        // `pass` is what ordinarily saves it.
        save_lane_records(self.repo, &self.lanes)?;

        if left_standing > 0 {
            report.actions.push(format!(
                "stopping: {left_standing} lane(s) left standing — their worktrees, panes \
                 and agents are where they were"
            ));
        }

        Ok(())
    }

    /// Tear down a task that stopped partway, the way [`Dispatcher::clean_up`]
    /// tears down a finished one, and report whether it is gone: every lane it
    /// ran is stopped and its spend banked, its background runs and panes end,
    /// the worktree and `task/<id>` come down and its run files and session
    /// homes are reclaimed. This is what unqueuing a paused, blocked or
    /// hook-failed task runs.
    ///
    /// `lanes` must be only lanes this project owns, see
    /// [`crate::dispatch::owns_cwd`]: the multiplexer is shared, and another
    /// project's session can carry the same `<task> · <step>` name. Stopping
    /// it would kill their agent and bank its spend into this project's
    /// ledger.
    ///
    /// It leaves out what only a finished task has: no commit first, because
    /// the work is thrown away on purpose; no removal marker, because nothing
    /// half-removed is ever committed; and no archive, handover copy, patch or
    /// trial settling. The branch goes whatever it holds, see
    /// [`Dispatcher::tear_down_checkout_with`]. A checkout the task borrowed is
    /// left standing, as `clean_up` leaves it.
    ///
    /// `false` leaves the task file untouched and names why in `report`. The
    /// run files and session homes are then kept too, so the same unqueue can
    /// be run again once a person has cleared what was in the way.
    pub(crate) fn tear_down_stopped(
        &mut self,
        task: &mut Task,
        lanes: &[Lane],
        report: &mut Report,
    ) -> bool {
        let pipeline = self
            .pipelines
            .for_task(task)
            .map(|p| p.name.clone())
            .unwrap_or_default();

        // Every lane the task has run, the finished ones kept open beside the
        // one on its current step. Each is banked under its own step, not the
        // stage the task is sitting on, as `clean_up` banks them.
        let step_ids = self.pipelines.all_step_ids();
        for lane in lanes {
            let Some((step_id, _)) = crate::mux::parse_lane_name(&lane.name, &step_ids) else {
                continue;
            };
            if !crate::mux::lane_of_task(&lane.name, task) {
                continue;
            }
            self.stop_and_bank(task, step_id, lane, &pipeline);
        }

        // A background command and the pane a failed run left standing both
        // belong to the checkout about to be removed.
        let runs = crate::command_step::Runs::new(&self.repo.commands_dir());
        for key in runs.keys_for_task(task.id()) {
            if let Some(pane) = runs.pane(&key) {
                let _ = self.mux.close_pane(&pane);
                runs.forget_pane(&key);
            }
            runs.stop(&key);
        }
        // A hook run still going is stopped now, while its pid file is on
        // disk to find it by. Reclaiming the files first would leave the
        // process running, and it would write its exit code back after the
        // task is queued again for the gate to read as the next run's answer.
        crate::tracking::stop(self.repo, task.id());

        // A worktree cut that is still going is writing that checkout too.
        if let Err(e) = crate::cut::stop_and_reclaim(
            self.repo,
            task.id(),
            "run the unqueue again once it has stopped",
        ) {
            report
                .problems
                .push(Problem::new(Kind::TeardownStopFailed, format!("{e:#}")).task(task.id()));
            return false;
        }

        if !self.tear_down_checkout_with(task, report, true) {
            return false;
        }

        runs.reclaim_task(task.id());
        crate::tracking::reclaim(self.repo, task.id());
        self.forget_lane_names(task, report);

        // The session homes hold a copied `auth.json` that would outlive every
        // credential rotation, so they go with the task as they do at `done`.
        self.reclaim_freed_session_homes(task.id());
        let stale: Vec<String> = self
            .lanes
            .keys()
            .filter(|name| crate::mux::lane_of_task(name, task))
            .cloned()
            .collect();
        for name in stale {
            if let Some(record) = self.lanes.remove(&name) {
                record.reclaim_session_home();
            }
        }
        // With no dispatcher running, no pass follows an unqueue to write the
        // records back, so they are saved here. A running dispatcher prunes
        // its own copy on its next pass once the task has left the queue.
        // Left on disk, the task's old records would outlive it, and
        // `prune_stale_lane_records` keeps them once the same id is queued
        // again, so the new run would start beside the old run's records.
        if let Err(e) = save_lane_records(self.repo, &self.lanes) {
            report.problems.push(
                Problem::new(
                    Kind::LanesWriteFailed,
                    format!("could not save the lane records after the teardown: {e:#}"),
                )
                .task(task.id()),
            );
        }
        true
    }

    /// Take one trial arm apart, with none of the care [`Dispatcher::clean_up`]
    /// takes over a finished task's work.
    ///
    /// The difference is the whole point of a discard. `clean_up` commits what
    /// a worktree still holds, and holds the task at `blocked` rather than
    /// tearing the worktree down when it cannot — a finished task's
    /// uncommitted work is work. A discarded trial arm's is not: the arm is a
    /// throwaway copy of somebody else's task, and the answer it was run to
    /// produce is already in the usage ledger, which this never touches. So
    /// nothing here commits, nothing here can refuse, and the branch goes
    /// whether or not a remote ever saw it — the same exemption
    /// [`Dispatcher::tear_down_checkout`] already makes for a trial arm that
    /// settles the ordinary way.
    ///
    /// What it does keep is the arm's spend. The lane is killed mid-turn, and
    /// those tokens were spent exactly as much as a finished lane's, so they
    /// are banked before the session home that holds the transcript is
    /// reclaimed. `record_usage` diffs against what the ledger already holds,
    /// so a dispatcher that banks the same lane later still writes nothing
    /// twice.
    pub(super) fn discard_arm(&mut self, task: &mut Task, lanes: &[Lane], report: &mut Report) {
        let pipeline = self
            .pipelines
            .for_task(task)
            .map(|p| p.name.clone())
            .unwrap_or_default();

        // Every lane the arm has run, the finished ones kept open beside the
        // one on its current step. Each is banked under its own step, not the
        // stage the arm is sitting on, and its pane is stopped.
        let step_ids = self.pipelines.all_step_ids();
        for lane in lanes {
            let Some((step_id, _)) = crate::mux::parse_lane_name(&lane.name, &step_ids) else {
                continue;
            };
            if !crate::mux::lane_of_task(&lane.name, task) {
                continue;
            }
            let name = lane.name.clone();
            let ledger = self.ledger();
            let record =
                self.lanes.get(&name).cloned().unwrap_or_else(|| {
                    LaneRecord::readopted(self.repo, &name, now_secs(), &ledger)
                });
            let banked = self.record_usage(&record, task.id(), step_id, Some(task), &pipeline);
            // Same reset `sweep_on_stop` makes on its own kept record — the
            // stale-record sweep below removes this one before the function
            // returns, so nothing persists it either way today, but the
            // contract `busy_s`'s own doc states is "the caller that keeps
            // its record zeroes this on `true`", not "unless something else
            // happens to clean it up two calls later".
            if banked && let Some(record) = self.lanes.get_mut(&name) {
                record.clear_busy_s();
            }
            let _ = self.mux.stop_lane(&lane.name, &lane.pane_id);
        }

        // A background command step left running is running inside the
        // worktree about to be removed, and a pane a failed run left standing
        // has no later arrival to replace it — both go, exactly as they do
        // when an ordinary task cleans up.
        let runs = crate::command_step::Runs::new(&self.repo.commands_dir());
        for key in runs.keys_for_task(task.id()) {
            if let Some(pane) = runs.pane(&key) {
                let _ = self.mux.close_pane(&pane);
                runs.forget_pane(&key);
            }
            runs.stop(&key);
        }

        // A worktree cut that is still going is a run of the same kind, and
        // it is writing the checkout about to be removed.
        if let Err(e) = crate::cut::stop_and_reclaim(
            self.repo,
            task.id(),
            "carry on, because the arm is discarded either way",
        ) {
            report
                .problems
                .push(Problem::new(Kind::TeardownStopFailed, format!("{e:#}")).task(task.id()));
        }

        self.tear_down_checkout(task, report);

        // `tear_down_checkout` retains a branch that something still queued
        // or pending names in its own `depends_on` — and inside a trial that
        // dependent is a sibling arm being discarded in the same breath, so
        // the reason to keep it is gone before the call even returns. Nothing
        // else will free it either: `sweep_orphaned_branches` finds a
        // branch's owner by reading the task that recorded it, and a discard
        // has just removed that task. So the arm's own branch goes here, directly.
        // A branch `tear_down_checkout` already took is gone, and deleting it
        // again would be a git failure and nothing more, so only a branch
        // that still exists is deleted, and only its refusal is said.
        if let Some(branch) = task.front.branch.clone().filter(|_| !task.front.borrowed) {
            let still_there = self
                .repo
                .git(&[
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ])
                .is_ok();
            // `tear_down_checkout` deletes a trial arm's branch itself when no
            // sibling holds it, and says so when git refuses. Trying again
            // would be refused the same way and say it twice.
            let said = report.problems.iter().any(|p| {
                p.kind() == Kind::GitBranchLeft
                    && p.fields()
                        .iter()
                        .any(|(k, v)| k == "branch" && *v == branch)
            });
            if still_there
                && !said
                && let Err(e) = self.repo.git(&["branch", "-D", &branch])
            {
                report.problems.push(branch_left(task.id(), &branch, &e));
            }
        }

        runs.reclaim_task(task.id());
        crate::tracking::reclaim(self.repo, task.id());
        self.forget_lane_names(task, report);

        // Every session home this arm was ever given, not just the lane
        // banked above: a copied `auth.json` under one outlives every
        // credential rotation otherwise (review finding 63).
        self.reclaim_freed_session_homes(task.id());
        let stale: Vec<String> = self
            .lanes
            .keys()
            .filter(|name| crate::mux::lane_of_task(name, task))
            .cloned()
            .collect();
        for name in stale {
            if let Some(record) = self.lanes.remove(&name) {
                record.reclaim_session_home();
            }
        }
    }
}

impl Dispatcher<'_> {
    /// Remove the session homes of this task's lanes that no record in
    /// `self.lanes` names any more.
    ///
    /// A headless lane's record is dropped the moment its step finishes, so
    /// the records alone miss every lane that already ended. Every home
    /// carries the project and task it was made for, which finds even a lane
    /// that died before writing a transcript. The usage ledger covers homes
    /// made before they were marked: every session a lane of this task ran
    /// under was banked there with its kind. It is read fresh, as the cached
    /// copy may predate lines banked earlier in this pass. The caller calls
    /// this once the task's lanes are stopped, so none of these homes is still
    /// in use.
    fn reclaim_freed_session_homes(&self, task_id: &str) {
        crate::agent::reclaim_task_session_homes(self.repo.home(), task_id);
        for entry in crate::usage::read(self.repo).unwrap_or_default() {
            if entry.task == task_id
                && !entry.session.is_empty()
                && let Some(home) = crate::agent::session_home(&entry.kind, &entry.session)
            {
                let _ = std::fs::remove_dir_all(home);
            }
        }
    }
}

/// The `conflicts` and `pull req` lines `spoolway stack` printed for `task`,
/// read from its command-step logs, each as a `- ` bullet line.
///
/// Matched on the label `stack` prints each under (`report_line` in
/// `commands/stack.rs`), whichever step's log holds it, since the step's id is
/// the pipeline's to name. The `.prev.log` of an earlier attempt is skipped:
/// the run after it is the one whose pull request stands. Empty when no run
/// printed either, which is every task whose pipeline has no handover.
fn handover_summary(commands_dir: &Path, task: &str) -> String {
    let prefix = format!("{task} · ");
    let Ok(entries) = std::fs::read_dir(commands_dir) else {
        return String::new();
    };
    let mut logs: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.starts_with(&prefix) && n.ends_with(".log") && !n.ends_with(".prev.log")
            })
        })
        .collect();
    logs.sort();
    let mut out = String::new();
    for path in logs {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with("conflicts ") || line.starts_with("pull req ") {
                out.push_str(&format!("- {line}\n"));
            }
        }
    }
    out
}

/// The task that recorded `branch` as its own `branch:` — matched exactly,
/// not by taking the branch name apart. `queue add` stamps `task/<id>`, or
/// `task/<slug>-<id>` when `issue_tracking.key_in_names` prefixed it, and the
/// slug is opaque, so its length cannot be read back out of the branch. This
/// walks candidate ids by dropping one leading `<segment>-` at a time, but
/// accepts a candidate only when the task file it names records this exact
/// branch — so `task/proj-old-auth-01` resolves to `auth-01` (slug
/// `proj-old`) and never to a real `old-auth-01` whose own branch is
/// something else.
///
/// The queue is searched before the archive, so a task still in flight
/// returns its live record. A task file that records no `branch:` at all — a
/// hand-dropped one that never passed `queue add` — matches only the bare
/// `task/<id>` its id implies, never a prefixed branch. `None` when no task
/// on disk claims the branch — its task swept from the archive by
/// `housekeeping.archive_retention_days`, say — which the sweep then leaves
/// alone.
fn task_for_branch(repo: &crate::repo::Repo, branch: &str) -> Option<Task> {
    let mut candidate = branch.strip_prefix("task/")?;
    loop {
        for dir in [repo.queue_dir(), repo.archive_dir()] {
            if let Ok(task) = Task::load(&dir.join(format!("{candidate}.md"))) {
                let claims = match task.front.branch.as_deref() {
                    Some(recorded) => recorded == branch,
                    None => branch == crate::task::default_branch(candidate),
                };
                if claims {
                    return Some(task);
                }
            }
        }
        match candidate.split_once('-') {
            Some((_, tail)) if !tail.is_empty() => candidate = tail,
            _ => return None,
        }
    }
}

/// The group a trial arm was forked from, as a settle or discard report
/// names it. An arm runs in `<group>-<pipeline>`, so its own `group:` is
/// its copy's, not the group a person tried; `trial_group` names that. An
/// arm minted before `trial_group` existed ran in the source group itself,
/// so its `group:` is still the right answer there. Empty when neither is
/// set, which the reports read as nothing to name.
fn trial_source_group(arm: &Task) -> String {
    arm.front
        .trial_group
        .clone()
        .or_else(|| arm.front.group.clone())
        .unwrap_or_default()
}

/// Every task that belongs to `trial`, wherever it is sitting.
///
/// Read straight off the three directories rather than through
/// [`crate::repo::Repo::tasks`], which only ever reads the queue: a discard
/// has to reach a pending arm nobody dispatched and an archived arm that
/// already settled as well as the live ones. A task that will not parse
/// is skipped rather than guessed at — it carries no readable `trial:`, so
/// nothing here can claim it belongs to this trial.
///
/// Matching is on `trial:` alone, which is the whole safety argument for
/// this command: the source group's own tasks never carry one, so a
/// discard cannot reach them however the arms were named.
fn trial_arms(repo: &crate::repo::Repo, trial: &str) -> Vec<Task> {
    let mut arms = Vec::new();
    for dir in [repo.pending_dir(), repo.queue_dir(), repo.archive_dir()] {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut here: Vec<Task> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("md"))
            .filter_map(|path| Task::load(&path).ok())
            .filter(|task| task.front.trial.as_deref() == Some(trial))
            .collect();
        // Filesystem order is arbitrary; a stable one keeps the report's own
        // lines the same from run to run.
        here.sort_by(|a, b| a.path.cmp(&b.path));
        arms.append(&mut here);
    }
    arms
}

/// `spoolway eval --discard <trial>`: throw a whole trial away now, rather
/// than waiting for its last arm to settle.
///
/// The second of the two triggers a trial's cleanup has. The first is
/// settlement, which [`Dispatcher::settle_trial_if_last_arm`] handles once
/// every arm has reached `done` of its own accord. This is the other one: a
/// person has seen enough, and the arms still in flight are no longer worth
/// the lanes they are holding. Both leave exactly the same two things
/// standing — the source group the trial forked, which is never touched
/// here at all, and the usage rows every arm banked, which are what the
/// trial was run to produce.
///
/// **What this destroys.** Every arm's worktree, local branch (pushed or
/// not), pane, workspace, scratch directory, session home, command run files
/// and hook run files, and its task wherever it sits. Uncommitted
/// work in an arm's worktree goes with it, unasked — see
/// [`Dispatcher::discard_arm`] for why that is the right trade for an arm
/// and would not be for an ordinary task.
///
/// **What `--force` is for.** An arm on a live agent lane or a running
/// command step is mid-turn, and killing it throws away whatever that turn
/// was doing. A person typing this at a terminal may not know a lane is
/// still going, so the plain form refuses and names the arms responsible;
/// `--force` says the caller already knows what it is choosing. This is the
/// same trade `spoolway queue pause --force` makes, for the same reason. A
/// trial with nothing running needs no flag: the arms are idle, and the
/// tasks are a copy of tasks that still exist.
pub fn discard_trial(
    repo: &crate::repo::Repo,
    pipelines: &crate::pipeline::Pipelines,
    mux: &dyn crate::mux::Mux,
    trial: &str,
    force: bool,
) -> Result<()> {
    let arms = trial_arms(repo, trial);
    if arms.is_empty() {
        anyhow::bail!(
            "no trial `{trial}` — nothing in pending, the queue or the archive carries that \
             trial id"
        );
    }

    // Only an arm still in the queue can be running anything; a pending one
    // was never dispatched and an archived one has already finished.
    let queued: Vec<Task> = repo
        .tasks()
        .unwrap_or_default()
        .into_iter()
        .filter(|task| task.front.trial.as_deref() == Some(trial))
        .collect();
    let lanes = mux.list_lanes().unwrap_or_default();
    let live = crate::status::live_agent_lane_tasks(repo, &queued, pipelines, &lanes);
    let running = crate::status::running_command_steps(repo, &queued, pipelines);
    if !force && (!live.is_empty() || !running.is_empty()) {
        let mut busy: Vec<String> = live
            .iter()
            .map(|i| queued[*i].id().to_string())
            .chain(running.iter().map(|run| run.task.clone()))
            .collect();
        busy.sort();
        busy.dedup();
        anyhow::bail!(
            "trial `{trial}` still has work in flight ({}) — pass `--force` to stop it and \
             discard anyway",
            busy.join(", ")
        );
    }

    let mut dispatcher = Dispatcher::new(repo, pipelines, mux);
    let mut report = Report::default();
    let mut removed = 0usize;
    // Named from whichever arm carries it: every arm of one trial forked the
    // same group, so the first one that names it answers for all of them.
    let mut source_group = String::new();
    for mut arm in arms {
        if source_group.is_empty() {
            source_group = trial_source_group(&arm);
        }
        dispatcher.discard_arm(&mut arm, &lanes, &mut report);
        // An archived arm's file leaves `archive/` here, so the archive index
        // lock is held across the deletion, as the settle path does for the
        // same files. The index is left stale and rebuilds on its next read.
        let index_guard = crate::archive_index::lock(repo);
        if std::fs::remove_file(&arm.path).is_ok() {
            removed += 1;
        }
        drop(index_guard);
    }

    // The same shape `settle_trial_if_last_arm` prints, so the two triggers
    // read alike — a person should not have to work out which one ran.
    let usage_tasks = crate::usage::trial_task_count(repo, trial);
    println!("trial {trial} discarded");
    if !source_group.is_empty() {
        println!("  kept      source group {source_group}");
    }
    println!("  kept      usage rows for {usage_tasks} trial tasks");
    println!("  removed   {removed} tasks, worktrees and local branches");
    println!("  removed   {removed} panes, scratch dirs, sessions and run-file sets");
    println!("  read      spoolway eval --by task --trial {trial}");
    for problem in &report.problems {
        eprintln!("  {problem}");
    }
    // No dispatcher pass is carrying this report, so nothing else writes it to
    // the problem log. The branch a discard could not delete is the one trouble
    // that outlives the command, so it goes there too.
    for problem in &report.problems {
        if problem.kind() == Kind::GitBranchLeft {
            crate::problem_log::append(repo, problem);
        }
    }
    Ok(())
}

/// Where a scratch directory keeps the branches that existed when it was
/// first made. It lives inside the directory so that taking the directory
/// back takes the record with it.
const PRIOR_BRANCHES: &str = ".spoolway-prior-branches";

/// Write down the local branches that exist now. A branch on this list was
/// there before the lane was, so it is never the lane's to delete.
///
/// Called on every launch, but it writes only while `scratch` has no record
/// and nothing in it. A directory with something in it already belongs to an
/// earlier launch, and a record taken then would count that launch's own
/// branches as a person's. A launch that was cut short before the record
/// landed leaves the directory empty, so the next one writes it. The temp
/// file of a write that failed or was killed part way is not something in it:
/// it stays behind in the directory, and counting it would stop that retry.
///
/// The record lands whole or not at all: a short one would read as a complete
/// list, and teardown would delete the branches missing from it. A failure
/// leaves no record, which keeps every branch.
pub(crate) fn record_prior_branches(repo: &crate::repo::Repo, scratch: &Path) {
    let temp_prefix = format!(".{PRIOR_BRANCHES}.");
    let untouched = std::fs::read_dir(scratch).is_ok_and(|entries| {
        entries.flatten().all(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with(&temp_prefix) && name.ends_with(".tmp")
        })
    });
    if !untouched {
        return;
    }
    let Ok(listing) = repo.git(&["for-each-ref", "--format=%(refname:lstrip=2)", "refs/heads"])
    else {
        return;
    };
    let _ = crate::task::write_atomic_light(&scratch.join(PRIOR_BRANCHES), listing);
}

/// The branches [`record_prior_branches`] wrote down, or `None` when the
/// directory has no record.
fn prior_branches(scratch: &Path) -> Option<HashSet<String>> {
    let text = std::fs::read_to_string(scratch.join(PRIOR_BRANCHES)).ok()?;
    Some(text.lines().map(str::to_string).collect())
}
