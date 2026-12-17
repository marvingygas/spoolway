//! Running a plain command as a pipeline step.
//!
//! A `kind: command` step is the pipeline's way of saying "and then run this",
//! where *this* is any command line: a build, a test suite, a deploy script, a
//! benchmark. No model, no prompt, no worker slot.
//!
//! ## A run is a process, watched across passes
//!
//! The same shape [`crate::headless`] gives a lane, and for the same reason: a
//! dispatch pass is a short reconciliation over the whole queue, so a command
//! that takes four minutes cannot be something a pass waits on — every other
//! task in the project would wait with it. So a run is spawned detached, and
//! each later pass asks
//! the same two questions about it that it asks of a lane: is it still going,
//! and what did it end with.
//!
//! Both answers are files. The wrapper shell writes its own pid before starting
//! the command and the command's exit code after it, which makes liveness a
//! question about the filesystem rather than about a child this process would
//! have to have stayed alive to hold.
//!
//! ## Nothing confines it
//!
//! Nothing confines an agent lane either, since the sandbox was retired — but
//! the distinction is still worth stating. It is written by a person, in a file
//! only people write, and it runs with the privileges of whoever started the
//! dispatcher: a Makefile target, not a lane. Nothing routes it through
//! `spoolway report` at all, so a `run:` line is trusted with what a lane is
//! not.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

/// Where a run's pid, exit code and log live, under the project's home
/// directory — see [`crate::repo::Repo::commands_dir`].
pub(crate) const RUN_DIR: &str = "commands";

/// What a command step's run is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// Nothing has been started for this task and step.
    Fresh,
    /// Spawned, and still going.
    Running,
    /// Over, with this exit code. Anything but zero is a failure, which is the
    /// shell's own convention and the only one a `run:` line can be written
    /// against.
    Exited(i32),
    /// Gone without leaving an exit code, so there is no verdict to route on.
    ///
    /// The wrapper writes its code from a trap on `EXIT`, which fires however
    /// the command itself ends — a crash, a `kill`, a script calling `exit`.
    /// Getting here means the wrapper never ran that trap. That happens when
    /// the whole process group takes a `SIGKILL`, when the machine goes down
    /// under it, and on purpose when the wrapper catches `HUP`, `INT` or
    /// `TERM` and exits without the trap, so a shell whose `sh` runs the trap
    /// on a signal cannot write `0` for a run that was killed. `TERM` is what
    /// `stop` sends first; `HUP` and `INT` come from a closed pane or a
    /// Ctrl-C.
    ///
    /// The exception is `TERM` reaching a wrapper whose command has already
    /// started and finished with `0`: that code is real and is still
    /// written. The wrapper cannot tell why the `TERM` came, so the same
    /// holds for a `TERM` sent to the whole group from outside, such as a
    /// machine shutdown, when the command catches it and exits `0`. A stop
    /// by [`Runs::stop`] never takes the exception. `HUP` and `INT` have none.
    ///
    /// None of these is the command's verdict, and reading them as one is expensive.
    /// A dispatcher stopping at its output ceiling kills in-flight commands
    /// before it releases their worktrees; every one of those used to surface
    /// as `Exited(1)`, which routed the task down its `on_fail` edge. Three
    /// lanes bounced that way in one run over suites whose own logs recorded
    /// nothing failing, and one of them cost seven agent turns.
    Interrupted,
}

/// Runs owned by one project.
#[derive(Debug, Clone)]
pub struct Runs {
    dir: PathBuf,
    /// The pid and exit file protocol itself — see
    /// [`crate::runfiles::RunFiles`], shared with [`crate::headless::Headless`]
    /// which tracks a lane's turn the same way under its own directory.
    files: crate::runfiles::RunFiles,
}

/// A run being stopped in place, which reads as running until this is
/// dropped — see [`Runs::stop_in_place`].
#[must_use = "the run reads as stopped the moment this is dropped"]
pub struct Stopping {
    path: PathBuf,
}

impl Drop for Stopping {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Runs {
    /// `dir` is where a run's pid, exit code and log live —
    /// [`crate::repo::Repo::commands_dir`] for every real caller.
    pub fn new(dir: &Path) -> Runs {
        Runs {
            dir: dir.to_path_buf(),
            files: crate::runfiles::RunFiles::new(dir.to_path_buf()),
        }
    }

    /// What a run is addressed by afterwards: `<task> · <step>`, the same
    /// shape a lane name has, so a person reading the project's own
    /// `commands/` sees the names they already know from `headless/`.
    ///
    /// `task` is the numbered id, never a routine's name: a routine's copies
    /// share a lane name, and a new copy must not read the pid and exit files
    /// an earlier one left. See [`crate::mux::run_key`].
    pub fn key(step: &str, task: &str) -> String {
        crate::mux::run_key(step, task)
    }

