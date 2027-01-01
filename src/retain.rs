//! Deletes byproducts old enough that losing them costs nothing but a log
//! nobody reads.
//!
//! A spoolway home mixes two kinds of directory. `queue/`, `pending/`,
//! `worktrees/`, `plans/` (in home mode it sits in the workspace, outside
//! any home) and `overrides/` hold work in flight — losing an entry there
//! loses work, and a patch under `overrides/` swept after
//! `retention.days` would silently change how a project runs rather than
//! merely lose a record of one. `system-prompts/`, `commands/`, `tracking/`,
//! `headless/` and `scratch/` hold what a pass left behind — a composed
//! prompt, a command step's log, a hook run, a headless lane's record and
//! log, a rebase's scratch worktree. Nobody reads any of those once the task
//! they belong to has left the queue. While it is still queued, four of them
//! are depended on, as below. Archiving a task deletes its own `commands/`
//! and `tracking/` files at once, handover log included, after copying the
//! pull request and conflicts lines into the archived task file; what is left
//! in those two is a run of a task that never reached the archive. It also
//! removes the task's records from `lane_aliases.json`, which no sweep here
//! ever prunes. This
//! module ages out whatever remains under
//! `housekeeping.retention_days`; the first kind this never touches,
//! whatever its age, except a plan page or mockup folder the archive sweep
//! deletes once no task names or links it, as the archive paragraph below
//! says — see
//! [`crate::repo::Repo::byproduct_dirs`] for where that split is written
//! down. One folder is swept that it does not list,
//! because it sits outside the home: the kept logs below.
//!
//! The copies of failed command steps' logs, in `logs/<home's name>/` beside
//! the problem log (see [`crate::problem_log::kept_dir`]), are swept under
//! the same key. They sit outside the home and outlive their task on
//! purpose, so nothing guards them: a copy goes once it is old enough, queued
//! task or not.
//!
//! The problem log itself is trimmed under the same key on every sweep, by
//! [`crate::problem_log::open`], which drops each entry older than the
//! window. A running dispatcher trims it once a day as well, since its
//! process sweeps only once.
//!
//! `archive/` is the third case. It holds tasks that reached `done`, it is
//! what `spoolway eval` and `queue add` read, and it is kept by default. It
//! ages out only under its own `housekeeping.archive_retention_days`, which
//! is `0` until a person sets it — `retention_days` never reaches it.
//!
//! Four of those carry state a task still in the queue needs.
//! `scratch/<id>` is what a lane is handed as `$SPOOLWAY_SCRATCH` — planner
//! output and all — and `headless/` holds the records a running lane is read
//! back through. `commands/` and `tracking/` hold the exit code, pid, log,
//! `.kills` counter and `.group` record of a command step or hook run, and a run whose files are
//! gone reads as never started, so the command runs again and the hook fires
//! a second time. An entry in any of them is spared for as long as its
//! leading task id names a file still in `queue/`, whatever stage that file
//! sits on: `paused` and `blocked` are stages a task rests on for longer than
//! `housekeeping.retention_days`, and a directory's own modification time
//! does not move while it only has files written *into* it. Only once the
//! task leaves the queue do its entries age out like anything else. See
//! [`sweep_now`], which loads the queue once for this.
//!
//! `.spoolway/prompts/` in the checkout is not the `system-prompts/`
//! directory above, however alike the two names read. It holds the
//! project's tracked prompt templates, it is version-controlled, and
//! [`crate::version`] fingerprints it as part of how work is done. It was
//! in the swept list once, and that deleted checked-in files off any
//! working tree git had not rewritten inside `housekeeping.retention_days`.
//!
//! The shape is copied from [`crate::scratch`]'s own sweep of finished test
//! fixtures: a [`std::sync::Once`] so a pass runs at most once per process,
//! and [`SWEEP_LIMIT`] so a long-neglected home drains its backlog over
//! several runs rather than stalling the first command that happens to
//! trip it. What differs is the test an entry has to pass — `scratch`
//! checks whether the pid that named a directory is still alive, this
//! checks how old an entry's own modification time is — because a
//! byproduct's age is exactly the fact nobody else here needs, while a
//! finished worker's pid says nothing about how long its output is worth
//! keeping.
//!
//! `headless/logs/` is swept one file at a time and never as an entry of
//! `headless/`. Its own modification time moves whenever any lane starts, so
//! treated as one entry it would stay young while it lives and then be
//! deleted whole, fresh logs included.
//!
//! Sweeping `archive/` has one consequence worth stating plainly: `queue
//! add` resolves a `depends_on` against the queue and the archive, so an old
//! finished task that has aged out stops being nameable as a dependency —
//! see [`crate::commands::queue::check_dependencies_set`], which says so
//! when it refuses one. An archived task that a task in `queue/` still names
//! in `depends_on` is spared whatever its age, because that dependent could
//! never start without it. So is the record of an id a queue file holds, or a
//! leftover copy of the finished task would run it again. The sweep also
//! removes a swept task's line from `archive/index.jsonl` in the same pass,
//! and never sweeps that file itself — see [`crate::archive_index`]. It also
//! deletes each plan page a swept task named, once no task in any clone's
//! `pending/`, `queue/` or `archive/` names it; no other page in `plans/` is
//! ever looked at. It also deletes each folder directly under `plans/` that
//! a swept task's text linked into by path, once no task left in this
//! clone's `pending/`, `queue/` or `archive/`, or another clone's `pending/`
//! or `queue/`, links into it. No other folder there is touched.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Once;
use std::time::{Duration, SystemTime};

use crate::commands::pending_delete::delete_plan;
use crate::repo::Repo;

/// Mirrors [`crate::scratch::SWEEP_LIMIT`] — see its own doc for why a
/// ceiling exists at all: deleting a large backlog takes real time, and a
/// sweep with no ceiling would spend it before the command that triggered
/// this ever ran, which reads as a hung command rather than as retention
/// working.
const SWEEP_LIMIT: usize = 2_000;

/// One second's worth of a day, for turning a retention key
/// (`housekeeping.retention_days` or `housekeeping.archive_retention_days`)
/// into a [`Duration`].
const SECS_PER_DAY: u64 = 86_400;

/// Sweep every byproduct directory in `repo`'s home, at most once per
/// process.
///
/// Called from every command's own startup, and from [`Background`] for bare
/// `spoolway`, rather than wired to one in particular — the `Once`
/// gate is what makes that safe: a `spoolway queue list` right after a
/// `spoolway report` in the same process sweeps nothing twice.
pub fn sweep_once(repo: &Repo) {
    static DONE: Once = Once::new();
    DONE.call_once(|| sweep_now(repo));
}

/// Run the retention sweep for one start of `spoolway`, as that start wants
/// it, and return what `main` must hold until the command ends.
///
/// `lenient` commands run against a config that may be made up, so they
/// sweep nothing — see the note at the call in `main`. Bare `spoolway`
/// (`screen`) starts `sweep` in the [`Background`] and returns at once, so the
/// first frame does not wait for it. Every other command runs `sweep` here,
/// before it does anything else.
pub fn sweep_for_start(
    repo: &Repo,
    lenient: bool,
    screen: bool,
    sweep: impl FnOnce(&Repo) + Send + 'static,
) -> Option<Background> {
    if lenient {
        None
    } else if screen {
        Some(Background::start_with(repo, sweep))
    } else {
        sweep(repo);
        None
    }
}

/// The sweep on a thread of its own, for bare `spoolway`, whose first frame
/// must not wait for up to [`SWEEP_LIMIT`] deletions.
///
/// Dropping it waits for the sweep to finish. `main` holds it across the whole
/// command, so the sweep runs to the end on every start bar a second `ctrl-c`,
/// which kills the process on purpose: a start that refuses because a
/// dispatcher is running, one whose pipelines do not load and one the person
/// quits mid-sweep all wait here, after the screen is gone, rather than
/// leaving the sweep cut short. A cut would be unsafe, not merely late:
/// `sweep_archive` deletes archived tasks first and the plan pages and mockup
/// folders they named afterwards, and a quit in between leaves those with no
/// task to name them, so no later start deletes them.
pub struct Background(Option<std::thread::JoinHandle<()>>);

