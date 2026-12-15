//! A single-holder lock for the dispatcher.
//!
//! Two dispatchers running against one repo would both see the same task at the
//! same step and both spawn a lane into its worktree — the concurrent-write
//! corruption that per-task worktrees exist to prevent in the first place. The
//! lock makes that impossible rather than unlikely.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

/// How long [`Lock::acquire`] waits for the claim in [`reap_stale`]. The other
/// locks bound it by their own `WAIT`; this one has no wait of its own.
const REAP_WAIT: Duration = Duration::from_secs(3);

pub const LOCK_FILE: &str = "dispatch.pid";

/// Bare `spoolway`'s own lock, beside `dispatch.pid`: written when the
/// screen opens and removed when it quits, so a second `spoolway` or
/// `spoolway dispatch` in the same project can see it is there without
/// having to be the dispatcher it is about to start — see
/// [`crate::repo::Repo::screen_lock_file`].
pub const SCREEN_LOCK_FILE: &str = "spoolway.pid";

/// The third line of the lock file: how the run answers to a task that cannot
/// go on. Words rather than a bare bool, because this file is read by people
/// looking for a wedged dispatcher and `true` on a line of its own answers a
/// question they cannot see.
const UNATTENDED: &str = "unattended";
const ATTENDED: &str = "attended";

/// What [`Lock::acquire`] fails with when a live process holds the lock.
///
/// A type of its own so `spoolway dispatch` can tell this loss, which is a
/// second start that raced the first past its up-front check, from a real
/// error, and answer it with the documented `dispatcher already running`
/// line and exit code. Every other caller still reads it as an ordinary
/// error, through `Display`.
#[derive(Debug)]
pub struct HeldBy {
    pub pid: u32,
}

impl std::fmt::Display for HeldBy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a dispatcher is already running for this repo (pid {}). \
             it re-reads the queue every pass, so anything just queued starts on its own — \
             stop that one first if you really do want a different run.",
            self.pid
        )
    }
}

impl std::error::Error for HeldBy {}

/// Held for as long as a dispatcher is running; released on drop.
#[derive(Debug)]
pub struct Lock {
    path: PathBuf,
    /// The start time written to the file's second line, kept so
    /// [`Lock::still_held`] can tell this process's own record from a later one
    /// that happens to reuse the pid.
    started: String,
}

/// A mode line [`Lock::switch_mode`] replaced, kept so a reload that fails
/// after the switch can put the lock back exactly as it was.
#[derive(Debug)]
pub(crate) struct ModeSwitch {
    path: PathBuf,
    previous: String,
    modified: std::time::SystemTime,
}

/// What [`ModeSwitch::undo`] could not put back. The two differ in what the
/// run is left with, so the caller has to be able to tell them apart.
#[derive(Debug)]
pub(crate) enum UndoError {
    /// The old text is not back: the lock still has the new mode line.
    Text(anyhow::Error),
    /// The old text is back, and so is the mode, but the modified time is
    /// still the switch's.
    Time(anyhow::Error),
}

impl ModeSwitch {
    /// Put the old text back, and the old modified time with it. The time is
    /// restored because it starts the run's spend window: a switch that was
    /// undone must not have moved it.
    pub(crate) fn undo(self) -> std::result::Result<(), UndoError> {
        crate::task::write_atomic(&self.path, self.previous).map_err(UndoError::Text)?;
        let file = std::fs::File::options()
            .write(true)
            .open(&self.path)
            .with_context(|| format!("reopening {}", self.path.display()))
            .map_err(UndoError::Time)?;
        file.set_modified(self.modified)
            .with_context(|| format!("restoring the modified time of {}", self.path.display()))
            .map_err(UndoError::Time)
    }
}

/// The line a dispatcher prints when [`Lock::still_held`] says it lost its
/// lock. One line for every way of losing it — deleted, re-taken, or
/// overwritten — because the reader's next step is the same: look at who
/// else is running.
pub fn lost_line(path: &Path) -> String {
    format!(
        "{} no longer names this dispatcher (pid {}); another one holds it. \
         stopping, so two dispatchers never work one queue.",
        lock_file_name(path),
        std::process::id()
    )
}

/// [`lost_line`] as a problem-log entry: the pid is a field, so the sentence
/// does not repeat it.
pub fn lost_problem(path: &Path) -> crate::problem_log::Problem {
    crate::problem_log::Problem::new(
        crate::problem_log::Kind::LockLost,
        format!(
            "{} no longer names this dispatcher; another one holds it. stopping, so two \
             dispatchers never work one queue.",
            lock_file_name(path)
        ),
    )
    .pid(std::process::id())
}

/// [`reap_stale`], and the problem log's line for the lock when this call is
/// the one that removed it. A waiter that judged the same file stale and
/// arrives late finds it gone or replaced and says nothing, so one stale lock
/// is one line.
///
/// The pid comes from `judged`, the text the waiter read, since the file that
/// named it is gone by the time the line is written.
fn clear_stale(path: &Path, judged: &str, deadline: std::time::Instant) -> Result<()> {
    if reap_stale(path, judged, deadline)? {
        let dead = judged
            .lines()
            .next()
            .and_then(|line| line.trim().parse::<u32>().ok());
        crate::problem_log::note_stale_lock(path, dead);
    }
    Ok(())
}

fn lock_file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

impl Lock {
    /// Take the lock, or fail naming the process that already holds it.
    ///
    /// `path` is the lock file itself — [`crate::repo::Repo::lock_file`] for
    /// every real caller, and a scratch path a test builds by hand.
    ///
    /// `unattended` is written down rather than kept in the dispatcher's memory
    /// because it is not only the dispatcher's business: every lane runs
    /// `spoolway report` as its own process, and that command decides for itself
    /// whether a block parks the task or resumes it. A `--unattended` that lived
    /// on the dispatcher alone would give a run whose dispatcher never stopped
    /// and whose lanes parked themselves anyway.
    ///
    /// `pane_id` is the fourth line: the pane the dispatcher is running in,
    /// if it has one, off [`crate::mux::Mux::own_pane_id`] — for a person
    /// reading the file to find the run by; nothing reads it back since a
    /// second start stopped focusing the first one's pane. `None` for a
    /// caller with no pane to record — headless, or a test — and left as an
    /// empty line rather than omitted, so the line count a reader splits on
    /// never depends on whether this run had one.
    pub fn acquire(path: &Path, unattended: bool, pane_id: Option<&str>) -> Result<Lock> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let pid = std::process::id();
        let mode = match unattended {
            true => UNATTENDED,
            false => ATTENDED,
        };
        // Read once: the file's second line and `Lock.started` must be the
        // same string, or `still_held` would read a failed second `/proc`
        // read as a lost lock and stop a healthy dispatcher.
        let started = started_at(pid).unwrap_or_default();
        let contents = format!(
            "{pid}\n{started}\n{mode}\n{}\n",
            pane_id.unwrap_or_default()
        );

        // Two attempts, not one: a `path` that is already there might be a
        // live holder's, which is refused below naming it, or one a crashed
        // process left behind, which is safe to clear and retry. Any number
        // of callers racing that removal still only ever gets one winner —
        // the rest see the link fail again on their retry and report
        // whoever that was.
        for _ in 0..2 {
            match link_into_place(path, &contents) {
                Ok(true) => {
                    return Ok(Lock {
                        path: path.to_path_buf(),
                        started,
                    });
                }
                Ok(false) => match Lock::holder_if_present(path)? {
                    // Released between our link and our read: link again.
                    None => {}
                    Some((Some(pid), _)) => {
                        return Err(HeldBy { pid }.into());
                    }
                    // Stale: nothing alive holds it. `clear_stale` clears it
                    // only for the waiter holding the claim, so a fresh lock
                    // another waiter linked after judging the same file is
                    // never deleted, and the retry below meets it.
                    Some((None, raw)) => {
                        clear_stale(path, &raw, std::time::Instant::now() + REAP_WAIT)?
                    }
                },
                Err(e) => return Err(e).with_context(|| format!("writing {}", path.display())),
            }
        }

