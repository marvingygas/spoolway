//! Running lanes with no multiplexer: one detached process per turn.
//!
//! Everything the dispatcher decides is unchanged here. It still reconciles a
//! pass from the task file's `stage:` and the live lane list, and it still
//! reaches both through [`crate::mux::Mux`]. What this backend replaces is only
//! *where a lane lives*.
//!
//! ## A turn is a process
//!
//! Under a multiplexer an agent session is resident: it sits in its pane
//! between turns, and a prompt is text typed at something already running.
//! There is nothing to type at here, so a turn is spawned, runs, and exits —
//! which turns out to be the shape the pipeline already has. A step's lane
//! takes one turn and reports; the next step gets a lane of its own.
//!
//! That makes the status question, which is the hard part of any other backend,
//! nearly free: a process that is running is `Working` and one that has exited
//! is `Done`. There is no `Blocked`, because a `--print` run cannot stop and ask
//! — it simply ends, which the dispatcher already reads as "settled with an
//! unchanged stage" and routes to a person.
//!
//! ## What carries a conversation across turns
//!
//! The session id the profile already pins with `{session_id}`. Every profile
//! is validated to pass it (see [`crate::config`]) so that `spoolway eval` can
//! find a transcript afterwards; the same id is what lets a *second* turn
//! reopen the first one's conversation. How a kind spells that is one row of
//! [`crate::agent::ADAPTERS`] — this module knows that lanes resume, and
//! nothing about how any particular binary does it.
//!
//! ## What it costs
//!
//! There is no pane to attach to. Watching a lane means reading its log, and
//! answering one means resuming its session rather than typing at it. Both are
//! offered; live over-the-shoulder observation is not, and is the honest price
//! of the backend.
//!
//! The same price falls on reading a hung turn. A `--print` turn typically
//! buffers its answer until it ends, so the log is silent for exactly as long
//! as the model is working — indistinguishable from a hang. Nothing watches a
//! busy lane any more, on this backend or any other: a turn that never exits
//! just sits there, process and pane both, until a person happens to look.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::mux::{Lane, LaneSpec, LaneStatus, Mux, TurnEnd, Workspace, branch_slug, cut_worktree};

/// Where lane records live, under the project's home directory — see
/// [`crate::repo::Repo::headless_dir`]. The logs are in [`LOGS_DIR`] inside it.
pub(crate) const LANE_DIR: &str = "headless";

/// The folder inside [`LANE_DIR`] that holds every lane's log.
pub(crate) const LOGS_DIR: &str = "logs";

/// The logs folder of the lane folder `lane_dir`. The one spelling shared by
/// [`Headless`] and the retention sweep.
pub(crate) fn logs_dir_in(lane_dir: &Path) -> PathBuf {
    lane_dir.join(LOGS_DIR)
}

/// The environment variable that picks this backend: `headless` runs lanes on
/// it, and any other value, or none, runs herdr — see `crate::mux::backend`.
///
/// This backend runs no multiplexer, so nothing draws the board anywhere a
/// person could see it; every end-to-end suite needs exactly that, since CI
/// has no multiplexer to run herdr against. There is no config key for it, so
/// a project cannot be edited onto an invisible run by mistake. `fixture.sh`
/// and `scaffold.sh` export `headless` here, which is the harness saying it
/// means it. A few suites export another value for a stretch to run herdr.
pub(crate) const TEST_BACKEND_ENV: &str = "SPOOLWAY_TEST_BACKEND";

/// Marks a workspace that owns the checkout under it, and may therefore have it
/// removed. The other kind borrows somebody else's checkout — a plan closeout
/// running in place — and removing that would take a person's own worktree.
const OWNED: &str = "worktree";
const BORROWED: &str = "checkout";

/// The no-multiplexer backend.
#[derive(Debug, Clone)]
pub struct Headless {
    /// The project root: where the tracked control plane lives.
    root: PathBuf,
    /// Where task worktrees are cut.
    worktree_root: PathBuf,
    /// Where lane records live, with `logs/` inside — see
    /// [`crate::repo::Repo::headless_dir`]. Handed in at construction rather
    /// than resolved from `$HOME` on every call, the same way `worktree_root`
    /// is, so a test fixture points it at a scratch directory and nothing
    /// under test ever touches the real one.
    lanes_dir: PathBuf,
}

/// One lane, as it survives between dispatch passes.
///
/// On disk because a pass keeps nothing in memory between one and the next: a
/// dispatcher restarted mid-flight, or one that crashed and was started again,
/// has to see the lanes the last one left running. Everything the
/// dispatcher reads back out of [`Lane`] is here, plus what a *second* turn
/// needs — the args the first one ran with, so resuming is a rewrite of them
/// rather than a re-render nothing has kept the inputs for.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    name: String,
    /// What the pid and exit files are named by — see [`crate::mux::run_key`].
    /// Blank in a record an older binary wrote, whose files are named by
    /// `name`: see [`Record::key`].
    #[serde(default)]
    key: String,
    kind: String,
    pane_id: String,
    workspace_id: String,
    tab_id: String,
    cwd: PathBuf,
    /// The rendered opening args, including the `--session-id` that pins the
    /// conversation every later turn reopens.
    args: Vec<String>,
    env: BTreeMap<String, String>,
    path_prefix: Option<PathBuf>,
    /// The role this lane plays. A multiplexer puts it on the pane; with no
    /// pane to put it on it goes at the head of each turn in the log, which is
    /// the same job — telling whoever is reading which of six agents wrote this.
    #[serde(default)]
    label: String,
    /// Turns spawned so far. Zero means started but never prompted, which is
    /// [`LaneStatus::Idle`] — but only ever as the answer left when no turn has
    /// written a pid or an exit code. This is written after the turn it counts,
    /// so it lags a crash and never decides on its own whether one is running:
    /// see [`Headless::status`].
    turns: u32,
}

impl Record {
    /// The name this lane's pid and exit files carry.
    ///
    /// A routine's copies share one lane name, so the files are kept apart by
    /// the numbered id instead. A record written before that has no key, and
    /// its lane's files were named by its name, so that is what it answers.
    fn key(&self) -> &str {
        match self.key.is_empty() {
            true => &self.name,
            false => &self.key,
        }
    }
}

impl Headless {
    /// `lane_dir` is where lane records live, and holds the `logs/` folder —
    /// [`crate::repo::Repo::headless_dir`] for every real caller.
    /// `home` is [`crate::repo::Repo::home`], the project's home as already
    /// settled: dispatched checkouts are cut under it.
    pub fn new(root: &Path, home: &Path, lane_dir: PathBuf) -> Headless {
        Headless {
            root: root.to_path_buf(),
            worktree_root: home.join(crate::mux::WORKTREES_DIR),
            lanes_dir: lane_dir,
        }
    }

    fn lane_dir(&self) -> PathBuf {
        self.lanes_dir.clone()
    }

    /// Where this backend cuts `branch`'s checkout. The one place the path is
    /// worked out: [`Mux::cut_path`] answers it to a cut running beside the
    /// pass, and [`Mux::create_workspace`] adopts what that cut made only if
    /// the two agree.
    fn checkout_path(&self, branch: &str) -> PathBuf {
        self.worktree_root.join(branch_slug(branch))
    }

    fn record_path(&self, name: &str) -> PathBuf {
        self.lane_dir().join(format!("{name}.json"))
    }

    /// A lane's whole output, across every turn it has taken.
    ///
    /// Appended to rather than replaced, and deliberately outliving the record:
    /// when a lane is torn down its transcript is the only account of what it
    /// did, and a person looking into a task that went wrong is looking for
    /// exactly that.
    ///
    /// Named by the lane's run key, as its pid and exit files are, so each
    /// copy of a routine keeps its own transcript under the lane they share.
    ///
    /// Kept under [`LOGS_DIR`] so [`Headless::records`] lists a folder that
    /// holds only running lanes' records: a log outlives its lane, so beside
    /// the records the listing would grow with every lane ever run.
    fn log_path(&self, name: &str) -> PathBuf {
        self.logs_dir().join(format!("{name}.log"))
    }

    /// Where every lane's log lives. [`crate::retain`] reaches it through
    /// [`logs_dir_in`] and sweeps it file by file.
    fn logs_dir(&self) -> PathBuf {
        logs_dir_in(&self.lane_dir())
    }

    /// Moves logs that an older binary left at the top level of the lane
    /// folder into [`Headless::logs_dir`]. Run from every listing of the
    /// folder and a no-op once nothing is left to move. A failed move leaves
    /// the log where it was and is retried on the next listing.
    ///
    /// A log whose name is already taken in `logs/` stays where it is.
    /// Renaming over it would replace the newer transcript with the older
    /// one, which happens while a dispatcher still running the old binary
    /// appends to the top-level file beside a new binary that has started
    /// writing into `logs/`. [`Headless::read`] falls back to the top-level
    /// file for a lane nobody has listed yet.
    fn adopt_old_logs(&self, entries: &[std::fs::DirEntry]) {
        let old: Vec<_> = entries
            .iter()
            .filter(|entry| entry.path().extension().is_some_and(|e| e == "log"))
            .collect();
        if old.is_empty() || std::fs::create_dir_all(self.logs_dir()).is_err() {
            return;
        }
        for entry in old {
            let to = self.logs_dir().join(entry.file_name());
            if !to.exists() {
                let _ = std::fs::rename(entry.path(), to);
            }
        }
    }

    /// The pid and exit files a turn's shell writes — see
    /// [`crate::runfiles::RunFiles`], shared with [`crate::command_step::Runs`]
    /// which tracks a run the same way under its own directory.
    fn run_files(&self) -> crate::runfiles::RunFiles {
        crate::runfiles::RunFiles::new(self.lane_dir())
    }

    /// Written by a turn's shell as its last act, so its presence means the turn
    /// is over however the process ended.
    ///
    /// This is also what makes the liveness check safe against pid reuse: a pid
    /// that has been recycled to something unrelated would read as alive, but a
    /// finished turn has already said so here.
    fn exit_path(&self, name: &str) -> PathBuf {
        self.run_files().exit_path(name)
    }

    fn pid_path(&self, name: &str) -> PathBuf {
        self.run_files().pid_path(name)
    }

