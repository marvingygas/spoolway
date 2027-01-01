//! One line per problem, and one per dispatcher stop, per project, kept for
//! as many days as `housekeeping.retention_days` says, and for ever when it
//! is `0`.
//!
//! The board used to carry a pass's own trouble as an amber line in its
//! list of recent moves, since removed. That line pushed whatever the queue
//! was actually doing off the six rows a person has to read at a glance,
//! and it did so with the same string every pass until somebody cleared it.
//! This is where that trouble goes instead: appended here, in full, and left
//! off the board entirely.
//!
//! A line reads `<time>  <kind>  v=<version> <fields>  <sentence>`, built by
//! [`Problem`]. The kind comes from the fixed list in [`Kind`], so a team can
//! count kinds across many users' logs, and the task, step or pid a line
//! concerns sit in `key=value` fields instead of in the sentence. The time
//! stays first because `trim` here and `copy_problems` in `src/publish.rs`
//! both find an entry by it.
//!
//! The module also keeps copies of failed command steps' logs, in
//! `logs/<home's name>/` beside the problem log. It already owns the `logs/`
//! path, and a failed step's log is the other record of the same trouble.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::repo::Repo;

/// The longest sentence a line carries, in characters. A cause is often a
/// whole error chain or a command's stderr; the start of it names the fault,
/// and the rest only makes every line of a shared log longer.
const SENTENCE_MAX: usize = 300;

macro_rules! kinds {
    ($($variant:ident => $name:literal, $type:ident, $when:literal;)*) => {
        /// What kind of trouble a line records. The list is fixed: a team
        /// counts kinds across many users' logs, so a kind is never spelled
        /// two ways and never built from a message.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Kind {
            $($variant),*
        }

        impl Kind {
            /// Every kind, in the order `docs/problem-log.md` lists them.
            #[cfg(test)]
            pub const ALL: &'static [Kind] = &[$(Kind::$variant),*];

            /// The kind as it is written in a line.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Kind::$variant => $name),*
                }
            }

            /// The kind written as `name`, or none for a name this version
            /// does not know, such as one a newer version wrote.
            pub fn from_name(name: &str) -> Option<Kind> {
                match name {
                    $($name => Some(Kind::$variant),)*
                    _ => None,
                }
            }

            /// Whether the problem lasts across passes or happens once.
            pub fn is_condition(self) -> bool {
                match self {
                    $(Kind::$variant => stringify!($type) == "Condition"),*
                }
            }

            /// When the kind is written, in the words the docs table uses.
            #[cfg(test)]
            pub fn when(self) -> &'static str {
                match self {
                    $(Kind::$variant => $when),*
                }
            }
        }
    };
}