        bail!(
            "could not take the lock at {} — it kept being replaced out from under this attempt",
            path.display()
        )
    }

    /// Whether this process still holds the lock it took, read off the file's
    /// first two lines: this process's pid and the start time it recorded
    /// when it took the lock.
    ///
    /// The dispatcher asks at the top of every pass. Without it a deleted or
    /// replaced file lets a second dispatcher start beside this one, and both
    /// work the same queue. A file that cannot be read for any reason other
    /// than being absent counts as still held: a transient I/O error must not
    /// stop a healthy run.
    pub fn still_held(&self) -> bool {
        let raw = match std::fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        };
        let mut lines = raw.lines();
        let pid: Option<u32> = lines.next().unwrap_or_default().trim().parse().ok();
        let started = lines.next().unwrap_or_default().trim();
        pid == Some(std::process::id()) && started == self.started
    }

    /// Whether the run in progress stops for a person, or `None` when there is
    /// no run — no lock, a stale one, or one written before this line existed.
    ///
    /// The lock is the right place to ask because the question is about *this
    /// run*, not about the project: `spoolway dispatch --unattended` is a
    /// decision somebody made this afternoon, and config.toml does not hear
    /// about it until a reload makes the run follow the file. A lane's
    /// `spoolway report` reads it here and gets the answer its own dispatcher
    /// is in now, however the two disagree with the file.
    ///
    /// `None` from a stale lock is the honest answer rather than a cautious
    /// one: a person running `spoolway report` by hand in their own checkout
    /// with no dispatcher up is not in a run at all, and the project's own
    /// setting is what should speak for them.
    pub fn unattended(path: &Path) -> Option<bool> {
        // Through `holder`, so a lock file a crashed dispatcher left behind
        // cannot keep answering for a run that ended.
        Lock::holder(path).ok().flatten()?;
        let raw = std::fs::read_to_string(path).ok()?;
        match raw.lines().nth(2)?.trim() {
            UNATTENDED => Some(true),
            ATTENDED => Some(false),
            _ => None,
        }
    }

    /// Rewrite the mode line of the lock this process holds, when it differs
    /// from `unattended`, and hand back the means to put the old line back.
    /// `None` when the mode already matches, or when the file does not name
    /// this process, whose lock it is then not to edit.
    ///
    /// Only the third line changes. The pid and start lines are what
    /// [`Lock::still_held`] compares, so a rewrite that touched them would
    /// make the dispatcher stop itself on the next pass.
    ///
    /// The file is replaced only when the mode changes, because its modified
    /// time is the start of the run's spend window — see
    /// [`crate::status::run_start`]. A rewrite that changed nothing would
    /// forget everything the unattended ceilings had counted so far.
    pub(crate) fn switch_mode(path: &Path, unattended: bool) -> Result<Option<ModeSwitch>> {
        let previous = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let mut lines: Vec<&str> = previous.lines().collect();
        let ours = lines.first().map(|pid| pid.trim()) == Some(&std::process::id().to_string());
        let wanted = match unattended {
            true => UNATTENDED,
            false => ATTENDED,
        };
        if !ours || lines.len() < 3 || lines[2].trim() == wanted {
            return Ok(None);
        }
        let modified = std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .with_context(|| format!("reading {}", path.display()))?;
        lines[2] = wanted;
        crate::task::write_atomic(path, format!("{}\n", lines.join("\n")))?;
        Ok(Some(ModeSwitch {
            path: path.to_path_buf(),
            previous,
            modified,
        }))
    }

    /// The pid of a live dispatcher, if there is one.
    ///
    /// A lock file left behind by a crashed process is not a live holder, so a
    /// crash never wedges the pipeline until someone deletes a file by hand.
    ///
    /// Which is why the pid alone is not enough. A pid is a number the kernel
    /// hands back out, so a lock file that outlives its process eventually names
    /// something else entirely — and every check from then on says a dispatcher
    /// is running. The second line pins the answer to *that* process: a start
    /// time, which no reuse of the number can reproduce.
    pub fn holder(path: &Path) -> Result<Option<u32>> {
        Ok(Self::holder_if_present(path)?.and_then(|(holder, _)| holder))
    }

    /// [`Lock::holder`], but telling a file that is gone (`None`) from a file
    /// that is there and names no live holder (`Some((None, raw))`), with the
    /// `raw` text that was judged so [`reap_stale`] can delete exactly that
    /// file and no other. A waiter needs the difference: a gone file means
    /// the holder just released, so the next link attempt may succeed,
    /// whereas deleting a path it merely failed to read could delete a lock
    /// someone else linked in the meantime.
    fn holder_if_present(path: &Path) -> Result<Option<(Option<u32>, String)>> {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Ok(Some((Self::judge(&raw), raw)))
    }

    /// The live pid a lock file's contents name, if any; see [`Lock::holder`].
    fn judge(raw: &str) -> Option<u32> {
        let mut lines = raw.lines();
        let pid: u32 = match lines.next().unwrap_or_default().trim().parse() {
            Ok(pid) => pid,
            // An unreadable lock file is stale by definition.
            Err(_) => return None,
        };

        if !is_running(pid) {
            return None;
        }

        let recorded = lines.next().unwrap_or_default().trim();
        is_same_process(pid, recorded).then_some(pid)
    }
}

/// A short-lived advisory lock over one task file's read-modify-write.
///
/// The dispatcher reads a task at the top of a pass, mutates the copy in
/// memory and writes it back from many places for the rest of that pass;
/// `spoolway report` does the same read-modify-write from another process,
/// mid-turn. With nothing between them the later `rename` wins outright, so a
/// pass can silently overwrite a report that landed while it was working —
/// review finding 2. This serialises the two.
///
/// It is a *task* lock, not [`Lock`], the dispatcher's single-holder one:
/// many are held at once, one per task, and — like any lock a pass takes —
/// it must never be held across a multiplexer call. Staleness is
/// [`Lock::holder`]'s: a holder that crashed mid-write left a file naming a
/// dead pid (or a live pid whose start time is not the recorded one), and
/// the next acquire reaps it.
pub struct TaskLock {
    path: PathBuf,
}

impl TaskLock {
    /// How long to wait on a lock a live process holds before giving up. A
    /// task read-modify-write is a render and a rename — a holder still in
    /// one after this long has stalled, and the caller decides what that
    /// costs: the dispatcher proceeds without the lock rather than fail a
    /// whole pass for one task, while a queue add refuses. A
    /// *crashed* holder does not wait this out: its file is stale by
    /// [`Lock::holder`] and is cleared on the first retry.
    const WAIT: Duration = Duration::from_secs(3);

    /// Take the lock, waiting out a live holder up to [`TaskLock::WAIT`] and
    /// reaping a crashed holder's file on the way. Returns `Err` when a live
    /// process still holds it after the wait, or still holds the claim for
    /// clearing a crashed holder's file, as a [`TaskLockHeld`] so a caller
    /// can tell that apart from failing to write the lock at all.
    /// What that means is the caller's. The dispatcher treats it as "not
    /// serialised this time, proceed unlocked", because failing a whole pass
    /// for one contended task file is the worse outcome. `save_new_tasks` in
    /// `commands::queue` propagates it, because proceeding would let two adds
    /// of one id both succeed.
    pub fn acquire(path: &Path) -> Result<TaskLock> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let pid = std::process::id();
        let contents = format!("{pid}\n{}\n", started_at(pid).unwrap_or_default());
        let deadline = std::time::Instant::now() + Self::WAIT;
        loop {
            match link_into_place(path, &contents) {
                Ok(true) => {
                    return Ok(TaskLock {
                        path: path.to_path_buf(),
                    });
                }
                Ok(false) => match Lock::holder_if_present(path)? {
                    // The holder released between our link and our read. Try
                    // the link again and remove nothing: another waiter may
                    // already have linked its own lock into that gap, and
                    // deleting it would admit two holders at once.
                    None => {}
                    // A live holder: wait a moment and try again, up to the
                    // deadline, then return `Err` for the caller to decide
                    // on (see `acquire`'s own doc).
                    Some((Some(pid), _)) => {
                        if std::time::Instant::now() >= deadline {
                            return Err(TaskLockHeld {
                                path: path.to_path_buf(),
                                pid: Some(pid),
                            }
                            .into());
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    // Stale — a file is there but nothing alive holds it.
                    // Clear and retry. Two waiters can both judge the same
                    // crashed holder's file stale, so `reap_stale` lets only
                    // one of them delete it. A reaper stopped inside it
                    // reaches the caller as busy, like a live holder.
                    Some((None, raw)) => {
                        if let Err(e) = clear_stale(path, &raw, deadline) {
                            return Err(match e.downcast_ref::<ReapBusy>() {
                                Some(_) => TaskLockHeld {
                                    path: path.to_path_buf(),
                                    pid: None,
                                }
                                .into(),
                                None => e,
                            });
                        }
                    }
                },
                Err(e) => return Err(e).with_context(|| format!("writing {}", path.display())),
            }
        }
    }
}

/// [`TaskLock::acquire`] gave up on a lock a live process still held after
/// [`TaskLock::WAIT`]. A type of its own so a caller that can simply try
/// again later, as a job firing can on the dispatcher's next pass, tells
/// waiting out a holder apart from a lock it could not write at all.
#[derive(Debug)]
pub struct TaskLockHeld {
    path: PathBuf,
    /// `None` when the lock file is stale and the process in the way holds
    /// only the claim in [`reap_stale`], whose pid is not recorded.
    pid: Option<u32>,
}

impl std::fmt::Display for TaskLockHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.pid {
            Some(pid) => write!(
                f,
                "task lock at {} is still held by pid {pid} after {:?}",
                self.path.display(),
                TaskLock::WAIT
            ),
            None => write!(
                f,
                "task lock at {} is still held by a process clearing a stale lock \
                 after {:?}",
                self.path.display(),
                TaskLock::WAIT
            ),
        }
    }
}