    fn load(&self, name: &str) -> Result<Record> {
        let raw = std::fs::read_to_string(self.record_path(name))
            .with_context(|| format!("no headless lane `{name}`"))?;
        serde_json::from_str(&raw)
            .with_context(|| format!("lane record for `{name}` is unreadable"))
    }

    fn save(&self, record: &Record) -> Result<()> {
        std::fs::create_dir_all(self.lane_dir())?;
        crate::task::write_atomic(
            &self.record_path(&record.name),
            &serde_json::to_string_pretty(record)?,
        )
    }

    fn records(&self) -> Vec<Record> {
        let Ok(entries) = std::fs::read_dir(self.lane_dir()) else {
            return Vec::new();
        };
        let entries: Vec<_> = entries.filter_map(|entry| entry.ok()).collect();
        self.adopt_old_logs(&entries);
        entries
            .into_iter()
            .filter(|entry| entry.path().extension().is_some_and(|e| e == "json"))
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .filter_map(|raw| serde_json::from_str::<Record>(&raw).ok())
            .collect()
    }

    /// What the multiplexer would have told us about this lane.
    ///
    /// The files on disk are asked before `turns` is, and that order is the
    /// whole of the answer. `prompt` spawns the turn and only then increments
    /// `turns` and saves, so a dispatcher that dies inside that window leaves a
    /// record saying `0` over a process that is really running. Reading `turns`
    /// first called that lane `Idle`, `Idle` is settled, and the next
    /// dispatcher nudged a lane that was never idle — opening a second turn
    /// beside the live one. Whether a turn is running is a question about the
    /// process, so the process is what decides it.
    fn status(&self, record: &Record) -> LaneStatus {
        // Asked in this order on purpose. The exit file is written last by the
        // turn itself, so it is authoritative; the pid is only consulted for a
        // turn that has not said it finished.
        if self.exit_path(record.key()).exists() {
            return LaneStatus::Done;
        }
        if self.read_pid(record.key()).is_some_and(alive) {
            return LaneStatus::Working;
        }
        // Recorded but never spawned: no turn has written a pid and none has
        // left an exit code, which is precisely what `Idle` is documented to
        // mean. The dispatcher starts a lane and prompts it in the same breath,
        // so this is only ever seen between those two calls.
        if record.turns == 0 {
            return LaneStatus::Idle;
        }
        // Gone without writing an exit code: killed, or the machine went down
        // under it. Either way the turn is not running.
        LaneStatus::Done
    }

    /// How the lane's last turn ended, when it is over. See [`Mux::turn_end`].
    ///
    /// An exit file that holds no number counts as no code, the same as a
    /// turn that never wrote one. The turn's number is the count `prompt`
    /// raises for each turn it spawns, so a person's prompt numbers its turn
    /// as the dispatcher's does.
    fn end_of_turn(&self, record: &Record) -> Option<(u32, TurnEnd)> {
        if self.status(record) != LaneStatus::Done {
            return None;
        }
        let code = std::fs::read_to_string(self.exit_path(record.key()))
            .ok()
            .and_then(|raw| raw.trim().parse::<i32>().ok());
        let end = match code {
            Some(0) => TurnEnd::Clean,
            Some(code) => TurnEnd::Failed(code),
            None => TurnEnd::Lost,
        };
        Some((record.turns, end))
    }

    fn read_pid(&self, name: &str) -> Option<u32> {
        self.run_files().read_pid(name)
    }

    /// Spawn one turn: the agent, its args, and the prompt it is to answer.
    ///
    /// Everything runs under one `sh`, which is what makes a turn observable
    /// from another process: the shell records its own pid before starting the
    /// agent and the agent's exit code after it, so "is this lane working" is a
    /// question about files rather than about a child this process would have to
    /// still be alive to have.
    fn spawn(&self, record: &Record, args: &[String], prompt: &str) -> Result<u32> {
        std::fs::create_dir_all(self.lane_dir())?;
        std::fs::create_dir_all(self.logs_dir())?;

        // A stale exit code would make the turn about to start look finished
        // before it has written a line.
        self.run_files().clear(record.key())?;

        let mut script = String::new();

        // stdin from /dev/null, not left attached: an agent that finds no stdin
        // and was not told so waits on it — claude stalls three seconds and says
        // as much — and a pipeline pays that on every turn it ever runs.
        script.push_str(&format!(
            "exec </dev/null >>{} 2>&1\n",
            crate::platform::quote(&self.log_path(record.key()).display().to_string())
        ));
        script.push_str(&format!(
            "echo $$ >{}\n",
            crate::platform::quote(&self.pid_path(record.key()).display().to_string())
        ));

        // A PATH prefix goes on first, because the agent is resolved through
        // this PATH — the same mechanism a herdr lane gets, so one story covers
        // both backends rather than two. A real run puts the dispatcher's own
        // folder here; the tests use it to put a stand-in agent in front of
        // the real one.
        if let Some(prefix) = &record.path_prefix {
            script.push_str(&crate::platform::path_export(prefix));
            script.push('\n');
        }
        // The same one-line export a herdr lane gets, from the same place — a
        // lane's environment is how `spoolway report` knows which task it
        // belongs to, and two spellings of it would be two ways to lose it.
        if !record.env.is_empty() {
            script.push_str(&crate::platform::env_export(&record.env));
            script.push('\n');
        }
        // A threshold the dispatcher's own shell exports reaches every lane
        // through the inherited environment. A model with no `compact_ctx`
        // sends nothing, so the variable is dropped here rather than left to
        // set a threshold the model never chose.
        if let Some(crate::agent::Compaction::PercentEnv(var)) =
            crate::agent::adapter(&record.kind).and_then(|adapter| adapter.compaction.as_ref())
            && !record.env.contains_key(*var)
        {
            script.push_str(&format!("unset {var}\n"));
        }

        // Both values go through `printf`'s arguments rather than into its
        // format string: a label is a prompt name today, and a `%` finding its
        // way into a format is a turn that logs nonsense or nothing.
        script.push_str(&format!(
            "printf '\\n=== turn %s (%s) ===\\n' {} {}\n",
            record.turns + 1,
            crate::platform::quote(&record.label)
        ));

        // The kind's own name unless its row says the executable is called
        // something else. `start_lane` already refused a kind with no
        // headless row, so the adapter is always found here; the fallback to
        // `record.kind` is only for a row that somehow vanished from the
        // table between then and now.
        let program = crate::agent::adapter(&record.kind)
            .map(crate::agent::Adapter::program)
            .unwrap_or(&record.kind);
        let mut command = vec![crate::platform::quote(program)];
        command.extend(args.iter().map(|arg| crate::platform::quote(arg)));
        command.push(crate::platform::quote(prompt));
        let command_line = command.join(" ");
        let exit_path = crate::platform::quote(&self.exit_path(record.key()).display().to_string());

        script.push_str(&command_line);
        script.push('\n');
        // Last, so that its existence means the turn is genuinely over.
        script.push_str(&format!("echo $? >{exit_path}\n"));

        // `libc::setsid()`, called in the child between fork and exec, so the
        // turn outlives the dispatcher that started it. It also makes the shell
        // a process-group leader, which is what lets `stop_lane` take the agent
        // down with it instead of orphaning it. What we address the turn by
        // afterwards is the pid its own shell writes down.
        let spawned =
            spawn_detached_shell(&script, &record.cwd).context("could not spawn a lane")?;
        reap_when_it_ends(spawned);

        match await_pid_file(|| self.read_pid(record.key())) {
            Some(pid) => Ok(pid),
            None => bail!(
                "lane `{}` was spawned but never reported a pid — see {}",
                record.name,
                self.log_path(record.key()).display()
            ),
        }
    }

    /// End a turn, and the agent under it.
    fn kill(&self, record: &Record) {
        if let Some(pid) = self.read_pid(record.key()) {
            kill_group(pid);
        }
    }
}