impl Background {
    /// Start `sweep` for `repo` on its own thread. A thread that cannot be
    /// made runs `sweep` here instead, so the first frame waits for it as it
    /// did before the sweep moved, rather than the start not sweeping at all.
    fn start_with(repo: &Repo, sweep: impl FnOnce(&Repo) + Send + 'static) -> Background {
        use std::sync::{Arc, Mutex};
        // Shared so a failed spawn, which drops the closure it was given,
        // leaves the sweep here to run.
        let job = Arc::new(Mutex::new(Some(sweep)));
        let thread_job = Arc::clone(&job);
        let thread_repo = repo.clone();
        let spawned = std::thread::Builder::new().spawn(move || {
            let sweep = thread_job.lock().ok().and_then(|mut job| job.take());
            if let Some(sweep) = sweep {
                sweep(&thread_repo);
            }
        });
        match spawned {
            Ok(thread) => Background(Some(thread)),
            Err(_) => {
                let sweep = job.lock().ok().and_then(|mut job| job.take());
                if let Some(sweep) = sweep {
                    sweep(repo);
                }
                Background(None)
            }
        }
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        if let Some(thread) = self.0.take() {
            // Said, because the terminal is already restored and a prompt
            // that does not come back reads as a hang. A second `ctrl-c` on
            // it would cut the sweep where this wait exists to prevent that.
            if !thread.is_finished() {
                eprintln!("spoolway: finishing the retention sweep before it exits…");
            }
            if let Err(panic) = thread.join() {
                // The panic's own message went to the screen while it was
                // still up, where the board painted over it. Said again on
                // the normal screen, because a sweep that stopped between
                // deleting archived tasks and the plan pages they named
                // leaves those pages for a person to delete.
                let why = panic
                    .downcast_ref::<&str>()
                    .map(|why| (*why).to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "no message".to_string());
                eprintln!(
                    "spoolway: the retention sweep stopped early on a panic ({why}); \
                     plan pages or mockup folders under plans/ may be left for you to delete."
                );
            }
        }
    }
}

/// `days` as a [`Duration`], or `None` for `0`, which both retention keys
/// read as "keep everything forever" — what every install did before they
/// existed, and still the choice of neither deleting nor guessing an age
/// nobody asked for.
///
/// Saturating rather than a plain `*`: a retention key is a config value with
/// no upper bound, and an overflow here has to fail toward keeping
/// everything rather than toward deleting it. A `days` this large saturates
/// to `u64::MAX` seconds — hundreds of billions of years — which reads as
/// "never sweep", not as the wrapped-around tiny age a plain multiply would
/// panic on in a debug build or silently produce in a release one.
fn max_age(days: u64) -> Option<Duration> {
    (days > 0).then(|| Duration::from_secs(days.saturating_mul(SECS_PER_DAY)))
}

fn sweep_now(repo: &Repo) {
    // One file, read and rewritten whole, so it takes nothing from the
    // deletion budget. Here, at every command's start, so a project that is
    // never dispatched still ages its log out.
    crate::problem_log::open(repo);
    let mut budget = SWEEP_LIMIT;
    if let Some(max_age) = max_age(repo.config.housekeeping.retention_days) {
        budget -= sweep_byproducts(repo, max_age, budget);
    }
    if budget > 0
        && let Some(max_age) = max_age(repo.config.housekeeping.archive_retention_days)
    {
        sweep_archive(repo, max_age, budget);
    }
}

/// The directories under `housekeeping.retention_days`, within `limit`
/// deletions in all. Returns how many went.
fn sweep_byproducts(repo: &Repo, max_age: Duration, limit: usize) -> usize {
    // `scratch/`, `headless/`, `commands/` and `tracking/` hold a queued
    // task's live state — see this module's own doc. Read the queue once,
    // here, and pass it to those directories: an entry whose leading task id
    // is still in the queue is spared, whatever its age.
    let queued = repo.queued_ids();
    // A headless lane's record is named for its lane, and a routine copy's
    // lane carries the routine's name where its id has a number. Its record
    // would otherwise read as no queued task's and age out under a lane still
    // running. Its log is named by the numbered id, which `queued` spares.
    let mut headless_spared = queued.clone();
    headless_spared.extend(
        repo.tasks()
            .unwrap_or_default()
            .iter()
            .filter_map(|task| task.routine().map(str::to_string)),
    );
    let scratch = repo.scratch_dir();
    let headless = repo.headless_dir();
    let commands = repo.commands_dir();
    let tracking = repo.tracking_dir();
    let cuts = repo.cuts_dir();

    let mut budget = limit;
    for dir in repo.byproduct_dirs() {
        if budget == 0 {
            break;
        }
        let guard = match dir {
            _ if dir == headless => Some(&headless_spared),
            _ if dir == scratch || dir == commands || dir == tracking || dir == cuts => {
                Some(&queued)
            }
            _ => None,
        };
        let mut removed = sweep_dir(&dir, max_age, budget, guard);
        if dir == headless {
            removed += sweep_dir(
                &crate::headless::logs_dir_in(&dir),
                max_age,
                budget.saturating_sub(removed),
                guard,
            );
        }
        budget = budget.saturating_sub(removed);
    }
    // The kept logs of failed command steps sit outside the home, and
    // `byproduct_dirs` holds only directories under it, so they are swept
    // here instead. No guard: the copy exists to
    // outlive its task, and one of a task still in `queue/` is a record of
    // a past failure, not live state.
    if budget > 0 {
        budget = budget.saturating_sub(sweep_dir(
            &crate::problem_log::kept_dir(repo),
            max_age,
            budget,
            None,
        ));
    }
    limit - budget
}

/// [`sweep_dir`] over `archive/`, with the index kept in step.
///
/// A swept task must leave `archive/index.jsonl` in the same pass, or the
/// index lists tasks whose files are gone. The archive index lock is held
/// from the currency check, which must see the folder as it was before any
/// deletion, to the rewrite, so another process archiving a task cannot have
/// its change stamped as this sweep's. With no lock the files are swept
/// anyway and the index is left to rebuild.
///
/// The plan pages the swept tasks named go too, once nothing names them: a
/// page whose last task was swept would otherwise list in the queue screen as
/// a plan that was never cut. Only pages a task swept in this pass named are
/// candidates, and each goes through [`delete_plan`], which keeps a page any
/// pending, queued or archived task, in any clone, still names. That check
/// runs after the swept files and their index lines are gone, with the lock
/// released, because it reads the archive through the index itself.
///
/// The mockup folders those tasks linked to go too, once no task left links
/// into them. A swept task's text is read as it goes, so a pass that sweeps
/// no linking task reads no other task; see [`delete_unlinked_folders`].
fn sweep_archive(repo: &Repo, max_age: Duration, limit: usize) -> usize {
    // Without a trustworthy read of the queue the pass is skipped, not run
    // unguarded: see [`depended_on_files`].
    let Some(spared) = depended_on_files(repo) else {
        return 0;
    };
    // Read before the lock is taken and before the sweep. A reader that finds
    // the index stale rebuilds it under that same lock, which is not
    // reentrant: taking it first would make this wait out its own hold for
    // seconds on every command. The files that go cannot be asked afterwards,
    // and the sweep does not say which it removed, so each one's plan is
    // matched back by its `<id>.md` name.
    let plans: Vec<(String, String)> = crate::archive_index::read(repo)
        .into_iter()
        .filter_map(|entry| Some((format!("{}.md", entry.id), entry.plan?)))
        .collect();
    let guard = crate::archive_index::lock(repo);
    let was_current = guard.is_some() && crate::archive_index::is_current(repo);
    let plans_prefix = format!("{}/", repo.plans_dir().display());
    let mut linked: BTreeSet<String> = BTreeSet::new();
    let removed = sweep_dir_observing(
        &repo.archive_dir(),
        max_age,
        limit,
        Some(&spared),
        &mut |path| {
            if let Ok(text) = std::fs::read_to_string(path) {
                linked.extend(linked_folders(&text, &plans_prefix));
            }
        },
    );
    if removed > 0
        && let Some(guard) = &guard
    {
        crate::archive_index::forget_missing(repo, guard, was_current);
    }
    drop(guard);
    if removed > 0 && plan_listing_is_complete(repo) {
        let swept: BTreeSet<&str> = plans
            .iter()
            .filter(|(file, _)| !repo.archive_dir().join(file).exists())
            .map(|(_, plan)| plan.as_str())
            .collect();
        for plan in swept {
            // `Named` and `Failed` both leave the page: a folder that will
            // not read must not delete a page a task may still link to.
            let _ = delete_plan(repo, Path::new(plan));
        }
    }
    if !linked.is_empty() {
        delete_unlinked_folders(repo, &plans_prefix, &linked);
    }
    removed
}

