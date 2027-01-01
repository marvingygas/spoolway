//! The `[issue_tracking]` hook: one script a project names, run on seven
//! events. Four are stages a task can come to rest on — `queued`, `blocked`,
//! `paused` and `done` — which `crate::pipeline::RESERVED` lists along with
//! `hook_failed`: they are the states nothing inside a pipeline file can
//! already put a `run:` step on, since none of them is a step a pipeline may
//! declare. `hook_failed` fires no event of its own, because the hook that
//! would report it is the one that just failed. The other three are not task
//! stages at all: `open`, which [`open_ticket`] runs from `queue add` itself
//! (waiting for it) and from a job firing a routine (not waiting), before any
//! of the four could ever fire; `fetch`, which [`fetch_issue`] runs
//! synchronously from `spoolway issue show`, before any task tied to the
//! issue it names even exists; and `started`, which [`fire`] runs once a task
//! actually leaves `queued` for its entry step — see
//! `crate::pipeline::STARTED` for why this is not a reserved stage, only ever
//! fired and gated from inside the `queued` arm of
//! `crate::dispatch::Dispatcher::route_reserved_stage`. A hook proves
//! itself on these real events alone — there is no `check` event asking it
//! to prove itself ahead of time; a failing event already stops the task on
//! `hook_failed` with the reason named (see `crate::dispatch::Dispatcher::tracking_gate`).
//! No hook runs unbounded: `open` and `fetch` stop at [`OPEN_FETCH_TIMEOUT`],
//! every event that fires on a task — `queued`, `started`, `done`, `blocked`
//! and `paused` — at [`LIFECYCLE_TIMEOUT`], both fixed.
//!
//! This reuses [`crate::command_step::Runs`] rather than reinventing a second
//! way to spawn something detached and read its exit code back on a later
//! pass — a hook run is the same shape as a `run:` step's. It gets its own
//! directory, `tracking/` rather than `commands/`, so a project checking on a
//! stuck ticket integration never has to sift through build logs to find it.
//!
//! An `open` run belongs to the task id it opens a ticket for, and any caller
//! that finds one already going adopts it rather than starting a second: a
//! `queue add` stopped while its hook ran, or a dispatcher killed during a
//! firing, leaves the hook running, and the next caller adopts that run (a
//! `queue add` waits on it, a job firing asks again each pass) and reads its
//! answer. Two tickets can no longer open for one task.
//!
//! Firing is idempotent for a run's whole lifetime: [`fire`] starts a run
//! only while [`RunState::Fresh`] holds. `queued`, `paused` and `blocked`
//! are stages a task can sit on for many passes in a row, which is exactly
//! what that guards: without it every pass sitting on `blocked` would open a
//! second ticket. The one exception is a run killed without an exit code,
//! [`RunState::Interrupted`]: [`fire`] starts it again, up to
//! [`MAX_HOOK_KILLS`] runs in a row, so a hook that did open a ticket before
//! a reboot killed it may open a second one. The one caller that ever calls
//! [`Runs::forget`] is [`forget`] — a non-zero exit on `queued`, `started` or
//! `done` moves the task to `hook_failed` (see
//! `crate::dispatch::Dispatcher::tracking_gate`), and [`forget`] is what
//! `spoolway resume` calls to undo that hold, so the very
//! next pass's [`fire`] starts the hook over rather than reading the same
//! stale exit code forever. [`open_ticket`] needs none of that: its callers are
//! `queue add` and a job firing a routine, and each means "run this now" every time
//! it calls at all — a task already naming a `ticket:` is what its own
//! caller, `queue::open_tickets`, reads as "already open" and skips before
//! this is ever reached.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::command_step::{RunState, Runs};
use crate::repo::Repo;
use crate::task::Task;

/// Directory under the project's home holding one hook run's pid, exit code
/// and log per task per event — see [`crate::repo::Repo::tracking_dir`].
pub const TRACKING_DIR: &str = "tracking";

fn runs(repo: &Repo) -> Runs {
    Runs::new(&repo.tracking_dir())
}

/// How long an `open` or `fetch` hook may run. A person waits on `fetch` and
/// on a `queue add`'s `open`, and a job firing's `open` holds up its own
/// routine, and they ask one tracker one question, so a minute is far past a
/// healthy answer.
/// Fixed, like [`LOGIN_TIMEOUT`], and with no setting: a limit a project
/// could raise is a limit a project would raise until the hang came back.
pub const OPEN_FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a `queued`, `started`, `done`, `blocked` or `paused` hook may
/// run. Longer than [`OPEN_FETCH_TIMEOUT`] because nobody waits at a prompt
/// for these and a project may do real work in one, such as syncing a board.
/// Past it the task pauses (or, for `blocked` and `paused`, the stop is
/// recorded) rather than waiting for ever on a hook that will not exit.
pub const LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// A duration in whole minutes, or seconds under a minute: `2m`, `10m`, `45s`.
/// The one wording the queue row and the pause reason share, so the limit
/// reads the same where a person sees it twice.
pub fn minutes(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m", secs / 60)
    }
}

/// The error `queue add` fails with when the `open` hook ran past
/// [`OPEN_FETCH_TIMEOUT`]. Its own type so a job firing can record the minute
/// as failed instead of trying again on the next pass.
#[derive(Debug)]
pub struct OpenTimedOut(pub String);

impl std::fmt::Display for OpenTimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OpenTimedOut {}

/// Poll `key` until its run settles, or `limit` has passed, in which case the
/// run's whole process group is killed and `None` comes back.
///
/// The deadline is measured from this call, not off the run's files: the
/// caller started the run a moment ago, and a stale pid file from an earlier
/// run cannot make a fresh one look overdue.
fn wait_settled(runs: &Runs, key: &str, limit: Duration) -> Option<RunState> {
    let started = std::time::Instant::now();
    loop {
        match runs.state(key) {
            RunState::Fresh | RunState::Running => {
                if started.elapsed() >= limit {
                    // `stop` signals the group the run leads, so a child the
                    // hook backgrounded dies with it, and clears the files.
                    runs.stop(key);
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            settled => return Some(settled),
        }
    }
}

/// The exit code recorded for a `blocked` or `paused` hook stopped at its
/// limit: `124`, the code `timeout(1)` uses for the same thing.
const TIMED_OUT_CODE: i32 = 124;

/// Whether the `event` hook for `task` has outlived [`LIFECYCLE_TIMEOUT`]; if
/// so, kill it and answer how long it ran, so the dispatcher can say so.
/// `None` for a run that is not going, or is still inside its limit.
///
/// For `queued`, `started` and `done` the caller moves the task to
/// `hook_failed` and the run's files are left cleared. A `blocked` or
/// `paused` hook holds nothing, so nothing stops; it is recorded as exited
/// [`TIMED_OUT_CODE`] instead, the way a non-zero exit is, so [`fire`] does
/// not start it again and [`failures`] names it.
pub fn stop_if_overdue(repo: &Repo, task: &Task, event: &str) -> Option<Duration> {
    let key = Runs::key(event, task.id());
    let runs = runs(repo);
    if runs.state(&key) != RunState::Running {
        return None;
    }
    let ran = runs.elapsed(&key)?;
    if ran < LIFECYCLE_TIMEOUT {
        return None;
    }
    // The log is kept — `stop` clears the pid and exit files only — so the
    // stop can still quote what the hook printed before it hung.
    runs.stop(&key);
    if !STOPPING_EVENTS.contains(&event) {
        let _ = runs.record_exit(&key, TIMED_OUT_CODE);
    }
    Some(ran)
}

/// The lifecycle hook `task` is waiting on right now and how long it has
/// run, for the queue row. `None` when no hook of the task is going.
pub fn running_hook(repo: &Repo, task: &Task) -> Option<(&'static str, Duration)> {
    let runs = runs(repo);
    ["queued", "started", "done"].into_iter().find_map(|event| {
        let key = Runs::key(event, task.id());
        (runs.state(&key) == RunState::Running)
            .then(|| (event, runs.elapsed(&key).unwrap_or_default()))
    })
}

/// The hook script this project has named, resolved inside `.spoolway/hooks/`
/// in the checkout — never a path, so a hook can only ever name a script this
/// project ships in that one directory. `None` when `hook` is blank (no issue
/// tracking) or when it is not a bare filename at all — see
/// [`is_bare_filename`] — rather than joining it onto the hooks directory and
/// trusting whatever comes out.
fn hook_path(repo: &Repo) -> Option<PathBuf> {
    hook_path_in(&repo.checkout, &repo.config.issue_tracking.hook)
}

/// [`hook_path`], against a checkout and a hook name directly rather than a
/// [`Repo`] — what `doctor` needs, since it checks its own freshly loaded
/// [`crate::config::Config`] rather than `repo.config`.
pub fn hook_path_in(checkout: &Path, hook: &str) -> Option<PathBuf> {
    let named = hook.trim();
    if named.is_empty() || !is_bare_filename(named) {
        return None;
    }
    Some(hooks_dir_in(checkout).join(named))
}

/// `.spoolway/hooks/` under `checkout` — the one place that subdirectory is
/// ever joined onto one. Every reader of a specific hook script goes through
/// [`hook_path_in`], which joins onto this rather than repeating the literal.
pub(crate) fn hooks_dir_in(checkout: &Path) -> PathBuf {
    crate::config::setup_dir_in(checkout).join("hooks")
}

/// Whether `name` is exactly one ordinary path component, which is the whole
/// of what makes `hook_path`'s join safe. A `hook` reaching here from a
/// hand-edited `config.toml` is not `spoolway config set`'s to have validated
/// first, so this is checked again at the one place the value is actually
/// turned into a path rather than trusted because of where it came from.
/// `spoolway doctor` calls this too, so a project naming something else finds
/// out without a hook ever silently failing to run.
///
/// Two checks, not one. The separator scan keeps `a\b.sh` out on every
/// platform, since `\` is not a path separator off Windows and
/// [`std::path::Component`] would read the whole thing as one `Normal`
/// component. The component check is what a scan for `/`, `\`, `.` and `..`
/// misses: `C:evil.ps1`, which `Path::join` on Windows resolves as
/// drive-relative outside the hooks directory (review finding 56). A single
/// `Component::Normal` is none of those — no separator, no `.`/`..`, no drive
/// or root prefix.
pub(crate) fn is_bare_filename(name: &str) -> bool {
    if name.contains('/') || name.contains('\\') {
        return false;
    }
    let mut components = std::path::Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

/// Why `hook` can never run, or `None` when it is blank or a bare filename.
///
/// What `spoolway doctor` fails on and what `spoolway config set` refuses, so
/// the two say the same thing. The text starts at the verb, for each caller to
/// put its own subject in front of.
pub(crate) fn not_bare_filename_problem(hook: &str) -> Option<String> {
    let hook = hook.trim();
    (!hook.is_empty() && !is_bare_filename(hook)).then(|| {
        format!(
            "names `{hook}`, which is not a bare filename — a hook only ever runs a script \
             inside .spoolway/hooks/, so this can never run. use a bare name, or clear hook to \
             switch issue tracking off."
        )
    })
}

/// What one `open` hook call came back with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenResult {
    /// No hook is configured at all — `queue add` runs no process, and
    /// whatever the caller already had for `epic`/`ticket` is unchanged.
    NoHook,
    /// The hook exited zero and answered. `slug` and `url` are two more
    /// optional lines it may add; a hook writing neither reads back blank,
    /// exactly as a missing `epic=` does. All four are opaque here — `queue
    /// add` does the checking:
    ///
    /// - `slug` feeds naming only, so it is consulted only when
    ///   `issue_tracking.key_in_names` is on, and dropped unless it passes
    ///   [`crate::config::check_id`]'s alphabet and is at most `SLUG_MAX_LEN`
    ///   characters (see `accept_slug` in `commands::queue`).
    /// - `url` is stored on the task whatever the flag says — it is there for
    ///   `terminal-names` to use later — and dropped unless it is an absolute
    ///   `http`/`https` address.
    ///
    /// A failing check is reported and the value dropped; the batch is never
    /// refused over one.
    Answered {
        epic: String,
        ticket: String,
        slug: String,
        url: String,
    },
    /// The hook exited non-zero, or ended without a code at all — the same
    /// [`RunState::Interrupted`] a command step's own run can end in.
    Failed { exit_code: Option<i32> },
    /// The hook was still running after [`OPEN_FETCH_TIMEOUT`] and was
    /// killed. `queue add` fails the whole add, as it does for any failing
    /// `open` hook, and a job firing fails that minute's firing.
    TimedOut,
    /// The hook is still running inside its limit and the caller asked not
    /// to wait ([`OpenWait::Poll`]). `started` is whether this call started
    /// it, as against finding it already going.
    Pending { started: bool },
}

/// Whether [`open_ticket`] waits for a running hook to settle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenWait {
    /// Block until the hook settles or its limit passes — `queue add`, which
    /// has nothing else to do and reports the ticket before it exits.
    Block,
    /// Return [`OpenResult::Pending`] while the hook runs — the dispatcher's
    /// pass, which has every other task to move and asks again on its next
    /// pass. The settled run's files are left in place, so a batch of
    /// several tasks answered across passes finds the earlier answers again
    /// instead of running their hooks a second time; see [`settle_opens`].
    Poll,
}

/// The error a job firing stops with while an `open` hook is still running:
/// not a failure, only "ask again on a later pass". Its own type so
/// `crate::jobs::fire_due` can tell it from one.
#[derive(Debug)]
pub struct OpenPending {
    /// The task id the hook is opening a ticket for.
    pub task: String,
    /// Whether this call started the hook; a later pass finding it still
    /// going says nothing again.
    pub started: bool,
}

impl std::fmt::Display for OpenPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the open hook for `{}` is still running — it is asked again on the next pass",
            self.task
        )
    }
}

impl std::error::Error for OpenPending {}

/// Run the `open` hook for one task and return what it said, or that it is
/// still running.
///
/// Its callers are `queue add` and a job firing a routine, and each means
/// "open the ticket now", so unlike [`fire`] it does not treat a finished
/// run's exit code as settling anything. What it does look at first is a run
/// of this task's `open` already on disk. It reads a finished run's exit code
/// only for a run this binary started and nobody has read yet (see
/// [`opened_path`]). By the state of that run:
///
/// - Running: wait for it ([`OpenWait::Block`]) or answer
///   [`OpenResult::Pending`] ([`OpenWait::Poll`]), against the limit counted
///   from when that run started, not from this call.
/// - Exited or interrupted, not yet read: read its answer. Left by a caller
///   that was stopped before it could.
/// - Nothing there, or a finished run nobody here asked for — one a binary
///   from before the hook ran in the background left behind, or one already
///   read: start one. Reading such a run as the answer would report a past
///   failure without running the hook.
///
/// A settled run is forgotten once read under [`OpenWait::Block`]; under
/// [`OpenWait::Poll`] the caller does it with [`settle_opens`], once the
/// whole batch has been answered. Either way the outcome is written to the
/// run's marker first, so a second `Block` caller still waiting on the same
/// run when it is forgotten gets the same answer and not a timeout.
/// `group_size` and `group_epic` become
/// `SPOOLWAY_GROUP_SIZE` and `SPOOLWAY_EPIC`; `depends_tickets` becomes
/// `SPOOLWAY_DEPENDS_TICKETS`, already resolved by the caller — see
/// `queue::open_tickets`, which is what walks a submission in the order that
/// makes that possible at all.
#[allow(clippy::too_many_arguments)]
pub fn open_ticket(
    repo: &Repo,
    task: &Task,
    group_size: usize,
    group_epic: &str,
    depends_tickets: &str,
    group_description: &str,
    task_file: &str,
    wait: OpenWait,
) -> Result<OpenResult> {
    let Some(hook) = hook_path(repo) else {
        return Ok(OpenResult::NoHook);
    };

    let dir = repo.tracking_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let key = Runs::key("open", task.id());
    let out_path = dir.join(format!("{key}.out"));
    let runs = runs(repo);

    let marker = opened_path(&dir, &key);
    // A finished run is only an answer while its marker still says nobody has
    // read it; otherwise it is an old one and the hook has to run.
    if matches!(
        runs.state(&key),
        RunState::Exited(_) | RunState::Interrupted
    ) && std::fs::read_to_string(&marker).ok().as_deref() != Some(MARKER_WAITING)
    {
        let _ = runs.forget(&key);
    }

    let mut started = false;
    if runs.state(&key) == RunState::Fresh {
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::write(&marker, MARKER_WAITING);
        let mut env = open_env(
            repo,
            task,
            group_size,
            group_epic,
            depends_tickets,
            group_description,
            task_file,
        );
        env.insert("SPOOLWAY_OUT".to_string(), out_path.display().to_string());
        let run_line = crate::platform::quote(&hook.display().to_string());
        runs.start(&key, &run_line, &repo.root, &env)?;
        started = true;
    }

    let state = match runs.state(&key) {
        RunState::Fresh | RunState::Running => {
            let left = OPEN_FETCH_TIMEOUT.saturating_sub(runs.elapsed(&key).unwrap_or_default());
            // A run past its limit is stopped here for either caller, so a
            // pass that finds an adopted hook overdue ends it the same way
            // a blocked `queue add` does.
            let overdue = left.is_zero();
            if wait == OpenWait::Poll && !overdue {
                return Ok(OpenResult::Pending { started });
            }
            let settled = if overdue {
                runs.stop(&key);
                None
            } else {
                wait_open(&runs, &key, &marker, left, Duration::from_millis(25))
            };
            match settled {
                Some(state) => state,
                None => return Ok(OpenResult::TimedOut),
            }
        }
        settled => settled,
    };

    let result = match state {
        RunState::Exited(0) => {
            let Answer {
                epic,
                ticket,
                slug,
                url,
            } = read_answer(&out_path);
            OpenResult::Answered {
                epic,
                ticket,
                slug,
                url,
            }
        }
        RunState::Exited(code) => OpenResult::Failed {
            exit_code: Some(code),
        },
        RunState::Interrupted => OpenResult::Failed { exit_code: None },
        RunState::Fresh | RunState::Running => unreachable!("the match above only settles"),
    };
    if wait == OpenWait::Block {
        forget_read(&runs, &marker, &key);
    }
    Ok(result)
}