kinds! {
    DispatcherStopped => "dispatcher.stopped", Event,
        "A dispatcher stopped on ctrl-c, an empty queue, a spend ceiling, or when the board asked it to.";
    DispatcherExited => "dispatcher.exited", Event,
        "The dispatcher the board started exited on its own. Carries the exit status and the last of what it said.";
    DispatcherStarted => "dispatcher.started", Event,
        "A dispatcher started. Carries its pid, herdr, the agent CLIs a pipeline uses and the OS.";
    DispatcherRefused => "dispatcher.refused", Event,
        "`spoolway dispatch` refused to start.";
    LockTakenOver => "lock.taken-over", Event,
        "A stale dispatcher lock was taken over: the last dispatcher crashed. Carries `dead=`, its pid.";
    LockCleared => "lock.cleared", Event,
        "A stale task, ledger, publish or archive lock was cleared. Carries `lock=`.";
    LedgerUnbanked => "ledger.unbanked", Event,
        "A lane's spend was not written: it had no session, or its transcript was not found.";
    LedgerWriteFailed => "ledger.write-failed", Event,
        "A ledger line could not be written, or ledger lines could not be read.";
    ModelUnpriced => "model.unpriced", Condition,
        "A model has no price, so its rows have no `cost_usd`. Carries `model=`.";
    LockLost => "lock.lost", Event,
        "A dispatcher found `dispatch.pid` no longer named it, and stopped.";
    PassFailed => "pass.failed", Event,
        "A pass returned an error. The loop goes on to the next pass.";
    TaskUnparsable => "task.unparsable", Condition,
        "A queue file did not parse and was skipped.";
    TaskDuplicateId => "task.duplicate-id", Condition,
        "A queue file repeats the id of another queue file, and was skipped.";
    TaskLostDependency => "task.lost-dependency", Condition,
        "A queued task depends on an id that is not a task. The line carries `dep=` with that id.";
    TaskNoBase => "task.no-base", Condition,
        "A queued task has no `base:`.";
    TaskBaseConflict => "task.base-conflict", Condition,
        "A task's `base:` disagrees with its branch or the remote.";
    TaskStepUndefined => "task.step-undefined", Condition,
        "A task sits on a step its pipeline does not define.";
    TaskPaused => "task.paused", Event,
        "A task was paused because the branch it starts from does not exist.";
    PipelineUnresolved => "pipeline.unresolved", Condition,
        "No pipeline could be found for a task.";
    RouteFallThrough => "route.fall-through", Condition,
        "Skipped steps did not settle on a step, so the pipeline's `on_pass` wiring likely cycles.";
    RouteLoopUnchecked => "route.loop-unchecked", Event,
        "A step's loop limit could not be checked because its pipeline went missing mid-pass.";
    StepNoAgent => "step.no-agent", Condition,
        "A lane step reached the scheduler with no `agent:`.";
    StepAgentUndefined => "step.agent-undefined", Condition,
        "A step names an agent profile the config does not define.";
    StepNoRun => "step.no-run", Condition,
        "A command step names no `run:`.";
    LaneLimit => "lane.limit", Condition,
        "The agent answered with a usage limit or a rate limit.";
    LaneNoReport => "lane.no-report", Event,
        "A lane reported, or was torn down, after one or more reminders. Carries the count.";
    LaneStuck => "lane.stuck", Event,
        "Three answered reminders drew no report, so the lane was torn down.";
    LaneCrashed => "lane.crashed", Event,
        "The agent exited mid-step and was started again, or a headless turn ended with a non-zero exit code or none.";
    LaneContextCeiling => "lane.context-ceiling", Event,
        "The lane passed `session_blocked_ctx` and was stopped.";
    LaneChildCeiling => "lane.child-ceiling", Event,
        "The lane held a child process past `dispatch.lane_child_ceiling`.";
    LaneStopFailed => "lane.stop-failed", Event,
        "A lane, or the pane of an earlier step, could not be stopped or closed.";
    TabFailed => "tab.failed", Event,
        "A herdr tab could not be listed, closed or renamed.";
    LanePromptFailed => "lane.prompt-failed", Event,
        "A lane's next opening message could not be sent. It is tried again.";
    LaneFocusFailed => "lane.focus-failed", Event,
        "A finished lane's pane could not be focused.";
    LaunchFailed => "launch.failed", Event,
        "A step could not be started after its last attempt, or its pane never became ready.";
    LaunchRetry => "launch.retry", Event,
        "A launch failed and will be tried again. The last attempt keeps its own `launch.failed` line.";
    PromptStalled => "prompt.stalled", Event,
        "A prompt sat unsent until spoolway pressed Enter again.";
    SessionFresh => "session.fresh", Event,
        "A step could not resume or reuse its session and opened a fresh one. Carries why.";
    LaneTrustDialog => "lane.trust-dialog", Condition,
        "A lane is waiting on the agent's trust dialog.";
    RouteLoopSpent => "route.loop-spent", Event,
        "A fail was turned aside because its destination used its `loop:`, or its route leads back to a step past its `loop:`. The task went to `blocked`. Carries `step=` and `to=`.";
    RouteSentBack => "route.sent-back", Event,
        "An unattended run had no one on `blocked`, so the task went back to its step.";
    RouteCycling => "route.cycling", Condition,
        "Passes kept moving tasks without the queue settling.";
    TaskHeld => "task.held", Condition,
        "`gh` could not say whether a parent's work landed, so the task waits.";
    GitFetchFailed => "git.fetch-failed", Condition,
        "Fetching a base failed, so worktrees are cut from a stale base. Carries `base=`.";
    WorktreeRecut => "worktree.recut", Event,
        "A worktree was missing or half cut, and was cut again.";
    WorkspaceReopened => "workspace.reopened", Event,
        "herdr no longer had a task's workspace, so it was opened again.";
    GitBranchLeft => "git.branch-left", Event,
        "A task branch could not be deleted, so it stays. Carries `branch=`.";
    HookNotStarted => "hook.not-started", Event,
        "A lifecycle hook could not be started.";
    HookStopped => "hook.stopped", Event,
        "A lifecycle hook was stopped after running past its limit.";
    CommandLogUnkept => "command.log-unkept", Event,
        "A failed command step's log could not be copied beside the problem log.";
    CommandUnbanked => "command.unbanked", Event,
        "A background command's Status Log line or ledger row could not be written.";
    LanesWriteFailed => "lanes.write-failed", Event,
        "`lanes.json` could not be written.";
    LanesUnparsable => "lanes.unparsable", Event,
        "`lanes.json` did not parse, so the pass started from no lane records.";
    LockTaskHeld => "lock.task-held", Event,
        "A live process still held a task's lock after the wait, so a save, report or edit went ahead without it.";
    WorktreeRemoveFailed => "worktree.remove-failed", Event,
        "A worktree could not be removed.";
    WorkspaceSharedUnknown => "workspace.shared-unknown", Event,
        "Whether a workspace is shared could not be told, so it was left standing.";
    GitBranchUndeletable => "git.branch-undeletable", Event,
        "A task branch could not be deleted.";
    GitBranchKept => "git.branch-kept", Event,
        "A task branch was kept because it holds work no remote has, or something still needs it.";
    TeardownHeld => "teardown.held", Event,
        "Cleanup held a task on `blocked`, or on `paused` when an unattended run met the same hold a second time. The task was off its branch, or its uncommitted work could not be recorded.";
    TeardownRetry => "teardown.retry", Event,
        "A finished task's worktree could not be removed, so cleanup runs again next pass.";
    ArchiveIndexStale => "archive.index-stale", Event,
        "The archive index was not updated, so its next read rebuilds it.";
    LaneAliasesKept => "lane-aliases.kept", Event,
        "A task's herdr lane names could not be removed from `lane_aliases.json`.";
    TeardownStopFailed => "teardown.stop-failed", Event,
        "A task's worktree cut could not be stopped before its cleanup or unqueue.";
    ResumeFailed => "resume.failed", Event,
        "A task a stopping dispatcher parked could not be resumed at the next start.";
    UnqueueSkipped => "unqueue.skipped", Event,
        "The board did not unqueue a task because a newer draft is already pending.";
    ConfigReloadFailed => "config.reload-failed", Condition,
        "`config.toml` did not reload, so the run stays on the last good one.";
    ConfigRecordFailed => "config.record-failed", Condition,
        "The last good config could not be recorded in the project home.";
    ReloadRefused => "reload.refused", Event,
        "A reload request was refused and nothing changed.";
    ReloadAnswerFailed => "reload.answer-failed", Event,
        "The answer to a reload request could not be written.";
    FirstPassUnwritten => "first-pass.unwritten", Event,
        "The `first-pass` file could not be written, so the dispatch tab's popup stays up.";
    JobFailed => "job.failed", Event,
        "A cron job could not be read, locked, fired or recorded.";
    JobOpenStopped => "job.open-stopped", Event,
        "An `open` hook a stopped `queue add` left running was stopped.";
    LaneRefusedCommand => "lane.refused-command", Event,
        "A lane ran a command refused inside a lane, or misused `spoolway report`.";
    ConfigBroken => "config.broken", Condition,
        "A command found that `config.toml` or a pipeline did not parse. Carries `file=`.";
    ConfigRetiredKey => "config.retired-key", Condition,
        "The config holds a retired key, or an override that no longer applies. Carries `key=`.";
    TaskRefused => "task.refused", Event,
        "`task contract` or `queue add --from` refused a task file. Carries `file=`.";
    DoctorFinding => "doctor.finding", Condition,
        "The warnings gate showed a finding before a start. Carries `check=`.";
    HookFailed => "hook.failed", Event,
        "An issue hook failed during `queue add`.";
    PublishFailed => "publish.failed", Condition,
        "A publish failed. A good publish clears it.";
    UpdateFailed => "update.failed", Event,
        "`spoolway update` failed. Carries npm's or brew's own message.";
    BoardError => "board.error", Event,
        "The board dropped a key press's error, or a tab closed the screen.";
    BoardRefused => "board.refused", Event,
        "A board panel refused a resume, unqueue, restart or skip. Carries `panel=`.";
}

/// One line of the problem log, before it is written: a kind from the fixed
/// list, the fields that say which task, step or process it concerns, and
/// the sentence a person reads.
///
/// The same value is printed on the dispatcher's stdout through [`Display`],
/// which leads with the task id the way those lines always have. A field
/// carries what it names, so [`Problem::task`] and [`Problem::step`] take a
/// leading mention of it off the sentence, and the stdout line keeps the
/// sentence whole.
///
/// [`Display`]: std::fmt::Display
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    kind: Kind,
    fields: Vec<(String, String)>,
    sentence: String,
    /// The whole line the dispatcher's stdout prints, when it is not
    /// `<task>: <sentence>`: the sentence as it was before a field took a
    /// mention out of it, or a wording shared with `spoolway doctor`.
    shown: Option<String>,
}

impl Problem {
    pub fn new(kind: Kind, sentence: impl Into<String>) -> Self {
        Problem {
            kind,
            fields: Vec::new(),
            sentence: sentence.into(),
            shown: None,
        }
    }

    /// Adds `task=<id>`, and takes a leading mention of the task off the
    /// sentence: `<id>: `, ``task `<id>` `` or ``` `<id>` ```. The line then
    /// says the task once, in its field. A bare `<id> ` is not taken off: a
    /// task named like the sentence's first word would lose that word.
    pub fn task(self, id: impl std::fmt::Display) -> Self {
        let id = id.to_string();
        let prefixes = [
            format!("{id}: "),
            format!("task `{id}` "),
            format!("`{id}` "),
        ];
        self.without_prefix(&prefixes).field("task", id)
    }

    /// Adds `step=<id>`, and takes a leading mention of the step off the
    /// sentence: `` `<id>` `` or ``step `<id>` ``.
    pub fn step(self, id: impl std::fmt::Display) -> Self {
        let id = id.to_string();
        let prefixes = [format!("`{id}` "), format!("step `{id}` ")];
        self.without_prefix(&prefixes).field("step", id)
    }

    /// The whole line the dispatcher's stdout prints for this problem, for
    /// a sentence that names the task or step in the middle, where no prefix
    /// can come off. The log keeps the sentence given to [`Problem::new`].
    pub fn shown(mut self, text: impl Into<String>) -> Self {
        self.shown = Some(text.into());
        self
    }