impl std::error::Error for TaskLockHeld {}

impl Drop for TaskLock {
    fn drop(&mut self) {
        // Only if it still names this process — a lock judged stale and
        // replaced out from under a slow holder must not have that holder's
        // own drop delete the new owner's file. Same reasoning as [`Lock`].
        if let Ok(Some(holder)) = Lock::holder(&self.path)
            && holder == std::process::id()
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A short-lived advisory lock over the usage ledger's read-diff-append.
///
/// Banking an interactive session reads the ledger, works out what the
/// transcript has spent since what is already banked, and appends the
/// difference. With nothing between them, two `spoolway` commands run at once
/// in the same session both read the same banked total and both append the
/// same delta, so that session's cost is counted twice in every later
/// `eval` — review finding 15. The banker holds this across the whole
/// read-diff-append, so the second one reads a ledger the first has already
/// written to and finds nothing new to add.
///
/// The same `link_into_place` + [`Lock::holder`] machinery [`TaskLock`] uses,
/// and a crashed holder's file is reaped on the first retry. `acquire`
/// returns `Err` once a live holder has held it past [`LedgerLock::WAIT`];
/// what a caller does with that `Err` is the caller's, and the two paths
/// differ:
///
/// - A single append — [`crate::usage::bank_lane`], the headless interrupt's
///   path — proceeds unlocked. Losing that turn's tokens is worse than a rare
///   double-count, and one append rarely reaches the bound anyway.
/// - A batch — [`crate::usage::sweep`] — defers instead: it holds the lock
///   across every session's transcript read and append, so it can legitimately
///   outlast the bound, and whoever holds the lock is running the same
///   catch-up. A later `eval` re-runs it.
///
/// The problem log takes the same lock on a file of its own, beside the log,
/// so an append never lands in a file its trim is replacing; see
/// `crate::problem_log::lock_path`.
pub struct LedgerLock {
    path: PathBuf,
}

impl LedgerLock {
    /// How long a live holder is waited out before `acquire` returns `Err`.
    /// A single append is a read, a diff and one `write_all`, so a holder
    /// still in it this long has stalled; a batch sweep legitimately runs
    /// longer and its callers defer rather than race — see the type doc.
    const WAIT: Duration = Duration::from_secs(3);

    pub fn acquire(path: &Path) -> Result<LedgerLock> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let pid = std::process::id();
        let contents = format!("{pid}\n{}\n", started_at(pid).unwrap_or_default());
        let deadline = std::time::Instant::now() + Self::WAIT;
        loop {
            match link_into_place(path, &contents) {
                Ok(true) => {
                    return Ok(LedgerLock {
                        path: path.to_path_buf(),
                    });
                }
                Ok(false) => match Lock::holder_if_present(path)? {
                    // Released between our link and our read: link again, remove
                    // nothing.
                    None => {}
                    Some((Some(pid), _)) => {
                        if std::time::Instant::now() >= deadline {
                            bail!(
                                "ledger lock at {} is still held by pid {pid} after {:?}",
                                path.display(),
                                Self::WAIT
                            );
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Some((None, raw)) => clear_stale(path, &raw, deadline)?,
                },
                Err(e) => return Err(e).with_context(|| format!("writing {}", path.display())),
            }
        }
    }
}

impl Drop for LedgerLock {
    fn drop(&mut self) {
        // Only if it still names this process — same reasoning as [`Lock`].
        if let Ok(Some(holder)) = Lock::holder(&self.path)
            && holder == std::process::id()
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A short-lived advisory lock that lets one publish per host run at a time.
///
/// `spoolway publish` by hand and the dispatcher's timer can start while
/// another publish is still writing the same CSV or task files. Both would
/// write the same `<file>.tmp` and the loser's rename would find it gone. The
/// second publish waits here instead, and by the time it holds the lock the
/// first has renamed its files into place, so the second finds them done.
///
/// One lock per host rather than per project: it lives in the user's own
/// `~/.spoolway/`, and a steady-state publish is short. The one long publish
/// is the first after an upgrade, which copies the whole archive.
///
/// The same `link_into_place` + [`Lock::holder`] machinery [`LedgerLock`]
/// uses, and a crashed holder's file is reaped on the next try. `acquire`
/// returns `Err` once a live holder has held it past [`PublishLock::WAIT`].
pub struct PublishLock {
    path: PathBuf,
}

impl PublishLock {
    /// How long a live holder is waited out. A publish that has copied its
    /// task files before is quick: it writes the CSV and rewrites no task
    /// file. So a holder past this has stalled, most likely on a
    /// share that stopped answering, and waiting longer would only stack up
    /// behind it. The first publish after an upgrade can outlast it on a slow
    /// mount. A publish started meanwhile fails with the message below, and
    /// the next one succeeds, as the files copied by then are skipped.
    const WAIT: Duration = Duration::from_secs(30);

    pub fn acquire(path: &Path) -> Result<PublishLock> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!(
                    "cannot make {}. Check that this host can write its own home, then run \
                     `spoolway publish` again",
                    parent.display()
                )
            })?;
        }
        let pid = std::process::id();
        let contents = format!("{pid}\n{}\n", started_at(pid).unwrap_or_default());
        let deadline = std::time::Instant::now() + Self::WAIT;
        loop {
            match link_into_place(path, &contents) {
                Ok(true) => {
                    return Ok(PublishLock {
                        path: path.to_path_buf(),
                    });
                }
                Ok(false) => match Lock::holder_if_present(path)? {
                    // Released between our link and our read: link again, remove
                    // nothing.
                    None => {}
                    Some((Some(pid), _)) => {
                        if std::time::Instant::now() >= deadline {
                            bail!(
                                "another publish (pid {pid}) has held {} for {:?}; wait for it \
                                 to finish, or stop it if it is stuck on the shared folder",
                                path.display(),
                                Self::WAIT
                            );
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Some((None, raw)) => clear_stale(path, &raw, deadline)?,
                },
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!(
                            "writing {}. Check that this host can write its own home, then run \
                             `spoolway publish` again",
                            path.display()
                        )
                    });
                }
            }
        }
    }
}