/// The file beside an `open` run that says whether its answer is still to be
/// read, and afterwards what that answer was. [`MARKER_WAITING`] from the
/// moment this binary starts the run; the outcome, as [`outcome_text`] spells
/// it, once a caller has read the settled run and forgotten it.
fn opened_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.opened"))
}

/// What an `open` run's marker holds until its answer is read.
const MARKER_WAITING: &str = "waiting";

/// A settled state as an `open` run's marker spells it, or `None` for one
/// that is not settled.
fn outcome_text(state: RunState) -> Option<String> {
    match state {
        RunState::Exited(code) => Some(format!("exit {code}")),
        RunState::Interrupted => Some("interrupted".to_string()),
        RunState::Fresh | RunState::Running => None,
    }
}

/// The inverse of [`outcome_text`].
fn outcome_state(text: &str) -> Option<RunState> {
    match text.trim() {
        "interrupted" => Some(RunState::Interrupted),
        other => other
            .strip_prefix("exit ")
            .and_then(|code| code.parse().ok())
            .map(RunState::Exited),
    }
}

/// Record the outcome of the settled `open` run `key` in its `marker`, then
/// forget the run. Anything not settled is only forgotten.
fn forget_read(runs: &Runs, marker: &Path, key: &str) {
    if let Some(text) = outcome_text(runs.state(key)) {
        let _ = std::fs::write(marker, text);
    }
    let _ = runs.forget(key);
}

/// [`wait_settled`] for an `open` run that another caller may settle and
/// forget while this one waits: two `queue add`s of one id adopt one run, and
/// the first to read it clears its files. Files gone with the outcome in the
/// `marker` is that run's answer, handed on; files gone without one is a run
/// somebody stopped, which is a timeout here too.
fn wait_open(
    runs: &Runs,
    key: &str,
    marker: &Path,
    limit: Duration,
    poll: Duration,
) -> Option<RunState> {
    let started = std::time::Instant::now();
    loop {
        match runs.state(key) {
            RunState::Fresh | RunState::Running => {
                if let Some(state) = std::fs::read_to_string(marker)
                    .ok()
                    .and_then(|text| outcome_state(&text))
                    && runs.state(key) == RunState::Fresh
                {
                    return Some(state);
                }
                if started.elapsed() >= limit {
                    runs.stop(key);
                    return None;
                }
                std::thread::sleep(poll);
            }
            settled => return Some(settled),
        }
    }
}

/// Forget the `open` runs of `tasks` once a batch polled with
/// [`OpenWait::Poll`] has been answered or has failed, so the next firing of
/// the same ids opens fresh tickets instead of reading these answers again.
/// Not called while the batch is still pending: the answers already in are
/// what the next pass needs to skip those hooks.
pub fn settle_opens(repo: &Repo, tasks: &[Task]) {
    let runs = runs(repo);
    let dir = repo.tracking_dir();
    for task in tasks {
        let key = Runs::key("open", task.id());
        forget_read(&runs, &opened_path(&dir, &key), &key);
    }
}

/// Every `open` hook running right now, by task id, with how long it has run.
fn running_opens(repo: &Repo) -> Vec<(String, Duration)> {
    let runs = runs(repo);
    let mut found: Vec<(String, Duration)> = runs
        .keys_by_task()
        .into_keys()
        .filter_map(|id| {
            let key = Runs::key("open", &id);
            (runs.state(&key) == RunState::Running)
                .then(|| (id, runs.elapsed(&key).unwrap_or_default()))
        })
        .collect();
    found.sort();
    found
}

/// The `open` hooks running right now for task ids that are not in the queue
/// yet — a routine's firing that is waiting on its ticket, or a `queue add`
/// that was stopped — with how long each has run. For the queue row that
/// names them.
pub fn opening(repo: &Repo, queued: &[Task]) -> Vec<(String, Duration)> {
    let mut found = running_opens(repo);
    found.retain(|(id, _)| !queued.iter().any(|task| task.id() == id));
    found
}

/// Whether any `open` hook is running, for a dispatcher deciding whether it
/// may stop: one that left now would leave a hung hook with nothing to end it.
pub fn any_open_running(repo: &Repo) -> bool {
    !running_opens(repo).is_empty()
}

/// Stop each running `open` hook past [`OPEN_FETCH_TIMEOUT`] whose task is not
/// in `waited_on` — the ids a job's firing is asking about itself — and say
/// how long each had run. Such a hook belongs to a `queue add` that was
/// stopped, or to a firing that was dropped (its job disabled or deleted, or
/// the routine edited so it no longer queues). A hook inside its limit is
/// left alone, and so is a settled one, whose answer the next caller reads.
/// Stopping signals the hook's whole process group, as for a job's.
pub fn stop_overdue_strays(
    repo: &Repo,
    waited_on: &std::collections::BTreeSet<String>,
) -> Vec<(String, Duration)> {
    let runs = runs(repo);
    running_opens(repo)
        .into_iter()
        .filter(|(id, ran)| *ran >= OPEN_FETCH_TIMEOUT && !waited_on.contains(id))
        .inspect(|(id, _)| runs.stop(&Runs::key("open", id)))
        .collect()
}

/// Every variable every event carries — `spoolway hook contract` prints this
/// table first, before any event's own.
pub(crate) const COMMON_EVENT_VARS: &[(&str, &str)] = &[
    ("SPOOLWAY_EVENT", "which of the seven events this run is"),
    (
        "SPOOLWAY_PROJECT_KEY",
        "`issue_tracking.project_key`, verbatim, opaque to spoolway",
    ),
];

/// Every variable [`open_env`] adds beyond [`COMMON_EVENT_VARS`], plus the
/// three [`open_ticket`] inserts itself once `open_env`'s own map comes back
/// — kept beside the function that builds them rather than copied into
/// `commands::hook`, so `spoolway hook contract` renders this table instead
/// of a second copy of it.
/// `tests::open_and_dispatch_vars_match_a_real_environment` is what checks
/// the two never drift apart.
pub(crate) const OPEN_EVENT_VARS: &[(&str, &str)] = &[
    ("SPOOLWAY_TASK", "the id it is about to be queued under"),
    ("SPOOLWAY_SOURCE", "the task's own `source:`"),
    ("SPOOLWAY_GROUP", "its `group:`"),
    (
        "SPOOLWAY_GROUP_DESCRIPTION",
        "its group's own `group_description:`, if one was set",
    ),
    ("SPOOLWAY_BRANCH", "its `branch:`"),
    ("SPOOLWAY_TITLE", "its title"),
    (
        "SPOOLWAY_TASK_FILE",
        "the task's path while this hook runs; blank when it has no file of its own",
    ),
    (
        "SPOOLWAY_GROUP_SIZE",
        "how many tasks this group is opening at once",
    ),
    (
        "SPOOLWAY_LABELS",
        "its `labels:`, comma-joined, empty when it has none",
    ),
    (
        "SPOOLWAY_EPIC",
        "the group's already-open epic, if this is not its first task",
    ),
    (
        "SPOOLWAY_DEPENDS_TICKETS",
        "tickets of the tasks this one's `depends_on:` names",
    ),
    (
        "SPOOLWAY_OUT",
        "where to write the answer: `epic=`, `ticket=`, `slug=` and `url=` lines, any \
         order, all optional",
    ),
];

/// The environment [`open_ticket`] runs its hook with — everything
/// [`build_env`] gives the four dispatch events that also makes sense before
/// a task has ever moved: no `SPOOLWAY_FROM`, since nothing has happened to
/// this task yet to name.
///
/// `task_file` is handed in rather than read off `task.path`: at the moment
/// this hook runs the task has not been written to the queue yet — `task.
/// path` already names where `validate_batch` intends to save it, a file
/// that does not exist until after every task in the batch has opened
/// its ticket. The caller passes the path the task actually sits at
/// right now instead, which is what usually makes `SPOOLWAY_TASK_FILE` a
/// path a hook can open — usually, not always: a task with no file of
/// its own at all, such as a `queue add --from -` stream entry, has nothing
/// truthful to hand over, and the caller passes the empty string for that
/// case rather than a name nothing can open. `group_description` is
/// likewise the caller's to resolve — `open_tickets` reads it off whichever
/// task in the group set it,
/// this task's own frontmatter included.
fn open_env(
    repo: &Repo,
    task: &Task,
    group_size: usize,
    group_epic: &str,
    depends_tickets: &str,
    group_description: &str,
    task_file: &str,
) -> BTreeMap<String, String> {
    let front = &task.front;
    BTreeMap::from([
        ("SPOOLWAY_TASK".to_string(), task.id().to_string()),
        ("SPOOLWAY_EVENT".to_string(), "open".to_string()),
        (
            "SPOOLWAY_SOURCE".to_string(),
            front.source.clone().unwrap_or_default(),
        ),
        (
            "SPOOLWAY_GROUP".to_string(),
            front.group.clone().unwrap_or_default(),
        ),
        (
            "SPOOLWAY_GROUP_DESCRIPTION".to_string(),
            group_description.to_string(),
        ),
        (
            "SPOOLWAY_BRANCH".to_string(),
            front.branch.clone().unwrap_or_default(),
        ),
        ("SPOOLWAY_TITLE".to_string(), front.title.clone()),
        ("SPOOLWAY_TASK_FILE".to_string(), task_file.to_string()),
        (
            "SPOOLWAY_PROJECT_KEY".to_string(),
            repo.config.issue_tracking.project_key.clone(),
        ),
        ("SPOOLWAY_GROUP_SIZE".to_string(), group_size.to_string()),
        ("SPOOLWAY_LABELS".to_string(), front.labels.join(",")),
        ("SPOOLWAY_EPIC".to_string(), group_epic.to_string()),
        (
            "SPOOLWAY_DEPENDS_TICKETS".to_string(),
            depends_tickets.to_string(),
        ),
    ])
}

/// Everything a hook script may leave at `SPOOLWAY_OUT` on the `open` event.
/// Every field is optional and order does not matter — a script that wrote
/// none of them reads back as four blank strings rather than an error, the
/// same way a group of one told to skip the epic already does.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Answer {
    pub epic: String,
    pub ticket: String,
    /// The short handle for `issue_tracking.key_in_names`; blank when the
    /// hook writes no `slug=` line.
    pub slug: String,
    /// The issue's web address, stored for `terminal-names` to use later;
    /// blank when the hook writes no `url=` line.
    pub url: String,
}

/// Parse the `epic=`, `ticket=`, `slug=` and `url=` lines a hook script
/// leaves at `SPOOLWAY_OUT`, in any order, each optional.
fn read_answer(path: &Path) -> Answer {
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    let mut answer = Answer::default();
    for line in raw.lines() {
        if let Some(value) = line.strip_prefix("epic=") {
            answer.epic = value.trim().to_string();
        } else if let Some(value) = line.strip_prefix("ticket=") {
            answer.ticket = value.trim().to_string();
        } else if let Some(value) = line.strip_prefix("slug=") {
            answer.slug = value.trim().to_string();
        } else if let Some(value) = line.strip_prefix("url=") {
            answer.url = value.trim().to_string();
        }
    }
    answer
}

/// What one synchronous `fetch` hook call came back with — see
/// [`fetch_issue`], the command it backs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchResult {
    /// No hook is configured at all.
    NoHook,
    /// A hook is configured, but its own script names no `fetch` event
    /// anywhere in it — see [`has_fetch_branch`]. Caught before the hook is
    /// ever run: an unmodified script — every install's, until somebody adds
    /// the branch — falls through its own event dispatch to the same
    /// `exit 0` every event outside `open`/`blocked`/`paused` already takes,
    /// which would read as "fetched an issue with nothing on it" rather than
    /// "never implemented" if this only found out by running it.
    NoFetchBranch,
    /// The hook exited zero and wrote something to `SPOOLWAY_OUT`.
    Answered(String),
    /// The hook exited non-zero, or ended without a code at all — the same
    /// [`RunState::Interrupted`] a command step's own run can end in.
    Failed { exit_code: Option<i32> },
    /// The hook was still running after [`OPEN_FETCH_TIMEOUT`] and was
    /// killed, so nothing was read.
    TimedOut,
}

/// Every variable [`fetch_env`] adds beyond [`COMMON_EVENT_VARS`], plus
/// `SPOOLWAY_OUT`, which [`fetch_issue`] inserts itself once `fetch_env`'s
/// own map comes back — see [`OPEN_EVENT_VARS`] for why this lives beside
/// the function it describes rather than in `commands::hook`.
pub(crate) const FETCH_EVENT_VARS: &[(&str, &str)] = &[
    (
        "SPOOLWAY_REF",
        "the reference exactly as typed — never parsed by spoolway",
    ),
    (
        "SPOOLWAY_OUT",
        "where to write the answer: whatever this prints as JSON",
    ),
];

/// The environment [`fetch_issue`] runs its hook with, minus `SPOOLWAY_OUT`
/// — added by the caller once the tracking directory it points into exists,
/// the same split [`open_env`] and [`open_ticket`] keep.
fn fetch_env(reference: &str, project_key: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("SPOOLWAY_EVENT".to_string(), "fetch".to_string()),
        ("SPOOLWAY_REF".to_string(), reference.to_string()),
        ("SPOOLWAY_PROJECT_KEY".to_string(), project_key.to_string()),
    ])
}

/// A filesystem-safe stem for one `fetch` run's tracking files, keyed on the
/// issue reference rather than a task id — `spoolway issue show` runs before
/// any task naming the issue exists, so there is no task to key on.
///
/// [`Runs::key`]'s `<step> · <reference>` cannot be used here: the shipped
/// `github.sh` hook takes a URL, so a URL is the natural thing to type, and a
/// raw `/` in it would put the `.pid` file under a directory that does not
/// exist — the run then fails after the wait while the hook keeps going — and
/// a `../` in it would write those files outside `tracking/` altogether
/// (review finding 18). The reference still reaches the hook verbatim through
/// `SPOOLWAY_REF`; only the stem is reduced, to a slug plus a hash tail so
/// two references that slug alike (`o/r#42` and `o/r/issues/42`) keep their
/// own files.
fn fetch_key(reference: &str) -> String {
    use std::hash::{Hash, Hasher};

    let slug: String = reference
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug: String = slug.chars().take(60).collect();

    let mut hasher = std::hash::DefaultHasher::new();
    reference.hash(&mut hasher);
    format!("fetch-{slug}-{:x}", hasher.finish())
}