    fn without_prefix(mut self, prefixes: &[String]) -> Self {
        let rest = prefixes
            .iter()
            .find_map(|prefix| self.sentence.strip_prefix(prefix.as_str()))
            .map(str::to_string);
        if let Some(rest) = rest {
            // What stdout printed before the strip, task lead included: a
            // sentence that never named the task is printed as
            // `<task>: <sentence>`, and keeping the bare sentence would drop
            // the task from the line.
            let whole = self.to_string();
            self.sentence = rest;
            self.shown.get_or_insert(whole);
        }
        self
    }

    pub fn pid(self, pid: u32) -> Self {
        self.field("pid", pid)
    }

    /// Adds `key=value`. A value is one word: whitespace in it would break
    /// counting by field, so any is written as `_`. A value that is a phrase
    /// belongs in the sentence.
    pub fn field(mut self, key: &'static str, value: impl std::fmt::Display) -> Self {
        let value: String = value
            .to_string()
            .chars()
            .map(|c| if c.is_whitespace() { '_' } else { c })
            .collect();
        self.fields.push((key.to_string(), value));
        self
    }

    /// A condition's closing line: the kind and fields it opened with, plus
    /// how long it lasted and how many passes saw it, and the sentence
    /// `cleared`. A count by kind skips these lines by their `lasted=` field.
    pub fn cleared(kind: Kind, fields: &[(String, String)], lasted: &str, passes: u64) -> Self {
        let mut problem = Problem::new(kind, "cleared");
        problem.fields = fields.to_vec();
        problem.field("lasted", lasted).field("passes", passes)
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The `key=value` fields, in the order they were added.
    pub fn fields(&self) -> &[(String, String)] {
        &self.fields
    }

    /// The sentence as given, before the line's folding and cut.
    #[cfg(test)]
    pub fn sentence(&self) -> &str {
        &self.sentence
    }

    /// Whether the sentence holds `needle`.
    #[cfg(test)]
    pub fn contains(&self, needle: &str) -> bool {
        self.sentence.contains(needle)
    }

    /// The text after the time: `<kind>  v=<version> <fields>  <sentence>`,
    /// with two spaces between the parts. A newline in the sentence becomes
    /// ` / `, so an entry is always one line and `trim` and the publish
    /// split find a timestamp at the start of every line. A sentence longer
    /// than [`SENTENCE_MAX`] keeps its start and ends with `…`.
    pub fn line(&self) -> String {
        let mut head = format!("v={}", crate::release::current());
        for (key, value) in &self.fields {
            head.push_str(&format!(" {key}={value}"));
        }
        format!("{}  {head}  {}", self.kind.as_str(), fold(&self.sentence))
    }

    fn task_id(&self) -> Option<&str> {
        self.fields
            .iter()
            .find(|(key, _)| key == "task")
            .map(|(_, value)| value.as_str())
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.shown, self.task_id()) {
            (Some(shown), _) => f.write_str(shown),
            (None, Some(task)) => write!(f, "{task}: {}", self.sentence),
            (None, None) => f.write_str(&self.sentence),
        }
    }
}

/// An error raised for one lane, so a pass that fails on it can log which
/// task and step it was. Its text is the whole message, lane name included,
/// the way it always read on screen.
#[derive(Debug)]
pub struct LaneError {
    task: String,
    step: String,
    message: String,
}

impl LaneError {
    /// The error for `lane`, named `<task> · <step>`, saying `message`. A
    /// name that is not in that shape gives a plain error, since there is
    /// no task or step to carry.
    pub fn error(lane: &str, message: String) -> anyhow::Error {
        match lane.split_once(crate::mux::LANE_NAME_SEPARATOR) {
            Some((task, step)) => anyhow::Error::new(LaneError {
                task: task.to_string(),
                step: step.to_string(),
                message,
            }),
            None => anyhow::anyhow!(message),
        }
    }
}

impl std::fmt::Display for LaneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LaneError {}

/// What `err` says, without the lane's name when it came from one lane: the
/// task and step of such an error are fields of its entry, so the sentence
/// does not repeat them.
pub fn said_without_lane(err: &anyhow::Error) -> String {
    let said = format!("{err:#}");
    match err.downcast_ref::<LaneError>() {
        Some(lane) => {
            let name = format!(
                " {}{}{}",
                lane.task,
                crate::mux::LANE_NAME_SEPARATOR,
                lane.step
            );
            said.replacen(&name, "", 1)
        }
        None => said,
    }
}

/// The entry for a pass that returned `err`. An error that came from one
/// lane carries its task and step as fields, and the sentence drops the
/// lane's name, which they now say.
pub fn pass_failed(err: &anyhow::Error) -> Problem {
    let problem = Problem::new(Kind::PassFailed, said_without_lane(err));
    match err.downcast_ref::<LaneError>() {
        Some(lane) => problem.task(&lane.task).step(&lane.step),
        None => problem,
    }
}

/// `text` on one line, cut to [`SENTENCE_MAX`] characters.
fn fold(text: &str) -> String {
    let parts: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let one = parts.join(" / ");
    if one.chars().count() <= SENTENCE_MAX {
        return one;
    }
    let mut cut: String = one.chars().take(SENTENCE_MAX - 1).collect();
    cut.push('…');
    cut
}

/// Where one project's problems accumulate: `<repo.home's own
/// parent>/logs/<home's own directory name>.log` — `~/.spoolway/logs/…` for
/// a real project, since `repo.home` there is `~/.spoolway/<label>-<id>`.
///
/// Flat, and one file per project — unlike [`crate::mux::project_home`],
/// which nests a project's queue and archive under its own directory, this
/// sits beside every other project's log rather than inside any one of
/// them, since a problem worth keeping after a project's own home is wiped
/// by hand is exactly the kind this file is for.
///
/// Resolved against `repo.home`'s own parent, not `mux::home()` — a fixture
/// whose `home` sits entirely under a scratch directory has no `~/.spoolway`
/// to leak into, and the parent of whatever `home` it was given is always
/// the directory that one actually sits beside. See issue #188.
///
/// Named off `repo.home`'s own basename (`<label>-<id>`), not
/// `repo.root`'s — the label is frozen at a checkout's first stamp and the
/// id never changes under an ordinary rename, so a renamed checkout keeps
/// writing to the one log file it always has, rather than starting a
/// second one under its new basename. See the `binding-record` task.
///
/// A home-mode clone's home is `<workspace>/dispatchers/<dispatcher>/`, and
/// its parent holds one folder per clone and nothing else. Its log goes in
/// `<workspace>/logs/<dispatcher>.log` instead, beside `config/`, `plans/`
/// and `dispatchers/`, so no clone's dispatcher folder is ever `logs`.
pub fn path(repo: &Repo) -> PathBuf {
    let (logs, name) = logs_and_name(repo);
    logs.join(format!("{name}.log"))
}

/// The `logs/` folder beside the project's home, and the home's own name.
fn logs_and_name(repo: &Repo) -> (PathBuf, String) {
    let name = repo
        .home
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| crate::mux::project_label(&repo.root));
    // `repo.home` has no parent only for `/` or an empty path — never a real
    // `home`, which is always at least one component under something. Kept
    // rather than `.unwrap()`'d so a `repo.home` built by hand for a test
    // that skips that convention cannot panic this; the real `~/.spoolway`
    // is the nearest thing to a sane answer left.
    let state_root = repo
        .workspace_dir()
        .or_else(|| repo.home.parent().map(Path::to_path_buf))
        .unwrap_or_else(crate::mux::state_root);
    (state_root.join("logs"), name)
}