/// Collect a detached child once its turn is over, without waiting here.
///
/// `libc::setsid()` runs inside the same fork `Command::spawn` already makes,
/// right before it execs into `sh` — there is no second process the way the
/// external `setsid(1)` binary sometimes forked one, so the turn is
/// unconditionally this process's own direct child, however detached its
/// session is.
///
/// A child nobody ever waits on becomes a zombie when it exits: the processes
/// are gone, the pid is not. That cost nothing while a pass was its own
/// short-lived process, because the turn was reparented to init the moment the
/// pass ended and init reaps what it inherits. A dispatcher runs for days, and
/// would hold one pid per lane it had ever started — with `/proc/<pid>` still
/// there, which is exactly what a watchdog checking whether it killed something
/// reads to decide it has not.
///
/// So a thread does the waiting: it blocks for the length of the turn and then
/// collects it. One thread per lane that is running, and none per lane that has
/// finished.
pub(crate) fn reap_when_it_ends(mut child: std::process::Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// Wait briefly for a detached process to write its pid file, `None` if it
/// never does.
///
/// Shared with [`crate::command_step`], the same way [`reap_when_it_ends`]
/// is: the shell writes its own pid to disk because a pid known only to the
/// `Child` this process holds cannot be read by a *different* process on a
/// later pass, which is exactly who needs it — this process already has it,
/// straight off the `Child` [`Headless::spawn`] just got back. Five seconds is
/// far past a shell's startup and far short of a person noticing; the caller
/// says what never arriving means.
pub(crate) fn await_pid_file(mut read: impl FnMut() -> Option<u32>) -> Option<u32> {
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(5) {
        if let Some(pid) = read() {
            return Some(pid);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    None
}

/// Why this backend refuses to start anywhere but Unix, and what to do
/// instead — the same shape [`crate::mux::Herdr::unavailable`] already
/// answers with: what is missing, and what works in its place.
const NOT_UNIX: &str = "headless lanes need `libc::setsid()` to detach a turn, and this \
     platform has no such syscall. dispatch through a multiplexer instead: leave \
     `SPOOLWAY_TEST_BACKEND` unset or set to anything but `headless`.";

/// Spawn `sh -c script` detached in `cwd`: `libc::setsid()`, called in the
/// child between fork and exec — see [`crate::command_step`]'s own copy of
/// this for why the syscall replaces the `setsid(1)` binary macOS does not
/// ship. `pub(crate)` rather than private: [`crate::dispatch`]'s own test
/// double for a paned backend detaches its fake run the same way, so it
/// exercises this real code path instead of a second copy of it. Only ever
/// reached on Unix in production: [`Headless::is_available`] refuses this
/// backend everywhere else.
#[cfg(unix)]
pub(crate) fn spawn_detached_shell(script: &str, cwd: &Path) -> Result<std::process::Child> {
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
        .map_err(Into::into)
}

/// End the whole process group `pid` leads, insisting only if asking fails.
///
/// Shared with [`crate::command_step`], which detaches its runs the same way and
/// needs them to go down the same way: one implementation, so a background
/// command left running at cleanup is reached exactly as an agent is.
///
/// The leader exiting does not empty its group: a turn that backgrounded a
/// server and ended normally leaves the server running in a leaderless group,
/// which is exactly what the leader's own liveness cannot see. So membership is
/// what decides whether there is anything left to signal — and it is also the
/// pid-reuse guard, since a recycled pid is only a group again if something new
/// leads one under the same number.
///
/// It returns when the group is gone, not when the signal has been sent. Every
/// caller's next line assumes the processes are down — `cleanup` removes the
/// worktree one was writing into, and the dispatcher routes the task onwards —
/// so a function that only *asks* would be a promise none of them could keep.
#[cfg(unix)]
pub fn kill_group(pid: u32) {
    // Group 0 is "everything in *our* group": the dispatcher, and every lane
    // under it. No lane's group is ever numbered that low, so a pid this small
    // is a bug somewhere upstream, and the blast radius of humouring it is the
    // whole run.
    if pid <= 1 || !group_alive(pid) {
        return;
    }
    signal_group(pid, libc::SIGTERM);
    // Give it a moment to go on its own before insisting.
    if settles_within(pid, std::time::Duration::from_secs(1)) {
        return;
    }
    signal_group(pid, libc::SIGKILL);
    // Not instant either: SIGKILL is delivered, and then the kernel tears the
    // processes down. Waiting out that gap is the difference between `stop`
    // and a suggestion.
    settles_within(pid, std::time::Duration::from_secs(5));
}

/// The negative pid is the whole process group: the shell is its leader thanks
/// to `setsid`, and signalling only the shell would leave the agent running
/// with nothing watching it.
///
/// A syscall rather than `kill(1)`, and the distinction is not academic. procps
/// takes `-TERM -1234` as two signal options rather than a signal and a group,
/// and refuses it — on the distro where that is the `kill` on PATH, every
/// `stop` in this file quietly did nothing and every lane outlived the
/// dispatcher. `lock.rs` has the same story about `kill -0`: a process-control
/// path that depends on which binary a machine happens to ship is a path that
/// is right until it is silently, invisibly wrong.
#[cfg(unix)]
fn signal_group(pid: u32, signal: i32) {
    // SAFETY: `kill` is async-signal-safe and takes no pointers; the worst a
    // wrong argument earns is ESRCH or EPERM, which is why the result is not
    // worth reading — the polling below is the real answer.
    unsafe { libc::kill(-(pid as i32), signal) };
}

/// Poll until nothing is left in the group, or the deadline passes. `true` if
/// it went.
///
/// The interval backs off geometrically from 20ms rather than staying fixed
/// there: `group_alive` below is a full scan of `/proc` on Linux, and the
/// ordinary case is a process that dies within the first poll or two of a signal —
/// paying for up to 300 of those scans at a flat 20ms, which the six-second
/// `SIGKILL` patience worked out to, bought nothing over checking less often
/// once the first few checks have already come back "still there".
#[cfg(unix)]
fn settles_within(pid: u32, patience: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + patience;
    let mut interval = std::time::Duration::from_millis(20);
    const MAX_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
    while std::time::Instant::now() < deadline {
        if !group_alive(pid) {
            return true;
        }
        std::thread::sleep(interval);
        interval = (interval * 2).min(MAX_INTERVAL);
    }
    !group_alive(pid)
}

/// Is anything still running in this process group?
///
/// The same `/proc` [`alive`] reads, for the same reason: a zombie is a process
/// that has already stopped running and is only waiting to be reaped, and
/// counting one as a member would mean waiting out the full patience above
/// every time — the leader is this process's own child, so nothing reaps it
/// until the test or the dispatcher does.
#[cfg(target_os = "linux")]
pub(crate) fn group_alive(pid: u32) -> bool {
    let group = pid.to_string();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            return false;
        };
        // `pid (comm) state ppid pgrp …`, and comm may itself contain spaces
        // and parentheses, so every field is counted from the *last* `)`.
        let Some((_, rest)) = stat.rsplit_once(')') else {
            return false;
        };
        let mut fields = rest.split_whitespace();
        let state = fields.next();
        let pgrp = fields.nth(1);
        state != Some("Z") && pgrp == Some(group.as_str())
    })
}