impl Drop for PublishLock {
    fn drop(&mut self) {
        // Only if it still names this process — same reasoning as [`Lock`].
        if let Ok(Some(holder)) = Lock::holder(&self.path)
            && holder == std::process::id()
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// An advisory lock over everything that touches `archive/index.jsonl` or
/// changes what is in `archive/`.
///
/// The index says it is current by carrying the folder's modification time,
/// and a writer can only stamp that time *after* its own write, because its
/// own temp file or rename moves the folder's clock. Two parties in
/// different processes — the dispatcher archiving a task, the retention
/// sweep that starts every `spoolway` command, `spoolway eval --discard` —
/// would each stamp the other's change as their own, and the index would
/// read as current while missing a line or listing a deleted task. Holding
/// this lock from a writer's currency check to its stamp means nobody else's
/// change can fall in between.
///
/// That only works if nobody who changes the folder gives up on the lock, so
/// the two kinds of caller wait differently. One that changes the folder
/// anyway — archiving, sweeping, settling or discarding a trial — waits
/// [`ArchiveIndexLock::MUTATE_WAIT`], far longer than a rebuild of any
/// realistic archive takes. One that only reads waits
/// [`ArchiveIndexLock::READ_WAIT`] and then reads the task files without
/// writing the index, which changes nothing it could be blamed for.
///
/// Same `link_into_place` + [`Lock::holder`] machinery as [`LedgerLock`], and
/// a crashed holder's file is reaped the same way, so a dead holder never
/// costs anyone the full wait.
pub struct ArchiveIndexLock {
    path: PathBuf,
}

impl ArchiveIndexLock {
    /// How long a reader waits before reading the task files itself. A
    /// holder rebuilding a large archive can outlast this, which is why a
    /// reader falls back rather than failing.
    pub const READ_WAIT: Duration = Duration::from_secs(3);

    /// How long a caller that changes `archive/` waits. Ten minutes is past
    /// any rebuild a live holder could be in the middle of; only a holder
    /// that is alive but wedged reaches it, and then the caller carries on
    /// without the index rather than hanging a command forever.
    pub const MUTATE_WAIT: Duration = Duration::from_secs(600);

    pub fn acquire(path: &Path, wait: Duration) -> Result<ArchiveIndexLock> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let pid = std::process::id();
        let contents = format!("{pid}\n{}\n", started_at(pid).unwrap_or_default());
        let deadline = std::time::Instant::now() + wait;
        loop {
            match link_into_place(path, &contents) {
                Ok(true) => {
                    return Ok(ArchiveIndexLock {
                        path: path.to_path_buf(),
                    });
                }
                Ok(false) => match Lock::holder_if_present(path)? {
                    // Released between our link and our read: link again, remove
                    // nothing.
                    None => {}
                    Some((Some(pid), _)) => {
                        if std::time::Instant::now() >= deadline {
                            bail!(
                                "archive index lock at {} is still held by pid {pid} after {wait:?}",
                                path.display()
                            );
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Some((None, raw)) => clear_stale(path, &raw, deadline)?,
                },
                Err(e) => return Err(e).with_context(|| format!("writing {}", path.display())),
            }
        }
    }
}

impl Drop for ArchiveIndexLock {
    fn drop(&mut self) {
        // Only if it still names this process — same reasoning as [`Lock`].
        if let Ok(Some(holder)) = Lock::holder(&self.path)
            && holder == std::process::id()
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A short-lived advisory lock over one workspace's `project.toml`
/// read-modify-write.
///
/// [`crate::repo::join_workspace`] and [`crate::repo::move_clone`] both read
/// the file, add or rewrite one clone entry in memory, and write the whole
/// thing back. With nothing between them, two joins racing the same
/// workspace both read the same list, each adds its own entry on top of it,
/// and whichever write lands second throws the other's entry away — no
/// error, just a clone missing from `project.toml` forever. This
/// serialises them all.
///
/// The lock file sits inside the workspace's own directory, right beside
/// `project.toml`, rather than in a folder of its own under `~/.spoolway/`.
/// `acquire` never creates that parent itself — every caller checks the
/// workspace is really there (its `project.toml` exists) before taking this
/// lock, so a mistyped `--workspace` name fails with nothing
/// left behind, rather than an empty folder under `~/.spoolway/` for
/// `all_workspaces` or any other walk of it to trip over.
///
/// Same `link_into_place` + [`Lock::holder`] machinery as [`TaskLock`] and
/// [`LedgerLock`], and a crashed holder's file is reaped the same way.
/// Unlike those two, a live holder still in it past
/// [`WorkspaceLock::WAIT`] fails the whole join or move rather than
/// proceeding unlocked: the point of this lock is that no entry is ever
/// lost to a race, and writing `project.toml` without it would reopen
/// exactly that.
pub struct WorkspaceLock {
    path: PathBuf,
}

impl WorkspaceLock {
    /// A read-modify-write here is a read, a few in-memory checks and one
    /// `write_atomic`, so a holder still in it this long has stalled.
    const WAIT: Duration = Duration::from_secs(3);

    pub fn acquire(path: &Path) -> Result<WorkspaceLock> {
        // No `create_dir_all` on `path`'s parent, unlike `TaskLock` and
        // `LedgerLock` — see the type doc. The caller has already checked
        // the workspace directory is there.
        let pid = std::process::id();
        let contents = format!("{pid}\n{}\n", started_at(pid).unwrap_or_default());
        let deadline = std::time::Instant::now() + Self::WAIT;
        loop {
            match link_into_place(path, &contents) {
                Ok(true) => {
                    return Ok(WorkspaceLock {
                        path: path.to_path_buf(),
                    });
                }
                Ok(false) => match Lock::holder_if_present(path)? {
                    // The holder released between our link and our read. Try
                    // the link again and remove nothing, as `TaskLock` does:
                    // another joiner may already have linked its own lock
                    // into that gap, and deleting it would let two joins
                    // write `project.toml` at once and lose an entry.
                    None => {}
                    Some((Some(pid), _)) => {
                        if std::time::Instant::now() >= deadline {
                            bail!(
                                "workspace lock at {} is still held by pid {pid} after {:?}",
                                path.display(),
                                Self::WAIT
                            );
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Some((None, raw)) => {
                        reap_stale(path, &raw, deadline)?;
                    }
                },
                Err(e) => return Err(e).with_context(|| format!("writing {}", path.display())),
            }
        }
    }
}

impl Drop for WorkspaceLock {
    fn drop(&mut self) {
        // Only if it still names this process — same reasoning as [`Lock`].
        if let Ok(Some(holder)) = Lock::holder(&self.path)
            && holder == std::process::id()
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A short-lived advisory lock over a project's `config set` and
/// `pipeline override --set` read-modify-write.
///
/// Both commands read a file, change one entry in memory and write the file
/// back. Run at the same time, they each start from the same bytes and the
/// last rename wins, so every other call prints success and its value is
/// gone. An agent issuing several `config set` tool calls at once hits this.
/// Holding this lock from the read to the write makes the second caller
/// start from what the first saved.
///
/// A live holder still in it past [`EditLock::WAIT`] fails the call rather
/// than letting it write unlocked: the point is that no value is silently
/// lost, and a refusal says so where a lost update does not. A crashed
/// holder's file is reaped as in [`TaskLock`], and a file that vanishes
/// between a waiter's failed link and its read is retried without removing
/// anything, so a crash mid-write never stops the next call and a release
/// never costs a waiter someone else's lock.
pub struct EditLock {
    path: PathBuf,
}

impl EditLock {
    /// A holder is a read, a validation and one `write_atomic`. Ten seconds
    /// covers a burst of parallel callers queued behind one another; a
    /// holder still in it after that has stalled.
    const WAIT: Duration = Duration::from_secs(10);

    /// The lock file for the project whose state lives under `home`: the one
    /// [`crate::repo::Repo::edit_lock_path`] names, for a caller that has a
    /// project home and no `Repo`.
    pub fn path_in(home: &Path) -> PathBuf {
        home.join("edit.lock")
    }

    pub fn acquire(path: &Path) -> Result<EditLock> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let pid = std::process::id();
        let contents = format!("{pid}\n{}\n", started_at(pid).unwrap_or_default());
        let deadline = std::time::Instant::now() + Self::WAIT;
        loop {
            match link_into_place(path, &contents) {
                Ok(true) => {
                    return Ok(EditLock {
                        path: path.to_path_buf(),
                    });
                }
                Ok(false) => match Lock::holder_if_present(path)? {
                    // The holder released between our link and our read. Try
                    // the link again and remove nothing: another waiter may
                    // already have linked its own lock into that gap, and
                    // deleting it would admit two holders at once, which is
                    // the lost update this lock exists to stop.
                    None => {}
                    Some((Some(pid), _)) => {
                        if std::time::Instant::now() >= deadline {
                            bail!(
                                "another `spoolway` command (pid {pid}) has held the edit lock at \
                                 {} for {:?}, so nothing was written. run this command again \
                                 once that one has finished.",
                                path.display(),
                                Self::WAIT
                            );
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    // Stale: a file is there but nothing alive holds it.
                    Some((None, raw)) => {
                        reap_stale(path, &raw, deadline)?;
                    }
                },
                Err(e) => return Err(e).with_context(|| format!("writing {}", path.display())),
            }
        }
    }
}

impl Drop for EditLock {
    fn drop(&mut self) {
        // Only if it still names this process — same reasoning as [`Lock`].
        if let Ok(Some(holder)) = Lock::holder(&self.path)
            && holder == std::process::id()
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A short-lived advisory lock over a project's `lane_aliases.json`
/// load-modify-save.
///
/// The dispatcher's lane threads reserve a record while `spoolway trial
/// discard` and the archive sweep drop a task's records, and the last two run
/// in processes of their own. Each starts from the file as it read it, so a
/// record written between another caller's read and its save is silently
/// dropped, and the lane that record named is no longer found by name. A
/// mutex inside the dispatcher cannot stop that; this lock holds across
/// processes.
///
/// A live holder still in it past [`LaneAliasLock::WAIT`] fails the call
/// rather than letting it write unlocked, because a lost record is not
/// noticed until a restart. A crashed holder's file is reaped as in
/// [`TaskLock`], and a file that vanishes between a waiter's failed link and
/// its read is retried without removing anything, so a release never costs
/// a waiter someone else's lock.
pub struct LaneAliasLock {
    path: PathBuf,
}

impl LaneAliasLock {
    /// A holder is a read, a filter and one `write_atomic` over a file of a
    /// few hundred small records. Ten seconds covers a burst of lanes
    /// reserving behind one another; a holder still in it has stalled.
    const WAIT: Duration = Duration::from_secs(10);

    pub fn acquire(path: &Path) -> Result<LaneAliasLock> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let pid = std::process::id();
        let contents = format!("{pid}\n{}\n", started_at(pid).unwrap_or_default());
        let deadline = std::time::Instant::now() + Self::WAIT;
        loop {
            match link_into_place(path, &contents) {
                Ok(true) => {
                    return Ok(LaneAliasLock {
                        path: path.to_path_buf(),
                    });
                }
                Ok(false) => match Lock::holder_if_present(path)? {
                    // The holder released between our link and our read. Try
                    // the link again and remove nothing: another waiter may
                    // already have linked its own lock into that gap, and
                    // deleting it would admit two holders at once, which is
                    // the lost record this lock exists to stop.
                    None => {}
                    Some((Some(pid), _)) => {
                        if std::time::Instant::now() >= deadline {
                            bail!(
                                "another `spoolway` process (pid {pid}) has held the lane alias \
                                 lock at {} for {:?}, so no lane record was written. run this \
                                 again once that one has finished.",
                                path.display(),
                                Self::WAIT
                            );
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    // Stale: a file is there but nothing alive holds it.
                    Some((None, raw)) => {
                        reap_stale(path, &raw, deadline)?;
                    }
                },
                Err(e) => return Err(e).with_context(|| format!("writing {}", path.display())),
            }
        }
    }
}

impl Drop for LaneAliasLock {
    fn drop(&mut self) {
        // Only if it still names this process — same reasoning as [`Lock`].
        if let Ok(Some(holder)) = Lock::holder(&self.path)
            && holder == std::process::id()
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// What [`reap_stale`] fails with when another process holds the claim until
/// the deadline. A type of its own so [`TaskLock::acquire`] can report it as
/// busy, the same as a live holder, and not as a failure to write.
#[derive(Debug)]
struct ReapBusy {
    claim: PathBuf,
}

impl std::fmt::Display for ReapBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "another process has held {} for too long while clearing a stale \
             lock, and may be stopped. resume or stop it, then run this again.",
            self.claim.display()
        )
    }
}

impl std::error::Error for ReapBusy {}

/// Deletes the stale lock file at `path`, whose text a waiter read as
/// `judged`, for at most one of the waiters that judged it.
///
/// A bare `remove_file` is wrong when two waiters judge the same crashed
/// holder's file stale. The first deletes it and links its own lock. The
/// second, still acting on its old read, deletes that fresh lock and links
/// its own, and both go on holding the lock. So a waiter first takes an
/// exclusive `flock` on a claim file beside the lock, reads `path` again,
/// and deletes it only if it still holds the text it judged. Only the claim
/// holder deletes, and the file cannot change while it is stale, so a waiter
/// that arrives late finds a different file and leaves it.
///
/// The claim is an operating-system lock rather than another pid file
/// because a pid-file claim has the same problem one level down: a claim a
/// crashed reaper left behind must be removed by someone, and two waiters
/// removing it can both go on to reap. The kernel drops a `flock` when its
/// holder dies, so there is nothing stale to judge. The claim file itself is
/// never deleted, since deleting it would let two waiters lock two different
/// files of one name. Only this function opens it, and it holds no content.
///
/// The critical section is one read and one unlink, so the claim is
/// normally free again within microseconds. A holder that is stopped inside
/// it, by a signal or a debugger, would hold every waiter past its own
/// deadline, so the wait ends at `deadline` with an error instead.
///
/// `true` when this call is the one that deleted the file.
fn reap_stale(path: &Path, judged: &str, deadline: std::time::Instant) -> Result<bool> {
    let mut claim_name = path.as_os_str().to_owned();
    claim_name.push(".reap");
    let claim = PathBuf::from(claim_name);
    let guard = std::fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&claim)
        .with_context(|| format!("opening {}", claim.display()))?;
    loop {
        match guard.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(ReapBusy { claim }.into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("locking {}", claim.display()));
            }
        }
    }
    let removed = std::fs::read_to_string(path).is_ok_and(|raw| raw == judged)
        && std::fs::remove_file(path).is_ok();
    // Dropping `guard` releases the claim.
    Ok(removed)
}

/// Puts `contents` at `path`, but only if nothing is there yet — `true` on
/// success, `false` if `path` was already taken.
///
/// Not `File::create_new` followed by a write: that is two syscalls, and the
/// file `create_new` makes is visible, empty, to anyone else racing the same
/// path in the gap between them. A reader who lands there — this function's
/// own caller, retrying after losing a race — reads an empty file, which
/// `Lock::holder` cannot parse a pid out of and so calls stale, and deletes
/// out from under a write that was never incomplete, only unlucky in its
/// timing. Writing the whole, already-assembled `contents` to a temp file
/// first and hard-linking that into `path` closes the gap: the link either
/// succeeds and `path` is the temp file's complete content in one atomic
/// step, or fails with nothing at `path` touched at all.
fn link_into_place(path: &Path, contents: &str) -> std::io::Result<bool> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{unique}", std::process::id()));
    std::fs::write(&tmp, contents)?;
    let linked = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// Whether the live process at `pid` is the one that recorded `recorded` as
/// its start time, rather than a later process handed the same number.
///
/// Both sides have to have an answer for the comparison to mean anything. A
/// file written before the start time was recorded has none (`recorded` is
/// empty), and a platform with no way to ask has none either. In both cases
/// the pid stands alone, as it did before.
pub(crate) fn is_same_process(pid: u32, recorded: &str) -> bool {
    match (recorded.is_empty(), started_at(pid)) {
        (false, Some(now)) => now == recorded,
        _ => true,
    }
}

/// Something about a process that a later process with the same pid cannot have.
///
/// The value is opaque to this module and only ever compared with itself, but
/// it is not private to it: the command step's wrapper script
/// (`Runs::wrapper_body` in `command_step.rs`) computes the same field in
/// shell and writes it to the run's pid file, and [`is_same_process`] compares
/// the two. Where the shell cannot (macOS), `Runs::fill_in_start_time` writes
/// this function's value into the file instead. Changing the unit or the
/// source here without changing that script makes every live command run read
/// as interrupted.
#[cfg(target_os = "linux")]
pub(crate) fn started_at(pid: u32) -> Option<String> {
    // Field 22 of /proc/<pid>/stat, in clock ticks since boot. Counted from the
    // *last* `)` rather than split from the left, because field 2 is the
    // executable name and a process is free to have a space or a bracket in it.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(19).map(str::to_string)
}

/// macOS keeps the process's start time in its BSD info, and no reuse of the
/// pid can reproduce it.
#[cfg(target_os = "macos")]
pub(crate) fn started_at(pid: u32) -> Option<String> {
    let pid = i32::try_from(pid).ok()?;
    // SAFETY: an all-zero `proc_bsdinfo` is a valid value of a plain C struct.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` is a live buffer of exactly `size` bytes, which is all the
    // kernel is told it may write.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    // Anything short of a whole struct is a failure (no such process, or not
    // ours to look at) and there is then nothing to compare.
    (written == size).then(|| format!("{}.{}", info.pbi_start_tvsec, info.pbi_start_tvusec))
}

/// No way to ask on the other Unixes, so the pid stands alone — exactly as it
/// did before.
#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
pub(crate) fn started_at(_pid: u32) -> Option<String> {
    None
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Only remove the file if it still names this process. A dispatcher
        // that hangs long enough to be judged dead by a second one has its
        // stale lock cleared and replaced out from under it — see the retry
        // in `acquire` — and this process's own eventual drop must not then
        // delete the second dispatcher's lock in turn. Best effort either
        // way: if this fails the next acquire sees a dead pid and treats the
        // file as stale anyway.
        if let Ok(Some(holder)) = Lock::holder(&self.path)
            && holder == std::process::id()
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

// `pub(crate)` for [`crate::headless::alive`], which needs the same answer on
// the platforms that have no `/proc` to read it from.
#[cfg(target_os = "linux")]
pub(crate) fn is_running(pid: u32) -> bool {
    // The same distinction `headless::alive` draws: a zombie is still in
    // `/proc` but has already stopped running, and counting it as a live
    // holder wedges the lock until something reaps it — which, under a
    // supervisor that never does, is never.
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .is_some_and(|state| state != "Z")
}

/// Off Linux the kernel is asked directly: signal `0` is delivered to nobody
/// and succeeds if the process could be signalled. `EPERM` means it exists but
/// is someone else's; only `ESRCH` means it is gone.
///
/// A zombie counts as alive, as it did under `kill -0`, where the Linux twin
/// above counts it dead. Turns are reaped, so for them it does not matter, but
/// a lock holder left a zombie by a parent that never reaps stays a holder
/// until something reaps it.
///
/// A syscall rather than the `kill` command for the reason
/// `headless::signal_group` gives: which binary answers is a property of the
/// machine.
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn is_running(pid: u32) -> bool {
    // Pid 0 is not a process: `kill(0, 0)` signals the caller's own group and
    // always succeeds, which would make every "0\n" lock file a live holder.
    // A pid beyond `i32` would wrap negative and name a group instead.
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    // SAFETY: signal 0 takes no pointers and delivers nothing.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lock file's own path, in a scratch directory of its own — standing
    /// in for [`crate::repo::Repo::lock_file`], which every real caller uses.
    fn scratch(name: &str) -> (PathBuf, crate::scratch::ScratchRoot) {
        let dir = crate::scratch::root(&format!("lock-test-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(LOCK_FILE);
        (path, dir)
    }

    /// Losing the lock to a live holder is a [`HeldBy`] naming that holder,
    /// which `spoolway dispatch` tells apart from a real error.
    #[test]
    fn a_held_lock_is_refused_with_the_holder_named() {
        let (path, dir) = scratch("held-by");
        let _held = Lock::acquire(&path, false, None).unwrap();
        let err = Lock::acquire(&path, false, None).unwrap_err();
        let held = err.downcast_ref::<HeldBy>().expect("a HeldBy error");
        assert_eq!(held.pid, std::process::id());
        assert!(err.to_string().contains("already running for this repo"));
        drop(dir);
    }

    /// The refusal does not tell the reader to delete the lock file: removing
    /// it under a running dispatcher is what lets a second one in.
    #[test]
    fn the_refusal_does_not_advise_deleting_the_lock_file() {
        let (path, dir) = scratch("no-delete-advice");
        let _held = Lock::acquire(&path, false, None).unwrap();
        let err = Lock::acquire(&path, false, None).unwrap_err();
        assert!(!err.to_string().contains("delete"), "{err}");
        drop(dir);
    }

    /// A switch changes the mode line and nothing else, so the dispatcher
    /// still holds its lock, and a switch to the mode it already has leaves
    /// the file and its modified time alone.
    #[test]
    fn switching_the_mode_rewrites_only_the_mode_line_and_only_on_a_change() {
        let (path, dir) = scratch("switch-mode");
        let lock = Lock::acquire(&path, false, Some("w1:p1")).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();

        assert!(Lock::switch_mode(&path, false).unwrap().is_none());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), stamp);

        let switch = Lock::switch_mode(&path, true).unwrap().expect("a change");
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, before.replacen("\nattended\n", "\nunattended\n", 1));
        assert_eq!(Lock::unattended(&path), Some(true));
        assert!(lock.still_held());

        switch.undo().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), stamp);
        drop(dir);
    }

    /// A lock that names another process is not this one's to edit.
    #[test]
    fn a_lock_another_process_holds_is_not_switched() {
        let (path, dir) = scratch("switch-foreign");
        std::fs::write(&path, "1\nstart\nattended\n\n").unwrap();
        assert!(Lock::switch_mode(&path, true).unwrap().is_none());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "1\nstart\nattended\n\n"
        );
        drop(dir);
    }

    /// A lock nobody touched reads as held on every pass, however many there
    /// are: a healthy dispatcher is never stopped by its own record.
    #[test]
    fn an_unchanged_lock_stays_held_across_many_checks() {
        let (path, dir) = scratch("check-unchanged");
        let lock = Lock::acquire(&path, false, None).unwrap();
        for _ in 0..200 {
            assert!(lock.still_held());
        }
        drop(dir);
    }

    /// A deleted lock file is a lost lock, not an error to ignore.
    #[test]
    fn a_deleted_lock_file_is_reported_gone() {
        let (path, dir) = scratch("check-gone");
        let lock = Lock::acquire(&path, false, None).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(!lock.still_held());
        drop(dir);
    }

    /// A file that names another process, or the same pid with another start
    /// time (a reused pid), is a lost lock, and the dispatcher's own drop
    /// leaves the new holder's file alone.
    #[test]
    fn a_lock_naming_another_process_is_reported_taken() {
        let (path, dir) = scratch("check-taken");
        let lock = Lock::acquire(&path, false, None).unwrap();
        std::fs::write(&path, "4242\n1\nattended\n\n").unwrap();
        assert!(!lock.still_held());
        let pid = std::process::id();
        std::fs::write(&path, format!("{pid}\nnot-our-start\nattended\n\n")).unwrap();
        if started_at(pid).is_some() {
            assert!(!lock.still_held());
        }
        std::fs::write(&path, "garbage").unwrap();
        assert!(!lock.still_held());
        let theirs = "4242\n1\nattended\n\n";
        std::fs::write(&path, theirs).unwrap();
        drop(lock);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
        drop(dir);
    }

    /// The log's entry for the same stop carries the pid as a field, not in
    /// its sentence.
    #[test]
    fn the_logged_stop_holds_the_pid_in_a_field() {
        let line = lost_problem(Path::new("/x/dispatch.pid")).line();
        assert!(
            line.starts_with(&format!(
                "lock.lost  v={} pid={}  dispatch.pid no longer names this dispatcher; ",
                crate::release::current(),
                std::process::id()
            )),
            "{line}"
        );
    }

    /// The stop line is the one the dispatcher is documented to print.
    #[test]
    fn the_stop_line_says_why_the_dispatcher_stops() {
        let line = lost_line(Path::new("/x/dispatch.pid"));
        assert_eq!(
            line,
            format!(
                "dispatch.pid no longer names this dispatcher (pid {}); another one holds it. \
                 stopping, so two dispatchers never work one queue.",
                std::process::id()
            )
        );
    }

    /// The property every other test here rests on: this very process, which
    /// is indisputably running, has to be reported as running. Asserted
    /// directly because when it is wrong the symptom is a *lock that silently
    /// never holds*, and the tests below then fail in a way that points at
    /// locking rather than at process detection.
    #[test]
    fn the_running_process_is_detected_as_running() {
        assert!(is_running(std::process::id()));
    }

    /// The pid in a stale lock file is eventually handed to something else, and
    /// from that moment a pid-only check says a dispatcher is running forever.
    /// Stand in for the reuse by writing this process's pid against a start
    /// time that is not this process's — which is what a reused pid looks like.
    // Not a silenced failure: the other Unixes have no `started_at` (it is
    // `None` there), so `Lock::holder` falls back to the pid alone and a reused
    // pid still reads as a holder.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_pid_reused_by_another_process_is_not_a_holder() {
        let (path, _guard) = scratch("reused");

        std::fs::write(&path, format!("{}\nnot-this-process\n", std::process::id())).unwrap();
        assert_eq!(Lock::holder(&path).unwrap(), None);
        // And so the lock is takeable, rather than wedged until someone finds
        // the file and deletes it.
        assert!(Lock::acquire(&path, false, None).is_ok());
    }

    /// Written by a version that recorded only the pid, or on a platform with
    /// no way to ask for a start time. The pid alone still has to be honoured.
    #[test]
    fn a_lock_file_with_no_start_time_still_names_its_holder() {
        let (path, _guard) = scratch("pid-only");

        std::fs::write(&path, format!("{}\n", std::process::id())).unwrap();
        assert_eq!(Lock::holder(&path).unwrap(), Some(std::process::id()));
    }

    #[test]
    fn a_start_time_is_stable_and_tells_this_process_from_its_pid() {
        // Nothing to compare against on a platform that cannot answer, but the
        // call still has to be harmless there.
        if let Some(first) = started_at(std::process::id()) {
            assert!(!first.is_empty());
            assert_eq!(
                started_at(std::process::id()).as_deref(),
                Some(first.as_str())
            );
        }
    }

    #[test]
    fn a_second_acquire_is_refused_while_the_first_is_held() {
        let (path, _guard) = scratch("held");
        let _first = Lock::acquire(&path, false, None).unwrap();
        assert!(Lock::acquire(&path, false, None).is_err());
    }

    #[test]
    fn the_lock_is_released_on_drop() {
        let (path, _guard) = scratch("drop");
        {
            let _lock = Lock::acquire(&path, false, None).unwrap();
            assert!(Lock::holder(&path).unwrap().is_some());
        }
        assert!(Lock::holder(&path).unwrap().is_none());
        Lock::acquire(&path, false, None).unwrap();
    }

    /// The run's mode is what a lane's own `spoolway report` reads to decide
    /// whether a block parks or resumes, so it has to survive the trip through
    /// the file — and has to stop being an answer the moment the run is over.
    #[test]
    fn the_lock_carries_the_runs_mode_and_only_while_the_run_is_live() {
        let (path, _guard) = scratch("mode");
        {
            let _lock = Lock::acquire(&path, true, None).unwrap();
            assert_eq!(Lock::unattended(&path), Some(true));
        }
        // Released: there is no run to have a mode, so the project's own
        // setting is what speaks.
        assert_eq!(Lock::unattended(&path), None);

        let _attended = Lock::acquire(&path, false, None).unwrap();
        assert_eq!(Lock::unattended(&path), Some(false));
    }

    /// A lock written before the third line existed still names its holder, and
    /// simply has nothing to say about the mode.
    #[test]
    fn a_lock_file_with_no_mode_line_is_still_a_holder() {
        let (path, _guard) = scratch("pid-and-time-only");

        let pid = std::process::id();
        std::fs::write(
            &path,
            format!("{pid}\n{}\n", started_at(pid).unwrap_or_default()),
        )
        .unwrap();
        assert_eq!(Lock::holder(&path).unwrap(), Some(pid));
        assert_eq!(Lock::unattended(&path), None);
    }

    /// Both shapes a fourth line can take are still a live holder, whether
    /// or not there is a pane to go with it: a three-line file written by a
    /// binary before this task, and a four-line one written by this one with
    /// nothing to record — headless, or a test.
    #[test]
    fn a_lock_file_with_no_pane_still_names_its_holder_either_shape() {
        let pid = std::process::id();
        let started = started_at(pid).unwrap_or_default();

        let (three_lines, _guard) = scratch("pane-three-lines");
        std::fs::write(&three_lines, format!("{pid}\n{started}\nattended\n")).unwrap();
        assert_eq!(Lock::holder(&three_lines).unwrap(), Some(pid));

        let (four_lines_blank, _guard2) = scratch("pane-four-lines-blank");
        std::fs::write(&four_lines_blank, format!("{pid}\n{started}\nattended\n\n")).unwrap();
        assert_eq!(Lock::holder(&four_lines_blank).unwrap(), Some(pid));
    }

    /// The bug this task closes: `holder()` then a plain `write` left a
    /// window between the check and the write that a second caller could
    /// land in and take the lock right alongside the first. Real OS threads
    /// exercise the same `hard_link` two dispatcher processes racing the same
    /// lock file would — the atomicity `link_into_place` relies on is the
    /// kernel's, not anything specific to being a separate process — so this
    /// is a faithful stand-in for two dispatchers starting at once.
    #[test]
    fn two_contenders_for_one_lock_leave_exactly_one_holder() {
        let (path, _guard) = scratch("contend");
        let contenders = 8;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(contenders));
        let handles: Vec<_> = (0..contenders)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    Lock::acquire(&path, false, None)
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "exactly one of the racing acquires should win the lock"
        );
    }

    #[test]
    fn a_lock_file_from_a_dead_process_is_stale() {
        let (path, _guard) = scratch("stale");
        // Pid 0 is never a live user process, so this stands in for the file a
        // crashed dispatcher leaves behind.
        std::fs::write(&path, "0\n").unwrap();
        assert!(Lock::holder(&path).unwrap().is_none());
        Lock::acquire(&path, false, None).unwrap();
    }

    /// The per-task lock releases on drop, and a second acquire then
    /// succeeds — the read-modify-write it guards is short, and one held
    /// forever would wedge every pass and every `spoolway report` for that
    /// task.
    #[test]
    fn a_task_lock_is_taken_then_released_on_drop() {
        let (path, _guard) = scratch("task-lock");
        let path = path.with_file_name("demo.lock");
        {
            let _held = TaskLock::acquire(&path).unwrap();
            assert!(Lock::holder(&path).unwrap().is_some());
        }
        assert!(Lock::holder(&path).unwrap().is_none());
        // And re-takeable.
        let _again = TaskLock::acquire(&path).unwrap();
    }

    /// A task lock file a crashed holder left behind names a dead pid, so
    /// [`Lock::holder`] reads it as stale and the next acquire reaps it
    /// rather than waiting the whole [`TaskLock::WAIT`] out.
    #[test]
    fn a_stale_task_lock_is_reaped_at_once() {
        let (path, _guard) = scratch("task-lock-stale");
        let path = path.with_file_name("demo.lock");
        std::fs::write(&path, "0\n").unwrap();
        let started = std::time::Instant::now();
        let _lock = TaskLock::acquire(&path).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a dead holder is cleared immediately, not waited out"
        );
    }

    /// An edit lock a crashed `config set` left behind names a dead pid, so
    /// the next call reaps it and saves rather than waiting or refusing.
    #[test]
    fn a_stale_edit_lock_does_not_stop_the_next_edit() {
        let (path, _guard) = scratch("edit-lock-stale");
        let path = path.with_file_name("edit.lock");
        std::fs::write(&path, "0\n").unwrap();
        let started = std::time::Instant::now();
        let _lock = EditLock::acquire(&path).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a dead holder is cleared immediately, not waited out"
        );
    }

    /// Rounds each group of [`stale_lock_has_one_taker`] runs, and how many
    /// groups run at once, each on a lock file of its own. The blind removal
    /// this guards against double-held a lock in about one round in four, so
    /// fifty rounds of four waiters fail it in every run, where fifteen in a
    /// row let a lock type slip through one run in four. Groups run side by
    /// side because a round waits on the lock's own poll interval (50ms for
    /// the publish lock), so fifty rounds in a row would take seconds.
    const ROUNDS: usize = 5;
    const GROUPS: usize = 10;

    /// Four waiters find the same crashed holder's lock file and each tries to
    /// take over. However many judge it stale, only one may hold the lock at a
    /// time: `acquire` is run on fresh crashed locks for `ROUNDS` rounds in
    /// each of `GROUPS` groups, and the number of holders inside the lock at
    /// once is counted.
    fn stale_lock_has_one_taker<T: Send + 'static>(
        name: &str,
        file: &str,
        acquire: impl Fn(&Path) -> Result<T> + Send + Sync + 'static,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

        let (path, _guard) = scratch(name);
        let dir = path.parent().unwrap().to_path_buf();
        let acquire = Arc::new(acquire);
        let overlaps = Arc::new(AtomicUsize::new(0));
        let groups: Vec<_> = (0..GROUPS)
            .map(|group| {
                let path = dir.join(format!("group-{group}")).join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let (acquire, overlaps) = (acquire.clone(), overlaps.clone());
                std::thread::spawn(move || {
                    let waiters = 4;
                    for _ in 0..ROUNDS {
                        let _ = std::fs::remove_file(&path);
                        // Pid 0 is never a live process: the file a crashed
                        // holder leaves.
                        std::fs::write(&path, "0\n").unwrap();
                        // And a claim file left beside it by an earlier
                        // reaper that crashed, which must not matter.
                        let mut claim = path.as_os_str().to_owned();
                        claim.push(".reap");
                        std::fs::write(claim, "0\n").unwrap();
                        let inside = Arc::new(AtomicUsize::new(0));
                        let barrier = Arc::new(std::sync::Barrier::new(waiters));
                        let handles: Vec<_> = (0..waiters)
                            .map(|_| {
                                let (path, acquire) = (path.clone(), acquire.clone());
                                let (inside, overlaps) = (inside.clone(), overlaps.clone());
                                let barrier = barrier.clone();
                                std::thread::spawn(move || {
                                    barrier.wait();
                                    if let Ok(held) = acquire(&path) {
                                        if inside.fetch_add(1, SeqCst) > 0 {
                                            overlaps.fetch_add(1, SeqCst);
                                        }
                                        std::thread::sleep(Duration::from_millis(2));
                                        inside.fetch_sub(1, SeqCst);
                                        drop(held);
                                    }
                                })
                            })
                            .collect();
                        for handle in handles {
                            handle.join().unwrap();
                        }
                    }
                })
            })
            .collect();
        for group in groups {
            group.join().unwrap();
        }
        assert_eq!(
            overlaps.load(SeqCst),
            0,
            "two waiters held the lock at the same moment after judging one crashed holder's file stale"
        );
    }