/// Where a failed command step's log is kept: `logs/<home's name>/`, beside
/// the problem log [`path`] names and named the same way.
///
/// Outside the home on purpose. Archiving a task deletes its `commands/`
/// files, and a later run of the same step truncates the log, so the path a
/// status line named there stops opening. A copy here outlives both, until
/// the retention sweep in `src/retain.rs` ages it out.
pub fn kept_dir(repo: &Repo) -> PathBuf {
    let (logs, name) = logs_and_name(repo);
    logs.join(name)
}

/// Copies a command step's `log` into [`kept_dir`] as `<task> · <step> ·
/// <local time as YYYY-MM-DDTHH-MM>.log` and returns the copy's path.
///
/// A name already taken gets ` · 2`, ` · 3` and so on before `.log`: two
/// failures of one step in the same minute would otherwise overwrite each
/// other. The copy is created with `create_new`, so the check and the claim
/// are one step and a second process cannot take the name in between.
///
/// An error, not a swallowed failure, because the caller must then keep the
/// status line pointing at the `commands/` path rather than at a copy that
/// is not there.
pub fn keep_command_log(repo: &Repo, task: &str, step: &str, log: &Path) -> Result<PathBuf> {
    let stamp = jiff::ZonedDateTime::now()
        .strftime("%Y-%m-%dT%H-%M")
        .to_string();
    keep_command_log_at(repo, task, step, log, &stamp)
}

/// [`keep_command_log`] with the minute stamp given, so a test can fail one
/// step twice inside one minute without racing the clock.
fn keep_command_log_at(
    repo: &Repo,
    task: &str,
    step: &str,
    log: &Path,
    stamp: &str,
) -> Result<PathBuf> {
    let dir = kept_dir(repo);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut source =
        std::fs::File::open(log).with_context(|| format!("opening {}", log.display()))?;
    let sep = crate::mux::LANE_NAME_SEPARATOR;
    for attempt in 1u32.. {
        let suffix = match attempt {
            1 => String::new(),
            n => format!("{sep}{n}"),
        };
        let target = dir.join(format!("{task}{sep}{step}{sep}{stamp}{suffix}.log"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(mut copy) => {
                // A copy that stops part-way (a full disk) is removed: left
                // in the folder it would pass for a whole log until the
                // sweep, while the status line names `commands/`.
                if let Err(err) = std::io::copy(&mut source, &mut copy) {
                    drop(copy);
                    let _ = std::fs::remove_file(&target);
                    return Err(err).with_context(|| {
                        format!("copying {} to {}", log.display(), target.display())
                    });
                }
                return Ok(target);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(err).with_context(|| format!("creating {}", target.display()));
            }
        }
    }
    unreachable!("the attempt counter does not end")
}

/// Trims a project's log to the last `housekeeping.retention_days` days, and
/// leaves it whole when that is `0`. Called by the retention sweep in
/// `src/retain.rs` at the start of every command, and once a day by a
/// running dispatcher through [`DailyTrim`] — never on a write, so a pass
/// that hits a dozen problems is a dozen appends, not a dozen rewrites of
/// everything already there.
///
/// A write that fails is swallowed: a run that could not tidy its own
/// postmortem is not a run that should stop for it.
pub fn open(repo: &Repo) {
    let _ = trim(&path(repo), repo.config.housekeeping.retention_days);
}

/// Where each project's stale locks are reported: its home, the folder it
/// sits in and the state root, each paired with that project's log.
static LOCK_LOGS: std::sync::Mutex<Vec<(PathBuf, PathBuf)>> = std::sync::Mutex::new(Vec::new());

thread_local! {
    /// Set while a lock line is being written. Writing it takes the log's own
    /// lock, and a stale one found there would report itself through the same
    /// write, for ever.
    static NOTING_LOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Remembers which log a lock under this project's home belongs to.
///
/// A lock takes a path and nothing else, so when it clears a stale file it
/// can only say where. The home holds the dispatcher, task, ledger and
/// archive locks. The publish lock sits in the state root, which is the
/// folder the homes sit in for a repo-mode project, but not for a workspace
/// one, whose home is `<workspace>/dispatchers/<name>/`, three levels below
/// it. The state root belongs to every project, so the longest match in
/// [`note_stale_lock`] still sends a lock inside a home to its own project.
///
/// Called where a command sets its `Repo` up, ahead of anything that can
/// take a lock, and not from [`open`]: the retention sweep that calls `open`
/// is skipped by `sync` and `dispatch reload`, and bare `spoolway` runs it on
/// a thread, so a lock cleared before that thread got there would be silent.
pub fn register_locks(repo: &Repo) {
    let log = path(repo);
    let mut places = vec![(repo.home.clone(), log.clone())];
    if let Some(parent) = repo.home.parent() {
        places.push((parent.to_path_buf(), log.clone()));
    }
    places.push((crate::mux::state_root(), log));
    let Ok(mut known) = LOCK_LOGS.lock() else {
        return;
    };
    for place in places {
        if !known.contains(&place) {
            known.push(place);
        }
    }
}

/// Writes the line for a stale lock file `lock` that was just removed, into
/// the log of the project it sits under, and nothing for a lock that sits
/// under no project this process has opened.
///
/// A lock named [`crate::lock::LOCK_FILE`] is the dispatcher's, and taking it
/// over means the last dispatcher crashed, so the line carries its pid as
/// `dead=` when the file named one. Any other `.lock` file is one of the
/// short-lived locks, which a crashed holder left behind in the same way.
/// Other files, such as the screen's `spoolway.pid`, say nothing.
pub fn note_stale_lock(lock: &Path, dead: Option<u32>) {
    let Some(name) = lock.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return;
    };
    let problem = if name == crate::lock::LOCK_FILE {
        let problem = Problem::new(
            Kind::LockTakenOver,
            "the last dispatcher did not stop cleanly, so its lock was taken over",
        );
        match dead {
            Some(pid) => problem.field("dead", pid),
            None => problem,
        }
    } else if name.ends_with(".lock") {
        Problem::new(
            Kind::LockCleared,
            "a process that held it died, so the lock was cleared",
        )
        .field("lock", name)
    } else {
        return;
    };
    if NOTING_LOCK.with(|noting| noting.replace(true)) {
        return;
    }
    let log = LOCK_LOGS.lock().ok().and_then(|known| {
        known
            .iter()
            .filter(|(dir, _)| lock.starts_with(dir))
            .max_by_key(|(dir, _)| dir.components().count())
            .map(|(_, log)| log.clone())
    });
    if let Some(log) = log {
        append_at(&log, &problem);
    }
    NOTING_LOCK.with(|noting| noting.set(false));
}

/// The trim a running dispatcher owes once a day.
///
/// The start sweep trims the log once per process, and a dispatcher can run
/// for weeks, so without this its log would keep every line it wrote until it
/// stopped. The dispatcher's loop asks [`DailyTrim::tick`] beside its publish
/// timer after each pass, never from inside a lane's step, so a large log
/// slows one gap between passes and no lane.
pub struct DailyTrim {
    /// When the log was last trimmed, or the run started.
    last: std::time::Instant,
}

impl DailyTrim {
    /// How long a dispatcher goes between two trims. A day matches the unit
    /// the window is set in, so no line outlives it by more than a day.
    pub const EVERY: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

    /// A timer whose first trim is due a day after `now`: the start sweep
    /// has just trimmed the log for this process.
    pub fn new(now: std::time::Instant) -> Self {
        DailyTrim { last: now }
    }

    /// Trims `repo`'s log when a day has passed since the last trim, and
    /// says whether it did. `repo` is the run's live one, so a window
    /// reloaded mid-run is the one used.
    pub fn tick(&mut self, repo: &Repo, now: std::time::Instant) -> bool {
        if now.saturating_duration_since(self.last) < Self::EVERY {
            return false;
        }
        self.last = now;
        open(repo);
        true
    }
}

/// Appends one problem, timestamped now. Swallowed the same way [`open`] is
/// — see the call sites in `src/commands/dispatch.rs`, none of which ever
/// let this stop a pass. A pass's own trouble is written here whether or not
/// a board is drawn; `drain_keys`' failed keypress only where one is, since
/// there are no keys to read without a board to read them for.
pub fn append(repo: &Repo, problem: &Problem) {
    let _ = write_line(&path(repo), problem);
}

/// [`append`], for a caller that holds the log's path but not the `Repo` —
/// the dispatch tab's child, which outlives the call that started it.
pub fn append_at(path: &Path, problem: &Problem) {
    let _ = write_line(path, problem);
}

fn write_line(path: &Path, problem: &Problem) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    // Waits out a trim that is replacing the file, so this line lands in the
    // file the trim leaves. Appended without it once the wait is up: a lost
    // problem costs more than the rare line a trim could drop.
    let _lock = crate::lock::LedgerLock::acquire(&lock_path(path));
    let now = crate::clock::rfc3339_local(&jiff::ZonedDateTime::now());
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    // One `write_all` of an assembled buffer, not `writeln!` — see the same
    // fix and its reasoning in `usage::append`. Several calls in `dispatch.rs`
    // land in this file, so it is appended to from more than one place in a
    // single pass, let alone across runs.
    let line = format!("{now}  {}\n", problem.line());
    file.write_all(line.as_bytes())
        .with_context(|| format!("appending to {}", path.display()))?;
    Ok(())
}