/// Run the `fetch` hook for one issue reference, synchronously, and return
/// what it wrote to `SPOOLWAY_OUT` — `spoolway issue show`'s whole
/// implementation, shaped after [`open_ticket`] for the same reason: there is
/// no later pass to come back and check a detached run on, so this blocks
/// until the hook is actually done, or [`OPEN_FETCH_TIMEOUT`] has passed,
/// rather than answering `Fresh`/`Running` back to a caller with nothing
/// useful to do with either.
///
/// Unlike every other event this one has no task behind it at all — it runs
/// before any task naming this issue even exists — so its tracking files
/// are keyed on the reference through [`fetch_key`], and the environment
/// carries none of a task's own fields: no `SPOOLWAY_TASK`, no
/// `SPOOLWAY_SOURCE`, nothing but the event, the reference and the project
/// key every event gets.
pub fn fetch_issue(repo: &Repo, reference: &str) -> Result<FetchResult> {
    let Some(hook) = hook_path(repo) else {
        return Ok(FetchResult::NoHook);
    };
    // Read before ever spawning anything: a script with no `fetch` branch at
    // all would otherwise exit 0 having written nothing, which is
    // indistinguishable from a real answer of "no such issue" unless this is
    // checked first.
    let script =
        std::fs::read_to_string(&hook).with_context(|| format!("reading {}", hook.display()))?;
    if !has_fetch_branch(&script) {
        return Ok(FetchResult::NoFetchBranch);
    }

    let dir = repo.tracking_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let key = fetch_key(reference);
    let out_path = dir.join(format!("{key}.out"));
    let _ = std::fs::remove_file(&out_path);

    let mut env = fetch_env(reference, &repo.config.issue_tracking.project_key);
    env.insert("SPOOLWAY_OUT".to_string(), out_path.display().to_string());

    let run_line = crate::platform::quote(&hook.display().to_string());
    let runs = runs(repo);
    runs.start(&key, &run_line, &repo.root, &env)?;

    // The wait `open_ticket` gives a `queue add`: `issue show` is a one-shot
    // command too, with no later turn to come back and poll this on.
    let Some(state) = wait_settled(&runs, &key, OPEN_FETCH_TIMEOUT) else {
        return Ok(FetchResult::TimedOut);
    };

    Ok(match state {
        RunState::Exited(0) => {
            FetchResult::Answered(std::fs::read_to_string(&out_path).unwrap_or_default())
        }
        RunState::Exited(code) => FetchResult::Failed {
            exit_code: Some(code),
        },
        RunState::Interrupted => FetchResult::Failed { exit_code: None },
        RunState::Fresh | RunState::Running => unreachable!("the loop above only exits settled"),
    })
}

/// Whether `script`'s own text names the `fetch` event anywhere at all — the
/// static check both [`fetch_issue`] and `spoolway doctor` run rather than
/// ever invoking a hook with `SPOOLWAY_EVENT=fetch` to find out. A plain
/// substring search, not a shell parse: every shipped sample spells its
/// branch `"$SPOOLWAY_EVENT" = fetch` or `-eq 'fetch'`, and a script that
/// mentions the word nowhere has certainly not grown that branch.
pub(crate) fn has_fetch_branch(script: &str) -> bool {
    script.contains("fetch")
}

/// One `# spoolway-requires: <tool> >= <version>` line, parsed out of a
/// hook's own text — see [`required_tools`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RequiredTool {
    pub tool: String,
    pub floor: String,
}

/// Every `# spoolway-requires:` line in `script`, in the order they appear —
/// the static check `spoolway doctor` runs alongside [`has_fetch_branch`] and
/// [`writes_slug_line`], the same plain-text-scan shape. A line that does not
/// parse as `<tool> >= <version>` comes back as its own raw text (`Err`)
/// rather than being dropped or force-fit to the nearest legal shape: the
/// non-goal ruling out a general constraint grammar means `doctor` reports it
/// as unreadable rather than interpreting it, and this is where that text is
/// kept for it to say so with.
pub(crate) fn required_tools(script: &str) -> Vec<Result<RequiredTool, String>> {
    script
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix('#')?.trim();
            let rest = rest.strip_prefix("spoolway-requires:")?.trim();
            Some(match rest.split_once(">=") {
                Some((tool, floor)) if !tool.trim().is_empty() && !floor.trim().is_empty() => {
                    Ok(RequiredTool {
                        tool: tool.trim().to_string(),
                        floor: floor.trim().to_string(),
                    })
                }
                _ => Err(rest.to_string()),
            })
        })
        .collect()
}

/// The command a hook's `# spoolway-login: <command>` line declares, split on
/// whitespace — what proves the tracker login behind the hook still works.
///
/// The first such line wins. `None` when the hook declares none, or declares
/// an empty one: both read as "this hook has no login check" rather than as
/// a command with nothing in it. The words are never handed to a shell, so a
/// line cannot quote, pipe or expand anything: it is a program and its
/// arguments, which is also why this is safe to run from `spoolway doctor`
/// when the hook itself is not. [`run_login`] is what runs it.
pub(crate) fn login_command(script: &str) -> Option<Vec<String>> {
    script.lines().find_map(|line| {
        let rest = line.trim().strip_prefix('#')?.trim();
        let rest = rest.strip_prefix("spoolway-login:")?;
        let words: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
        (!words.is_empty()).then_some(words)
    })
}

/// How long [`run_login`] waits for a login command before giving up on it.
/// An `auth status` call answers from a local file or one network round trip,
/// so a command still running after this long is hung on a dead connection
/// or a prompt waiting on a terminal that is not there. Without a bound,
/// `spoolway doctor` would hang with it.
pub(crate) const LOGIN_TIMEOUT: Duration = Duration::from_secs(15);

/// What running a hook's [`login_command`] came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LoginOutcome {
    /// The command exited 0: the login works.
    LoggedIn,
    /// The command exited otherwise, or was killed by a signal. `stderr` is
    /// everything it wrote there, or empty when a descendant still held the
    /// pipe open once the bound ran out.
    Failed { stderr: String },
    /// The command was still running after [`LOGIN_TIMEOUT`] and was killed.
    TimedOut,
    /// The command could not be started at all, with the operating system's
    /// reason.
    NotRun(String),
}

/// Run `command` (a program followed by its arguments, as [`login_command`]
/// returns it) with no shell, waiting at most [`LOGIN_TIMEOUT`] for it.
pub(crate) fn run_login(command: &[String]) -> LoginOutcome {
    run_login_within(command, LOGIN_TIMEOUT)
}

/// [`run_login`] with the bound passed in, so a test can prove the kill
/// without waiting out the real one.
///
/// stdin is closed so a tool that offers a prompt reads end-of-file instead
/// of waiting for a person. stdout is discarded, since only stderr carries
/// the tool's complaint. stderr is drained on its own thread: a command that
/// fills the pipe would otherwise block on a write while this loop waits for
/// it to exit. The thread hands its text back over a channel rather than
/// being joined: a descendant that inherited the pipe, such as a credential
/// helper the command started in the background, can keep it open long after
/// the command has exited or been killed, and joining would then hang this
/// call past its bound. Once a failed command has exited, its text is waited
/// for only for what is left of the bound; if the pipe has not closed by then
/// the outcome carries no stderr.
fn run_login_within(command: &[String], limit: Duration) -> LoginOutcome {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let Some((program, args)) = command.split_first() else {
        return LoginOutcome::NotRun("the command is empty".into());
    };
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => return LoginOutcome::NotRun(err.to_string()),
    };
    let mut pipe = child.stderr.take();
    let (sender, text) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe.as_mut() {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = sender.send(String::from_utf8_lossy(&bytes).into_owned());
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return LoginOutcome::LoggedIn;
                }
                let stderr = text
                    .recv_timeout(limit.saturating_sub(started.elapsed()))
                    .unwrap_or_default();
                return LoginOutcome::Failed { stderr };
            }
            Ok(None) if started.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                return LoginOutcome::TimedOut;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(err) => return LoginOutcome::NotRun(err.to_string()),
        }
    }
}

/// Whether `script`'s own text ever writes a `slug=` line — the static check
/// `spoolway doctor` runs when `issue_tracking.key_in_names` is on, the same
/// shape as [`has_fetch_branch`]. A plain substring search: every shipped
/// sample writes `echo "slug=..."`, and a script that never mentions the
/// token cannot answer one.
pub(crate) fn writes_slug_line(script: &str) -> bool {
    script.contains("slug=")
}

/// `hook_name`, when [`key_in_names`] is on but the script it names — resolved
/// inside `.spoolway/hooks/` under `checkout`, the same join [`hook_path`]
/// makes — never writes a `slug=` line, so every generated name would carry
/// no prefix. `None` when the flag is off, when `hook_name` is blank or not a
/// bare filename, or when the script cannot be read: each of those is either
/// nothing to report or a different finding already made elsewhere.
///
/// [`key_in_names`] is passed rather than read from a [`Config`] so `doctor`
/// can hand its own freshly loaded copy, the same way every other check here
/// takes `checkout` and `hook_name` directly.
pub(crate) fn missing_slug_line(
    checkout: &Path,
    hook_name: &str,
    key_in_names: bool,
) -> Option<String> {
    if !key_in_names {
        return None;
    }
    let name = hook_name.trim();
    if name.is_empty() || !is_bare_filename(name) {
        return None;
    }
    let script = std::fs::read_to_string(hooks_dir_in(checkout).join(name)).ok()?;
    (!writes_slug_line(&script)).then(|| name.to_string())
}

/// `hook_name`, when the script it names — resolved inside `.spoolway/hooks/`
/// under `checkout`, the same join [`hook_path`] makes — has no `fetch`
/// branch. `None` when `hook_name` is blank, not a bare filename, or cannot
/// be read: each of those is a different finding, already reported by the
/// checks around [`is_bare_filename`].
///
/// Takes `checkout` and `hook_name` rather than a [`Repo`], so `doctor` can
/// pass its own freshly loaded config — the checkout's own copy, not
/// `repo.config`'s — the same way every other finding there does.
pub(crate) fn missing_fetch_branch(checkout: &Path, hook_name: &str) -> Option<String> {
    let name = hook_name.trim();
    if name.is_empty() || !is_bare_filename(name) {
        return None;
    }
    let script = std::fs::read_to_string(hooks_dir_in(checkout).join(name)).ok()?;
    (!has_fetch_branch(&script)).then(|| name.to_string())
}

/// Why the hook script at `path` would exit 127 when run: its first line ends
/// in a carriage return, so the kernel looks for an interpreter named
/// `/bin/sh\r` and the shell reports exit 127. `None` when the line ends
/// cleanly or the file cannot be read.
///
/// Only the first line is read, because only the `#!` line is parsed by the
/// kernel; a CRLF later in the file is the shell's own affair.
pub(crate) fn crlf_first_line_problem(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let first = bytes.split(|&b| b == b'\n').next()?;
    (bytes.len() > first.len() && first.ends_with(b"\r")).then(|| {
        format!(
            "{} has Windows (CRLF) line endings, so `queue add` fails with exit 127 and \
             every lifecycle event stops its task on `hook_failed` — convert it with `sed -i 's/\\r$//' {}`",
            path.display(),
            path.display()
        )
    })
}

/// Why the hook script at `path` would exit 126 when run: no executable bit
/// is set. `None` when it is executable, cannot be read, or the platform has
/// no mode bits to check.
#[cfg(unix)]
pub(crate) fn not_executable_problem(path: &Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).ok()?.permissions().mode() & 0o777;
    (mode & 0o111 == 0).then(|| {
        format!(
            "{} has mode {mode:03o} and is not executable, so `queue add` fails with exit 126 \
             and every lifecycle event stops its task on `hook_failed` — run `chmod +x {}`",
            path.display(),
            path.display()
        )
    })
}

#[cfg(not(unix))]
pub(crate) fn not_executable_problem(_path: &Path) -> Option<String> {
    None
}

/// Whether a hook is configured at all — what lets `queue add` skip
/// [`open_ticket`] and its own report entirely rather than call it once per
/// task only to have every call answer [`OpenResult::NoHook`].
pub fn configured(repo: &Repo) -> bool {
    hook_path(repo).is_some()
}

/// How many runs of one hook event may be killed in a row, each without an
/// exit code, before [`fire`] stops starting it again and [`killed`] answers
/// for it instead. The same ceiling a command step gets — see
/// `MAX_COMMAND_KILLS` in [`crate::dispatch`].
pub const MAX_HOOK_KILLS: u32 = 3;

/// Start this task's hook for `event`, unless it already has —see
/// [`RunState::Fresh`]. A no-op with nothing configured, so a project that
/// has never touched `[issue_tracking]` pays for none of this: no directory,
/// no process, no difference in behaviour.
///
/// A run that was killed without an exit code counts as not having started,
/// and is fired again — until [`MAX_HOOK_KILLS`] runs in a row have been
/// killed, after which it is left for [`killed`] to report. Answers
/// `Some(kills)` when this call started such a run again, with how many runs
/// before it were killed, so the caller can say why the hook ran twice.
///
/// `group_open` is how many of this task's own group are still in the open
/// set — [`crate::graph::Graph::group_open`]'s own count — which is both
/// `SPOOLWAY_GROUP_SIZE` and, on the `done` event, what decides
/// `SPOOLWAY_GROUP_LAST`: this task is still counted among the open ones at
/// the moment its own `done` hook fires, so a count of one means nobody else
/// is left.
pub fn fire(repo: &Repo, task: &Task, event: &str, group_open: usize) -> Result<Option<u32>> {
    let Some(hook) = hook_path(repo) else {
        return Ok(None);
    };
    let runs = runs(repo);
    let key = Runs::key(event, task.id());
    // `Interrupted` is a run that died without writing an exit code, which is
    // what a reboot or `wsl --shutdown` mid-hook leaves behind. It never
    // reports a code, so leaving it alone would strand the task on `queued`
    // or `done` for good. `start` clears its stale files first. The count
    // lives beside the run and outlives it, so a hook that something kills
    // every time it starts stops at the ceiling rather than running forever;
    // past it nothing is counted again, however many passes look.
    let refired = match runs.state(&key) {
        RunState::Fresh => None,
        RunState::Interrupted => {
            if runs.kills(&key) >= MAX_HOOK_KILLS {
                return Ok(None);
            }
            let kills = runs.note_kill(&key)?;
            if kills >= MAX_HOOK_KILLS {
                return Ok(None);
            }
            Some(kills)
        }
        _ => return Ok(None),
    };

    let env = build_env(repo, task, event, group_open);
    // Quoted the same way a lane's own environment is — see
    // `platform::quote` — so a checkout path holding a space still
    // reaches the shell as one argument.
    let run_line = crate::platform::quote(&hook.display().to_string());
    runs.start(&key, &run_line, &repo.root, &env)?;
    Ok(refired)
}

/// How many of this task's `event` hook runs were killed in a row without an
/// exit code, once there have been [`MAX_HOOK_KILLS`] of them and [`fire`]
/// has stopped starting it again. `None` otherwise, including while a run
/// that replaced a killed one is still going.
///
/// The dispatcher moves the task to `hook_failed` on this the way it does
/// on a non-zero exit, and [`forget`] — what `spoolway resume` calls — clears the count.
pub fn killed(repo: &Repo, task: &Task, event: &str) -> Option<u32> {
    let key = Runs::key(event, task.id());
    let runs = runs(repo);
    let kills = runs.kills(&key);
    (runs.state(&key) == RunState::Interrupted && kills >= MAX_HOOK_KILLS).then_some(kills)
}

/// This task's hook exit code for `event`, once it is known.
///
/// `None` while the hook has not been started, is still running, or ended
/// without a code at all — [`RunState::Interrupted`], which is not a verdict
/// to route on any more than a command step's own is. A caller reacting to a
/// failure sees exactly that: nothing to react to yet.
pub fn exit_code(repo: &Repo, task: &Task, event: &str) -> Option<i32> {
    let key = Runs::key(event, task.id());
    match runs(repo).state(&key) {
        RunState::Exited(code) => Some(code),
        _ => None,
    }
}

/// Forget this task's `event` hook run, so [`fire`]'s own [`RunState::Fresh`]
/// check lets it start over on the next pass — what `spoolway resume` calls
/// on a task a failing hook stopped (see [`crate::task::Frontmatter::
/// hook_paused`]), the road out of a hold now that every failing hook moves
/// its task to `hook_failed`: a person repairs whatever the hook's own log
/// names, then resumes, rather than a clock retrying an endpoint that may
/// still be down.
pub fn forget(repo: &Repo, task: &Task, event: &str) {
    let key = Runs::key(event, task.id());
    let _ = runs(repo).forget(&key);
}

/// Record this task's `event` hook as having exited cleanly without running it
/// — what `spoolway resume --skip-hook` calls on a task a failing hook stopped.
///
/// [`forget`] alone would let [`fire`] start the hook over. A recorded exit 0
/// is both what the dispatcher's gate reads as a pass and what keeps
/// [`fire`] from starting a run, so the skipped event is spent and no other
/// event of the task is touched.
pub fn skip(repo: &Repo, task: &Task, event: &str) -> Result<()> {
    let key = Runs::key(event, task.id());
    let runs = runs(repo);
    runs.forget(&key)?;
    runs.record_exit(&key, 0)
}

/// Drop every hook run file this task left under `tracking/`, once it has
/// been archived — the counterpart of [`crate::command_step::Runs`]'
/// own `reclaim_task` for `commands/`, called from the same place in
/// [`crate::dispatch`]'s cleanup.
///
/// A `fetch` run is keyed on an issue reference rather than a task id (see
/// [`fetch_key`]), so nothing here matches one and `spoolway issue show`'s
/// own bookkeeping is left alone.
pub fn reclaim(repo: &Repo, task_id: &str) {
    runs(repo).reclaim_task(task_id);
}

/// Stop every hook run of this task that is still going, and leave its files.
/// For a caller that must end the runs before something else can fail, and
/// reclaims the files itself only once that has not.
pub fn stop(repo: &Repo, task_id: &str) {
    let runs = runs(repo);
    for key in runs.keys_for_task(task_id) {
        runs.stop(&key);
    }
}