    /// A waiter whose read of a stale file is out of date, because another
    /// waiter has since linked a live lock, must leave that lock in place.
    #[test]
    fn a_late_reaper_leaves_a_live_holders_lock_in_place() {
        let (path, _dir) = scratch("late-reaper");
        let held = Lock::acquire(&path, false, None).unwrap();
        reap_stale(&path, "0\n", std::time::Instant::now() + REAP_WAIT).unwrap();
        assert!(held.still_held());
        assert_eq!(Lock::holder(&path).unwrap(), Some(std::process::id()));
    }

    /// A reaper stopped while it holds the claim must not hold a waiter past
    /// its deadline: the waiter gets an error that says so, in time.
    #[test]
    fn a_stopped_reaper_does_not_hold_a_waiter_past_its_deadline() {
        let (path, _dir) = scratch("stopped-reaper");
        std::fs::write(&path, "0\n").unwrap();
        let mut claim = path.as_os_str().to_owned();
        claim.push(".reap");
        let stopped = std::fs::File::create(claim).unwrap();
        stopped.lock().unwrap();
        let started = std::time::Instant::now();
        let err = reap_stale(&path, "0\n", started + Duration::from_millis(100)).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(err.to_string().contains("may be stopped"), "{err}");
        assert!(
            path.exists(),
            "a waiter that never got the claim deleted the lock"
        );
    }