/// The lock an append and a trim of the log at `path` share:
/// `<path>.lock`, beside it.
fn lock_path(path: &Path) -> PathBuf {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    PathBuf::from(lock)
}

/// How many times [`trim`] starts again when the log changed under it.
/// A log that changes this often in a row is trimmed at the next call
/// instead.
const TRIM_TRIES: usize = 3;

/// Drops every entry whose own timestamp is more than `days` old, leaving
/// everything else byte for byte.
///
/// An entry is a line that starts with a timestamp and every line under it
/// that does not, such as the second line of a message an older version
/// wrote across two lines. Such a line has no time of its own, so it goes
/// with the entry above it; judged alone it would never age out. Lines above
/// the first timestamp belong to no entry and are kept rather than guessed
/// away: a parser a future version gets wrong must never be what deletes
/// someone's history.
///
/// `0` days is a no-op: it means keep everything, the same as for every other
/// retention key, and must never read as a window of nothing that wipes the
/// log. A no-op, not an error, when there is nothing to trim yet.
///
/// Another process may append while this runs, and a plain rewrite would
/// lose that line. Every append through [`write_line`] takes the lock at
/// [`lock_path`] that the trim holds from its first read to its rename, so it
/// waits and lands in the new file. An append that went ahead without the
/// lock, because a holder kept it past its wait or an older release wrote
/// it, can still land in the old file; the log is read again just before the
/// rename and the trim starts over when it changed, which catches every such
/// line but one that lands between that read and the rename. The temp file
/// comes from [`crate::task::temp_path`], so [`crate::task::sweep_stale_tmp`],
/// which runs first, removes one a killed trim left.
fn trim(path: &Path, days: u64) -> Result<()> {
    trim_with(path, days, |_| {})
}

/// [`trim`], calling `between` after each temp file is written and before the
/// log is read again, so a test can append where another process would.
fn trim_with(path: &Path, days: u64, mut between: impl FnMut(&Path)) -> Result<()> {
    if days == 0 {
        return Ok(());
    }
    // Saturating: `days` has no upper bound, and an overflow must fall toward
    // keeping lines, not toward a cutoff in the future that drops them all.
    let window = i64::try_from(days)
        .unwrap_or(i64::MAX)
        .saturating_mul(24 * 3600);
    let cutoff = jiff::Timestamp::now().as_second().saturating_sub(window);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // No log is nothing to trim, and taking the lock would make the `logs/`
    // folder on every command of a project that never had a problem.
    if !path.exists() {
        return Ok(());
    }
    // Held from the first read to the rename, so an append that takes it
    // waits for the new file instead of landing in the one being replaced.
    // A holder past the wait is left to finish, and the trim comes at the
    // next call.
    let Ok(_lock) = crate::lock::LedgerLock::acquire(&lock_path(path)) else {
        return Ok(());
    };
    crate::task::sweep_stale_tmp(parent);
    for _ in 0..TRIM_TRIES {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        };
        let Some(out) = trimmed(&raw, cutoff) else {
            return Ok(());
        };
        let tmp = crate::task::temp_path(path, parent);
        std::fs::write(&tmp, out).with_context(|| format!("trimming {}", path.display()))?;
        between(path);
        let now = std::fs::read_to_string(path).unwrap_or_default();
        if now != raw {
            let _ = std::fs::remove_file(&tmp);
            continue;
        }
        return std::fs::rename(&tmp, path).with_context(|| format!("trimming {}", path.display()));
    }
    Ok(())
}