    /// Which of `peers` holds a `serial: true` step right now: the first
    /// whose own run of `step` is still going, or `None` when the step is
    /// free.
    ///
    /// Asked of the run files, never of where a peer's task is: a
    /// `background: true` run's task has walked on to a later step while its
    /// run still holds this one. And asked fresh, not off a pass's one
    /// directory read, so a run started earlier in the same pass —
    /// [`Runs::start`] and a paned run alike wait for the wrapper's pid
    /// before answering — already holds the step for the next task the pass
    /// reaches. An exited or interrupted run holds nothing.
    ///
    /// `peers` are the other tasks in the project, on any pipeline: a key
    /// names no pipeline, so the hold is per step id across all of them. One
    /// pipeline marking the id `serial: true` is enough to hold it in every
    /// pipeline, marked or not. See [`crate::pipeline::Pipelines::serial_peers`].
    pub fn serial_holder<'a>(
        &self,
        step: &str,
        peers: impl IntoIterator<Item = &'a str>,
    ) -> Option<&'a str> {
        peers
            .into_iter()
            .find(|peer| self.state(&Runs::key(step, peer)) == RunState::Running)
    }

    /// Everything the command wrote, both streams, kept after the run is
    /// forgotten — for a background run it is the *only*
    /// account of what happened, since nothing routes on its outcome.
    pub fn log_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.log"))
    }

    /// The run before this one, kept so a step that comes back round does not
    /// destroy the account of why it came back.
    ///
    /// A step whose `on_fail` routes to a lane and back — `gate` failing into
    /// `e2e`, most often — used to overwrite its own log the moment it ran
    /// again, so by the time anyone read it the only output on disk was from
    /// the attempt they were not asking about. One generation back is the
    /// whole of what this keeps: it answers "why did the last one fail" and
    /// costs one file per key, where keeping every run would grow without a
    /// bound and need sweeping.
    pub fn prev_log_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.prev.log"))
    }

    fn pid_path(&self, key: &str) -> PathBuf {
        self.files.pid_path(key)
    }

    /// The wrapper a paned run executes — see [`Runs::script_for_pane`].
    fn script_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.sh"))
    }

    /// Where the pane a run landed in is recorded, if it landed in one at
    /// all — see [`Runs::record_pane`].
    fn pane_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.pane"))
    }

    /// Where the process stopping a run in place says so, for as long as it
    /// lives — see [`Runs::stop_in_place`].
    fn stopping_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.stopping"))
    }

    /// Whether a live process is stopping this run in place. The record names
    /// that process by pid and start time, as a pid file does, so one left
    /// behind by a process that died reads as nothing.
    fn being_stopped(&self, key: &str) -> bool {
        crate::runfiles::read_run_at(&self.stopping_path(key)).is_some_and(|(pid, recorded)| {
            crate::headless::alive(pid) && crate::lock::is_same_process(pid, &recorded)
        })
    }

    /// Written by the wrapper as its last act, so its presence means the run is
    /// over however the command ended. It is also what makes liveness safe
    /// against pid reuse: a recycled pid would read as alive, but a finished run
    /// has already said otherwise here.
    fn exit_path(&self, key: &str) -> PathBuf {
        self.files.exit_path(key)
    }

    pub fn state(&self, key: &str) -> RunState {
        if self.being_stopped(key) {
            return RunState::Running;
        }
        if let Some(code) = self.files.read_exit_code(key) {
            return RunState::Exited(code);
        }
        match self.files.read_run(key) {
            None => RunState::Fresh,
            Some((pid, _)) if !crate::headless::alive(pid) => self.what_a_dead_wrapper_left(key),
            // Alive, but not the process that wrote the file: the number was
            // reused after the wrapper was gone, so this run is over.
            Some((pid, recorded)) if !crate::lock::is_same_process(pid, &recorded) => {
                self.what_a_dead_wrapper_left(key)
            }
            Some(_) => RunState::Running,
        }
    }

    /// Read the exit file a second time, now that the wrapper is known to be
    /// gone, and only call the run interrupted if it is still not there.
    ///
    /// The two reads above are two separate moments, and the run goes on
    /// living between them. The wrapper writes its code and *then* dies — the
    /// trap fires before the shell is gone — so a wrapper that has died has
    /// already written whatever it was going to write. A single read that
    /// arrived a moment too early therefore proves nothing on its own: the
    /// code can land, and the process go away, entirely inside the gap
    /// between the read of the exit file and the read of `/proc`, which is
    /// what a loaded machine widens. `a_kept_log_is_not_mistaken_for_a_run`
    /// caught exactly that, reading `Interrupted` off a run that had exited
    /// 0, and the cost in the product is worse than a red test: the dispatcher
    /// answers `Interrupted` by forgetting the run and starting the command
    /// over — so a command step that had passed was silently re-run, and its
    /// log rolled aside, at random and only under load.
    ///
    /// Re-reading settles it, because after death the file no longer changes.
    /// Nothing there still means what it always meant: killed, or the machine
    /// went down under it, with no code to route on — which is a different
    /// thing from a code that says the command failed. See
    /// [`RunState::Interrupted`].
    fn what_a_dead_wrapper_left(&self, key: &str) -> RunState {
        match self.files.read_exit_code(key) {
            Some(code) => RunState::Exited(code),
            None => RunState::Interrupted,
        }
    }

    /// How long this run has been going, or `None` if it never started.
    ///
    /// Read off the pid file's own timestamp rather than kept in a record: the
    /// wrapper writes that file as its first act, so the filesystem already
    /// knows when the run began and there is no second place for it to
    /// disagree. It has to be on disk at all because a dispatch pass is its own
    /// process — anything held in memory would not survive to the pass that
    /// needs it.
    pub fn elapsed(&self, key: &str) -> Option<Duration> {
        let started = std::fs::metadata(self.pid_path(key))
            .ok()?
            .modified()
            .ok()?;
        // A clock that went backwards is not evidence that a run has overrun.
        Some(started.elapsed().unwrap_or(Duration::ZERO))
    }

    /// A gap between two dispatch passes longer than this is read as the
    /// machine having been asleep, not as a slow pass. Passes run at most a
    /// minute apart while the dispatcher is awake (see
    /// `dispatch::BUSY_POLL_CEILING`), so two minutes leaves a slow pass
    /// room and still catches any suspend worth the name.
    const SLEEP_GAP: Duration = Duration::from_secs(120);

    /// Where the time a run spent with the dispatcher not running is kept, in
    /// whole seconds. [`Runs::forget`] and [`Runs::prepare`] clear it, so a
    /// later run of the same key starts with none.
    fn slept_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.slept"))
    }

    fn slept(&self, key: &str) -> Duration {
        let text = std::fs::read_to_string(self.slept_path(key)).unwrap_or_default();
        Duration::from_secs(text.trim().parse().unwrap_or(0))
    }

    /// Mark the start of a dispatch pass, and set aside any gap since the end
    /// of the one before it as time no run was watched.
    ///
    /// The time of the last pass is the modification time of `record`, which
    /// must not be inside this directory: `spoolway dispatch` watches it to
    /// wake its wait the moment a run ends, so a file written here at every
    /// pass would end each wait at once and the passes would run back to back.
    /// [`crate::repo::Repo::last_pass_record`] is the one real callers use.
    ///
    /// A laptop that sleeps while a command runs wakes to a pid file that
    /// looks hours old, and [`Runs::elapsed`] would read a healthy run as past
    /// its `timeout:`. Only a gap *between* passes is set aside, never time
    /// inside one: [`Runs::end_pass`] refreshes the record without crediting
    /// anything, so a slow pass is not read as a gap by the next one. Only up
    /// to the run's own age is credited, so a run that started after the last
    /// pass gets nothing for the part before it. A hung command still times
    /// out: passes ten seconds apart never open a gap.
    ///
    /// Nothing is credited when the record could not be refreshed. Its time
    /// would stay old, every later pass would read a growing gap, and no
    /// command would ever be stopped, which is worse than the sleep this
    /// exists for.
    pub fn begin_pass(&self, record: &Path) {
        let last = std::fs::metadata(record)
            .ok()
            .and_then(|meta| meta.modified().ok());
        if refresh(record).is_err() {
            return;
        }
        let Some(last) = last else { return };
        let Ok(gap) = last.elapsed() else { return };
        if gap <= Self::SLEEP_GAP {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "pid") {
                continue;
            }
            let Some(key) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else {
                continue;
            };
            let Some(age) = self.elapsed(&key) else {
                continue;
            };
            let credit = self.slept(&key) + gap.min(age);
            let _ = std::fs::write(self.slept_path(&key), credit.as_secs().to_string());
        }
    }

    /// Mark the end of a dispatch pass: the record's time moves to now and
    /// nothing is credited. See [`Runs::begin_pass`].
    pub fn end_pass(&self, record: &Path) {
        let _ = refresh(record);
    }

    /// Remove the record of time slept. A file already gone is the answer
    /// wanted; any other failure is an error, because a leftover would credit
    /// the next run of this key with time it never slept.
    fn clear_slept(&self, key: &str) -> Result<()> {
        match std::fs::remove_file(self.slept_path(key)) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                Err(err).with_context(|| format!("removing {}", self.slept_path(key).display()))
            }
            _ => Ok(()),
        }
    }

    /// How long this run has been going while the dispatcher was awake: its
    /// [`Runs::elapsed`] less the gaps [`Runs::begin_pass`] set aside. This is
    /// the age a step's `timeout:` is read against.
    pub fn awake_for(&self, key: &str) -> Option<Duration> {
        Some(self.elapsed(key)?.saturating_sub(self.slept(key)))
    }

    /// When this run started, as the pid file's timestamp, or the exit file's
    /// when only that is left. `None` if neither is on disk.
    fn started_at(&self, key: &str) -> Option<std::time::SystemTime> {
        let modified = |path: PathBuf| std::fs::metadata(path).ok()?.modified().ok();
        modified(self.pid_path(key)).or_else(|| modified(self.exit_path(key)))
    }

    /// A name for this run that no other run of the same key shares: the key
    /// and the nanosecond its pid file was written. The ledger line banked
    /// for the run carries it, so a result read again on a later pass is
    /// recognised instead of banked twice. Runs of one key start at least a
    /// pass apart, so nanoseconds never collide; `0` stands for a run whose
    /// files are already gone.
    pub fn run_id(&self, key: &str) -> String {
        let nanos = self
            .started_at(key)
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_nanos());
        format!("{key}@{nanos}")
    }

    /// How long a finished run took, from its pid file to its exit file.
    ///
    /// The wrapper writes the first as its opening act and the second as its
    /// last, so the two timestamps bracket the command. Zero when the run has
    /// no exit file: a run that vanished or was stopped has no moment its
    /// command ended at, and a guess would bank the time a machine spent
    /// switched off.
    pub fn wall(&self, key: &str) -> Duration {
        let end = std::fs::metadata(self.exit_path(key))
            .ok()
            .and_then(|meta| meta.modified().ok());
        match (self.started_at(key), end) {
            (Some(start), Some(end)) => end.duration_since(start).unwrap_or(Duration::ZERO),
            _ => Duration::ZERO,
        }
    }

    /// The wrapper's own pid, which is the process group everything the
    /// command started belongs to.
    pub fn read_pid(&self, key: &str) -> Option<u32> {
        self.files.read_pid(key)
    }

    /// Clear the way for a fresh run: make room for it, drop whatever a
    /// previous arrival at this step left behind, and roll its log aside.
    ///
    /// Shared by [`Runs::start`] and [`Runs::script_for_pane`] — same pid
    /// file, same exit trap, same roll-aside either way, and differing only
    /// in where the command's output ends up.
    fn prepare(&self, key: &str) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        // A stale exit code from an earlier arrival at this step would make the
        // run about to start look finished before it had written a line. The
        // `?` is the point: a run that cannot be given a clean slate must not
        // be spawned into a dirty one, because the code it would be read by is
        // the one the last arrival left.
        self.files.clear(key)?;
        self.clear_slept(key)?;
        // Rolled aside rather than deleted — see [`Runs::prev_log_path`]. The
        // rename also leaves no log at `log_path`, which is what the wrapper's
        // `>>` append below needs: a fresh run must not open onto the tail of
        // the last one.
        self.roll_log_aside(key);
        // Created here, before anything is spawned, rather than left for the
        // wrapper's own `>>` redirect to bring into existence: a wrapper that
        // never got as far as running at all — no `sh` on PATH, a backend
        // that dropped the script on the floor — used to leave no file behind,
        // so [`Runs::await_started`]'s error named a path that did not exist.
        std::fs::File::create(self.log_path(key))
            .with_context(|| format!("creating {}", self.log_path(key).display()))?;
        Ok(())
    }

    /// Move the last run's log out of the way.
    ///
    /// One `rename` is enough: a file renames whoever has it open, and the
    /// wrapper closes its own log the moment the group behind the pipe ends,
    /// so nothing is still writing to `from` by the time a fresh `start` or
    /// `script_for_pane` gets here. Silent about a failure — including no log
    /// to roll aside at all, the first arrival at this step — because nothing
    /// downstream needs the old log to have moved; `prev_log_path` reading
    /// stale or absent is exactly the answer a caller with no prior run gets.
    fn roll_log_aside(&self, key: &str) {
        let from = self.log_path(key);
        let to = self.prev_log_path(key);
        let _ = std::fs::rename(&from, &to);
    }

    /// The pid write, the environment, the `run:` line itself, and the exit
    /// report every wrapper closes with — shared by [`Runs::start`]'s
    /// detached wrapper and [`Runs::script_for_pane`]'s piped one.
    fn wrapper_body(&self, key: &str, run: &str, env: &BTreeMap<String, String>) -> String {
        let exit_path = crate::platform::quote(&self.exit_path(key).display().to_string());
        let mut body = String::new();
        // Set before anything else, so no stop can land while the EXIT trap
        // below exists and this one does not. A signal that ends the wrapper
        // leaves no code on `HUP` and `INT`, and on `TERM` unless the
        // exception below applies. dash dies on a signal without running the
        // EXIT trap, so a stopped run reads as interrupted; macOS's `sh` is
        // bash, which does run the trap and writes `0` — a run that `stop`
        // killed would read as one that passed. Clearing the trap and exiting
        // here makes the two agree.
        //
        // The exception is `TERM` arriving after the command has started and
        // finished with `0`: `$?` in the trap is then the status of the
        // command the shell had been waiting for, and its code is real.
        // Discarding it ran the command a second time. The "started" test is
        // a line the command's own shell appends to the pid file (see
        // below), because `$?` alone cannot tell a command that finished
        // from a `TERM` that landed while the wrapper was still setting up:
        // every builtin there leaves `0`, and the step would route on_pass
        // for a command that never ran.
        //
        // A stop never takes the exception: `stop` removes the pid file
        // before it signals, and `stop_in_place` rewrites it without the
        // mark, so a run being stopped finds no mark to read — whatever
        // status a command that caught `TERM` itself exits with.
        // The wrapper cannot tell a stop from any other `TERM`, though. A
        // `TERM` sent to the whole group from outside — a machine shutdown,
        // a container stop, `kill -TERM -<pgid>` — reaches a command that
        // catches it and exits `0` while the pid file is still there, and
        // that `0` is kept. `HUP` and `INT` never take the exception: they
        // arrive with a closed pane or a Ctrl-C, which reach the command
        // too, and a command that catches them and exits `0` was cut short,
        // not finished.
        let pid_path = crate::platform::quote(&self.pid_path(key).display().to_string());
        body.push_str(&format!(
            "__spoolway_pid={pid_path}\n\
             trap '[ \"$?\" = 0 ] && grep -qx started \"$__spoolway_pid\" \
             && exit 0; trap - EXIT; exit 143' TERM\n\
             trap 'trap - EXIT; exit 143' HUP INT\n"
        ));
        // The wrapper's start time goes on the file's second line, so a pid
        // file that outlives a reboot cannot be mistaken for whatever process
        // now holds the number (see `lock::is_same_process`). The time is
        // worked out *before* the file is opened and both lines go in one
        // `printf`: a redirect opened first would show a reader the pid alone
        // while `sed` still ran, and that reader would take the file for one
        // from an older binary. Field 22 of `/proc/$$/stat` is counted from
        // the last `)` as `lock::started_at` does; where there is no `/proc`
        // the time is empty here, and [`Runs::fill_in_start_time`] writes it
        // once the pid file has been seen.
        body.push_str(&format!(
            "__spoolway_t=$(sed 's/^.*) //' /proc/$$/stat 2>/dev/null | cut -d' ' -f20)\n\
             printf '%s\\n%s\\n' \"$$\" \"$__spoolway_t\" >{pid_path}\n"
        ));
        // The exit code is written from a trap rather than by a line after
        // the command, because `run: ./deploy.sh || exit 1` — or anything
        // else that ends the shell itself — would never reach that line, and
        // the run would read as one that died without a code. The trap fires
        // on every way out. The path goes through a variable so the two
        // quoting styles never have to nest.
        body.push_str(&format!(
            "__spoolway_exit={exit_path}\ntrap 'echo $? >\"$__spoolway_exit\"' EXIT\n"
        ));
        if !env.is_empty() {
            body.push_str(&crate::platform::env_export(env));
            body.push('\n');
        }
        // The line runs in a child shell, not in the wrapper itself. A line
        // that starts with `exec` replaces whatever shell it runs in, and if
        // that were the wrapper the trap above would go with it: no exit code
        // would ever be written, and the step would read as interrupted and
        // run again forever. The child inherits the environment exported
        // above and the wrapper's process group, so `stop` still reaches it,
        // and the wrapper's own status — what the trap records — is the
        // child's.
        //
        // The child's first act is to append `started` to the pid file, which
        // is what the `TERM` trap above looks for. It is the child that writes it,
        // so the mark exists only once the command has really been forked. It
        // appends only to a pid file that is still there, because `stop`
        // removes the file and a late append would put a pid file back for a
        // run that is already over. An `if` rather than `&&`, so the line
        // leaves `$?` at `0` for the `run:` line that follows it.
        let started = format!("if [ -e {pid_path} ]; then echo started >>{pid_path}; fi\n{run}");
        body.push_str(&format!("sh -c {}\n", crate::platform::quote(&started)));
        body
    }

    /// Spawn the command, detached, and return once its wrapper has said where
    /// it is.
    pub fn start(
        &self,
        key: &str,
        run: &str,
        cwd: &Path,
        env: &BTreeMap<String, String>,
    ) -> Result<u32> {
        self.prepare(key)?;

        // The `run:` line as written, not as parsed: it goes to the shell whole,
        // so a pipe, an `&&`, a redirect and a glob all mean what they mean at a
        // prompt. That is the whole contract of the key.
        let body = self.wrapper_body(key, run, env);
        let log_path = crate::platform::quote(&self.log_path(key).display().to_string());
        // stdin from /dev/null: a command step is non-interactive by
        // construction, and one that reads stdin should find end-of-file
        // rather than block forever on a terminal nobody is attached to.
        let script = format!("exec </dev/null >>{log_path} 2>&1\n{body}");

        let spawned = spawn_wrapper(&script, cwd)?;
        crate::headless::reap_when_it_ends(spawned);

        self.await_started(key)
    }

    /// The wrapper as it runs inside a pane, rather than detached: the whole
    /// group is piped to `tee`, so a person watching the pane sees every line
    /// as plain text while the log gets the same lines, and the `EXIT` trap
    /// still reads the command's own status — no `PIPESTATUS` needed, since
    /// the group on the left of the pipe is what the trap watches.
    ///
    /// The body runs in its own `sh` reading the wrapper file, not a bare `{ ... }` group: a
    /// brace group on the left of a pipe still runs in a subshell, but `$$`
    /// there is inherited from the shell that forked it rather than computed
    /// fresh, so the pid `wrapper_body`'s first line writes would name the
    /// pane's own long-lived shell — which outlives every command ever run
    /// in it — rather than this run. `sh <file>` is a genuinely new process
    /// image, whose own `$$` is its own real pid: the same one that ends
    /// when the pipeline's first process does, and the one a job-controlled
    /// shell makes the leader of the pipeline's own process group.
    ///
    /// The body is written to `<key>.sh` beside the run's log, `0600` because
    /// it carries the step's environment, and the answer is the one short
    /// line that runs it. Typing the body itself into the pane is what broke
    /// on a Mac: its pane garbles a line past about 870 bytes, and a `run:`
    /// line or a long project home passes that easily.
    ///
    /// Running the line is [`crate::mux::Mux::run_in_pane`]'s job, since only
    /// the backend can put it somewhere a person can watch.
    /// The caller still confirms the run actually started with
    /// [`Runs::await_started`], the same as [`Runs::start`] does for itself.
    pub fn script_for_pane(
        &self,
        key: &str,
        run: &str,
        env: &BTreeMap<String, String>,
    ) -> Result<String> {
        self.prepare(key)?;

        let body = self.wrapper_body(key, run, env);
        let log_path = crate::platform::quote(&self.log_path(key).display().to_string());
        // stdin from /dev/null, same as the detached wrapper: a command step
        // is non-interactive by construction. Nothing to redirect stdout or
        // stderr to here — the whole group is piped to `tee` below instead.
        //
        // The body is a file the nested `sh` reads, so the pane's own shell
        // never parses any of it.
        let path = self.script_path(key);
        write_private(&path, &format!("exec </dev/null\n{body}"))?;
        let file = crate::platform::quote(&path.display().to_string());
        Ok(format!("sh {file} 2>&1 | tee -a {log_path}\n"))
    }

    /// Wait for the wrapper's pid file to appear — the one thing that says a
    /// run actually got going, whether it was spawned detached by
    /// [`Runs::start`] or handed to a pane by [`crate::mux::Mux::run_in_pane`].
    /// A wrapper that never wrote one failed before it got that far: no `sh`
    /// on PATH, a backend that dropped the script on the floor.
    pub fn await_started(&self, key: &str) -> Result<u32> {
        match crate::headless::await_pid_file(|| self.read_pid(key)) {
            Some(pid) => {
                self.fill_in_start_time(key, pid);
                Ok(pid)
            }
            None => bail!(
                "`{key}` was spawned but never reported a pid — see {}",
                self.log_path(key).display()
            ),
        }
    }

    /// Put the wrapper's start time on the pid file's second line when the
    /// wrapper could not.
    ///
    /// The wrapper reads its start time from `/proc`, which macOS does not
    /// have, and a shell there cannot produce the seconds and microseconds
    /// `lock::started_at` compares against. Left empty, the line makes
    /// [`crate::lock::is_same_process`] trust the pid alone, so a pid file that
    /// outlives its run could get an unrelated process's group signalled. The
    /// spawning side knows the pid once the file exists, so it asks
    /// `lock::started_at` and rewrites the file whole, `started` mark included,
    /// through a rename so a reader sees the old file or the new one.
    ///
    /// A line the wrapper already filled, as on Linux, is left alone. So is a
    /// pid with no readable start time: the file then stays as the wrapper
    /// wrote it.
    ///
    /// The rewrite waits for the `started` mark first. The command's own shell
    /// appends it once, and an append that landed after the rename, or on the
    /// old file just before it, would be lost; without the mark a `TERM` that
    /// reaches a command that caught it and exited `0` would find no mark, and
    /// the run would read as interrupted and run again. After the mark nothing
    /// appends any more. A mark that never comes within the five seconds
    /// [`crate::headless::await_pid_file`] allows a pid file leaves the line
    /// empty, as does a pid file that is gone by then.
    ///
    /// A stop in another process removes the pid file, or rewrites it without
    /// the mark, and must not be undone by a rename that lands after it. So the
    /// file is read again just before the rename and the fill is dropped if it
    /// changed. A stop landing in the few microseconds between that read and
    /// the rename still loses to the rename; the file then holds the pid, the
    /// time and the mark of a run that is being stopped, and the next arrival
    /// at the step clears it as it clears any run's files.
    fn fill_in_start_time(&self, key: &str, pid: u32) {
        let path = self.pid_path(key);
        let waited = std::time::Instant::now();
        let raw = loop {
            let Ok(raw) = std::fs::read_to_string(&path) else {
                return;
            };
            let mut lines = raw.lines();
            let first = lines.next().unwrap_or_default().trim();
            let recorded = lines.next().unwrap_or_default().trim();
            if first.parse() != Ok(pid) || !recorded.is_empty() {
                return;
            }
            if lines.any(|line| line == "started") {
                break raw;
            }
            if waited.elapsed() >= std::time::Duration::from_secs(5) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let Some(started) = crate::lock::started_at(pid) else {
            return;
        };
        let mut filled = format!("{pid}\n{started}\n");
        for rest in raw.lines().skip(2) {
            filled.push_str(rest);
            filled.push('\n');
        }
        // Not `<key>.pid.tmp`: `stop_in_place` writes that name, and the two
        // could overwrite each other's file.
        let tmp = self.dir.join(format!("{key}.pid.fill"));
        if std::fs::write(&tmp, filled).is_err() {
            return;
        }
        let unchanged = std::fs::read_to_string(&path).is_ok_and(|now| now == raw);
        if !unchanged || std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// The pane a run landed in, if [`Runs::record_pane`] ever recorded one
    /// for this key. `None` for a headless run, and for a paned one whose
    /// pane has already been closed and forgotten.
    pub fn pane(&self, key: &str) -> Option<String> {
        let raw = std::fs::read_to_string(self.pane_path(key)).ok()?;
        let pane = raw.trim();
        (!pane.is_empty()).then(|| pane.to_string())
    }

    /// When the pane a run landed in was recorded, as seconds since the epoch:
    /// the moment the run started, since [`Runs::record_pane`] writes the
    /// record once and nothing rewrites it. `None` without a record.
    ///
    /// A command pane has no lane record to carry a start time, and the
    /// dispatcher closes a task's oldest panes first, so the age of the record
    /// is the only start time there is to order a command pane by.
    pub fn pane_started(&self, key: &str) -> Option<i64> {
        let modified = std::fs::metadata(self.pane_path(key))
            .ok()?
            .modified()
            .ok()?;
        let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(since.as_secs() as i64)
    }

    /// Record which pane a run landed in, so a later pass — or cleanup — can
    /// find it again without asking the multiplexer to list everything.
    pub fn record_pane(&self, key: &str, pane_id: &str) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.pane_path(key), pane_id)?;
        Ok(())
    }

    /// Drop the pane record without touching the pane itself — for a caller
    /// that has already closed it, or never opened one to begin with.
    pub fn forget_pane(&self, key: &str) {
        let _ = std::fs::remove_file(self.pane_path(key));
    }

    /// End a run and everything under it. Silent about a run that is already
    /// over, which is the ordinary case.
    ///
    /// Signals the pid file's group even when the run has already finished,
    /// but not when a live process there has a different start time than the
    /// one recorded. A pid here addresses a process *group*, [`crate::headless::kill_group`]
    /// refuses a group with nothing left in it, and reaching a group whose
    /// leader has already exited is the reason that function exists — a
    /// `run:` line that backgrounded a server and then returned leaves
    /// exactly that shape behind, and it is the leader's own exit that makes
    /// it invisible to every other check. Membership is the guard, and it is
    /// also what makes a recycled pid safe: a reused number is only a group
    /// again if something new leads one — and a new leader that is alive
    /// right now is caught by its start time, see [`Runs::signal_the_group`].
    pub fn stop(&self, key: &str) {
        // Nowhere to report a clearing that failed, and nothing that needs it
        // to have succeeded: this run is over either way, and the next arrival
        // at this key goes through [`Runs::prepare`], which does not carry on
        // past it.
        let _ = self.end(key);
    }

    /// Stop a running run's process group and leave its files where they are,
    /// with the run reading as running until the returned [`Stopping`] is
    /// dropped. Whoever calls this clears the files afterwards, as the write
    /// that moves a task onto the step does — see [`Runs::begin_visit`].
    ///
    /// [`Runs::stop`] removes the pid file *before* it signals, and waits up
    /// to six seconds for a group that ignores `TERM`. For that long the run
    /// reads as [`RunState::Fresh`], and a dispatcher pass looking at a task
    /// still standing on the step starts the next run beside the dying one.
    /// The new wrapper then writes the same pid file, so the old wrapper's
    /// `TERM` trap finds the `started` mark of the *new* run and keeps the
    /// `0` of a command that caught `TERM`: the old run's code lands on the
    /// new one. Here the pid file stays, and the `started` line is dropped
    /// from it instead, which is all `stop`'s removal was for: without the
    /// mark the `TERM` trap exits `143` and writes no code. The first two
    /// lines, the pid and its start time, are rewritten as they were, so
    /// [`Runs::signal_the_group`] still reaches the same group and still
    /// refuses a recycled pid.
    ///
    /// The pid file alone keeps the run reading as running only while the
    /// wrapper lives. The wrapper exits as soon as its own command does, while
    /// other members of the group may live on until `SIGKILL`, and the files
    /// stay until the caller's write. In both gaps a pass would read
    /// [`RunState::Interrupted`], count a kill and run the command again. So a
    /// `<key>.stopping` record naming this process is written first, and
    /// [`Runs::state`] answers `Running` while that process is alive and the
    /// record is there. The record goes when the [`Stopping`] is dropped, or
    /// earlier with the run's files, and a stopper that dies leaves one that
    /// reads as nothing.
    pub fn stop_in_place(&self, key: &str) -> Stopping {
        let stopping = Stopping {
            path: self.stopping_path(key),
        };
        let me = std::process::id();
        let started = crate::lock::started_at(me).unwrap_or_default();
        // A record that cannot be written leaves the gap open, not the run
        // running: the stop below still happens.
        let _ = std::fs::create_dir_all(&self.dir);
        let _ = std::fs::write(&stopping.path, format!("{me}\n{started}\n"));
        let group = crate::runfiles::read_run_at(&self.group_path(key));
        if let Some((pid, recorded)) = self.files.read_run(key) {
            // Written beside the pid file and renamed over it, so a reader
            // never sees a half-written file. A failure is not worth
            // stopping for: the signal below is what matters, and the
            // clearing that follows removes the file either way.
            let tmp = self.dir.join(format!("{key}.pid.tmp"));
            if std::fs::write(&tmp, format!("{pid}\n{recorded}\n")).is_ok() {
                let _ = std::fs::rename(&tmp, self.pid_path(key));
            }
            Self::signal_the_group((pid, recorded));
        }
        if let Some(record) = group {
            Self::signal_the_group(record);
        }
        stopping
    }

    /// Forget a finished run's bookkeeping, keeping its log.
    ///
    /// Called once the exit code has been routed on. A task arriving at the
    /// step again starts clean anyway — see [`Runs::begin_visit`] — so this is
    /// not what keeps a revisit from routing on an old code. A background
    /// step's leftover code is never routed, so it is not forgotten here: the
    /// dispatcher rereads it on every pass to bank the run, and to close its
    /// pane when its step hides its command, and cleanup clears it with the task.
    ///
    /// That is why this answers with a result instead of swallowing one:
    /// forget has to have actually forgotten.
    ///
    /// One record is kept on purpose: a `<key>.group` file, while something
    /// of the run's process group is still going — see [`Runs::group_path`].
    pub fn forget(&self, key: &str) -> Result<()> {
        self.keep_the_group(key);
        self.files.clear(key)?;
        self.clear_slept(key)?;
        self.clear_kept(key);
        self.clear_kills(key)
    }

    /// Where the process group of a run that was forgotten while something
    /// of it was still going is kept — see [`Runs::forget`].
    fn group_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.group"))
    }

    /// Copy the pid file to [`Runs::group_path`] when anything is still
    /// running in its group, so a later [`Runs::stop`] can still reach it.
    ///
    /// A `run:` line may background a process and return, and that process
    /// is left running on purpose for the steps after this one. Forgetting
    /// the run removes the pid file, and cleanup finds a task's runs by
    /// the files in this directory, so without this copy the process would
    /// outlive the task and keep running in a worktree that is gone. Nothing
    /// is kept for a group that has already emptied, which is the ordinary
    /// case. A copy that cannot be written is not worth failing the forget
    /// for: the loss is the stop at cleanup, not the routing the caller is
    /// in the middle of.
    fn keep_the_group(&self, key: &str) {
        if let Some((pid, _)) = self.files.read_run(key)
            && crate::headless::group_alive(pid)
        {
            let _ = std::fs::copy(self.pid_path(key), self.group_path(key));
        }
    }

    /// Start a visit to this step from nothing: stop any run still going and
    /// drop its pid, its exit code and its kill count. The log stays.
    ///
    /// Called by the write that moves a task onto the step — see
    /// [`crate::task::Task::save`] — and by nothing that merely reads the
    /// queue, since a restarted dispatcher must adopt the run it left behind.
    /// An error means the old code may still be on disk, so the move must not
    /// go ahead as if the step were clean.
    pub fn begin_visit(&self, key: &str) -> Result<()> {
        self.end(key)?;
        self.clear_kept(key);
        self.clear_kills(key)
    }

    /// Stop the run and whatever it left behind, then drop its pid and exit
    /// code and the record of its group. The log and the kill count stay.
    ///
    /// The pid file is removed *before* anything is signalled. The wrapper's
    /// `TERM` trap reads the command's `started` mark from it to tell a
    /// finished command from a stop, and a stop that signalled first could
    /// let a command that caught `TERM` and exited `0` write that code before
    /// the file was gone — a stopped run reading as one that passed. The clearing's
    /// error is held back until the signals are sent, because a run that
    /// could not be cleared still has to be stopped.
    fn end(&self, key: &str) -> Result<()> {
        let run = self.files.read_run(key);
        let group = crate::runfiles::read_run_at(&self.group_path(key));
        let cleared = self.files.clear(key);
        let _ = std::fs::remove_file(self.group_path(key));
        let _ = std::fs::remove_file(self.stopping_path(key));
        for record in [run, group].into_iter().flatten() {
            Self::signal_the_group(record);
        }
        cleared
    }

    /// Kill the process group the pid file names, unless a live process there
    /// has a different start time than the one recorded.
    ///
    /// That mismatch is a pid reused after the wrapper was gone, typically
    /// across a reboot, and its group is a stranger's. A pid that is not alive
    /// at all passes the check on purpose: the group may still have members
    /// behind a leader that has exited, which is what [`Runs::stop`] is for.
    fn signal_the_group((pid, recorded): (u32, String)) {
        if crate::lock::is_same_process(pid, &recorded) {
            crate::headless::kill_group(pid);
        }
    }

    /// Drop a killed run's pid and exit code but keep its kill count, so the
    /// run that replaces it still knows how many came before it.
    ///
    /// Also stops the run's process group, once its files are cleared: a
    /// wrapper that died without its command — a `SIGKILL` to the wrapper
    /// alone — leaves the command and everything it started running, and the
    /// run that replaces it would share the worktree with them.
    pub fn discard(&self, key: &str) -> Result<()> {
        self.end(key)
    }

    /// Write `code` as this run's exit code, for a run that was stopped from
    /// outside and so never wrote one. The run then reads as having exited
    /// with `code`, which keeps a caller that starts a run only while it is
    /// [`RunState::Fresh`] from starting it again.
    pub fn record_exit(&self, key: &str, code: i32) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        write_private(&self.exit_path(key), &code.to_string())
    }

    /// Stop what a run that has lost its wrapper left running, keeping its
    /// files for the caller to clear.
    ///
    /// The wrapper's death does not take its command with it: a `SIGKILL` to
    /// the wrapper alone leaves the command and everything it started in the
    /// wrapper's process group. Run again without this, the command would
    /// share the worktree with its own first run.
    pub fn stop_the_group(&self, key: &str) {
        if let Some(record) = self.files.read_run(key) {
            Self::signal_the_group(record);
        }
    }

    /// Where the count of runs killed in a row is kept. A file of its own,
    /// because the count has to outlive the run files that
    /// [`Runs::discard`] clears and a dispatcher restart between kills.
    fn kills_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.kills"))
    }

    /// How many runs of this key have been killed in a row without an exit
    /// code, without counting another. Zero when none have.
    pub fn kills(&self, key: &str) -> u32 {
        std::fs::read_to_string(self.kills_path(key))
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .unwrap_or(0)
    }

    /// Count one more run of this key killed without an exit code, and answer
    /// the new total. [`Runs::forget`] and [`Runs::begin_visit`] reset it.
    pub fn note_kill(&self, key: &str) -> Result<u32> {
        let total = self.kills(key) + 1;
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.kills_path(key), total.to_string())
            .with_context(|| format!("writing {}", self.kills_path(key).display()))?;
        Ok(total)
    }

    fn clear_kills(&self, key: &str) -> Result<()> {
        match std::fs::remove_file(self.kills_path(key)) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                Err(err).with_context(|| format!("removing {}", self.kills_path(key).display()))
            }
            _ => Ok(()),
        }
    }

    /// Where the path of this run's kept copy of its log is recorded. A file
    /// of its own, so a pass that reads the same failed run again — its
    /// destination was waiting for a slot — finds the copy it already made
    /// instead of writing another. [`Runs::forget`] and [`Runs::begin_visit`]
    /// clear it, so the next failure of the step is a new run with a new copy.
    fn kept_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.kept"))
    }

    /// The copy of this run's log already kept for it, if one was recorded.
    pub fn kept(&self, key: &str) -> Option<PathBuf> {
        let text = std::fs::read_to_string(self.kept_path(key)).ok()?;
        let path = PathBuf::from(text.trim());
        path.is_file().then_some(path)
    }

    /// Record the copy made for this run. A record that cannot be written
    /// costs a second copy on a later pass, not the routing, so it is not an
    /// error.
    pub fn note_kept(&self, key: &str, copy: &Path) {
        let _ = std::fs::write(self.kept_path(key), copy.to_string_lossy().as_bytes());
    }

    fn clear_kept(&self, key: &str) {
        let _ = std::fs::remove_file(self.kept_path(key));
    }

    /// Every run belonging to one task, whatever step started it.
    ///
    /// Cleanup needs this and cannot ask the pipeline: a background run started
    /// four steps ago is still going, and the step that started it is not where
    /// the task is now.
    ///
    /// A `.group` file answers too: it is what is left of a run whose exit was
    /// routed while a process it backgrounded was still going — see
    /// [`Runs::forget`].
    ///
    /// A `.pane` file answers here too, not only a `.pid` — a paned run a
    /// step's own `timeout:` stopped already dropped its pid the moment
    /// `stop()` cleared it, but the pane that run left standing, for the
    /// `Fresh` arm to replace on a later arrival, is still this task's to
    /// take at cleanup if that arrival never comes, and it has no other file
    /// to be found by.
    pub fn keys_for_task(&self, task: &str) -> Vec<String> {
        // A key is `<task> · <step>` — see `Runs::key` — so it is this task's
        // if it starts with its id and the separator, never by a bare prefix
        // match: `"demo-two"` must not answer for `"demo"`.
        let prefix = format!("{task} · ");
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let keys: std::collections::BTreeSet<String> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|e| e == "pid" || e == "pane" || e == "group")
            })
            .filter_map(|entry| {
                entry
                    .path()
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().to_string())
            })
            .filter(|key| key.starts_with(&prefix))
            .collect();
        keys.into_iter().collect()
    }

    /// [`Runs::keys_for_task`], for every task at once, off one directory
    /// read rather than one per task.
    ///
    /// A pass used to call `keys_for_task` in a loop over the whole queue —
    /// [`crate::dispatch::Dispatcher::sweep_anchor_tabs`] and the reap done
    /// ahead of routing both did — which cost one `read_dir` per task on
    /// every pass, and every tick once ticks ran independently of a probe's
    /// own clock. This reads the directory exactly once and hands back each
    /// task's own keys, so a caller wanting more than one task's worth pays
    /// for the walk a single time.
    ///
    /// It does not list a `.group` file, which `keys_for_task` does, and that
    /// is deliberate. Its caller `reap_stale_runs` stops every key it is given
    /// for a foreground step the task has left, and a `.group` file is what
    /// records a process a foreground step backgrounded for the steps after
    /// it. Listing it here would stop that process on the very next pass.
    /// Only cleanup, which wants everything stopped, reads the wider answer.
    pub fn keys_by_task(&self) -> std::collections::HashMap<String, Vec<String>> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return std::collections::HashMap::new();
        };
        let mut by_task: std::collections::HashMap<String, std::collections::BTreeSet<String>> =
            std::collections::HashMap::new();
        for entry in entries.filter_map(|entry| entry.ok()) {
            let path = entry.path();
            if !path.extension().is_some_and(|e| e == "pid" || e == "pane") {
                continue;
            }
            let Some(key) = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
            else {
                continue;
            };
            // A key is `<task> · <step>` — see `Runs::key` — so the task it
            // belongs to is everything before the first separator.
            let Some((task, _)) = key.split_once(" · ") else {
                continue;
            };
            by_task.entry(task.to_string()).or_default().insert(key);
        }
        by_task
            .into_iter()
            .map(|(task, keys)| (task, keys.into_iter().collect()))
            .collect()
    }

    /// Delete every run file this directory holds for `task`, across every
    /// step and whatever extension — logs, pids, exit codes, pane records and
    /// a hook's `.out`/`.failed` markers alike.
    ///
    /// Called when a task is archived. Nothing routes on a run of a task that
    /// has left the queue, and left in place these files accumulate for the
    /// life of the project — for `tracking/` that also means
    /// [`crate::tracking::failures`] goes on naming a long-archived task's
    /// failed hook (review finding 64). Matched on the full file name
    /// against the `<task> · ` prefix, so `"demo-two · x.log"` is never taken
    /// for `"demo"`'s.
    pub fn reclaim_task(&self, task: &str) {
        let prefix = format!("{task} · ");
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Set the modification time of `path` to now, creating it empty if it is not
/// there. The time is set explicitly rather than by rewriting the file: on
/// Windows, rewriting an already-empty file leaves its modification time alone.
fn refresh(path: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?
        .set_modified(std::time::SystemTime::now())
}

/// Write `text` to `path`, readable by this user alone. The wrapper carries the
/// step's environment, whatever secrets the dispatcher was started with among
/// it, so the mode is set on creation and again after, for a file an earlier
/// arrival left behind with another one.
fn write_private(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .with_context(|| format!("writing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("restricting {}", path.display()))?;
    }
    Ok(())
}

/// Spawn a wrapper script detached, so it outlives the pass that started it.
///
/// `libc::setsid()`, called in the child between fork and exec — that is
/// what `setsid(1)` itself does, and calling the syscall directly means this
/// does not depend on that binary being on PATH, which macOS does not ship
/// and Homebrew's keg-only `util-linux` does not fix.
fn spawn_wrapper(script: &str, cwd: &Path) -> Result<std::process::Child> {
    use std::os::unix::process::CommandExt;

    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(script);
    // SAFETY: `setsid()` only detaches the child into its own session; it
    // touches nothing this process holds, and runs after `fork` so a failure
    // in it cannot affect this process either.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("could not start a command step")
}

// Every test below starts a real run: `sh -c` under `libc::setsid()` — see
// `spawn_wrapper` and `Runs::wrapper_body`.
#[cfg(test)]
mod tests {
    use super::*;

    /// A `run:` line that writes `msg` to stderr and exits with `code`.
    fn write_stderr_then_exit(msg: &str, code: i32) -> String {
        format!("echo {msg} >&2; exit {code}")
    }

    /// A `run:` line that takes the `both` branch of a conditional and never
    /// reaches `neither` — proof the whole line reached the shell as syntax,
    /// not as an argv.
    fn conditional_taking_the_first_branch() -> String {
        "true && echo both || echo neither".to_string()
    }

    struct Fixture {
        root: crate::scratch::ScratchRoot,
        runs: Runs,
    }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            let root = crate::scratch::root(&format!("command-{name}"));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Fixture {
                runs: Runs::new(&root.join("commands")),
                root,
            }
        }

        fn start(&self, key: &str, run: &str) -> u32 {
            self.runs
                .start(key, run, &self.root, &BTreeMap::new())
                .unwrap()
        }

        /// Stands in for what [`crate::mux::Mux::run_in_pane`] would do with
        /// the script — a real backend hands it to a live pane; this just
        /// runs it plainly, which is enough to prove the script itself is
        /// right, since nothing about pid, exit code or log depends on what
        /// is showing it to a person.
        fn start_in_pane(&self, key: &str, run: &str) -> u32 {
            let script = self
                .runs
                .script_for_pane(key, run, &BTreeMap::new())
                .unwrap();
            // A real pane is exactly where this output belongs; here it would
            // only be noise on the test's own stdout. `shell_command` rather
            // than a hardcoded `sh -c`, so this runs the script the way a
            // real pane would on either platform.
            let mut command = crate::platform::shell_command(&script);
            let child = command
                .current_dir(&self.root)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            crate::headless::reap_when_it_ends(child);
            self.runs.await_started(key).unwrap()
        }

        /// Wait for the run to be over, so an assertion about an exit code is
        /// never a race with a process that is still starting.
        fn settle(&self, key: &str) -> RunState {
            let started = std::time::Instant::now();
            while started.elapsed() < std::time::Duration::from_secs(20) {
                match self.runs.state(key) {
                    RunState::Running | RunState::Fresh => {
                        std::thread::sleep(std::time::Duration::from_millis(25))
                    }
                    done => return done,
                }
            }
            panic!("`{key}` never finished");
        }

        /// A paned run's log, polled rather than read the instant [`settle`]
        /// says the run is over.
        ///
        /// `settle` only waits for the `.exit` marker the wrapper's own trap
        /// writes when its exec group ends — and for the piped wrapper
        /// [`script_for_pane`] builds, that group's output still has to pass
        /// through `tee` before it lands in the log file, which is a separate
        /// process downstream of the pipe rather than something the trap
        /// waits on. A read straight after `settle` can win that race and
        /// find the file before `tee` has flushed the last of it — rare, and
        /// only under load, but the failure this test actually hit.
        fn log_containing(&self, key: &str, expect: &str) -> String {
            let path = self.runs.log_path(key);
            let started = std::time::Instant::now();
            loop {
                let log = std::fs::read_to_string(&path).unwrap_or_default();
                if log.contains(expect) || started.elapsed() > std::time::Duration::from_secs(5) {
                    return log;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// The whole life of a blocking run, which is what the dispatcher reads on
    /// three successive passes.
    #[test]
    fn a_run_is_fresh_then_running_then_exited() {
        let f = Fixture::new("lifecycle");
        assert_eq!(f.runs.state("build-demo"), RunState::Fresh);

        // The run waits on a file this test creates rather than on a fixed
        // `sleep`. A timed sleep makes `Running` a race against the clock:
        // under load the gap between `start` returning and the read below can
        // outlast the sleep, so the run has already reached `Exited(0)` and
        // the state this test exists to observe never gets seen — the failure
        // it actually hit. A gate the test opens itself cannot close early,
        // which makes `Running` a fact rather than a guess about timing.
        let gate = f.root.join("release");
        f.start(
            "build-demo",
            &format!(
                "while [ ! -f '{}' ]; do sleep 0.05; done; echo built",
                gate.display()
            ),
        );
        assert_eq!(f.runs.state("build-demo"), RunState::Running);

        std::fs::write(&gate, "go").unwrap();
        assert_eq!(f.settle("build-demo"), RunState::Exited(0));
        let log = std::fs::read_to_string(f.runs.log_path("build-demo")).unwrap();
        assert!(log.contains("built"), "the run's output is its log: {log}");
    }

    /// A run stopped in place reads as running for the whole stop and after
    /// it, until the [`Stopping`] is dropped, and only then as interrupted.
    /// A dispatcher pass that read it as interrupted in between would count
    /// a kill against the command and start it again. The run here leaves a
    /// member of its group that ignores `TERM`, so its wrapper is gone a
    /// second before the group is, and a watcher reads the state throughout.
    #[test]
    fn a_run_stopped_in_place_reads_as_running_until_the_stop_is_dropped() {
        let f = Fixture::new("stop-in-place");
        let ready = f.root.join("ready");
        f.start(
            "build-demo",
            &format!(
                "sh -c \"trap '' TERM; touch '{}'; sleep 30\" & sleep 30",
                ready.display()
            ),
        );
        let started = std::time::Instant::now();
        while !ready.exists() && started.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(ready.exists(), "the member that ignores TERM never started");
        let (wrapper, _) = f.runs.files.read_run("build-demo").unwrap();

        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watcher = {
            let (runs, done) = (f.runs.clone(), done.clone());
            std::thread::spawn(move || {
                let mut seen = Vec::new();
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    seen.push(runs.state("build-demo"));
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                seen
            })
        };
        let stopping = f.runs.stop_in_place("build-demo");
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        let seen = watcher.join().unwrap();

        assert!(
            seen.iter().all(|state| *state == RunState::Running),
            "the run read as something else while it was stopped: {seen:?}"
        );
        assert!(!crate::headless::group_alive(wrapper), "the group is gone");
        assert_eq!(f.runs.state("build-demo"), RunState::Running);
        drop(stopping);
        assert_eq!(f.runs.state("build-demo"), RunState::Interrupted);
    }

    /// `await_started`'s own error names `log_path` as a file that exists —
    /// so `prepare` has to create it before anything is spawned, rather than
    /// leaving it for the wrapper's own `>>` redirect: a wrapper that never
    /// ran at all would otherwise leave no file for that error to point at.
    #[test]
    fn prepare_creates_the_log_before_anything_is_spawned() {
        let f = Fixture::new("prepare-creates-log");
        f.runs.prepare("build-demo").unwrap();
        assert!(f.runs.log_path("build-demo").exists());
    }

    /// The routing decision itself: the exit code reaches the dispatcher intact,
    /// because `on_pass` and `on_fail` are picked from nothing else.
    #[test]
    fn a_failing_command_reports_its_code() {
        let f = Fixture::new("exit-code");
        f.start("build-demo", &write_stderr_then_exit("nope", 3));
        assert_eq!(f.settle("build-demo"), RunState::Exited(3));
        let log = std::fs::read_to_string(f.runs.log_path("build-demo")).unwrap();
        assert!(log.contains("nope"), "stderr belongs in the log too: {log}");
    }

    /// A `run:` line that ends the shell itself still records what it ended
    /// with. `exit` is ordinary in a deploy script, and a line after the command
    /// would never run — the code would be lost and the step would route on a
    /// failure it invented.
    #[test]
    fn a_command_that_exits_the_shell_still_reports_its_code() {
        let f = Fixture::new("explicit-exit");
        f.start("deploy-demo", "echo leaving; exit 4");
        assert_eq!(f.settle("deploy-demo"), RunState::Exited(4));
        assert!(
            std::fs::read_to_string(f.runs.log_path("deploy-demo"))
                .unwrap()
                .contains("leaving")
        );
    }

    /// The `run:` line reaches a shell whole. A step that says `a && b` means
    /// the shell's `&&`, not a command called `a` with two odd arguments.
    #[test]
    fn a_run_line_is_shell_syntax_not_an_argv() {
        let f = Fixture::new("shell-syntax");
        f.start("build-demo", &conditional_taking_the_first_branch());
        assert_eq!(f.settle("build-demo"), RunState::Exited(0));
        let log = std::fs::read_to_string(f.runs.log_path("build-demo")).unwrap();
        assert!(log.contains("both"), "{log}");
        assert!(!log.contains("neither"), "{log}");
    }

    /// The piped wrapper a pane runs is a different script from the detached
    /// one, but the same contract: the log holds every line, and the exit
    /// code still comes from the wrapper's own `EXIT` trap.
    #[test]
    fn a_paned_run_reports_its_code_the_same_as_a_detached_one() {
        let f = Fixture::new("pane-lifecycle");
        f.start_in_pane("build-demo", "echo built-in-a-pane; exit 4");
        assert_eq!(f.settle("build-demo"), RunState::Exited(4));
        let log = f.log_containing("build-demo", "built-in-a-pane");
        assert!(log.contains("built-in-a-pane"), "{log}");
    }

    /// A `run:` line that ends the shell itself is exactly as ordinary
    /// piped as detached — the trap fires on every way out of the group,
    /// whatever is downstream of it.
    #[test]
    fn a_paned_run_that_exits_the_shell_still_reports_its_code() {
        let f = Fixture::new("pane-explicit-exit");
        f.start_in_pane("deploy-demo", "echo leaving; exit 4");
        assert_eq!(f.settle("deploy-demo"), RunState::Exited(4));
    }

    /// A `run:` line that replaces its own shell with `exec` still has its
    /// exit code recorded, because the line runs in a child shell and not in
    /// the wrapper that writes the code.
    #[test]
    fn a_command_that_execs_still_reports_its_code() {
        let f = Fixture::new("exec-line");
        let marker = f.root.join("ran");
        f.start(
            "exec-demo",
            &format!("exec sh -c 'echo ran >> {}; exit 3'", marker.display()),
        );
        assert_eq!(f.settle("exec-demo"), RunState::Exited(3));
        assert_eq!(std::fs::read_to_string(&marker).unwrap().lines().count(), 1);
    }

    /// Recorded, read back, and dropped — the whole of what a caller needs to
    /// find a run's pane again, or to say it has none any more.
    #[test]
    fn pane_bookkeeping_round_trips() {
        let f = Fixture::new("pane-bookkeeping");
        assert_eq!(f.runs.pane("demo · build"), None);

        f.runs.record_pane("demo · build", "w1:p9").unwrap();
        assert_eq!(f.runs.pane("demo · build"), Some("w1:p9".to_string()));

        f.runs.forget_pane("demo · build");
        assert_eq!(f.runs.pane("demo · build"), None);
    }

    /// A run a step's own `timeout:` stopped has its pid cleared straight
    /// away, but the pane it left standing for the `Fresh` arm to replace is
    /// still this task's to take at cleanup if that arrival never comes — so
    /// `keys_for_task` has to find it by the `.pane` file alone, with no
    /// `.pid` beside it any more.
    #[test]
    fn keys_for_task_finds_a_run_whose_pane_outlived_its_pid() {
        let f = Fixture::new("pane-only-key");
        f.start("demo · build", "exit 1");
        assert_eq!(f.settle("demo · build"), RunState::Exited(1));
        f.runs.record_pane("demo · build", "w1:p9").unwrap();
        f.runs.forget("demo · build").unwrap();

        assert_eq!(f.runs.state("demo · build"), RunState::Fresh);
        assert_eq!(
            f.runs.keys_for_task("demo"),
            vec!["demo · build".to_string()],
            "a pane left standing behind a forgotten pid is still this task's"
        );
    }

    /// A command runs where the task's work is. Anything else would have a build
    /// step building the wrong checkout.
    #[test]
    fn a_run_happens_in_the_directory_it_was_given() {
        let f = Fixture::new("cwd");
        let worktree = f.root.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join("marker.txt"), "here").unwrap();

        f.runs
            .start("build-demo", "cat marker.txt", &worktree, &BTreeMap::new())
            .unwrap();
        assert_eq!(f.settle("build-demo"), RunState::Exited(0));
        assert!(
            std::fs::read_to_string(f.runs.log_path("build-demo"))
                .unwrap()
                .contains("here")
        );
    }

    /// The environment is how a script knows which task it is running for —
    /// the same variables a lane is given, from the same place.
    #[test]
    fn a_runs_environment_reaches_the_command() {
        let f = Fixture::new("env");
        let env = BTreeMap::from([
            ("SPOOLWAY_TASK".to_string(), "add-endpoint".to_string()),
            ("SPOOLWAY_STEP".to_string(), "build".to_string()),
        ]);
        let echo_env = r#"echo "TASK=$SPOOLWAY_TASK STEP=$SPOOLWAY_STEP""#;
        f.runs.start("build-demo", echo_env, &f.root, &env).unwrap();
        assert_eq!(f.settle("build-demo"), RunState::Exited(0));
        assert!(
            std::fs::read_to_string(f.runs.log_path("build-demo"))
                .unwrap()
                .contains("TASK=add-endpoint STEP=build")
        );
    }

    /// Forgetting a finished run leaves the step with nothing started and the
    /// log kept, whether the run is then read again or a new one begins.
    #[test]
    fn a_forgotten_run_is_fresh_again() {
        let f = Fixture::new("forget");
        f.start("build-demo", "exit 7");
        assert_eq!(f.settle("build-demo"), RunState::Exited(7));

        f.runs.forget("build-demo").unwrap();
        assert_eq!(f.runs.state("build-demo"), RunState::Fresh);
        // The log outlives the bookkeeping: it is the account of what the run
        // did, and the next arrival has not happened yet.
        assert!(f.runs.log_path("build-demo").exists());
    }

    /// The whole point of the roll-aside: a gate that fails into a lane and is
    /// re-run by it must not have destroyed the output that says why it failed
    /// the first time. Without this the second arrival is the only account
    /// left, and it is the run nobody is asking about.
    #[test]
    fn a_second_run_keeps_the_first_ones_log() {
        let f = Fixture::new("prev-log");
        f.start("build-demo", "echo first-run-said-this; exit 3");
        assert_eq!(
            f.settle("build-demo"),
            RunState::Exited(3),
            "first run's log: {:?}",
            std::fs::read_to_string(f.runs.log_path("build-demo"))
        );
        // Wait for the first run's own line to land before rolling it aside.
        // `settle` waits on the `.exit` marker the wrapper's exec group
        // writes, which the trap fires before the shell's own redirect onto
        // the log is necessarily flushed and closed, so the line can still be
        // in flight here, and the assertion below is about that line being
        // in the *kept* log. The handle that redirect is still holding is a
        // separate problem, and one this test deliberately leaves to the
        // product: re-running the instant a step exits is what a lane really
        // does, and [`Runs::roll_log_aside`] is what has to survive it.
        f.log_containing("build-demo", "first-run-said-this");
        f.runs.forget("build-demo").unwrap();

        f.start("build-demo", "echo second-run-said-this");
        // The log goes into both failure messages above and below: this test
        // fired on CI for a run whose `run:` line was fine, and the log is
        // the only thing that would have said what actually went wrong.
        assert_eq!(
            f.settle("build-demo"),
            RunState::Exited(0),
            "second run's log: {:?}",
            std::fs::read_to_string(f.runs.log_path("build-demo"))
        );

        let now = std::fs::read_to_string(f.runs.log_path("build-demo")).unwrap();
        let before = std::fs::read_to_string(f.runs.prev_log_path("build-demo")).unwrap();
        assert!(before.contains("first-run-said-this"), "{before}");
        assert!(now.contains("second-run-said-this"), "{now}");
        // The fresh run appends to its own file, not onto the tail of the last
        // one — the rename is what leaves `log_path` empty for it.
        assert!(!now.contains("first-run-said-this"), "{now}");
    }

    /// The roll-aside writes a second file per key, and cleanup finds a task's
    /// runs by reading the directory. A `.prev.log` that answered as a key
    /// would have cleanup stopping runs that do not exist.
    #[test]
    fn a_kept_log_is_not_mistaken_for_a_run() {
        let f = Fixture::new("prev-keys");
        f.start("demo · gate", "exit 1");
        assert_eq!(f.settle("demo · gate"), RunState::Exited(1));
        f.runs.forget("demo · gate").unwrap();
        f.start("demo · gate", "exit 0");
        assert_eq!(f.settle("demo · gate"), RunState::Exited(0));

        assert!(f.runs.prev_log_path("demo · gate").exists());
        assert_eq!(
            f.runs.keys_for_task("demo"),
            vec!["demo · gate".to_string()]
        );
    }

    /// A background run is the one a task walks away from, so cleanup has to be
    /// able to find it without knowing which step started it.
    #[test]
    fn a_tasks_runs_are_findable_by_the_task_alone() {
        let f = Fixture::new("by-task");
        f.start("demo · bench", "sleep 30");
        f.start("demo · build", "sleep 30");
        f.start("other · build", "sleep 30");

        assert_eq!(
            f.runs.keys_for_task("demo"),
            vec!["demo · bench".to_string(), "demo · build".to_string()],
            "a task's own runs, and nobody else's"
        );

        for key in f.runs.keys_for_task("demo") {
            f.runs.stop(&key);
        }
        f.runs.stop("other · build");
    }

    /// The batch form: the same split by task, off one directory read
    /// rather than one per task.
    #[test]
    fn keys_by_task_splits_one_directory_read_by_task() {
        let f = Fixture::new("by-task-batch");
        f.start("demo · bench", "sleep 30");
        f.start("demo · build", "sleep 30");
        f.start("other · build", "sleep 30");

        let by_task = f.runs.keys_by_task();
        assert_eq!(
            by_task.get("demo").cloned().unwrap_or_default(),
            vec!["demo · bench".to_string(), "demo · build".to_string()],
            "grouped as keys_for_task would answer for this one task, bar a .group file"
        );
        assert_eq!(
            by_task.get("other").cloned().unwrap_or_default(),
            vec!["other · build".to_string()]
        );

        for keys in by_task.into_values() {
            for key in keys {
                f.runs.stop(&key);
            }
        }
    }

    /// Stopping a run has to take the command with it, not just the wrapper that
    /// started it — the wrapper is a process-group leader precisely so this can
    /// reach through it.
    #[test]
    fn stopping_a_run_kills_the_command_under_it() {
        let f = Fixture::new("stop");
        let pid = f.start("bench-demo", "sleep 60");
        assert_eq!(f.runs.state("bench-demo"), RunState::Running);

        f.runs.stop("bench-demo");
        assert!(
            !crate::headless::alive(pid),
            "the command survived its run being stopped"
        );
        assert_eq!(f.runs.state("bench-demo"), RunState::Fresh);
    }

    /// A visit starts from nothing: the old code, pid and kill count go, the
    /// command under the old pid is stopped, and the log stays.
    #[test]
    fn beginning_a_visit_clears_the_old_run_and_its_kill_count() {
        let f = Fixture::new("begin-visit");
        let pid = f.start("bench-demo", "sleep 60");
        assert_eq!(f.runs.note_kill("bench-demo").unwrap(), 1);
        assert_eq!(f.runs.note_kill("bench-demo").unwrap(), 2);

        f.runs.begin_visit("bench-demo").unwrap();
        assert!(!crate::headless::alive(pid), "the old run kept going");
        assert_eq!(f.runs.state("bench-demo"), RunState::Fresh);
        assert!(f.runs.log_path("bench-demo").exists());
        assert_eq!(f.runs.note_kill("bench-demo").unwrap(), 1);
        f.runs.begin_visit("never-ran").unwrap();
    }

    /// Discarding a killed run keeps the count; forgetting an answered one
    /// resets it.
    #[test]
    fn a_kill_count_survives_discarding_but_not_forgetting() {
        let f = Fixture::new("kill-count");
        f.runs.note_kill("bench-demo").unwrap();
        f.runs.discard("bench-demo").unwrap();
        assert_eq!(f.runs.note_kill("bench-demo").unwrap(), 2);
        f.runs.forget("bench-demo").unwrap();
        assert_eq!(f.runs.note_kill("bench-demo").unwrap(), 1);
    }

    /// A `run:` line that backgrounds a server and returns leaves that server
    /// running in the group under a leader that has already exited — exactly
    /// the shape [`crate::headless::kill_group`]'s membership check exists to
    /// reach. `Runs::stop` must signal the group whether or not its own
    /// wrapper is still the one running, so a person who calls `stop` after
    /// the run has already finished still takes the backgrounded child down
    /// with it.
    #[test]
    fn stop_reaches_a_backgrounded_child_even_after_the_run_has_finished() {
        let f = Fixture::new("stop-finished");
        let child_pid_path = f.root.join("child.pid");
        f.start(
            "build-demo",
            &format!("sleep 60 & echo $! >{}", child_pid_path.display()),
        );
        assert_eq!(f.settle("build-demo"), RunState::Exited(0));

        let child_pid: u32 = std::fs::read_to_string(&child_pid_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            crate::headless::alive(child_pid),
            "the background child is still running"
        );

        f.runs.stop("build-demo");
        assert!(
            !crate::headless::alive(child_pid),
            "stop must reach a backgrounded child even though the run's own \
             wrapper had already exited"
        );
    }

    /// Waits until `path` holds a pid, so a test signals the command rather
    /// than a shell that has not started it yet.
    fn pid_in(path: &Path) -> u32 {
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_secs(20) {
            if let Some(pid) = std::fs::read_to_string(path)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("{} never got a pid", path.display());
    }

    /// A wrapper that dies on its own leaves its command running in the same
    /// group. Discarding the run has to stop that command, or the run that
    /// replaces it starts beside the first.
    #[test]
    fn discarding_a_run_that_lost_its_wrapper_stops_its_command() {
        let f = Fixture::new("lost-wrapper");
        let child_file = f.root.join("child.pid");
        let wrapper = f.start(
            "build-demo",
            &format!("sleep 60 & echo $! >{}; wait", child_file.display()),
        );
        let child = pid_in(&child_file);

        // SAFETY: a plain signal to a pid this test started.
        unsafe { libc::kill(wrapper as i32, libc::SIGKILL) };
        let started = std::time::Instant::now();
        while f.runs.state("build-demo") != RunState::Interrupted {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            crate::headless::alive(child),
            "the first run's command should outlive its wrapper"
        );

        f.runs.discard("build-demo").unwrap();
        assert!(
            !crate::headless::alive(child),
            "the first run was still going when the second would start"
        );
    }

    /// Only the wrapper is signalled, and the command it was waiting for
    /// finishes with `0`. That result is real, so the step reads it instead of
    /// running the command again.
    #[test]
    fn a_wrapper_alone_sent_term_keeps_the_code_of_a_command_that_finished() {
        let f = Fixture::new("wrapper-term");
        let marker = f.root.join("started");
        let wrapper = f.start(
            "build-demo",
            &format!("echo $$ >{}; sleep 2", marker.display()),
        );
        pid_in(&marker);

        // SAFETY: a plain signal to a pid this test started.
        unsafe { libc::kill(wrapper as i32, libc::SIGTERM) };
        assert_eq!(f.settle("build-demo"), RunState::Exited(0));
    }

    /// A stop must not read as a pass: a command that catches `TERM` and
    /// exits `0` is stopped, and the stopped run leaves no code behind.
    #[test]
    fn a_stopped_run_never_reads_as_passed() {
        let f = Fixture::new("stop-not-passed");
        let marker = f.root.join("started");
        f.start(
            "build-demo",
            &format!(
                "trap 'exit 0' TERM; echo $$ >{}; sleep 60 & wait",
                marker.display()
            ),
        );
        pid_in(&marker);

        f.runs.stop("build-demo");
        assert_eq!(f.runs.state("build-demo"), RunState::Fresh);
        assert!(!f.runs.exit_path("build-demo").exists());
    }

    /// The pid file is what tells a stop from a `TERM` that reached a finished
    /// command, and a reader between a stop's kill and its clearing must not
    /// see a code. With the pid file gone, a command that catches `TERM` and
    /// exits `0` leaves no exit file, however the `TERM` was sent.
    #[test]
    fn a_term_with_the_pid_file_gone_never_leaves_a_zero_behind() {
        let f = Fixture::new("term-no-pid-file");
        let marker = f.root.join("started");
        let wrapper = f.start(
            "build-demo",
            &format!(
                "trap 'exit 0' TERM; echo $$ >{}; sleep 60 & wait",
                marker.display()
            ),
        );
        pid_in(&marker);
        std::fs::remove_file(f.runs.pid_path("build-demo")).unwrap();

        // SAFETY: a plain signal to the group this test started.
        unsafe { libc::kill(-(wrapper as i32), libc::SIGTERM) };
        while crate::headless::group_alive(wrapper) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!f.runs.exit_path("build-demo").exists());
    }

    /// A `TERM` that lands while the wrapper is still setting up, before the
    /// command has been forked, finds `$?` at `0` from the last builtin. It
    /// must not be taken for a command that finished with `0`.
    #[test]
    fn a_term_before_the_command_starts_never_reads_as_passed() {
        let f = Fixture::new("term-before-start");
        f.runs.prepare("build-demo").unwrap();
        let body = f
            .runs
            .wrapper_body("build-demo", "exit 1", &BTreeMap::new())
            .replace("sh -c ", "kill -TERM $$\nsh -c ");
        let log = f.runs.log_path("build-demo").display().to_string();
        let script = format!("exec </dev/null >>'{log}' 2>&1\n{body}");
        let spawned = spawn_wrapper(&script, &f.root).unwrap();
        crate::headless::reap_when_it_ends(spawned);
        f.runs.await_started("build-demo").unwrap();

        assert_eq!(f.settle("build-demo"), RunState::Interrupted);
        assert!(!f.runs.exit_path("build-demo").exists());
    }

    /// `HUP` and `INT` come with a closed pane or a Ctrl-C, which reach the
    /// whole group. A command that catches one and exits `0` was cut short, so
    /// the run reads as interrupted, not as passed.
    #[test]
    fn an_interrupt_never_reads_as_passed_even_when_the_command_exits_zero() {
        let f = Fixture::new("int-not-passed");
        let marker = f.root.join("started");
        let wrapper = f.start(
            "build-demo",
            &format!(
                "trap 'exit 0' INT; echo $$ >{}; sleep 60 & wait",
                marker.display()
            ),
        );
        pid_in(&marker);

        // SAFETY: a plain signal to the group this test started.
        unsafe { libc::kill(-(wrapper as i32), libc::SIGINT) };
        assert_eq!(f.settle("build-demo"), RunState::Interrupted);
        assert!(!f.runs.exit_path("build-demo").exists());
    }

    /// A process the `run:` line backgrounded outlives the run's exit being
    /// routed, and cleanup still has to find and stop it.
    #[test]
    fn a_forgotten_run_with_a_backgrounded_child_is_still_found_and_stopped() {
        let f = Fixture::new("forget-group");
        let child_file = f.root.join("child.pid");
        f.start(
            "demo · build",
            &format!("(sleep 60 & echo $! >{})", child_file.display()),
        );
        assert_eq!(f.settle("demo · build"), RunState::Exited(0));
        let child = pid_in(&child_file);

        f.runs.forget("demo · build").unwrap();
        assert_eq!(f.runs.state("demo · build"), RunState::Fresh);
        assert_eq!(f.runs.keys_for_task("demo"), vec!["demo · build"]);
        assert!(
            f.runs.keys_by_task().is_empty(),
            "the foreground reap would stop a listed .group on the next pass"
        );

        for key in f.runs.keys_for_task("demo") {
            f.runs.stop(&key);
        }
        assert!(!crate::headless::alive(child), "the child outlived cleanup");
        assert!(f.runs.keys_for_task("demo").is_empty());
    }

    /// Nothing is kept for a run whose group has emptied, so the directory
    /// does not fill with records of runs that left nothing behind.
    #[test]
    fn forgetting_a_run_that_left_nothing_running_keeps_no_group() {
        let f = Fixture::new("forget-empty");
        f.start("demo · build", "true");
        assert_eq!(f.settle("demo · build"), RunState::Exited(0));
        f.runs.forget("demo · build").unwrap();
        assert!(f.runs.keys_for_task("demo").is_empty());
    }

    /// A run whose process is gone without an exit code — killed, or the machine
    /// went down — is over, and there is no code to route on. Reporting it as
    /// still running would park the task there forever.
    ///
    /// It is `Interrupted` rather than `Exited(1)`, and the difference is the
    /// whole point: a failure routes down `on_fail` and spends an agent turn,
    /// where an interruption routes nowhere and runs the command again. This
    /// used to read as a failure, and a dispatcher stopping at its output
    /// ceiling therefore looked exactly like every suite it killed going red.
    #[test]
    fn a_run_killed_from_outside_reads_as_interrupted() {
        let f = Fixture::new("killed");
        let pid = f.start("bench-demo", "sleep 60");
        crate::headless::kill_group(pid);

        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_secs(10) {
            if f.runs.state("bench-demo") != RunState::Running {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(f.runs.state("bench-demo"), RunState::Interrupted);
    }

    /// A pid file whose process is alive but is not the one that wrote it
    /// reads as interrupted, and nothing is stopped on its account.
    ///
    /// After a reboot the number a run saved can belong to any process at
    /// all. Reading that process as the run would show the task as running
    /// until its timeout, and then stop an unrelated process group.
    ///
    /// The run is started for real, so the file has whatever the wrapper
    /// writes. Only its first line is then swapped for a live decoy's pid,
    /// which is what a recycled pid looks like from here.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_pid_now_held_by_another_process_reads_as_interrupted() {
        let f = Fixture::new("recycled-pid");
        let real = f.start("bench-demo", "sleep 60");
        // Start times are in clock ticks of 10ms. A pid handed out again after
        // a reboot never shares a tick with a live wrapper, but a decoy
        // spawned in the same instant as the wrapper can, and would then
        // match its start time.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut decoy = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();

        let pid_file = f.runs.pid_path("bench-demo");
        let written = std::fs::read_to_string(&pid_file).unwrap();
        let rest: Vec<&str> = written.lines().skip(1).collect();
        let mut forged = format!("{}\n", decoy.id());
        for line in rest {
            forged.push_str(line);
            forged.push('\n');
        }
        std::fs::write(&pid_file, forged).unwrap();

        let state = f.runs.state("bench-demo");
        let decoy_survived = decoy.try_wait().unwrap().is_none();

        crate::headless::kill_group(real);
        let _ = decoy.kill();
        let _ = decoy.wait();

        assert_eq!(
            state,
            RunState::Interrupted,
            "a live process that is not the one that wrote the pid file is not the run"
        );
        assert!(decoy_survived, "reading the state must not stop the decoy");
    }

    /// Cleaning up a run must not signal the group of a live process that only
    /// shares the pid the file names — `stop` and `begin_visit` kill by pid
    /// just as the timeout does.
    #[cfg(target_os = "linux")]
    #[test]
    fn stopping_a_run_leaves_a_process_that_only_shares_its_pid() {
        use std::os::unix::process::CommandExt;
        for visit in [false, true] {
            let f = Fixture::new(if visit {
                "recycled-visit"
            } else {
                "recycled-stop"
            });
            let real = f.start("bench-demo", "sleep 60");
            std::thread::sleep(std::time::Duration::from_millis(50));
            // Its own group leader, as a pid the kernel handed out again to
            // a fresh session would be.
            let mut decoy = std::process::Command::new("sleep")
                .arg("60")
                .process_group(0)
                .spawn()
                .unwrap();
            let pid_file = f.runs.pid_path("bench-demo");
            let written = std::fs::read_to_string(&pid_file).unwrap();
            let start_time = written.lines().nth(1).unwrap().to_string();
            std::fs::write(&pid_file, format!("{}\n{start_time}\n", decoy.id())).unwrap();

            if visit {
                f.runs.begin_visit("bench-demo").unwrap();
            } else {
                f.runs.stop("bench-demo");
            }
            let survived = decoy.try_wait().unwrap().is_none();

            crate::headless::kill_group(real);
            let _ = decoy.kill();
            let _ = decoy.wait();
            assert!(survived, "visit={visit}: the decoy's group was signalled");
        }
    }

    /// A wrapper that could not read its start time leaves the line empty, and
    /// the spawning side fills it in with `lock::started_at`, keeping the
    /// `started` mark. A line the wrapper did fill is not touched.
    ///
    /// The empty line is written by hand because Linux's wrapper always fills
    /// it, so this is how the macOS shape is reached here. Without
    /// `fill_in_start_time` the line stays empty.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_empty_start_time_is_filled_in_from_the_live_pid() {
        let f = Fixture::new("fill-in-start-time");
        let pid = f.start("bench-demo", "sleep 60");
        let expected = crate::lock::started_at(pid).expect("the run's wrapper is alive");
        let pid_file = f.runs.pid_path("bench-demo");

        // The real child appends `started` once. A hand-written file made
        // before that would take a second one.
        while !std::fs::read_to_string(&pid_file).is_ok_and(|raw| raw.contains("started")) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::fs::write(&pid_file, format!("{pid}\n\nstarted\n")).unwrap();
        f.runs.await_started("bench-demo").unwrap();
        let filled = std::fs::read_to_string(&pid_file).unwrap();

        std::fs::write(&pid_file, format!("{pid}\n123.456\nstarted\n")).unwrap();
        f.runs.await_started("bench-demo").unwrap();
        let kept = std::fs::read_to_string(&pid_file).unwrap();

        crate::headless::kill_group(pid);

        assert_eq!(filled, format!("{pid}\n{expected}\nstarted\n"));
        assert_eq!(
            kept,
            format!("{pid}\n123.456\nstarted\n"),
            "a start time the wrapper wrote is the wrapper's"
        );
    }

    /// A running command step's pid file carries the start time that
    /// `lock::started_at` gives for its pid, whether the run is hidden or
    /// shown in a pane.
    ///
    /// That second line is what lets a reader refuse a pid that now belongs
    /// to another process. An empty line makes `lock::is_same_process`
    /// trust the pid alone.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_running_commands_pid_file_holds_the_start_time_of_its_pid() {
        for paned in [false, true] {
            let f = Fixture::new(if paned {
                "start-time-pane"
            } else {
                "start-time"
            });
            let pid = if paned {
                f.start_in_pane("bench-demo", "sleep 60")
            } else {
                f.start("bench-demo", "sleep 60")
            };
            let written = std::fs::read_to_string(f.runs.pid_path("bench-demo")).unwrap();
            let recorded = written.lines().nth(1).unwrap_or_default().to_string();
            let expected = crate::lock::started_at(pid).expect("the run's wrapper is alive");

            crate::headless::kill_group(pid);

            assert_eq!(
                recorded, expected,
                "paned={paned}: the pid file's second line is not the start time of pid {pid}"
            );
        }
    }

    /// A pid file from a binary that recorded no start time is the pid alone,
    /// and a live process at that pid still reads as the run.
    #[test]
    fn a_pid_file_without_a_start_time_still_reads_as_running() {
        let f = Fixture::new("old-pid-file");
        let real = f.start("bench-demo", "sleep 60");
        // `start` returns once the pid can be read, which can be before the
        // child appends its `started` mark. Written over too soon, the file
        // would get that mark back as its second line, read as a start time
        // that does not match, and the run would read as interrupted.
        let pid_path = f.runs.pid_path("bench-demo");
        let began = std::time::Instant::now();
        while !std::fs::read_to_string(&pid_path)
            .unwrap_or_default()
            .lines()
            .any(|line| line == "started")
        {
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "never marked started"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::write(&pid_path, format!("{real}\n")).unwrap();

        let state = f.runs.state("bench-demo");
        crate::headless::kill_group(real);

        assert_eq!(state, RunState::Running);
    }

    /// The read of the exit file and the read of the wrapper's liveness are
    /// two separate moments, and a run that finished between them used to read
    /// as `Interrupted` — which the dispatcher answers by forgetting the run
    /// and starting the command over, so a command step that had passed was
    /// silently re-run and its log rolled aside. Rare, and only under load:
    /// `a_kept_log_is_not_mistaken_for_a_run` hit it once, reading
    /// `Interrupted` off `exit 0`.
    ///
    /// Asserted against the second read itself rather than through `state`,
    /// because the window it closes is a scheduling accident with no portable
    /// way to arrange on demand. What it pins is the reasoning: once the
    /// wrapper is gone the exit file no longer changes, so the answer comes
    /// from reading it again rather than from whichever moment the first read
    /// happened to catch.
    #[test]
    fn a_code_that_landed_before_the_wrapper_died_is_not_an_interruption() {
        let f = Fixture::new("late-exit-read");
        f.start("demo · gate", "exit 0");
        assert_eq!(f.settle("demo · gate"), RunState::Exited(0));

        assert_eq!(
            f.runs.what_a_dead_wrapper_left("demo · gate"),
            RunState::Exited(0),
            "a wrapper writes its code before it dies, so a dead one that \
             wrote a code has a code"
        );

        // With nothing there, the reading it always had: killed, or the
        // machine went down under it, and no code to route on.
        std::fs::remove_file(f.runs.exit_path("demo · gate")).unwrap();
        assert_eq!(
            f.runs.what_a_dead_wrapper_left("demo · gate"),
            RunState::Interrupted
        );
    }

    /// A herdr pane garbles whatever is typed into it past a few hundred
    /// bytes, so the line `script_for_pane` answers with stays short however
    /// long the step's `run:` line, its environment or the project home are:
    /// the wrapper itself lives in a file under the commands directory, and
    /// the line only runs it.
    #[test]
    fn a_paned_steps_typed_line_stays_short_however_long_its_run_line_is() {
        let f = Fixture::new("paned-typed-line-bound");
        let run = format!("echo {}", "x".repeat(4000));
        let mut env = BTreeMap::new();
        env.insert("SPOOLWAY_NOTE".to_string(), "y".repeat(600));

        let script = f.runs.script_for_pane("build-demo", &run, &env).unwrap();

        assert!(
            script.len() <= 512,
            "the typed line is {} bytes, over the 512 a pane takes intact",
            script.len()
        );
        assert!(!script.contains("xxxx"), "the run: line was typed");
    }

    /// The wrapper holds the step's environment, so the file the line runs is
    /// `0600` — including when an earlier arrival at the step left one with
    /// another mode, which `OpenOptions::mode` alone would not reset.
    #[test]
    fn a_paned_steps_wrapper_file_is_private_and_holds_the_run_line() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new("paned-wrapper-mode");
        let key = "build-demo";
        let path = f.runs.script_path(key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "stale").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let script = f
            .runs
            .script_for_pane(key, "echo wrapped-run-line", &BTreeMap::new())
            .unwrap();

        assert!(script.contains(&path.display().to_string()), "{script}");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("echo wrapped-run-line") && !body.contains("stale"));
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    /// The pid `script_for_pane` records has to belong to the run itself, not
    /// to the pane's own shell — a pane's shell outlives every command run in
    /// it, the same way a terminal does, so a real pane feeds many scripts to
    /// one long-lived shell process over its life rather than starting a
    /// fresh one per run the way [`Fixture::start_in_pane`] does for every
    /// other test here. Simulated with a shell whose stdin this test keeps
    /// open past the run's own end, exactly what a live pane's shell does.
    ///
    /// `{ ... } 2>&1 | tee` puts the run's own group on the left of a pipe, a
    /// subshell whose `$$` is inherited from the invoking shell rather than
    /// its own — so the pid the wrapper's first line writes today names that
    /// invoking shell, which is still going long after this command is over.
    #[test]
    fn a_paned_runs_pid_ends_when_the_command_does() {
        let f = Fixture::new("paned-pid-lifetime");
        let key = "build-demo";
        let script = f
            .runs
            .script_for_pane(key, "true", &BTreeMap::new())
            .unwrap();

        let mut pane = std::process::Command::new("sh")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .current_dir(&f.root)
            .spawn()
            .unwrap();
        let mut pane_stdin = pane.stdin.take().unwrap();
        {
            use std::io::Write;
            pane_stdin.write_all(script.as_bytes()).unwrap();
            pane_stdin.flush().unwrap();
        }
        // Left open on purpose: closing it would end the pane's shell on its
        // own and prove nothing about the pid this run recorded.

        assert_eq!(f.settle(key), RunState::Exited(0));

        let pid = f
            .runs
            .read_pid(key)
            .expect("the pid file the wrapper wrote is still there to read");
        // The exit file is the wrapper's last write, so the run's subshell can
        // still be exiting when `settle` returns, and on macOS `alive` asks
        // `kill(2)`, which counts a zombie its parent has not reaped yet. A
        // short grace absorbs both; the pane's own shell never ends at all.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while crate::headless::alive(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !crate::headless::alive(pid),
            "the pid recorded for `{key}` is still alive after the command it \
             names is over — it names the pane's own shell, not the run"
        );

        drop(pane_stdin);
        let _ = pane.wait();
    }

    /// The environment is exported before the `run:` line itself, in the
    /// same one-line form a lane's own environment uses — see
    /// `platform::env_export` — so the command inherits it.
    #[test]
    fn the_wrapper_exports_the_environment_before_the_run() {
        let f = Fixture::new("wrapper-body-env");
        let env = BTreeMap::from([("SPOOLWAY_TASK".to_string(), "add-endpoint".to_string())]);
        let body = f.runs.wrapper_body("build-demo", "true", &env);
        assert!(
            body.contains("export SPOOLWAY_TASK='add-endpoint'\nsh -c '"),
            "{body}"
        );
        assert!(body.ends_with("\ntrue'\n"), "{body}");
    }

    /// Set `path`'s modification time to `ago` before now.
    fn age(path: &Path, ago: Duration) {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - ago)
            .unwrap();
    }

    /// A run with a pid file `ran` old, in a fixture whose last pass was
    /// `since` ago, and the path of that pass's record.
    fn a_run_and_a_record(name: &str, ran: Duration, since: Duration) -> (Fixture, PathBuf) {
        let f = Fixture::new(name);
        std::fs::create_dir_all(f.root.join("commands")).unwrap();
        std::fs::write(f.runs.pid_path("demo · build"), "4242").unwrap();
        age(&f.runs.pid_path("demo · build"), ran);
        let record = f.root.join("last-pass");
        std::fs::write(&record, "").unwrap();
        age(&record, since);
        (f, record)
    }

    /// The last-pass record's time moves forward at every pass, including
    /// when the file is already there and empty: a rewrite of such a file does
    /// not move its time on every platform, so a record left to age would read
    /// every later pass as a gap.
    #[test]
    fn a_pass_moves_the_last_pass_record_to_now() {
        let (f, record) = a_run_and_a_record(
            "record-advances",
            Duration::from_secs(60),
            Duration::from_secs(60),
        );
        f.runs.begin_pass(&record);
        let after = std::fs::metadata(&record).unwrap().modified().unwrap();
        assert!(after.elapsed().unwrap() < Duration::from_secs(10));
        age(&record, Duration::from_secs(60));
        f.runs.end_pass(&record);
        let after = std::fs::metadata(&record).unwrap().modified().unwrap();
        assert!(after.elapsed().unwrap() < Duration::from_secs(10));
    }

    /// A gap before a pass is set aside from every run it ran across, and
    /// not more than the run's own age.
    #[test]
    fn a_gap_before_a_pass_is_set_aside_from_a_running_run() {
        let (f, record) = a_run_and_a_record(
            "gap-credited",
            Duration::from_secs(30 * 60),
            Duration::from_secs(20 * 60),
        );
        f.runs.begin_pass(&record);
        let awake = f.runs.awake_for("demo · build").unwrap();
        assert!(
            awake > Duration::from_secs(9 * 60) && awake < Duration::from_secs(11 * 60),
            "{awake:?}"
        );
    }

    /// Time inside a pass is not a gap. The end of a pass that took ten
    /// minutes finds the record ten minutes old and credits nothing for it.
    #[test]
    fn the_end_of_a_pass_sets_nothing_aside() {
        let (f, record) = a_run_and_a_record(
            "end-credits-nothing",
            Duration::from_secs(30 * 60),
            Duration::from_secs(10 * 60),
        );
        f.runs.end_pass(&record);
        let awake = f.runs.awake_for("demo · build").unwrap();
        assert!(awake > Duration::from_secs(29 * 60), "{awake:?}");
    }

    /// A record that cannot be refreshed keeps its old time, so crediting
    /// the gap against it would credit a larger one at every pass and no
    /// command would ever time out.
    #[cfg(unix)]
    #[test]
    fn nothing_is_set_aside_when_the_record_cannot_be_refreshed() {
        use std::os::unix::fs::PermissionsExt;
        let (f, record) = a_run_and_a_record(
            "record-unwritable",
            Duration::from_secs(30 * 60),
            Duration::from_secs(20 * 60),
        );
        std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o444)).unwrap();
        f.runs.begin_pass(&record);
        let awake = f.runs.awake_for("demo · build").unwrap();
        assert!(awake > Duration::from_secs(29 * 60), "{awake:?}");
    }

    /// Forgetting a run reports a record of time slept it cannot remove,
    /// rather than leaving it to credit the next run of the key.
    #[test]
    fn forgetting_a_run_reports_a_slept_record_it_cannot_remove() {
        let f = Fixture::new("slept-stuck");
        let stuck = f.runs.slept_path("demo · build");
        std::fs::create_dir_all(stuck.join("inside")).unwrap();
        assert!(f.runs.forget("demo · build").is_err());
        assert!(f.runs.prepare("demo · build").is_err());
    }
}