/// Is anything still running in this process group?
///
/// Every Unix that is not Linux has no `/proc` to scan, so the kernel is asked
/// instead: signal `0` to `-pgid` is delivered to nobody and succeeds if any
/// member could be signalled. `EPERM` still means the group exists, merely
/// belonging to someone else; only `ESRCH` means it is gone.
///
/// Unlike the `/proc` scan a zombie counts as alive here. That is harmless:
/// the leaders this is asked about are reaped ([`reap_when_it_ends`], or init
/// once the process that started it has exited), so the group empties the moment its last real member dies.
///
/// Without this, `kill_group` read every group as already gone on a Mac and
/// returned before sending a single signal.
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn group_alive(pid: u32) -> bool {
    // `kill(-0, 0)` is `kill(0, 0)`: the caller's own group, which is always
    // there. A pid that does not fit an `i32` would wrap negative and name
    // some other group, or all of them.
    let Ok(pgid) = i32::try_from(pid) else {
        return false;
    };
    if pgid == 0 {
        return false;
    }
    // SAFETY: signal 0 takes no pointers and delivers nothing.
    let rc = unsafe { libc::kill(-pgid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Is this pid a live process?
///
/// `/proc` rather than `kill -0`, because it also answers the question `kill -0`
/// cannot: a zombie is still signallable and is not still running. In practice
/// `setsid` means init reaps our turns and no zombie is ever seen, which is
/// exactly why this must not be the thing keeping that true.
#[cfg(target_os = "linux")]
pub fn alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // `stat` is `pid (comm) state …`, and comm may itself contain spaces and
    // parentheses — so the state is the first field after the *last* `)`.
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .is_some_and(|state| state != "Z")
}

/// macOS has no `/proc`, so the answer comes from [`crate::lock::is_running`]
/// instead, which asks the kernel with `kill(2)` signal `0`.
#[cfg(not(target_os = "linux"))]
pub fn alive(pid: u32) -> bool {
    crate::lock::is_running(pid)
}

/// Whether a lane recorded under `lane_dir` — [`crate::repo::Repo::headless_dir`]
/// for every real caller — is still working from inside `home`, mirroring
/// exactly what [`Headless::status`] itself trusts to call a lane
/// [`LaneStatus::Working`]: not merely a record on disk, and not a pid this
/// same run already wrote an exit code for, but a process [`alive`] still
/// finds running. Built standalone, off `lane_dir` alone, rather than a
/// whole [`Headless`] — its `root` and `worktree_root` play no part in this
/// answer, and the one caller outside this module, `crate::repo`'s own
/// `any_worktree_in_use`, is asking on behalf of `spoolway init`'s workspace
/// menu, about a clone's own folder it is about to move elsewhere.
///
/// A worktree is never live enough to block a move merely by existing —
/// `git worktree repair` is what carries the merely idle ones across —
/// only one a lane is actually still working in blocks it at all,
/// independently of whether the dispatcher that started that lane is
/// itself still running: a headless lane survives its own dispatcher's
/// death by design (see `disaster.sh`'s own kill cases), so asking only
/// [`crate::lock::Lock::holder`] would miss exactly the lane this exists to
/// catch.
pub(crate) fn lane_working_under(lane_dir: &Path, home: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(lane_dir) else {
        return false;
    };
    let run_files = crate::runfiles::RunFiles::new(lane_dir.to_path_buf());
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|raw| serde_json::from_str::<Record>(&raw).ok())
        .any(|record| {
            record.cwd.starts_with(home)
                && !run_files.exit_path(record.key()).exists()
                && run_files.read_pid(record.key()).is_some_and(alive)
        })
}

/// The id a workspace is addressed by afterwards.
///
/// It carries the checkout path rather than pointing at a table holding one:
/// a workspace is a directory here, and an id that already says which one
/// cannot go stale against a registry, be lost when a record is cleaned up, or
/// mean something different in the next pass.
fn workspace_id(kind: &str, path: &Path) -> String {
    format!("headless:{kind}:{}", path.display())
}

/// The path back out of a workspace id, and whether it is ours to remove.
fn workspace_path(id: &str) -> Option<(&str, PathBuf)> {
    let rest = id.strip_prefix("headless:")?;
    let (kind, path) = rest.split_once(':')?;
    Some((kind, PathBuf::from(path)))
}

impl Mux for Headless {
    fn name(&self) -> &'static str {
        "headless"
    }

    fn is_available(&self) -> bool {
        // Nothing to connect to — the question is only whether a lane could be
        // written down and detached. Detaching is `libc::setsid()`, which
        // exists only on Unix, so the only other way left for this backend to
        // be unavailable is a lane directory it cannot write to.
        cfg!(unix) && std::fs::create_dir_all(self.lane_dir()).is_ok()
    }

    fn unavailable(&self) -> String {
        if !cfg!(unix) {
            return NOT_UNIX.to_string();
        }
        format!(
            "headless lanes cannot be started here: `{}` must be writable",
            self.lane_dir().display()
        )
    }

    /// No. A turn that has ended is a process that has exited, so a lane waiting
    /// on a person is holding nothing — and a worker slot it kept would be a
    /// slot spent on an approval somebody has not got to yet.
    fn resident_while_waiting(&self) -> bool {
        false
    }

    fn turn_end(&self, name: &str) -> Option<(u32, TurnEnd)> {
        self.end_of_turn(&self.load(name).ok()?)
    }

    fn list_lanes(&self) -> Result<Vec<Lane>> {
        // No ownership test to make: unlike a multiplexer, which is full of
        // sessions a person started by hand, this directory holds exactly the
        // lanes spoolway wrote into it and nothing else can appear in it.
        Ok(self
            .records()
            .into_iter()
            .map(|record| Lane {
                status: self.status(&record),
                name: record.name,
                kind: record.kind,
                pane_id: record.pane_id,
                tab_id: record.tab_id,
                workspace_id: record.workspace_id,
                cwd: record.cwd,
                // Neither herdr concept exists here: a headless lane is a
                // directory of files, not a pane herdr is minding a launch or
                // a readiness wait for.
                launch_pending: None,
                interactive_ready: None,
            })
            .collect())
    }

    fn create_workspace(
        &self,
        cwd: &Path,
        branch: &str,
        base: &str,
        _label: &str,
    ) -> Result<Workspace> {
        let path = self.checkout_path(branch);
        cut_worktree(cwd, &path, branch, base)?;

        Ok(Workspace {
            workspace_id: workspace_id(OWNED, &path),
            pane_id: new_pane_id(&path),
            tab_id: None,
            checkout_path: path,
        })
    }

    fn cut_path(&self, branch: &str) -> Option<PathBuf> {
        Some(self.checkout_path(branch))
    }

    fn remove_workspace(&self, id: &str) -> Result<()> {
        let Some((kind, path)) = workspace_path(id) else {
            bail!("`{id}` is not a headless workspace id");
        };
        // The trait says never to call this for a borrowed checkout. Refusing
        // rather than trusting that, because the cost of being wrong is a
        // person's own worktree.
        if kind != OWNED {
            bail!(
                "workspace `{id}` borrows a checkout it does not own — removing it would take \
                 somebody else's worktree"
            );
        }
        crate::mux::remove_worktree(&self.root, &self.worktree_root, &path)
    }

    /// The fallback cleanup takes when [`Mux::remove_workspace`] fails. The
    /// trait's default does nothing, which on this backend left a worktree
    /// registered while the task archived as cleaned up.
    fn remove_checkout(&self, path: &Path) -> Result<()> {
        crate::mux::remove_worktree(&self.root, &self.worktree_root, path)
    }

    /// Nothing to close: a workspace that owns no worktree is a directory
    /// somebody else's, and this backend put no window around it.
    fn close_workspace(&self, _id: &str) -> Result<()> {
        Ok(())
    }

    fn close_tab(&self, _id: &str) -> Result<()> {
        Ok(())
    }

    fn create_pane(&self, cwd: &Path, _label: &str) -> Result<Workspace> {
        Ok(Workspace {
            workspace_id: workspace_id(BORROWED, cwd),
            pane_id: new_pane_id(cwd),
            tab_id: None,
            checkout_path: cwd.to_path_buf(),
        })
    }

    /// A place for a lane to run, which here is a name and a directory that
    /// exists. The directory is checked because the dispatcher reads a failure
    /// here as "this task file came from another machine" and cuts a fresh
    /// worktree — which is the right answer for a checkout that is gone.
    fn split_pane(&self, _parent: &str, cwd: &Path) -> Result<String> {
        if !cwd.is_dir() {
            bail!(
                "{} is not a directory, so no lane can be run in it",
                cwd.display()
            );
        }
        Ok(new_pane_id(cwd))
    }

    fn close_pane(&self, pane_id: &str) -> Result<()> {
        // A pane with no lane in it is the ordinary case, not an error: the
        // dispatcher takes a pane back when a launch fails, and that pane never
        // held anything.
        for record in self.records() {
            if record.pane_id == pane_id {
                self.kill(&record);
                let _ = std::fs::remove_file(self.record_path(&record.name));
            }
        }
        Ok(())
    }

    /// Write the lane down. Nothing is spawned yet — a turn is a process, and
    /// the lane has not been given anything to answer.
    fn start_lane(&self, spec: &LaneSpec<'_>, _tick: &mut dyn FnMut()) -> Result<()> {
        // Refused here rather than at the first prompt: a kind nobody has
        // established headless flags for would otherwise be launched with a
        // guessed one, and a guess at `--resume` loses a lane's context without
        // saying so.
        let adapter = crate::agent::adapter(spec.kind);
        if adapter.and_then(|a| a.headless.as_ref()).is_none() {
            bail!(
                "`{}` cannot run headless: spoolway does not know how to hand it a prompt and \
                 reopen its session. run this project under a multiplexer \
                 (leave `SPOOLWAY_TEST_BACKEND` unset), or use one of the kinds that \
                 can: {}",
                spec.kind,
                headless_kinds()
            );
        }

        // A step revisited while its old lane is still finishing a turn starts
        // under the same name, and writing the new record over the old one
        // would orphan that process: its pid file is keyed by the same task and
        // step, so the new lane would read as working, then settle on its own
        // exit without ever reporting. Refused as `PaneBusy` instead, before
        // the dispatcher has moved the task or counted a launch: it waits for
        // the turn to end and starts again. This start used to overwrite the
        // record, and the plain error `prompt` then returned, after the stage
        // move, read as an agent dying at launch and sent the task to
        // `blocked`.
        if let Ok(old) = self.load(spec.name)
            && self.status(&old) == LaneStatus::Working
        {
            return Err(anyhow::Error::new(crate::mux::PaneBusy {
                pane_id: old.pane_id.clone(),
                mid_turn: true,
            })
            .context(format!(
                "lane `{}` is still finishing a turn — it cannot be started again until it ends",
                spec.name
            )));
        }

        self.save(&Record {
            name: spec.name.to_string(),
            key: spec.key.to_string(),
            kind: spec.kind.to_string(),
            pane_id: spec.pane_id.to_string(),
            // Neither exists here, and both are only ever handed back to this
            // backend, which ignores them.
            workspace_id: String::new(),
            tab_id: String::new(),
            // The pane the dispatcher just cut says where this lane belongs.
            // It matters beyond running the process there: `lane.cwd` is what
            // the dispatcher checks to leave a branch alone while a lane works
            // in its checkout, and how a lane that might belong to another
            // project is told apart from ours.
            cwd: pane_cwd(spec.pane_id).unwrap_or_else(|| self.root.clone()),
            args: spec.args.to_vec(),
            env: spec.env.clone(),
            path_prefix: spec.path_prefix.map(Path::to_path_buf),
            label: spec.label.to_string(),
            turns: 0,
        })
    }

    fn prompt(&self, name: &str, text: &str) -> Result<()> {
        let mut record = self.load(name)?;

        // A turn still running is not to be disturbed. Under a multiplexer this
        // is a race the pane arbitrates by putting the text in an input box;
        // here a second process would open the same session twice.
        if self.status(&record) == LaneStatus::Working {
            bail!("lane `{name}` is mid-turn — nothing may be sent to it until it ends");
        }

        let adapter = crate::agent::adapter(&record.kind)
            .filter(|adapter| adapter.headless.is_some())
            .with_context(|| format!("`{}` cannot run headless", record.kind))?;

        // The first turn opens the session the lane is pinned to; every later
        // one reopens it, which for some kinds is the same args, for others a
        // rewrite, and for others again a subcommand appended after the print
        // form. Which is which — and in what order — is the adapter's business.
        let args = adapter
            .headless_args(&record.args, record.turns > 0)
            .with_context(|| format!("`{}` cannot run headless", record.kind))?;

        self.spawn(&record, &args, text)?;
        record.turns += 1;
        self.save(&record)
    }

    fn read(&self, name: &str, lines: usize) -> Result<String> {
        // The log is named by the run key, so a routine's copies each keep
        // their own: a lane called for a routine reads the live copy's log,
        // never an earlier copy's. A running lane's record holds the key. A
        // stopped one's is worked out from the queue, and a name that names
        // no live task is tried as it stands, as is a log an older binary
        // named by the lane name.
        let key = match self.load(name) {
            Ok(record) => record.key().to_string(),
            Err(_) => crate::repo::Repo::discover(&self.root)
                .map(|repo| crate::mux::lane_key(name, &repo.tasks().unwrap_or_default()))
                .unwrap_or_else(|_| name.to_string()),
        };
        let log = std::fs::read_to_string(self.log_path(&key))
            .or_else(|_| std::fs::read_to_string(self.log_path(name)))
            .or_else(|_| std::fs::read_to_string(self.lane_dir().join(format!("{name}.log"))))
            .unwrap_or_default();
        let tail: Vec<&str> = log
            .lines()
            .rev()
            .take(lines)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        Ok(tail.join("\n"))
    }

    /// No keyboard reaches into a running turn here, so ending it is the only
    /// interrupt this backend has — a headless lane keeps no session between
    /// turns for an interrupt to spare.
    ///
    /// The one thing this does that [`Mux::stop_lane`] does not: bank the
    /// interrupted turn first. The dispatcher banks a lane through
    /// `record_usage` before it tears one down, but `queue pause`, the
    /// board's `pause` and the dispatch tab's stop interrupt straight through
    /// the backend with no dispatcher in the call — so without this the killed
    /// turn's tokens are lost, the record gone before anything accounted for
    /// it (review finding 36). Best-effort: a project that will not open, or a lane whose session
    /// is not on record, is stopped anyway rather than kept alive.
    fn interrupt_lane(&self, name: &str) -> Result<()> {
        if let Ok(repo) = crate::repo::Repo::discover(&self.root)
            && let Some((kind, session)) = crate::dispatch::lane_session(&repo, name)
            // Banked under the task's id, not the routine name `name` may
            // carry: the ledger is keyed by id.
            && let key = crate::mux::lane_key(name, &repo.tasks().unwrap_or_default())
            && let Some((task, step)) = key.split_once(" · ")
        {
            crate::usage::bank_lane(&repo, &kind, &session, task, step);
        }
        self.stop_lane(name, "")
    }

    fn stop_lane(&self, name: &str, _pane_id: &str) -> Result<()> {
        // A lane with no record has no files under a key of ours to clear:
        // its name is the only thing left to try, which is what a record
        // from before keys were stored answers anyway.
        let key = match self.load(name) {
            Ok(record) => {
                self.kill(&record);
                record.key().to_string()
            }
            Err(_) => name.to_string(),
        };
        // The record goes; the log stays, in `logs/`. One is bookkeeping the
        // next pass would trip over, the other is the only account of what
        // this lane did.
        let _ = std::fs::remove_file(self.record_path(name));
        self.run_files().clear(&key)?;
        Ok(())
    }

    /// Nothing here to focus: a headless lane is a process and a log file, and
    /// the log is where a person reads what it did. The pane it does not have
    /// is kept just as faithfully.
    fn focus_lane(&self, _name: &str) -> Result<()> {
        Ok(())
    }

    fn rename_pane(&self, _pane_id: &str, _label: &str) -> Result<()> {
        Ok(())
    }
}