/// What `raw` holds once every entry timed before `cutoff`, in seconds, is
/// dropped, or `None` when nothing is. See [`trim`] for what an entry is.
fn trimmed(raw: &str, cutoff: i64) -> Option<String> {
    let mut kept = Vec::new();
    let mut dropping = false;
    let mut dropped = false;
    for line in raw.lines() {
        if let Some(at) = line_time(line) {
            dropping = at < cutoff;
        }
        if dropping {
            dropped = true;
        } else {
            kept.push(line);
        }
    }
    if !dropped {
        return None;
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    Some(out)
}

/// The time a line starts with, in seconds, or `None` for a line that does
/// not start with one.
fn line_time(line: &str) -> Option<i64> {
    let (ts, _) = line.split_once("  ")?;
    crate::clock::parse_rfc3339(ts).map(|parsed| parsed.as_second())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::repo::Repo;

    /// Two failures of one step inside the same minute leave two files, the
    /// second named with ` · 2`, the third with ` · 3`, and the first is not
    /// overwritten.
    #[test]
    fn a_taken_name_gets_a_number_instead_of_overwriting() {
        let (repo, base) = kept_fixture("problem-log-kept-twice");
        let log = base.join("run.log");
        std::fs::write(&log, "first").unwrap();
        let one = keep_command_log_at(&repo, "t", "test", &log, "2026-10-27T19-30").unwrap();
        std::fs::write(&log, "second").unwrap();
        let two = keep_command_log_at(&repo, "t", "test", &log, "2026-10-27T19-30").unwrap();
        let three = keep_command_log_at(&repo, "t", "test", &log, "2026-10-27T19-30").unwrap();
        let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name(&one), "t · test · 2026-10-27T19-30.log");
        assert_eq!(name(&two), "t · test · 2026-10-27T19-30 · 2.log");
        assert_eq!(name(&three), "t · test · 2026-10-27T19-30 · 3.log");
        assert_eq!(std::fs::read_to_string(&one).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(&two).unwrap(), "second");
        assert_eq!(one.parent().unwrap(), base.join("logs").join("proj-abc"));
        std::fs::remove_dir_all(&base).ok();
    }

    /// A copy that fails part-way leaves no file behind. Here the source is a
    /// directory: it opens, then the first read fails after the target exists.
    #[test]
    fn a_copy_that_stops_part_way_leaves_nothing_in_the_folder() {
        let (repo, base) = kept_fixture("problem-log-kept-partial");
        let log = base.join("a-directory");
        std::fs::create_dir_all(&log).unwrap();
        assert!(keep_command_log_at(&repo, "t", "test", &log, "2026-10-27T19-30").is_err());
        assert_eq!(std::fs::read_dir(kept_dir(&repo)).unwrap().count(), 0);
        std::fs::remove_dir_all(&base).ok();
    }

    fn kept_fixture(name: &str) -> (Repo, PathBuf) {
        let base = crate::scratch::root(name).to_path_buf();
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            root: base.clone(),
            checkout: base.clone(),
            config: Config::default(),
            home: base.join("proj-abc"),
        };
        (repo, base)
    }

    /// A renamed checkout keeps writing to the one log file it always had —
    /// `repo.home`'s own basename is frozen at the checkout's first stamp
    /// and does not change with an ordinary rename, unlike `repo.root`'s.
    /// See the `binding-record` task's problem-log criterion.
    #[test]
    fn a_renamed_checkout_keeps_the_same_log_file() {
        let home = crate::scratch::root("problem-log-home-k7f2q9");
        let before = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            root: crate::scratch::root("problem-log-before").to_path_buf(),
            checkout: crate::scratch::root("problem-log-before").to_path_buf(),
            config: Config::default(),
            home: home.to_path_buf(),
        };
        let after = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            root: crate::scratch::root("problem-log-after-renamed").to_path_buf(),
            checkout: crate::scratch::root("problem-log-after-renamed").to_path_buf(),
            config: Config::default(),
            home: home.to_path_buf(),
        };

        assert_eq!(
            path(&before),
            path(&after),
            "the log path must follow the home, not the checkout's own basename"
        );
    }

    /// A file spanning both sides of a thirty-day window: two lines older
    /// than it, one right at the edge, one well inside it, and one whose
    /// timestamp cannot be parsed at all. Only the two old ones go.
    #[test]
    fn trim_drops_only_what_is_older_than_the_window() {
        let dir = crate::scratch::root("problem-log");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("proj.log");

        let now = jiff::ZonedDateTime::now();
        let old = crate::clock::rfc3339_local(&(&now - jiff::SignedDuration::from_hours(24 * 45)));
        let edge = crate::clock::rfc3339_local(&(&now - jiff::SignedDuration::from_hours(24 * 31)));
        let fresh = crate::clock::rfc3339_local(&(&now - jiff::SignedDuration::from_hours(24)));
        let unparsable = "not-a-timestamp";

        let seed = format!(
            "{old}  ancient problem\n{edge}  just past the edge\n{fresh}  still recent\n{unparsable}  kept, unreadable\n"
        );
        std::fs::write(&path, &seed).unwrap();

        trim(&path, 30).unwrap();

        let after = std::fs::read_to_string(&path).unwrap();
        assert!(!after.contains("ancient problem"), "{after}");
        assert!(!after.contains("just past the edge"), "{after}");
        assert!(after.contains("still recent"), "{after}");
        assert!(after.contains("kept, unreadable"), "{after}");
    }

    /// A line with no timestamp of its own goes with the entry above it: the
    /// old entry's second line is dropped with it, the fresh entry's is
    /// kept, and a line above the first timestamp, which no entry owns, is
    /// kept.
    #[test]
    fn trim_drops_a_whole_entry_with_its_untimed_lines() {
        let dir = crate::scratch::root("problem-log-entries");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("proj.log");
        let now = jiff::ZonedDateTime::now();
        let old = crate::clock::rfc3339_local(&(&now - jiff::SignedDuration::from_hours(24 * 45)));
        let fresh = crate::clock::rfc3339_local(&(&now - jiff::SignedDuration::from_hours(24)));
        std::fs::write(
            &path,
            format!(
                "orphan above every entry\n{old}  old entry\nhint: old second line\n\
                 {fresh}  fresh entry\nhint: fresh second line\n"
            ),
        )
        .unwrap();

        trim(&path, 30).unwrap();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("orphan above every entry\n{fresh}  fresh entry\nhint: fresh second line\n")
        );
    }

    /// An append made while a trim holds the log waits for the rename and
    /// lands in the trimmed file, so the trim has no need to start again.
    #[test]
    fn an_append_waits_for_a_trim_and_lands_in_the_new_file() {
        let dir = crate::scratch::root("problem-log-locked");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("proj.log");
        let old = crate::clock::rfc3339_local(
            &(&jiff::ZonedDateTime::now() - jiff::SignedDuration::from_hours(24 * 45)),
        );
        std::fs::write(&path, format!("{old}  old\n")).unwrap();

        let mut calls = 0;
        let mut writer = None;
        trim_with(&path, 30, |log| {
            calls += 1;
            let at = log.to_path_buf();
            writer = Some(std::thread::spawn(move || {
                append_at(&at, &Problem::new(Kind::PassFailed, "landed mid-trim"));
            }));
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert_eq!(
                std::fs::read_to_string(log).unwrap(),
                format!("{old}  old\n"),
                "the append did not wait for the trim"
            );
        })
        .unwrap();
        writer.unwrap().join().unwrap();

        assert_eq!(calls, 1, "the trim started again");
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(!after.contains("  old"), "{after}");
        assert!(after.contains("landed mid-trim"), "{after}");
        assert!(!lock_path(&path).exists(), "the lock was left behind");
    }

    /// A line an append writes without the lock, between the temp file's
    /// write and the re-read, is not lost: the trim sees the log changed and
    /// starts again from it.
    #[test]
    fn trim_starts_again_when_a_line_lands_under_it() {
        let dir = crate::scratch::root("problem-log-race");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("proj.log");
        let now = jiff::ZonedDateTime::now();
        let old = crate::clock::rfc3339_local(&(&now - jiff::SignedDuration::from_hours(24 * 45)));
        let fresh = crate::clock::rfc3339_local(&now);
        std::fs::write(&path, format!("{old}  old\n")).unwrap();

        let mut calls = 0;
        trim_with(&path, 30, |log| {
            calls += 1;
            if calls == 1 {
                let mut file = std::fs::OpenOptions::new().append(true).open(log).unwrap();
                file.write_all(format!("{fresh}  landed mid-trim\n").as_bytes())
                    .unwrap();
            }
        })
        .unwrap();

        assert_eq!(calls, 2, "the trim did not start again");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{fresh}  landed mid-trim\n")
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    /// A running dispatcher's timer trims nothing before a day has passed
    /// since the start, then trims once, and waits another day.
    #[test]
    fn the_daily_trim_runs_once_a_day() {
        let (mut repo, base) = kept_fixture("problem-log-daily");
        repo.config.housekeeping.retention_days = 30;
        let old = crate::clock::rfc3339_local(
            &(&jiff::ZonedDateTime::now() - jiff::SignedDuration::from_hours(24 * 45)),
        );
        let log = path(&repo);
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        let start = std::time::Instant::now();
        let mut timer = DailyTrim::new(start);

        std::fs::write(&log, format!("{old}  old\n")).unwrap();
        let hour = std::time::Duration::from_secs(3600);
        assert!(!timer.tick(&repo, start + 23 * hour));
        assert!(std::fs::read_to_string(&log).unwrap().contains("old"));

        assert!(timer.tick(&repo, start + DailyTrim::EVERY));
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "");

        assert!(!timer.tick(&repo, start + DailyTrim::EVERY + 23 * hour));
        assert!(timer.tick(&repo, start + 2 * DailyTrim::EVERY));
        std::fs::remove_dir_all(&base).ok();
    }

    /// `0` keeps every line, however old, and a longer window keeps what a
    /// shorter one drops.
    #[test]
    fn trim_follows_the_given_days_and_zero_keeps_everything() {
        let dir = crate::scratch::root("problem-log-days");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("proj.log");
        let now = jiff::ZonedDateTime::now();
        let old = crate::clock::rfc3339_local(&(&now - jiff::SignedDuration::from_hours(24 * 45)));
        let seed = format!("{old}  forty-five days old\n");

        std::fs::write(&path, &seed).unwrap();
        trim(&path, 0).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), seed);

        trim(&path, 90).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), seed);

        trim(&path, 7).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }

    /// `open` reads the window from the repo's own config.
    #[test]
    fn open_trims_by_the_repos_retention_days() {
        let (mut repo, base) = kept_fixture("problem-log-open-days");
        let old = crate::clock::rfc3339_local(
            &(&jiff::ZonedDateTime::now() - jiff::SignedDuration::from_hours(24 * 45)),
        );
        let log = path(&repo);
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, format!("{old}  old\n")).unwrap();

        repo.config.housekeeping.retention_days = 0;
        open(&repo);
        assert!(std::fs::read_to_string(&log).unwrap().contains("old"));

        repo.config.housekeeping.retention_days = 30;
        open(&repo);
        assert!(!std::fs::read_to_string(&log).unwrap().contains("old"));
        std::fs::remove_dir_all(&base).ok();
    }

    /// A config that never mentions `retention_days` — an older release's
    /// `config.toml` — still trims at thirty days, not at nothing.
    #[test]
    fn open_trims_at_thirty_days_when_the_config_sets_no_window() {
        let (mut repo, base) = kept_fixture("problem-log-open-default");
        repo.config = toml::from_str::<Config>("").unwrap();
        let now = jiff::ZonedDateTime::now();
        let old = crate::clock::rfc3339_local(&(&now - jiff::SignedDuration::from_hours(24 * 45)));
        let recent =
            crate::clock::rfc3339_local(&(&now - jiff::SignedDuration::from_hours(24 * 10)));
        let log = path(&repo);
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, format!("{old}  forty-five\n{recent}  ten\n")).unwrap();

        open(&repo);

        let after = std::fs::read_to_string(&log).unwrap();
        assert!(!after.contains("forty-five"), "{after}");
        assert!(after.contains("ten"), "{after}");
        std::fs::remove_dir_all(&base).ok();
    }

    /// A trim with no log yet makes nothing: no `logs/` folder and no lock
    /// file, since every command's sweep runs it.
    #[test]
    fn a_trim_with_no_log_makes_no_folder() {
        let dir = crate::scratch::root("problem-log-no-folder");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("logs").join("proj.log");
        trim(&path, 30).unwrap();
        assert!(!dir.join("logs").exists());
    }

    /// No file yet is not an error — a fresh project's first problem should
    /// not have to survive a spurious failure on the way in.
    #[test]
    fn trim_is_a_no_op_when_there_is_nothing_to_trim() {
        let dir = crate::scratch::root("problem-log-missing");
        let path = dir.join("proj.log");
        assert!(trim(&path, 30).is_ok());
    }

    /// Issue #188: `path` names the right basename but joins it onto
    /// `mux::home()` — the real `~/.spoolway` — instead of onto `repo.home`'s
    /// own parent. A fixture whose `home` sits entirely under a scratch
    /// directory should never have its problem log land anywhere outside
    /// that scratch directory.
    #[test]
    fn a_fixtures_problem_log_stays_under_the_fixtures_own_scratch_home() {
        let fixture_root = crate::scratch::root("problem-log-leak-home");
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            root: fixture_root.to_path_buf(),
            checkout: fixture_root.to_path_buf(),
            config: Config::default(),
            home: fixture_root.join("leak-id"),
        };

        let log_path = path(&repo);
        assert!(
            log_path.starts_with(&fixture_root),
            "the problem log escaped its fixture's scratch home: {} is not under {}",
            log_path.display(),
            fixture_root.display()
        );
    }

    /// A stale dispatcher lock taken over names the dead pid, a stale task
    /// lock cleared names its file, and a lock under no project this process
    /// has opened writes nothing. Fails while the locks clear silently.
    #[test]
    fn a_stale_lock_is_written_to_the_log_of_the_project_it_sits_under() {
        let (repo, base) = kept_fixture("problem-log-stale-locks");
        register_locks(&repo);
        std::fs::create_dir_all(repo.home.join("task-locks")).unwrap();

        // Pid 0 is never a live process, the same stand-in the lock tests use
        // for the file a crashed dispatcher leaves behind.
        std::fs::write(repo.lock_file(), "0\n").unwrap();
        let _dispatcher = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        std::fs::write(repo.task_lock_file("demo"), "0\n").unwrap();
        let _task = crate::lock::TaskLock::acquire(&repo.task_lock_file("demo")).unwrap();
        std::fs::write(repo.ledger_lock_file(), "0\n").unwrap();
        let _ledger = crate::lock::LedgerLock::acquire(&repo.ledger_lock_file()).unwrap();

        let elsewhere = crate::scratch::root("problem-log-stale-locks-elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("other.lock"), "0\n").unwrap();
        let _other = crate::lock::TaskLock::acquire(&elsewhere.join("other.lock")).unwrap();

        let log = std::fs::read_to_string(path(&repo)).unwrap();
        assert!(log.contains("  lock.taken-over  v="), "{log}");
        assert!(log.contains(" dead=0  "), "{log}");
        assert!(log.contains(" lock=demo.lock  "), "{log}");
        assert!(log.contains(" lock=usage.jsonl.lock  "), "{log}");
        assert!(!log.contains("other.lock"), "{log}");
        std::fs::remove_dir_all(&base).ok();
    }

    /// A home-mode clone writes its log and its kept command logs into the
    /// workspace's own `logs/`, not beside its home, where `dispatchers/`
    /// would gain a `logs` folder that reads as a clone's. Fails while the
    /// home's parent decides the folder.
    #[test]
    fn a_workspace_clone_logs_beside_dispatchers_not_inside_it() {
        let (mut repo, base) = kept_fixture("problem-log-workspace-logs");
        let workspace = base.join("ws");
        repo.home = workspace.join("dispatchers").join("api");
        append(&repo, &Problem::new(Kind::LaunchFailed, "it did not start"));
        let log = base.join("run.log");
        std::fs::write(&log, "failed").unwrap();
        let kept = keep_command_log_at(&repo, "t", "test", &log, "2026-12-15T17-40").unwrap();
        assert_eq!(path(&repo), workspace.join("logs").join("api.log"));
        assert!(path(&repo).is_file());
        assert_eq!(kept.parent().unwrap(), workspace.join("logs").join("api"));
        assert!(!workspace.join("dispatchers").join("logs").exists());
        std::fs::remove_dir_all(&base).ok();
    }

    /// The publish lock sits in the state root, which a workspace project's
    /// home, three levels down, does not share a parent with. Registering the
    /// project still sends a lock in the state root to its log. Fails while
    /// only the home and its parent are remembered.
    #[test]
    fn a_workspace_project_also_owns_the_state_roots_locks() {
        let (mut repo, base) = kept_fixture("problem-log-workspace-home");
        repo.home = base.join("ws").join("dispatchers").join("proj-abc");
        register_locks(&repo);
        let known = LOCK_LOGS.lock().unwrap();
        let root = crate::mux::state_root();
        assert!(
            known.contains(&(root.clone(), path(&repo))),
            "{root:?} is not routed to {:?}",
            path(&repo)
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// A line reads `<kind>  v=<version> <fields>  <sentence>`, with two
    /// spaces between the parts, so the kind is the third space-separated
    /// field once the time and the empty field between its two spaces are
    /// counted. A problem with no fields still keeps the version.
    #[test]
    fn a_line_leads_with_its_kind_then_the_version_and_fields() {
        let v = crate::release::current();
        let problem = Problem::new(Kind::LaunchFailed, "it did not start")
            .task("demo")
            .step("implement");
        assert_eq!(
            problem.line(),
            format!("launch.failed  v={v} task=demo step=implement  it did not start")
        );
        assert_eq!(
            Problem::new(Kind::PassFailed, "boom").line(),
            format!("pass.failed  v={v}  boom")
        );
        let written = format!("2026-12-10T10:00:00+01:00  {}", problem.line());
        assert_eq!(written.split(' ').nth(2), Some("launch.failed"));
    }

    /// A field takes its mention off the front of the sentence, so the line
    /// names the task and step once, and the dispatcher's own output keeps
    /// the sentence whole.
    #[test]
    fn a_field_takes_its_leading_mention_off_the_sentence() {
        let task = Problem::new(Kind::TeardownStopFailed, "demo: the cut is stopped.").task("demo");
        assert_eq!(task.sentence(), "the cut is stopped.");
        assert_eq!(task.to_string(), "demo: the cut is stopped.");

        let held =
            Problem::new(Kind::PipelineUnresolved, "task `demo` is held — fix it").task("demo");
        assert_eq!(held.sentence(), "is held — fix it");
        assert_eq!(held.to_string(), "task `demo` is held — fix it");

        let step = Problem::new(Kind::LaunchFailed, "`implement` could not start")
            .task("demo")
            .step("implement");
        assert_eq!(step.sentence(), "could not start");

        // A step mention comes off a sentence the task never led: stdout
        // still prints the task, as it did before the strip.
        let unled = Problem::new(Kind::StepNoAgent, "`implement` reached the scheduler")
            .task("demo")
            .step("implement");
        assert_eq!(unled.sentence(), "reached the scheduler");
        assert_eq!(unled.to_string(), "demo: `implement` reached the scheduler");

        // A task named like the sentence's first word keeps the sentence whole.
        let named =
            Problem::new(Kind::TaskLostDependency, "held at `blocked` — fix it").task("held");
        assert_eq!(named.sentence(), "held at `blocked` — fix it");
        assert_eq!(named.to_string(), "held: held at `blocked` — fix it");

        let far = Problem::new(Kind::StepNoRun, "names no run")
            .task("demo")
            .step("implement");
        assert_eq!(far.sentence(), "names no run");
        assert_eq!(far.to_string(), "demo: names no run");
    }

    /// A pass error raised for one lane carries its task and step as fields
    /// and drops the lane's name from the sentence; any other error does not.
    #[test]
    fn a_pass_error_for_one_lane_carries_its_task_and_step() {
        let lane = "demo \u{b7} review-spec";
        let err = LaneError::error(
            lane,
            format!("herdr agent prompt {lane}: submission stalled even after Enter"),
        );
        assert_eq!(
            pass_failed(&err).line(),
            format!(
                "pass.failed  v={} task=demo step=review-spec  herdr agent prompt: submission \
                 stalled even after Enter",
                crate::release::current()
            )
        );
        // The same strip serves any site that formats a lane's error into
        // its own sentence.
        assert_eq!(
            said_without_lane(&err),
            "herdr agent prompt: submission stalled even after Enter"
        );
        let wrapped = err.context("pass");
        assert_eq!(
            pass_failed(&wrapped).sentence(),
            "pass: herdr agent prompt: submission stalled even after Enter"
        );
        let plain = anyhow::anyhow!("boom");
        assert_eq!(
            pass_failed(&plain).line(),
            format!("pass.failed  v={}  boom", crate::release::current())
        );
    }

    /// A newline in a sentence becomes ` / `, so one problem is one line and
    /// every line starts with its own timestamp.
    #[test]
    fn a_newline_in_the_sentence_becomes_a_slash() {
        let problem = Problem::new(
            Kind::TeardownHeld,
            "held.\n    nothing was removed.\r\nthen resume",
        );
        let line = problem.line();
        assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
        assert!(
            line.ends_with("held. / nothing was removed. / then resume"),
            "{line}"
        );
    }

    /// A sentence over 300 characters keeps its start and ends with `…`, and
    /// is exactly 300 characters long. One at the limit is left alone, and a
    /// multi-byte character is never split.
    #[test]
    fn a_long_sentence_is_cut_to_three_hundred_characters() {
        let at_limit = "x".repeat(300);
        assert_eq!(fold(&at_limit), at_limit);
        let long = format!("start {}", "é".repeat(400));
        let cut = fold(&long);
        assert_eq!(cut.chars().count(), 300);
        assert!(cut.starts_with("start é") && cut.ends_with('…'), "{cut}");
    }

    /// A field value is one word, so counting by field never splits a value.
    #[test]
    fn a_field_value_holds_no_space() {
        let line = Problem::new(Kind::JobFailed, "x")
            .field("job", "nightly build")
            .line();
        assert!(line.contains(" job=nightly_build  "), "{line}");
    }

    /// The task's id leads the text a person reads on stdout, as it always
    /// has, unless `shown` gives the whole text.
    #[test]
    fn display_leads_with_the_task_unless_shown_gives_the_text() {
        assert_eq!(
            Problem::new(Kind::StepNoRun, "no run")
                .task("demo")
                .to_string(),
            "demo: no run"
        );
        assert_eq!(
            Problem::new(Kind::HookStopped, "its issue was not updated")
                .task("demo")
                .shown("the issue for demo was not updated")
                .to_string(),
            "the issue for demo was not updated"
        );
        assert_eq!(Problem::new(Kind::PassFailed, "boom").to_string(), "boom");
    }

    /// A written line is timestamped first, and `trim` still reads that
    /// timestamp from the new shape.
    #[test]
    fn a_written_line_is_trimmed_by_its_time() {
        let dir = crate::scratch::root("problem-log-written");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("proj.log");
        let _ = std::fs::remove_file(&path);
        append_at(&path, &Problem::new(Kind::PassFailed, "a\nb"));
        let raw = std::fs::read_to_string(&path).unwrap();
        assert_eq!(raw.lines().count(), 1, "{raw}");
        trim(&path, 1).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        trim(&path, 1_000_000).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    }

    /// Kinds are lower-case words joined by `.` and `-`, and none is listed
    /// twice.
    #[test]
    fn kinds_are_unique_dotted_lower_case_names() {
        let mut seen = std::collections::BTreeSet::new();
        for kind in Kind::ALL {
            let name = kind.as_str();
            assert!(
                name.contains('.')
                    && name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c == '.' || c == '-'),
                "{name}"
            );
            assert!(seen.insert(name), "{name} is listed twice");
        }
    }

    /// `docs/problem-log.md` lists every kind with its type and when it is
    /// written, in the words this list carries, and lists nothing else.
    #[test]
    fn the_docs_list_every_kind_with_its_type_and_when() {
        let docs = include_str!("../docs/problem-log.md");
        for kind in Kind::ALL {
            let kind_type = match kind.is_condition() {
                true => "condition",
                false => "event",
            };
            let row = format!("| `{}` | {kind_type} | {} |", kind.as_str(), kind.when());
            assert!(docs.contains(&row), "docs/problem-log.md lacks: {row}");
        }
        let rows = docs.lines().filter(|line| line.starts_with("| `")).count();
        assert_eq!(rows, Kind::ALL.len(), "a row in the docs names no kind");
    }
}