    /// A task lock whose stale file is blocked by a stopped reaper reaches the
    /// caller as [`TaskLockHeld`], which the job and queue callers tell apart
    /// from a lock that could not be written.
    #[test]
    fn a_stopped_reaper_reaches_task_lock_callers_as_busy() {
        let (path, _dir) = scratch("stopped-reaper-busy");
        let path = path.with_file_name("task.lock");
        std::fs::write(&path, "0\n").unwrap();
        let mut claim = path.as_os_str().to_owned();
        claim.push(".reap");
        let stopped = std::fs::File::create(claim).unwrap();
        stopped.lock().unwrap();
        let err = TaskLock::acquire(&path).err().expect("the claim is held");
        assert!(err.downcast_ref::<TaskLockHeld>().is_some(), "{err}");
    }

    /// A claim file a reaper that crashed left behind, with whatever stray
    /// text, must not stop the very next acquire from taking over the stale
    /// lock.
    #[test]
    fn a_crashed_reapers_claim_does_not_wedge_the_lock() {
        let (path, _dir) = scratch("dead-claim");
        std::fs::write(&path, "0\n").unwrap();
        std::fs::write(path.with_file_name("dispatch.pid.reap"), "0\n").unwrap();
        Lock::acquire(&path, false, None)
            .expect("a dead reaper's claim kept the stale lock in place");
    }