/// Panes are minted rather than allocated: this backend has none, and what the
/// dispatcher needs from one is only a handle it can hand back later.
///
/// It carries the directory the lane will run in for the same reason a
/// workspace id carries its checkout — the alternative is a second registry
/// that has to be kept in step with this one. A multiplexer binds a pane to a
/// cwd when it makes it and hands back an opaque id; here the id *is* the
/// binding, which is what lets `start_lane` know where to run without the
/// dispatcher having to pass it twice.
fn new_pane_id(cwd: &Path) -> String {
    format!(
        "headless:pane:{}:{}",
        crate::usage::new_session_id(),
        cwd.display()
    )
}

/// The directory a pane id was minted against.
fn pane_cwd(pane_id: &str) -> Option<PathBuf> {
    // `split_once` on the id's own separator, so a path containing a colon
    // survives — everything after the mint is the path.
    pane_id
        .strip_prefix("headless:pane:")?
        .split_once(':')
        .map(|(_, path)| PathBuf::from(path))
}

/// The kinds that can run without a multiplexer, for the refusal that names them.
fn headless_kinds() -> String {
    crate::agent::ADAPTERS
        .iter()
        .filter(|adapter| adapter.headless.is_some())
        .map(|adapter| adapter.kind)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lane record shaped exactly as `Headless` itself writes one, at
    /// `dir/<name>.json`, naming this test's own pid — indisputably alive
    /// for as long as the test runs, the same property `lock::tests` leans
    /// on for `Lock::holder`.
    fn write_lane_record(dir: &Path, name: &str, cwd: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(format!("{name}.json")),
            format!(
                r#"{{"name":"{name}","kind":"worktree","pane_id":"p","workspace_id":"w",
                     "tab_id":"t","cwd":{},"args":[],"env":{{}},"path_prefix":null,"turns":1}}"#,
                // Serialised rather than dropped between quotes: a Windows
                // path is full of backslashes, and inside a JSON string each
                // one opens an escape. `…\home\worktrees\task-a` carries
                // `\h` and `\w`, which are invalid escapes, and `\t`,
                // which is a valid one for a tab — so the record either
                // failed to parse or parsed into a path naming nothing, and
                // the lane it describes was never found. This emits the
                // quotes itself, which is why the format string no longer
                // does.
                serde_json::to_string(&cwd.display().to_string()).unwrap()
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join(format!("{name}.pid")),
            std::process::id().to_string(),
        )
        .unwrap();
    }

    /// The property `crate::repo::any_worktree_in_use` leans on: a lane
    /// still working — a live pid, no exit file yet — inside a worktree
    /// under `home` is found, and one that has since finished is not.
    #[test]
    fn lane_working_under_finds_a_live_lane_and_stops_once_it_exits() {
        let dir = crate::scratch::root("lane-working-under");
        let _ = std::fs::remove_dir_all(&dir);
        let lane_dir = dir.join("headless");
        let home = dir.join("home");
        let worktree = home.join("worktrees").join("task-a");
        std::fs::create_dir_all(&worktree).unwrap();
        write_lane_record(&lane_dir, "lane", &worktree);

        assert!(
            lane_working_under(&lane_dir, &home),
            "a live pid with no exit file is still working"
        );

        std::fs::write(lane_dir.join("lane.exit"), "0").unwrap();
        assert!(
            !lane_working_under(&lane_dir, &home),
            "an exit file means the turn is over, whatever its pid says"
        );
    }

    /// A lane recorded whose own `cwd` sits outside `home` entirely never
    /// blocks a move of that home, however alive its pid is.
    #[test]
    fn lane_working_under_ignores_a_lane_outside_the_given_home() {
        let dir = crate::scratch::root("lane-working-under-elsewhere");
        let _ = std::fs::remove_dir_all(&dir);
        let lane_dir = dir.join("headless");
        let home = dir.join("home");
        let elsewhere = dir.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        write_lane_record(&lane_dir, "lane", &elsewhere);

        assert!(!lane_working_under(&lane_dir, &home));
    }

    /// A backend rooted in a scratch directory, plus a `bin/` on the lane's
    /// PATH holding a stand-in for the agent.
    ///
    /// The stand-in matters more than it looks: `path_prefix` is resolved by
    /// the same launch path a real agent is, so running the tests through it
    /// exercises how a lane actually starts rather than a simulation of it.
    /// Everything below spawns real processes and
    /// reads their real output; nothing here talks to a model.
    struct Fixture {
        root: crate::scratch::ScratchRoot,
        bin: PathBuf,
        mux: Headless,
    }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            let root = crate::scratch::root(&format!("headless-{name}"));
            let _ = std::fs::remove_dir_all(&root);
            let bin = root.join("bin");
            std::fs::create_dir_all(&bin).unwrap();

            // The scratch root stands in for the project's home, so this
            // fixture's worktrees land under its own directory and away from
            // every other test's.
            let mux = Headless::new(&root, &root, root.join(LANE_DIR));

            Fixture { mux, root, bin }
        }

        /// Put a script on the lane's PATH under the name of a real agent kind,
        /// so the backend launches it exactly as it would the real thing.
        ///
        /// `#!/bin/sh` and `chmod +x`, which is the honest shape of the thing
        /// being tested.
        fn agent(&self, kind: &str, body: &str) -> &Fixture {
            let path = self.bin.join(kind);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::process::Command::new("chmod")
                .args(["+x", &path.display().to_string()])
                .status()
                .unwrap();
            self
        }

        /// A lane placed in the fixture root, ready to be prompted.
        fn lane(&self, name: &str, kind: &str, args: &[&str]) -> String {
            self.keyed_lane(name, name, kind, args)
        }

        /// [`Fixture::lane`] with a run key of its own, as a routine copy's
        /// lane has.
        fn keyed_lane(&self, name: &str, key: &str, kind: &str, args: &[&str]) -> String {
            let pane = new_pane_id(&self.root);
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            self.mux
                .start_lane(
                    &LaneSpec {
                        name,
                        key,
                        label: "implementer",
                        kind,
                        pane_id: &pane,
                        args: &args,
                        env: &BTreeMap::new(),
                        path_prefix: Some(&self.bin),
                    },
                    &mut || {},
                )
                .unwrap();
            pane
        }

        fn status(&self, name: &str) -> LaneStatus {
            self.mux
                .list_lanes()
                .unwrap()
                .into_iter()
                .find(|lane| lane.name == name)
                .map(|lane| lane.status)
                .unwrap_or(LaneStatus::Unknown)
        }

        /// Block until the lane's turn is over, so an assertion about a finished
        /// turn is never a race with a process that is still starting.
        fn settle(&self, name: &str) {
            let started = std::time::Instant::now();
            while started.elapsed() < std::time::Duration::from_secs(20) {
                if self.status(name) == LaneStatus::Done {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            panic!(
                "lane `{name}` never finished its turn; log:\n{}",
                self.mux.read(name, 50).unwrap_or_default()
            );
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// The whole lifecycle of one lane, against a real process.
    #[test]
    fn a_lane_is_idle_until_prompted_then_working_then_done() {
        let f = Fixture::new("lifecycle");
        // Long enough to be observed mid-turn, short enough not to slow the run.
        f.agent("pi", "sleep 1; echo finished");
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);

        assert_eq!(
            f.status("implement-demo"),
            LaneStatus::Idle,
            "a lane written down but never prompted has not started a turn"
        );

        f.mux.prompt("implement-demo", "go").unwrap();
        assert_eq!(
            f.status("implement-demo"),
            LaneStatus::Working,
            "the turn is running"
        );

        f.settle("implement-demo");
        assert!(
            f.mux
                .read("implement-demo", 20)
                .unwrap()
                .contains("finished"),
            "the lane's output is its log"
        );
    }

    /// How a turn ended is read off its exit file for the problem log alone:
    /// a clean exit, a code, and a turn that left none, each with the number
    /// of the turn that ended. The lane reads `Done` in every case, and
    /// nothing is answered while the turn still runs.
    #[test]
    fn a_turn_reports_how_it_ended_without_changing_its_status() {
        let f = Fixture::new("turn-end");
        f.agent("pi", "exit 0");
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);
        assert_eq!(
            f.mux.turn_end("implement-demo"),
            None,
            "no turn has run yet"
        );

        for (turn, code, want) in [
            (1, "0", TurnEnd::Clean),
            (2, "3", TurnEnd::Failed(3)),
            (3, "137", TurnEnd::Failed(137)),
        ] {
            // The stand-in agent is rewritten for each turn, since a lane's
            // environment is fixed when it starts.
            f.agent("pi", &format!("exit {code}"));
            f.mux.prompt("implement-demo", "go").unwrap();
            f.settle("implement-demo");
            assert_eq!(
                f.mux.turn_end("implement-demo"),
                Some((turn, want)),
                "exit {code}"
            );
            assert_eq!(f.status("implement-demo"), LaneStatus::Done);
        }

        // Killed before the shell wrote its code: over, and no code to read.
        let record = f.mux.load("implement-demo").unwrap();
        std::fs::remove_file(f.mux.exit_path(record.key())).unwrap();
        assert_eq!(f.mux.turn_end("implement-demo"), Some((3, TurnEnd::Lost)));
        assert_eq!(f.status("implement-demo"), LaneStatus::Done);

        // An exit file that holds no number is no code either.
        std::fs::write(f.mux.exit_path(record.key()), "\n").unwrap();
        assert_eq!(f.mux.turn_end("implement-demo"), Some((3, TurnEnd::Lost)));
    }

    /// `Done` is the resting state a settled lane sits in, and the dispatcher
    /// reads it as "ended its turn, may be prompted again". A backend that
    /// reported an exited turn as anything else would strand every lane.
    #[test]
    fn a_finished_turn_settles_rather_than_disappearing() {
        let f = Fixture::new("settled");
        f.agent("pi", "echo done");
        f.lane("review-demo", "pi", &["--session-id", "s1"]);
        f.mux.prompt("review-demo", "go").unwrap();
        f.settle("review-demo");

        let lanes = f.mux.list_lanes().unwrap();
        let lane = lanes.iter().find(|l| l.name == "review-demo").unwrap();
        assert!(lane.status.is_settled());
        assert!(!lane.status.is_busy());
    }

    /// The claim the whole backend rests on: a second turn reopens the first
    /// one's conversation. The stand-in records the argv it was handed, so this
    /// asserts what the agent would actually have received.
    #[test]
    fn a_second_turn_resumes_the_session_the_first_one_opened() {
        let f = Fixture::new("resume");
        f.agent("claude", r#"echo "ARGV: $*""#);
        f.lane(
            "implement-demo",
            "claude",
            &["--model", "m", "--session-id", "u1"],
        );

        f.mux.prompt("implement-demo", "first").unwrap();
        f.settle("implement-demo");
        f.mux.prompt("implement-demo", "second").unwrap();
        f.settle("implement-demo");

        let log = f.mux.read("implement-demo", 100).unwrap();
        assert!(
            log.contains("ARGV: --model m --session-id u1 --print first"),
            "the opening turn creates the session:\n{log}"
        );
        assert!(
            log.contains("ARGV: --model m --resume u1 --print second"),
            "the second turn must reopen it, not start a fresh one:\n{log}"
        );
    }

    /// pi's flag continues a session it already has, so its second turn is the
    /// same argv — the other half of the adapter contract.
    #[test]
    fn a_pi_lane_keeps_its_session_flag_across_turns() {
        let f = Fixture::new("resume-pi");
        f.agent("pi", r#"echo "ARGV: $*""#);
        f.lane("implement-demo", "pi", &["--session-id", "u1"]);

        f.mux.prompt("implement-demo", "first").unwrap();
        f.settle("implement-demo");
        f.mux.prompt("implement-demo", "second").unwrap();
        f.settle("implement-demo");

        let log = f.mux.read("implement-demo", 100).unwrap();
        assert!(log.contains("ARGV: --session-id u1 --print first"), "{log}");
        assert!(
            log.contains("ARGV: --session-id u1 --print second"),
            "{log}"
        );
    }

    /// One log per lane, across every turn — which is what the reminder loop
    /// hashes to decide whether a lane is making progress.
    #[test]
    fn a_lanes_log_accumulates_across_its_turns() {
        let f = Fixture::new("log-accumulates");
        f.agent("pi", r#"echo "said $*""#);
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);

        for turn in ["one", "two", "three"] {
            f.mux.prompt("implement-demo", turn).unwrap();
            f.settle("implement-demo");
        }

        let log = f.mux.read("implement-demo", 200).unwrap();
        for turn in ["one", "two", "three"] {
            assert!(log.contains(turn), "turn `{turn}` is missing from:\n{log}");
        }
        // Each turn is headed by its number and the lane's role. With no pane to
        // carry a label, this is the only thing telling a reader which of six
        // agents wrote what follows.
        assert!(log.contains("=== turn 3 (implementer) ==="), "{log}");
    }

    /// `read` is the reminder loop's fallback progress signal, so it has to be
    /// bounded the way a pane's scrollback is.
    #[test]
    fn reading_a_lane_returns_only_the_tail() {
        let f = Fixture::new("tail");
        f.agent("pi", "seq 1 200");
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);
        f.mux.prompt("implement-demo", "go").unwrap();
        f.settle("implement-demo");

        let tail = f.mux.read("implement-demo", 10).unwrap();
        assert_eq!(tail.lines().count(), 10);
        assert!(tail.contains("200"), "the tail is the newest end: {tail}");
        assert!(!tail.contains("\n1\n"), "not the oldest: {tail}");
    }

    /// A turn still running is not to be disturbed: a second process would open
    /// the same session twice and one of them would lose.
    #[test]
    fn a_lane_mid_turn_refuses_a_second_prompt() {
        let f = Fixture::new("busy");
        f.agent("pi", "sleep 3");
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);
        f.mux.prompt("implement-demo", "first").unwrap();

        let refused = f.mux.prompt("implement-demo", "second");
        assert!(refused.is_err(), "a busy lane accepted a prompt");
        assert!(refused.unwrap_err().to_string().contains("mid-turn"));

        f.mux.stop_lane("implement-demo", "").unwrap();
    }

    /// A step revisited while its old lane finishes a turn is refused as
    /// `PaneBusy`, which the dispatcher waits on, and the old turn is left
    /// running with its record intact. Once the turn ends the same start is
    /// accepted.
    #[test]
    fn starting_a_lane_over_one_mid_turn_is_refused_as_busy_until_it_ends() {
        let f = Fixture::new("busy-restart");
        f.agent("pi", "sleep 2");
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);
        f.mux.prompt("implement-demo", "first").unwrap();

        let pane = new_pane_id(&f.root);
        let args = vec!["--session-id".to_string(), "s2".to_string()];
        let env = BTreeMap::new();
        let spec = LaneSpec {
            name: "implement-demo",
            key: "implement-demo",
            label: "implementer",
            kind: "pi",
            pane_id: &pane,
            args: &args,
            env: &env,
            path_prefix: Some(&f.bin),
        };
        let refused = f.mux.start_lane(&spec, &mut || {}).unwrap_err();
        assert!(
            refused.downcast_ref::<crate::mux::PaneBusy>().is_some(),
            "a lane started over a live turn is not refused as `PaneBusy`: {refused:#}"
        );
        assert_eq!(
            f.status("implement-demo"),
            LaneStatus::Working,
            "the refused start must leave the old turn running"
        );

        f.settle("implement-demo");
        f.mux.start_lane(&spec, &mut || {}).unwrap();
    }

    /// A dispatcher killed between `prompt`'s spawn and its save leaves a
    /// record saying no turn has run over a turn that is running right now.
    /// The next dispatcher has only these files to read, and reading `turns`
    /// ahead of them made it call that lane `Idle` — which is settled, so it
    /// nudged a live lane and opened a second turn beside the first.
    ///
    /// Written by hand rather than by killing a dispatcher, because the window
    /// is a few microseconds wide: the e2e `disaster` suite hits it by chance
    /// about one run in four, which is a flake rather than a test.
    #[test]
    fn a_running_turn_outranks_a_record_that_never_recorded_it() {
        let f = Fixture::new("crash-window");
        f.agent("pi", "sleep 60");
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);
        f.mux.prompt("implement-demo", "go").unwrap();
        assert_eq!(f.status("implement-demo"), LaneStatus::Working);

        // Exactly what the crash leaves behind: the turn still running, and the
        // record rolled back to the state `start_lane` wrote.
        let mut record = f.mux.load("implement-demo").unwrap();
        let pid = f.mux.read_pid("implement-demo").unwrap();
        record.turns = 0;
        f.mux.save(&record).unwrap();

        assert!(
            alive(pid),
            "the turn must still be running for this to test"
        );
        assert_eq!(
            f.status("implement-demo"),
            LaneStatus::Working,
            "a live turn read as settled, so the next pass would prompt over it"
        );
        assert!(
            f.mux.prompt("implement-demo", "again").is_err(),
            "a second turn was allowed to open beside the live one"
        );

        f.mux.stop_lane("implement-demo", "").unwrap();
    }

    /// `spoolway lane <name>` reads without listing the folder first, so a log
    /// still at the top level, from before the move, must read back anyway.
    #[test]
    fn reading_a_lane_finds_a_log_not_yet_moved_into_logs() {
        let f = Fixture::new("read-old-log");
        f.agent("pi", "echo hello");
        std::fs::create_dir_all(f.mux.lane_dir()).unwrap();
        std::fs::write(f.mux.lane_dir().join("older.log"), "before the move\n").unwrap();

        assert_eq!(f.mux.read("older", 10).unwrap().trim(), "before the move");
    }

    /// A log at both the old and the new path keeps both: the move never
    /// replaces a transcript already in `logs/`.
    #[test]
    fn adopting_an_old_log_never_replaces_one_already_in_logs() {
        let f = Fixture::new("adopt-keeps-both");
        f.agent("pi", "echo hello");
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);
        std::fs::create_dir_all(f.mux.logs_dir()).unwrap();
        std::fs::write(f.mux.log_path("twice"), "newer\n").unwrap();
        let old = f.mux.lane_dir().join("twice.log");
        std::fs::write(&old, "older\n").unwrap();

        f.mux.records();

        assert_eq!(
            std::fs::read_to_string(f.mux.log_path("twice")).unwrap(),
            "newer\n"
        );
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "older\n");
    }

    /// A log an older binary left at the top level of the lane folder is moved
    /// into `logs/` the first time the folder is read, after which the lane
    /// listing holds only records and the log is still readable by name.
    #[test]
    fn a_log_at_the_top_level_moves_into_logs_on_the_first_read() {
        let f = Fixture::new("adopt-logs");
        f.agent("pi", "echo hello");
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);
        let old = f.mux.lane_dir().join("implement-old.log");
        std::fs::write(&old, "from before the move\n").unwrap();

        assert_eq!(f.mux.records().len(), 1);

        assert!(!old.exists(), "the old log stayed at the top level");
        assert_eq!(
            std::fs::read_to_string(f.mux.log_path("implement-old")).unwrap(),
            "from before the move\n"
        );
        assert_eq!(
            f.mux.log_path("implement-old").parent().unwrap(),
            f.mux.logs_dir()
        );
    }

    /// Tearing a lane down has to take the agent with it, not just the shell
    /// that started it — the shell is a process-group leader precisely so this
    /// can reach through it.
    #[test]
    fn stopping_a_lane_kills_the_turn_under_it() {
        let f = Fixture::new("stop");
        f.agent("pi", "sleep 60");
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);
        f.mux.prompt("implement-demo", "go").unwrap();
        assert_eq!(f.status("implement-demo"), LaneStatus::Working);

        let pid = f.mux.read_pid("implement-demo").unwrap();
        f.mux.stop_lane("implement-demo", "").unwrap();

        assert!(!alive(pid), "the turn survived its lane being stopped");
        assert!(
            f.mux.list_lanes().unwrap().is_empty(),
            "a stopped lane must stop being listed, or every later pass sees a ghost"
        );
        assert!(
            f.mux.log_path("implement-demo").exists(),
            "the log is the only account of what the lane did and must outlive it"
        );
    }

    /// Two copies of one routine share a lane name, so a lane's pid and exit
    /// files are named by its key, the numbered id. A copy that starts while an
    /// earlier copy's files are still on disk neither reads them as its own nor
    /// clears them, and leaves its own under its own key. Keyed by name, as
    /// they were, the earlier copy's exit file would have made the new lane
    /// read as finished before it had run.
    #[test]
    fn a_new_copy_of_a_routine_does_not_read_an_earlier_copys_files() {
        let f = Fixture::new("routine-copies");
        f.agent("pi", "sleep 60");
        let name = "release · implement";
        let earlier = "release-5 · implement";
        let later = "release-6 · implement";
        std::fs::create_dir_all(f.mux.lane_dir()).unwrap();
        std::fs::write(f.mux.exit_path(earlier), "0\n").unwrap();
        std::fs::write(f.mux.pid_path(earlier), format!("{}\n", std::process::id())).unwrap();

        let pane = new_pane_id(&f.root);
        f.mux
            .start_lane(
                &LaneSpec {
                    name,
                    key: later,
                    label: "implementer",
                    kind: "pi",
                    pane_id: &pane,
                    args: &["--session-id".to_string(), "s1".to_string()],
                    env: &BTreeMap::new(),
                    path_prefix: Some(&f.bin),
                },
                &mut || {},
            )
            .unwrap();
        assert_eq!(f.status(name), LaneStatus::Idle);

        f.mux.prompt(name, "go").unwrap();
        assert_eq!(f.status(name), LaneStatus::Working);
        assert!(
            f.mux.pid_path(later).exists(),
            "the run files follow the key"
        );
        assert!(!f.mux.pid_path(name).exists(), "none are named by the lane");

        f.mux.stop_lane(name, "").unwrap();
        assert!(!f.mux.pid_path(later).exists());
        assert!(
            f.mux.exit_path(earlier).exists() && f.mux.pid_path(earlier).exists(),
            "stopping one copy's lane must leave an earlier copy's files alone"
        );
    }

    /// Each copy of a routine keeps a log of its own, named by its key, and
    /// reading the lane by its shared name reads the live copy's log. Named by
    /// the lane, as it was, the later copy appended to the earlier one's file
    /// and read the earlier copy's turns as its own.
    #[test]
    fn each_copy_of_a_routine_keeps_its_own_log() {
        let f = Fixture::new("routine-logs");
        f.agent("pi", "echo hello");
        let name = "release · implement";
        let earlier = "release-5 · implement";
        let later = "release-6 · implement";

        f.keyed_lane(name, earlier, "pi", &["--session-id", "s1"]);
        f.mux.prompt(name, "go").unwrap();
        f.settle(name);
        f.mux.stop_lane(name, "").unwrap();

        f.keyed_lane(name, later, "pi", &["--session-id", "s2"]);
        assert_eq!(
            f.mux.read(name, 50).unwrap(),
            "",
            "a copy that has not run yet read an earlier copy's log"
        );
        f.mux.prompt(name, "go").unwrap();
        f.settle(name);

        assert_eq!(f.mux.read(name, 50).unwrap().matches("hello").count(), 1);
        assert!(f.mux.log_path(earlier).exists() && f.mux.log_path(later).exists());
        assert!(
            !f.mux.log_path(name).exists(),
            "no log is named by the lane"
        );
        f.mux.stop_lane(name, "").unwrap();
    }

    /// No keyboard reaches a running headless turn, so `interrupt_lane` ends
    /// it exactly as `stop_lane` would — see the doc comment on the impl.
    #[test]
    fn interrupting_a_lane_kills_the_turn_the_same_as_stopping_it() {
        let f = Fixture::new("interrupt");
        f.agent("pi", "sleep 60");
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);
        f.mux.prompt("implement-demo", "go").unwrap();
        assert_eq!(f.status("implement-demo"), LaneStatus::Working);

        let pid = f.mux.read_pid("implement-demo").unwrap();
        f.mux.interrupt_lane("implement-demo").unwrap();

        assert!(!alive(pid), "the turn survived its lane being interrupted");
        assert!(
            f.mux.list_lanes().unwrap().is_empty(),
            "an interrupted headless lane must stop being listed, the same as a stopped one"
        );
    }

    /// `kill_group` sends `SIGTERM` first and only escalates to `SIGKILL`
    /// once the settle patience runs out — see its own doc comment. A leader
    /// that ignores `SIGTERM` is what actually exercises the escalation,
    /// rather than leaving it dead code every other test happens not to
    /// reach because a plain `sleep` already dies on the first signal.
    #[test]
    fn kill_group_escalates_to_sigkill_when_sigterm_is_ignored() {
        let dir = crate::scratch::root("kill-group-escalate");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("pid");

        let script = format!("echo $$ >{}; trap '' TERM; sleep 60", pidfile.display());
        let spawned = spawn_detached_shell(&script, &dir).unwrap();
        reap_when_it_ends(spawned);

        let pid = await_pid_file(|| std::fs::read_to_string(&pidfile).ok()?.trim().parse().ok())
            .expect("the shell must have written its own pid");
        assert!(alive(pid), "the process must be up before it can be killed");

        kill_group(pid);

        assert!(
            !alive(pid),
            "SIGKILL must reach a leader that ignores SIGTERM"
        );
    }

    /// A turn that backgrounds a server and ends normally leaves that server
    /// running in a leaderless group — see `kill_group`'s own doc comment for
    /// why group membership, not the leader's own liveness, is what it
    /// checks. A shell that backgrounds a child and exits immediately
    /// reproduces exactly that: the child inherits the leader's pgid under
    /// `setsid` and outlives it.
    #[test]
    fn kill_group_reaches_a_leaderless_group() {
        let dir = crate::scratch::root("kill-group-leaderless");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let leader_pidfile = dir.join("leader.pid");
        let orphan_pidfile = dir.join("orphan.pid");

        let script = format!(
            "echo $$ >{}; sleep 60 & echo $! >{}; exit 0",
            leader_pidfile.display(),
            orphan_pidfile.display()
        );
        let spawned = spawn_detached_shell(&script, &dir).unwrap();
        reap_when_it_ends(spawned);

        let leader = await_pid_file(|| {
            std::fs::read_to_string(&leader_pidfile)
                .ok()?
                .trim()
                .parse()
                .ok()
        })
        .expect("the shell must have written its own pid");
        let orphan = await_pid_file(|| {
            std::fs::read_to_string(&orphan_pidfile)
                .ok()?
                .trim()
                .parse()
                .ok()
        })
        .expect("the backgrounded sleep must have written its pid");
        assert!(
            alive(orphan),
            "the orphaned sleep must be running before the kill"
        );

        kill_group(leader);

        assert!(
            !alive(orphan),
            "kill_group must reach a group whose leader has already exited"
        );
    }

    /// The dispatcher takes a pane back when a launch fails, and that pane never
    /// held a lane. Refusing it would turn one failed start into a failed pass.
    #[test]
    fn closing_a_pane_that_never_held_a_lane_is_fine() {
        let f = Fixture::new("phantom");
        assert!(f.mux.close_pane(&new_pane_id(&f.root)).is_ok());
    }

    /// A kind nobody has established headless flags for is refused before
    /// anything is spawned. The alternative is guessing a resume flag at a real
    /// binary, whose failure mode is a lane answering with none of the context
    /// the question came from.
    #[test]
    fn a_kind_that_cannot_run_headless_is_refused_at_the_start() {
        let f = Fixture::new("unknown-kind");
        let pane = new_pane_id(&f.root);
        let refused = f.mux.start_lane(
            &LaneSpec {
                name: "implement-demo",
                key: "implement-demo",
                label: "implementer",
                kind: "gemini",
                pane_id: &pane,
                args: &[],
                env: &BTreeMap::new(),
                path_prefix: None,
            },
            &mut || {},
        );

        let message = refused.unwrap_err().to_string();
        assert!(message.contains("cannot run headless"), "{message}");
        // And it says what to do instead, both ways.
        assert!(message.contains("SPOOLWAY_TEST_BACKEND"), "{message}");
        assert!(message.contains("pi"), "{message}");
    }

    /// The lane's environment is what `spoolway report` reads to know which task
    /// it belongs to, so a lane that loses it is a lane that cannot report.
    #[test]
    fn a_lanes_environment_reaches_its_turn() {
        let f = Fixture::new("env");
        f.agent("pi", r#"echo "TASK=$SPOOLWAY_TASK STEP=$SPOOLWAY_STEP""#);

        let env = BTreeMap::from([
            ("SPOOLWAY_TASK".to_string(), "add-endpoint".to_string()),
            ("SPOOLWAY_STEP".to_string(), "implement".to_string()),
        ]);
        let pane = new_pane_id(&f.root);
        f.mux
            .start_lane(
                &LaneSpec {
                    name: "implement-demo",
                    key: "implement-demo",
                    label: "implementer",
                    kind: "pi",
                    pane_id: &pane,
                    args: &["--session-id".to_string(), "s1".to_string()],
                    env: &env,
                    path_prefix: Some(&f.bin),
                },
                &mut || {},
            )
            .unwrap();
        f.mux.prompt("implement-demo", "go").unwrap();
        f.settle("implement-demo");

        let log = f.mux.read("implement-demo", 20).unwrap();
        assert!(log.contains("TASK=add-endpoint STEP=implement"), "{log}");
    }

    /// A threshold exported in the dispatcher's own shell must not reach a lane
    /// whose model sets none, and must not override one the model does set.
    #[test]
    fn an_inherited_compaction_threshold_is_dropped_unless_the_lane_sets_one() {
        let f = Fixture::new("compaction-env");
        f.agent("claude", r#"echo "PCT=[$CLAUDE_AUTOCOMPACT_PCT_OVERRIDE]""#);
        // Cleared again when the test ends, panic included: a lane any
        // parallel test spawns while it is set inherits it.
        struct Exported;
        impl Drop for Exported {
            fn drop(&mut self) {
                crate::platform::remove_test_env("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE");
            }
        }
        // Held for the test, since this is the only writer of the variable.
        static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _writer = WRITER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _exported = Exported;
        crate::platform::set_test_env("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE", "50");

        f.lane("bare-demo", "claude", &[]);
        f.mux.prompt("bare-demo", "go").unwrap();
        f.settle("bare-demo");
        let bare = f.mux.read("bare-demo", 20).unwrap();

        let env = BTreeMap::from([(
            "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE".to_string(),
            "30".to_string(),
        )]);
        let pane = new_pane_id(&f.root);
        f.mux
            .start_lane(
                &LaneSpec {
                    name: "set-demo",
                    key: "set-demo",
                    label: "implementer",
                    kind: "claude",
                    pane_id: &pane,
                    args: &[],
                    env: &env,
                    path_prefix: Some(&f.bin),
                },
                &mut || {},
            )
            .unwrap();
        f.mux.prompt("set-demo", "go").unwrap();
        f.settle("set-demo");
        let set = f.mux.read("set-demo", 20).unwrap();

        assert!(bare.contains("PCT=[]"), "{bare}");
        assert!(set.contains("PCT=[30]"), "{set}");
    }

    /// A value with a quote in it has to arrive as one argument with nothing
    /// executed — the prompt is model-written text and reaches a shell.
    #[test]
    fn a_prompt_containing_shell_metacharacters_is_one_argument() {
        let f = Fixture::new("quoting");
        f.agent("pi", r#"printf 'GOT[%s]\n' "$4""#);
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);

        let hostile = "it's stuck'; touch /tmp/spoolway-pwned; :'";
        f.mux.prompt("implement-demo", hostile).unwrap();
        f.settle("implement-demo");

        let log = f.mux.read("implement-demo", 20).unwrap();
        assert!(log.contains(&format!("GOT[{hostile}]")), "{log}");
        assert!(
            !Path::new("/tmp/spoolway-pwned").exists(),
            "the embedded command ran"
        );
    }

    /// Removing a workspace removes a worktree, and the borrowed kind is
    /// somebody's own checkout. Refused rather than trusted, because the cost of
    /// being wrong is a person's work.
    #[test]
    fn a_borrowed_checkout_is_never_removed() {
        let f = Fixture::new("borrowed");
        std::fs::create_dir_all(&f.root).unwrap();
        let borrowed = f.mux.create_pane(&f.root, "closeout").unwrap();

        let refused = f.mux.remove_workspace(&borrowed.workspace_id);
        assert!(refused.is_err());
        assert!(refused.unwrap_err().to_string().contains("does not own"));
        assert!(f.root.is_dir(), "the checkout was removed anyway");
    }

    /// A pane id carries the directory its lane runs in, and `lane.cwd` is what
    /// the dispatcher checks before it moves a branch under a working lane —
    /// so a path that does not survive the round trip is a real race.
    #[test]
    fn a_pane_id_round_trips_its_directory() {
        let plain = Path::new("/home/x/work/task-a");
        assert_eq!(pane_cwd(&new_pane_id(plain)).as_deref(), Some(plain));

        // A colon is legal in a path and is also this id's own separator.
        let awkward = Path::new("/home/x/od:d/task-b");
        assert_eq!(pane_cwd(&new_pane_id(awkward)).as_deref(), Some(awkward));
    }

    /// Worktrees must land outside the checkout: inside `.spoolway/` every
    /// lane's checkout would sit under the one path this project blocks writes
    /// to, so a lane editing its own files would block its own task.
    #[test]
    fn worktrees_are_cut_outside_the_project() {
        let root = Path::new("/home/x/dev/myproject");
        let home = Path::new("/home/x/.spoolway/myproject-k7f2q9");
        let default = Headless::new(root, home, home.join(LANE_DIR)).worktree_root;
        assert!(
            !default.starts_with(root),
            "worktrees landed inside the checkout: {}",
            default.display()
        );
        assert!(
            default.ends_with("myproject-k7f2q9/worktrees"),
            "{}",
            default.display()
        );
    }

    /// A workspace id carries its checkout so nothing has to keep a table of
    /// them, which is what makes it survive a record being cleaned up.
    #[test]
    fn a_workspace_id_round_trips_its_checkout() {
        let path = Path::new("/home/x/worktrees/task-a");
        let id = workspace_id(OWNED, path);
        assert_eq!(workspace_path(&id), Some((OWNED, path.to_path_buf())));
        assert_eq!(workspace_path("not-ours"), None);
    }

    /// This process must never be the one holding a turn alive: a dispatcher
    /// that exits mid-pass, or is restarted, must leave its lanes running.
    #[test]
    fn a_turn_outlives_the_process_that_started_it() {
        let f = Fixture::new("detached");
        f.agent("pi", "sleep 2; echo survived");
        f.lane("implement-demo", "pi", &["--session-id", "s1"]);
        f.mux.prompt("implement-demo", "go").unwrap();

        let pid = f.mux.read_pid("implement-demo").unwrap();
        // Its own session, not ours: that is what `setsid` bought, and it is why
        // a turn survives the dispatcher and is reaped by init rather than left
        // a zombie in a loop that runs for days.
        assert_ne!(
            session_of(pid),
            session_of(std::process::id()),
            "the turn shares this process's session and would go down with it"
        );
        // And it leads that session, which is what lets `stop_lane` signal the
        // whole group and take the agent down with the shell.
        assert_eq!(
            session_of(pid),
            Some(pid),
            "the turn's shell is not its session leader, so killing the group \
             would not reach the agent under it"
        );

        f.settle("implement-demo");
        assert!(
            f.mux
                .read("implement-demo", 10)
                .unwrap()
                .contains("survived")
        );
    }

    // -----------------------------------------------------------------------
    // Live: real agents, real models. `cargo test -- --ignored --nocapture`.
    // -----------------------------------------------------------------------
    //
    // Everything above proves the backend does what it means to. These prove
    // the thing it means to do is the right thing — that a real binary really
    // does reopen the conversation when handed the args this backend builds.
    //
    // That claim cannot be tested against a stand-in, because it is a claim
    // about the agent and not about spoolway: the failure it guards is a kind
    // that quietly starts a *fresh* session on a re-passed id, which would
    // answer a lane's question with none of the context the question came from
    // and say nothing about having done so. Both rows in `agent::ADAPTERS` were
    // settled by running these.
    //
    // Ignored by default: they need the binaries, they cost tokens, and one of
    // them needs a local model server.

    /// Teach a lane a fact in one turn, ask for it back in the next.
    ///
    /// The fact is a nonce, so a model cannot pass by guessing, and it is not
    /// in the second prompt — only a session that carried over can answer.
    fn resume_carries_context(kind: &str, model: &str, extra: &[&str]) {
        let nonce = format!("ZX{}", std::process::id());
        let f = Fixture::new(&format!("live-{kind}"));
        let session = crate::usage::new_session_id();

        let mut args: Vec<String> = vec!["--model".into(), model.into()];
        args.extend(extra.iter().map(|a| a.to_string()));
        args.extend(["--session-id".to_string(), session]);

        let pane = new_pane_id(&f.root);
        f.mux
            .start_lane(
                &LaneSpec {
                    name: "implement-live",
                    key: "implement-live",
                    label: "implementer",
                    kind,
                    pane_id: &pane,
                    args: &args,
                    env: &BTreeMap::new(),
                    path_prefix: None,
                },
                &mut || {},
            )
            .unwrap();

        f.mux
            .prompt(
                "implement-live",
                &format!("Remember this code: {nonce}. Reply with just the word OK."),
            )
            .unwrap();
        f.settle("implement-live");

        f.mux
            .prompt(
                "implement-live",
                "What was the code I asked you to remember? Reply with just the code.",
            )
            .unwrap();
        f.settle("implement-live");

        let log = f.mux.read("implement-live", 200).unwrap();
        // Split on the turn number alone, not the whole header: the header also
        // carries the lane's role, and a test that pins its exact wording fails
        // for a reason that has nothing to do with what it is checking.
        let second = log.split("=== turn 2 ").nth(1).unwrap_or("");
        assert!(
            second.contains(&nonce),
            "`{kind}` did not carry its session across turns — the second turn opened a fresh \
             conversation, which is the silent context loss the adapter row exists to prevent.\
             \n\nturn 2 was:\n{second}\n\nwhole log:\n{log}"
        );
    }

    /// claude resumes only because its args are rewritten: `--session-id` twice
    /// is an error, so this also proves the swap is being applied to a real
    /// binary and not merely to a vector of strings.
    #[test]
    #[ignore = "live: needs `claude` and spends tokens"]
    fn live_a_claude_lane_resumes_its_session() {
        resume_carries_context("claude", "claude-haiku-4-5-20251001", &[]);
    }

    /// pi resumes on the args it started with. Needs a local model server.
    #[test]
    #[ignore = "live: needs `pi` and a local model server"]
    fn live_a_pi_lane_resumes_its_session() {
        resume_carries_context("pi", "Qwen3.6-35B-A3B", &["--no-approve", "--no-skills"]);
    }

    /// The session a pid belongs to, asked of the kernel with `getsid(2)` so
    /// that it means the same on every Unix, `/proc` or not.
    fn session_of(pid: u32) -> Option<u32> {
        // SAFETY: `getsid` takes no pointers; a pid that is not there is -1.
        let sid = unsafe { libc::getsid(pid as i32) };
        u32::try_from(sid).ok()
    }

    /// A fresh backend on a project that has never run one has no lanes, rather
    /// than an error a pass would report as a problem every interval.
    #[test]
    fn a_project_with_no_lanes_lists_none() {
        let f = Fixture::new("empty");
        assert!(f.mux.list_lanes().unwrap().is_empty());
    }
}