/// The folders directly under `plans/` that `text` links into, in the form
/// `<plans_prefix><folder>/`, where `plans_prefix` is `plans/` with a
/// trailing slash.
///
/// The folder name runs to the next `/`, so `plans/board-focus-key/` never
/// reads as a link into `plans/board-focus/`. A link needs a name and a
/// slash after it: a bare `plans/x.html` is a plan page, not a folder.
///
/// A match preceded by a path character is the tail of a longer path, such
/// as another checkout's copy, and does not count. That only reads fewer
/// candidates, which keeps more. The tasks that remain are read by
/// [`names_folder`], which is looser.
fn linked_folders(text: &str, plans_prefix: &str) -> BTreeSet<String> {
    let mut folders = BTreeSet::new();
    for (at, _) in text.match_indices(plans_prefix) {
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || "/._-~".contains(c)) {
            continue;
        }
        let rest = &text[at + plans_prefix.len()..];
        let name_len = rest
            .find(|c: char| c == '/' || c.is_whitespace() || "\"'`()[]<>".contains(c))
            .unwrap_or(rest.len());
        if rest[name_len..].starts_with('/') && !matches!(&rest[..name_len], "" | "." | "..") {
            folders.insert(rest[..name_len].to_string());
        }
    }
    folders
}

/// Whether `text` spells the path `<plans_prefix><folder>`, whatever comes
/// before it and whatever follows it that cannot continue the folder's name.
///
/// This is the test for a task that is left, and it is never stricter than
/// the one that picked the candidates: `file://<plans>/<folder>/x.png`, a
/// bare `<plans>/<folder>` at the end of a line and `(<plans>/<folder>).`
/// all keep the folder. A name that goes on with a letter, digit, `-` or `_`
/// is another folder, so `board-focus-key` does not keep `board-focus`.
fn names_folder(text: &str, plans_prefix: &str, folder: &str) -> bool {
    let path = format!("{plans_prefix}{folder}");
    text.match_indices(&path).any(|(at, _)| {
        text[at + path.len()..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '-' || c == '_'))
    })
}