    /// However many waiters judge a crashed dispatcher's lock stale, at most one holds it.
    #[test]
    fn a_crashed_dispatchers_lock_is_taken_over_by_only_one_waiter() {
        stale_lock_has_one_taker("stale-race-lock", LOCK_FILE, |p| {
            Lock::acquire(p, false, None)
        });
    }

    /// However many waiters judge a crashed task lock stale, at most one holds it.
    #[test]
    fn a_crashed_task_lock_is_taken_over_by_only_one_waiter() {
        stale_lock_has_one_taker("stale-race-task", "demo.lock", TaskLock::acquire);
    }

    /// However many waiters judge a crashed ledger lock stale, at most one holds it.
    #[test]
    fn a_crashed_ledger_lock_is_taken_over_by_only_one_waiter() {
        stale_lock_has_one_taker("stale-race-ledger", "ledger.lock", |p| {
            LedgerLock::acquire(p)
        });
    }

    /// However many waiters judge a crashed publish lock stale, at most one holds it.
    #[test]
    fn a_crashed_publish_lock_is_taken_over_by_only_one_waiter() {
        stale_lock_has_one_taker("stale-race-publish", "publish.lock", |p| {
            PublishLock::acquire(p)
        });
    }

    /// However many waiters judge a crashed archive index lock stale, at most one holds it.
    #[test]
    fn a_crashed_archive_index_lock_is_taken_over_by_only_one_waiter() {
        stale_lock_has_one_taker("stale-race-archive", "index.lock", |p| {
            ArchiveIndexLock::acquire(p, ArchiveIndexLock::READ_WAIT)
        });
    }

    /// However many waiters judge a crashed workspace lock stale, at most one holds it.
    #[test]
    fn a_crashed_workspace_lock_is_taken_over_by_only_one_waiter() {
        stale_lock_has_one_taker("stale-race-workspace", "workspace.lock", |p| {
            WorkspaceLock::acquire(p)
        });
    }

    /// However many waiters judge a crashed edit lock stale, at most one holds it.
    #[test]
    fn a_crashed_edit_lock_is_taken_over_by_only_one_waiter() {
        stale_lock_has_one_taker("stale-race-edit", "edit.lock", EditLock::acquire);
    }

    /// However many waiters judge a crashed lane alias lock stale, at most one holds it.
    #[test]
    fn a_crashed_lane_alias_lock_is_taken_over_by_only_one_waiter() {
        stale_lock_has_one_taker("stale-race-alias", "alias.lock", |p| {
            LaneAliasLock::acquire(p)
        });
    }
}