/// [`reclaim`], after first stopping every hook run of this task that is still
/// going — what moving a task back to `pending/` calls.
///
/// A run left going outlives its files: its wrapper writes `<task> · <event>
/// .exit` when the hook ends, so the old code would reappear after the files
/// were removed and [`crate::dispatch::Dispatcher`]'s gate would read it for
/// the task's next run. With no pid file left, [`fire`] would also see the
/// event as [`RunState::Fresh`] and start a second copy beside the first.
pub fn stop_and_reclaim(repo: &Repo, task_id: &str) {
    stop(repo, task_id);
    reclaim(repo, task_id);
}

/// One task hook run whose `.exit` file holds a non-zero code — what
/// `spoolway doctor`, and through it the "before dispatching" popup, names a
/// row for. See [`failures`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookFailure {
    pub task: String,
    pub event: String,
    pub exit_code: i32,
    /// The run's own `.log`, which holds the hook's stdout and stderr.
    pub log: PathBuf,
}

/// The events whose failing hook moves its task to `hook_failed`, so
/// `spoolway resume` is what clears it: [`forget`] is called for exactly the
/// event `crate::task::Frontmatter::hook_paused` names. The other events —
/// `blocked` and `paused`, which only record a failure, and `open`, which
/// fails `queue add` itself — hold nothing, and their run files stay until
/// [`reclaim`] takes them when the task is archived.
/// `crate::dispatch::Dispatcher::tracking_gate` is the gate these three
/// share.
pub const STOPPING_EVENTS: &[&str] = &[
    crate::pipeline::QUEUED,
    crate::pipeline::STARTED,
    crate::pipeline::DONE,
];

/// Why a failed hook run failed, in the hook's own words: the first
/// non-blank line of the run's `.log`, trimmed (see [`crate::fmt::first_line`]).
/// That is the hook's error when the failing command is the first thing it
/// prints. A hook that prints success output before it fails is quoted by that
/// output instead.
///
/// A run that printed nothing, or only blank lines, or whose log cannot be
/// read, has no words to quote, so the answer is `no output, exit <code>`.
/// Only the one line is returned, so the trace lines after it stay in the log.
///
/// The line is the hook's text, not spoolway's, and it is saved in a task's
/// front matter and drawn on the board. Escape sequences (colour codes, cursor
/// moves, hyperlinks) are removed whole and the other control characters
/// (carriage returns, bells) are dropped, so they cannot repaint the board.
/// That happens before the line is chosen, so a line left empty by it is
/// skipped like a blank one. A line longer than [`FAILURE_REASON_MAX`]
/// characters is cut with `…`, so a one-line JSON error body cannot swell the
/// front matter.
pub fn failure_reason(log: &Path, exit_code: i32) -> String {
    let text = std::fs::read(log)
        .map(|raw| String::from_utf8_lossy(&raw).into_owned())
        .unwrap_or_default();
    let text = without_terminal_codes(&text);
    let line = crate::fmt::first_line(&text);
    if line.is_empty() {
        return format!("no output, exit {exit_code}");
    }
    match line.char_indices().nth(FAILURE_REASON_MAX) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line.to_string(),
    }
}

/// The longest hook output line [`failure_reason`] quotes whole.
const FAILURE_REASON_MAX: usize = 200;

/// `text` with every terminal escape sequence removed whole and every other
/// control character dropped, keeping newlines.
///
/// A CSI sequence is `ESC [`, parameter and intermediate bytes, and one final
/// byte in `0x40..=0x7E`, so `ESC [ 2 K` goes entirely. It is not skipped up
/// to the next `m` the way a colour code alone could be, which would eat the
/// words after a cursor move. An OSC sequence is `ESC ]` up to a bell or
/// `ESC \`. Any other `ESC` takes the one character after it, unless that is
/// a newline, which is kept so two lines are not joined. A tab becomes a
/// space, so words a hook separates with one stay apart.
fn without_terminal_codes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        match c {
                            '\u{7}' => break,
                            '\u{1b}' => {
                                chars.next();
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                Some('\n') => out.push('\n'),
                _ => {}
            },
            '\n' => out.push(c),
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// The sentence for a `queued`, `started` or `done` hook that failed: the task
/// stopped, and the command that restarts it. Doctor's row and the
/// dispatcher's problem line both print it, so the two cannot word it apart.
pub fn stopped_sentence(task: &str, event: &str, reason: &str) -> String {
    format!(
        "{task} stopped because its issue could not be marked as {event} \
         ({reason}). fix that, then run `spoolway resume {task}`."
    )
}

/// What happened to the issue when a hook failed on an event that holds
/// nothing (`blocked`, `paused`, `open`), with the reason, for a sentence that
/// has already named the issue's task or leaves it to a field.
pub fn not_updated_clause(event: &str, reason: &str) -> String {
    let what = match event {
        crate::pipeline::BLOCKED => "was not updated when it became blocked".to_string(),
        crate::pipeline::PAUSED => "was not updated when it was paused".to_string(),
        "open" => "could not be opened".to_string(),
        other => format!("was not updated on `{other}`"),
    };
    format!("{what} ({reason}). the task is fine.")
}

/// The sentence for a hook that failed on an event that holds nothing
/// (`blocked`, `paused`, `open`): the issue missed an update and the task is
/// fine. Doctor's row and the dispatcher's timeout line both print it.
pub fn not_updated_sentence(task: &str, event: &str, reason: &str) -> String {
    format!("the issue for {task} {}", not_updated_clause(event, reason))
}

/// Every task hook run under `tracking/` that exited non-zero, in key order.
///
/// A hook run is left exactly as it exited until something removes it, so
/// its `.exit` file staying non-zero is the only evidence of a failure. For
/// one of [`STOPPING_EVENTS`] that is `spoolway resume`, which reads and
/// forgets the run (see [`forget`]); a `blocked`, `paused` or `open` run
/// stays until [`reclaim`] takes it when the task is archived.
///
/// A `<task> · <event>` key whose task is no longer in the queue does not
/// count. [`reclaim`] already deletes those files when a task is archived;
/// this filter is what keeps the list honest when a task was archived by an
/// earlier build that did not, so one failed `open` hook is not named for
/// the life of the project (review finding 64).
///
/// A `fetch` run's key names an issue reference, not a task (see
/// [`fetch_key`]), so it carries no `" · "` and is left out. A failed
/// `spoolway issue show` already printed its own error to whoever ran it,
/// and nothing ever clears a `fetch` run, so naming one would name it for
/// good.
pub fn failures(repo: &Repo) -> Vec<HookFailure> {
    let dir = repo.tracking_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let queued = repo.queued_ids();
    let mut failing: BTreeMap<String, HookFailure> = BTreeMap::new();
    for entry in entries.filter_map(|entry| entry.ok()) {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("exit") {
            continue;
        }
        let Some(key) = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
        else {
            continue;
        };
        let Some((task, event)) = key.split_once(" · ") else {
            continue;
        };
        if !queued.contains(task) {
            continue;
        }
        let code = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| raw.trim().parse::<i32>().ok());
        if let Some(code) = code.filter(|code| *code != 0) {
            failing.insert(
                key.clone(),
                HookFailure {
                    task: task.to_string(),
                    event: event.to_string(),
                    exit_code: code,
                    log: runs(repo).log_path(&key),
                },
            );
        }
    }
    failing.into_values().collect()
}

/// Every variable [`build_env`] adds beyond [`COMMON_EVENT_VARS`], for the
/// four events that fire once a task settles — `queued`, `blocked`, `paused`
/// and `done` — plus `started`, which reuses this same table even though it
/// is not itself a settle: it fires from inside the `queued` arm of
/// `crate::dispatch::Dispatcher::route_reserved_stage`, the moment the task
/// is actually about to leave `queued` rather than merely arrive there. See
/// [`OPEN_EVENT_VARS`] for why this lives beside the function it describes
/// rather than in `commands::hook`.
pub(crate) const DISPATCH_EVENT_VARS: &[(&str, &str)] = &[
    ("SPOOLWAY_TASK", "the task's id"),
    ("SPOOLWAY_FROM", "the step it arrived from"),
    ("SPOOLWAY_SOURCE", "its `source:`"),
    ("SPOOLWAY_GROUP", "its `group:`"),
    ("SPOOLWAY_BRANCH", "its `branch:`"),
    ("SPOOLWAY_TITLE", "its title"),
    ("SPOOLWAY_TASK_FILE", "its path"),
    (
        "SPOOLWAY_GROUP_SIZE",
        "how many tasks in its group are still open",
    ),
    (
        "SPOOLWAY_LABELS",
        "its `labels:`, comma-joined, empty when it has none",
    ),
    ("SPOOLWAY_EPIC", "the epic `open` answered, if any"),
    ("SPOOLWAY_TICKET", "the ticket `open` answered, if any"),
    (
        "SPOOLWAY_GROUP_LAST",
        "`1`, and only on `done`, only on a group's last open task",
    ),
];

fn build_env(repo: &Repo, task: &Task, event: &str, group_open: usize) -> BTreeMap<String, String> {
    let front = &task.front;
    let mut env = BTreeMap::from([
        ("SPOOLWAY_TASK".to_string(), task.id().to_string()),
        ("SPOOLWAY_EVENT".to_string(), event.to_string()),
        (
            "SPOOLWAY_FROM".to_string(),
            front.arrived_from.clone().unwrap_or_default(),
        ),
        (
            "SPOOLWAY_SOURCE".to_string(),
            front.source.clone().unwrap_or_default(),
        ),
        (
            "SPOOLWAY_GROUP".to_string(),
            front.group.clone().unwrap_or_default(),
        ),
        (
            "SPOOLWAY_BRANCH".to_string(),
            front.branch.clone().unwrap_or_default(),
        ),
        ("SPOOLWAY_TITLE".to_string(), front.title.clone()),
        (
            "SPOOLWAY_TASK_FILE".to_string(),
            task.path.display().to_string(),
        ),
        (
            "SPOOLWAY_PROJECT_KEY".to_string(),
            repo.config.issue_tracking.project_key.clone(),
        ),
        ("SPOOLWAY_GROUP_SIZE".to_string(), group_open.to_string()),
        ("SPOOLWAY_LABELS".to_string(), front.labels.join(",")),
        (
            "SPOOLWAY_EPIC".to_string(),
            task.extra_str("epic").to_string(),
        ),
        (
            "SPOOLWAY_TICKET".to_string(),
            task.extra_str("ticket").to_string(),
        ),
    ]);
    // The one variable that is not always set — see the acceptance criterion
    // it comes from: only the `done` event of a group's *last* open task
    // carries it at all, rather than every task carrying it `0` or `1`.
    if event == crate::pipeline::DONE && group_open <= 1 {
        env.insert("SPOOLWAY_GROUP_LAST".to_string(), "1".to_string());
    }
    env
}