/// Delete each folder in `candidates` from `plans/` unless a task that is
/// left still links into it.
///
/// Every remaining task file's raw text is read, not its parsed front
/// matter, because a link sits in the body: this clone's `pending/`,
/// `queue/` and `archive/`, and in home mode every other clone's `pending/`
/// and `queue/`. A task that names a folder in any way [`names_folder`]
/// accepts keeps it. Anything that cannot be listed or read keeps every
/// candidate, as the rest of the sweep fails toward keeping. Only a real
/// folder is removed, never a symlink's target or a page.
fn delete_unlinked_folders(repo: &Repo, plans_prefix: &str, candidates: &BTreeSet<String>) {
    let mut dirs = vec![repo.pending_dir(), repo.queue_dir(), repo.archive_dir()];
    let Ok(others) = repo.other_clone_homes() else {
        return;
    };
    for home in others {
        dirs.push(home.join(crate::config::PENDING_DIR));
        dirs.push(home.join(crate::config::QUEUE_DIR));
    }
    let mut unlinked = candidates.clone();
    for dir in dirs {
        match dir.try_exists() {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => return,
        }
        let Ok(files) = crate::commands::pending::md_files(&dir) else {
            return;
        };
        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else {
                return;
            };
            unlinked.retain(|folder| !names_folder(&text, plans_prefix, folder));
        }
    }
    for folder in &unlinked {
        let path = Path::new(plans_prefix).join(folder);
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Whether every pending task here, and every pending and queued task in
/// other clones, was read when deciding if a plan page is still named. This
/// clone's `queue/` was already read in full by [`depended_on_files`].
///
/// [`delete_plan`] passes over a task file that will not read or parse, so a
/// page that file names looks unnamed. A person deleting by hand sees the
/// list; this sweep has no one looking, so it leaves every candidate page
/// alone, as [`depended_on_files`] skips the pass on one unparseable queue
/// file. The next pass tries again once the file is repaired. A listing
/// that errors counts as incomplete.
fn plan_listing_is_complete(repo: &Repo) -> bool {
    matches!(
        crate::commands::pending::list_groups_and_skipped(repo),
        Ok((_, skipped)) if skipped.is_empty()
    ) && matches!(
        crate::commands::pending::unreadable_tasks_in_other_clones(repo),
        Ok(0)
    )
}

/// The `archive/` file names the queue still needs: each one a task in
/// `queue/` names in `depends_on`, and each one named for the id a queue
/// file holds.
///
/// A dependent whose dependency file has been swept waits forever: nothing
/// can satisfy it, and the dispatcher reports "nothing to do". Archive
/// entries are named `<id>.md`, which [`crate::mux::lane_task`] leaves whole,
/// so these names go straight into [`sweep_dir`]'s guard.
///
/// The second kind guards a leftover copy such as `dd1 - Copy.md`. While
/// `archive/dd1.md` exists the copy is skipped, because its id is finished.
/// Sweep that record and the copy would load again and run `dd1` a second
/// time. `queue/` is read with [`crate::task::load_dir`], which has no archive
/// skip, so the copy's id is among the ids spared here.
///
/// `None` when the queue cannot be read in full: the directory errors, or a
/// queue file does not parse, so its `depends_on` is unknown. The caller then
/// skips the archive sweep for this pass. Sweeping anyway could delete the
/// dependency of the unreadable task, which would still be missing after the
/// file is repaired. This is the same fail-toward-keeping rule as
/// [`max_age`]. A duplicate of another file's id parsed, so its `depends_on`
/// is known and it does not stop the sweep.
fn depended_on_files(repo: &Repo) -> Option<BTreeSet<String>> {
    let (tasks, problems) = crate::task::load_dir(&repo.queue_dir()).ok()?;
    if problems.iter().any(|problem| !problem.duplicate) {
        return None;
    }
    Some(
        tasks
            .iter()
            .flat_map(|task| task.front.depends_on.iter().chain([&task.front.id]))
            .map(|id| format!("{id}.md"))
            .collect(),
    )
}

/// One pass over one directory: delete a top-level entry whose own
/// modification time is `max_age` or older, up to `limit` deletions.
/// Returns how many went, which is what lets the tests below see the
/// ceiling hold and lets [`sweep_now`] divide one budget across the
/// directories.
///
/// `spared` is `Some` for `scratch/`, `headless/` (and its `logs/`),
/// `commands/`, `tracking/` and `archive/`. An entry whose name, cut at its
/// first lane separator by [`crate::mux::lane_task`], is in that set is never
/// swept, however old it reads. For every one but `archive/` the set holds
/// the ids of queued tasks, so the entry is a live task's. For `headless/` it
/// also holds their routines' names, since a routine copy's lane is named for
/// its routine. For `archive/` it holds the `<id>.md` file names of finished
/// tasks a queued task depends on or shares an id with, which `lane_task`
/// leaves whole. `None` for `system-prompts/` and for the kept logs of failed
/// command steps, which are swept whatever task they belong to.
///
/// Not gated by `days == 0` itself — that check belongs to the one caller
/// that means it as "retention is off"; a test driving this directly passes
/// whatever age it wants to see swept.
fn sweep_dir(
    dir: &Path,
    max_age: Duration,
    limit: usize,
    spared: Option<&BTreeSet<String>>,
) -> usize {
    sweep_dir_observing(dir, max_age, limit, spared, &mut |_| {})
}

/// [`sweep_dir`], calling `before_delete` with each path it is about to
/// remove. The archive sweep reads a task's text there, since the file is
/// gone once the pass moves on.
fn sweep_dir_observing(
    dir: &Path,
    max_age: Duration,
    limit: usize,
    spared: Option<&BTreeSet<String>>,
    before_delete: &mut dyn FnMut(&Path),
) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        if removed >= limit {
            break;
        }
        // A scratch directory, headless record, command or hook run file whose
        // task is still in the queue, or an archived task a queued task
        // depends on, is spared before its age is ever looked at —
        // `spoolway resume` continues a lane whose bookkeeping this would
        // otherwise have deleted, a command step or hook whose exit code is
        // gone would run again, and a dependent never starts without its
        // dependency's file.
        if let Some(spared) = spared
            && spared.contains(crate::mux::lane_task(
                entry.file_name().to_string_lossy().as_ref(),
            ))
        {
            continue;
        }
        // `headless/logs/` is swept by its own pass over its contents — see
        // this module's doc for why it is never one entry here.
        if entry.file_name() == crate::headless::LOGS_DIR
            && dir.ends_with(crate::headless::LANE_DIR)
        {
            continue;
        }
        // `archive/index.jsonl` is a map of the folder, not a task in it, and
        // its own age says nothing about whether it is wanted. Deleting it
        // would only force a rebuild that re-reads every surviving task.
        if entry.file_name() == crate::archive_index::FILE_NAME {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        // `Err` here means `modified` is in the future relative to `now` —
        // clock skew, or a file just written — and an entry that young is
        // kept, not swept, so this is folded into "too young to go" rather
        // than treated as an error.
        let age = now.duration_since(modified).unwrap_or_default();
        if age < max_age {
            continue;
        }
        let path = entry.path();
        before_delete(&path);
        // Counted whether or not the removal succeeded: a directory that
        // cannot be deleted is exactly the one a retry would spend the rest
        // of the budget on, the same reasoning `scratch::sweep_dir` uses.
        let result = if metadata.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        let _ = result;
        removed += 1;
    }
    removed
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};

    use super::*;

    /// The sweep dates a top-level directory by its own modification time
    /// exactly as it dates a file — and opening a directory to move its clock
    /// is platform-shaped, which is `scratch::set_mtime`'s to know.
    fn age(path: &Path, secs_ago: u64) {
        crate::scratch::set_mtime(path, SystemTime::now() - Duration::from_secs(secs_ago));
    }

    fn count(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    /// The two entries the age check is actually for: one old enough to go,
    /// one not.
    #[test]
    fn an_entry_past_the_age_goes_and_one_inside_it_stays() {
        let dir = crate::scratch::root("retain-age");
        std::fs::create_dir_all(&dir).unwrap();

        let old = dir.join("old.log");
        std::fs::write(&old, "stale").unwrap();
        age(&old, 31 * SECS_PER_DAY);

        let fresh = dir.join("fresh.log");
        std::fs::write(&fresh, "still warm").unwrap();
        age(&fresh, 2 * SECS_PER_DAY);

        let removed = sweep_dir(
            &dir,
            Duration::from_secs(30 * SECS_PER_DAY),
            SWEEP_LIMIT,
            None,
        );

        assert_eq!(removed, 1);
        assert!(!old.exists(), "an entry past the age was kept");
        assert!(fresh.exists(), "an entry inside the age was swept");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `days = 0` means nothing is ever deleted, checked at the level that
    /// actually reads the config key rather than at `sweep_dir` — see its
    /// own doc for why the zero check does not live there. Each key's zero
    /// guards its own folders only.
    #[test]
    fn days_zero_sweeps_nothing() {
        let base = crate::scratch::root("retain-zero");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.retention_days = 0;
        config.housekeeping.archive_retention_days = 0;
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };

        // Real directories, not one of the test's own invention: `sweep_now`
        // reads `retention_days` for `repo.byproduct_dirs()` and
        // `archive_retention_days` for `archive/`, so each key's zero is
        // checked against a file in a folder it governs.
        let old = repo.archive_dir().join("ancient.md");
        std::fs::write(&old, "done").unwrap();
        age(&old, 365 * SECS_PER_DAY);
        let prompt = repo.system_prompts_dir().join("ancient \u{b7} step.md");
        std::fs::write(&prompt, "composed").unwrap();
        age(&prompt, 365 * SECS_PER_DAY);

        sweep_now(&repo);
        assert!(
            old.exists(),
            "archive_retention_days = 0 must not be reached by the sweep at all"
        );
        assert!(
            prompt.exists(),
            "retention_days = 0 must not be reached by the sweep at all"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// `retention_days` no longer reaches `archive/`: an archive file far past
    /// it, and its index line, stay while `archive_retention_days` is 0, and
    /// both go once that key is set.
    #[test]
    fn retention_days_keeps_the_archive_until_its_own_key_is_set() {
        let base = crate::scratch::root("retain-archive-key");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.retention_days = 30;
        assert_eq!(config.housekeeping.archive_retention_days, 0);
        let mut repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };
        let file = repo.archive_dir().join("old.md");
        std::fs::write(&file, "---\nid: old\nstage: done\n---\n").unwrap();
        assert_eq!(crate::archive_index::read(&repo).len(), 1);
        age(&file, 400 * SECS_PER_DAY);
        let index = repo.archive_dir().join("index.jsonl");

        sweep_now(&repo);
        assert!(file.exists(), "retention_days swept the archive");
        assert!(
            std::fs::read_to_string(&index).unwrap().contains("\"old\""),
            "the index line went with nothing swept"
        );

        repo.config.housekeeping.archive_retention_days = 30;
        sweep_now(&repo);
        assert!(!file.exists(), "archive_retention_days did not sweep");
        assert!(
            !std::fs::read_to_string(&index).unwrap().contains("\"old\""),
            "the swept task's index line stayed"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// An aged log inside `headless/logs/` goes by itself: the folder stays,
    /// and so does a fresh log beside it.
    #[test]
    fn an_aged_headless_log_goes_alone_and_the_logs_folder_stays() {
        let base = crate::scratch::root("retain-headless-logs");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.retention_days = 30;
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };
        let logs = crate::headless::logs_dir_in(&repo.headless_dir());
        std::fs::create_dir_all(&logs).unwrap();
        let old = logs.join("gone \u{b7} implement.log");
        let fresh = logs.join("recent \u{b7} implement.log");
        std::fs::write(&old, "stale").unwrap();
        std::fs::write(&fresh, "warm").unwrap();
        age(&old, 60 * SECS_PER_DAY);
        // The folder reads as ancient too, as a quiet one would: swept as an
        // entry of `headless/` it would take the fresh log with it.
        age(&logs, 60 * SECS_PER_DAY);

        sweep_now(&repo);

        assert!(!old.exists(), "the aged log was kept");
        assert!(fresh.exists(), "a fresh log went with it");
        assert!(logs.exists(), "the logs folder was swept whole");
        std::fs::remove_dir_all(&base).ok();
    }

    /// A kept log of a failed command step goes once it is past
    /// `retention_days`, a fresh one stays, and `0` keeps both. A file of a
    /// task still in the queue is swept like any other.
    #[test]
    fn the_sweep_ages_kept_command_logs_and_zero_keeps_them() {
        let base = crate::scratch::root("retain-kept-logs");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.retention_days = 30;
        let mut repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("held.md"),
            "---\nid: held\nstage: paused\n---\n",
        )
        .unwrap();
        let kept = crate::problem_log::kept_dir(&repo);
        std::fs::create_dir_all(&kept).unwrap();
        let old = kept.join("held \u{b7} test \u{b7} 2026-01-01T00-00.log");
        let fresh = kept.join("held \u{b7} test \u{b7} 2026-10-01T00-00.log");
        std::fs::write(&old, "stale").unwrap();
        std::fs::write(&fresh, "warm").unwrap();
        age(&old, 60 * SECS_PER_DAY);

        repo.config.housekeeping.retention_days = 0;
        sweep_now(&repo);
        assert!(old.exists(), "retention_days = 0 swept a kept log");

        repo.config.housekeeping.retention_days = 30;
        sweep_now(&repo);
        assert!(!old.exists(), "the aged kept log was kept");
        assert!(fresh.exists(), "a fresh kept log went with it");
        std::fs::remove_dir_all(&base).ok();
    }

    /// Every sweep trims the problem log: an entry past `retention_days` goes
    /// with the untimed line under it, a fresh one stays, and `0` keeps both.
    #[test]
    fn the_sweep_trims_the_problem_log_and_zero_keeps_it() {
        let base = crate::scratch::root("retain-problem-log");
        let _ = std::fs::remove_dir_all(&base);
        let mut repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config: crate::config::Config::default(),
            home: base.join(".home"),
        };
        let now = jiff::ZonedDateTime::now();
        let old = crate::clock::rfc3339_local(&(&now - jiff::SignedDuration::from_hours(24 * 45)));
        let fresh = crate::clock::rfc3339_local(&now);
        let log = crate::problem_log::path(&repo);
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        let seed = format!("{old}  old\nhint: old's tail\n{fresh}  fresh\n");
        std::fs::write(&log, &seed).unwrap();

        repo.config.housekeeping.retention_days = 0;
        sweep_now(&repo);
        assert_eq!(std::fs::read_to_string(&log).unwrap(), seed);

        repo.config.housekeeping.retention_days = 30;
        sweep_now(&repo);
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!("{fresh}  fresh\n")
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// The ceiling holds, the same property `scratch::sweep_dir` proves for
    /// its own sweep: a machine with a large backlog spends a bounded
    /// amount of time on it, and what is left over is the next pass's to
    /// take.
    #[test]
    fn a_sweep_stops_at_its_ceiling_and_the_rest_keeps() {
        let dir = crate::scratch::root("retain-ceiling");
        std::fs::create_dir_all(&dir).unwrap();
        for n in 0..5 {
            let path = dir.join(format!("old-{n}.log"));
            std::fs::write(&path, "stale").unwrap();
            age(&path, 31 * SECS_PER_DAY);
        }

        let max_age = Duration::from_secs(30 * SECS_PER_DAY);
        assert_eq!(
            sweep_dir(&dir, max_age, 2, None),
            2,
            "a pass ignored its ceiling"
        );
        assert_eq!(count(&dir), 3, "3 of 5 should remain");

        assert_eq!(sweep_dir(&dir, max_age, 2, None), 2);
        assert_eq!(
            sweep_dir(&dir, max_age, 2, None),
            1,
            "the last one is all that was left"
        );
        assert_eq!(sweep_dir(&dir, max_age, 2, None), 0, "nothing left to take");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Sweeping an aged archive file takes its line out of the index in the
    /// same pass, keeps every other line as it was, and spares the index file
    /// itself however old it reads.
    #[test]
    fn sweeping_an_archive_file_removes_only_its_index_line() {
        let base = crate::scratch::root("retain-index");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.archive_retention_days = 30;
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };
        for id in ["old", "new"] {
            std::fs::write(
                repo.archive_dir().join(format!("{id}.md")),
                format!("---\nid: {id}\nstage: done\n---\n"),
            )
            .unwrap();
        }
        let before = crate::archive_index::read(&repo);
        assert_eq!(before.len(), 2);
        assert!(crate::archive_index::is_current(&repo));
        let kept_line = std::fs::read_to_string(repo.archive_dir().join("index.jsonl"))
            .unwrap()
            .lines()
            .find(|l| l.contains("\"new\""))
            .unwrap()
            .to_string();
        age(&repo.archive_dir().join("old.md"), 31 * SECS_PER_DAY);
        // A quiet archive is old all the way through: the folder and the
        // index (which carries the folder's time) both read as ancient, and
        // the index must still be spared and still count as current.
        let ancient = SystemTime::now() - Duration::from_secs(400 * SECS_PER_DAY);
        crate::scratch::set_mtime(&repo.archive_dir(), ancient);
        crate::scratch::set_mtime(&repo.archive_dir().join("index.jsonl"), ancient);
        assert!(crate::archive_index::is_current(&repo));

        sweep_now(&repo);

        assert!(!repo.archive_dir().join("old.md").exists());
        let raw = std::fs::read_to_string(repo.archive_dir().join("index.jsonl")).unwrap();
        assert_eq!(
            raw.lines().collect::<Vec<_>>(),
            [kept_line.as_str(), "{\"end\":1}"],
            "the kept line and the count line that closes the index"
        );
        assert!(crate::archive_index::is_current(&repo));
        std::fs::remove_dir_all(&base).ok();
    }

    /// A task paused or blocked for longer than `housekeeping.retention_days` keeps its
    /// scratch directory and its headless record, so `spoolway resume`
    /// continues a lane whose planner output and bookkeeping are intact. An
    /// entry whose task has left the queue ages out exactly as before.
    #[test]
    fn the_sweep_spares_a_queued_tasks_scratch_and_headless_state() {
        let base = crate::scratch::root("retain-live-task");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.retention_days = 30;
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };

        // `held` is still in the queue — the stage on its file does not
        // matter to the sweep. `gone` was archived long ago and only its
        // leftovers are left on disk.
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("held.md"),
            "---\nid: held\nstage: paused\n---\n",
        )
        .unwrap();

        let held_scratch = repo.scratch_dir().join("held");
        std::fs::create_dir_all(&held_scratch).unwrap();
        std::fs::write(held_scratch.join("plan.md"), "planner output").unwrap();
        let held_record = repo.headless_dir().join("held · implement.json");
        std::fs::write(&held_record, "{}").unwrap();

        let gone_scratch = repo.scratch_dir().join("gone");
        std::fs::create_dir_all(&gone_scratch).unwrap();
        let gone_record = repo.headless_dir().join("gone · implement.json");
        std::fs::write(&gone_record, "{}").unwrap();

        for path in [&held_scratch, &held_record, &gone_scratch, &gone_record] {
            age(path, 60 * SECS_PER_DAY);
        }

        sweep_now(&repo);

        assert!(
            held_scratch.join("plan.md").exists(),
            "a queued task's scratch space was swept"
        );
        assert!(
            held_record.exists(),
            "a queued task's headless record was swept"
        );
        assert!(
            !gone_scratch.exists(),
            "an archived task's scratch space should have gone"
        );
        assert!(
            !gone_record.exists(),
            "an archived task's headless record should have gone"
        );

        std::fs::remove_dir_all(&base).ok();
    }

    /// A task still in the queue keeps the run files of its command steps and
    /// hooks, whatever stage it rests on: a run whose files age out reads as
    /// never having run, so its command runs again and its hook event fires
    /// a second time. The `.kills` counters beside them are spared too.
    /// Entries of a task that has left the queue age out as usual.
    #[test]
    fn the_sweep_spares_a_queued_tasks_command_and_hook_run_files() {
        let base = crate::scratch::root("retain-live-runs");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.retention_days = 30;
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };

        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("held.md"),
            "---\nid: held\nstage: paused\n---\n",
        )
        .unwrap();
        std::fs::create_dir_all(repo.commands_dir()).unwrap();
        std::fs::create_dir_all(repo.tracking_dir()).unwrap();

        let held = [
            repo.commands_dir().join("held · check.exit"),
            repo.commands_dir().join("held · check.pid"),
            repo.commands_dir().join("held · check.log"),
            repo.commands_dir().join("held · check.kills"),
            repo.tracking_dir().join("held · paused.exit"),
            repo.tracking_dir().join("held · paused.kills"),
        ];
        let gone = [
            repo.commands_dir().join("gone · check.exit"),
            repo.tracking_dir().join("gone · paused.exit"),
            repo.tracking_dir().join("gone · paused.kills"),
        ];
        for path in held.iter().chain(&gone) {
            std::fs::write(path, "0").unwrap();
            age(path, 60 * SECS_PER_DAY);
        }

        sweep_now(&repo);

        for path in &held {
            assert!(
                path.exists(),
                "a queued task's run file was swept: {path:?}"
            );
        }
        for path in &gone {
            assert!(
                !path.exists(),
                "a task that left the queue should have aged out: {path:?}"
            );
        }

        std::fs::remove_dir_all(&base).ok();
    }

    /// An archived task that a queued task still names in `depends_on` stays
    /// through the archive sweep, however old it reads, so the dependent is
    /// never left waiting on a task that is not there. An archived task that
    /// nothing queued depends on ages out as usual.
    #[test]
    fn the_archive_sweep_spares_a_task_a_queued_task_depends_on() {
        let base = crate::scratch::root("retain-archive-dependency");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.archive_retention_days = 30;
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };

        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("dep-b.md"),
            "---\nid: dep-b\nstage: queued\ndepends_on: [dep-a]\n---\n",
        )
        .unwrap();
        for id in ["dep-a", "unrelated"] {
            let file = repo.archive_dir().join(format!("{id}.md"));
            std::fs::write(&file, format!("---\nid: {id}\nstage: done\n---\n")).unwrap();
            age(&file, 60 * SECS_PER_DAY);
        }

        sweep_now(&repo);

        assert!(
            repo.archive_dir().join("dep-a.md").exists(),
            "an archived task a queued task depends on was swept"
        );
        assert!(
            !repo.archive_dir().join("unrelated.md").exists(),
            "an archived task nothing depends on should have gone"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// A leftover `dd1 - Copy.md` is skipped only while `archive/dd1.md`
    /// exists, so the sweep keeps that record however old it reads.
    #[test]
    fn the_archive_sweep_keeps_the_record_of_an_id_a_queue_copy_holds() {
        let base = crate::scratch::root("retain-archive-duplicate-copy");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.archive_retention_days = 30;
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };

        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("dd1 - Copy.md"),
            "---\nid: dd1\nstage: queued\n---\n",
        )
        .unwrap();
        for id in ["dd1", "unrelated"] {
            let file = repo.archive_dir().join(format!("{id}.md"));
            std::fs::write(&file, format!("---\nid: {id}\nstage: done\n---\n")).unwrap();
            age(&file, 60 * SECS_PER_DAY);
        }

        sweep_now(&repo);

        assert!(
            repo.archive_dir().join("dd1.md").exists(),
            "the record of an id a queue copy holds was swept"
        );
        assert!(
            !repo.archive_dir().join("unrelated.md").exists(),
            "a skipped copy should not stop the sweep of other archive files"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// Two queue files holding one id parsed, so the second does not hide a
    /// `depends_on` and the archive sweep still runs: an old archive file
    /// nothing needs is swept beside them.
    #[test]
    fn the_archive_sweep_runs_while_a_queue_file_duplicates_an_id() {
        let base = crate::scratch::root("retain-archive-duplicate-queue-files");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.archive_retention_days = 30;
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };

        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        for name in ["ee.md", "ee - Copy.md"] {
            std::fs::write(
                repo.queue_dir().join(name),
                "---\nid: ee\nstage: queued\n---\n",
            )
            .unwrap();
        }
        let file = repo.archive_dir().join("unrelated.md");
        std::fs::write(&file, "---\nid: unrelated\nstage: done\n---\n").unwrap();
        age(&file, 60 * SECS_PER_DAY);

        sweep_now(&repo);

        assert!(
            !file.exists(),
            "a duplicate queue file should not stop the archive sweep"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// A queue file that does not parse hides its `depends_on`, so the
    /// archive sweep skips the pass rather than risk deleting what that task
    /// needs. Once the file is repaired the dependency is still there.
    #[test]
    fn the_archive_sweep_waits_while_a_queue_file_will_not_parse() {
        let base = crate::scratch::root("retain-archive-unparsed-queue");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.archive_retention_days = 30;
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };

        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(repo.queue_dir().join("broken.md"), "not frontmatter").unwrap();
        for id in ["dep-a", "unrelated"] {
            let file = repo.archive_dir().join(format!("{id}.md"));
            std::fs::write(&file, format!("---\nid: {id}\nstage: done\n---\n")).unwrap();
            age(&file, 60 * SECS_PER_DAY);
        }

        sweep_now(&repo);

        for id in ["dep-a", "unrelated"] {
            assert!(
                repo.archive_dir().join(format!("{id}.md")).exists(),
                "{id} was swept while a queue file could not be read"
            );
        }
        std::fs::remove_dir_all(&base).ok();
    }

    /// The sweep reaches the composed prompt a lane was handed and never the
    /// tracked `.spoolway/prompts/` a person wrote. The two accessors read
    /// alike, and the one time they were confused the sweep was pointed at
    /// committed source — a deletion no retention setting is meant to make.
    #[test]
    fn the_sweep_takes_composed_prompts_and_never_the_tracked_ones() {
        let base = crate::scratch::root("retain-prompt-source");
        let _ = std::fs::remove_dir_all(&base);
        let mut config = crate::config::Config::default();
        config.housekeeping.retention_days = 1;
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config,
            home: base.join(".home"),
        };

        let composed = repo.system_prompts_dir().join("aged \u{b7} step.md");
        std::fs::write(&composed, "a prompt nobody will read again").unwrap();
        age(&composed, 2 * SECS_PER_DAY);

        // Through `path_for` rather than by joining onto the prompts
        // directory here — see `commands::tests`, which holds that rule over
        // the whole tree. The sweep dates the entry directly under the
        // prompts directory, which is this file's parent.
        let source = crate::prompt::path_for(&repo, "implementer");
        let tracked = source.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&tracked).unwrap();
        std::fs::write(&source, "the prompt a person wrote").unwrap();
        age(&tracked, 2 * SECS_PER_DAY);

        sweep_now(&repo);

        assert!(!composed.exists(), "the composed prompt should have gone");
        assert!(
            source.exists(),
            "the tracked prompt is source, not a byproduct"
        );

        std::fs::remove_dir_all(&base).ok();
    }

    /// Archive `id` as an aged task naming `plan`, written through the index
    /// the way teardown records it. It has a `group:`, since an archived task
    /// without one names no plan to the queue screen's listing.
    fn archive_old(repo: &Repo, id: &str, plan: Option<&Path>, days: u64) {
        let front = plan.map_or("group: g\n".to_string(), |p| {
            format!("group: g\nplan: {}\n", p.display())
        });
        crate::archive_index::testutil::archive(repo, id, &front);
        age(
            &repo.archive_dir().join(format!("{id}.md")),
            days * SECS_PER_DAY,
        );
    }

    fn plan_page(repo: &Repo, name: &str) -> std::path::PathBuf {
        let page = repo.plans_dir().join(name);
        std::fs::write(&page, "<html></html>").unwrap();
        page
    }

    /// A page whose only task was swept goes in the same pass, a page two
    /// archived tasks name stays until the last of them goes, and a page no
    /// swept task named stays whatever its age.
    #[test]
    fn the_archive_sweep_deletes_a_plan_page_once_its_last_task_goes() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-plan-last");
        repo.config.housekeeping.archive_retention_days = 30;
        let sole = plan_page(&repo, "sole.html");
        let shared = plan_page(&repo, "shared.html");
        let uncut = plan_page(&repo, "uncut.html");
        age(&uncut, 90 * SECS_PER_DAY);
        archive_old(&repo, "a", Some(&sole), 60);
        archive_old(&repo, "b", Some(&shared), 60);
        archive_old(&repo, "c", Some(&shared), 1);

        sweep_now(&repo);

        assert!(!sole.exists(), "the last task naming it was swept");
        assert!(shared.exists(), "a task naming it is still archived");
        assert!(uncut.exists(), "no swept task named it");

        age(&repo.archive_dir().join("c.md"), 60 * SECS_PER_DAY);
        sweep_now(&repo);
        assert!(!shared.exists(), "its last task went in this pass");
        assert!(uncut.exists(), "no swept task named it");
    }

    /// A pending or queued task naming the page keeps it, though every
    /// archived task naming it is swept.
    #[test]
    fn the_archive_sweep_keeps_a_plan_page_a_live_task_names() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-plan-live");
        repo.config.housekeeping.archive_retention_days = 30;
        let pending = plan_page(&repo, "pending.html");
        let queued = plan_page(&repo, "queued.html");
        for (dir, id, page) in [
            (repo.pending_dir(), "p1", &pending),
            (repo.queue_dir(), "q1", &queued),
        ] {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(format!("{id}.md")),
                format!(
                    "---\nid: {id}\ntitle: {id}\ngroup: g\nstage: queued\nplan: {}\n---\n",
                    page.display()
                ),
            )
            .unwrap();
        }
        archive_old(&repo, "a", Some(&pending), 60);
        archive_old(&repo, "b", Some(&queued), 60);

        sweep_now(&repo);

        assert!(!repo.archive_dir().join("a.md").exists());
        assert!(pending.exists(), "a pending task names it");
        assert!(queued.exists(), "a queued task names it");
    }

    /// In a workspace, another clone's task naming the page keeps it.
    #[test]
    fn the_archive_sweep_keeps_a_plan_page_another_clone_names() {
        let (shop, mut shop_2, _root) = crate::commands::testutil::two_clones("retain-plan-clones");
        shop_2.config.housekeeping.archive_retention_days = 30;
        let page = plan_page(&shop, "search.html");
        std::fs::create_dir_all(shop.pending_dir()).unwrap();
        std::fs::write(
            shop.pending_dir().join("s1.md"),
            format!(
                "---\nid: s1\ntitle: s1\ngroup: g\nplan: {}\n---\n",
                page.display()
            ),
        )
        .unwrap();
        archive_old(&shop_2, "a", Some(&page), 60);

        sweep_now(&shop_2);

        assert!(!shop_2.archive_dir().join("a.md").exists());
        assert!(page.exists(), "another clone's task names it");
    }

    /// With `archive_retention_days = 0` the sweep never runs, so no page goes
    /// however old its tasks are.
    #[test]
    fn archive_retention_zero_deletes_no_plan_page() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-plan-zero");
        repo.config.housekeeping.archive_retention_days = 0;
        let page = plan_page(&repo, "old.html");
        archive_old(&repo, "a", Some(&page), 400);

        sweep_now(&repo);

        assert!(repo.archive_dir().join("a.md").exists());
        assert!(page.exists());
    }

    /// A task file that will not parse may still name the page, so a pass
    /// that removed an archived task leaves every candidate page alone while
    /// one sits in this clone's `pending/` or another clone's.
    #[test]
    fn the_archive_sweep_keeps_plan_pages_while_a_task_file_will_not_parse() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-plan-broken");
        repo.config.housekeeping.archive_retention_days = 30;
        let page = plan_page(&repo, "broken.html");
        archive_old(&repo, "a", Some(&page), 60);
        std::fs::create_dir_all(repo.pending_dir()).unwrap();
        let broken = repo.pending_dir().join("b1.md");
        std::fs::write(&broken, format!("---\nid: [b1\nplan: {}\n", page.display())).unwrap();

        sweep_now(&repo);

        assert!(!repo.archive_dir().join("a.md").exists());
        assert!(page.exists(), "a pending file that will not parse names it");

        std::fs::remove_file(&broken).unwrap();
        archive_old(&repo, "c", Some(&page), 60);
        sweep_now(&repo);
        assert!(!page.exists(), "once the file is gone the page is free");
    }

    /// The same, for a file in another clone's `queue/`.
    #[test]
    fn the_archive_sweep_keeps_plan_pages_while_another_clones_file_will_not_parse() {
        let (shop, mut shop_2, _root) =
            crate::commands::testutil::two_clones("retain-plan-clone-broken");
        shop_2.config.housekeeping.archive_retention_days = 30;
        let page = plan_page(&shop, "search.html");
        std::fs::create_dir_all(shop.queue_dir()).unwrap();
        std::fs::write(
            shop.queue_dir().join("s1.md"),
            format!("---\nid: [s1\nplan: {}\n", page.display()),
        )
        .unwrap();
        archive_old(&shop_2, "a", Some(&page), 60);

        sweep_now(&shop_2);

        assert!(!shop_2.archive_dir().join("a.md").exists());
        assert!(page.exists(), "another clone's broken file may name it");
    }

    /// A stale index is rebuilt by the read that starts the pass, before the
    /// lock is taken, so the index is current once the pass ends. Read under
    /// the lock instead, the read cannot take it, falls back to the files
    /// without writing, and leaves the index stale after waiting out its own
    /// hold for `READ_WAIT`.
    #[test]
    fn the_archive_sweep_does_not_wait_on_its_own_lock_for_a_stale_index() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-plan-stale");
        repo.config.housekeeping.archive_retention_days = 30;
        // Written by hand, so no index line covers it.
        let file = repo.archive_dir().join("old.md");
        std::fs::write(&file, "---\nid: old\nstage: done\ngroup: g\n---\n").unwrap();
        age(&file, 60 * SECS_PER_DAY);

        sweep_now(&repo);

        assert!(!file.exists());
        assert!(
            crate::archive_index::is_current(&repo),
            "the sweep read the index under its own lock and left it stale"
        );
    }

    /// A mockup folder under `plans/` holding one image, as a task links it.
    fn mockup_folder(repo: &Repo, name: &str) -> std::path::PathBuf {
        let folder = repo.plans_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("shot.png"), "png").unwrap();
        folder
    }

    /// Archive `id` as an aged task whose text links to a file in `folder`.
    fn archive_linking(repo: &Repo, id: &str, folder: &Path, days: u64) {
        let front = format!("group: g\nnote: see {}/shot.png\n", folder.display());
        crate::archive_index::testutil::archive(repo, id, &front);
        age(
            &repo.archive_dir().join(format!("{id}.md")),
            days * SECS_PER_DAY,
        );
    }

    /// A folder whose only linking task was swept goes in the same pass, one
    /// a task still archived links to stays until that goes too, and one no
    /// swept task linked to stays whatever its age, as does a plan page.
    #[test]
    fn the_archive_sweep_deletes_a_mockup_folder_once_its_last_task_goes() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-mock-last");
        repo.config.housekeeping.archive_retention_days = 30;
        let sole = mockup_folder(&repo, "sole");
        let shared = mockup_folder(&repo, "shared");
        let unlinked = mockup_folder(&repo, "unlinked");
        age(&unlinked, 90 * SECS_PER_DAY);
        let page = plan_page(&repo, "page.html");
        age(&page, 90 * SECS_PER_DAY);
        archive_linking(&repo, "a", &sole, 60);
        archive_linking(&repo, "b", &shared, 60);
        archive_linking(&repo, "c", &shared, 1);

        sweep_now(&repo);

        assert!(!sole.exists(), "the last task linking it was swept");
        assert!(shared.exists(), "a task linking it is still archived");
        assert!(unlinked.exists(), "no swept task linked it");
        assert!(page.exists(), "no swept task named it");

        age(&repo.archive_dir().join("c.md"), 60 * SECS_PER_DAY);
        sweep_now(&repo);
        assert!(!shared.exists(), "its last task went in this pass");
        assert!(unlinked.exists());
    }

    /// A pending or queued task's text linking into the folder keeps it,
    /// though every archived task linking to it is swept.
    #[test]
    fn the_archive_sweep_keeps_a_mockup_folder_a_live_task_links() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-mock-live");
        repo.config.housekeeping.archive_retention_days = 30;
        let pending = mockup_folder(&repo, "pending");
        let queued = mockup_folder(&repo, "queued");
        for (dir, id, folder) in [
            (repo.pending_dir(), "p1", &pending),
            (repo.queue_dir(), "q1", &queued),
        ] {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(format!("{id}.md")),
                format!(
                    "---\nid: {id}\ntitle: {id}\ngroup: g\nstage: queued\n---\n\n\
                     ![shot]({}/shot.png)\n",
                    folder.display()
                ),
            )
            .unwrap();
        }
        archive_linking(&repo, "a", &pending, 60);
        archive_linking(&repo, "b", &queued, 60);

        sweep_now(&repo);

        assert!(!repo.archive_dir().join("a.md").exists());
        assert!(pending.exists(), "a pending task links it");
        assert!(queued.exists(), "a queued task links it");
    }

    /// In a workspace, another clone's pending or queued task keeps it.
    #[test]
    fn the_archive_sweep_keeps_a_mockup_folder_another_clone_links() {
        let (shop, mut shop_2, _root) = crate::commands::testutil::two_clones("retain-mock-clones");
        shop_2.config.housekeeping.archive_retention_days = 30;
        let folder = mockup_folder(&shop, "search");
        std::fs::create_dir_all(shop.pending_dir()).unwrap();
        std::fs::write(
            shop.pending_dir().join("s1.md"),
            format!(
                "---\nid: s1\ntitle: s1\ngroup: g\n---\n{}/shot.png\n",
                folder.display()
            ),
        )
        .unwrap();
        let control = mockup_folder(&shop, "control");
        archive_linking(&shop_2, "a", &folder, 60);
        archive_linking(&shop_2, "z", &control, 60);

        sweep_now(&shop_2);

        assert!(!shop_2.archive_dir().join("a.md").exists());
        assert!(!control.exists(), "only a swept task linked it");
        assert!(folder.exists(), "another clone's pending task links it");
    }

    /// A link into `board-focus-key/` is not a link into `board-focus/`, in
    /// a swept task or a remaining one.
    #[test]
    fn a_link_into_a_longer_folder_name_is_not_a_link_into_the_shorter() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-mock-prefix");
        repo.config.housekeeping.archive_retention_days = 30;
        let short = mockup_folder(&repo, "board-focus");
        let long = mockup_folder(&repo, "board-focus-key");
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("q1.md"),
            format!(
                "---\nid: q1\ntitle: q1\ngroup: g\nstage: queued\n---\n{}/shot.png\n",
                long.display()
            ),
        )
        .unwrap();
        archive_linking(&repo, "a", &short, 60);
        archive_linking(&repo, "b", &long, 60);

        sweep_now(&repo);

        assert!(!short.exists(), "only the longer name is linked by a task");
        assert!(long.exists(), "a queued task links it");
    }

    /// Retention zero sweeps nothing, so no folder goes.
    #[test]
    fn archive_retention_zero_deletes_no_mockup_folder() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-mock-zero");
        repo.config.housekeeping.archive_retention_days = 0;
        let folder = mockup_folder(&repo, "old");
        archive_linking(&repo, "a", &folder, 400);

        sweep_now(&repo);

        assert!(folder.exists());
    }

    /// A folder is kept while a remaining task file will not read, since its
    /// text may link into the folder.
    #[test]
    fn the_archive_sweep_keeps_a_mockup_folder_while_a_task_file_will_not_read() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-mock-broken");
        repo.config.housekeeping.archive_retention_days = 30;
        let folder = mockup_folder(&repo, "broken");
        archive_linking(&repo, "a", &folder, 60);
        std::fs::create_dir_all(repo.pending_dir()).unwrap();
        let bad = repo.pending_dir().join("bad.md");
        std::fs::write(&bad, [0xff, 0xfe, 0xfd]).unwrap();

        sweep_now(&repo);

        assert!(!repo.archive_dir().join("a.md").exists());
        assert!(folder.exists(), "a task that will not read may link it");

        std::fs::remove_file(&bad).unwrap();
        archive_linking(&repo, "c", &folder, 60);
        sweep_now(&repo);
        assert!(!folder.exists(), "once the file is gone the folder is free");
    }

    /// A remaining task's `file://` link keeps the folder, though the path
    /// follows a `/` and would not count as a link in a swept task.
    #[test]
    fn the_archive_sweep_keeps_a_mockup_folder_a_file_url_links() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-mock-url");
        repo.config.housekeeping.archive_retention_days = 30;
        let folder = mockup_folder(&repo, "viaurl");
        std::fs::create_dir_all(repo.pending_dir()).unwrap();
        std::fs::write(
            repo.pending_dir().join("p1.md"),
            format!(
                "---\nid: p1\ntitle: p1\ngroup: g\n---\n![today](file://{}/shot.png)\n",
                folder.display()
            ),
        )
        .unwrap();
        let control = mockup_folder(&repo, "control");
        archive_linking(&repo, "a", &folder, 60);
        archive_linking(&repo, "z", &control, 60);

        sweep_now(&repo);

        assert!(!repo.archive_dir().join("a.md").exists());
        assert!(!control.exists(), "only a swept task linked it");
        assert!(folder.exists(), "a pending task links it by file:// URL");
    }

    /// A remaining task that names the folder with no slash after it, at a
    /// line end or before a full stop, keeps it.
    #[test]
    fn the_archive_sweep_keeps_a_mockup_folder_a_task_names_without_a_slash() {
        let (mut repo, _root) = crate::commands::testutil::fixture("retain-mock-bare");
        repo.config.housekeeping.archive_retention_days = 30;
        let ending = mockup_folder(&repo, "ending");
        let stopped = mockup_folder(&repo, "stopped");
        let control = mockup_folder(&repo, "control");
        std::fs::create_dir_all(repo.pending_dir()).unwrap();
        std::fs::write(
            repo.pending_dir().join("p1.md"),
            format!(
                "---\nid: p1\ntitle: p1\ngroup: g\n---\nmockups in {}\nand {}.\n",
                ending.display(),
                stopped.display()
            ),
        )
        .unwrap();
        archive_linking(&repo, "a", &ending, 60);
        archive_linking(&repo, "b", &stopped, 60);
        archive_linking(&repo, "z", &control, 60);

        sweep_now(&repo);

        assert!(!control.exists(), "only a swept task linked it");
        assert!(ending.exists(), "a pending task names it at a line end");
        assert!(
            stopped.exists(),
            "a pending task names it before a full stop"
        );
    }

    /// A candidate that is a symlink to a folder is not followed: the target
    /// and its file survive.
    #[cfg(unix)]
    #[test]
    fn the_archive_sweep_never_deletes_through_a_symlinked_folder() {
        let (mut repo, root) = crate::commands::testutil::fixture("retain-mock-symlink");
        repo.config.housekeeping.archive_retention_days = 30;
        let target = root.join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep.png"), "png").unwrap();
        let link = repo.plans_dir().join("linked");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        archive_linking(&repo, "a", &link, 60);

        sweep_now(&repo);

        assert!(!repo.archive_dir().join("a.md").exists());
        assert!(target.join("keep.png").exists(), "the target was followed");
    }

    /// `names_folder` accepts a path that ends the text, a sentence or a
    /// bracket, and any prefix, but not a longer folder name.
    #[test]
    fn names_folder_stops_at_a_name_that_goes_on() {
        let prefix = "/h/plans/";
        for text in [
            "see /h/plans/one",
            "see /h/plans/one.",
            "(/h/plans/one)",
            "file:///h/plans/one/x.png",
            "/h/plans/one\n",
        ] {
            assert!(names_folder(text, prefix, "one"), "{text}");
        }
        for text in [
            "/h/plans/one-key/x",
            "/h/plans/ones",
            "/h/plans/one_2",
            "/h/plans/",
        ] {
            assert!(!names_folder(text, prefix, "one"), "{text}");
        }
    }

    /// `linked_folders` reads a name up to its slash, and only after a
    /// non-path character.
    #[test]
    fn linked_folders_reads_whole_names_only() {
        let prefix = "/h/plans/";
        let text = "![a](/h/plans/one/x.png) \"/h/plans/two/\" /h/plans/page.html \
                    /h/plans/ /h/plans/../x /other/h/plans/three/y /h/plans/four";
        let found: Vec<_> = linked_folders(text, prefix).into_iter().collect();
        assert_eq!(found, ["one", "two"]);
    }

    /// What [`sweep_for_start`] does for each kind of start, with a sweep that
    /// records that it ran. Bare `spoolway` must get its guard back while the
    /// sweep is still held, which an inline sweep could not do: the call
    /// would never return.
    #[test]
    fn a_screen_start_sweeps_in_the_background_and_others_inline() {
        let (repo, _root_guard) = crate::status::testutil::fixture("retain-sweep-for-start");

        let ran = Arc::new(AtomicBool::new(false));
        let (release, held) = mpsc::channel::<()>();
        let flag = Arc::clone(&ran);
        let guard = sweep_for_start(&repo, false, true, move |_| {
            held.recv_timeout(Duration::from_secs(10)).unwrap();
            flag.store(true, Ordering::SeqCst);
        });
        assert!(guard.is_some());
        assert!(!ran.load(Ordering::SeqCst), "the screen waited for it");
        release.send(()).unwrap();
        drop(guard);
        assert!(ran.load(Ordering::SeqCst), "dropping did not wait for it");

        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        let guard = sweep_for_start(&repo, false, false, move |_| {
            flag.store(true, Ordering::SeqCst)
        });
        assert!(guard.is_none());
        assert!(ran.load(Ordering::SeqCst), "another command did not sweep");

        for screen in [false, true] {
            let ran = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&ran);
            let guard = sweep_for_start(&repo, true, screen, move |_| {
                flag.store(true, Ordering::SeqCst)
            });
            assert!(guard.is_none());
            assert!(!ran.load(Ordering::SeqCst), "a lenient command swept");
        }
    }
}