// A hook run goes through `command_step::Runs::start`. The fixtures below
// write a hook as a `#!/bin/sh` script made executable by its file mode and
// run as a bare path, relying on the shebang line to say what runs it.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::task::Frontmatter;

    fn fixture(name: &str) -> (Repo, crate::scratch::ScratchRoot) {
        let root = crate::scratch::root(&format!("tracking-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".spoolway/hooks")).unwrap();
        (
            Repo {
                borrowed: false,
                started_in_lane: false,
                lane_env: false,
                checkout: root.to_path_buf(),
                root: root.to_path_buf(),
                config: Config::default(),
                home: root.join(".home"),
            },
            root,
        )
    }

    /// Writes `.spoolway/hooks/<name>`, executable, and points the repo's
    /// `[issue_tracking]` at it.
    fn with_hook(repo: &mut Repo, name: &str, script: &str) {
        let path = repo.checkout.join(".spoolway/hooks").join(name);
        // A script already carrying its own shebang — the real, shipped
        // `github.sh` embedded by `github_open_fixture`/`github_done_fixture`
        // below, `#!/usr/bin/env bash` and all — is written verbatim: adding
        // a second, `#!/bin/sh` one here would not re-shebang it, since only
        // the very first line of a file is ever read that way; it would just
        // sit as a dead comment while `/bin/sh` ran everything below it,
        // including bash-only syntax `/bin/sh` cannot parse.
        let content = if script.starts_with("#!") {
            format!("{}\n", script.trim_end_matches('\n'))
        } else {
            format!("#!/bin/sh\n{script}\n")
        };
        std::fs::write(&path, content).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        repo.config.issue_tracking.hook = name.to_string();
    }

    fn task(id: &str, edit: impl FnOnce(&mut Frontmatter)) -> Task {
        let mut front = Frontmatter {
            id: id.to_string(),
            routine: None,
            title: String::new(),
            stage: crate::pipeline::QUEUED.to_string(),
            depends_on: Vec::new(),
            borrowed: false,
            last_report: None,
            blocked_from: None,
            parked_from: None,
            escalated: false,
            loop_spent: None,
            parked_by_stop: false,
            person_resumed: false,
            resume: None,
            restart: None,
            pipeline: None,
            group: None,
            group_description: None,
            labels: Vec::new(),
            source: None,
            plan: None,
            gate_at: None,
            branch: None,
            base: None,
            run: None,
            starts_from: None,
            starts_from_given: None,
            base_commit: None,
            patch: None,
            skip: Vec::new(),
            trial: None,
            trial_group: None,
            replay_of: None,
            worktree_path: None,
            workspace_id: None,
            pane_id: None,
            tab_id: None,
            spare_pane: None,
            attempts: 0,
            paused_at: None,
            paused_by: None,
            hook_paused: None,
            hook_error: None,
            missing_start_branch: None,
            parent_work_tip: None,
            launched_at: None,
            steps: Default::default(),
            rounds: Default::default(),
            arrivals: Default::default(),
            launch_failures: Default::default(),
            launch_busy_since: Default::default(),
            unblock_laps: Default::default(),
            held_pass_to: None,
            unblocked_from: None,
            cleanup_hold: false,
            held_tip: None,
            arrived_from: None,
            extra: Default::default(),
        };
        edit(&mut front);
        Task {
            path: PathBuf::from(format!("{id}.md")),
            front,
            body: String::new(),
            arrived_at: Default::default(),
        }
    }

    fn settle(repo: &Repo, task: &Task, event: &str) -> RunState {
        let key = Runs::key(event, task.id());
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_secs(20) {
            match runs(repo).state(&key) {
                RunState::Running | RunState::Fresh => {
                    std::thread::sleep(std::time::Duration::from_millis(25))
                }
                done => return done,
            }
        }
        panic!("`{key}` never finished");
    }

    /// A hook run killed without ever writing an exit code — a reboot or
    /// `wsl --shutdown` mid-hook — is not left as the last word on its task.
    /// The next pass fires the hook again, and the second run's own exit
    /// code is what the dispatcher then reads.
    #[test]
    fn a_hook_run_killed_without_an_exit_code_is_fired_again() {
        interrupted_run_is_fired_again(crate::pipeline::STARTED);
    }

    /// The `done` event shares `fire` with `started`, but a stranded `done`
    /// run is the one that keeps a finished task from ever being archived.
    #[test]
    fn a_done_hook_run_killed_without_an_exit_code_is_fired_again() {
        interrupted_run_is_fired_again(crate::pipeline::DONE);
    }

    fn interrupted_run_is_fired_again(event: &str) {
        let (mut repo, _root_guard) = fixture(&format!("interrupted-{event}"));
        let marker = repo.root.join("first-run-seen");
        with_hook(
            &mut repo,
            "once.sh",
            &format!(
                "if [ -e '{m}' ]; then exit 0; fi\ntouch '{m}'\nsleep 60",
                m = marker.display()
            ),
        );
        let t = task("demo", |_| {});
        let key = Runs::key(event, t.id());

        fire(&repo, &t, event, 1).unwrap();
        let pid = runs(&repo).read_pid(&key).expect("the hook run has a pid");
        let started = std::time::Instant::now();
        while !marker.exists() && started.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        crate::headless::kill_group(pid);
        let started = std::time::Instant::now();
        while runs(&repo).state(&key) == RunState::Running
            && started.elapsed() < std::time::Duration::from_secs(10)
        {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(runs(&repo).state(&key), RunState::Interrupted);

        fire(&repo, &t, event, 1).unwrap();
        assert_eq!(settle(&repo, &t, event), RunState::Exited(0));
        assert_eq!(exit_code(&repo, &t, event), Some(0));
    }

    /// Stopping a task's hook runs before reclaiming their files: a hook
    /// still going must not write its exit code back after the files are
    /// gone, and its command must not outlive the move.
    #[test]
    fn stop_and_reclaim_ends_a_running_hook_and_leaves_no_files() {
        let (mut repo, _root_guard) = fixture("stop-and-reclaim");
        with_hook(&mut repo, "slow.sh", "sleep 60");
        let t = task("demo", |_| {});
        let key = Runs::key(crate::pipeline::QUEUED, t.id());

        fire(&repo, &t, crate::pipeline::QUEUED, 1).unwrap();
        let pid = runs(&repo).read_pid(&key).expect("the hook run has a pid");

        stop_and_reclaim(&repo, t.id());

        assert!(!crate::headless::alive(pid), "the hook outlived the move");
        let left: Vec<_> = std::fs::read_dir(repo.tracking_dir())
            .unwrap()
            .flatten()
            .collect();
        assert!(left.is_empty(), "files left behind: {left:?}");
    }

    /// The wait `open` and `fetch` share stops a hook that never exits, and
    /// takes its children with it. Before the deadline existed the loop
    /// polled for ever, so a hung `open` hook froze `queue add` and the
    /// dispatcher's pass with it.
    #[test]
    fn a_wait_past_its_limit_kills_the_hook_and_its_children() {
        let (repo, _root_guard) = fixture("wait-limit");
        let runs = runs(&repo);
        let child_pid = repo.root.join("child.pid");
        let line = format!("sleep 300 & echo $! >'{}'; wait", child_pid.display());
        runs.start("open-demo", &line, &repo.root, &BTreeMap::new())
            .unwrap();

        let began = std::time::Instant::now();
        let settled = wait_settled(&runs, "open-demo", Duration::from_secs(5));

        assert_eq!(settled, None);
        assert!(began.elapsed() < Duration::from_secs(20));
        let child: u32 = std::fs::read_to_string(&child_pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            !crate::headless::alive(child),
            "the child outlived the kill"
        );
    }

    /// A hook that exits inside its limit is answered as it always was.
    #[test]
    fn a_wait_inside_its_limit_returns_the_exit() {
        let (repo, _root_guard) = fixture("wait-inside");
        let runs = runs(&repo);
        runs.start("open-demo", "exit 3", &repo.root, &BTreeMap::new())
            .unwrap();
        assert_eq!(
            wait_settled(&runs, "open-demo", Duration::from_secs(30)),
            Some(RunState::Exited(3))
        );
    }

    /// A lifecycle hook still inside its limit is left running and is not
    /// reported as overdue.
    #[test]
    fn a_young_hook_is_not_overdue() {
        let (mut repo, _root_guard) = fixture("not-overdue");
        with_hook(&mut repo, "slow.sh", "sleep 60");
        let t = task("demo", |_| {});
        fire(&repo, &t, crate::pipeline::QUEUED, 1).unwrap();

        assert_eq!(stop_if_overdue(&repo, &t, crate::pipeline::QUEUED), None);
        let (event, _) = running_hook(&repo, &t).expect("the hook is still running");
        assert_eq!(event, "queued");
        stop_and_reclaim(&repo, t.id());
    }

    /// Durations read in whole minutes, or seconds under a minute.
    #[test]
    fn durations_are_written_in_minutes() {
        assert_eq!(minutes(Duration::from_secs(45)), "45s");
        assert_eq!(minutes(Duration::from_secs(60)), "1m");
        assert_eq!(minutes(Duration::from_secs(125)), "2m");
        assert_eq!(minutes(LIFECYCLE_TIMEOUT), "10m");
    }

    /// A hook something kills every time it starts — `systemd-oomd`, a
    /// sandbox — is fired again only until [`MAX_HOOK_KILLS`] runs in a row
    /// have died, then left for [`killed`] to report; [`forget`] clears the
    /// count so `spoolway resume` starts it over.
    #[test]
    fn a_hook_run_killed_every_time_stops_being_fired() {
        let (mut repo, _root_guard) = fixture("killed-every-time");
        let count = repo.root.join("runs");
        with_hook(
            &mut repo,
            "doomed.sh",
            &format!("echo run >>'{c}'\nsleep 60", c = count.display()),
        );
        let t = task("demo", |_| {});
        let event = crate::pipeline::STARTED;
        let key = Runs::key(event, t.id());
        let ran = || {
            std::fs::read_to_string(&count)
                .map(|text| text.lines().count())
                .unwrap_or(0)
        };
        let kill_run = |expected: usize| {
            let started = std::time::Instant::now();
            while ran() < expected && started.elapsed() < std::time::Duration::from_secs(10) {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            crate::headless::kill_group(runs(&repo).read_pid(&key).expect("a pid"));
            let started = std::time::Instant::now();
            while runs(&repo).state(&key) == RunState::Running
                && started.elapsed() < std::time::Duration::from_secs(10)
            {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            assert_eq!(runs(&repo).state(&key), RunState::Interrupted);
        };

        assert_eq!(fire(&repo, &t, event, 1).unwrap(), None);
        kill_run(1);
        assert_eq!(killed(&repo, &t, event), None);
        assert_eq!(fire(&repo, &t, event, 1).unwrap(), Some(1));
        kill_run(2);
        assert_eq!(fire(&repo, &t, event, 1).unwrap(), Some(2));
        kill_run(3);

        for _ in 0..3 {
            assert_eq!(fire(&repo, &t, event, 1).unwrap(), None);
        }
        assert_eq!(ran(), 3, "no fourth run");
        assert_eq!(killed(&repo, &t, event), Some(MAX_HOOK_KILLS));
        assert_eq!(exit_code(&repo, &t, event), None);

        forget(&repo, &t, event);
        assert_eq!(killed(&repo, &t, event), None);
        assert_eq!(fire(&repo, &t, event, 1).unwrap(), None);
        kill_run(4);
        assert_eq!(fire(&repo, &t, event, 1).unwrap(), Some(1));
        crate::headless::kill_group(runs(&repo).read_pid(&key).unwrap());
    }

    /// The whole point of the empty-table default: a project that has never
    /// touched `[issue_tracking]` gets no directory, no process, nothing.
    #[test]
    fn a_blank_hook_fires_nothing() {
        let (repo, _root_guard) = fixture("blank");
        let t = task("demo", |_| {});
        fire(&repo, &t, crate::pipeline::QUEUED, 1).unwrap();
        assert!(!repo.tracking_dir().join("demo · queued.exit").exists());
        assert_eq!(exit_code(&repo, &t, crate::pipeline::QUEUED), None);
        assert!(failures(&repo).is_empty());
    }

    /// The hook actually runs, with the environment the acceptance criteria
    /// name, and its own exit code is what a later pass reads back.
    #[test]
    fn a_configured_hook_runs_with_the_full_environment() {
        let (mut repo, _root_guard) = fixture("env");
        with_hook(&mut repo, "echo.sh", "env | sort; exit 3");
        // `failures` only names a key whose task is still in the queue — so
        // the task has to actually be there.
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("demo.md"),
            "---\nid: demo\nstage: queued\n---\n",
        )
        .unwrap();
        let t = task("demo", |f| {
            f.title = "cut a thing".into();
            f.group = Some("scanner-rework".into());
            f.source = Some("https://example.com/issues/1".into());
            f.branch = Some("task/demo".into());
            f.labels = vec!["bug".to_string(), "needs-triage".to_string()];
            f.extra
                .insert("epic".into(), serde_norway::Value::String("EPIC-1".into()));
            f.extra
                .insert("ticket".into(), serde_norway::Value::String("TCK-9".into()));
        });

        fire(&repo, &t, crate::pipeline::QUEUED, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::QUEUED),
            RunState::Exited(3)
        );
        assert_eq!(exit_code(&repo, &t, crate::pipeline::QUEUED), Some(3));
        assert_eq!(
            failures(&repo),
            vec![HookFailure {
                task: "demo".into(),
                event: "queued".into(),
                exit_code: 3,
                log: runs(&repo).log_path(&Runs::key("queued", "demo")),
            }]
        );

        let log =
            std::fs::read_to_string(runs(&repo).log_path(&Runs::key("queued", "demo"))).unwrap();
        for expected in [
            "SPOOLWAY_TASK=demo",
            "SPOOLWAY_EVENT=queued",
            "SPOOLWAY_TITLE=cut a thing",
            "SPOOLWAY_GROUP=scanner-rework",
            "SPOOLWAY_SOURCE=https://example.com/issues/1",
            "SPOOLWAY_BRANCH=task/demo",
            "SPOOLWAY_EPIC=EPIC-1",
            "SPOOLWAY_TICKET=TCK-9",
            "SPOOLWAY_GROUP_SIZE=1",
            "SPOOLWAY_LABELS=bug,needs-triage",
        ] {
            assert!(log.contains(expected), "missing `{expected}` in:\n{log}");
        }
        // Only `done` ever carries this, whatever the group's size.
        assert!(!log.contains("SPOOLWAY_GROUP_LAST"));
    }

    /// A failed hook from a task that has since left the queue stops being
    /// named, and [`reclaim`] takes its run files with it at archive time —
    /// so one failure is not reported for the life of the project (review
    /// finding 64).
    #[test]
    fn a_failure_from_an_archived_task_stops_being_named() {
        let (mut repo, _root_guard) = fixture("archived-failure");
        with_hook(&mut repo, "fail.sh", "exit 1");
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("demo.md"),
            "---\nid: demo\nstage: queued\n---\n",
        )
        .unwrap();
        let t = task("demo", |_| {});

        fire(&repo, &t, crate::pipeline::QUEUED, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::QUEUED),
            RunState::Exited(1)
        );
        assert_eq!(
            failures(&repo).len(),
            1,
            "a failing hook of a queued task counts"
        );

        // The task is archived: its file leaves the queue.
        std::fs::remove_file(repo.queue_dir().join("demo.md")).unwrap();
        assert!(
            failures(&repo).is_empty(),
            "a failure from a task no longer in the queue must not count"
        );

        // And `reclaim` clears the files themselves.
        assert!(runs(&repo).log_path(&Runs::key("queued", "demo")).exists());
        reclaim(&repo, "demo");
        assert!(
            !runs(&repo).log_path(&Runs::key("queued", "demo")).exists(),
            "the hook run files were left behind after archiving"
        );
        assert!(
            std::fs::read_dir(repo.tracking_dir())
                .map(|mut d| d.next().is_none())
                .unwrap_or(true),
            "nothing of the archived task is left under tracking/"
        );
    }

    /// A `fetch` run's key names an issue reference, not a task, so a failed
    /// `spoolway issue show` is never named: nothing would ever clear it.
    /// A failing task hook beside it still is, so the list is not empty
    /// merely because nothing was read.
    #[test]
    fn a_failed_fetch_is_never_named() {
        let (repo, _root_guard) = fixture("fetch-skipped");
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("demo.md"),
            "---\nid: demo\nstage: paused\n---\n",
        )
        .unwrap();
        std::fs::create_dir_all(repo.tracking_dir()).unwrap();
        let key = fetch_key("https://github.com/o/r/issues/42");
        std::fs::write(repo.tracking_dir().join(format!("{key}.exit")), "9\n").unwrap();
        std::fs::write(repo.tracking_dir().join("demo · started.exit"), "1\n").unwrap();
        let named: Vec<String> = failures(&repo).into_iter().map(|f| f.task).collect();
        assert_eq!(named, vec!["demo".to_string()]);
    }

    /// A hook fires once per task per event for the run's whole lifetime — a
    /// second call while the task still sits on the same event must not
    /// start a second process.
    #[test]
    fn a_hook_fires_once_per_task_per_event() {
        let (mut repo, _root_guard) = fixture("once");
        with_hook(&mut repo, "mark.sh", "echo ran");
        let t = task("demo", |_| {});

        fire(&repo, &t, crate::pipeline::BLOCKED, 1).unwrap();
        settle(&repo, &t, crate::pipeline::BLOCKED);
        let key = Runs::key(crate::pipeline::BLOCKED, "demo");
        let first_log = std::fs::read_to_string(runs(&repo).log_path(&key)).unwrap();

        fire(&repo, &t, crate::pipeline::BLOCKED, 1).unwrap();
        // No restart: the log a second run would have rolled aside to
        // `.prev.log` — see `Runs::start` — simply is not there.
        assert!(!runs(&repo).prev_log_path(&key).exists());
        let after = std::fs::read_to_string(runs(&repo).log_path(&key)).unwrap();
        assert_eq!(first_log, after, "a second `fire` must not run it again");
    }

    /// `SPOOLWAY_GROUP_LAST` is the `done` event's own variable, set only when
    /// this task is the last of its group still open — and absent on every
    /// other event and every task that is not last.
    #[test]
    fn group_last_is_set_only_for_the_last_open_task_at_done() {
        let (repo, _root_guard) = fixture("group-last");
        let t = task("demo", |f| f.group = Some("g".into()));

        assert!(build_env(&repo, &t, crate::pipeline::DONE, 1).contains_key("SPOOLWAY_GROUP_LAST"));
        assert!(
            !build_env(&repo, &t, crate::pipeline::DONE, 2).contains_key("SPOOLWAY_GROUP_LAST"),
            "two still open — this one is not last"
        );
        assert!(
            !build_env(&repo, &t, crate::pipeline::BLOCKED, 1).contains_key("SPOOLWAY_GROUP_LAST"),
            "only the done event ever carries it"
        );
    }

    /// `spoolway hook contract` prints [`COMMON_EVENT_VARS`],
    /// [`OPEN_EVENT_VARS`], [`DISPATCH_EVENT_VARS`] and [`FETCH_EVENT_VARS`]
    /// rather than a second, hand-kept copy of what these functions actually
    /// build — this is what keeps the two from drifting apart: the name set
    /// each table documents has to be exactly the name set a real call
    /// produces, common variables included.
    #[test]
    fn open_dispatch_and_fetch_vars_match_a_real_environment() {
        use std::collections::BTreeSet;

        fn names(table: &[(&'static str, &'static str)]) -> BTreeSet<&'static str> {
            table.iter().map(|(name, _)| *name).collect()
        }

        let (repo, _root_guard) = fixture("hook-contract-vars");
        let t = task("demo", |f| f.group = Some("g".into()));

        // `open_env` never sees `SPOOLWAY_OUT` — `open_ticket` adds it once
        // the tracking directory it points into exists — so it is added
        // here exactly the way that caller does, rather than expected of
        // `open_env` itself.
        let mut open = open_env(&repo, &t, 1, "", "", "", "demo.md");
        open.insert("SPOOLWAY_OUT".to_string(), String::new());
        let open_keys: BTreeSet<&str> = open.keys().map(String::as_str).collect();
        assert_eq!(
            open_keys,
            names(COMMON_EVENT_VARS)
                .into_iter()
                .chain(names(OPEN_EVENT_VARS))
                .collect(),
        );

        // `SPOOLWAY_GROUP_LAST` is the one variable `build_env` only
        // sometimes carries — called here the way it is at a group's last
        // open task on `done`, so this run's own keys are the full set
        // `DISPATCH_EVENT_VARS` documents.
        let dispatch = build_env(&repo, &t, crate::pipeline::DONE, 1);
        let dispatch_keys: BTreeSet<&str> = dispatch.keys().map(String::as_str).collect();
        assert_eq!(
            dispatch_keys,
            names(COMMON_EVENT_VARS)
                .into_iter()
                .chain(names(DISPATCH_EVENT_VARS))
                .collect(),
        );

        // `fetch_env` never sees `SPOOLWAY_OUT` either — `fetch_issue` adds
        // it the same way `open_ticket` adds its own.
        let mut fetch = fetch_env("o/r#42", "");
        fetch.insert("SPOOLWAY_OUT".to_string(), String::new());
        let fetch_keys: BTreeSet<&str> = fetch.keys().map(String::as_str).collect();
        assert_eq!(
            fetch_keys,
            names(COMMON_EVENT_VARS)
                .into_iter()
                .chain(names(FETCH_EVENT_VARS))
                .collect(),
        );
    }

    /// One `# spoolway-requires:` line per tool a hook declares, in the order
    /// they appear, alongside a line that does not parse as `<tool> >=
    /// <version>` — reported back as its own raw text rather than dropped or
    /// force-fit, since the non-goal rules out a general constraint grammar.
    #[test]
    fn required_tools_reads_every_declaration_line() {
        let script = "#!/bin/sh\n\
             # spoolway-requires: gh >= 2.97.0\n\
             #\n\
             # spoolway-requires: jq >= 1.6\n\
             # spoolway-requires: nonsense-line\n\
             echo hi\n";
        let found = required_tools(script);
        assert_eq!(
            found,
            vec![
                Ok(RequiredTool {
                    tool: "gh".to_string(),
                    floor: "2.97.0".to_string(),
                }),
                Ok(RequiredTool {
                    tool: "jq".to_string(),
                    floor: "1.6".to_string(),
                }),
                Err("nonsense-line".to_string()),
            ]
        );
    }

    /// The login line is read as a program and its arguments, whatever
    /// whitespace separates them; a blank one declares nothing.
    #[test]
    fn login_command_splits_the_declared_line_on_whitespace() {
        let script = "#!/bin/sh\n#   spoolway-login:   acli  jira auth status \nexit 0\n";
        assert_eq!(
            login_command(script),
            Some(vec![
                "acli".into(),
                "jira".into(),
                "auth".into(),
                "status".into()
            ])
        );
        assert_eq!(login_command("# spoolway-login:   \n"), None);
        assert_eq!(login_command("#!/bin/sh\necho hi\n"), None);
    }

    /// Exit 0 is a login that works; any other exit hands back stderr.
    #[test]
    fn run_login_reports_the_exit_and_stderr() {
        let sh = |body: &str| vec!["sh".to_string(), "-c".into(), body.into()];
        assert_eq!(run_login(&sh("exit 0")), LoginOutcome::LoggedIn);
        assert_eq!(
            run_login(&sh("echo nope >&2; exit 3")),
            LoginOutcome::Failed {
                stderr: "nope\n".into()
            }
        );
        assert!(matches!(
            run_login(&["definitely-not-a-real-binary-xyz".to_string()]),
            LoginOutcome::NotRun(_)
        ));
    }

    /// A command that never exits is killed once the bound passes, and the
    /// call returns promptly instead of waiting on it.
    #[test]
    fn run_login_stops_a_command_that_never_exits() {
        let started = std::time::Instant::now();
        let outcome = run_login_within(
            &["sleep".to_string(), "30".to_string()],
            Duration::from_millis(300),
        );
        assert_eq!(outcome, LoginOutcome::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(LOGIN_TIMEOUT >= Duration::from_secs(1));
    }

    /// A command that exits while a background descendant still holds its
    /// stderr open returns at once, not when the descendant finally exits.
    #[test]
    fn run_login_does_not_wait_on_a_descendant_holding_stderr() {
        let sh = |body: &str| vec!["sh".to_string(), "-c".into(), body.into()];
        let started = std::time::Instant::now();
        assert_eq!(
            run_login_within(&sh("sleep 30 & exit 0"), Duration::from_millis(500)),
            LoginOutcome::LoggedIn
        );
        let outcome = run_login_within(&sh("sleep 30 & exit 1"), Duration::from_millis(500));
        assert!(
            matches!(outcome, LoginOutcome::Failed { .. }),
            "{outcome:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A script with no `# spoolway-requires:` line at all reads back empty
    /// — the acceptance criterion that a hook declaring nothing is checked
    /// exactly as it is today.
    #[test]
    fn required_tools_is_empty_with_no_declaration() {
        assert!(required_tools("#!/bin/sh\necho hi\n").is_empty());
    }

    /// The whole of what makes `hook_path`'s join safe: a name holding a
    /// separator, or naming `.` or `..`, is never one path component
    /// (review finding 56).
    #[test]
    fn is_bare_filename_refuses_anything_that_is_not_one_component() {
        assert!(is_bare_filename("github.sh"));
        assert!(is_bare_filename("jira-cloud.sh"));
        for escaping in ["../evil.sh", "sub/dir.sh", "a\\b.sh", ".", ".."] {
            assert!(!is_bare_filename(escaping), "`{escaping}` is not bare");
        }
    }

    /// A reference that carries `/` or `../` — a URL is the natural thing to
    /// type at `spoolway issue show` — is reduced to one path component before
    /// it names any tracking file (review finding 18).
    #[test]
    fn fetch_key_is_always_one_safe_component() {
        for reference in [
            "https://github.com/o/r/issues/42",
            "../../etc/passwd",
            "o/r#42",
            "PROJ-123",
        ] {
            let key = fetch_key(reference);
            assert!(is_bare_filename(&key), "`{reference}` → `{key}`");
            assert!(key.starts_with("fetch-"), "`{reference}` → `{key}`");
        }
        // Two references that slug alike still get their own files.
        assert_ne!(fetch_key("o/r#42"), fetch_key("o/r/issues/42"));
    }

    /// A `hook` that is not a bare filename runs nothing at all — the same
    /// as a blank one — rather than being joined onto the hooks directory
    /// and trusted to stay inside it.
    #[test]
    fn a_hook_naming_a_path_fires_nothing() {
        let (mut repo, _root_guard) = fixture("path-traversal");
        repo.config.issue_tracking.hook = "../escaped".into();
        let t = task("demo", |_| {});

        fire(&repo, &t, crate::pipeline::QUEUED, 1).unwrap();
        assert_eq!(exit_code(&repo, &t, crate::pipeline::QUEUED), None);
        assert!(
            std::fs::read_dir(repo.tracking_dir())
                .map(|mut d| d.next().is_none())
                .unwrap_or(true),
            "nothing was ever started"
        );
    }

    /// [`forget`] is the whole road out of a hook stop: a failed run stays
    /// failed until this clears it, and the next `fire` sees `Fresh` again
    /// and actually restarts it.
    #[test]
    fn forget_lets_fire_restart_a_failed_run() {
        let (mut repo, _root_guard) = fixture("forget");
        with_hook(&mut repo, "flaky.sh", "exit 1");
        let t = task("demo", |_| {});

        fire(&repo, &t, crate::pipeline::DONE, 1).unwrap();
        settle(&repo, &t, crate::pipeline::DONE);
        assert_eq!(exit_code(&repo, &t, crate::pipeline::DONE), Some(1));

        forget(&repo, &t, crate::pipeline::DONE);
        assert_eq!(
            exit_code(&repo, &t, crate::pipeline::DONE),
            None,
            "forgetting the run must clear its exit code"
        );
        fire(&repo, &t, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::DONE),
            RunState::Exited(1)
        );
    }

    /// No hook configured means `open_ticket` starts no process at all —
    /// the same "no configuration, no behaviour" contract [`fire`] gives.
    #[test]
    fn open_ticket_with_no_hook_starts_nothing() {
        let (repo, _root_guard) = fixture("open-no-hook");
        let t = task("demo", |_| {});
        assert_eq!(
            open_ticket(&repo, &t, 1, "", "", "", "demo.md", OpenWait::Block).unwrap(),
            OpenResult::NoHook
        );
    }

    /// An `open` hook polled rather than waited on is started once and
    /// left running: the first call starts it, the next finds it going, and
    /// the call after it has finished reads its answer. A hook started a
    /// second time would open a second ticket.
    #[test]
    fn a_polled_open_hook_is_started_once_and_adopted_until_it_answers() {
        let (mut repo, _root_guard) = fixture("open-poll");
        let starts = repo.root.join("starts");
        // The hook answers when the test says so, not after a sleep a loaded
        // machine could outlast. The wait is bounded at ten seconds so a
        // failed test does not leave the hook running.
        let release = repo.root.join("release");
        with_hook(
            &mut repo,
            "open.sh",
            &format!(
                "echo started >>'{}'; i=0; \
                 while [ ! -f '{}' ] && [ $i -lt 200 ]; do sleep 0.05; i=$((i+1)); done; \
                 echo ticket=T-1 >\"$SPOOLWAY_OUT\"",
                starts.display(),
                release.display()
            ),
        );
        let t = task("demo", |_| {});
        let poll = || open_ticket(&repo, &t, 1, "", "", "", "", OpenWait::Poll).unwrap();

        assert_eq!(poll(), OpenResult::Pending { started: true });
        assert_eq!(poll(), OpenResult::Pending { started: false });
        std::fs::write(&release, "").unwrap();
        let answer = loop {
            match poll() {
                OpenResult::Pending { .. } => std::thread::sleep(Duration::from_millis(50)),
                settled => break settled,
            }
        };
        let OpenResult::Answered { ticket, .. } = answer else {
            panic!("expected an answer: {answer:?}");
        };
        assert_eq!(ticket, "T-1");
        assert_eq!(std::fs::read_to_string(&starts).unwrap().lines().count(), 1);

        // Left in place for a batch's next pass, until the caller settles it.
        assert!(matches!(poll(), OpenResult::Answered { .. }));
        assert_eq!(std::fs::read_to_string(&starts).unwrap().lines().count(), 1);
        // Settled and forgotten, the next call starts a hook of its own, and
        // that one waits for a release too.
        std::fs::remove_file(&release).unwrap();
        settle_opens(&repo, std::slice::from_ref(&t));
        assert_eq!(poll(), OpenResult::Pending { started: true });
        stop_and_reclaim(&repo, t.id());
    }

    /// A `queue add` that waits adopts a hook an earlier, stopped caller left
    /// running — it waits on that run and reads its answer rather than
    /// starting a second.
    #[test]
    fn a_waiting_open_adopts_a_hook_left_running() {
        let (mut repo, _root_guard) = fixture("open-adopt-block");
        let starts = repo.root.join("starts");
        with_hook(
            &mut repo,
            "open.sh",
            &format!(
                "echo started >>'{}'; sleep 1; echo ticket=T-2 >\"$SPOOLWAY_OUT\"",
                starts.display()
            ),
        );
        let t = task("demo", |_| {});
        let open = |wait| open_ticket(&repo, &t, 1, "", "", "", "", wait).unwrap();

        assert_eq!(open(OpenWait::Poll), OpenResult::Pending { started: true });
        let OpenResult::Answered { ticket, .. } = open(OpenWait::Block) else {
            panic!("expected an answer");
        };
        assert_eq!(ticket, "T-2");
        assert_eq!(std::fs::read_to_string(&starts).unwrap().lines().count(), 1);
        // Read by a waiting caller, so nothing is left to be read twice.
        assert_eq!(
            runs(&repo).state(&Runs::key("open", t.id())),
            RunState::Fresh
        );
    }

    /// Two `queue add`s of one id at once adopt one run. The first to read
    /// the answer clears the run's files, and the second still waiting must
    /// get the same answer, not sit out the limit and report a hook that
    /// answered as stopped.
    #[test]
    fn two_waiting_callers_of_one_id_both_get_the_answer() {
        let (mut repo, _root_guard) = fixture("open-two-waiters");
        let starts = repo.root.join("starts");
        with_hook(
            &mut repo,
            "open.sh",
            &format!(
                "echo started >>'{}'; sleep 1; echo ticket=T-3 >\"$SPOOLWAY_OUT\"",
                starts.display()
            ),
        );
        let t = task("demo", |_| {});
        // The first caller starts the hook; the second joins it while it runs.
        assert_eq!(
            open_ticket(&repo, &t, 1, "", "", "", "", OpenWait::Poll).unwrap(),
            OpenResult::Pending { started: true }
        );
        let began = std::time::Instant::now();
        let answers: Vec<OpenResult> = std::thread::scope(|scope| {
            let callers: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        open_ticket(&repo, &t, 1, "", "", "", "", OpenWait::Block).unwrap()
                    })
                })
                .collect();
            callers
                .into_iter()
                .map(|call| call.join().unwrap())
                .collect()
        });
        for answer in &answers {
            let OpenResult::Answered { ticket, .. } = answer else {
                panic!("expected an answer, got {answer:?}");
            };
            assert_eq!(ticket, "T-3");
        }
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "no caller sat out the limit"
        );
        assert_eq!(std::fs::read_to_string(&starts).unwrap().lines().count(), 1);
        stop_and_reclaim(&repo, t.id());
    }

    /// A waiter whose run is read and forgotten by another caller while it
    /// waits gets that caller's outcome, not a timeout. The other caller is
    /// played here by the test itself, forgetting the run the moment it
    /// settles, while the waiter polls slowly enough to be asleep then.
    #[test]
    fn a_waiter_whose_run_another_caller_forgets_gets_its_outcome() {
        let (mut repo, _root_guard) = fixture("open-forgotten-under-waiter");
        with_hook(&mut repo, "open.sh", "sleep 1");
        let t = task("demo", |_| {});
        assert_eq!(
            open_ticket(&repo, &t, 1, "", "", "", "", OpenWait::Poll).unwrap(),
            OpenResult::Pending { started: true }
        );
        let key = Runs::key("open", t.id());
        let marker = opened_path(&repo.tracking_dir(), &key);
        let runs = runs(&repo);
        let began = std::time::Instant::now();
        let waited = std::thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                wait_open(
                    &runs,
                    &key,
                    &marker,
                    Duration::from_secs(10),
                    Duration::from_millis(500),
                )
            });
            while !matches!(runs.state(&key), RunState::Exited(_)) {
                std::thread::sleep(Duration::from_millis(1));
            }
            forget_read(&runs, &marker, &key);
            waiter.join().unwrap()
        });
        assert_eq!(waited, Some(RunState::Exited(0)));
        assert!(
            began.elapsed() < Duration::from_secs(8),
            "it did not time out"
        );
        stop_and_reclaim(&repo, t.id());
    }

    /// A finished `open` run nobody here started — what a binary from before
    /// the hook ran in the background left after a failed `queue add` — is
    /// not an answer. The hook runs, and the stale failure is not replayed.
    #[test]
    fn a_finished_open_run_left_by_an_older_binary_is_not_replayed() {
        let (mut repo, _root_guard) = fixture("open-stale-run");
        let starts = repo.root.join("starts");
        with_hook(
            &mut repo,
            "open.sh",
            &format!(
                "echo started >>'{}'; echo ticket=T-4 >\"$SPOOLWAY_OUT\"",
                starts.display()
            ),
        );
        let t = task("demo", |_| {});
        let key = Runs::key("open", t.id());
        std::fs::create_dir_all(repo.tracking_dir()).unwrap();
        std::fs::write(repo.tracking_dir().join(format!("{key}.exit")), "1\n").unwrap();
        assert_eq!(runs(&repo).state(&key), RunState::Exited(1));

        let OpenResult::Answered { ticket, .. } =
            open_ticket(&repo, &t, 1, "", "", "", "", OpenWait::Block).unwrap()
        else {
            panic!("the stale failure was replayed");
        };
        assert_eq!(ticket, "T-4");
        assert_eq!(std::fs::read_to_string(&starts).unwrap().lines().count(), 1);
        stop_and_reclaim(&repo, t.id());
    }

    /// A dispatcher deciding whether to stop asks whether an `open` hook is
    /// still going, and a settled one does not count.
    #[test]
    fn an_open_hook_running_keeps_a_dispatcher_from_stopping_until_it_ends() {
        let (mut repo, _root_guard) = fixture("open-any-running");
        with_hook(&mut repo, "open.sh", "sleep 1");
        let t = task("demo", |_| {});
        assert!(!any_open_running(&repo));
        open_ticket(&repo, &t, 1, "", "", "", "", OpenWait::Poll).unwrap();
        assert!(any_open_running(&repo));
        while any_open_running(&repo) {
            std::thread::sleep(Duration::from_millis(50));
        }
        stop_and_reclaim(&repo, t.id());
    }

    /// The reason is the hook's own words but not its control characters or
    /// its length: the line is saved in front matter and drawn on the board,
    /// so an escape code or a kilobyte-long JSON body must not reach either.
    /// Quoting the raw line would keep the escape bytes and the whole body.
    #[test]
    fn a_failure_reason_has_no_control_characters_and_a_bounded_length() {
        let (_repo, root) = fixture("failure-reason-clean");
        let log = root.join("run.log");

        std::fs::write(&log, "\n\x1b[31merror\x1b[0m connecting\r\nsecond\n").unwrap();
        assert_eq!(failure_reason(&log, 1), "error connecting");

        std::fs::write(&log, "\x1b[2Kerror connecting\n").unwrap();
        assert_eq!(failure_reason(&log, 1), "error connecting");

        std::fs::write(&log, "\x1b]8;;http://x/m\x07link\x1b]8;;\x1b\\ text\n").unwrap();
        assert_eq!(failure_reason(&log, 1), "link text");

        std::fs::write(&log, "\x07\n\x1b[0m\nerror connecting to api.github.com\n").unwrap();
        assert_eq!(
            failure_reason(&log, 1),
            "error connecting to api.github.com"
        );

        std::fs::write(&log, "HTTP 404\tNot Found\n").unwrap();
        assert_eq!(failure_reason(&log, 1), "HTTP 404 Not Found");

        std::fs::write(&log, "progress\x1b\nerror connecting\n").unwrap();
        assert_eq!(failure_reason(&log, 1), "progress");

        std::fs::write(&log, "\x1b\r\n\x07\n").unwrap();
        assert_eq!(failure_reason(&log, 3), "no output, exit 3");

        std::fs::write(&log, "x".repeat(FAILURE_REASON_MAX + 50)).unwrap();
        let reason = failure_reason(&log, 1);
        assert_eq!(reason.chars().count(), FAILURE_REASON_MAX + 1, "{reason}");
        assert!(reason.ends_with('…'), "{reason}");

        std::fs::write(&log, "x".repeat(FAILURE_REASON_MAX)).unwrap();
        assert!(!failure_reason(&log, 1).ends_with('…'));
    }

    /// An adopted hook that is already past its limit is stopped with
    /// everything it started, for a polling caller as for a waiting one.
    #[test]
    fn an_adopted_open_hook_past_its_limit_is_stopped_with_its_children() {
        let (mut repo, _root_guard) = fixture("open-adopt-overdue");
        let child_pid = repo.root.join("child.pid");
        with_hook(
            &mut repo,
            "open.sh",
            &format!("sleep 300 & echo $! >'{}'; wait", child_pid.display()),
        );
        let t = task("demo", |_| {});
        assert_eq!(
            open_ticket(&repo, &t, 1, "", "", "", "", OpenWait::Poll).unwrap(),
            OpenResult::Pending { started: true }
        );
        // The hook runs in the background, so on a slow runner it can be
        // stopped before its shell has written the child's pid. Wait for
        // that pid first: a stop that comes sooner has no child to take.
        let began = std::time::Instant::now();
        while !std::fs::read_to_string(&child_pid).is_ok_and(|s| s.ends_with('\n')) {
            assert!(
                began.elapsed() < Duration::from_secs(30),
                "the hook never wrote its child's pid"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let key = Runs::key("open", t.id());
        std::fs::File::options()
            .write(true)
            .open(repo.tracking_dir().join(format!("{key}.pid")))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(120))
            .unwrap();

        assert_eq!(
            open_ticket(&repo, &t, 1, "", "", "", "", OpenWait::Poll).unwrap(),
            OpenResult::TimedOut
        );
        let child: u32 = std::fs::read_to_string(&child_pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            !crate::headless::alive(child),
            "the child outlived the stop"
        );
    }

    /// A hook that answers cleanly hands back exactly what it wrote to
    /// `SPOOLWAY_OUT`. The hook builds the whole issue body itself, from
    /// `SPOOLWAY_TASK_FILE` and `SPOOLWAY_GROUP_DESCRIPTION` alone — this
    /// proves both actually reach it, rather than a file spoolway rendered
    /// for it.
    #[test]
    fn open_ticket_reads_the_answer_and_hands_the_hook_the_task_file_and_description() {
        let (mut repo, _root_guard) = fixture("open-answers");
        with_hook(
            &mut repo,
            "open.sh",
            r#"cat "$SPOOLWAY_TASK_FILE" >"$SPOOLWAY_OUT.task-file.seen"
               echo "$SPOOLWAY_GROUP_DESCRIPTION" >"$SPOOLWAY_OUT.description.seen"
               { echo "epic=$SPOOLWAY_GROUP_SIZE-parents:$SPOOLWAY_DEPENDS_TICKETS"; \
                 echo "ticket=acme/app#43"; } >"$SPOOLWAY_OUT""#,
        );
        let t = task("scan-pending", |f| {
            f.group = Some("scanner-rework".into());
            f.source = Some("/plans/scanner-rework.html".into());
        });

        // The task this task came from, sitting wherever `queue add`
        // reads it from mid-flight — not `t.path`, which names where it
        // will land in the queue, a file that does not exist yet.
        let source_doc = repo.root.join("scan-pending.md");
        std::fs::write(&source_doc, "the task's own live contents\n").unwrap();

        let result = open_ticket(
            &repo,
            &t,
            3,
            "",
            "acme/app#42",
            "Mirrors a group of scans.",
            &source_doc.display().to_string(),
            OpenWait::Block,
        )
        .unwrap();
        assert_eq!(
            result,
            OpenResult::Answered {
                epic: "3-parents:acme/app#42".into(),
                ticket: "acme/app#43".into(),
                slug: String::new(),
                url: String::new(),
            }
        );

        let key = Runs::key("open", "scan-pending");
        // `SPOOLWAY_TASK_FILE` names a path the hook can actually open and
        // read — the task's real, current contents, not the queue path
        // `validate_batch` has merely decided on.
        let task_file_seen = std::fs::read_to_string(
            repo.tracking_dir()
                .join(format!("{key}.out.task-file.seen")),
        )
        .unwrap();
        assert_eq!(task_file_seen, "the task's own live contents\n");

        let description_seen = std::fs::read_to_string(
            repo.tracking_dir()
                .join(format!("{key}.out.description.seen")),
        )
        .unwrap();
        assert_eq!(description_seen.trim(), "Mirrors a group of scans.");
    }

    /// A hook that exits non-zero is `Failed`, carrying the code back rather
    /// than an answer — nothing in `SPOOLWAY_OUT` is trusted once the script
    /// itself said it did not finish cleanly.
    #[test]
    fn open_ticket_reports_a_failed_exit() {
        let (mut repo, _root_guard) = fixture("open-fails");
        with_hook(&mut repo, "boom.sh", "exit 7");
        let t = task("split-fields", |_| {});

        assert_eq!(
            open_ticket(&repo, &t, 1, "", "", "", "split-fields.md", OpenWait::Block).unwrap(),
            OpenResult::Failed { exit_code: Some(7) }
        );
    }

    /// No hook configured means `fetch_issue` starts no process at all — the
    /// same "no configuration, no behaviour" contract every other event
    /// gives.
    #[test]
    fn fetch_issue_with_no_hook_starts_nothing() {
        let (repo, _root_guard) = fixture("fetch-no-hook");
        assert_eq!(fetch_issue(&repo, "57").unwrap(), FetchResult::NoHook);
    }

    /// A hook script that has never heard of `fetch` — every install's,
    /// before somebody adds the branch — is caught before it is ever run,
    /// not left to answer an empty issue that reads as a real one.
    #[test]
    fn fetch_issue_with_no_fetch_branch_runs_nothing() {
        let (mut repo, _root_guard) = fixture("fetch-unimplemented");
        with_hook(
            &mut repo,
            "old.sh",
            "case \"$SPOOLWAY_EVENT\" in blocked|paused) ;; *) exit 0 ;; esac",
        );
        assert_eq!(
            fetch_issue(&repo, "57").unwrap(),
            FetchResult::NoFetchBranch
        );
        assert!(
            std::fs::read_dir(repo.tracking_dir())
                .map(|mut d| d.next().is_none())
                .unwrap_or(true),
            "nothing was ever started"
        );
    }

    /// A hook that answers cleanly hands back exactly what it wrote to
    /// `SPOOLWAY_OUT`, with the reference and project key it was given.
    #[test]
    fn fetch_issue_reads_the_answer_back() {
        let (mut repo, _root_guard) = fixture("fetch-answers");
        repo.config.issue_tracking.project_key = "acme/app".into();
        with_hook(
            &mut repo,
            "fetch.sh",
            r#"if [ "$SPOOLWAY_EVENT" = fetch ]; then
                 printf '{"ref":"%s","project":"%s"}' "$SPOOLWAY_REF" "$SPOOLWAY_PROJECT_KEY" \
                   > "$SPOOLWAY_OUT"
                 exit 0
               fi"#,
        );

        let result = fetch_issue(&repo, "57").unwrap();
        assert_eq!(
            result,
            FetchResult::Answered(r#"{"ref":"57","project":"acme/app"}"#.to_string())
        );
    }

    /// A hook that exits non-zero on `fetch` is `Failed`, the same as `open`.
    #[test]
    fn fetch_issue_reports_a_failed_exit() {
        let (mut repo, _root_guard) = fixture("fetch-fails");
        with_hook(
            &mut repo,
            "boom.sh",
            "case \"$SPOOLWAY_EVENT\" in fetch) exit 9 ;; esac",
        );

        assert_eq!(
            fetch_issue(&repo, "57").unwrap(),
            FetchResult::Failed { exit_code: Some(9) }
        );
    }

    /// The static check both `fetch_issue` and `doctor` run before ever
    /// invoking a hook — a plain substring search over the script's own text.
    #[test]
    fn has_fetch_branch_is_a_plain_substring_search() {
        assert!(has_fetch_branch(
            "case \"$SPOOLWAY_EVENT\" in fetch) ... ;; esac"
        ));
        assert!(!has_fetch_branch(
            "case \"$SPOOLWAY_EVENT\" in open) ... ;; esac"
        ));
    }

    /// What `doctor` reports: a configured hook whose own script has no
    /// `fetch` branch names the script, and one that does — or no hook at
    /// all — reports nothing.
    #[test]
    fn missing_fetch_branch_names_a_hook_with_no_fetch_case() {
        let (repo, _root_guard) = fixture("missing-fetch");
        std::fs::write(
            repo.checkout.join(".spoolway/hooks/old.sh"),
            "#!/bin/sh\ncase \"$SPOOLWAY_EVENT\" in blocked|paused) ;; *) exit 0 ;; esac\n",
        )
        .unwrap();
        std::fs::write(
            repo.checkout.join(".spoolway/hooks/current.sh"),
            "#!/bin/sh\ncase \"$SPOOLWAY_EVENT\" in fetch) ;; esac\n",
        )
        .unwrap();

        assert_eq!(
            missing_fetch_branch(&repo.checkout, "old.sh"),
            Some("old.sh".to_string())
        );
        assert_eq!(missing_fetch_branch(&repo.checkout, "current.sh"), None);
        assert_eq!(missing_fetch_branch(&repo.checkout, ""), None);
        assert_eq!(missing_fetch_branch(&repo.checkout, "../escaped"), None);
    }

    /// `read_answer` picks up the two new optional lines, in any order, and a
    /// hook writing neither reads them back blank — exactly as a missing
    /// `epic=` already does.
    #[test]
    fn read_answer_parses_slug_and_url_when_present_and_blank_when_not() {
        let (repo, _root_guard) = fixture("read-answer-slug");
        let with = repo.tracking_dir().join("with.out");
        std::fs::create_dir_all(repo.tracking_dir()).unwrap();
        std::fs::write(
            &with,
            "url=https://acme.atlassian.net/browse/PROJ-12\nticket=PROJ-13\nslug=proj-12\n",
        )
        .unwrap();
        assert_eq!(
            read_answer(&with),
            Answer {
                epic: String::new(),
                ticket: "PROJ-13".into(),
                slug: "proj-12".into(),
                url: "https://acme.atlassian.net/browse/PROJ-12".into(),
            }
        );

        let without = repo.tracking_dir().join("without.out");
        std::fs::write(&without, "epic=PROJ-12\nticket=PROJ-13\n").unwrap();
        let answer = read_answer(&without);
        assert!(answer.slug.is_empty());
        assert!(answer.url.is_empty());
    }

    /// What `doctor` reports when `key_in_names` is on: a configured hook
    /// whose own script never writes `slug=` names the script, and one that
    /// does — or the flag being off — reports nothing.
    #[test]
    fn missing_slug_line_names_a_hook_that_never_writes_one() {
        let (repo, _root_guard) = fixture("missing-slug");
        std::fs::write(
            repo.checkout.join(".spoolway/hooks/old.sh"),
            "#!/bin/sh\n{ echo \"epic=$SPOOLWAY_EPIC\"; echo \"ticket=x\"; } >\"$SPOOLWAY_OUT\"\n",
        )
        .unwrap();
        std::fs::write(
            repo.checkout.join(".spoolway/hooks/current.sh"),
            "#!/bin/sh\necho \"slug=proj-12\" >>\"$SPOOLWAY_OUT\"\n",
        )
        .unwrap();

        assert_eq!(
            missing_slug_line(&repo.checkout, "old.sh", true),
            Some("old.sh".to_string())
        );
        assert_eq!(missing_slug_line(&repo.checkout, "current.sh", true), None);
        // The flag being off is nothing to report, whatever the script says.
        assert_eq!(missing_slug_line(&repo.checkout, "old.sh", false), None);
        assert_eq!(missing_slug_line(&repo.checkout, "", true), None);
        assert_eq!(missing_slug_line(&repo.checkout, "../escaped", true), None);
    }

    // The shipped `github.sh`'s `done` branch, run for real rather than
    // asserted on by substring: a stub `gh` on `PATH` ahead of the real one
    // (the way `spoolway stack`'s own end-to-end suite stubs `gh` through
    // `SPOOLWAY_GH` — `github.sh` has no such override, so the redirection
    // has to happen at `PATH` instead) records every call it receives under
    // `stub/` inside the fixture's own root, which is also the hook's `$PWD`
    // — `Runs::start` always runs a hook with `cwd` set to `repo.root` — so
    // every test fixture's `stub/` directory is already isolated by
    // `fixture`'s own scratch root and nothing here needs a process-global
    // environment variable.

    /// A `gh` stand-in for the `done`-branch tests below, and the `open`-
    /// branch label tests beside them: it logs every invocation, answers
    /// `pr view`'s `--json url` shape from a file the test writes first,
    /// captures whatever `--body` argument `gh issue comment` is given
    /// (`gh pr comment` is still handled, for a test that wants to prove the
    /// hook never calls it), answers `gh label list` from
    /// `stub/existing_labels` (one name per line, blank when the file is
    /// absent), mints an increasing `https://github.com/o/r/issues/<n>` for
    /// every `gh issue create`, and can be told to fail any of its calls
    /// independently — `stub/pr_view_fail` for the branch lookup,
    /// `stub/issue_edit_fail` for the label swap, `stub/issue_comment_fail`
    /// for the final "Ready for review" comment, `stub/label_list_fail` and
    /// `stub/label_create_fail` for the label tests — which is what the
    /// failure-propagation tests below each need one of. `stub/pr_view_none`
    /// makes `pr view` answer the way real `gh` does for a branch with no
    /// pull request, and `stub/open_children` lists the group issue's
    /// tickets that are still open for the `gh api` sub-issue lookup.
    fn write_stub_gh(bin_dir: &std::path::Path) {
        std::fs::create_dir_all(bin_dir).unwrap();
        let script = r#"#!/bin/sh
echo "$*" >> stub/gh.log
# `--body` always takes its text as the very next argument here — captured
# by walking "$@" rather than assuming a fixed position, since `pr comment`
# and `issue comment` each carry a different number of flags ahead of it.
body=""
prev=""
for arg in "$@"; do
  [ "$prev" = "--body" ] && body=$arg
  prev=$arg
done
case "$1 $2" in
  "pr view")
    [ -f stub/pr_view_fail ] && exit 1
    [ -f stub/pr_view_denied ] && {
      echo "To get started with GitHub CLI, please run:  gh auth login" >&2
      exit 4
    }
    # What the real `gh pr view` says, on stderr, when the branch has none.
    [ -f stub/pr_view_none ] && {
      echo "no pull requests found for branch \"$3\"" >&2
      exit 1
    }
    cat stub/pr_url
    ;;
  "pr comment")
    [ -f stub/pr_comment_fail ] && exit 1
    printf '%s' "$body" > stub/pr_comment.received
    echo posted >> stub/pr_comment.log
    ;;
  "issue edit")
    [ -f stub/issue_edit_fail ] && exit 1
    echo "$*" >> stub/issue_edit.log
    ;;
  "issue comment")
    [ -f stub/issue_comment_fail ] && exit 1
    printf '%s' "$body" > stub/issue_comment.received
    echo posted >> stub/issue_comment.log
    ;;
  "issue close")
    echo "$*" >> stub/close.log
    ;;
  "api repos/"*"/issues/7/sub_issues")
    # The group issue's tickets still open, one number per line, as the
    # hook's `--jq` filter would leave them.
    cat stub/open_children 2>/dev/null
    ;;
  "label list")
    [ -f stub/label_list_fail ] && exit 1
    cat stub/existing_labels 2>/dev/null
    ;;
  "label create")
    [ -f stub/label_create_fail ] && exit 1
    echo "$*" >> stub/label_create.log
    ;;
  "issue create")
    [ -f stub/issue_create_fail ] && exit 1
    echo "$*" >> stub/issue_create.log
    n=$(cat stub/issue_counter 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" > stub/issue_counter
    echo "https://github.com/o/r/issues/$n"
    ;;
esac
exit 0
"#;
        let path = bin_dir.join("gh");
        std::fs::write(&path, script).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&path, perms).unwrap();
    }

    /// `real` (a shipped hook's own text, `#!/usr/bin/env bash` and all)
    /// with a `PATH=` override inserted right after its own shebang line,
    /// so the stub `gh` in `bin_dir` resolves ahead of any real one, and the
    /// shebang itself stays the file's first line — moving it would leave
    /// nothing to make `with_hook` write the script out verbatim instead of
    /// wrapping it in a `#!/bin/sh` of its own.
    fn pin_path_after_shebang(real: &str, bin_dir: &std::path::Path) -> String {
        let (shebang, rest) = real.split_once('\n').expect("a shipped hook has a body");
        format!("{shebang}\nPATH=\"{}:$PATH\"\n{rest}", bin_dir.display())
    }

    /// A fixture whose `.spoolway/hooks/github.sh` is the real shipped
    /// script — [`crate::assets::HOOK_SCRIPTS`], not a paraphrase of it —
    /// with one line prepended to put the stub `gh` above ahead of the
    /// (absent) real one on `PATH`. Returns the fixture, a `demo` task on
    /// `task/demo` naming `ticket` as given, and the `stub/` directory the
    /// test still needs to seed before calling [`fire`].
    fn github_done_fixture(
        name: &str,
        ticket: &str,
    ) -> (Repo, Task, PathBuf, crate::scratch::ScratchRoot) {
        let (mut repo, root_guard) = fixture(name);
        let stub = repo.root.join("stub");
        write_stub_gh(&stub.join("bin"));

        let real = crate::assets::HOOK_SCRIPTS
            .iter()
            .find(|(known, _)| *known == "github.sh")
            .expect("github.sh is a shipped hook")
            .1;
        let script = pin_path_after_shebang(real, &stub.join("bin"));
        with_hook(&mut repo, "github.sh", &script);

        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("demo.md"),
            "---\nid: demo\nstage: queued\n---\n",
        )
        .unwrap();
        let t = task("demo", |f| {
            f.branch = Some("task/demo".into());
            f.extra
                .insert("ticket".into(), serde_norway::Value::String(ticket.into()));
        });
        (repo, t, stub, root_guard)
    }

    /// `t` with the group issue `open` is recorded as having answered, which
    /// the `done` event hands the hook as `SPOOLWAY_EPIC`.
    fn with_epic(mut t: Task, epic: &str) -> Task {
        t.front
            .extra
            .insert("epic".into(), serde_norway::Value::String(epic.into()));
        t
    }

    /// [`github_done_fixture`]'s own counterpart for the `open` branch's
    /// label tests below: the same real, shipped `github.sh` against the
    /// same stub `gh`, but with nothing pinned to `ticket:` — `open_ticket`
    /// is what creates one — and `stub/existing_labels` seeded with the two
    /// `spoolway:*` labels every group and task already carries, so a test
    /// naming its own labels beside them proves the hook creates only what
    /// is actually missing.
    fn github_open_fixture(name: &str) -> (Repo, PathBuf, crate::scratch::ScratchRoot) {
        let (mut repo, root_guard) = fixture(name);
        let stub = repo.root.join("stub");
        write_stub_gh(&stub.join("bin"));
        std::fs::write(
            stub.join("existing_labels"),
            "spoolway:group\nspoolway:task\n",
        )
        .unwrap();

        let real = crate::assets::HOOK_SCRIPTS
            .iter()
            .find(|(known, _)| *known == "github.sh")
            .expect("github.sh is a shipped hook")
            .1;
        let script = pin_path_after_shebang(real, &stub.join("bin"));
        with_hook(&mut repo, "github.sh", &script);
        (repo, stub, root_guard)
    }

    /// Acceptance criteria: `open` creates only the labels `gh label list`
    /// does not already show, never with `--force`, and adds every label
    /// to both the task's own ticket and its group's epic, beside the
    /// `spoolway:*` labels each already carries.
    #[test]
    fn github_sh_open_creates_missing_labels_and_adds_them_to_both_issues() {
        let (repo, stub, _root_guard) = github_open_fixture("open-labels-new-epic");
        let t = task("demo", |f| {
            f.title = "add labels".into();
            f.group = Some("labelled-group".into());
            f.labels = vec!["bug".to_string(), "needs-triage".to_string()];
        });

        let result = open_ticket(
            &repo,
            &t,
            1,
            "",
            "",
            "a group needing labels",
            "",
            OpenWait::Block,
        )
        .unwrap();
        let OpenResult::Answered { epic, ticket, .. } = result else {
            panic!("expected an answered open: {result:?}");
        };
        assert_eq!(epic, "https://github.com/o/r/issues/1");
        assert_eq!(ticket, "https://github.com/o/r/issues/2");

        let create_log = std::fs::read_to_string(stub.join("label_create.log")).unwrap();
        assert!(create_log.contains("bug"), "{create_log}");
        assert!(create_log.contains("needs-triage"), "{create_log}");
        assert!(
            !create_log.contains("spoolway:"),
            "an already-existing label was created again: {create_log}"
        );

        let gh_log = std::fs::read_to_string(stub.join("gh.log")).unwrap();
        assert!(
            !gh_log.contains("--force"),
            "an existing label must never be forced: {gh_log}"
        );

        let issue_log = std::fs::read_to_string(stub.join("issue_create.log")).unwrap();
        let mut calls = issue_log.lines();
        let epic_call = calls.next().unwrap();
        let ticket_call = calls.next().unwrap();
        for call in [epic_call, ticket_call] {
            assert!(call.contains("--label bug"), "{call}");
            assert!(call.contains("--label needs-triage"), "{call}");
        }
        assert!(epic_call.contains("--label spoolway:group"), "{epic_call}");
        assert!(
            ticket_call.contains("--label spoolway:task"),
            "{ticket_call}"
        );
    }

    /// Review finding, ported: GitHub treats a label's name case-
    /// insensitively, so a task naming `Bug` where the repository already
    /// has `bug` must not try to create a second one — that call would fail
    /// as a duplicate and take the whole `open` event down with it, exactly
    /// the failure a case-sensitive match let through. This also proves
    /// `gh label list` is asked for more than its own default 30-row limit
    /// — a repository with more labels than that would otherwise read an
    /// older one as missing the same way.
    #[test]
    fn github_sh_open_matches_an_existing_label_case_insensitively() {
        let (repo, stub, _root_guard) = github_open_fixture("open-labels-case-insensitive");
        std::fs::write(
            stub.join("existing_labels"),
            "spoolway:group\nspoolway:task\nBug\n",
        )
        .unwrap();
        let t = task("demo", |f| {
            f.title = "case-insensitive label".into();
            f.group = Some("labelled-group".into());
            f.labels = vec!["bug".to_string()];
        });

        let result = open_ticket(
            &repo,
            &t,
            1,
            "",
            "",
            "a group needing labels",
            "",
            OpenWait::Block,
        )
        .unwrap();
        assert!(matches!(result, OpenResult::Answered { .. }), "{result:?}");

        assert!(
            !stub.join("label_create.log").exists(),
            "`bug` was created again though `Bug` already existed"
        );

        let gh_log = std::fs::read_to_string(stub.join("gh.log")).unwrap();
        assert!(
            gh_log.contains("label list") && gh_log.contains("-L 1000"),
            "gh label list must ask past its own 30-row default: {gh_log}"
        );
    }

    /// A group's epic already open from an earlier task in the same batch
    /// still picks up a later task's own labels — added by `gh issue edit
    /// --add-label`, since `open` never creates the epic a second time —
    /// the union effect that gives the group issue every task's labels
    /// rather than only the first one's.
    #[test]
    fn github_sh_open_adds_a_later_tasks_labels_onto_an_already_open_epic() {
        let (repo, stub, _root_guard) = github_open_fixture("open-labels-existing-epic");
        let t = task("demo", |f| {
            f.title = "second of the group".into();
            f.group = Some("labelled-group".into());
            f.labels = vec!["docs".to_string()];
        });

        let result = open_ticket(
            &repo,
            &t,
            2,
            "https://github.com/o/r/issues/9",
            "",
            "a group needing labels",
            "",
            OpenWait::Block,
        )
        .unwrap();
        let OpenResult::Answered { epic, .. } = result else {
            panic!("expected an answered open: {result:?}");
        };
        assert_eq!(
            epic, "https://github.com/o/r/issues/9",
            "the epic was not recreated"
        );

        let edit_log = std::fs::read_to_string(stub.join("issue_edit.log")).unwrap();
        assert!(
            edit_log.contains("https://github.com/o/r/issues/9"),
            "{edit_log}"
        );
        assert!(edit_log.contains("--add-label docs"), "{edit_log}");

        // Only the ticket goes through `issue create` here — the epic
        // already existed, so it must not appear a second time.
        let issue_log = std::fs::read_to_string(stub.join("issue_create.log")).unwrap();
        assert_eq!(issue_log.lines().count(), 1, "{issue_log}");
    }

    /// Acceptance criterion: `done` leaves the ticket open, never comments on
    /// the pull request itself, relabels the ticket for review, comments
    /// "Ready for review in &lt;PR URL&gt;" on it — the line a merge sweep
    /// reads to tell this ticket's own pull request apart from a sibling's —
    /// and closes nothing itself.
    #[test]
    fn github_sh_done_hands_the_ticket_to_its_pull_request_without_closing_it() {
        let (repo, t, stub, _root_guard) =
            github_done_fixture("done-handoff", "https://github.com/o/r/issues/12");
        std::fs::write(stub.join("pr_url"), "https://github.com/o/r/pull/9\n").unwrap();

        fire(&repo, &t, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::DONE),
            RunState::Exited(0)
        );

        assert!(
            !stub.join("pr_comment.log").exists(),
            "github.sh commented on the pull request again"
        );
        let edit = std::fs::read_to_string(stub.join("issue_edit.log")).unwrap();
        assert!(
            edit.contains("--remove-label spoolway:in-progress"),
            "{edit}"
        );
        assert!(edit.contains("--add-label spoolway:review"), "{edit}");
        let ready = std::fs::read_to_string(stub.join("issue_comment.received")).unwrap();
        assert_eq!(
            ready, "Ready for review in https://github.com/o/r/pull/9",
            "{ready}"
        );
        assert!(
            !stub.join("close.log").exists(),
            "the ticket or epic was closed"
        );
    }

    /// Review finding, ported: a failed pull-request lookup used to read
    /// exactly like "no pull request yet" and the hook would exit clean,
    /// though by the time `done` fires `spoolway stack` has always already
    /// opened one — so this is a real failure, not a normal case to skip
    /// past.
    #[test]
    fn github_sh_done_fails_when_the_pull_request_lookup_fails() {
        let (repo, t, stub, _root_guard) =
            github_done_fixture("done-lookup-fails", "https://github.com/o/r/issues/12");
        std::fs::write(stub.join("pr_view_fail"), "").unwrap();

        fire(&repo, &t, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::DONE),
            RunState::Exited(1)
        );

        assert!(!stub.join("pr_comment.log").exists());
        assert!(!stub.join("issue_edit.log").exists());
        assert!(!stub.join("issue_comment.log").exists());

        // Review finding: `pr=$(gh pr view ...)` fails inside its own
        // command substitution, and this trap is inherited into that
        // subshell — without the `BASH_SUBSHELL` guard in `hook_trace` the
        // trace would print twice, once from the subshell and once more
        // from the assignment once its own non-zero exit reaches the outer
        // shell. Exactly one trace, naming the whole assignment line.
        let log = std::fs::read_to_string(
            runs(&repo).log_path(&Runs::key(crate::pipeline::DONE, "demo")),
        )
        .unwrap();
        assert_eq!(
            log.matches("command failed (exit 1)").count(),
            1,
            "the trace must print exactly once: {log}"
        );
        assert!(log.contains("pr=$(gh pr view"), "{log}");
    }

    /// The same "never silently skip" rule applies when the lookup succeeds
    /// but finds nothing: a `done` this hook was fired for always has a
    /// pull request behind it, so no result is as much a failure as a
    /// nonzero exit is.
    #[test]
    fn github_sh_done_fails_when_no_pull_request_is_found() {
        let (repo, t, stub, _root_guard) =
            github_done_fixture("done-no-pr", "https://github.com/o/r/issues/12");
        std::fs::write(stub.join("pr_url"), "").unwrap();

        fire(&repo, &t, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::DONE),
            RunState::Exited(1)
        );

        assert!(!stub.join("pr_comment.log").exists());
    }

    /// A task that reaches `done` with no pull request on its branch, such
    /// as a release, has nothing left to review. The hook removes the
    /// in-progress label, says so on the ticket, closes it as completed,
    /// and exits 0 rather than holding finished work.
    #[test]
    fn github_sh_done_closes_the_ticket_as_completed_when_the_branch_has_no_pull_request() {
        let (repo, t, stub, _root_guard) =
            github_done_fixture("done-closes-no-pr", "https://github.com/o/r/issues/12");
        std::fs::write(stub.join("pr_view_none"), "").unwrap();

        fire(&repo, &t, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::DONE),
            RunState::Exited(0)
        );

        let edit = std::fs::read_to_string(stub.join("issue_edit.log")).unwrap();
        assert!(
            edit.contains("--remove-label spoolway:in-progress"),
            "{edit}"
        );
        assert!(!edit.contains("spoolway:review"), "{edit}");
        let comment = std::fs::read_to_string(stub.join("issue_comment.received")).unwrap();
        assert_eq!(comment, "Done. No pull request on task/demo.", "{comment}");
        let close = std::fs::read_to_string(stub.join("close.log")).unwrap();
        assert!(
            close.contains("issue close https://github.com/o/r/issues/12"),
            "{close}"
        );
        assert!(close.contains("--reason completed"), "{close}");
    }

    /// A `done` for the last task of its group closes the group issue too,
    /// when no ticket nested under it is still open.
    #[test]
    fn github_sh_done_with_no_pull_request_closes_the_group_when_it_is_the_last_and_all_are_closed()
    {
        let (repo, t, stub, _root_guard) =
            github_done_fixture("done-closes-group", "https://github.com/o/r/issues/12");
        let t = with_epic(t, "https://github.com/o/r/issues/7");
        std::fs::write(stub.join("pr_view_none"), "").unwrap();

        fire(&repo, &t, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::DONE),
            RunState::Exited(0)
        );

        let close = std::fs::read_to_string(stub.join("close.log")).unwrap();
        assert!(
            close.contains("issue close https://github.com/o/r/issues/7"),
            "{close}"
        );
    }

    /// A sibling still open under the group issue keeps the group open, as
    /// does a `done` that is not the group's last.
    #[test]
    fn github_sh_done_with_no_pull_request_leaves_the_group_open_while_a_ticket_is_open() {
        let (repo, t, stub, _root_guard) =
            github_done_fixture("done-keeps-group", "https://github.com/o/r/issues/12");
        let t = with_epic(t, "https://github.com/o/r/issues/7");
        std::fs::write(stub.join("pr_view_none"), "").unwrap();
        std::fs::write(stub.join("open_children"), "13\n").unwrap();

        fire(&repo, &t, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::DONE),
            RunState::Exited(0)
        );
        let close = std::fs::read_to_string(stub.join("close.log")).unwrap();
        assert!(!close.contains("issues/7"), "{close}");
        assert!(close.contains("issues/12"), "{close}");
    }

    /// Only a group's last task may close the group issue.
    #[test]
    fn github_sh_done_with_no_pull_request_leaves_the_group_open_when_not_the_last() {
        let (repo, t, stub, _root_guard) =
            github_done_fixture("done-not-last", "https://github.com/o/r/issues/12");
        let t = with_epic(t, "https://github.com/o/r/issues/7");
        std::fs::write(stub.join("pr_view_none"), "").unwrap();

        fire(&repo, &t, crate::pipeline::DONE, 2).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::DONE),
            RunState::Exited(0)
        );
        let close = std::fs::read_to_string(stub.join("close.log")).unwrap();
        assert!(!close.contains("issues/7"), "{close}");
    }

    /// A lookup failing for any reason other than "no pull requests found",
    /// such as `gh` not being logged in, must not read as a task with no
    /// pull request: the ticket stays open and the hook fails.
    #[test]
    fn github_sh_done_does_not_close_the_ticket_when_the_lookup_fails_for_another_reason() {
        let (repo, t, stub, _root_guard) =
            github_done_fixture("done-lookup-denied", "https://github.com/o/r/issues/12");
        std::fs::write(stub.join("pr_view_denied"), "").unwrap();

        fire(&repo, &t, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::DONE),
            RunState::Exited(4)
        );
        assert!(!stub.join("close.log").exists());
        assert!(!stub.join("issue_comment.log").exists());
    }

    /// A failed label swap must stop before the final "Ready for review"
    /// comment ever posts — nothing downstream of the failed call runs.
    #[test]
    fn github_sh_done_stops_when_the_label_swap_fails() {
        let (repo, t, stub, _root_guard) =
            github_done_fixture("done-label-fails", "https://github.com/o/r/issues/12");
        std::fs::write(stub.join("pr_url"), "https://github.com/o/r/pull/9\n").unwrap();
        std::fs::write(stub.join("issue_edit_fail"), "").unwrap();

        fire(&repo, &t, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::DONE),
            RunState::Exited(1)
        );

        assert!(!stub.join("issue_comment.log").exists());
    }

    /// Review finding, ported: a failed final comment used to be swallowed
    /// by the done branch's own unconditional success, so the hook could
    /// exit clean without ever describing the handoff as the acceptance
    /// criteria require. The label swap has already landed by this point, so
    /// a retry only needs to redo the one comment that failed.
    #[test]
    fn github_sh_done_fails_when_the_final_comment_fails() {
        let (repo, t, stub, _root_guard) =
            github_done_fixture("done-comment-fails", "https://github.com/o/r/issues/12");
        std::fs::write(stub.join("pr_url"), "https://github.com/o/r/pull/9\n").unwrap();
        std::fs::write(stub.join("issue_comment_fail"), "").unwrap();

        fire(&repo, &t, crate::pipeline::DONE, 1).unwrap();
        assert_eq!(
            settle(&repo, &t, crate::pipeline::DONE),
            RunState::Exited(1)
        );

        assert!(stub.join("issue_edit.log").exists());
    }
}
