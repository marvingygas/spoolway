//! The terminal multiplexer spoolway drives.
//!
//! Every agent runs in a real pane, so any lane can be watched, attached to, or
//! taken over by hand. herdr is the only multiplexer backend; headless, also
//! behind this trait, runs no multiplexer at all.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

use crate::repo::run;

/// What a lane is doing right now, as the multiplexer sees it.
///
/// This answers "is a session alive and is it stuck" and nothing else. What has
/// actually *happened* to a task is always read from the task file's `stage:`,
/// which the lane itself writes via `spoolway report`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaneStatus {
    /// Started but never prompted. Only seen before a lane's first turn.
    Idle,
    /// Mid-turn right now.
    Working,
    /// Waiting on a human.
    Blocked,
    /// Finished a turn and sitting there, alive and promptable.
    ///
    /// This — not `Idle` — is the resting state of every lane that has done any
    /// work at all. Treating it as "exited" strands every lane after its first
    /// turn, which is a mistake this pipeline has made before.
    Done,
    /// The multiplexer cannot tell.
    Unknown,
}

/// How a turn that ran as a process ended, read for the problem log alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEnd {
    /// The agent exited with a zero code.
    Clean,
    /// The agent exited with this non-zero code.
    Failed(i32),
    /// The turn is over and left no code: the process was killed, or the
    /// machine went down under it.
    Lost,
}

impl LaneStatus {
    /// Has the lane finished its turn and become promptable again?
    pub fn is_settled(self) -> bool {
        matches!(self, LaneStatus::Done | LaneStatus::Idle)
    }

    /// Is the lane mid-turn, with nobody but the agent itself to answer for it?
    ///
    /// `Blocked` deliberately does not count. It used to, on the theory that a
    /// lane holding a modal is not to be disturbed either — true, but it
    /// buried the one distinction the dispatcher now has to make: `Blocked`
    /// is a lane waiting on a *person*, which needs marking the moment it is
    /// seen, not the busy-lane handling below. A call site that still wants
    /// the old "still in flight, whichever way" reading spells it out as
    /// `Working | Blocked` itself, so that choice shows in its own diff
    /// rather than hiding in this predicate.
    pub fn is_busy(self) -> bool {
        matches!(self, LaneStatus::Working)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LaneStatus::Idle => "idle",
            LaneStatus::Working => "working",
            LaneStatus::Blocked => "blocked",
            LaneStatus::Done => "done",
            LaneStatus::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for LaneStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A live agent session in a pane.
///
/// Mirrors the multiplexer's own payload, so it carries more than the
/// dispatcher currently reads — keeping the shape whole is what lets a new
/// decision use a field without another round trip.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct Lane {
    /// The name spoolway assigned: `<task> · <step>` — see [`lane_name`].
    pub name: String,
    /// Agent kind, e.g. `pi` or `claude`.
    pub kind: String,
    pub status: LaneStatus,
    pub pane_id: String,
    pub tab_id: String,
    pub workspace_id: String,
    pub cwd: PathBuf,
    /// herdr's own read on whether the launch that started this row is still
    /// settling — set while `agent start` is still waiting for the binary to
    /// come up, and gone from the row entirely (along with the row itself)
    /// once herdr gives up on it. `None` from a backend, or a row, that never
    /// carries this: the ordinary case for every kind but herdr's own.
    pub launch_pending: Option<bool>,
    /// herdr's own read on whether this session is ready to be typed at
    /// interactively. `None` the same way [`Lane::launch_pending`] is: absent
    /// on a row that never carries it, not a `false` this backend invented.
    pub interactive_ready: Option<bool>,
}

/// A workspace created for one task: its checkout and its root pane.
#[derive(Debug, Clone)]
pub struct Workspace {
    pub workspace_id: String,
    pub pane_id: String,
    pub tab_id: Option<String>,
    pub checkout_path: PathBuf,
}

/// The tab a pane sits in, and how many panes share it: what
/// [`Mux::pane_tab`] answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneTab {
    pub tab_id: String,
    pub panes: usize,
}

/// One tab [`Mux::tabs_for_sweep`] found, with the four facts
/// [`crate::dispatch::sweep_anchor_tabs`] judges against its own conditions
/// and the name the tab shows.
/// Raw material for that policy, not a verdict — see [`Mux::tabs_for_sweep`]'s
/// own doc for why the split sits there.
#[derive(Debug, Clone)]
pub struct SweepTab {
    pub workspace_id: String,
    pub tab_id: String,
    /// The workspace's own worktree. [`Mux::tabs_for_sweep`] never answers
    /// with a tab at all for a workspace bound to no checkout — see its own
    /// doc — so there is no absent case here to represent: condition one,
    /// "sits in a spoolway-owned workspace", is `owns_cwd` against this path
    /// alone, in [`crate::dispatch::tabs_to_sweep`].
    pub checkout_path: PathBuf,
    /// Does any pane in this tab still hold a live agent session?
    pub holds_agent: bool,
    /// Every pane this tab currently has, checked against a run's `.pane`
    /// file — see condition three, "holds no recorded command pane".
    pub pane_ids: HashSet<String>,
    /// The name the backend shows for the tab right now, `None` when its row
    /// carried none. Not part of the sweep's judgement: the dispatcher keeps
    /// it so that a tab already named as it should be is not renamed again.
    pub label: Option<String>,
}

/// How to start one agent in one pane.
#[derive(Debug, Clone)]
pub struct LaneSpec<'a> {
    /// `<task> · <step>` — see [`lane_name`] — the name every later call
    /// addresses it by.
    pub name: &'a str,
    /// What the lane's pid and exit files are named by — [`run_key`], the
    /// numbered id rather than a routine's name, so two copies sharing
    /// `name` never share files.
    pub key: &'a str,
    /// What the pane is labelled. Purely for the person looking at it: the
    /// lane's identity is [`LaneSpec::name`], which is the multiplexer's own
    /// session name and is what [`Mux::list_lanes`] reads back. The task's
    /// own tab already carries the task — see [`Mux::rename_tab`] — so this
    /// carries the step alone. Empty under `lane_layout = "tabs"`, where the
    /// tab carries the step and the pane is left unlabelled.
    pub label: &'a str,
    /// herdr agent kind: `pi`, `claude`, `codex`, …
    pub kind: &'a str,
    pub pane_id: &'a str,
    /// Arguments passed through to the agent binary.
    pub args: &'a [String],
    /// Exported into the pane's shell before the agent starts, which is how a
    /// prompt's `spoolway report` knows which task it belongs to.
    pub env: &'a BTreeMap<String, String>,
    /// Put in front of the lane's own `PATH`, so a `spoolway` there is the one
    /// the lane calls, and whatever lives there is what the multiplexer's
    /// `agent start` ends up running before the real agent binary. The
    /// dispatcher passes the folder holding its own binary; tests also use it
    /// to stand in a fake agent.
    pub path_prefix: Option<&'a Path>,
}

/// The operations spoolway needs from a multiplexer.
///
/// `Sync`: [`crate::dispatch::Dispatcher::start_lanes`] boots several
/// claimed lanes' `start_lane`/`prompt` at once, each on its own thread,
/// sharing this one `&dyn Mux` across them — see its own doc. A supertrait
/// bound binds every implementor, test fakes included, whether or not a
/// given test ever reaches the dispatcher's own boot path: `Herdr` and
/// `Headless` hold nothing that is not already `Sync`, and the fakes in
/// `dispatch.rs` and this module's own tests moved their interior mutability
/// from `RefCell` to `Mutex` to satisfy it.
pub trait Mux: Sync {
    /// What to call this backend in a message a person reads.
    fn name(&self) -> &'static str;

    /// Can lanes be started here at all? Checked once before a dispatch pass so
    /// a missing backend is one clear message rather than one per lane.
    fn is_available(&self) -> bool;

    /// Why it is not, phrased as the thing to go and do about it.
    fn unavailable(&self) -> String;

    /// Is this process running in a pane the backend itself would recognise,
    /// right now?
    ///
    /// Read by `commands::dispatch`'s own pane gate, which refuses to start a
    /// run this answers `false` for: a board with nowhere to draw is a run
    /// nobody can see. `commands::doctor`'s own live pane check reads it the
    /// same way, to skip opening its throwaway pane for a herdr server this
    /// process answers `is_available` for but is not actually running
    /// inside. `true` by default — the right answer for headless, which has
    /// no pane concept at all and is gated on its own test marker instead,
    /// never on this.
    fn in_own_pane(&self) -> bool {
        true
    }

    /// This process's own pane id, if it is running in one — what
    /// [`crate::lock::Lock::acquire`] writes as the lock file's fourth line.
    ///
    /// `None` by default, the right answer for headless, which has no pane
    /// concept at all, and for any backend that cannot answer right now: a
    /// start does not fail over failing to record this, it only leaves the
    /// fourth line blank.
    fn own_pane_id(&self) -> Option<String> {
        None
    }

    /// Does a lane that is waiting on a person keep a *process* alive while it
    /// waits?
    ///
    /// Under a multiplexer, yes: the session stays resident in its pane, which
    /// is what makes answering it resume the same conversation — and what makes
    /// it right for [`crate::dispatch`] to keep counting it against its
    /// profile's `concurrency`. Headless there is nothing resident to protect:
    /// a turn ends when its process exits, the next one is spawned against the
    /// transcript on disk, and a lane waiting overnight for an approval that
    /// still held a worker slot would be holding it for nothing.
    fn resident_while_waiting(&self) -> bool;

    /// Did this lane start a process that is still running, right now —
    /// independent of whatever [`LaneStatus`] the backend itself just
    /// reported for it?
    ///
    /// A lane mid-tool-call and a lane genuinely idle at its prompt can look
    /// identical on screen for as long as the call runs quietly, and a
    /// backend that reads the screen to tell "working" from "settled" apart
    /// is reading exactly the signal that cannot distinguish them. This is
    /// the other question — not "does it look busy" but "is anything of its
    /// own actually still running" — for a backend able to answer it from
    /// somewhere sturdier than the screen, such as a process table.
    ///
    /// `None`, the default, when the backend has no such way to check —
    /// [`crate::dispatch::Dispatcher::note_progress`] then trusts its other
    /// signal, the transcript, alone, exactly as it always has.
    fn lane_process_alive(&self, _name: &str) -> Option<bool> {
        None
    }

    /// How the turn a settled lane just finished ended, for a backend that
    /// runs each turn as a process and so is left an exit code to read, with
    /// the turn's number. Every prompt starts a turn with a number the last one
    /// did not have, so a caller that has written a turn's end down knows it
    /// is not the end of the next.
    ///
    /// Only the problem log reads it. [`LaneStatus`] reads any end of a turn
    /// as `Done`, and routing goes on trusting that: a lane that exited
    /// badly is still reminded to report, as one that exited cleanly is.
    ///
    /// `None`, the default, for a backend whose agent stays resident in a
    /// pane and leaves no exit code, and for a lane whose turn is still
    /// running or never ran.
    fn turn_end(&self, _name: &str) -> Option<(u32, TurnEnd)> {
        None
    }

    fn list_lanes(&self) -> Result<Vec<Lane>>;

    /// [`Mux::list_lanes`] for a caller that cannot wait on the multiplexer
    /// for ever, as the board cannot: a reading that hangs freezes the tab
    /// drawn from it. A backend whose listing can hang gives up after `limit`
    /// and fails with [`ListTimedOut`], so the caller can tell a slow answer
    /// from a failed one. The default is the plain listing, for a backend
    /// that reads its lanes from local files and cannot hang on another
    /// process.
    fn list_lanes_within(&self, _limit: Duration) -> Result<Vec<Lane>> {
        self.list_lanes()
    }

    /// Does the multiplexer still know the workspace and tab recorded against
    /// a task?
    ///
    /// Verified before either is reused — see
    /// [`crate::dispatch::ensure_workspace`] — because a multiplexer that
    /// restarts while the worktrees survive (a reboot, herdr being
    /// restarted) forgets every workspace and tab id it ever handed out.
    /// Reusing one blindly means `prepare_boot` reads a `tab_id` nothing
    /// answers to any more, so the pane split fails on that pass and on
    /// every pass after it.
    ///
    /// `tab_id` is `None` for a backend that records none (headless); only
    /// the workspace is checked then.
    ///
    /// `true` by default, which is right for a backend with nothing that can
    /// go stale behind its back: headless derives a workspace id from the
    /// checkout path itself, so there is no separate registry for a restart
    /// to lose track of. Herdr — fronted by a server that can restart out
    /// from under a surviving checkout — answers for real.
    fn workspace_alive(&self, _workspace_id: &str, _tab_id: Option<&str>) -> Result<bool> {
        Ok(true)
    }

    /// Open a pane on `cwd` and run `command` in it — not a bare shell for
    /// the caller to drive itself the way [`Mux::create_pane`] does, but a
    /// foreground program already running by the time the pane appears. For
    /// the board's `o`: an editor is the person's own, not a lane, so nothing
    /// here waits for it to exit or reads anything back from it.
    ///
    /// The default refuses: a backend gets this only by implementing it.
    /// Headless inherits the refusal rather than overriding it — it has no
    /// pane to run anything in at all — and is the only backend left on it:
    /// herdr is the only one that implements this.
    fn open_command(&self, _cwd: &Path, _label: &str, _command: &str) -> Result<()> {
        bail!("this backend has no pane to open a command in")
    }

    /// Whether [`Mux::open_command`] works on this backend, so a caller can
    /// say so before anything is opened. A backend that implements
    /// `open_command` overrides this to `true`; the default matches the
    /// default refusal above.
    fn can_open_command(&self) -> bool {
        false
    }

    /// Bring the pane `pane_id` in front of the person and maximize it, for
    /// whatever runs in it: an agent's pane and a command step's pane alike,
    /// which is why this goes by pane id rather than through
    /// [`Mux::focus_lane`], whose herdr call needs a live agent in the pane.
    /// On herdr that is four calls: look the pane up, switch to its
    /// workspace, switch to its tab, then maximize it.
    ///
    /// The default refuses, the same way [`Mux::open_command`] does: a
    /// backend gets this only by implementing it, and headless has no pane to
    /// bring forward.
    fn focus_pane(&self, _pane_id: &str) -> Result<()> {
        bail!("this backend has no pane to focus")
    }

    /// Whether [`Mux::focus_pane`] works on this backend, so a caller can
    /// hide the action instead of offering one that refuses. A backend that
    /// implements `focus_pane` overrides this to `true`.
    fn can_focus_pane(&self) -> bool {
        false
    }

    /// Every tab this backend currently has open on a checkout of ours,
    /// with just enough about each to judge
    /// [`crate::dispatch::sweep_anchor_tabs`]'s four conditions — never a
    /// judgement of its own, since deciding which of these to close is
    /// policy the dispatcher owns, not a backend.
    ///
    /// `Ok(vec![])` from a backend with no tabs to sweep: headless has none
    /// at all.
    fn tabs_for_sweep(&self) -> Result<Vec<SweepTab>> {
        Ok(Vec::new())
    }

    /// Close `pane_id`, if `workspace_id` is the shared `spoolway-dispatcher`
    /// workspace an earlier release opened, and say whether it was.
    ///
    /// Releases that laid tasks out as panes of one shared tab per project left
    /// that workspace and tab recorded on their task files. The shared
    /// workspace is never opened any more, but a task still recorded in it must
    /// not keep running there: [`crate::dispatch::ensure_workspace`] opens the
    /// task a workspace of its own on finding `true` here, and
    /// [`crate::teardown`] removes only the task's own checkout. Both pass the
    /// pane the task last occupied, which is not always the one recorded on its
    /// task file — only the first task of a project's run recorded the pane its
    /// tab opened with — so the pane closed here is the caller's to name, and
    /// closing it means the shared tab does not outlive the last task that
    /// used it.
    ///
    /// Only the pane is closed, never the tab or the workspace: other tasks of
    /// the project may still be in them, and a tab whose last pane closes goes
    /// with it. `false` — and nothing touched — for any workspace that is not
    /// that shared one, and by default, which is right for a backend that never
    /// had one: headless has no workspaces at all.
    fn leave_shared_workspace(&self, _workspace_id: &str, _pane_id: Option<&str>) -> Result<bool> {
        Ok(false)
    }

    /// Remove a checkout this backend cut outside the multiplexer's knowledge.
    ///
    /// Only ever called for a task with no workspace of its own — none
    /// recorded, or only the shared one [`Mux::leave_shared_workspace`] names —
    /// or one whose [`Mux::remove_workspace`] refused: otherwise the checkout goes with the
    /// workspace that owns it, and that call is what takes both. Never called
    /// for a borrowed checkout, which is a person's own.
    fn remove_checkout(&self, _path: &Path) -> Result<()> {
        Ok(())
    }

    /// Cut a task's own worktree, with git, and open its own workspace on it.
    /// The checkout lands at [`crate::repo::Repo::worktree_root`] under a directory
    /// named after `branch`, flattened by [`branch_slug`] — the one rule every
    /// backend now shares.
    fn create_workspace(
        &self,
        cwd: &Path,
        branch: &str,
        base: &str,
        label: &str,
    ) -> Result<Workspace>;
    /// Where this backend cuts the checkout of `branch` with git, when the
    /// cut can run beside the dispatcher's pass — see [`crate::cut`] — and then
    /// be adopted by [`Mux::create_workspace`] or [`Mux::cut_checkout`], which
    /// find the finished checkout and cut nothing. `None`, the default, for a
    /// backend that cuts some other way: the caller then cuts inside the pass
    /// through those two calls alone.
    fn cut_path(&self, _branch: &str) -> Option<PathBuf> {
        None
    }
    /// Cut a task's own worktree with git and open no workspace on it, for a
    /// step that shows no pane. `Ok(None)` means this backend does not split
    /// the two, and the caller falls back to [`Mux::create_workspace`]; that is
    /// the default, and what headless answers, since it never has panes to
    /// save. A checkout cut this way is later given its workspace by
    /// [`Mux::reopen_owned_pane`].
    fn cut_checkout(&self, _cwd: &Path, _branch: &str, _base: &str) -> Result<Option<PathBuf>> {
        Ok(None)
    }
    /// Remove a task's worktree, which takes its workspace with it. Never call
    /// this for a workspace that only borrowed an existing checkout: the
    /// checkout it would be asked to remove is the person's own.
    fn remove_workspace(&self, workspace_id: &str) -> Result<()>;
    /// Close a workspace that owns no worktree, leaving what it pointed at.
    fn close_workspace(&self, workspace_id: &str) -> Result<()>;
    /// Close one tab, leaving the workspace it lived in alone.
    fn close_tab(&self, tab_id: &str) -> Result<()>;
    /// Open a tab in `workspace_id` with `label`, and answer it with the
    /// bare shell pane it opens with. The person's focus stays where it was:
    /// a lane that starts in the background must not pull them out of
    /// whatever they are reading.
    ///
    /// For `dispatch.lane_layout = "tabs"`, where each step gets a tab of its
    /// own. `None` from a backend with no tabs, which is headless: the
    /// caller falls back to splitting a pane as the `panes` layout does.
    fn create_tab(
        &self,
        _workspace_id: &str,
        _cwd: &Path,
        _label: &str,
    ) -> Result<Option<Workspace>> {
        Ok(None)
    }
    /// The tab `pane_id` sits in and how many panes that tab holds, or `None`
    /// when the multiplexer no longer has the pane or has no tabs to say.
    ///
    /// A tab is closed with [`Mux::close_tab`] only when its one pane is the
    /// lane being closed: under the `panes` layout, or after a switch from it,
    /// a tab can hold the panes of several lanes, and closing it would take
    /// the running ones with it.
    fn pane_tab(&self, _pane_id: &str) -> Result<Option<PaneTab>> {
        Ok(None)
    }
    /// A bare pane in an existing checkout, for a lane that needs no worktree
    /// of its own.
    fn create_pane(&self, cwd: &Path, label: &str) -> Result<Workspace>;
    /// The same, but for a checkout this task cut for itself rather than
    /// borrowed. Two callers in [`crate::dispatch::ensure_checkout`] reach for
    /// this instead of [`Mux::create_pane`] whenever `!task.front.borrowed`:
    /// the heal path, and the arm that takes back a checkout this task cut,
    /// including one cut bare by [`Mux::cut_checkout`] for a hidden step.
    ///
    /// A backend that marks ownership on the workspace or session itself
    /// rather than asking the multiplexer directly has to re-apply that mark
    /// here, or the pane this opens answers to [`Mux::remove_workspace`] as
    /// a borrowed one and cleanup silently leaves the worktree behind.
    /// [`Mux::create_pane`] by default, which is right for a backend like
    /// herdr whose removal asks the multiplexer for the workspace's own
    /// checkout rather than trusting a mark spoolway wrote down itself. No
    /// backend overrides this any more; the one that did went with the
    /// backend it belonged to.
    fn reopen_owned_pane(&self, cwd: &Path, label: &str) -> Result<Workspace> {
        self.create_pane(cwd, label)
    }
    /// A fresh pane in `tab_id`, which is where every lane is started. A new
    /// pane is a bare shell by construction, so nothing has to be waited for
    /// and nothing has to be detected.
    ///
    /// Which pane in the tab actually gets split is this call's own decision,
    /// not the caller's: herdr has no rebalance command, so spoolway chooses
    /// the smallest one, ties to the newest, along its longer side, every
    /// time.
    fn split_pane(&self, tab_id: &str, cwd: &Path) -> Result<String>;

    /// A fresh pane in `tab_id`, split off `pane_id` rather than off the
    /// smallest pane — the pane a step that comes back replaces.
    ///
    /// The caller closes `pane_id` once this answers. Herdr gives a closed
    /// pane's area to its sibling in the split, and the new pane is the only
    /// sibling `pane_id` has just been given, so the new pane takes the whole
    /// of the old one's area and the tab's layout is unchanged.
    ///
    /// A backend with no layout to preserve splits as [`Mux::split_pane`]
    /// does, which is what the default does. A `pane_id` the multiplexer no
    /// longer has is not an error either: the old pane is gone, so there is
    /// nothing to take the place of and the smallest pane is split.
    fn split_beside(&self, tab_id: &str, _pane_id: &str, cwd: &Path) -> Result<String> {
        self.split_pane(tab_id, cwd)
    }

    /// A shell pane split off `pane_id` in `tab_id`, started in `cwd` and
    /// given focus, for a person to work in: the overrides tab's `w`, when no
    /// file manager can open the overrides folder. The pane is picked the way
    /// [`Mux::split_beside`] picks it, so it lands beside the pane named here
    /// and never beside whichever pane happens to be focused.
    ///
    /// The default refuses: a backend gets this only by implementing it, and
    /// headless has no pane for a person to look at.
    fn split_beside_focused(&self, _tab_id: &str, _pane_id: &str, _cwd: &Path) -> Result<String> {
        bail!("the {} backend has no pane to open a shell in", self.name())
    }

    /// Run a shell script in a fresh pane of `tab_id`, labelled for a person,
    /// and answer the pane it landed in. `None` from a backend with no pane
    /// to run it in — headless — which is the caller's signal to fall back to
    /// a detached run.
    ///
    /// For [`crate::command_step`]'s own use: a command step's blocking run,
    /// given a pane rather than the `setsid`-detached process it used to be
    /// spawned as. The script is the one short line that runs the caller's
    /// wrapper file (pid file, exit trap, the `run:` line itself), piped to
    /// `tee` so the pane shows every line while the log gets the same text;
    /// this call only has to land it somewhere a person can watch.
    ///
    /// `env` is not the step's own small named map alone: the caller —
    /// [`crate::dispatch::Dispatcher::start_command_in_pane`] — hands this
    /// the dispatcher's own process environment as an inherited layer, with
    /// the step's named map merged on top, same key winning to the named
    /// value. A herdr pane starts life with the multiplexer server's own
    /// environment, not the dispatcher's, and would otherwise never see
    /// anything the dispatcher was started with — `SPOOLWAY_GH`, an e2e
    /// suite's own forge stub, among it — the way a headless run's child
    /// process does by ordinary inheritance. Applied by the backend before
    /// the script runs: written to a file beside the run's other
    /// bookkeeping and sourced with one `.` command — see
    /// [`Herdr::run_in_pane`]. A person watching a herdr pane sees the `.`
    /// command land, not the environment itself; typing the whole thing in,
    /// as one `export` line, is exactly what this is avoiding — herdr cuts
    /// that line mid-value past some length and the pane's shell then waits
    /// forever on the unterminated quote it left behind.
    ///
    /// `script` itself is not built from this full map:
    /// [`crate::command_step::script_for_pane`] writes only the step's own
    /// named map into the wrapper file, since that is the small, declared
    /// contract a step actually asks for, not everything this process
    /// happens to be carrying.
    ///
    /// `key` and `label` split apart what used to be one string: `key` is the
    /// run's own `<task> · <step>` identity, unseen by anyone, that names the
    /// handover file this writes so two tasks running the same step at once
    /// never collide over it; `label` is what the pane is actually renamed
    /// to, which is the step alone, since the task's own tab already carries
    /// the task. Empty leaves the pane unlabelled, for a tab named after the
    /// step.
    ///
    /// `beside` is the pane of this command's own earlier run, when it left
    /// one standing: the new pane is split off it as [`Mux::split_beside`]
    /// does, so that closing the old one hands the new one its area. A pane
    /// the multiplexer no longer has is not an error, and the pane is split as
    /// without one.
    ///
    /// The default declines outright rather than half-answering. headless
    /// inherits it unchanged — its panes are not real, so there is nothing to split.
    #[allow(clippy::too_many_arguments)]
    fn run_in_pane(
        &self,
        _tab_id: &str,
        _beside: Option<&str>,
        _cwd: &Path,
        _key: &str,
        _label: &str,
        _script: &str,
        _env: &BTreeMap<String, String>,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    /// Whether `pane_id` holds nothing but its own shell, so a step may take
    /// it over. Answers `false` when it cannot tell, and for a backend with
    /// no real panes: a pane that might be in use is never handed away.
    ///
    /// Asked of a workspace's first pane before a later step takes it — see
    /// [`crate::task::Frontmatter::spare_pane`]. A person may have typed into it
    /// since the workspace opened.
    fn pane_is_idle(&self, _pane_id: &str) -> bool {
        false
    }

    /// Move the shell of `pane_id`, an idle pane that was open before this
    /// step came for it, to `cwd`. A person may have changed directory in it
    /// while it sat unused, and a lane started there would run outside the
    /// worktree. The default does nothing, for a backend with no such panes.
    fn change_dir(&self, _pane_id: &str, _cwd: &Path) -> Result<()> {
        Ok(())
    }

    /// Run a shell script in `pane_id`, a pane that is already open and
    /// idle, instead of splitting a new one. Answers like
    /// [`Mux::run_in_pane`], including `None` from a backend with no pane to
    /// run it in. `pane_id` itself is answered back as the pane it landed in.
    ///
    /// The arguments mean what they do for [`Mux::run_in_pane`], except that
    /// nothing is split and `beside` does not exist. The pane is relabelled,
    /// so it reads as the step that now runs in it, and moved to `cwd`, since
    /// a person may have left it elsewhere while it sat idle.
    #[allow(clippy::too_many_arguments)]
    fn run_in_open_pane(
        &self,
        _pane_id: &str,
        _cwd: &Path,
        _key: &str,
        _label: &str,
        _script: &str,
        _env: &BTreeMap<String, String>,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    /// Close a pane, killing whatever is in it whatever kind of agent that is.
    ///
    /// Never call this for a task's only pane without meaning to take its tab
    /// with it: a tab whose last pane closes goes with it, and a workspace
    /// whose last tab closes goes with that.
    fn close_pane(&self, pane_id: &str) -> Result<()>;
    /// Start a lane in `spec.pane_id`, calling `tick` once per poll of
    /// whatever this backend is waiting on internally — herdr's `agent
    /// start` can take up to two minutes, and `tick` is what keeps a
    /// dispatch pass's own keyboard-reading callback (see
    /// [`crate::dispatch::Dispatcher::pass`]) reaching the board through
    /// that whole span rather than only once this call returns. Every
    /// caller passes something, the test doubles included; a caller with no
    /// tick of its own to run passes `&mut || {}`, the same as `Dispatcher`
    /// itself does when nothing is listening. headless ignores it — it has
    /// no herdr call to wait on.
    fn start_lane(&self, spec: &LaneSpec<'_>, tick: &mut dyn FnMut()) -> Result<()>;
    fn prompt(&self, name: &str, text: &str) -> Result<()>;
    /// [`Mux::prompt`], answering whether the text sat unsent in the input
    /// box until spoolway pressed Enter again. The dispatcher writes
    /// `prompt.stalled` for it, which this trait cannot: it holds no
    /// [`crate::repo::Repo`] to write a log with. A backend that never
    /// stalls keeps the default.
    fn prompt_noting_stall(&self, name: &str, text: &str) -> Result<bool> {
        self.prompt(name, text).map(|()| false)
    }
    fn read(&self, name: &str, lines: usize) -> Result<String>;
    /// Stop a lane's turn in place, without ending the lane itself.
    ///
    /// Under a multiplexer this is a keystroke — Escape, sent the same way
    /// [`Mux::prompt`] sends `Enter` — which every agent already treats as
    /// "stop where you are". The session survives it: the pane looks exactly
    /// as it did mid-turn, so a later resume finds the same conversation
    /// there and sends it nothing, the same as a lane a person answered by
    /// hand. Headless has no keyboard to reach a running turn with, so there
    /// stopping the turn's process is the only interrupt there is — see the
    /// headless impl, which does exactly what [`Mux::stop_lane`] does.
    ///
    /// Addressed by lane name alone, like [`Mux::prompt`]: a herdr backend
    /// resolves its own pane from it, and there is no pane to close here the
    /// way [`Mux::stop_lane`] needs one for.
    fn interrupt_lane(&self, name: &str) -> Result<()>;
    /// End the agent session by closing the pane it is in. The pane is the
    /// lane's alone — its task's next step gets a new one — so there is no
    /// keystroke to guess at and no exit to wait for.
    fn stop_lane(&self, name: &str, pane_id: &str) -> Result<()>;

    /// Bring a lane's pane back in front of the person sitting there.
    ///
    /// Called by the dispatcher only when `dispatch.autofocus_panes` is on,
    /// for a task parked for a person or a lane given up on. What a person
    /// needs then is not the stage change and not the fifteen lines
    /// the notification carries, but the session as it stood when it stopped —
    /// and that session is still in its pane, in a workspace nobody is looking
    /// at. Focusing is the whole gesture; the pane is left alone otherwise.
    fn focus_lane(&self, name: &str) -> Result<()>;
    fn rename_pane(&self, pane_id: &str, label: &str) -> Result<()>;
    /// Rename a tab in place, by id.
    ///
    /// Only ever called on a tab a task cut for itself. Called both the
    /// moment such a tab is opened, whose default label is unhelpfully
    /// numeric, and again on every later pass that finds the task still
    /// sitting on it — a resumed dispatcher rediscovers the tab id from the
    /// task file, never from a rename that outlived the process that made it,
    /// so re-asserting the label costs nothing and is the only way a resumed
    /// task's tab reliably shows its slug too. Under `lane_layout = "tabs"`
    /// the same holds for each step's tab, which is named after the step
    /// instead of the task.
    ///
    /// The default does nothing and never fails: headless records no tab to
    /// rename, and a test double with no visible tab has nothing to assert
    /// about this beyond what it chooses to log.
    fn rename_tab(&self, _tab_id: &str, _label: &str) -> Result<()> {
        Ok(())
    }
}

/// Whether this process runs lanes on the headless backend.
///
/// Only the end-to-end harness asks for it, by exporting
/// `SPOOLWAY_TEST_BACKEND=headless`. Any other value, or none, means herdr.
/// There is no config key for it: a person can only ever run herdr, and a
/// setting that chose headless would be one more way to start a run that
/// nothing draws anywhere they can see. The unit tests cannot export a
/// variable without racing every other test in the process, so they ask for
/// it through [`force_headless_for_test`] instead.
pub(crate) fn headless_requested() -> bool {
    #[cfg(test)]
    if FORCE_HEADLESS.with(std::cell::Cell::get) {
        return true;
    }
    crate::platform::env_var(crate::headless::TEST_BACKEND_ENV).as_deref() == Ok("headless")
}

#[cfg(test)]
thread_local! {
    static FORCE_HEADLESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Make [`headless_requested`] answer yes on the calling thread, for the
/// rest of the test. A test runs on its own thread, so this reaches no other
/// test. It does not reach a thread the test spawns, such as a board reading:
/// that thread asks the environment, which a test build reads as unset, and so
/// gets herdr.
#[cfg(test)]
pub(crate) fn force_headless_for_test() {
    FORCE_HEADLESS.with(|f| f.set(true));
}

/// The backend this project dispatches through.
///
/// The one place a concrete backend is named. Everything downstream — the
/// dispatcher, `doctor` — works through [`Mux`], which is what
/// keeps the headless backend a harness switch rather than a code path.
pub fn backend(repo: &crate::repo::Repo) -> Result<Box<dyn Mux>> {
    let root = &repo.root;
    Ok(if headless_requested() {
        Box::new(crate::headless::Headless::new(
            root,
            &repo.home,
            repo.headless_dir(),
        ))
    } else {
        Box::new(Herdr::new(root, &repo.checkout, &repo.home))
    })
}

/// How long a prompt is given to actually start a turn before spoolway assumes
/// it was typed but never submitted, and presses Enter itself. Also the bound
/// on re-verifying after that Enter, with `herdr agent wait`.
///
/// Short on purpose: paid once or twice per lane start, and the thing it is
/// waiting for — the agent going from settled to working — happens immediately
/// or not at all. It also doubles as the stall threshold: herdr reports a
/// plain `timeout` error at exactly this bound, and spoolway reads that the
/// same as its own `agent_prompt_stalled`.
const PROMPT_SUBMIT_TIMEOUT_MS: &str = "5000";

/// The most bytes one `herdr pane run` is given. A Mac's pane garbles what is
/// typed past about 870 (858 arrived whole, 1,140 did not); this stays well
/// under it. The herdr double in `scripts/e2e/herdr-stub.sh` refuses at the
/// same number, so a longer line fails on Linux too.
const PANE_LINE_MAX: usize = 512;

/// How long [`Herdr::wait_for_pane_shell`] waits for a pane's shell to settle
/// before `agent start`, and how it is bounded rather than open-ended: a shell
/// that never settles is answered for by [`PaneBusy`], not waited on for ever.
///
/// Ten seconds, which is generous for sourcing one environment file. Anything
/// past a second is a machine under load rather than a shell thinking it over.
const PANE_SHELL_TIMEOUT: Duration = Duration::from_secs(10);

/// How often a spawned herdr call, or a pane waiting for its shell, is
/// checked: short enough to answer promptly and long enough not to spin on the
/// socket.
///
/// The poll interval [`spawn_and_wait`] and [`poll_wait`] step a
/// spawned herdr child on — the one wait [`Herdr::start_agent`],
/// [`Herdr::call_watching_for_stall`] and [`Herdr::wait_for_pane_shell`] now
/// all share, in place of each making its own.
pub(crate) const HERDR_POLL: Duration = Duration::from_millis(250);

/// Sleep for [`HERDR_POLL`], having called `tick` first — the wait
/// [`Herdr::wait_for_pane_shell`] steps on directly, and the one
/// [`spawn_and_wait`] steps on itself while also polling a spawned child's
/// pipes.
///
/// A plain sleep, on purpose, not a poll on stdin: an earlier version of
/// this put `libc::STDIN_FILENO` in the poll set to wake early on a
/// keypress, but `tick` is not always something that reads and drains one —
/// `Herdr::call_watching_for_stall`'s own callers pass `&mut || {}`, which
/// leaves a byte sitting on stdin unread. `crate::screen::poll_ready`
/// answers `POLLIN` on that byte again immediately, so the "poll instead of
/// sleep" became a 100% CPU spin for the rest of the wait rather than the
/// early wake it was meant to be (review finding 2). `tick` still runs once
/// every [`HERDR_POLL`] here — a bound this launch never had at all
/// before, when it was dead for the whole of herdr's two-minute
/// `agent start`.
fn poll_wait(tick: &mut dyn FnMut()) {
    tick();
    std::thread::sleep(HERDR_POLL);
}

/// Spawn `program` with `args` and wait for it to exit by polling, rather
/// than blocking a whole call in `std::process::Command::output`'s own
/// `wait` — the one thing that let `agent start`'s up to two minutes own
/// the thread `Dispatcher::pass`'s own `tick` callback needs to keep
/// reaching the board through. `tick` runs once per poll, whatever the
/// child is doing yet; see [`Mux::start_lane`]'s own doc for what it does
/// and why every caller has one to give it, even if that one is `&mut || {}`.
///
/// stdin is explicitly closed — `Command::output` does this too, for free,
/// by nulling any stdio left unset, but `spawn` inherits the parent's own
/// stdin unless told otherwise. Left inherited, the herdr child (and the
/// agent `agent start` launches inside the pane) would read straight from
/// the dispatcher's own raw-mode terminal, consuming the very keystrokes
/// `tick` exists to answer instead (review finding 1).
///
/// stdout and stderr are drained as they arrive rather than only once the
/// child exits: `Command::output` reads both off a background thread for
/// exactly this reason — a reply larger than a pipe's buffer (64KiB on
/// Linux) blocks the child on a write nobody is reading, and `try_wait`
/// alone would never see it exit. Polled by `crate::screen::poll_ready`,
/// which also doubles as this loop's own sleep between `try_wait` checks —
/// stdin is deliberately not in that poll set; see [`poll_wait`]'s own doc
/// for why (review finding 2).
///
/// No deadline of its own: the child ends when herdr's own `--timeout`
/// says it should, and this only ever reports what that exit already
/// carries. Inventing a spoolway-side bound here would move the two-minute
/// bound `agent start` is given — herdr's to own, not this function's.
fn spawn_and_wait(
    cwd: &Path,
    program: &str,
    args: &[&str],
    tick: &mut dyn FnMut(),
) -> Result<std::process::Output> {
    use std::io::Read;
    use std::os::unix::io::AsRawFd;

    let mut child = std::process::Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| format!("running `{program} {}`", args.join(" ")))?;
    let mut out_pipe = child.stdout.take().expect("stdout piped above");
    let mut err_pipe = child.stderr.take().expect("stderr piped above");
    let out_fd = out_pipe.as_raw_fd();
    let err_fd = err_pipe.as_raw_fd();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();

    let status = loop {
        tick();
        if let Some(status) = child
            .try_wait()
            .with_context(|| format!("waiting on `{program} {}`", args.join(" ")))?
        {
            break status;
        }
        let ready = crate::screen::poll_ready(&[out_fd, err_fd], HERDR_POLL);
        if ready.first().copied().unwrap_or(false) {
            drain_ready(&mut out_pipe, &mut stdout);
        }
        if ready.get(1).copied().unwrap_or(false) {
            drain_ready(&mut err_pipe, &mut stderr);
        }
    };
    // The child is gone, so its write ends are closed: nothing left for
    // these to read can ever block, unlike `drain_ready`'s single read
    // above, taken mid-wait while the child could still be writing more.
    let _ = out_pipe.read_to_end(&mut stdout);
    let _ = err_pipe.read_to_end(&mut stderr);
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// One read of whatever `poll_ready` just found waiting on `pipe`, mid-wait
/// in [`spawn_and_wait`]. Never more than one: `poll_ready` only promises a
/// byte is there *now*, not that a second read after this one would not
/// block on a writer that has not produced more yet.
fn drain_ready(pipe: &mut impl std::io::Read, into: &mut Vec<u8>) {
    let mut buf = [0u8; 4096];
    if let Ok(n) = pipe.read(&mut buf) {
        into.extend_from_slice(&buf[..n]);
    }
}

/// Marks an [`Mux::start_lane`] `Err` as herdr's `agent_pane_busy` refusal — the
/// pane it was asked to start in has not yet reached an interactive shell
/// prompt. Transient by construction: the pane is busy with what `start_lane`
/// itself just typed into it, and the same start succeeds on a later attempt.
///
/// The headless backend refuses with it too, when a start would overwrite a
/// lane whose previous turn is still running: there the "pane" is that old
/// lane, and the same start succeeds once its turn ends. `mid_turn` says
/// which of the two it is, so the waiting line and the reason a ten-minute
/// wait leaves on the task's `## Status Log` describe what really held the
/// start up.
///
/// The dispatcher asks for this by downcasting the `anyhow::Error`, rather than
/// the `Mux` trait growing a second return type for the one caller that needs
/// to tell a busy pane apart from every other way a launch can fail. Carries
/// the pane id itself, rather than leaving the dispatcher to dig it back out
/// of the error text, because the pass's own waiting line — "waiting for pane
/// `<id>` to reach its prompt" — needs to name it.
#[derive(Debug)]
pub struct PaneBusy {
    pub pane_id: String,
    /// The pane holds a lane still finishing a turn, rather than a shell that
    /// has not yet reached its prompt.
    pub mid_turn: bool,
}

impl std::fmt::Display for PaneBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.mid_turn {
            true => write!(
                f,
                "the lane in pane {} is still finishing a turn",
                self.pane_id
            ),
            false => write!(
                f,
                "pane {} is not yet at an interactive shell prompt",
                self.pane_id
            ),
        }
    }
}

impl std::error::Error for PaneBusy {}

/// What [`Mux::list_lanes_within`] fails with when the multiplexer had not
/// answered by the limit. Its own type so the board can reuse the last lane
/// list for a slow herdr, and keep reading a failed listing as no lanes.
#[derive(Debug)]
pub struct ListTimedOut(pub String);

impl std::fmt::Display for ListTimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ListTimedOut {}

/// The herdr backend. Shells out to the `herdr` CLI, which speaks to its server
/// over a socket and answers in JSON.
#[derive(Debug)]
pub struct Herdr {
    /// Where `herdr` is invoked from, and the repository every worktree of a
    /// task is cut from: the project root.
    pub cwd: PathBuf,

    /// The checkout a task's own workspace is anchored to — given to herdr as
    /// the `--cwd` of every `worktree open`, see
    /// [`Herdr::open_worktree_workspace`]. herdr resolves the repository a
    /// row nests under from `--cwd` and reports that resolution back as the
    /// workspace's `repo_root`, so this is the one value that decides which
    /// project's group a task's row files under in the sidebar.
    ///
    /// [`crate::repo::Repo::checkout`] as `Herdr::new` was handed it — the
    /// checkout the dispatcher actually ran in — never resolved to
    /// [`crate::repo::main_checkout`] the way it used to be here. That
    /// resolution was the bug: a dispatcher started inside a linked worktree
    /// (one release branch checked out beside another, both carrying their
    /// own `.spoolway/`) filed every task's workspace under whichever
    /// checkout `main_checkout` found instead of the one it was actually
    /// started in.
    ///
    /// Not every checkout is one herdr will actually take as `--cwd`, though.
    /// Verified against a live herdr 0.8.2: `worktree open --cwd <a linked
    /// worktree's own path> --path <checkout>` answers
    /// `{"error":{"code":"linked_worktree_source","message":"New and open
    /// worktree actions start from the repo parent workspace."}}` — the same
    /// refusal whether the linked worktree is named directly with `--cwd` or
    /// indirectly through `--workspace <ID>` of a workspace already holding
    /// one. A refusal has nowhere to fall back to, so that case is refused
    /// before this checkout is ever opened, at
    /// [`crate::commands::dispatch::check_backend_checkout`] — called after
    /// a `Herdr` already exists, but before any of its methods run.
    ///
    /// `--workspace <ID>` itself turned out not to do what its name suggests.
    /// It never opens a tab inside the named workspace and never rebinds it:
    /// `worktree open --workspace <ID>` only reads `<ID>` to find *a* repo
    /// root to resolve `--path` against, exactly as `--cwd` would, and then
    /// throws that workspace away. If `--path` is already open somewhere,
    /// the reply is the workspace that already holds it (`already_open:
    /// true`), never `<ID>`; if it is not open anywhere yet, the reply is a
    /// brand-new workspace, again never `<ID>`. An `<ID>` that does not name
    /// an existing workspace still refuses, with `workspace_not_found`, and
    /// `--workspace` and `--cwd` are mutually exclusive — herdr's own usage
    /// line refuses both together. So there is no reply shape in which
    /// `--workspace` changes which workspace a checkout lands in; spoolway
    /// never passes it, and passing it would not do anything spoolway wants.
    anchor: PathBuf,

    /// Where this run's checkouts are cut — see [`crate::repo::Repo::worktree_root`].
    worktree_root: PathBuf,

    /// Where this project's [`crate::lane_alias`] records live — written for
    /// every lane [`Herdr::start_lane`] starts and read by every call that
    /// reaches a lane by name. Resolved leniently ([`project_home_lenient`])
    /// rather than propagating a resolution failure out of every constructor:
    /// a project this cannot be resolved for has bigger problems than a
    /// missing alias file, and such a backend fails at the first lane it is
    /// asked to start.
    project_home: PathBuf,

    /// Held across [`Herdr::live_wire_names`] and [`crate::lane_alias::
    /// reserve`] in [`Herdr::start_lane`] — the one stretch of a lane's boot
    /// that is not safe on the several threads
    /// [`crate::dispatch::Dispatcher::start_lanes`] now calls `start_lane`
    /// from at once. `live_wire_names` is what decides the name `reserve`
    /// picks: two lanes of the same step and tag booting together would
    /// otherwise both read the same `agent list` before either agent had
    /// started, and both would pick the same name. The records file is
    /// guarded separately, inside `reserve`.
    ///
    /// Holds the names reserved whose `agent start` has not returned yet. A
    /// record on file no longer makes a name taken, and herdr does not list
    /// the name until its agent starts, so without this the second of two
    /// such lanes would find the first's name free. [`Herdr::start_lane`]
    /// removes the name once `agent start` has answered either way, from then
    /// on `agent list` is the truth. Only the reservation is guarded, never
    /// the rest of `start_lane`: serialising the whole boot would put back
    /// exactly the wait this task exists to remove.
    alias_reservation: Mutex<HashSet<String>>,
}

impl Herdr {
    /// `cwd` is the project root: where `herdr` is invoked from, and where
    /// [`crate::repo::Repo::worktree_root`] cuts a task's checkouts. `checkout`
    /// is [`crate::repo::Repo::checkout`] — the checkout the dispatcher was
    /// actually started in — and becomes [`Herdr::anchor`]; see its doc for
    /// why the two are kept apart rather than one collapsing into the other.
    /// `home` is [`crate::repo::Repo::home`]: the project's home as already
    /// settled, not worked out again from `cwd`, so a project whose home could
    /// not be found never gets a backend that quietly uses another folder.
    pub fn new(cwd: &Path, checkout: &Path, home: &Path) -> Herdr {
        Herdr {
            cwd: cwd.to_path_buf(),
            anchor: checkout.to_path_buf(),
            worktree_root: home.join(WORKTREES_DIR),
            project_home: home.to_path_buf(),
            alias_reservation: Mutex::new(HashSet::new()),
        }
    }

    /// One call of [`Mux::focus_pane`]'s sequence: its stdout when herdr
    /// accepts it, and [`herdr_refusal`]'s wording of the refusal when not.
    fn focus_call(&self, argv: &[String]) -> Result<String> {
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let output = spawn_and_wait(&self.cwd, "herdr", &argv, &mut || {})?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        Err(herdr_refusal(
            &argv,
            output.status,
            &String::from_utf8_lossy(&output.stderr),
        ))
    }

    fn call<T: for<'de> Deserialize<'de>>(&self, args: &[&str]) -> Result<T> {
        let raw = run(&self.cwd, "herdr", args)?;
        parse_envelope(args, &raw)
    }

    /// Type `text` into a pane and submit it — the one way spoolway reaches
    /// `herdr pane run`.
    ///
    /// Refused past [`PANE_LINE_MAX`], naming the pane and the count, with
    /// nothing typed: a Mac's pane garbles a longer line (a 1,140-byte one
    /// came out as `sh -c '/Ussh -c '/U…`) and the shell then runs whatever
    /// the garble spells. A caller with more to say writes a file and types
    /// the short line that runs it.
    fn pane_run(&self, pane: &str, text: &str) -> Result<()> {
        if text.len() > PANE_LINE_MAX {
            bail!(
                "refusing to type {} bytes into pane {pane}; a pane takes {PANE_LINE_MAX} intact",
                text.len()
            );
        }
        self.call_ignoring_result(&["pane", "run", pane, text])
    }

    /// The lanes in one `agent list` answer: the panes that hold a named
    /// agent, under the names spoolway knows them by.
    fn lanes_of(&self, list: AgentList) -> Result<Vec<Lane>> {
        let mut lanes = Vec::new();
        for raw in list.agents {
            // A pane with no agent in it is not a lane, and an unnamed
            // session is someone else's — a human's own pi or claude
            // window in the same multiplexer. Never count it, never
            // prompt it, and above all never close its pane.
            let (Some(kind), Some(wire)) = (raw.agent, raw.name) else {
                continue;
            };
            // An unreadable records file fails the listing: carrying on would
            // report every lane under its herdr name, as a lane nobody knows.
            let alias_lane = crate::lane_alias::lane_for(&self.project_home, &wire, &raw.pane_id)?;
            let name = resolve_lane_name(&wire, alias_lane.as_deref());

            lanes.push(Lane {
                name,
                kind,
                status: raw.agent_status,
                pane_id: raw.pane_id,
                tab_id: raw.tab_id,
                workspace_id: raw.workspace_id,
                cwd: raw.cwd,
                launch_pending: raw.launch_pending,
                interactive_ready: raw.interactive_ready,
            });
        }
        Ok(lanes)
    }

    /// `agent list` run as `program`, stopped with its whole group once
    /// `limit` has passed. [`Herdr::call`] waits for ever, which is right for
    /// the dispatcher's own calls and wrong for the board's: a herdr that
    /// hangs would hold every reading, and the dispatch tab with it. `program`
    /// is a parameter so a test can put a stand-in in its place without
    /// touching the process-wide `PATH`.
    pub(crate) fn list_lanes_via(&self, program: &str, limit: Duration) -> Result<Vec<Lane>> {
        let args = ["agent", "list"];
        // Counted like every call through `repo::run`, so a test of how often
        // a reading calls herdr still sees this one.
        #[cfg(test)]
        crate::repo::note_process_run(&self.cwd);
        match bounded(
            program,
            &self.cwd,
            &args,
            &[],
            limit,
            &GitCapture {
                stdout: true,
                stderr: true,
                at_deadline: &|_| {},
            },
        ) {
            GitWithin::NotRun => bail!("could not run `{program} agent list`"),
            GitWithin::TimedOut => Err(ListTimedOut(format!(
                "`{program} agent list` gave no answer within {}s and was stopped; \
                 the board shows the last lane list it had until herdr answers",
                limit.as_secs_f32()
            ))
            .into()),
            GitWithin::Finished {
                success: false,
                stderr,
                status,
                ..
            } => bail!(
                "`{program} agent list` failed ({status}): {}",
                String::from_utf8_lossy(&stderr).trim()
            ),
            GitWithin::Finished { stdout, .. } => {
                let list: AgentList = parse_envelope(&args, &String::from_utf8_lossy(&stdout))?;
                self.lanes_of(list)
            }
        }
    }

    fn call_ignoring_result(&self, args: &[&str]) -> Result<()> {
        run(&self.cwd, "herdr", args)?;
        Ok(())
    }

    /// Run a herdr call whose failure might be a *reported* stall rather than
    /// a real one, and say which it was.
    ///
    /// `repo::run` folds stderr into a formatted `anyhow` message on a non-zero
    /// exit, which is enough for every other caller here but throws away the
    /// one thing this call needs: herdr's own JSON error envelope, written to
    /// stderr on failure, carrying a `code`. So this runs `herdr` itself and
    /// reads that envelope directly, rather than pattern-matching the text
    /// `run` would have produced.
    ///
    /// `tick` is [`spawn_and_wait`]'s own — [`Mux::prompt`], the only caller,
    /// has no dispatch-pass tick of its own to hand in (it is reached from
    /// `commands::lanes` too, with no pass anywhere near it), so it always
    /// passes `&mut || {}`. Kept as a parameter rather than hardcoded here
    /// so this shares the one wait [`Herdr::start_agent`] and
    /// [`Herdr::wait_for_pane_shell`] use, instead of a second copy of it.
    fn call_watching_for_stall(&self, args: &[&str], tick: &mut dyn FnMut()) -> PromptOutcome {
        // `spawn_and_wait` already attaches its own "running `herdr …`"
        // context to a spawn failure — nothing further is added here, or
        // that sentence would read twice (review finding 3).
        let output = match spawn_and_wait(&self.cwd, "herdr", args, tick) {
            Ok(output) => output,
            Err(err) => return PromptOutcome::Failed(err),
        };

        if output.status.success() {
            return PromptOutcome::Started;
        }

        let stderr = String::from_utf8_lossy(&output.stderr);
        if let Ok(envelope) = serde_json::from_str::<Envelope<serde_json::Value>>(&stderr)
            && let Some(error) = envelope.error
            && matches!(
                error.code.as_deref(),
                Some("agent_prompt_stalled") | Some("timeout")
            )
        {
            return PromptOutcome::Stalled;
        }

        PromptOutcome::Failed(herdr_refusal(args, output.status, &stderr))
    }

    /// Wait for `pane_id`'s foreground process group to be its own shell,
    /// bounded by [`PANE_SHELL_TIMEOUT`] and polled at [`HERDR_POLL`].
    ///
    /// Called between handing the pane its environment and `agent start`, to
    /// close the race [`Herdr::start_lane`]'s own doc comment describes: the
    /// shell is still busy sourcing what was just typed into it when `agent
    /// start` asks herdr for an "existing pane at an interactive shell
    /// prompt", and herdr answers `agent_pane_busy`.
    ///
    /// Never refuses on its own account — a pane that has not settled by the
    /// bound, or a `pane process-info` call that itself errors, is left for
    /// `agent start` to answer for, with [`PaneBusy`] as the caller's own
    /// backstop for exactly that expiry.
    ///
    /// `tick` runs once per poll, through [`poll_wait`] — the same sleep
    /// [`spawn_and_wait`] steps on, since this loop spawns no child of its
    /// own (each check is its own short-lived `herdr pane process-info`)
    /// and so cannot share that function directly.
    fn wait_for_pane_shell(&self, pane_id: &str, tick: &mut dyn FnMut()) {
        let deadline = Instant::now() + PANE_SHELL_TIMEOUT;
        loop {
            let ready = self.pane_is_idle(pane_id);
            if ready || Instant::now() >= deadline {
                return;
            }
            poll_wait(tick);
        }
    }

    /// Run herdr's `agent start`, telling its `agent_pane_busy` refusal apart
    /// from every other way it can fail, and reading its `agent_not_ready`
    /// answer as a lane that started.
    ///
    /// Like [`Herdr::call_watching_for_stall`], this bypasses `repo::run` to
    /// read herdr's own JSON error envelope off stderr, rather than the
    /// formatted message `run` would already have thrown the `code` field
    /// away to produce — but unlike that caller, it asks about two codes
    /// only, `agent_pane_busy` and `agent_not_ready` (below); every other
    /// code, and every failure carrying no envelope at all, comes back
    /// exactly as fatal as [`Herdr::call_ignoring_result`] would have left
    /// it, with the same message `run` itself would have formatted.
    ///
    /// `agent_not_ready` is herdr's answer when the agent is up but `blocked`
    /// during startup, as Claude is on its trust dialog: herdr exits 1 yet
    /// keeps the agent listed. That is a lane waiting on a person, not a
    /// failed launch, so it is `Ok` here. Failing it would close the pane
    /// holding the dialog and spend one of the task's launch attempts on a
    /// lane that is fine. The dispatcher reads the lane's status next and
    /// types nothing into a blocked one — see `boot_prompt`. A lane that was
    /// not blocked after all is prompted as usual, and a prompt that fails
    /// tears it down there.
    ///
    /// `tick` is [`spawn_and_wait`]'s own — `agent start` is bounded at two
    /// minutes by herdr, not by spoolway, and this is what keeps a dispatch
    /// pass's keyboard-reading callback reaching the board through that
    /// whole span instead of only once this returns. See [`Mux::start_lane`].
    fn start_agent(&self, args: &[&str], pane_id: &str, tick: &mut dyn FnMut()) -> Result<()> {
        // `spawn_and_wait` already attaches its own "running `herdr …`"
        // context to a spawn failure — see [`Herdr::call_watching_for_stall`]
        // and review finding 3.
        let output = spawn_and_wait(&self.cwd, "herdr", args, tick)?;
        if output.status.success() {
            return Ok(());
        }

        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_not_ready_envelope(&stderr) {
            return Ok(());
        }
        let err = anyhow!(
            "`herdr {}` failed ({}): {}",
            args.join(" "),
            output.status,
            stderr.trim()
        );
        match is_pane_busy_envelope(&stderr) {
            true => Err(anyhow::Error::new(PaneBusy {
                pane_id: pane_id.to_string(),
                mid_turn: false,
            })
            .context(err)),
            false => Err(err),
        }
    }

    /// Where this backend cuts `branch`'s checkout. The one place the path is
    /// worked out: [`Mux::cut_path`] answers it to a cut running beside the
    /// pass, and the cut here adopts what that cut made only if the two
    /// agree.
    fn checkout_path(&self, branch: &str) -> PathBuf {
        self.worktree_root.join(branch_slug(branch))
    }

    /// Cut a task's own worktree with git, and say where it landed. See
    /// [`Mux::create_workspace`]. The directory is named after the branch
    /// slug, the rule every backend now shares — see [`branch_slug`].
    fn cut_task_worktree(&self, branch: &str, base: &str) -> Result<PathBuf> {
        let path = self.checkout_path(branch);
        cut_worktree(&self.cwd, &path, branch, base)?;
        Ok(path)
    }

    /// Whether this process is running in a pane at all, right now.
    ///
    /// Asked of herdr rather than read out of `HERDR_PANE_ID`, because the
    /// environment a pane's shell was started with is fixed at that moment,
    /// and herdr's own bookkeeping is what stays current if a pane is ever
    /// moved elsewhere.
    ///
    /// `false` when there is no pane to speak of: `dispatch` run from an
    /// ordinary terminal that can still reach the server — the case
    /// `commands::dispatch`'s own pane gate refuses on.
    fn own_pane(&self) -> bool {
        self.call::<serde_json::Value>(&["pane", "current"]).is_ok()
    }

    /// The name herdr knows `lane` by: the alias [`Herdr::start_lane`]
    /// reserved for it in [`crate::lane_alias`], or, for a lane started before
    /// every lane had one, its readable spelling [`to_agent_name`] when that
    /// fits herdr's 32-character rule.
    ///
    /// `Err` for a lane that has no alias on record and whose readable
    /// spelling does not fit either: it was never started through this
    /// backend. Every caller past a real `start_lane` reaches a lane that is
    /// at least one of the two. `Err` too when the records file does not
    /// parse.
    fn wire_name(&self, lane: &str) -> Result<String> {
        let alias = crate::lane_alias::alias_for(&self.project_home, lane)?;
        resolve_wire_name(lane, alias.as_deref()).with_context(|| {
            format!(
                "no herdr name is on record for lane `{lane}`, and its full name is too long \
                 for herdr's own wire spelling — has this lane actually been started?"
            )
        })
    }

    /// Every wire name a live `agent list` answers with right now — read
    /// fresh immediately before [`crate::lane_alias::reserve`] picks a name,
    /// so a clash with a session this project's own records know nothing
    /// about (a human's own scratch session, or another project's lane
    /// sharing the same multiplexer) is refused before it is ever asked for,
    /// rather than only noticed once herdr itself refuses the launch.
    fn live_wire_names(&self) -> Result<HashSet<String>> {
        let list: AgentList = self.call(&["agent", "list"])?;
        Ok(list.agents.into_iter().filter_map(|raw| raw.name).collect())
    }

    /// A lane's herdr name, `<step>-<tag>` — [`Self::live_wire_names`] plus
    /// [`crate::lane_alias::reserve`], under [`Self::alias_reservation`], after
    /// [`Self::release_old_name`].
    fn reserve_alias(&self, lane: &str, pane_id: &str) -> Result<String> {
        self.release_old_name(lane)?;
        self.reserve_alias_with(lane, pane_id, || self.live_wire_names())
    }

    /// Take `lane`'s name away from its own old agent, if that agent is still
    /// live: a step that runs again gets the same `<step>-<tag>` as before,
    /// and herdr refuses a name a live agent holds. `agent rename --clear`
    /// leaves the old agent running, unnamed, so its pane is not closed.
    ///
    /// Only an agent that is the lane's own is stripped, see
    /// [`names_held_by_lane`]. A name held by anyone else is another task's
    /// lane or a person's session, and stays taken, so the tag grows instead.
    ///
    /// An agent that exits between the `agent list` here and the rename is
    /// not a failure: the name is free, which is what this wanted. The rename
    /// then answers `no_such_agent`, and a second `agent list` that no longer
    /// shows the name tells that apart from a rename that really failed.
    fn release_old_name(&self, lane: &str) -> Result<()> {
        let list: AgentList = self.call(&["agent", "list"])?;
        let live: Vec<(String, String)> = list
            .agents
            .into_iter()
            .filter_map(|raw| Some((raw.name?, raw.pane_id)))
            .collect();
        let own = names_held_by_lane(lane, &live, |name, pane| {
            crate::lane_alias::lane_for(&self.project_home, name, pane)
        })?;
        for name in own {
            if let Err(err) = self.call_ignoring_result(&["agent", "rename", &name, "--clear"])
                && self.live_wire_names()?.contains(&name)
            {
                return Err(err);
            }
        }
        Ok(())
    }

    /// [`Self::reserve_alias`] without [`Self::release_old_name`], and with
    /// the `agent list` call handed in, so a test with no `herdr` can drive
    /// the same locked path `start_lane` takes — `live_wire_names` shells out
    /// to a real `herdr`.
    fn reserve_alias_with(
        &self,
        lane: &str,
        pane_id: &str,
        taken: impl FnOnce() -> Result<HashSet<String>>,
    ) -> Result<String> {
        // Held across both calls — see [`Self::alias_reservation`]'s own
        // doc — so two lanes booting on their own threads never read the
        // same "taken" picture and reserve the same name.
        let mut pending = self.alias_reservation.lock().unwrap();
        let mut taken = taken()?;
        taken.extend(pending.iter().cloned());
        let alias = crate::lane_alias::reserve(&self.project_home, lane, pane_id, &taken)?;
        pending.insert(alias.clone());
        Ok(alias)
    }

    /// The workspace already open on this checkout, if one is.
    fn workspace_holding(&self, cwd: &Path) -> Result<Option<String>> {
        let list: WorkspaceList = self.call(&["workspace", "list"])?;
        Ok(list
            .workspaces
            .into_iter()
            .find(|w| w.worktree.as_ref().is_some_and(|t| t.checkout_path == cwd))
            .map(|w| w.workspace_id))
    }

    /// Which pane in `tab_id` the next lane should split off, and along which
    /// side: the smallest pane in the tab's live geometry, halved along its
    /// longer side — herdr has no rebalance command, so a tab left to grow by
    /// always splitting the newest pane degenerates into slivers, and this
    /// is spoolway's decision to make every time.
    ///
    /// Two calls. `pane list` names a pane in the tab, because `pane
    /// layout` is addressed by pane rather than by tab and the layout that
    /// pane is in is the whole tab's, rects and all — asking `pane layout`
    /// for a tab directly is a usage error herdr answers on stderr, which
    /// arrives here as an unparseable envelope and reads, one layer up, as a
    /// tab this multiplexer has never heard of.
    ///
    /// Also answers the tab's own pane ids, read off this same `pane
    /// layout` call rather than a third one — see [`Herdr::split_pane`],
    /// which needs exactly this set, from exactly this moment, to tell
    /// which pane the split actually made.
    fn pane_to_split(&self, tab_id: &str) -> Result<(SplitTarget, HashSet<String>)> {
        let list: PaneList = self.call(&["pane", "list"])?;
        // Read off this same `pane list` reply, before it is consumed below
        // — see [`Herdr::split_pane`], which needs this tab's pane ids from
        // *this* moment. Taken from `pane list` rather than the `pane
        // layout` call two lines down: the two are different herdr
        // commands, and a before/after comparison is only meaningful when
        // both sides come from the same one.
        let before = pane_ids_in_tab(&list, tab_id);
        let any = list
            .panes
            .into_iter()
            .find(|p| p.tab_id.as_deref() == Some(tab_id))
            .with_context(|| format!("tab `{tab_id}` has no panes to split"))?;
        let layout: PaneLayout = self.call(&["pane", "layout", "--pane", &any.pane_id])?;
        let target = choose_split(layout.layout).context("this tab has no panes to split")?;
        Ok((target, before))
    }

    /// Split `target` along its direction and answer the pane that appeared,
    /// confirmed against `before` — the tab's panes as `pane list` named them
    /// just ahead of the split. Shared by [`Mux::split_pane`],
    /// [`Mux::split_beside`] and [`Mux::split_beside_focused`], which differ
    /// only in which pane they pick and whether the new one takes focus. A
    /// lane's pane never does: it would pull a person away from whatever
    /// they were looking at each time a step starts.
    fn split_at(
        &self,
        tab_id: &str,
        cwd: &Path,
        target: SplitTarget,
        before: HashSet<String>,
        focus: bool,
    ) -> Result<String> {
        let path = cwd.display().to_string();
        // `--pane`, never the positional `pane split <id>`: the positional form
        // splits the *focused* pane and ignores the one it was given, which
        // silently splits a pane in whatever workspace a person is looking at.
        let created: PaneSplit = self.call(&[
            "pane",
            "split",
            "--pane",
            &target.pane_id,
            "--direction",
            target.direction,
            "--cwd",
            &path,
            if focus { "--focus" } else { "--no-focus" },
        ])?;
        let reported = created.pane.pane_id;
        // Read back from `pane list` rather than trusted outright: a `.pane`
        // file once held `w8:p4` while herdr had `w8:p5`, because the split's
        // own JSON reply had already drifted from the multiplexer's own
        // bookkeeping by the time this ran. `confirm_split` takes it from
        // there — see its own doc for what it checks and why it is a
        // function of its own rather than living inline here.
        let list: PaneList = self.call(&["pane", "list"])?;
        let after = pane_ids_in_tab(&list, tab_id);
        match confirm_split(&before, &after, &reported) {
            Ok(pane) => Ok(pane),
            Err(err) => {
                // The split itself already happened by the time a refusal
                // is reached, and nothing upstream gets a pane id to close.
                // Exactly one new pane is provably this split's own, so it
                // is closed here rather than left as a bare shell in the
                // task's tab on every pass — three such passes park the
                // task, each with an orphan behind it. With more than one,
                // ownership is ambiguous and `confirm_split`'s own message
                // says none was touched.
                let mut appeared = after.difference(&before);
                if let (Some(only), None) = (appeared.next(), appeared.next()) {
                    let _ = self.close_pane(only);
                    bail!("{err} — closed `{only}`, the pane this split left behind");
                }
                Err(err)
            }
        }
    }

    /// [`Herdr::pane_to_split`] for a split that has to land on `pane_id`: the
    /// pane a returning step replaces, halved along its own longer side.
    ///
    /// Falls back to the smallest-pane rule when herdr no longer has
    /// `pane_id`, because a person closed it or it never survived a restart of
    /// the multiplexer.
    fn pane_to_split_beside(
        &self,
        tab_id: &str,
        pane_id: &str,
    ) -> Result<(SplitTarget, HashSet<String>)> {
        let list: PaneList = self.call(&["pane", "list"])?;
        let before = pane_ids_in_tab(&list, tab_id);
        if before.contains(pane_id)
            && let Ok(layout) = self.call::<PaneLayout>(&["pane", "layout", "--pane", pane_id])
            && let Some(target) = split_of(layout.layout, pane_id)
        {
            return Ok((target, before));
        }
        self.pane_to_split(tab_id)
    }

    /// Open a workspace on a checkout this project owns, bound to the project
    /// it was cut from.
    ///
    /// `worktree open`, never `workspace create`: herdr resolves the
    /// repository a row nests under from `--cwd`, so `--cwd` is the dispatch
    /// checkout ([`Herdr::anchor`]) and `--path` is the checkout just cut or
    /// reopened. That is what puts the row under the project's own row in
    /// the sidebar instead of flat beside it, and what leaves `worktree
    /// remove` something to remove later.
    ///
    /// Shared by the first cut ([`Mux::create_workspace`]) and the heal path
    /// ([`Mux::reopen_owned_pane`]), because a checkout that is reopened after
    /// herdr forgot it belongs in exactly the same place it did the first
    /// time.
    fn open_worktree_workspace(&self, checkout: &Path, label: &str) -> Result<Workspace> {
        let path = checkout.display().to_string();
        // The checkout the dispatcher actually ran in, not `self.cwd`
        // outright: see [`Herdr::anchor`]'s own doc for why the two are
        // kept apart, which is exactly the case this call exists to get
        // right.
        let root = self.anchor.display().to_string();
        let argv = worktree_open_argv(&root, &path, label);
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let created: WorkspaceCreated = self.call(&args)?;
        Ok(Workspace {
            workspace_id: created.workspace.workspace_id,
            pane_id: created.root_pane.pane_id,
            tab_id: created.root_pane.tab_id,
            checkout_path: checkout.to_path_buf(),
        })
    }

    /// The tab a workspace already has, if it has one — found, never opened:
    /// [`Herdr::create_pane`] splits a fresh pane into what this answers
    /// instead of `tab create`-ing a second tab beside it, which is the
    /// anchor tab this task exists to stop leaving behind. See [`tab_in`].
    fn existing_tab(&self, workspace: &str) -> Result<Option<String>> {
        let tabs: TabList = self.call(&["tab", "list", "--workspace", workspace])?;
        Ok(tab_in(tabs))
    }

    /// Rename `pane` to `label`, unless there is none: a pane that is alone
    /// in a tab named after its step stays unlabelled.
    fn label_pane(&self, pane: &str, label: &str) -> Result<()> {
        match label.is_empty() {
            true => Ok(()),
            false => self.rename_pane(pane, label),
        }
    }

    /// Type a command step's environment and script into `pane`, as
    /// [`Mux::run_in_pane`] and [`Mux::run_in_open_pane`] both do. What a
    /// failure leaves behind is the caller's to clean up: a pane it split
    /// itself is closed, one that was already open is left standing.
    fn type_script(
        &self,
        pane: &str,
        key: &str,
        script: &str,
        env: &BTreeMap<String, String>,
    ) -> Result<()> {
        // Written to a file and sourced, rather than typed ahead of the
        // script as one `export` line — see [`hand_environment`]'s own doc
        // for why: this map is the dispatcher's whole inherited environment,
        // large enough that a herdr pane has cut it mid-value before, and a
        // shell left waiting on the unterminated quote that leaves behind
        // never gets as far as the script line below it.
        //
        // Named off `key`, never `label`: `label` is the step alone, and two
        // tasks running the same step at once would otherwise hand each
        // other's environment file the same name.
        if !env.is_empty() {
            let handover_key = format!("{} · handover", lane_task(key));
            let source = self.hand_environment(crate::command_step::RUN_DIR, &handover_key, env)?;
            self.pane_run(pane, &source)?;
        }
        self.pane_run(pane, script)
    }

    /// Write `env` to `<project home>/<dir_name>/<key>.<ext>` and answer the
    /// one `.` command that sources it — the file [`Mux::run_in_pane`] and
    /// [`Herdr::start_lane`] hand a pane instead of typing the environment in
    /// directly.
    ///
    /// `dir_name` puts the file beside whichever bookkeeping the caller
    /// already keeps: [`crate::command_step::RUN_DIR`] for a command step's
    /// run, [`crate::dispatch::SYSTEM_PROMPTS_DIR`] for a lane, next to its
    /// own composed system prompt. Overwritten on every call rather than
    /// rolled aside the way a log is — see
    /// [`crate::command_step::Runs::prev_log_path`] — because nothing here
    /// is ever read a second time: the one `.` command that follows is the
    /// file's only reader, and a fresh pane always wants the current
    /// environment, never a generation back.
    ///
    /// Written one assignment per line — [`crate::platform::env_export_lines`],
    /// not the single-line `env_export` a pane is typed — matching the
    /// task's own mockup.
    ///
    /// This is the dispatcher's whole inherited environment for a command
    /// step — see [`crate::dispatch::Dispatcher::start_command_in_pane`] —
    /// so whatever secret it was started with (a forge token, an API key)
    /// lands in this file too. Created `0600` right after writing it, so a
    /// shared machine's other users see a directory listing and nothing
    /// more.
    fn hand_environment(
        &self,
        dir_name: &str,
        key: &str,
        env: &BTreeMap<String, String>,
    ) -> Result<String> {
        let dir = self.project_home.join(dir_name);
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(format!("{key}.env"));
        std::fs::write(
            &path,
            format!("{}\n", crate::platform::env_export_lines(env)),
        )
        .with_context(|| format!("writing {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .with_context(|| format!("restricting {}", path.display()))?;
        }
        Ok(crate::platform::source_command(&path))
    }
}

/// The pane in a tab's layout to split, and the side to halve it along.
///
/// Its own function so the rule can be read against a captured `pane layout`
/// payload — the shape of that payload is the whole of what went wrong here
/// once already.
///
/// The target is the smallest pane in the layout by area, ties breaking
/// toward the pane listed last — same as a fresh split is appended, so a tie
/// prefers the newest pane. Halving the smallest pane along its longer side,
/// over and over, is what grows a tab into the Fibonacci spiral a person
/// expects: one pane cuts side by side, the pane that leaves cuts top and
/// bottom, and so on. No floor is needed underneath it — a pane can never be
/// cut along the side it is already short on, so halving the longer side is
/// itself the floor.
fn choose_split(layout: RawLayout) -> Option<SplitTarget> {
    // Not `min_by_key`: it returns the *first* of several equally minimum
    // elements, which would tie-break to the earliest pane and break states
    // 2 and 4. Folded by hand instead, keeping the running minimum only on a
    // strict `<` — an equal-area pane always replaces it, so the last of
    // several equally small panes wins, matching `pane layout`'s own append
    // order.
    let chosen =
        layout
            .panes
            .into_iter()
            .fold(None::<RawPaneRect>, |smallest, p| match &smallest {
                Some(s) if s.rect.width * s.rect.height < p.rect.width * p.rect.height => smallest,
                _ => Some(p),
            })?;
    Some(SplitTarget {
        direction: split_direction(&chosen.rect),
        pane_id: chosen.pane_id,
    })
}

/// The side a pane of this size is halved along: its longer one.
///
/// A terminal cell is roughly twice as tall as it is wide, so height is
/// counted double before the two are compared — an exact tie, both sides
/// equally square, resolves to `down`.
fn split_direction(rect: &RawRect) -> &'static str {
    match rect.width > rect.height * 2 {
        true => "right",
        false => "down",
    }
}

/// The split that lands on `pane_id` itself, halved along its own longer
/// side, or `None` when the layout has no such pane.
///
/// For a step that comes back: its new pane is split off the old pane rather
/// than off the smallest, so that closing the old pane afterwards hands the
/// new one the old one's whole area. Herdr gives a closed pane's area to its
/// sibling in the split it closes out of, and splitting `pane_id` makes the
/// new pane its only sibling. Splitting any other pane would leave the old
/// pane's area to a neighbour, and the tab would no longer look the way the
/// step left it. Its own function, like [`choose_split`], so the rule can be
/// read against a captured `pane layout` payload.
fn split_of(layout: RawLayout, pane_id: &str) -> Option<SplitTarget> {
    let pane = layout.panes.into_iter().find(|p| p.pane_id == pane_id)?;
    Some(SplitTarget {
        direction: split_direction(&pane.rect),
        pane_id: pane.pane_id,
    })
}

/// The tab of a `tab list` reply that a workspace already has, if it has one
/// — the first one herdr names, since a task's workspace
/// is never opened with more than one until a stray anchor
/// (one left by a session predating this fix, or by a crash) puts a second
/// beside it for the sweep to find later. Its own function, like
/// [`choose_split`], so it can be read against a captured `tab list` payload.
fn tab_in(tabs: TabList) -> Option<String> {
    tabs.tabs.into_iter().next().map(|t| t.tab_id)
}

/// Is this the shared workspace an earlier release opened for every run?
///
/// Identified by its label *and* by holding no checkout, and both halves are
/// needed: the workspace was opened on a directory that is not a checkout, so
/// herdr bound no worktree to it, while the workspace herdr labels after a
/// repository directory carries one. Its own function, like [`tab_in`], so the
/// rule can be read against a captured `workspace list` payload.
fn is_retired_shared_workspace(workspace: &RawWorkspaceEntry) -> bool {
    workspace.label == DISPATCH_WORKSPACE_LABEL && workspace.worktree.is_none()
}

/// Every pane `pane list` says sits in `tab_id`, right now — the account
/// [`Herdr::split_pane`] takes both before and after a split, so the pane
/// that *appeared* between the two readings is the one it trusts, rather
/// than the split's own JSON reply. Its own function, like [`choose_split`],
/// so the rule can be read against a captured `pane
/// list` payload rather than only against a live herdr.
fn pane_ids_in_tab(list: &PaneList, tab_id: &str) -> HashSet<String> {
    list.panes
        .iter()
        .filter(|p| p.tab_id.as_deref() == Some(tab_id))
        .map(|p| p.pane_id.clone())
        .collect()
}

/// The tab `pane_id` sits in and the panes that tab holds, read off one `pane
/// list` reply. `None` for a pane the reply does not name, or names without
/// a tab. Its own function, like [`pane_ids_in_tab`], so the rule can be read
/// against a captured payload.
fn pane_tab_in(list: &PaneList, pane_id: &str) -> Option<PaneTab> {
    let tab_id = list
        .panes
        .iter()
        .find(|p| p.pane_id == pane_id)?
        .tab_id
        .clone()?;
    let panes = pane_ids_in_tab(list, &tab_id).len();
    Some(PaneTab { tab_id, panes })
}

/// Which pane a split actually made, confirmed against the multiplexer's
/// own account rather than trusted from the split's own reply.
///
/// `before` and `after` are [`pane_ids_in_tab`]'s answer for the same tab,
/// read from two separate `pane list` calls straddling the split; `reported`
/// is the pane id the split's own JSON reply claimed. Its own function, like
/// [`choose_split`], so each of the three ways this can
/// refuse — nothing new appeared, more than one pane appeared, or the one
/// that did disagrees with the reply — has a test of its own, rather than
/// living only inline in [`Herdr::split_pane`] where nothing exercises the
/// refusals directly.
fn confirm_split(
    before: &HashSet<String>,
    after: &HashSet<String>,
    reported: &str,
) -> Result<String> {
    let mut appeared = after.difference(before);
    let confirmed = match (appeared.next(), appeared.next()) {
        (Some(only), None) => only.clone(),
        (None, _) => bail!(
            "herdr pane split reported pane `{reported}`, but no new pane appeared — \
             refusing to record a pane id that might not exist"
        ),
        (Some(_), Some(_)) => bail!(
            "herdr pane split left more than one new pane behind — refusing to guess \
             which one is `{reported}`, so none of them was closed: close the one this \
             split made by hand"
        ),
    };
    if confirmed != reported {
        bail!(
            "herdr pane split reported pane `{reported}`, but the pane that actually \
             appeared is `{confirmed}` — refusing to record a pane id that disagrees with \
             the multiplexer's own pane list"
        );
    }
    Ok(confirmed)
}

/// Whether a herdr error envelope on stderr names the `agent_pane_busy` code
/// — [`Herdr::start_agent`]'s own read, pulled into its own function, like
/// [`choose_split`] and [`confirm_split`] beside it, so it can be checked
/// against a captured envelope directly rather than only through a live
/// herdr process.
fn is_pane_busy_envelope(stderr: &str) -> bool {
    envelope_code(stderr).as_deref() == Some("agent_pane_busy")
}

/// Whether a herdr error envelope on stderr names the `agent_not_ready` code:
/// the agent started and is `blocked` during startup — see
/// [`Herdr::start_agent`].
fn is_not_ready_envelope(stderr: &str) -> bool {
    envelope_code(stderr).as_deref() == Some("agent_not_ready")
}

/// The `error.code` of a herdr error envelope, or `None` when stderr holds
/// no decodable envelope.
fn envelope_code(stderr: &str) -> Option<String> {
    serde_json::from_str::<Envelope<serde_json::Value>>(stderr)
        .ok()
        .and_then(|envelope| envelope.error)
        .and_then(|error| error.code)
}

/// Which pane [`Herdr::split_pane`] should split, and along which side.
struct SplitTarget {
    pane_id: String,
    direction: &'static str,
}

#[derive(Debug, Deserialize)]
struct PaneList {
    panes: Vec<RawPaneRow>,
}

/// One row of `pane list`. `tab_id` is optional because a backend without
/// tabs answers without one, the same way [`Workspace::tab_id`] is optional.
#[derive(Debug, Deserialize)]
struct RawPaneRow {
    pane_id: String,
    #[serde(default)]
    tab_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TabList {
    tabs: Vec<RawTabRow>,
}

/// One row of `tab list`: the id, and the label herdr shows for it when the
/// row carries one. Anything else on a row is dropped rather than rejected.
#[derive(Debug, Deserialize)]
struct RawTabRow {
    tab_id: String,
    #[serde(default)]
    label: Option<String>,
}

/// `pane layout` answers about the whole tab the pane it was given sits in,
/// under one `layout` key.
#[derive(Debug, Deserialize)]
struct PaneLayout {
    layout: RawLayout,
}

#[derive(Debug, Deserialize)]
struct RawLayout {
    panes: Vec<RawPaneRect>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawPaneRect {
    pane_id: String,
    rect: RawRect,
}

#[derive(Debug, Clone, Deserialize)]
struct RawRect {
    width: i64,
    height: i64,
}

#[derive(Debug, Deserialize)]
struct Envelope<T> {
    result: Option<T>,
    error: Option<EnvelopeError>,
}

#[derive(Debug, Deserialize)]
struct EnvelopeError {
    /// Absent on an envelope with nothing machine-readable to say — an
    /// ordinary usage error, say. Present and equal to `agent_prompt_stalled`
    /// or `timeout` is the one thing [`Herdr::call_watching_for_stall`] acts
    /// on; anything else is just folded into the message.
    #[serde(default)]
    code: Option<String>,
    message: String,
}

/// What one herdr call made toward starting a lane's turn: the turn began,
/// herdr itself reported the submission stalled, or something else went
/// wrong.
enum PromptOutcome {
    Started,
    Stalled,
    Failed(anyhow::Error),
}

/// What `herdr pane process-info` answers about a pane's foreground job —
/// [`Herdr::wait_for_pane_shell`]'s own payload.
#[derive(Debug, Deserialize)]
struct ProcessInfo {
    foreground: ForegroundProcess,
}

#[derive(Debug, Deserialize)]
struct ForegroundProcess {
    /// Whether the process group in the foreground right now is the pane's
    /// own shell, rather than something still running in it.
    is_shell: bool,
}

/// What `herdr pane current` answers, read by [`Herdr::own_pane_id`] for the
/// calling pane's own id. herdr sends more — the workspace and tab the pane
/// sits in — and nothing here reads it.
#[derive(Debug, Deserialize)]
struct PaneCurrentResult {
    pane: PaneLocation,
}

#[derive(Debug, Deserialize)]
struct PaneLocation {
    pane_id: String,
}

/// The result out of the JSON envelope `raw`, which herdr printed for the call
/// `args`: its error's message when it carries one, and a description of what
/// was wrong with the output otherwise. The one reading for [`Herdr::call`]
/// and for [`Herdr::focus_pane`]'s `pane get`.
fn parse_envelope<T: for<'de> Deserialize<'de>>(args: &[&str], raw: &str) -> Result<T> {
    let envelope: Envelope<T> = serde_json::from_str(raw).with_context(|| {
        format!(
            "herdr {} returned output that is not the expected JSON envelope: {}",
            args.join(" "),
            raw.chars().take(200).collect::<String>()
        )
    })?;

    match (envelope.result, envelope.error) {
        (Some(result), _) => Ok(result),
        (None, Some(error)) => bail!("herdr {}: {}", args.join(" "), error.message),
        (None, None) => bail!(
            "herdr {} returned neither a result nor an error",
            args.join(" ")
        ),
    }
}

/// What `herdr pane get` answers: where the pane sits, which
/// [`Herdr::focus_pane`] needs to switch the person's view there.
#[derive(Debug, Deserialize)]
struct PaneGetResult {
    pane: PaneAddress,
}

#[derive(Debug, Deserialize)]
struct PaneAddress {
    workspace_id: String,
    tab_id: String,
}

#[derive(Debug, Deserialize)]
struct AgentList {
    agents: Vec<RawAgent>,
}

#[derive(Debug, Deserialize)]
struct RawAgent {
    /// The name the session was started under. Null for any session not
    /// started via `herdr agent start <NAME>` — that is, every session spoolway
    /// did not create, which is exactly what makes it a safe ownership test.
    #[serde(default)]
    name: Option<String>,
    /// Agent kind. Absent on a pane that has no agent in it.
    agent: Option<String>,
    #[serde(default = "unknown_status")]
    agent_status: LaneStatus,
    pane_id: String,
    #[serde(default)]
    tab_id: String,
    #[serde(default)]
    workspace_id: String,
    #[serde(default)]
    cwd: PathBuf,
    /// Absent on every row but one herdr is still settling a launch for —
    /// `#[serde(default)]` reads that absence as `None` rather than `Some(false)`,
    /// which a launch path telling "not pending" apart from "never said"
    /// needs kept distinct.
    #[serde(default)]
    launch_pending: Option<bool>,
    /// Absent on a row herdr has not finished readying for interactive input
    /// — observed `true` on a spoolway-started lane and missing outright on
    /// an ad-hoc pane in the same listing, so, like `launch_pending`, this
    /// stays an `Option` rather than defaulting a guess in for the rows that
    /// never say.
    #[serde(default)]
    interactive_ready: Option<bool>,
}

fn unknown_status() -> LaneStatus {
    LaneStatus::Unknown
}

#[derive(Debug, Deserialize)]
struct RawWorkspace {
    workspace_id: String,
}

#[derive(Debug, Deserialize)]
struct RawPane {
    pane_id: String,
    #[serde(default)]
    tab_id: Option<String>,
}

/// `workspace create` returns this shape. `worktree open` returns the same
/// `workspace` and `root_pane` plus a `worktree` object this struct does not
/// name — nothing here needs it, and an undeclared field is dropped rather
/// than rejected.
#[derive(Debug, Deserialize)]
struct WorkspaceCreated {
    workspace: RawWorkspace,
    root_pane: RawPane,
}

/// What `tab create` answers: the tab, and the bare pane it opened with.
/// Only the pane is read, since its row carries the tab's id too.
#[derive(Debug, Deserialize)]
struct TabCreated {
    root_pane: RawPane,
}

#[derive(Debug, Deserialize)]
struct WorkspaceList {
    workspaces: Vec<RawWorkspaceEntry>,
}

#[derive(Debug, Deserialize)]
struct RawWorkspaceEntry {
    workspace_id: String,
    #[serde(default)]
    label: String,
    /// Absent for a workspace that is not a checkout of anything.
    ///
    /// This absence is load-bearing: it is what tells the retired shared
    /// workspace apart from the workspace herdr already labels after the
    /// repository directory, which for this project is the same word. See
    /// [`is_retired_shared_workspace`].
    #[serde(default)]
    worktree: Option<RawWorkspaceWorktree>,
}

#[derive(Debug, Deserialize)]
struct RawWorkspaceWorktree {
    checkout_path: PathBuf,
}

/// What `pane split` answers with: the pane it made.
#[derive(Debug, Deserialize)]
struct PaneSplit {
    pane: RawPane,
}

impl Mux for Herdr {
    fn name(&self) -> &'static str {
        "herdr"
    }

    fn is_available(&self) -> bool {
        run(&self.cwd, "herdr", &["agent", "list"]).is_ok()
    }

    fn unavailable(&self) -> String {
        "no herdr server is reachable — every lane runs in a pane, so start herdr first \
         (`herdr`) and run this from inside it."
            .to_string()
    }

    fn resident_while_waiting(&self) -> bool {
        true
    }

    fn in_own_pane(&self) -> bool {
        self.own_pane()
    }

    fn own_pane_id(&self) -> Option<String> {
        self.call::<PaneCurrentResult>(&["pane", "current"])
            .ok()
            .map(|r| r.pane.pane_id)
    }

    fn can_open_command(&self) -> bool {
        true
    }

    fn open_command(&self, cwd: &Path, label: &str, command: &str) -> Result<()> {
        // A pane exactly the way `create_pane` gives a lane one — under the
        // checkout's own workspace if it already has one open, or a fresh
        // workspace of its own otherwise — and then the command is typed
        // into it and submitted, the same way `start_lane` types a lane's
        // own environment into a fresh pane before the agent starts.
        let workspace = self.create_pane(cwd, label)?;
        self.pane_run(&workspace.pane_id, command)
    }

    fn can_focus_pane(&self) -> bool {
        true
    }

    /// Four calls, in this order: `pane get` to learn the pane's workspace
    /// and tab, `workspace focus`, `tab focus`, then `pane zoom --on`.
    /// `pane zoom` only maximizes the pane inside its own tab, so without the
    /// two focus calls the person's view stays where it was. The lookup comes
    /// first because it is the call that fails for a pane that has gone:
    /// nothing has switched by then, so a refusal never leaves the person in
    /// another workspace with the popup on the board they left.
    ///
    /// Each call goes through [`Herdr::focus_call`] rather than
    /// [`Herdr::call`] or [`Herdr::call_ignoring_result`], because a person
    /// reads each refusal, in the board's `focus` popup: `repo::run`'s message
    /// carries herdr's whole JSON envelope, and [`herdr_refusal`] carries only
    /// the sentence inside it.
    fn focus_pane(&self, pane_id: &str) -> Result<()> {
        let lookup = pane_get_argv(pane_id);
        let got = self.focus_call(&lookup)?;
        let lookup: Vec<&str> = lookup.iter().map(String::as_str).collect();
        let PaneGetResult { pane } = parse_envelope(&lookup, &got)?;
        self.focus_call(&workspace_focus_argv(&pane.workspace_id))?;
        self.focus_call(&tab_focus_argv(&pane.tab_id))?;
        self.focus_call(&pane_zoom_argv(pane_id))?;
        Ok(())
    }

    fn tabs_for_sweep(&self) -> Result<Vec<SweepTab>> {
        let workspaces: WorkspaceList = self.call(&["workspace", "list"])?;
        let panes: PaneList = self.call(&["pane", "list"])?;
        let agents: AgentList = self.call(&["agent", "list"])?;
        let agent_panes: HashSet<&str> = agents
            .agents
            .iter()
            .filter(|raw| raw.agent.is_some())
            .map(|raw| raw.pane_id.as_str())
            .collect();

        let mut out = Vec::new();
        for workspace in &workspaces.workspaces {
            // Bound to nothing this run ever opened, which is never the
            // sweep's to touch — condition one, "sits in a spoolway-owned
            // workspace".
            let Some(worktree) = &workspace.worktree else {
                continue;
            };
            let tabs: TabList =
                self.call(&["tab", "list", "--workspace", &workspace.workspace_id])?;
            for tab in tabs.tabs {
                let pane_ids = pane_ids_in_tab(&panes, &tab.tab_id);
                let holds_agent = pane_ids.iter().any(|p| agent_panes.contains(p.as_str()));
                out.push(SweepTab {
                    workspace_id: workspace.workspace_id.clone(),
                    tab_id: tab.tab_id,
                    checkout_path: worktree.checkout_path.clone(),
                    holds_agent,
                    pane_ids,
                    label: tab.label,
                });
            }
        }
        Ok(out)
    }

    fn leave_shared_workspace(&self, workspace_id: &str, pane_id: Option<&str>) -> Result<bool> {
        let list: WorkspaceList = self.call(&["workspace", "list"])?;
        let shared = list
            .workspaces
            .iter()
            .any(|w| w.workspace_id == workspace_id && is_retired_shared_workspace(w));
        if !shared {
            return Ok(false);
        }
        if let Some(pane_id) = pane_id {
            // Best effort: the pane may already be gone, and the task is
            // moved out of the shared workspace either way.
            let _ = self.close_pane(pane_id);
        }
        Ok(true)
    }

    fn remove_checkout(&self, path: &Path) -> Result<()> {
        remove_worktree(&self.cwd, &self.worktree_root, path)
    }

    // `lane_process_alive` is deliberately left at the trait's own default,
    // `None`, rather than overridden here — see the task's own report for
    // why: `pane process-info` names only the pane's foreground process
    // group, and an agent's own tool calls are never run as that group's
    // foreground job (they are spawned on pipes, not handed the tty), so
    // `foreground_processes` reads identically — the agent alone — whether
    // or not a child is running. There is no field on this payload a
    // comparison could key on that would ever answer `Some(true)`.

    fn list_lanes(&self) -> Result<Vec<Lane>> {
        let list: AgentList = self.call(&["agent", "list"])?;
        self.lanes_of(list)
    }

    fn list_lanes_within(&self, limit: Duration) -> Result<Vec<Lane>> {
        self.list_lanes_via("herdr", limit)
    }

    /// Asked of herdr's own listings rather than tried-and-caught: a call
    /// against an id herdr has never heard of answers with an ordinary
    /// envelope error, indistinguishable from any other failure, and this
    /// wants a plain "no" rather than something [`Herdr::call`] would bail
    /// out of `ensure_workspace` with.
    fn workspace_alive(&self, workspace_id: &str, tab_id: Option<&str>) -> Result<bool> {
        let workspaces: WorkspaceList = self.call(&["workspace", "list"])?;
        if !workspaces
            .workspaces
            .iter()
            .any(|w| w.workspace_id == workspace_id)
        {
            return Ok(false);
        }
        let Some(tab_id) = tab_id else {
            return Ok(true);
        };
        let tabs: TabList = self.call(&["tab", "list", "--workspace", workspace_id])?;
        Ok(tabs.tabs.iter().any(|t| t.tab_id == tab_id))
    }

    fn create_workspace(
        &self,
        _cwd: &Path,
        branch: &str,
        base: &str,
        label: &str,
    ) -> Result<Workspace> {
        // Cut with git, never with `herdr worktree create --cwd <repo>`: that
        // call also registered the repository itself as a workspace of its
        // own, a stray row this used to leave behind on every single task.
        //
        // The workspace is opened with `worktree open`, not `workspace
        // create`: herdr resolves the repository a checkout nests under from
        // `--cwd`, so `--cwd` is the dispatch checkout (`Herdr::anchor`) and
        // `--path` is the checkout just cut. That is what makes the row land
        // under the project's own row instead of sitting flat in the
        // sidebar, and what makes `worktree remove` later find something to
        // remove.
        let checkout = self.cut_task_worktree(branch, base)?;
        self.open_worktree_workspace(&checkout, label)
    }

    fn cut_checkout(&self, _cwd: &Path, branch: &str, base: &str) -> Result<Option<PathBuf>> {
        self.cut_task_worktree(branch, base).map(Some)
    }

    fn cut_path(&self, branch: &str) -> Option<PathBuf> {
        Some(self.checkout_path(branch))
    }

    fn remove_workspace(&self, workspace_id: &str) -> Result<()> {
        self.call_ignoring_result(&["worktree", "remove", "--workspace", workspace_id, "--force"])
    }

    fn close_workspace(&self, workspace_id: &str) -> Result<()> {
        self.call_ignoring_result(&["workspace", "close", workspace_id])
    }

    fn close_tab(&self, tab_id: &str) -> Result<()> {
        self.call_ignoring_result(&["tab", "close", tab_id])
    }

    fn create_tab(&self, workspace_id: &str, cwd: &Path, label: &str) -> Result<Option<Workspace>> {
        let argv = tab_create_argv(workspace_id, &cwd.display().to_string(), label);
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let created: TabCreated = self.call(&args)?;
        Ok(Some(Workspace {
            workspace_id: workspace_id.to_string(),
            pane_id: created.root_pane.pane_id,
            tab_id: created.root_pane.tab_id,
            checkout_path: cwd.to_path_buf(),
        }))
    }

    fn pane_tab(&self, pane_id: &str) -> Result<Option<PaneTab>> {
        let list: PaneList = self.call(&["pane", "list"])?;
        Ok(pane_tab_in(&list, pane_id))
    }

    fn create_pane(&self, cwd: &Path, label: &str) -> Result<Workspace> {
        let path = cwd.display().to_string();

        // The workspace that already holds this checkout, so a closeout
        // appears under the plan it belongs to rather than as a stray workspace
        // beside it. Found by checkout path, never by focus: `--current` would
        // resolve to whatever pane the dispatcher sits in, or to someone else's
        // when the dispatcher is not in one at all.
        //
        // A pane is split into the tab that workspace already has, never
        // `tab create`'d a second one: that used to be exactly how the anchor
        // tab this task exists to stop leaving behind got there — the lane
        // landed in the new tab and the workspace's original tab was left
        // standing at an idle shell.
        if let Some(workspace) = self.workspace_holding(cwd)? {
            let tab_id = self.existing_tab(&workspace)?.with_context(|| {
                format!("workspace `{workspace}` has no tab to split a pane in")
            })?;
            let pane_id = self.split_pane(&tab_id, cwd)?;
            return Ok(Workspace {
                workspace_id: workspace,
                pane_id,
                tab_id: Some(tab_id),
                checkout_path: cwd.to_path_buf(),
            });
        }

        // Nobody has this checkout open: it needs a home of its own, and how
        // that home is opened decides two things well past this call.
        //
        // `worktree open` first, exactly as [`Mux::create_workspace`] opens a
        // checkout spoolway cut itself. herdr binds a worktree to a workspace
        // only when the workspace was opened *onto* it that way; a workspace
        // created on the checkout instead comes back with no binding at all,
        // however plainly the path sits inside the repository. An unbound row
        // is the one that files itself flat in the sidebar rather than under
        // its project, and the one `worktree remove --workspace` later refuses
        // with `not_linked_worktree` — so both halves of the bug a person sees
        // at the end of a run start here.
        //
        // `workspace create` is kept as the fallback for the case the first
        // call is right to refuse: a directory that is no checkout of this
        // repository at all.
        if let Ok(workspace) = self.open_worktree_workspace(cwd, label) {
            return Ok(workspace);
        }

        let created: WorkspaceCreated = self.call(&[
            "workspace",
            "create",
            "--cwd",
            &path,
            "--label",
            label,
            "--no-focus",
        ])?;
        Ok(Workspace {
            workspace_id: created.workspace.workspace_id,
            pane_id: created.root_pane.pane_id,
            tab_id: created.root_pane.tab_id,
            checkout_path: cwd.to_path_buf(),
        })
    }

    // No `reopen_owned_pane` of its own any more. It existed to reopen a
    // resumed task's checkout with `worktree open` while the plain
    // `create_pane` still used `workspace create`, and the two now do the same
    // thing — `create_pane` reaches for `worktree open` first whatever brought
    // it there. Herdr has no mark of its own to re-apply, and asks the
    // multiplexer for the binding instead.

    fn split_pane(&self, tab_id: &str, cwd: &Path) -> Result<String> {
        let (target, before) = self.pane_to_split(tab_id)?;
        self.split_at(tab_id, cwd, target, before, false)
    }

    fn split_beside(&self, tab_id: &str, pane_id: &str, cwd: &Path) -> Result<String> {
        let (target, before) = self.pane_to_split_beside(tab_id, pane_id)?;
        self.split_at(tab_id, cwd, target, before, false)
    }

    fn split_beside_focused(&self, tab_id: &str, pane_id: &str, cwd: &Path) -> Result<String> {
        let (target, before) = self.pane_to_split_beside(tab_id, pane_id)?;
        self.split_at(tab_id, cwd, target, before, true)
    }

    fn run_in_pane(
        &self,
        tab_id: &str,
        beside: Option<&str>,
        cwd: &Path,
        key: &str,
        label: &str,
        script: &str,
        env: &BTreeMap<String, String>,
    ) -> Result<Option<String>> {
        // Split exactly the way a lane's pane is, then hand it the short line
        // that runs the step's wrapper file, as one shell command — the same `pane run` route
        // [`Herdr::open_command`] takes for the board's own `o`, just against
        // an existing tab instead of a fresh pane of its own.
        //
        // Beside the run's own earlier pane when it left one, and in the
        // tab's smallest pane when that pane is gone: a person may have closed
        // it, and a command that cannot start because its old pane is missing
        // would only be retried into the same refusal.
        let pane = match beside {
            Some(old) => self
                .split_beside(tab_id, old, cwd)
                .or_else(|_| self.split_pane(tab_id, cwd))?,
            None => self.split_pane(tab_id, cwd)?,
        };
        self.label_pane(&pane, label)?;
        // A refusal leaves the split pane standing and unrecorded, and the
        // caller closes only a pane it was told about: closed here, or each
        // retry of a line that is too long for this task would add another
        // empty pane to its tab.
        let typed = self.type_script(&pane, key, script, env);
        if let Err(err) = typed {
            let _ = self.close_pane(&pane);
            return Err(err);
        }
        Ok(Some(pane))
    }

    fn pane_is_idle(&self, pane_id: &str) -> bool {
        self.call::<ProcessInfo>(&["pane", "process-info", "--pane", pane_id])
            .is_ok_and(|info| info.foreground.is_shell)
    }

    fn change_dir(&self, pane_id: &str, cwd: &Path) -> Result<()> {
        self.pane_run(
            pane_id,
            &format!("cd {}", crate::platform::quote(&cwd.display().to_string())),
        )
    }

    fn run_in_open_pane(
        &self,
        pane_id: &str,
        cwd: &Path,
        key: &str,
        label: &str,
        script: &str,
        env: &BTreeMap<String, String>,
    ) -> Result<Option<String>> {
        // Not closed on a refusal, unlike a pane `run_in_pane` split itself:
        // this one was open before the step came, and closing the task's
        // only pane would take its tab and workspace with it.
        self.change_dir(pane_id, cwd)?;
        self.label_pane(pane_id, label)?;
        self.type_script(pane_id, key, script, env)?;
        Ok(Some(pane_id.to_string()))
    }

    fn close_pane(&self, pane_id: &str) -> Result<()> {
        self.call_ignoring_result(&["pane", "close", pane_id])
    }

    fn start_lane(&self, spec: &LaneSpec<'_>, tick: &mut dyn FnMut()) -> Result<()> {
        // Everything below is typed at a shell prompt, and lands in an agent's
        // chat input instead if anything is running in the pane. Nothing checks
        // for that here: the dispatcher hands in a pane it has just split or
        // opened, or a first pane an earlier pass opened, after asking
        // `pane_is_idle`.
        //
        // A PATH prefix goes on first, because everything after it — including
        // the agent `agent start` is about to launch — is resolved through this
        // PATH. A real run puts the dispatcher's own folder here; the tests
        // use it to put a stand-in agent in front of the real one.
        if let Some(prefix) = spec.path_prefix {
            let export = crate::platform::path_export(prefix);
            self.pane_run(spec.pane_id, &export)?;
        }

        // The lane's environment reaches the pane's shell first, so the agent
        // inherits it at startup — which is how `spoolway report` inside the
        // lane knows which task it is working on without being told in the
        // prompt. Written to a file beside this lane's own composed system
        // prompt and sourced, rather than typed in as one `export` line — see
        // [`hand_environment`]'s own doc for why: a herdr pane cuts that line
        // mid-value past some length, and the pane's shell then waits
        // forever on the unterminated quote it left behind, with no agent
        // ever started to notice.
        if !spec.env.is_empty() {
            let source =
                self.hand_environment(crate::dispatch::SYSTEM_PROMPTS_DIR, spec.name, spec.env)?;
            self.pane_run(spec.pane_id, &source)?;
        }

        // The environment just typed above is still being sourced for a
        // moment after `pane run` returns — nothing waits for the pane's
        // shell to actually read it before this point. `agent start` below
        // asks herdr for "an existing pane at an interactive shell prompt",
        // and a pane still busy with that sourcing answers `agent_pane_busy`
        // even though nothing is actually wrong. This closes that race,
        // rather than leaving it to `PaneBusy` below on every occurrence.
        self.wait_for_pane_shell(spec.pane_id, tick);

        // The lane's name in herdr, `<step>-<tag>`, reserved and recorded
        // *before* `agent start` is ever called below (see
        // `crate::lane_alias`). The record has to land first: a crash right
        // after this point still leaves a durable pane→lane mapping for the
        // next restart's `list_lanes` to recover, and a crash before it
        // leaves nothing for that restart to misread as a lane that never
        // actually launched.
        let handle = self.reserve_alias(spec.name, spec.pane_id)?;
        let mut args: Vec<&str> = vec![
            "agent",
            "start",
            &handle,
            "--kind",
            spec.kind,
            "--pane",
            spec.pane_id,
            // herdr's default 30s readiness wait reads a slow cold start as a
            // dead agent: a node CLI in a fresh pane on a loaded machine (WSL,
            // first run after checkout churn) can take longer than that to
            // reach its prompt, and the timeout kills a lane that was seconds
            // from ready — then every retry pays the same toll. Waiting longer
            // costs nothing when the agent really is dead: the failure just
            // arrives late once.
            "--timeout",
            "120000",
            "--",
        ];
        args.extend(spec.args.iter().map(String::as_str));
        let started = self.start_agent(&args, spec.pane_id, tick);
        // Herdr lists the name from here on if the agent started, and the name
        // is free again if it did not; either way `agent list` is the truth.
        self.alias_reservation.lock().unwrap().remove(&handle);
        started?;

        // The label is cosmetic — `list_lanes` finds a lane by the session name
        // `agent start` was given above, never by what the pane is called. An
        // empty one is a pane in a tab named after its step, which has
        // nothing to add.
        self.label_pane(spec.pane_id, spec.label)
    }

    fn prompt(&self, lane: &str, text: &str) -> Result<()> {
        self.prompt_noting_stall(lane, text).map(|_| ())
    }

    fn prompt_noting_stall(&self, lane: &str, text: &str) -> Result<bool> {
        let name = &self.wire_name(lane)?;
        // Bounded, and only long enough to see the turn *start*. Not a wait for
        // the lane to finish — that would serialise every lane behind whichever
        // was prompted first, which is why this used to pass no `--wait` at all.
        //
        // It has to see the start, though, because a prompt that is typed and
        // never submitted is indistinguishable afterwards from a lane that
        // answered and is waiting for a person: both are settled with an
        // unchanged stage. Observed against Claude Code — the text landed in the
        // input box, no turn began, and the task sat on `review` until somebody
        // looked at the pane.
        //
        // herdr already tells us which of the two happened: a stalled
        // submission exits non-zero with `agent_prompt_stalled` in its error
        // envelope, and the 5000ms timeout spoolway passes sits exactly on
        // herdr's own stall threshold, so a plain `timeout` means the same
        // thing. Anything else is a real failure and is never papered over
        // with an Enter — a healthy lane that answered normally must never
        // receive a stray keystroke.
        let wait = [
            "agent",
            "prompt",
            name,
            text,
            "--wait",
            "--until",
            "working",
            "--timeout",
            PROMPT_SUBMIT_TIMEOUT_MS,
        ];
        match self.call_watching_for_stall(&wait, &mut || {}) {
            PromptOutcome::Started => return Ok(false),
            PromptOutcome::Failed(err) => return Err(err),
            PromptOutcome::Stalled => {}
        }

        // Stalled: the text is sitting in the input box, unsent. One Enter
        // submits it — and only it gets one, never a lane that is genuinely
        // mid-turn or one that already answered.
        let _ = self.call_ignoring_result(&["agent", "send-keys", name, "Enter"]);

        // Re-verify with herdr's own wait rather than a single immediate status
        // read: the Enter still has to land and the turn still has to start,
        // and a lane status read the instant after pressing it can catch the
        // lane before either has happened.
        match self.call_watching_for_stall(
            &[
                "agent",
                "wait",
                name,
                "--until",
                "working",
                "--timeout",
                PROMPT_SUBMIT_TIMEOUT_MS,
            ],
            &mut || {},
        ) {
            PromptOutcome::Started => Ok(true),
            PromptOutcome::Stalled => {
                // The lane's own name, not the wire spelling: this reaches a
                // person, and a person addresses a lane as `<task> · <step>`.
                Err(crate::problem_log::LaneError::error(
                    lane,
                    format!("herdr agent prompt {lane}: submission stalled even after Enter"),
                ))
            }
            PromptOutcome::Failed(err) => Err(err),
        }
    }

    /// A pane's recent output, as text.
    ///
    /// The one herdr verb that answers with the thing itself instead of a JSON
    /// envelope — `--format text` means the output *is* text, not that a `text`
    /// field carries it. Putting this through `call` therefore failed to parse
    /// every single time, and both callers swallow the error with
    /// `unwrap_or_default`: the dispatcher's own progress hash saw an empty
    /// string every pass, so no lane ever looked like it was making progress,
    /// and an escalation's "last 15 lines" were fifteen lines of nothing.
    fn read(&self, lane: &str, lines: usize) -> Result<String> {
        let name = &self.wire_name(lane)?;
        let lines = lines.to_string();
        run(
            &self.cwd,
            "herdr",
            &["agent", "read", name, "--lines", &lines, "--format", "text"],
        )
    }

    fn interrupt_lane(&self, name: &str) -> Result<()> {
        let wire = self.wire_name(name)?;
        self.call_ignoring_result(&["agent", "send-keys", &wire, "Escape"])
    }

    fn stop_lane(&self, _name: &str, pane_id: &str) -> Result<()> {
        // No agent CLI has a "quit" verb, so asking one to leave used to mean
        // guessing its keystroke — `ctrl+d` ends a `pi` and is ignored outright
        // by Claude Code — and then waiting to find out whether it worked.
        // Closing the pane needs to know neither. The pane is this lane's own,
        // so nothing of the task's is in it.
        self.close_pane(pane_id)
    }

    fn focus_lane(&self, lane: &str) -> Result<()> {
        let name = &self.wire_name(lane)?;
        // By agent name rather than pane id: `agent focus` walks the workspace
        // and tab the pane lives in, which is the difference between the pane
        // being focused somewhere off-screen and it being what you are looking
        // at.
        self.call_ignoring_result(&["agent", "focus", name])
    }

    fn rename_pane(&self, pane_id: &str, label: &str) -> Result<()> {
        self.call_ignoring_result(&["pane", "rename", pane_id, label])
    }
    fn rename_tab(&self, tab_id: &str, label: &str) -> Result<()> {
        self.call_ignoring_result(&["tab", "rename", tab_id, label])
    }
}

/// A lane's name — `<task> · <step>` — is the one thing spoolway matches a
/// session on: what the pane header shows, what `spoolway lane` lists, and
/// the argument `spoolway lane -m` takes. One name, not a display name over a
/// hidden key, so every caller that matches a lane moves with it. Never touch
/// a session whose name does not parse — see [`parse_lane_name`] — since that
/// is an unrelated agent a human happens to have open in the same
/// multiplexer.
///
/// The task half is [`crate::task::Task::display_name`]: a routine's copy is
/// named for its routine, so the pane reads what the board reads. It takes
/// the task rather than its id so no caller can build the name from the
/// numbered id by mistake. Turning a name back into a task is
/// [`parse_lane`], and a lane started before a copy had a routine name
/// still parses, because the id is tried first.
pub fn lane_name(step: &str, task: &crate::task::Task) -> String {
    tab_label(task.display_name(), step)
}

/// What a run's pid and exit files are named by: `<id> · <step>`, always the
/// numbered id, even for a routine's copy whose [`lane_name`] drops the
/// number.
///
/// Two copies of one routine share a lane name but never a key, so a new
/// copy cannot read the pid or exit file an earlier one left behind and
/// mistake it for its own run. These files are internal and never typed by a
/// person.
pub fn run_key(step: &str, task_id: &str) -> String {
    tab_label(task_id, step)
}

/// The [`run_key`] of the lane called `name`, given the live queue `tasks`.
///
/// A lane called for a routine is turned back into the live copy that
/// carries it, because its name drops the numbered id the key is made of. A
/// name that names no live task, or is not a lane at all, is returned as it
/// stands: right for a lane started before copies were named for their
/// routine, and harmless for one that is not ours.
pub fn lane_key(name: &str, tasks: &[crate::task::Task]) -> String {
    let half = lane_task(name);
    let step = name
        .get(half.len()..)
        .and_then(|rest| rest.strip_prefix(LANE_NAME_SEPARATOR));
    match (step, lane_owner(half, tasks)) {
        (Some(step), Some(task)) => run_key(step, task.id()),
        _ => name.to_string(),
    }
}

/// The live task a lane name's task half names: the task with that id, else
/// the task whose `routine:` it is.
///
/// The id is tried first so a lane started before routine copies were named
/// for their routine, which carries the numbered id, is still found. A
/// routine name never equals a live task's id and at most one live task
/// carries it, so the second try has one answer. `tasks` is the live queue.
pub fn lane_owner<'t>(
    task_half: &str,
    tasks: &'t [crate::task::Task],
) -> Option<&'t crate::task::Task> {
    tasks
        .iter()
        .find(|task| task.id() == task_half)
        .or_else(|| tasks.iter().find(|task| task.routine() == Some(task_half)))
}

/// Whether the lane `name` belongs to `task`: its task half is the task's id
/// or the task's `routine:`.
///
/// For callers that already hold the task and ask about each lane in turn,
/// where [`parse_lane`] would search the queue for every lane. A name that is
/// not a lane at all has the whole string as its task half and so matches
/// nothing, since an id holds no separator.
pub fn lane_of_task(name: &str, task: &crate::task::Task) -> bool {
    let half = lane_task(name);
    task.id() == half || task.routine() == Some(half)
}

/// [`parse_lane_name`], and the live task the name belongs to.
///
/// `None` for a name that is not a lane of ours, and for one whose task is not
/// in `tasks`: a lane left behind by a task that has since left the queue.
pub fn parse_lane<'a, 't>(
    name: &'a str,
    steps: &[&str],
    tasks: &'t [crate::task::Task],
) -> Option<(&'a str, &'t crate::task::Task)> {
    let (step, half) = parse_lane_name(name, steps)?;
    lane_owner(half, tasks).map(|task| (step, task))
}

/// What the shared workspace earlier releases opened for every run was called.
///
/// Never created any more: every task has a workspace of its own. Kept only so
/// [`Herdr::leave_shared_workspace`] can recognise a task still recorded in
/// one, left by a release that grouped tasks into a tab per project.
pub const DISPATCH_WORKSPACE_LABEL: &str = "spoolway-dispatcher";

/// `~/.spoolway/` itself: the one directory every project's home sits
/// under. Named once so that
/// [`crate::repo::Repo::discover`]'s ancestor walk can refuse it by identity
/// — it is a `.spoolway` directory, but never a project's.
pub fn state_root() -> PathBuf {
    home().join(".spoolway")
}

/// A checkout's current basename — what names a project's rows in the
/// sidebar and its home under `~/.spoolway/` when nothing else does.
///
/// Not what [`project_home`] resolves under `~/.spoolway/`: that keeps the
/// basename frozen at the moment of stamping (see
/// [`crate::repo::project_identity`]), which is exactly what lets a later
/// rename leave this function's own answer stale without disturbing the
/// project's home. It is a display name, and never a folder name.
pub fn project_label(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "project".to_string())
}

/// Where a project's own runtime state lives.
///
/// Home mode, checked first: a checkout some workspace's `project.toml`
/// lists by path has its state at that workspace's own
/// `dispatchers/<dispatcher>/` — see [`crate::repo::workspace_clone`] — with
/// no `.git` stamp read or written at all.
///
/// Every other checkout resolves the stamp-keyed way this always has:
/// `~/.spoolway/<label>-<id>/`, `<label>` and `<id>` both read out of
/// `root`'s own common git directory via [`crate::repo::project_identity`]
/// — the same directory for every branch, subdirectory and linked worktree
/// of one clone, so all four resolve here identically, and never shared
/// between two clones of the same repository.
///
/// The one directory a project's queue, archive, lane bookkeeping and
/// dispatched worktrees all sit under — see [`crate::repo::Repo::home`] for
/// the rest of it. Plan pages sit there too in repo mode; in home mode they
/// sit in the workspace, see [`crate::repo::Repo::plans_dir`]. Every backend
/// is handed that home rather than asking for it again.
///
/// `<label>` is the checkout's basename at the moment it was first stamped,
/// frozen into the checkout's own `.git` alongside the id — never recomputed
/// from the checkout's current basename, which is what makes a rename or
/// move resolve to the home it already has rather than a fresh one named
/// after wherever it now lives.
///
/// Never falls back to the checkout's basename. A home without the clone's
/// id in its name is a different folder from the one that holds the clone's
/// queue, and a command that quietly worked in it would look in the wrong
/// place and then advise deleting a stamp that was fine. So a checkout with
/// no usable id is refused, naming what is missing and the one command that
/// fixes it: `spoolway init` for a clone nothing has stamped, or for a
/// folder that is no git repository, `git init` first.
///
/// A moved checkout still has a home. The label and the id are both read
/// from the common git directory, which is the same wherever the checkout
/// now sits, and [`crate::repo::bind`] is what rewrites the record of where
/// that is. When only `.git/spoolway-label` is gone, the label is read off
/// the one home whose own `project.toml` records this same id
/// ([`crate::repo::recovered_label`]); `bind` writes it back.
///
/// This function itself never stamps anything. A real failure resolving the
/// stamp — a permissions problem, a corrupt repository, git itself
/// misbehaving — is `Err` too: a writer downstream of this (cutting a
/// worktree, writing a lane's environment file) silently using the wrong
/// directory on a resolution failure is a worse outcome than the command
/// refusing to run at all.
pub fn project_home(root: &Path) -> Result<PathBuf> {
    // Home mode, checked first and ahead of the stamp entirely: a checkout
    // a workspace's `project.toml` lists by path has its home right there —
    // `dispatchers/<name>/` — with no `.git` stamp to read at all. See
    // `crate::repo::bind`, which reaches the same answer through this same
    // call for the whole of `Repo::discover`.
    if let Some(clone) = crate::repo::workspace_clone(root) {
        return Ok(clone.home_dir());
    }
    use crate::repo::Identity;
    match crate::repo::project_identity(root)? {
        Identity::Stamped { label, id } => Ok(home_of(&label, &id)),
        Identity::Unlabelled { id } => match crate::repo::recovered_label(&id) {
            Some(label) => Ok(home_of(&label, &id)),
            None => {
                let stamp = crate::repo::id_file_path(root)?
                    .context("a stamped clone has a git directory")?;
                bail!(
                    "{} has an id ({id}) but no usable spoolway-label beside it, and no home \
                     under {} records that id to read the label from\n  delete {} and run \
                     `spoolway init` again to mint a fresh id and a fresh home",
                    stamp.display(),
                    state_root().display(),
                    stamp.display(),
                )
            }
        },
        Identity::Unstamped => bail!(
            "{} has no spoolway id, so there is no home to find\n  run `spoolway init` there \
             to give it one",
            root.display(),
        ),
        Identity::NoRepository => Err(crate::repo::no_checkout_error(root)),
    }
}

/// [`project_home`] for a caller that has something sensible to do when the
/// checkout carries no id at all: `Ok(None)` when it has no git repository or
/// nothing has stamped it, so the caller can skip whatever would have lived in
/// the home. Every other refusal stays an `Err`, including a clone that has an
/// id but lost its label and has no home to read the label from. The
/// overrides and private layers are the callers — a clone nothing has stamped
/// has not overridden anything yet.
pub(crate) fn identified_home(root: &Path) -> Result<Option<PathBuf>> {
    if crate::repo::workspace_clone(root).is_none()
        && matches!(
            crate::repo::project_identity(root)?,
            crate::repo::Identity::NoRepository | crate::repo::Identity::Unstamped
        )
    {
        return Ok(None);
    }
    project_home(root).map(Some)
}

/// The repo-mode home a stamped checkout's `label` and `id` name under
/// `~/.spoolway/`. The one place that rule is spelled, shared by
/// [`project_home`] and anything that must find the same folder without
/// resolving a checkout.
pub(crate) fn home_of(label: &str, id: &str) -> PathBuf {
    state_root().join(format!("{label}-{id}"))
}

/// [`project_home`], tolerant of a real resolution failure — the one caller
/// allowed to be: [`crate::repo::Repo::discover_lenient`], which exists so
/// a command reaching for a `Repo` leniently (`doctor`, `config edit`,
/// `config override`, `agent verify`, the update-check notice) can still
/// get one back rather than dying before it has the chance to say why.
///
/// Falls back to a path keyed on the checkout's basename, paired with the
/// error that caused it — never silently, the way an ordinary caller reading
/// `project_home`'s own ok-or-bail would be. That path is not a home and
/// never becomes one: it names no real project, and carries no id. Every
/// caller past `discover_lenient` is expected to check the error and refuse
/// (`config override`) or skip whatever would touch it (`doctor`'s
/// home-backed checks), using the fallback only so `Repo.home` has some
/// `PathBuf` to hold.
pub(crate) fn project_home_lenient(root: &Path) -> (PathBuf, Option<anyhow::Error>) {
    match project_home(root) {
        Ok(home) => (home, None),
        Err(err) => (state_root().join(project_label(root)), Some(err)),
    }
}

/// Where dispatched checkouts are cut, for both backends and every layout:
/// `worktrees/` under [`crate::repo::Repo::home`].
///
/// Outside the project checkout, always: a worktree under `.spoolway/` would
/// sit beside the prompts every lane already reads, and a lane building
/// there could rewrite any other task's checkout by name.
///
/// Outside `~/.herdr/` too, which it did not used to be. That directory is
/// herdr's, and the checkouts spoolway cuts are ones herdr never hears about
/// until it is pointed at one — filing them there invited the multiplexer to
/// make sense of directories it did not make. One root, no setting to move
/// it — `dispatch.worktree_root` is retired (see [`DispatchConfig`]) — one
/// answer to where a dispatched checkout lives: nested under
/// [`project_home`], beside the same project's queue and archive, so a
/// worktree cut here never registers as a workspace of its own the way one
/// cut at a repository's root did.
///
/// The directory *under* the root is the branch slug — see [`branch_slug`] —
/// for every backend now: one flat entry per task that `git worktree list`
/// and a person both read by the branch, and the same name whichever
/// multiplexer cut it. A tracker slug on the branch rides into that directory
/// name for free.
pub(crate) const WORKTREES_DIR: &str = "worktrees";

/// Where `~` and the default worktree root resolve to.
///
/// [`crate::platform::home_dir`] rather than `$HOME`, which is the whole point
/// of that helper: `HOME` is a POSIX convention, and reading only it is the bug
/// that stopped a lane running natively on Windows at all.
pub fn home() -> PathBuf {
    crate::platform::home_dir().unwrap_or_else(std::env::temp_dir)
}

/// The argv of the `herdr worktree open` call that binds a task's checkout to
/// its project. `root` is the dispatch checkout — [`Herdr::anchor`], never
/// the task's own checkout — because herdr resolves the repository a row
/// nests under from `--cwd`, and `path` is the task's checkout that call
/// binds under it.
///
/// Pulled out on its own so the shape of the call is checkable without a real
/// herdr to send it to.
fn worktree_open_argv(root: &str, path: &str, label: &str) -> Vec<String> {
    vec![
        "worktree".to_string(),
        "open".to_string(),
        "--cwd".to_string(),
        root.to_string(),
        "--path".to_string(),
        path.to_string(),
        "--label".to_string(),
        label.to_string(),
        "--no-focus".to_string(),
    ]
}

/// The argv of the `herdr tab create` call that opens a step's tab.
///
/// Without `--focus`: herdr leaves focus where it was unless asked, and a lane
/// that starts while a person is reading another tab must not move them. The
/// label is passed here rather than renamed afterwards so the tab never shows
/// herdr's numeric one.
///
/// Pulled out on its own, like [`worktree_open_argv`], so the shape of the call
/// is checkable without a real herdr to send it to.
fn tab_create_argv(workspace_id: &str, cwd: &str, label: &str) -> Vec<String> {
    vec![
        "tab".to_string(),
        "create".to_string(),
        "--workspace".to_string(),
        workspace_id.to_string(),
        "--cwd".to_string(),
        cwd.to_string(),
        "--label".to_string(),
        label.to_string(),
    ]
}

/// The call that looks a pane up by id, answering its workspace and tab.
/// It is [`Herdr::focus_pane`]'s first call, and the one that refuses a pane
/// that no longer exists.
///
/// Pulled out on its own, like [`tab_create_argv`], so the shape of the call
/// is checkable without a real herdr to send it to.
fn pane_get_argv(pane_id: &str) -> Vec<String> {
    vec!["pane".to_string(), "get".to_string(), pane_id.to_string()]
}

/// The call that switches the person's view to a workspace.
fn workspace_focus_argv(workspace_id: &str) -> Vec<String> {
    vec![
        "workspace".to_string(),
        "focus".to_string(),
        workspace_id.to_string(),
    ]
}

/// The call that switches the person's view to a tab, within the workspace
/// already switched to.
fn tab_focus_argv(tab_id: &str) -> Vec<String> {
    vec!["tab".to_string(), "focus".to_string(), tab_id.to_string()]
}

/// The call that maximizes a pane by id, last in [`Herdr::focus_pane`]'s
/// sequence. herdr's `pane focus` only moves to a neighbour by direction, so
/// it cannot do this. `pane zoom --on` takes any pane id and maximizes it
/// inside its own tab, but it does not switch to that pane's workspace or
/// tab: the calls before it do.
fn pane_zoom_argv(pane_id: &str) -> Vec<String> {
    vec![
        "pane".to_string(),
        "zoom".to_string(),
        pane_id.to_string(),
        "--on".to_string(),
    ]
}

/// A failed herdr call `args`, worded for a person: `herdr <args>:` and the
/// message out of the JSON error envelope herdr writes to `stderr`. Without
/// an envelope to read — a crash, or a herdr too old to answer in JSON — it
/// falls back to `repo::run`'s own wording with `stderr` whole, so nothing
/// herdr said is lost. The one wording for [`Herdr::focus_pane`] and for
/// [`Herdr::call_watching_for_stall`] once it has ruled out a stall.
pub(crate) fn herdr_refusal(
    args: &[&str],
    status: impl std::fmt::Display,
    stderr: &str,
) -> anyhow::Error {
    match serde_json::from_str::<Envelope<serde_json::Value>>(stderr) {
        Ok(Envelope {
            error: Some(error), ..
        }) => anyhow!("herdr {}: {}", args.join(" "), error.message),
        _ => anyhow!(
            "`herdr {}` failed ({}): {}",
            args.join(" "),
            status,
            stderr.trim()
        ),
    }
}

/// A branch name reduced to one directory component: `task/add-endpoint`
/// becomes `task-add-endpoint`. Every backend names a task's worktree
/// directory this way, so herdr and headless agree — and a slug the
/// tracker prefixed onto the branch (`task/proj-12-add-endpoint`) rides into
/// the directory name for free. Without it a `/` in the branch would nest
/// every worktree under a shared `task/` directory that nothing owns or
/// cleans up.
pub(crate) fn branch_slug(branch: &str) -> String {
    branch.replace('/', "-")
}

/// The environment `git worktree add` runs in; see the comment in
/// [`cut_worktree`].
pub(crate) const CUT_ENV: &[(&str, &str)] = &[("LC_ALL", "C")];

/// Cut a worktree with git, at exactly the path asked for.
///
/// Shared by the headless backend, which has never had a multiplexer to ask,
/// and by herdr — it no longer hands its own worktree-cutting machinery a
/// repository either; every checkout is cut here, with git, and the
/// multiplexer is only ever pointed at what already exists.
///
/// A branch left behind by an earlier run is reused rather than fought with:
/// `-b` on a branch that already exists fails outright, and the task it belongs
/// to would never start again. Only a re-cut should get here with a branch
/// already in place: `ensure_workspace` refuses a task's first cut onto a
/// branch that task did not make.
///
/// The task id is safe to join onto the root, and [`crate::config::check_task_id`]
/// is what makes it so — at `queue add` and again whenever a task file is read,
/// which is the half that matters: a file nobody queued is still a file the
/// dispatcher will pick up.
pub fn cut_worktree(repo: &Path, path: &Path, branch: &str, base: &str) -> Result<()> {
    cut_worktree_within(repo, path, branch, base, crate::repo::GIT_HOOK_TIMEOUT)
}

/// [`cut_worktree`] with the git hook limit passed in, so a test can prove
/// the clean-up after a stopped hook without waiting out the real one.
fn cut_worktree_within(
    repo: &Path,
    path: &Path,
    branch: &str,
    base: &str,
    hook_limit: Duration,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let path_arg = path.display().to_string();
    // A checkout [`crate::cut`] has already finished for this branch is the
    // cut. The dispatcher cuts beside its pass and then asks the backend to
    // open a workspace on the result, and running `git worktree add` again
    // here would fail on the folder it just made and run the hook twice.
    if cut_is_finished(repo, path, branch) {
        return Ok(());
    }
    let CutCommand {
        args,
        branch_existed: exists,
        fetch_timed_out,
    } = cut_command(repo, path, branch, base);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // `LC_ALL=C`: git writes the reason of its `initializing` lock into the
    // entry in the language it runs in, and a cut killed part way leaves that
    // word behind for [`crate::repo::Repo::worktree_initializing`] to look for
    // in English. A person on a translated git would otherwise have the
    // half checkout taken for a finished one and run on.
    let cut = if crate::fault::wants(crate::fault::CUT_DURING_ADD) {
        // The checkout has started once anything but the `.git` link is in
        // it. Watched from here because the dispatcher shoots itself while
        // git is still writing, which a plain `run` cannot be interrupted at.
        crate::fault::run_killing_at(
            repo,
            crate::fault::CUT_DURING_ADD,
            repo,
            &args,
            CUT_ENV,
            || {
                std::fs::read_dir(path).is_ok_and(|mut entries| {
                    entries.any(|e| e.is_ok_and(|e| e.file_name() != ".git"))
                })
            },
        )
    } else {
        // `post-checkout` is the hook `git worktree add` runs, and the one a
        // husky install leaves in the person's repo.
        crate::repo::run_git_hooked_within(repo, &args, CUT_ENV, &["post-checkout"], hook_limit)
    };
    if let Err(err) = &cut
        && let Some(stopped) = err.downcast_ref::<crate::repo::GitTimedOut>()
    {
        undo_stopped_cut(repo, path, branch, exists, &stopped.0, "resume the task")?;
    }
    cut.with_context(|| {
        cut_failure(
            &format!("could not cut a worktree for `{branch}` at {path_arg}"),
            base,
            fetch_timed_out,
        )
    })?;
    Ok(())
}

/// Take away what a cut left when it was stopped or failed, with the branch
/// if the cut made it. `stopped` is the message that ends the cut, as a full
/// sentence the removal's own message can follow, and `next` finishes the
/// advice "Run `<command>`, then ..." when the removal fails.
///
/// `post-checkout` runs after git has written the files and dropped its
/// `initializing` lock, so a hook stopped at its limit leaves a checkout
/// that looks finished. The retry would adopt it and run the step in a
/// worktree whose hook never completed. Taken away here, with the branch
/// if this call made it, so the retry cuts afresh and fails visibly again
/// if the hook is still hung.
///
/// The removal can fail: [`remove_worktree`] makes the checkout's own
/// folders writable, but not the one it sits in, which a hook may have made
/// read-only. The checkout then stays, and with the lock gone the retry would adopt
/// it all the same. So an entry git still lists is locked as
/// `initializing` again, which is what `ensure_workspace` reads as
/// unfinished: it tries the removal itself and, if that fails too, stops
/// with the command to run by hand rather than running the step in it.
/// An entry git has already dropped leaves only a folder, and the next cut
/// refuses to land in a folder that is not empty.
pub(crate) fn undo_stopped_cut(
    repo: &Path,
    path: &Path,
    branch: &str,
    branch_existed: bool,
    stopped: &str,
    next: &str,
) -> Result<()> {
    let path_arg = path.display().to_string();
    let root = path.parent().unwrap_or(path);
    match remove_worktree(repo, root, path) {
        Ok(()) => {
            if !branch_existed {
                let _ = run(repo, "git", &["branch", "-D", branch]);
            }
            Ok(())
        }
        Err(removal) => {
            let _ = run(
                repo,
                "git",
                &["worktree", "lock", "--reason", "initializing", &path_arg],
            );
            bail!(
                "{stopped} the worktree it left half set up at {path_arg} could not be \
                 removed ({removal:#}). run `{}`, then {next}.",
                remove_by_hand_command(repo, path)
            );
        }
    }
}

/// The `git worktree add` that cuts `branch` at a path, with what was learnt
/// while working its arguments out.
pub(crate) struct CutCommand {
    /// Everything after `git`.
    pub args: Vec<String>,
    /// Whether `branch` was already there, so the cut checks it out rather
    /// than making it.
    pub branch_existed: bool,
    /// Whether the fetch for the start point had to be stopped, which
    /// [`cut_failure`] names when the cut then fails on a base the fetch never
    /// brought in.
    pub fetch_timed_out: bool,
}

/// The arguments [`cut_worktree`] and [`crate::cut`] both run, so a cut
/// beside the pass and a cut inside it leave the same branch behind.
pub(crate) fn cut_command(repo: &Path, path: &Path, branch: &str, base: &str) -> CutCommand {
    let path_arg = path.display().to_string();
    let exists = run(repo, "git", &["rev-parse", "--verify", "--quiet", branch]).is_ok();
    if exists {
        return CutCommand {
            args: vec!["worktree".into(), "add".into(), path_arg, branch.into()],
            branch_existed: true,
            fetch_timed_out: false,
        };
    }
    let (base_ref, fetch_timed_out) = resolve_cut_base_noting_timeout(repo, base);
    // `--no-track`: git's own `branch.autoSetupMerge` default sets
    // this new branch's upstream to `origin/<base>` when the start
    // point is a remote-tracking ref, which a cut from a local base
    // never did — an ordinary `git push` in the lane then fails,
    // asking for `--set-upstream` on a branch nothing ever asked to
    // track (review finding 3). Both cut paths must leave the same
    // branch behind.
    CutCommand {
        args: [
            "worktree",
            "add",
            "--no-track",
            "-b",
            branch,
            &path_arg,
            &base_ref,
        ]
        .map(String::from)
        .to_vec(),
        branch_existed: false,
        fetch_timed_out,
    }
}

/// Whether `path` is a checkout of `branch` that git lists and that is not
/// held under its `initializing` lock: a cut that ran to the end.
///
/// Both sides are compared resolved, because git lists the real path while
/// the project home may be spelled through a link.
pub(crate) fn cut_is_finished(repo: &Path, path: &Path, branch: &str) -> bool {
    let Ok(listing) = run(repo, "git", &["worktree", "list", "--porcelain"]) else {
        return false;
    };
    let wanted = crate::platform::resolve_through_existing(path);
    let reference = format!("branch refs/heads/{branch}");
    let (mut here, mut on_branch, mut unfinished) = (false, false, false);
    let mut finished = false;
    // Entries are separated by a blank line; the last has none after it.
    for line in listing.lines().chain(std::iter::once("")) {
        if let Some(rest) = line.strip_prefix("worktree ") {
            here = crate::platform::resolve_through_existing(Path::new(rest)) == wanted;
        } else if here && line.trim() == reference {
            on_branch = true;
        } else if here && line.trim() == "locked initializing" {
            unfinished = true;
        } else if line.is_empty() {
            finished |= here && on_branch && !unfinished;
            (here, on_branch, unfinished) = (false, false, false);
        }
    }
    finished
}

/// The command a person can run to take a worktree away by hand when
/// [`remove_worktree`] could not.
///
/// `git worktree remove` is no use here: git drops its entry before it deletes
/// the folder, so a delete that fails leaves a folder git no longer lists, and
/// the command then refuses it. The steps are separate commands, run whatever
/// the one before said, so that each half still works when the other has
/// nothing to do: making the tree writable fails on a folder already gone, and
/// unlocking fails on an entry that is not locked, while the prune that
/// follows is still needed. The unlock is there because the half-set-up
/// worktrees are locked as `initializing`, which `git worktree prune` skips.
/// Both paths are quoted, because either can hold a space, and git is pointed
/// at the repository so the command runs from wherever the person is standing.
pub(crate) fn remove_by_hand_command(repo: &Path, path: &Path) -> String {
    let path = crate::platform::quote(&path.display().to_string());
    let repo = crate::platform::quote(&repo.display().to_string());
    format!(
        "chmod -R u+w {path} 2>/dev/null; rm -rf {path}; \
         git -C {repo} worktree unlock {path} 2>/dev/null; git -C {repo} worktree prune"
    )
}

/// Take a worktree away with git, whatever state it was left in.
///
/// A dispatcher killed in the middle of `git worktree add` or `git worktree
/// remove` leaves a checkout that the plain `remove --force` refuses: the
/// first holds git's `initializing` lock on the entry, which only a doubled
/// `--force` overrides, and the second may have lost its `.git` file, so git no
/// longer recognises the folder as a working tree. The folder is then deleted
/// directly and the entry pruned, which is all `remove` would have done.
///
/// That direct delete happens only under `worktree_root`, the folder spoolway
/// cuts its checkouts in. Git also refuses a path that is the main checkout or
/// not a working tree at all, and a path recorded in a task file can name
/// either; there git's refusal is the answer, and nothing is deleted.
///
/// An error means the folder is still standing, or git still lists it; a
/// folder that was already gone and unlisted is a success.
pub(crate) fn remove_worktree(repo: &Path, worktree_root: &Path, path: &Path) -> Result<()> {
    let path_arg = path.display().to_string();
    let args = ["worktree", "remove", "--force", "--force", &path_arg];
    let removed = if crate::fault::wants(crate::fault::TEARDOWN_DURING_REMOVE) {
        // Fires once any top-level entry has been deleted, so the dispatcher
        // shoots itself with the checkout partly removed; how much is gone
        // depends on the order the filesystem lists entries in.
        let entries = |p: &Path| std::fs::read_dir(p).map_or(0, |d| d.count());
        let before = entries(path);
        crate::fault::run_killing_at(
            repo,
            crate::fault::TEARDOWN_DURING_REMOVE,
            repo,
            &args,
            &[],
            || entries(path) < before,
        )
    } else {
        run(repo, "git", &args)
    };
    let Err(first) = removed else {
        return Ok(());
    };
    if path.exists() {
        if !crate::platform::is_within(path, worktree_root) {
            return Err(first.context(format!(
                "{path_arg} is not under {}, where spoolway cuts its worktrees, so it was not deleted; remove it by hand if it is a leftover",
                worktree_root.display()
            )));
        }
        make_writable(path);
        std::fs::remove_dir_all(path).with_context(|| {
            format!("git could not remove the worktree at {path_arg} ({first:#}), and neither could deleting it")
        })?;
    }
    run(repo, "git", &["worktree", "prune"]).with_context(|| {
        format!("removed the folder {path_arg} but git kept its worktree entry")
    })?;
    Ok(())
}

/// Give the owner write access to every directory under `root`, so that
/// deleting the tree cannot be refused for a read-only folder.
///
/// A step can leave one behind: the Go module cache is read-only by design.
/// Deleting a file needs write access to the folder holding it, so one such
/// folder fails the whole delete, and `git worktree remove` has by then
/// already dropped the worktree's entry.
///
/// Symlinks are never followed, and their targets are never touched. A link
/// inside the worktree may point at a read-only folder somewhere else, and
/// changing that folder's mode is not this function's to do. Failures are
/// ignored here: the delete that follows reports whatever is still in the way.
#[cfg(unix)]
fn make_writable(root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let mode = meta.permissions().mode();
    // Owner read, write and search: write to delete entries, and the other two
    // to list and enter the folder so the walk can reach what is inside.
    if mode & 0o700 != 0o700 {
        let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(mode | 0o700));
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            make_writable(&entry.path());
        }
    }
}

#[cfg(not(unix))]
fn make_writable(_root: &Path) {}

/// The reason a cut failed, with the fetch's part in it when it was stopped.
///
/// The bare base is what failed, and when the fetch was cut short that is
/// because the base never arrived, not because it is wrong. Without this the
/// block reads as a bad `base:` and names neither the fetch nor its bound.
pub(crate) fn cut_failure(cut: &str, base: &str, fetch_timed_out: bool) -> String {
    match fetch_timed_out {
        true => format!(
            "{cut}; `git fetch origin {base}` did not finish within {}s and was \
             stopped, so `{base}` may exist on origin but not here. run \
             `git fetch origin {base}` in the repository yourself, then resume \
             the task",
            CUT_FETCH_TIMEOUT.as_secs()
        ),
        false => cut.to_string(),
    }
}

/// How long a fetch of one ref from `origin` may take before it is stopped.
///
/// The fetches run inside the dispatcher's pass, and nothing else in the pass
/// runs while one waits. A task that follows its own `base` fetches once in
/// [`resolve_task_base`], and once more in [`cut_worktree`] only when that
/// found neither a local branch nor an `origin` ref. A branch cut from a
/// dependency's or a person's own start point fetches in [`resolve_cut_base`]
/// when it is not a local branch, and once more in [`cut_worktree`]. Ten
/// seconds is ample for one ref over a working connection. A fetch that takes
/// longer, whether its transport is stuck on a prompt or only slow, is given
/// up on too: the cut then names the base bare, and if that fails,
/// [`cut_worktree`] says the fetch was stopped and what to do about it.
const CUT_FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// How a git command run by [`git_within`] ended.
pub(crate) enum GitWithin {
    /// It could not be started.
    NotRun,
    /// It was still running at the deadline and has been stopped.
    TimedOut,
    /// It ended on its own, with whether it succeeded, what it printed, how
    /// its exit reads (`exit status: 1`), and what it wrote to stderr when
    /// the caller asked for that.
    Finished {
        success: bool,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        status: String,
    },
}

/// What a bounded git call keeps of its output, and the one thing it does at
/// the deadline.
pub(crate) struct GitCapture<'a> {
    pub stdout: bool,
    pub stderr: bool,
    /// Called with git's pid once the deadline has passed, before anything is
    /// signalled, so the caller can look at what git's group is running.
    pub at_deadline: &'a dyn Fn(u32),
}

/// Run `git <args>` in `repo`, and stop it, with everything it started, once
/// `timeout` has passed. Prompts are off and stderr is dropped. Stdout is
/// kept only when `capture_stdout` is set; otherwise it goes nowhere and
/// [`GitWithin::Finished`] carries none.
///
/// Every command here talks to `origin`, and `GIT_TERMINAL_PROMPT=0` does not
/// reach an ssh passphrase or host-key prompt, or a transport that is only
/// slow. The dispatcher runs these inside its pass, where nothing else runs
/// while they wait, so one stuck transport would hold up every other task.
///
/// The command gets a process group of its own because git runs the transport
/// (`ssh`, or a person's `core.sshCommand`) as a child, and killing git alone
/// would leave the transport running on. The group is asked to stop with
/// `SIGTERM` first, so git can remove its lock files: a fetch runs in the
/// person's own checkout, and a lock left behind there would fail every later
/// fetch of that ref. Git gets a second to go, is killed if it does not, and
/// [`crate::headless::kill_group`] then sweeps what its group still holds.
///
/// The group is no longer the dispatcher's, so a stop aimed at the
/// dispatcher's group does not reach it. A dispatcher killed during the wait
/// leaves the command to run on past the deadline, since nothing is left to
/// enforce it.
pub(crate) fn git_within(
    repo: &Path,
    args: &[&str],
    timeout: Duration,
    capture_stdout: bool,
) -> GitWithin {
    git_bounded(
        repo,
        args,
        &[("GIT_TERMINAL_PROMPT", "0")],
        timeout,
        &GitCapture {
            stdout: capture_stdout,
            stderr: false,
            at_deadline: &|_| {},
        },
    )
}

/// [`git_within`] with the environment and the captured streams chosen by
/// the caller. It is the one place a git call is bounded and its whole group
/// stopped, so the calls that run a person's git hooks and the ones that talk
/// to `origin` cannot drift apart on how a timeout is enforced.
pub(crate) fn git_bounded(
    repo: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: Duration,
    capture: &GitCapture,
) -> GitWithin {
    bounded("git", repo, args, envs, timeout, capture)
}

/// [`git_within`] for the forge client: `program` run in `dir`, stopped with
/// its whole group once `timeout` has passed, its stdout kept. It is the same
/// bound as git's, so a `gh` stuck on the network cannot hold a caller longer
/// than a stuck `git` could.
pub(crate) fn program_within(
    program: &str,
    dir: &Path,
    args: &[&str],
    timeout: Duration,
) -> GitWithin {
    bounded(
        program,
        dir,
        args,
        &[],
        timeout,
        &GitCapture {
            stdout: true,
            stderr: false,
            at_deadline: &|_| {},
        },
    )
}

/// The one bounded runner behind [`git_bounded`] and [`program_within`], so
/// that the stop, and the order it is done in, exist once.
fn bounded(
    program: &str,
    repo: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: Duration,
    capture: &GitCapture,
) -> GitWithin {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let piped = |wanted: bool| {
        if wanted {
            Stdio::piped()
        } else {
            Stdio::null()
        }
    };
    let Ok(mut child) = std::process::Command::new(program)
        .args(args)
        .envs(envs.iter().copied())
        .current_dir(repo)
        .stdin(Stdio::null())
        .stdout(piped(capture.stdout))
        .stderr(piped(capture.stderr))
        .process_group(0)
        .spawn()
    else {
        return GitWithin::NotRun;
    };
    // Read on threads, so a command that prints more than a pipe holds
    // cannot stall on a full pipe while this loop is only polling for its
    // exit. The text comes back over a channel and is waited for only
    // briefly: a hook that backgrounded something keeps the pipe open past
    // git's own exit, and joining would then hold this call for as long as
    // that thing lives.
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        let (sender, text) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut out);
            }
            let _ = sender.send(out);
        });
        text
    };
    let stdout_reader = capture
        .stdout
        .then(|| reader(child.stdout.take().map(|p| Box::new(p) as _)));
    let stderr_reader = capture
        .stderr
        .then(|| reader(child.stderr.take().map(|p| Box::new(p) as _)));
    let deadline = Instant::now() + timeout;
    // The wait starts short and doubles up to [`HERDR_POLL`]. Most of these
    // calls end in a few milliseconds, such as a fetch from a checkout with
    // no `origin`, and a flat [`HERDR_POLL`] would charge each of them a
    // quarter second of the pass for nothing.
    let mut wait = Duration::from_millis(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(HERDR_POLL);
            }
            _ => break None,
        }
    };
    if let Some(status) = status {
        let grace = Duration::from_secs(2);
        let read = |text: Option<std::sync::mpsc::Receiver<Vec<u8>>>| {
            text.and_then(|text| text.recv_timeout(grace).ok())
                .unwrap_or_default()
        };
        return GitWithin::Finished {
            success: status.success(),
            stdout: read(stdout_reader),
            stderr: read(stderr_reader),
            status: status.to_string(),
        };
    }
    (capture.at_deadline)(child.id());
    // The leader is asked first and reaped before the group is swept.
    // `kill_group` treats a zombie as alive on a Mac, and git is still our
    // own unreaped child here, so handing it a group whose leader had
    // already exited would make it wait out its patience for nothing.
    // SAFETY: `kill` with a negative pid signals a process group; the pid is
    // the child's own, which `process_group(0)` made its group's leader.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGTERM) };
    let grace = Instant::now() + Duration::from_secs(1);
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < grace {
        std::thread::sleep(HERDR_POLL);
    }
    let _ = child.kill();
    let _ = child.wait();
    crate::headless::kill_group(child.id());
    // The readers are left to end on their own and their output is thrown
    // away. Waiting for them would wait on every holder of the pipe, and the
    // sweep above does not promise to have closed them all: `kill_group`
    // gives up after a few seconds, and a descendant that started a session
    // of its own is outside the group. Either would hold this pass for as
    // long as it lives, which is the hang this function exists to end.
    drop((stdout_reader, stderr_reader));
    GitWithin::TimedOut
}

/// What fetching each base last came to, until the dispatcher takes it: the
/// base, and the `git.fetch-failed` problem when the fetch failed.
///
/// The fetches run in free functions with no [`crate::repo::Repo`] to log
/// with, and from more than one place. The dispatcher drains this once a pass
/// ([`take_fetches`]) and opens or clears the condition. Only the latest
/// outcome of a base is kept, so it never holds more than one entry per base.
static FETCHES: Mutex<BTreeMap<String, Option<crate::problem_log::Problem>>> =
    Mutex::new(BTreeMap::new());

/// The fetch outcomes recorded since the last call, each as its base and the
/// problem when it failed. A base that fetched is there with no problem, so
/// the caller can close what an earlier failure opened.
pub(crate) fn take_fetches() -> Vec<(String, Option<crate::problem_log::Problem>)> {
    let mut fetches = FETCHES.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *fetches).into_iter().collect()
}

/// Run `git fetch origin <base>` in `repo` under [`git_bounded`]. Returns
/// `true` if it was stopped. Every other failure leaves the caller to fall
/// through to naming `base` bare. What it came to is recorded for
/// [`take_fetches`].
///
/// `origin` answering that it has no such branch is not a failure to record.
/// A base that lives only in this checkout is a supported setup, and every
/// cut of it asks `origin` for a ref `origin` will never have, so the
/// condition would open on the first cut and never close. `LC_ALL=C` keeps
/// git's message in the English the check below looks for.
fn fetch_within(repo: &Path, base: &str, timeout: Duration) -> bool {
    let outcome = git_bounded(
        repo,
        &["fetch", "origin", base],
        &[("GIT_TERMINAL_PROMPT", "0"), ("LC_ALL", "C")],
        timeout,
        &GitCapture {
            stdout: false,
            stderr: true,
            at_deadline: &|_| {},
        },
    );
    let cause = match &outcome {
        GitWithin::NotRun => return false,
        GitWithin::TimedOut => format!(
            "did not finish within {}s and was stopped",
            timeout.as_secs()
        ),
        GitWithin::Finished { success: true, .. } => {
            note_fetch(base, None);
            return false;
        }
        GitWithin::Finished { stderr, status, .. } => {
            let text = String::from_utf8_lossy(stderr);
            if text.contains("couldn't find remote ref") {
                note_fetch(base, None);
                return false;
            }
            match text.trim() {
                "" => format!("failed ({status})"),
                text => format!("failed: {text}"),
            }
        }
    };
    // A checkout with no `origin` fails every fetch, on every cut, and has
    // nothing a person could fix by looking at the log. It would hold the
    // condition open for as long as the project is there.
    if run(repo, "git", &["remote", "get-url", "origin"]).is_ok() {
        let local = format!("refs/heads/{base}");
        let then = match known_origin_ref(repo, base) {
            Some(remote) => format!("cutting from {remote} as last fetched"),
            None if run(repo, "git", &["rev-parse", "--verify", "--quiet", &local]).is_ok() => {
                format!("cutting from `{base}` as it is here")
            }
            None => format!("this checkout has no `{base}` to cut from"),
        };
        note_fetch(
            base,
            Some(
                crate::problem_log::Problem::new(
                    crate::problem_log::Kind::GitFetchFailed,
                    format!("`git fetch origin {base}` {cause}; {then}"),
                )
                .field("base", base),
            ),
        );
    }
    matches!(outcome, GitWithin::TimedOut)
}

/// Keeps the outcome of a fetch of `base` for [`take_fetches`].
fn note_fetch(base: &str, failed: Option<crate::problem_log::Problem>) {
    FETCHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(base.to_string(), failed);
}

/// The commit-ish a fresh branch is cut from: `base` itself when this
/// checkout already has it as a local branch, `origin/<base>` when only
/// `origin` does. Cleanup deletes a finished task's local branch once it is
/// pushed, so a pending pull request's branch — a common `base:` for the
/// next task in a stack — is usually only there.
///
/// Fetched first, since a base only `origin` has ever seen may never have
/// reached this checkout's own remote-tracking refs. This never creates a
/// local branch of its own: `git worktree add -b <branch> <path>
/// <commit-ish>` only ever makes `<branch>`, whatever `<commit-ish>` names,
/// and a fetch only ever updates `refs/remotes/origin/*`.
///
/// This is the rule for a branch spoolway itself made, such as a parent's
/// `task/<id>`, which may never reach `origin`. A task's own `base` takes
/// [`resolve_task_base`] instead.
pub(crate) fn resolve_cut_base(repo: &Path, base: &str) -> String {
    resolve_cut_base_noting_timeout(repo, base).0
}

/// [`resolve_cut_base`], plus whether its fetch had to be stopped at
/// [`CUT_FETCH_TIMEOUT`]. [`cut_worktree`] needs the second half to say so
/// when the cut then fails on a base the fetch never brought in.
pub(crate) fn resolve_cut_base_noting_timeout(repo: &Path, base: &str) -> (String, bool) {
    let local = format!("refs/heads/{base}");
    if run(repo, "git", &["rev-parse", "--verify", "--quiet", &local]).is_ok() {
        return (base.to_string(), false);
    }
    // A start point that already names a remote-tracking ref, such as the
    // `origin/main` [`resolve_task_base`] hands the cut, is settled. Asking
    // `origin` for a branch called `origin/main` would only spend a fetch,
    // and up to [`CUT_FETCH_TIMEOUT`], on a ref that cannot exist there.
    let tracking = format!("refs/remotes/{base}");
    if run(
        repo,
        "git",
        &["rev-parse", "--verify", "--quiet", &tracking],
    )
    .is_ok()
    {
        return (base.to_string(), false);
    }
    let (remote, timed_out) = fetch_origin_base(repo, base);
    (remote.unwrap_or_else(|| base.to_string()), timed_out)
}

/// `origin/<base>` when this checkout has that remote-tracking ref, without
/// asking `origin` anything. The cut's own answer is [`resolve_task_base`];
/// this is what the lane briefing reads afterwards, to anchor its diff on the
/// ref the branch was cut from.
pub(crate) fn known_origin_ref(repo: &Path, base: &str) -> Option<String> {
    let remote = format!("origin/{base}");
    let remote_ref = format!("refs/remotes/{remote}");
    run(
        repo,
        "git",
        &["rev-parse", "--verify", "--quiet", &remote_ref],
    )
    .is_ok()
    .then_some(remote)
}

/// The commit-ish a task's first cut starts from when it follows its `base`:
/// `origin/<base>` whenever `origin` has the base, the local `<base>` branch
/// otherwise.
///
/// A person's local `main` may carry commits they have not pushed. Cut from
/// it, those commits ride into every task's branch and its pull request.
/// Cut from `origin`, a task holds only its own work.
///
/// The fetch is best effort and bounded by [`CUT_FETCH_TIMEOUT`], like the
/// one in [`resolve_cut_base`]. When it fails, an `origin/<base>` ref left by
/// an earlier fetch is still used. With no such ref, or no `origin` at all,
/// the local branch is used, and `doctor`'s startup list says so ahead of
/// time. Never used for a dependency's branch: see [`resolve_cut_base`].
pub(crate) fn resolve_task_base(repo: &Path, base: &str) -> String {
    match fetch_origin_base(repo, base).0 {
        Some(remote) => remote,
        None => base.to_string(),
    }
}

/// Fetch `base` from `origin`, and give `origin/<base>` back when this
/// checkout has that remote-tracking ref afterwards, with whether the fetch
/// had to be stopped.
///
/// Best-effort, and prompts off: a base this checkout has never fetched
/// may be gone by the time this runs, offline, or (private remote) behind
/// a credential nobody here is at a terminal to type. Any of those fails
/// this fetch, and the caller then names `base` bare, which is exactly what
/// the ordinary `git worktree add` error already told a person about it
/// before this function existed at all. The prompt is turned off for the
/// same reason `Repo::remote_branch_answer` turns it off: this must fail
/// outright rather than hang the dispatcher waiting on a password (review
/// finding 5).
///
/// `GIT_TERMINAL_PROMPT=0` does not reach an ssh passphrase or host-key
/// prompt, or an ssh transport that is only slow, so the fetch is also
/// given [`CUT_FETCH_TIMEOUT`]. Ssh options such as `BatchMode` are not
/// added through `GIT_SSH_COMMAND`, because that outranks a person's own
/// `core.sshCommand`.
fn fetch_origin_base(repo: &Path, base: &str) -> (Option<String>, bool) {
    let timed_out = fetch_within(repo, base, CUT_FETCH_TIMEOUT);
    (known_origin_ref(repo, base), timed_out)
}

/// herdr's own bound on an agent name: 1–32 characters, refused outright by
/// `agent start` with `invalid_agent_name` (herdr 0.8.2). It is not spoolway's
/// choice and cannot be argued with. It does not bound a task id: a lane
/// starts as `<step>-<tag>` ([`crate::lane_alias::reserve`]), so only the step
/// id is held to it, by [`crate::config::STEP_ID_MAX`]. The name is recorded
/// durably, so every other wire call and a restart's own [`Mux::list_lanes`]
/// can still resolve the lane's full name back from it.
pub(crate) const AGENT_NAME_MAX: usize = 32;

/// Is `id` usable as a task id? Herdr's own 32-character name limit no longer
/// gates it — see [`AGENT_NAME_MAX`]'s own doc for why a task id no longer has
/// to fit a lane name at all, on any pipeline. What gates it is the file names
/// spoolway builds from it: the character rule that keeps every id a single
/// path component, and the length limit [`crate::config::TASK_ID_MAX`]. Both
/// are stated once, in [`crate::config::check_task_id`], and applied here as
/// well as when a task file is read.
pub fn check_task_id(id: &str) -> Result<()> {
    crate::config::check_task_id(id)
}

/// Split a lane name back into its step and task, if it is one of ours.
///
/// `" · "` is unambiguous as the separator: a task id and a step id are both
/// checked by [`crate::config::check_id`] to hold nothing but lowercase
/// letters, digits and hyphens, so neither can ever contain it.
pub fn parse_lane_name<'a>(name: &'a str, steps: &[&str]) -> Option<(&'a str, &'a str)> {
    let (task, step) = name.split_once(LANE_NAME_SEPARATOR)?;
    if task.is_empty() || !steps.contains(&step) {
        return None;
    }
    Some((step, task))
}

/// The task half of a `<task> · <step>` name — everything before the
/// separator, or the whole string when there is none. It is a task id, or a
/// routine copy's routine name; [`lane_owner`] turns it into the task.
///
/// Unlike [`parse_lane_name`] this needs no list of valid steps: the callers
/// that reach for it — [`crate::retain`]'s sweep and
/// [`crate::tracking::failures`] — only want to know *which task* a
/// scratch directory, headless record or hook run file belongs to, and do
/// not care whether the step half is one a pipeline still defines. A headless
/// record is named by the lane name, so for a routine copy the half is the
/// routine. A scratch entry carries no separator at all and is named for its
/// task outright, so the whole name is the id there. A task id holds no
/// spaces (see [`crate::config::check_id`]), so `" · "` stays unambiguous.
pub fn lane_task(name: &str) -> &str {
    name.split_once(LANE_NAME_SEPARATOR)
        .map_or(name, |(task, _)| task)
}

/// What spoolway writes between a lane's two halves, everywhere except the
/// wire — see [`AGENT_NAME_SEPARATOR`] for what herdr gets instead.
///
/// Named rather than spelled out at each use, so every place that measures or
/// strips it says so rather than repeating a literal nobody could check.
pub(crate) const LANE_NAME_SEPARATOR: &str = " · ";

/// The label a lane's own name is built from: task first, since the name is
/// what addresses the lane across every task, where the task is what tells one
/// apart from another and the step is what changes as it moves.
pub fn tab_label(task: &str, step: &str) -> String {
    format!("{task}{LANE_NAME_SEPARATOR}{step}")
}

/// What herdr writes between a lane's two halves, in place of [`lane_name`]'s
/// own separator.
///
/// herdr takes an agent name of a lowercase letter followed by lowercase
/// letters, digits, `-` or `_`, and refuses anything else outright — `agent
/// start` on a `<task> · <step>` answers `invalid_agent_name`, which is a lane
/// that never starts. So the separator is spelled differently on the wire and
/// nowhere else: spoolway's own name stays `<task> · <step>` in every file
/// path, every message and every command a person types.
///
/// `__` and not `-`, because the translation has to come back: both halves may
/// hold hyphens, and neither can hold an underscore — [`crate::config::check_id`]
/// allows lowercase letters, digits and hyphens and nothing else — so this is
/// the one spelling that maps both ways without knowing the pipeline's steps.
/// Lanes are no longer started under this spelling — see
/// [`crate::lane_alias`] — but a session started before that is still read
/// back, and found again, through it.
const AGENT_NAME_SEPARATOR: &str = "__";

/// A lane's name as herdr will accept it — see [`AGENT_NAME_SEPARATOR`].
fn to_agent_name(lane: &str) -> String {
    lane.replace(LANE_NAME_SEPARATOR, AGENT_NAME_SEPARATOR)
}

/// And back, for a name read out of `agent list`. A name with no separator in
/// it is returned untouched: it is somebody else's session, and
/// [`parse_lane_name`] is what refuses it.
fn from_agent_name(name: &str) -> String {
    name.replace(AGENT_NAME_SEPARATOR, LANE_NAME_SEPARATOR)
}

/// The names in `live` — `(name, pane_id)` pairs from `agent list` — that
/// are `lane`'s own old agent: those whose record, found by `recorded` for
/// the name and pane, names this lane.
///
/// A record is matched on its pane as well as its name, because a step that
/// came back finds its name free once the old pane has closed, and another
/// task with the same tag may have taken it since. That agent's pane is not
/// the one on this lane's record, and stripping its name would send the other
/// task's prompts to this lane.
///
/// A lane started before every lane had a record has a readable
/// `<task>__<step>` name, and that is deliberately not stripped. It can never
/// equal a `<step>-<tag>` name, so it does not stand in the way of the name
/// this lane is about to take. Herdr names are shared by every project, so
/// another project's still-running lane may hold the same readable name, and
/// nothing here could tell it from this lane's own.
fn names_held_by_lane(
    lane: &str,
    live: &[(String, String)],
    recorded: impl Fn(&str, &str) -> Result<Option<String>>,
) -> Result<Vec<String>> {
    let mut own = Vec::new();
    for (name, pane) in live {
        if recorded(name, pane)?.as_deref() == Some(lane) {
            own.push(name.clone());
        }
    }
    Ok(own)
}

/// The wire name `lane` should cross herdr's socket as: `alias` — whatever
/// [`crate::lane_alias::alias_for`] found on record for it — or, for a lane
/// started before every lane had a record, its own readable spelling when that
/// fits [`AGENT_NAME_MAX`]. `None` only when there is no alias and the
/// readable spelling does not fit either.
///
/// Pulled out of [`Herdr::wire_name`] as a pure function of its inputs, so the
/// one decision that matters — record first, readable spelling only without
/// one — is checkable on its own, without a live `Herdr` or a project's own
/// home directory to read an alias record out of.
fn resolve_wire_name(lane: &str, alias: Option<&str>) -> Option<String> {
    if let Some(alias) = alias {
        return Some(alias.to_string());
    }
    let wire = to_agent_name(lane);
    (wire.chars().count() <= AGENT_NAME_MAX).then_some(wire)
}

/// The lane name `wire` should be reported as, in [`Mux::list_lanes`]:
/// `alias_lane` — whatever [`crate::lane_alias::lane_for`] found on record for
/// this exact wire name and pane — when there is one, or the plain reversible
/// decode otherwise.
///
/// The record wins whenever it matches, rather than being tried only when the
/// reversible decode looks wrong: a long lane's wire spelling is opaque by
/// construction and cannot be told apart from a plausible name any other way,
/// so there is nothing about `wire` alone this could safely decide instead.
/// A record that does not match this pane at all — [`crate::lane_alias::lane_for`]
/// already refused it — is exactly the case this falls through to the decode
/// for, which is what makes a short lane's name, and any session that is not
/// one of spoolway's own alias records at all, keep resolving exactly as it
/// always has.
fn resolve_lane_name(wire: &str, alias_lane: Option<&str>) -> String {
    alias_lane
        .map(str::to_string)
        .unwrap_or_else(|| from_agent_name(wire))
}

/// Writes `body` as an executable `herdr` stand-in in `dir`, for a test that
/// lists lanes through [`Herdr::list_lanes_via`] without a real multiplexer.
#[cfg(test)]
pub(crate) fn herdr_stand_in(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("herdr");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::PathExt;

    /// Only the value `headless` picks the headless backend. The harness's
    /// other marker value, and an unset variable, both run herdr. Before the
    /// choice moved to the variable, a config key decided it and `1` was
    /// enough to arm the test gates, so a harness still exporting `1` would
    /// have been read as asking for headless if this compared presence alone.
    #[test]
    fn only_the_value_headless_picks_the_headless_backend() {
        use crate::platform::test_env::with_env;
        let var = crate::headless::TEST_BACKEND_ENV;
        assert!(with_env(var, "headless", headless_requested));
        for other in ["1", "herdr", "", "HEADLESS"] {
            assert!(!with_env(var, other, headless_requested), "{other:?}");
        }
    }

    /// Captured from `herdr pane layout --pane w5S:p19` against herdr as it
    /// ships: the rects live under `layout.panes[].rect`, and a reader that
    /// expects them flat parses nothing at all — which is how a tab that
    /// exists came to be reported as one this multiplexer had never heard of.
    #[test]
    fn the_smallest_pane_is_read_out_of_a_real_layout_payload() {
        let payload = r#"{
          "layout": {
            "area": {"height": 50, "width": 173, "x": 36, "y": 1},
            "focused_pane_id": "w5S:p1E",
            "panes": [
              {"focused": false, "pane_id": "w5S:p19",
               "rect": {"height": 25, "width": 89, "x": 36, "y": 1}},
              {"focused": true, "pane_id": "w5S:p1E",
               "rect": {"height": 25, "width": 89, "x": 36, "y": 26}},
              {"focused": false, "pane_id": "w5S:p1C",
               "rect": {"height": 50, "width": 84, "x": 125, "y": 1}}
            ],
            "splits": [],
            "tab_id": "w5S:t6",
            "workspace_id": "w5S",
            "zoomed": false
          },
          "type": "pane_layout"
        }"#;
        let layout: PaneLayout = serde_json::from_str(payload).expect("a live pane layout parses");
        let chosen = choose_split(layout.layout).expect("a tab with panes has one to split");
        // 89×25 = 2,225 ties between `w5S:p19` and `w5S:p1E`, both smaller
        // than `w5S:p1C`'s 84×50 = 4,200 — the tie breaks toward the pane
        // listed last, `w5S:p1E`. Its width (89) beats its height counted
        // double (50), so it halves left/right rather than top/bottom.
        assert_eq!(chosen.pane_id, "w5S:p1E");
        assert_eq!(chosen.direction, "right");
    }

    /// Captured from `herdr pane layout --pane w7C:p1` against herdr 0.9.1: a
    /// tab of two panes side by side, which is the layout a task's tab has
    /// after its first two steps. Closing either one hands the other the whole
    /// 173×50 area, which is what a returning step relies on.
    const TWO_PANE_LAYOUT: &str = r#"{
      "layout": {
        "area": {"height": 50, "width": 173, "x": 0, "y": 0},
        "focused_pane_id": "w7C:p1",
        "panes": [
          {"focused": true, "pane_id": "w7C:p1",
           "rect": {"height": 50, "width": 87, "x": 0, "y": 0}},
          {"focused": false, "pane_id": "w7C:p2",
           "rect": {"height": 50, "width": 86, "x": 87, "y": 0}}
        ],
        "splits": [
          {"direction": "right", "id": "split_0_root", "ratio": 0.5,
           "rect": {"height": 50, "width": 173, "x": 0, "y": 0}}
        ],
        "tab_id": "w7C:t1",
        "workspace_id": "w7C",
        "zoomed": true
      },
      "type": "pane_layout"
    }"#;

    /// A returning step splits its own old pane, even though it is not the
    /// smallest: `w7C:p1` is one cell wider than `w7C:p2`, so the spiral rule
    /// would pick `w7C:p2`, and closing `w7C:p1` afterwards would hand its
    /// area to `w7C:p2` instead of the new pane.
    #[test]
    fn a_returning_step_splits_its_own_pane_rather_than_the_smallest() {
        let layout = |json: &str| -> RawLayout {
            serde_json::from_str::<PaneLayout>(json)
                .expect("a live pane layout parses")
                .layout
        };
        let smallest = choose_split(layout(TWO_PANE_LAYOUT)).expect("a tab with panes");
        assert_eq!(smallest.pane_id, "w7C:p2", "the spiral rule's own pick");

        let own = split_of(layout(TWO_PANE_LAYOUT), "w7C:p1").expect("the pane is in the tab");
        assert_eq!(own.pane_id, "w7C:p1");
        // 87 wide against 50 tall: not wider than twice its height, so it is
        // halved top and bottom.
        assert_eq!(own.direction, "down");
    }

    /// A pane that is not in the layout is not split: the caller falls back to
    /// the spiral rule instead of addressing a pane herdr has lost.
    #[test]
    fn a_pane_missing_from_the_layout_is_not_split() {
        let layout: PaneLayout = serde_json::from_str(TWO_PANE_LAYOUT).unwrap();
        assert!(split_of(layout.layout, "w7C:p9").is_none());
    }

    /// A row `agent list` carries while it is settling a launch, and while
    /// it is ready for interactive input — both booleans, and both absent on
    /// a row that never says, which `#[serde(default)]` reads as `None`
    /// rather than a guessed `Some(false)`.
    #[test]
    fn agent_list_reads_launch_pending_and_interactive_ready_when_present() {
        let payload = r#"{"agents": [
            {"agent": "claude", "agent_status": "idle", "name": "demo__implement",
             "pane_id": "w0:p1", "tab_id": "w0:t1", "workspace_id": "w0",
             "cwd": "/tmp", "launch_pending": true, "interactive_ready": true}
        ]}"#;
        let list: AgentList = serde_json::from_str(payload).expect("a live agent list parses");
        let row = &list.agents[0];
        assert_eq!(row.launch_pending, Some(true));
        assert_eq!(row.interactive_ready, Some(true));
    }

    /// The other row observed in the same live listing: an ad-hoc pane
    /// herdr's own client opened, which carries neither field at all. A row
    /// missing them must not fail the whole listing — see `RawAgent`'s own
    /// doc for why `#[serde(default)]` rather than a required field is what
    /// makes that true.
    #[test]
    fn a_row_missing_either_field_reads_as_absent_not_a_parse_failure() {
        let payload = r#"{"agents": [
            {"agent": "claude", "agent_status": "working", "name": null,
             "pane_id": "w1:p6", "tab_id": "w1:t2", "workspace_id": "w1", "cwd": "/tmp"}
        ]}"#;
        let list: AgentList = serde_json::from_str(payload).expect("a live agent list parses");
        let row = &list.agents[0];
        assert_eq!(row.launch_pending, None);
        assert_eq!(row.interactive_ready, None);
    }

    /// A Claude lane sitting on Claude Code's trust dialog, as `herdr agent
    /// list` reported it: `blocked` with the launch still pending. herdr
    /// matches the dialog through its generic form rule, so spoolway adds no
    /// rule of its own and only has to read the status as `Blocked`. Fails if
    /// `blocked` stops mapping to [`LaneStatus::Blocked`], which would let the
    /// dispatcher treat a lane waiting on a person as settled.
    #[test]
    fn a_lane_on_claudes_trust_dialog_reads_as_blocked() {
        let payload = r#"{"agents": [
            {"agent": "claude", "agent_status": "blocked", "name": "probe-a",
             "pane_id": "w8E:p2", "tab_id": "w8E:t1", "workspace_id": "w8E",
             "cwd": "/tmp", "launch_pending": true}
        ]}"#;
        let list: AgentList = serde_json::from_str(payload).expect("a live agent list parses");
        let row = &list.agents[0];
        assert_eq!(row.agent_status, LaneStatus::Blocked);
        assert_eq!(row.launch_pending, Some(true));
    }

    /// Captured from a real `herdr pane current`, whose `pane_id`
    /// [`Herdr::own_pane_id`] reads.
    #[test]
    fn pane_current_result_parses_a_real_payload() {
        let payload = r#"{"pane":{"agent":"claude","agent_status":"working",
            "cwd":"/repo","focused":false,"pane_id":"w3S:p1","revision":3,
            "tab_id":"w3S:t1","terminal_id":"term_x","workspace_id":"w3S"}}"#;
        let parsed: PaneCurrentResult =
            serde_json::from_str(payload).expect("a live pane payload parses");
        assert_eq!(parsed.pane.pane_id, "w3S:p1");
    }

    /// The failure this check exists for: a `.pane` file once held `w8:p4`
    /// while herdr had `w8:p5`. `pane list` is the multiplexer's own account,
    /// so a pane split's reply is trusted only once it agrees with it.
    #[test]
    fn a_split_reply_is_confirmed_against_the_multiplexers_own_pane_list() {
        let before: HashSet<String> = ["w8:p1".to_string()].into_iter().collect();

        let after: PaneList = serde_json::from_str(
            r#"{"panes": [
                {"pane_id": "w8:p1", "tab_id": "w8:t1"},
                {"pane_id": "w8:p5", "tab_id": "w8:t1"},
                {"pane_id": "w8:p9", "tab_id": "w8:t2"}
            ]}"#,
        )
        .expect("a live pane list parses");
        // Filtered by tab first — `w8:p9` belongs to a different tab and
        // must never count as this split's new pane, whatever appeared
        // there in the meantime.
        let after = pane_ids_in_tab(&after, "w8:t1");

        assert_eq!(
            confirm_split(&before, &after, "w8:p5").unwrap(),
            "w8:p5",
            "the pane that appeared agrees with the reply, so it is confirmed"
        );
    }

    /// The failure the check above exists for: herdr's own reply named
    /// `w8:p4`, but the pane that actually appeared in the tab is `w8:p5` —
    /// `confirm_split` has to notice the two disagree rather than recording
    /// the reply outright.
    #[test]
    fn a_disagreeing_reply_is_refused_rather_than_recorded() {
        let before: HashSet<String> = ["w8:p1".to_string()].into_iter().collect();
        let after: HashSet<String> = ["w8:p1".to_string(), "w8:p5".to_string()]
            .into_iter()
            .collect();

        let err = confirm_split(&before, &after, "w8:p4").unwrap_err();
        assert!(
            format!("{err:#}").contains("w8:p5"),
            "the error names the pane that actually appeared: {err:#}"
        );
    }

    /// The split's reply named a pane, but `pane list` shows nothing new in
    /// the tab at all — herdr answered, and the multiplexer's own account
    /// disagrees about whether anything happened.
    #[test]
    fn no_new_pane_is_refused_rather_than_guessed_at() {
        let before: HashSet<String> = ["w8:p1".to_string()].into_iter().collect();
        let after = before.clone();

        assert!(confirm_split(&before, &after, "w8:p4").is_err());
    }

    /// Two panes appeared between the two readings — a person split the
    /// same tab by hand in the moment between them, say — and there is no
    /// safe way to guess which one this split actually made.
    #[test]
    fn more_than_one_new_pane_is_refused_rather_than_guessed_at() {
        let before: HashSet<String> = ["w8:p1".to_string()].into_iter().collect();
        let after: HashSet<String> = [
            "w8:p1".to_string(),
            "w8:p5".to_string(),
            "w8:p6".to_string(),
        ]
        .into_iter()
        .collect();

        assert!(confirm_split(&before, &after, "w8:p5").is_err());
    }

    /// `herdr pane process-info` answers a pane still running what
    /// `start_lane` typed into it: not yet its own shell in the foreground.
    /// [`Herdr::wait_for_pane_shell`] keeps polling on this, rather than
    /// treating it as settled.
    #[test]
    fn process_info_reads_a_busy_foreground_as_not_yet_a_shell() {
        let info: ProcessInfo = serde_json::from_str(r#"{"foreground": {"is_shell": false}}"#)
            .expect("a live process-info payload parses");
        assert!(!info.foreground.is_shell);
    }

    /// The pane has settled back to its own shell — what
    /// [`Herdr::wait_for_pane_shell`] is polling for before letting `agent
    /// start` in.
    #[test]
    fn process_info_reads_a_settled_pane_as_its_own_shell() {
        let info: ProcessInfo = serde_json::from_str(r#"{"foreground": {"is_shell": true}}"#)
            .expect("a live process-info payload parses");
        assert!(info.foreground.is_shell);
    }

    /// The exact envelope shape herdr answers `agent start` with when the
    /// pane it was given has not reached an interactive shell prompt — the
    /// task's own "observed" line, captured on stderr.
    #[test]
    fn agent_pane_busy_is_read_off_a_real_error_envelope() {
        let stderr = r#"{"error":{"code":"agent_pane_busy","message":"agent target pane wV:p6 is not an available shell"}}"#;
        assert!(is_pane_busy_envelope(stderr));
    }

    /// The envelope herdr answers `agent start` with while Claude's trust
    /// dialog is up, as recorded against herdr 0.9.5. It must read as a
    /// started lane, and no other code may: `agent_pane_busy` stays its own
    /// retry and `agent_start_failed` stays fatal.
    #[test]
    fn agent_not_ready_is_read_off_a_real_error_envelope() {
        let stderr = r#"{"error":{"code":"agent_not_ready","message":"agent probe-a is blocked during startup and is not ready for prompts"},"id":"cli:agent:start"}"#;
        assert!(is_not_ready_envelope(stderr));
        assert!(!is_pane_busy_envelope(stderr));
        assert!(!is_not_ready_envelope(
            r#"{"error":{"code":"agent_start_failed","message":"no such agent binary"}}"#
        ));
        assert!(!is_not_ready_envelope("not json at all"));
    }

    /// Only `agent_pane_busy` reads as a busy pane, so this must read as
    /// false for any other code.
    #[test]
    fn an_unrelated_error_code_is_not_read_as_pane_busy() {
        let stderr = r#"{"error":{"code":"agent_start_failed","message":"no such agent binary"}}"#;
        assert!(!is_pane_busy_envelope(stderr));
    }

    /// A failure with no envelope at all — herdr never wrote JSON to stderr,
    /// or wrote something else entirely — is not pane-busy either. Only a
    /// decodable envelope naming the code counts.
    #[test]
    fn stderr_with_no_envelope_is_not_read_as_pane_busy() {
        assert!(!is_pane_busy_envelope("not json at all"));
    }

    /// `spawn_and_wait` is the wait `start_agent` and `call_watching_for_stall`
    /// now share — this is the unit test the task's own `Context` points to
    /// in place of a suite: nothing an end-to-end run can observe tells a
    /// blocked `.output()` apart from a polled wait that answers the
    /// keyboard, since both return the same argv's own stdout, stderr and
    /// exit code either way. `tick` runs at least once even for a child that
    /// has already exited by the first check — the call still yields the
    /// keyboard once before it returns, never only after.
    #[test]
    fn spawn_and_wait_ticks_before_an_already_finished_child_is_reported() {
        let mut ticks = 0;
        let output =
            spawn_and_wait(&std::env::temp_dir(), "true", &[], &mut || ticks += 1).unwrap();
        assert!(ticks >= 1, "the call yields the keyboard before returning");
        assert!(output.status.success());
    }

    /// The case the task exists for: a child slower than one poll interval.
    /// `tick` is what a busy dispatch pass hangs its own keyboard-reading
    /// callback off — see [`Mux::start_lane`] — so a child that outlives
    /// [`HERDR_POLL`] must be ticked more than the one time any call, fast
    /// or slow, already gets.
    #[test]
    fn spawn_and_wait_ticks_repeatedly_while_a_slow_child_runs() {
        let mut ticks = 0;
        let output = spawn_and_wait(
            &std::env::temp_dir(),
            "sh",
            &["-c", "sleep 0.6"],
            &mut || ticks += 1,
        )
        .unwrap();
        assert!(
            ticks >= 2,
            "a child slower than one HERDR_POLL must be ticked more than once, got {ticks}"
        );
        assert!(output.status.success());
    }

    /// Review finding 1: `spawn` inherits the parent's own stdin unless
    /// told otherwise, unlike `.output()`, which nulls it for free. Left
    /// inherited, a child reading stdin here would read this test binary's
    /// own — a `cat` that blocks waiting for input the test process never
    /// sends would hang until the test itself times out; closed instead, it
    /// sees EOF at once and exits clean.
    #[test]
    fn spawn_and_wait_closes_the_childs_stdin_like_output_would_have() {
        let output = spawn_and_wait(&std::env::temp_dir(), "cat", &[], &mut || {}).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"");
    }

    /// stdout and stderr still come back exactly as `.output()` would have
    /// handed them — this is what lets [`Herdr::start_agent`] and
    /// [`Herdr::call_watching_for_stall`] go on reading herdr's own JSON
    /// error envelope off stderr the same way they always did.
    #[test]
    fn spawn_and_wait_captures_stdout_and_stderr_like_output_would_have() {
        let output = spawn_and_wait(
            &std::env::temp_dir(),
            "sh",
            &["-c", "printf out; printf err >&2"],
            &mut || {},
        )
        .unwrap();
        assert_eq!(output.stdout, b"out");
        assert_eq!(output.stderr, b"err");
    }

    /// Every refusal code this task promised to keep telling apart —
    /// `agent_pane_busy`, `agent_prompt_stalled`, `timeout` — is reached
    /// only through the `!output.status.success()` branch in
    /// [`Herdr::call_watching_for_stall`] and [`Herdr::start_agent`]. The
    /// four tests above all assert a *successful* child, so none of them
    /// would notice `spawn_and_wait` handing back a success status for a
    /// child that failed: every one of those branches would go silently
    /// dead, a refusal would read as a clean start, and nothing would say
    /// so. `.output()` carried the real exit status and the stderr that
    /// came with it; a non-zero exit with a herdr-shaped envelope on
    /// stderr pins that the polled wait still does.
    #[test]
    fn spawn_and_wait_carries_a_failing_exit_and_its_envelope_like_output_would_have() {
        let envelope = r#"{"error":{"code":"agent_pane_busy","message":"pane busy"}}"#;
        let output = spawn_and_wait(
            &std::env::temp_dir(),
            "sh",
            &["-c", &format!("printf '%s' '{envelope}' >&2; exit 3")],
            &mut || {},
        )
        .unwrap();
        assert!(
            !output.status.success(),
            "a failed child must report failed"
        );
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(String::from_utf8_lossy(&output.stderr), envelope);
    }

    /// The failure mode `.output()`'s own background threads exist to
    /// avoid: a child that writes more than fits in a pipe's kernel buffer
    /// before it exits blocks on that write until something drains it.
    /// `spawn_and_wait` has no thread of its own to do that on — see the
    /// task's own non-goals — so it has to drain mid-wait, polled by the
    /// very `poll_ready` call that also serves as this loop's own sleep. A
    /// child asked to write 200KiB (comfortably past a 64KiB pipe) and this
    /// returning at all, with every byte of it, is the proof that drain
    /// actually ran before the child was done writing rather than only
    /// after.
    #[test]
    fn spawn_and_wait_drains_output_past_a_pipes_own_buffer() {
        let output = spawn_and_wait(
            &std::env::temp_dir(),
            "sh",
            &["-c", "yes | head -c 200000"],
            &mut || {},
        )
        .unwrap();
        assert_eq!(output.stdout.len(), 200_000);
    }

    /// `Herdr::new` used to resolve its anchor through
    /// [`crate::repo::main_checkout`] itself, which is exactly the bug this
    /// task exists for: a dispatcher started inside a linked worktree got
    /// every task's workspace filed under the main checkout beside it
    /// instead. The anchor is now whatever checkout it is handed, passed
    /// straight through — main checkout or linked worktree alike, since
    /// telling the two apart and refusing one of them (for a
    /// linked worktree) is [`crate::commands::dispatch::check_backend_checkout`]'s job,
    /// run before this checkout is ever opened, not `Herdr::new`'s.
    #[test]
    fn herdr_anchors_a_task_workspace_to_whatever_checkout_it_was_given() {
        let base = crate::scratch::root("mux-test-project-root");
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let git = |dir: &Path, args: &[&str]| crate::repo::run(dir, "git", args).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        std::fs::write(work.join("README"), "hi\n").unwrap();
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-q", "-m", "root"]);

        let wt = base.join("wt");
        git(
            &work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/a",
                wt.to_str().unwrap(),
            ],
        );

        let ordinary = Herdr::new(&work, &work, &work);
        assert_eq!(
            ordinary.anchor.canonical().unwrap(),
            work.canonical().unwrap(),
            "the main checkout anchors to itself"
        );

        let from_worktree = Herdr::new(&work, &wt, &work);
        assert_eq!(
            from_worktree.anchor.canonical().unwrap(),
            wt.canonical().unwrap(),
            "a linked worktree anchors to itself, not the main checkout beside it"
        );

        git(
            &work,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// The bug this task exists for: a dispatcher started in a linked
    /// worktree of its own project — one release branch checked out beside
    /// another, both carrying `.spoolway/` — is meant to anchor every task's
    /// workspace to the checkout it was actually started in, per
    /// [`crate::repo::checkout_of`], not to whichever checkout
    /// `main_checkout` finds. `worktree_open_argv`'s `--cwd` is the field
    /// that carries that anchor into herdr's own `repo_root`; this checks
    /// the value the dispatcher would hand it is the checkout dispatch ran
    /// in, not the main checkout beside it.
    #[test]
    fn a_dispatch_started_in_a_linked_worktree_anchors_a_tasks_workspace_to_that_checkout() {
        let base = crate::scratch::root("mux-test-dispatch-anchor");
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let git = |dir: &Path, args: &[&str]| crate::repo::run(dir, "git", args).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        std::fs::write(work.join("README"), "hi\n").unwrap();
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-q", "-m", "root"]);

        // The dispatch checkout: a linked worktree on a release branch,
        // sibling to `work` on disk — exactly what `checkout_of` hands back
        // for a dispatcher started here, and exactly what a team running one
        // worktree per release branch actually runs `spoolway dispatch` in.
        let release = base.join("release");
        git(
            &work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "release/3",
                release.to_str().unwrap(),
            ],
        );

        let dispatcher = Herdr::new(&work, &release, &work);
        let task_checkout = release.join(".spoolway-worktrees/task-refresh-tokens");
        let argv = worktree_open_argv(
            &dispatcher.anchor.display().to_string(),
            &task_checkout.display().to_string(),
            "refresh-tokens",
        );
        let cwd_index = argv.iter().position(|a| a == "--cwd").unwrap() + 1;
        assert_eq!(
            Path::new(&argv[cwd_index]).canonical().unwrap(),
            release.canonical().unwrap(),
            "a task's workspace should be anchored to the checkout the dispatcher was \
             started in ({}), not to the main checkout beside it ({}) — got --cwd {:?}",
            release.display(),
            work.display(),
            argv[cwd_index]
        );

        git(
            &work,
            &["worktree", "remove", "--force", release.to_str().unwrap()],
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// Past [`PANE_LINE_MAX`] nothing is typed: the refusal names the pane and
    /// the byte count, and comes back before any `herdr` is run (none is
    /// installed for this test to reach).
    #[test]
    fn a_line_over_the_pane_bound_is_refused_naming_the_pane_and_its_length() {
        let base = crate::scratch::root("mux-test-pane-bound");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let herdr = Herdr::new(&base, &base, &base);

        let err = herdr
            .pane_run("w1:p2", &"x".repeat(PANE_LINE_MAX + 1))
            .unwrap_err()
            .to_string();

        assert!(err.contains("w1:p2") && err.contains("513"), "{err}");
        std::fs::remove_dir_all(&base).ok();
    }

    /// The file [`Mux::run_in_pane`] and [`Herdr::start_lane`] hand a pane
    /// instead of typing the environment in directly: written where it says,
    /// and answering with a `.` command short enough that herdr never has a
    /// value long enough to cut mid-quote.
    #[test]
    fn hand_environment_writes_the_file_and_answers_a_short_source_command() {
        let base = crate::scratch::root("mux-test-hand-environment");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        // `hand_environment` writes under the home the backend was handed, so
        // `base` stands in for it rather than anything under the real `~`.
        {
            let herdr = Herdr::new(&base, &base, &base);
            let env = BTreeMap::from([
                ("SPOOLWAY_TASK".to_string(), "demo".to_string()),
                ("SPOOLWAY_STEP".to_string(), "implement".to_string()),
            ]);

            let source = herdr
                .hand_environment("system-prompts", "demo · implement", &env)
                .unwrap();

            let path = base.join("system-prompts").join("demo · implement.env");
            assert_eq!(
                source,
                crate::platform::source_command(&path),
                "the pane is told to source exactly the file that was written"
            );
            let written = std::fs::read_to_string(&path).unwrap();
            assert_eq!(
                written,
                format!("{}\n", crate::platform::env_export_lines(&env)),
                "one assignment per line, as the mockup draws it — not env_export's \
                 single-line pane form, which nothing here needs to race against"
            );

            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "the file carries this process's own secrets");
            }
        }

        std::fs::remove_dir_all(&base).ok();
    }

    /// The mockup's four states, worked against a 200×50 tab, walked in
    /// order: state 1 is the tab's first split, and each later state's
    /// layout is what the previous state's split would have produced. Both
    /// ties (states 2 and 4) are exercised here, because a tie resolving to
    /// `right` instead of `down` is exactly what stops the spiral forming.
    #[test]
    fn state_1_a_single_pane_wider_than_tall_splits_right() {
        let layout: RawLayout = serde_json::from_str(
            r#"{"panes": [{"pane_id": "w6A:p1", "rect": {"height": 50, "width": 200}}]}"#,
        )
        .expect("a layout with one pane parses");
        let chosen = choose_split(layout).expect("one pane is one to split");
        assert_eq!(chosen.pane_id, "w6A:p1");
        assert_eq!(chosen.direction, "right");
    }

    #[test]
    fn state_2_two_equal_panes_tie_toward_the_last_and_split_down() {
        let layout: RawLayout = serde_json::from_str(
            r#"{"panes": [
              {"pane_id": "w6A:p1", "rect": {"height": 50, "width": 100}},
              {"pane_id": "w6A:p2", "rect": {"height": 50, "width": 100}}
            ]}"#,
        )
        .expect("a layout with two panes parses");
        let chosen = choose_split(layout).expect("a tied pair still has a last one to pick");
        assert_eq!(chosen.pane_id, "w6A:p2");
        assert_eq!(chosen.direction, "down");
    }

    #[test]
    fn state_3_the_smaller_tied_pane_wider_than_tall_splits_right() {
        let layout: RawLayout = serde_json::from_str(
            r#"{"panes": [
              {"pane_id": "w6A:p1", "rect": {"height": 50, "width": 100}},
              {"pane_id": "w6A:p2", "rect": {"height": 25, "width": 100}},
              {"pane_id": "w6A:p3", "rect": {"height": 25, "width": 100}}
            ]}"#,
        )
        .expect("a layout with three panes parses");
        let chosen = choose_split(layout).expect("the smallest pane is chosen");
        assert_eq!(chosen.pane_id, "w6A:p3");
        assert_eq!(chosen.direction, "right");
    }

    #[test]
    fn state_4_two_small_tied_panes_tie_toward_the_last_and_split_down() {
        let layout: RawLayout = serde_json::from_str(
            r#"{"panes": [
              {"pane_id": "w6A:p1", "rect": {"height": 50, "width": 100}},
              {"pane_id": "w6A:p2", "rect": {"height": 25, "width": 100}},
              {"pane_id": "w6A:p3", "rect": {"height": 25, "width": 50}},
              {"pane_id": "w6A:p4", "rect": {"height": 25, "width": 50}}
            ]}"#,
        )
        .expect("a layout with four panes parses");
        let chosen = choose_split(layout).expect("the smallest pane is chosen");
        assert_eq!(chosen.pane_id, "w6A:p4");
        assert_eq!(chosen.direction, "down");
    }

    /// The pane that would have been skipped as "holding an agent" under the
    /// old rule is now chosen anyway, because it is the smallest — proving
    /// the agentless preference is gone rather than merely reordered. This
    /// is exactly the case a task returning to its own pane between steps
    /// depends on: that pane must not be spared just for reading as free.
    #[test]
    fn a_pane_that_would_hold_an_agent_is_chosen_when_it_is_smallest() {
        let layout: RawLayout = serde_json::from_str(
            r#"{"panes": [
              {"pane_id": "w6A:shell", "rect": {"height": 50, "width": 100}},
              {"pane_id": "w6A:lane",  "rect": {"height": 25, "width": 50}}
            ]}"#,
        )
        .expect("a layout with two panes parses");
        let chosen = choose_split(layout).expect("the smallest pane is chosen");
        assert_eq!(chosen.pane_id, "w6A:lane");
        assert_eq!(chosen.direction, "down");
    }

    /// The other half of the same drift: `pane layout` is addressed by pane,
    /// so a tab id has to be turned into one of its panes first.
    #[test]
    fn a_pane_in_the_tab_is_found_by_its_tab_id() {
        let payload = r#"{"panes": [
          {"pane_id": "w5S:p19", "tab_id": "w5S:t6", "workspace_id": "w5S"},
          {"pane_id": "w65:p2",  "tab_id": "w65:t2", "workspace_id": "w65"}
        ]}"#;
        let list: PaneList = serde_json::from_str(payload).expect("a live pane list parses");
        let found = list
            .panes
            .into_iter()
            .find(|p| p.tab_id.as_deref() == Some("w65:t2"))
            .expect("the tab has a pane");
        assert_eq!(found.pane_id, "w65:p2");
    }

    /// A pane's tab and the number of panes beside it come from one `pane
    /// list` reply, which is what tells a tab holding only the pane being
    /// closed from one that holds other lanes too.
    #[test]
    fn a_panes_tab_and_its_neighbours_are_read_from_one_pane_list() {
        let payload = r#"{"panes": [
          {"pane_id": "w5S:p19", "tab_id": "w5S:t6", "workspace_id": "w5S"},
          {"pane_id": "w5S:p20", "tab_id": "w5S:t6", "workspace_id": "w5S"},
          {"pane_id": "w5S:p21", "tab_id": "w5S:t7", "workspace_id": "w5S"},
          {"pane_id": "w5S:p22", "workspace_id": "w5S"}
        ]}"#;
        let list: PaneList = serde_json::from_str(payload).expect("a live pane list parses");

        assert_eq!(
            pane_tab_in(&list, "w5S:p19"),
            Some(PaneTab {
                tab_id: "w5S:t6".into(),
                panes: 2
            })
        );
        assert_eq!(
            pane_tab_in(&list, "w5S:p21"),
            Some(PaneTab {
                tab_id: "w5S:t7".into(),
                panes: 1
            })
        );
        assert_eq!(pane_tab_in(&list, "w5S:p22"), None, "no tab to name");
        assert_eq!(pane_tab_in(&list, "w5S:p99"), None, "no such pane");
    }

    /// A step's tab is opened in the background: `tab create` is never asked
    /// to focus it, and carries the step's name from the start.
    #[test]
    fn a_step_tab_is_opened_labelled_and_without_focus() {
        let argv = tab_create_argv("w5S", "/work/demo", "review");
        assert_eq!(
            argv,
            [
                "tab",
                "create",
                "--workspace",
                "w5S",
                "--cwd",
                "/work/demo",
                "--label",
                "review"
            ]
        );
        assert!(!argv.iter().any(|arg| arg.contains("focus")));
    }

    /// A pane is focused by id through four calls: look it up, switch to its
    /// workspace, switch to its tab, then maximize it. `pane zoom` alone
    /// leaves the person's view where it was.
    #[test]
    fn a_pane_is_focused_by_getting_it_then_switching_then_zooming() {
        assert_eq!(pane_get_argv("w5S:p31"), ["pane", "get", "w5S:p31"]);
        assert_eq!(workspace_focus_argv("w5S"), ["workspace", "focus", "w5S"]);
        assert_eq!(tab_focus_argv("w5S:t2"), ["tab", "focus", "w5S:t2"]);
        assert_eq!(
            pane_zoom_argv("w5S:p31"),
            ["pane", "zoom", "w5S:p31", "--on"]
        );
    }

    /// `pane get` answers the pane's workspace and tab under `pane`.
    #[test]
    fn pane_get_answers_the_workspace_and_tab() {
        let raw = r#"{"result":{"type":"pane_info","pane":{"pane_id":"w5S:p31","workspace_id":"w5S","tab_id":"w5S:t2","focused":false}}}"#;
        let got: Envelope<PaneGetResult> = serde_json::from_str(raw).unwrap();
        let pane = got.result.unwrap().pane;
        assert_eq!(
            (pane.workspace_id.as_str(), pane.tab_id.as_str()),
            ("w5S", "w5S:t2")
        );
    }

    /// A refused zoom names the call and herdr's own message, not the JSON
    /// envelope it came in; with no envelope to read, nothing is dropped.
    #[test]
    fn a_refused_herdr_call_reads_the_message_out_of_its_envelope() {
        let argv = ["pane", "zoom", "w2:p3", "--on"];
        let refused = herdr_refusal(
            &argv,
            "exit status: 1",
            "{\"error\":{\"code\":\"pane_not_found\",\"message\":\"no pane w2:p3\"}}\n",
        );
        assert_eq!(
            format!("{refused:#}"),
            "herdr pane zoom w2:p3 --on: no pane w2:p3"
        );
        let bare = herdr_refusal(&argv, "exit status: 2", "connection refused\n");
        assert_eq!(
            format!("{bare:#}"),
            "`herdr pane zoom w2:p3 --on` failed (exit status: 2): connection refused"
        );
    }

    /// `tab create` answers the tab and the bare pane it opened with; the
    /// pane's row carries the tab id the lane's records need.
    #[test]
    fn a_created_tab_answers_its_root_pane_and_tab() {
        let created: TabCreated = serde_json::from_str(
            r#"{"tab": {"tab_id": "w5S:t9", "label": "review"},
                "root_pane": {"pane_id": "w5S:p31", "tab_id": "w5S:t9"}}"#,
        )
        .expect("a live tab create reply parses");
        assert_eq!(created.root_pane.pane_id, "w5S:p31");
        assert_eq!(created.root_pane.tab_id.as_deref(), Some("w5S:t9"));
    }

    /// The ordinary case: a workspace opened with exactly one tab, which
    /// `create_pane` must reuse rather than open a second one beside.
    #[test]
    fn a_workspace_with_one_tab_reuses_it() {
        let tabs: TabList = serde_json::from_str(
            r#"{"tabs": [{"tab_id": "w9:t1", "label": "spoolway/demo", "workspace_id": "w9"}]}"#,
        )
        .expect("a live tab list parses");
        assert_eq!(tab_in(tabs), Some("w9:t1".to_string()));
    }

    /// Only a workspace carrying the retired shared label and no worktree is
    /// the shared one: a repository workspace that happens to share the word
    /// has a worktree, and a task's own workspace is labelled `spoolway/<task>`.
    #[test]
    fn only_a_labelled_workspace_with_no_worktree_is_the_retired_shared_one() {
        let list: WorkspaceList = serde_json::from_str(
            r#"{"workspaces": [
              {"workspace_id": "w1", "label": "spoolway-dispatcher"},
              {"workspace_id": "w2", "label": "spoolway-dispatcher",
               "worktree": {"checkout_path": "/repo"}},
              {"workspace_id": "w3", "label": "spoolway/demo",
               "worktree": {"checkout_path": "/wt/demo"}}
            ]}"#,
        )
        .expect("a live workspace list parses");
        let shared: Vec<&str> = list
            .workspaces
            .iter()
            .filter(|w| is_retired_shared_workspace(w))
            .map(|w| w.workspace_id.as_str())
            .collect();
        assert_eq!(shared, ["w1"]);
    }

    /// A workspace with no tab at all — herdr has never heard of it, or its
    /// tabs were closed out from under it — has none to split a pane into.
    #[test]
    fn a_workspace_with_no_tab_has_none_to_split_into() {
        let tabs: TabList = serde_json::from_str(r#"{"tabs": []}"#).unwrap();
        assert_eq!(tab_in(tabs), None);
    }

    /// herdr refuses an agent name holding anything but a lowercase letter
    /// first and lowercase letters, digits, `-` or `_` after it, up to 32
    /// characters — `agent start "demo · plan"` answers `invalid_agent_name`
    /// and the lane never starts. So the name goes over the wire spelled
    /// differently, and has to come back.
    #[test]
    fn a_lane_name_crosses_the_wire_and_comes_back() {
        let lane = run_key("pr-review", "add-health-endpoint");
        let wire = to_agent_name(&lane);
        assert_eq!(wire, "add-health-endpoint__pr-review");
        assert_eq!(from_agent_name(&wire), lane);

        // Both halves may hold hyphens and neither may hold an underscore, so
        // the round trip needs no knowledge of the pipeline's steps.
        assert_eq!(
            parse_lane_name(&from_agent_name(&wire), &["pr-review"]),
            Some(("pr-review", "add-health-endpoint"))
        );

        assert!(wire.chars().count() <= AGENT_NAME_MAX);
        let mut chars = wire.chars();
        assert!(chars.next().is_some_and(|c| c.is_ascii_lowercase()));
        assert!(
            chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'),
            "`{wire}` holds something herdr refuses"
        );
    }

    /// A person's own session in the same multiplexer has no separator in it,
    /// so it crosses back untouched — and is refused by `parse_lane_name`,
    /// which is the only thing that decides what is ours.
    #[test]
    fn someone_elses_agent_name_survives_the_trip_unchanged() {
        assert_eq!(from_agent_name("my-scratch"), "my-scratch");
        assert_eq!(parse_lane_name("my-scratch", &["implement"]), None);
    }

    #[test]
    fn done_is_a_settled_state_not_an_exited_one() {
        assert!(LaneStatus::Done.is_settled());
        assert!(LaneStatus::Idle.is_settled());
        assert!(!LaneStatus::Done.is_busy());
        assert!(LaneStatus::Working.is_busy());
    }

    /// `Blocked` is busy in the everyday sense — a modal is up, the lane is
    /// not to be started over — but it is not what `is_busy()` answers any
    /// more: the dispatcher's own arm for it needs to see it apart from
    /// `Working`, not folded into the same predicate.
    #[test]
    fn blocked_is_not_busy_it_gets_its_own_arm() {
        assert!(!LaneStatus::Blocked.is_busy());
        assert!(!LaneStatus::Blocked.is_settled());
    }

    #[test]
    fn lane_names_round_trip_with_hyphenated_ids() {
        let steps = ["implement", "pr", "e2e"];
        let name = run_key("implement", "add-health-endpoint");
        assert_eq!(name, "add-health-endpoint · implement");
        assert_eq!(
            parse_lane_name(&name, &steps),
            Some(("implement", "add-health-endpoint"))
        );
    }

    #[test]
    fn a_hyphenated_step_id_still_round_trips() {
        // Splitting on `" · "` rather than matching a step prefix means a
        // step id holding hyphens needs no special casing at all.
        let steps = ["pr", "pr-review"];
        let name = run_key("pr-review", "thing");
        assert_eq!(name, "thing · pr-review");
        assert_eq!(parse_lane_name(&name, &steps), Some(("pr-review", "thing")));
    }

    #[test]
    fn someone_elses_session_is_not_a_lane() {
        let steps = ["implement", "review"];
        assert_eq!(parse_lane_name("my-scratch-session", &steps), None);
        assert_eq!(parse_lane_name("implement", &steps), None);
        assert_eq!(parse_lane_name("implement-add-auth", &steps), None);
        // A separator with no known step on the far side of it, or nothing
        // ahead of it, is not a lane either.
        assert_eq!(parse_lane_name("add-auth · unknown-step", &steps), None);
        assert_eq!(parse_lane_name(" · implement", &steps), None);
    }

    /// A queued task, as the queue directory would hold it: `routine` is the
    /// copy's `routine:` line, when it has one.
    fn queued(id: &str, routine: Option<&str>) -> crate::task::Task {
        let routine = routine
            .map(|r| format!("routine: {r}\n"))
            .unwrap_or_default();
        crate::task::Task::parse(
            PathBuf::from(format!("{id}.md")),
            &format!("---\nid: {id}\n{routine}stage: implement\n---\n"),
        )
        .unwrap()
    }

    /// A routine's copy is named for its routine, so the pane reads what the
    /// board reads; a task with no `routine:` keeps the name it always had.
    /// Before lanes were named for their routine both read `release-6 · ship`.
    #[test]
    fn a_routine_copys_lane_is_named_for_its_routine() {
        let copy = queued("release-6", Some("release"));
        assert_eq!(lane_name("ship", &copy), "release · ship");
        let plain = queued("fix-2", None);
        assert_eq!(lane_name("ship", &plain), "fix-2 · ship");
    }

    /// The files a run keeps are named by the numbered id whatever the lane is
    /// called, so two copies of one routine, which share a lane name, never
    /// share a file.
    #[test]
    fn two_copies_of_a_routine_share_a_lane_name_but_not_a_run_key() {
        let first = queued("release-5", Some("release"));
        let second = queued("release-6", Some("release"));
        assert_eq!(lane_name("ship", &first), lane_name("ship", &second));
        assert_ne!(run_key("ship", first.id()), run_key("ship", second.id()));
        assert_eq!(run_key("ship", second.id()), "release-6 · ship");
    }

    /// A lane name's task half finds the task with that id first, then the
    /// live task whose `routine:` it is. The id comes first so a lane started
    /// before copies were named for their routine, which carries the numbered
    /// id, is still found.
    #[test]
    fn a_lane_name_finds_its_task_by_id_then_by_routine() {
        let tasks = [queued("release-6", Some("release")), queued("fix-2", None)];
        let steps = ["ship"];
        let found = |name| parse_lane(name, &steps, &tasks).map(|(step, t)| (step, t.id()));
        assert_eq!(found("release · ship"), Some(("ship", "release-6")));
        assert_eq!(found("release-6 · ship"), Some(("ship", "release-6")));
        assert_eq!(found("fix-2 · ship"), Some(("ship", "fix-2")));
        // A routine with no live copy, and a name that is not a lane at all.
        assert_eq!(found("nightly · ship"), None);
        assert_eq!(found("release · unknown-step"), None);
        assert!(lane_of_task("release · ship", &tasks[0]));
        assert!(lane_of_task("release-6 · ship", &tasks[0]));
        assert!(!lane_of_task("release · ship", &tasks[1]));
    }

    /// A lane's run key is the numbered id whatever name the lane goes by, and a
    /// name that is not a lane of a live task is returned as it stands.
    #[test]
    fn a_lane_name_turns_into_its_run_key() {
        let tasks = [queued("release-6", Some("release")), queued("fix-2", None)];
        assert_eq!(lane_key("release · ship", &tasks), "release-6 · ship");
        assert_eq!(lane_key("release-6 · ship", &tasks), "release-6 · ship");
        assert_eq!(lane_key("fix-2 · ship", &tasks), "fix-2 · ship");
        assert_eq!(lane_key("nightly · ship", &tasks), "nightly · ship");
        assert_eq!(lane_key("not a lane", &tasks), "not a lane");
    }

    /// `check_task_id` no longer measures an id against any lane it might
    /// build — see [`AGENT_NAME_MAX`]'s own doc for why a lane too long for
    /// herdr's wire spelling gets an alias instead of a refusal. What is left
    /// is the path-safety rule and the file-name length limit that
    /// [`crate::config::check_task_id`] applies everywhere else an id is read.
    #[test]
    fn check_task_id_enforces_path_safe_syntax_and_the_file_name_limit() {
        assert!(check_task_id("slug-subcommand").is_ok());
        // Long enough that its `implement` lane would have overrun the old
        // lane budget by a wide margin, yet within the file-name limit: the
        // lane name is not this function's business.
        let long = "a".repeat(crate::config::TASK_ID_MAX);
        assert!(check_task_id(&long).is_ok());
        let too_long = "a".repeat(crate::config::TASK_ID_MAX + 1);
        assert!(check_task_id(&too_long).is_err());
        assert!(check_task_id("Capitalised").is_err());
        assert!(check_task_id("3rd-task").is_err());
        assert!(check_task_id("has_underscore").is_err());
        assert!(check_task_id("").is_err());
    }

    /// The release pipeline's `merge-released-repair` step is long enough
    /// that a perfectly ordinary task id — `release-spoolway-2`, the one
    /// gh-359 reports — used to be refused before it ever queued, because the
    /// queue measured the id against the full, unaliased lane name. Every
    /// lane now starts in herdr as `<step>-<tag>`, so the task id never
    /// reaches the herdr name and nothing about a lane's length is this
    /// function's business at all. This id must queue on every pipeline
    /// whatever its longest step is.
    #[test]
    fn a_task_based_on_a_long_release_step_is_not_refused_for_its_lane_name() {
        assert!(
            check_task_id("release-spoolway-2").is_ok(),
            "gh-359: a lane name that only herdr needs to fit into should no \
             longer gate the task id"
        );
    }

    /// A lane started before every lane had a record, whose own reversible
    /// spelling fits herdr's 32-character rule, keeps being reached by that
    /// spelling — no dependence on a project's own record.
    #[test]
    fn a_short_lane_without_a_record_resolves_to_its_readable_wire_name() {
        let lane = run_key("pr-review", "add-health-endpoint");
        assert_eq!(
            resolve_wire_name(&lane, None),
            Some("add-health-endpoint__pr-review".to_string())
        );
    }

    /// A lane whose reversible spelling overruns herdr's own rule has no wire
    /// name of its own to fall back to: it is only ever reached through
    /// whatever alias a record already carries for it.
    #[test]
    fn a_long_lane_resolves_only_through_its_alias() {
        let lane = run_key("merge-released-repair", "release-spoolway-2");
        assert!(to_agent_name(&lane).chars().count() > AGENT_NAME_MAX);
        assert_eq!(resolve_wire_name(&lane, None), None);
        assert_eq!(
            resolve_wire_name(&lane, Some("lalias123")),
            Some("lalias123".to_string())
        );
    }

    /// A step that runs again strips the name only from its own old agent.
    /// Another task with the same tag may hold the same name on a pane the
    /// record does not name, and that agent keeps it.
    #[test]
    fn a_name_is_stripped_only_from_the_lanes_own_old_agent() {
        let lane = "names-a0 · first";
        let record = |name: &str, pane: &str| {
            Ok((name == "first-c9e" && pane == "w1:p2").then(|| lane.to_string()))
        };
        let own = vec![("first-c9e".to_string(), "w1:p2".to_string())];
        assert_eq!(
            names_held_by_lane(lane, &own, record).unwrap(),
            vec!["first-c9e"]
        );
        let foreign = vec![("first-c9e".to_string(), "w4:p5".to_string())];
        assert!(
            names_held_by_lane(lane, &foreign, record)
                .unwrap()
                .is_empty()
        );
    }

    /// A lane started before every lane had a record has a `<task>__<step>`
    /// name. It is never stripped: nothing tells it from another project's
    /// lane of the same task id and step, and it cannot clash with the
    /// `<step>-<tag>` name the lane is about to take anyway.
    #[test]
    fn a_legacy_readable_name_is_never_stripped() {
        let live = vec![("names-a0__first".to_string(), "w1:p2".to_string())];
        assert!(
            names_held_by_lane("names-a0 · first", &live, |_, _| Ok(None))
                .unwrap()
                .is_empty()
        );
    }

    /// An unreadable records file stops the strip rather than reading as a
    /// lane with no old agent.
    #[test]
    fn an_unreadable_record_file_stops_the_strip() {
        let live = vec![("first-c9e".to_string(), "w1:p2".to_string())];
        assert!(
            names_held_by_lane("names-a0 · first", &live, |_, _| anyhow::bail!(
                "unreadable"
            ))
            .is_err()
        );
    }

    /// Every lane started now has a record, and the record is what herdr
    /// knows it by even when the readable spelling would also have fit.
    #[test]
    fn a_recorded_alias_wins_over_a_readable_spelling_that_also_fits() {
        let lane = run_key("pr-review", "add-health-endpoint");
        assert_eq!(
            resolve_wire_name(&lane, Some("pr-review-5f2")),
            Some("pr-review-5f2".to_string())
        );
    }

    /// [`Mux::list_lanes`] trusts an alias record over the reversible decode
    /// whenever one matches this pane — the only way a long lane's opaque
    /// wire spelling is ever read back as its real name.
    #[test]
    fn list_lanes_prefers_a_matching_alias_record_over_the_reversible_decode() {
        assert_eq!(
            resolve_lane_name(
                "lalias123",
                Some("release-spoolway-2 · merge-released-repair")
            ),
            "release-spoolway-2 · merge-released-repair"
        );
    }

    /// No alias record at all — every lane whose name already fit, and every
    /// session that is not one of spoolway's own aliases — falls back to the
    /// plain reversible decode, exactly as it always has.
    #[test]
    fn list_lanes_falls_back_to_the_reversible_decode_with_no_alias_record() {
        let lane = run_key("pr-review", "add-health-endpoint");
        let wire = to_agent_name(&lane);
        assert_eq!(resolve_lane_name(&wire, None), lane);
    }

    /// A herdr that never answers costs the board's listing its limit and
    /// nothing more, fails with [`ListTimedOut`] so the board can reuse its
    /// last list, and leaves no process behind. Without the bound, `run`
    /// waits out the stand-in's 60 seconds.
    #[test]
    fn a_herdr_that_never_answers_is_stopped_at_the_limit() {
        let root = crate::scratch::root("mux-list-lanes-hang");
        let _ = std::fs::remove_dir_all(&root);
        let pidfile = root.join("pid");
        // The limit leaves a loaded test run time to start the stand-in, so
        // its pid is written before the stop and not racing it.
        let herdr = herdr_stand_in(
            &root,
            &format!("echo $$ > '{}'\nexec sleep 60", pidfile.display()),
        );
        let started = Instant::now();
        let err = Herdr::new(&root, &root, &root)
            .list_lanes_via(herdr.to_str().unwrap(), Duration::from_secs(2))
            .unwrap_err();

        assert!(err.is::<ListTimedOut>(), "{err:#}");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: signal 0 only asks whether the pid exists.
        assert_ne!(
            unsafe { libc::kill(pid, 0) },
            0,
            "the stand-in is still running"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A herdr that answers at once gives the lanes `list_lanes` would.
    #[test]
    fn a_herdr_that_answers_at_once_lists_its_lanes() {
        let root = crate::scratch::root("mux-list-lanes-fast");
        let _ = std::fs::remove_dir_all(&root);
        let herdr = herdr_stand_in(
            &root,
            r#"echo '{"result":{"agents":[{"name":"t-a1","agent":"claude","pane_id":"w1:p1","agent_status":"idle"},{"pane_id":"w1:p2"}]}}'"#,
        );
        let lanes = Herdr::new(&root, &root, &root)
            .list_lanes_via(herdr.to_str().unwrap(), Duration::from_secs(2))
            .unwrap();

        assert_eq!(lanes.len(), 1, "a pane with no agent is not a lane");
        assert_eq!(lanes[0].pane_id, "w1:p1");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The `code` a stalled submission is told apart by has to come from the
    /// envelope's own field, not from matching text inside a formatted error
    /// — and has to survive an envelope that carries no `code` at all, which
    /// every error herdr writes for reasons other than a stall does.
    #[test]
    fn envelope_error_code_is_read_from_the_field_not_matched_as_text() {
        let stalled: Envelope<serde_json::Value> = serde_json::from_str(
            r#"{"error":{"code":"agent_prompt_stalled","message":"submission stalled"}}"#,
        )
        .unwrap();
        assert_eq!(
            stalled.error.unwrap().code.as_deref(),
            Some("agent_prompt_stalled")
        );

        let no_code: Envelope<serde_json::Value> =
            serde_json::from_str(r#"{"error":{"message":"pane not found"}}"#).unwrap();
        assert_eq!(no_code.error.unwrap().code, None);
    }

    /// The point of naming the path at all: one directory holds every worktree
    /// spoolway cut, each named after its branch slug — see [`branch_slug`],
    /// the rule every backend shares. Nested under the project's own home,
    /// beside its queue and archive, never under `~/.herdr`, which is the
    /// multiplexer's own directory.
    #[test]
    fn every_task_worktree_lands_under_the_projects_own_home() {
        let project_home = home().join(".spoolway").join("spoolway-k7f2q9");
        let herdr = Herdr::new(
            &home().join("dev").join("spoolway"),
            &home().join("dev").join("spoolway"),
            &project_home,
        );
        let path = herdr.worktree_root.join("session-key");
        assert!(
            path.ends_with(Path::new("worktrees/session-key")),
            "{path:?}"
        );
        assert!(path.starts_with(&project_home), "{path:?}");
        assert!(!path.starts_with(home().join(".herdr")), "{path:?}");
    }

    /// A cut killed part way leaves git's `initializing` lock, and cleanup
    /// finds it by that English word. Git writes the word in the language it
    /// runs in, so the cut pins the locale. A translated git cannot be relied
    /// on in a test, so what is checked is the environment the cut's command
    /// is given and that `run_with_env` hands it to the process.
    #[test]
    fn the_cut_runs_git_in_the_c_locale() {
        assert_eq!(CUT_ENV, &[("LC_ALL", "C")]);
        let dir = crate::scratch::root("cut-env");
        std::fs::create_dir_all(&dir).unwrap();
        let seen = crate::repo::run_with_env(&dir, "sh", &["-c", "printf %s \"$LC_ALL\""], CUT_ENV)
            .unwrap();
        assert_eq!(seen, "C");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The worktree root for a home-mode checkout is the workspace's own
    /// dispatcher folder, not a stamp-keyed home — the same
    /// `dispatchers/<name>/worktrees/` [`crate::repo::Repo::home`] answers,
    /// so a dispatch pass cuts a lane's worktree in the right place with
    /// nothing to configure.
    #[test]
    fn a_home_mode_checkouts_worktree_root_is_its_dispatcher_folder() {
        let scratch_home = crate::scratch::root("mux-home-mode-worktree-root");
        std::fs::remove_dir_all(&scratch_home).ok();
        let clone = crate::scratch::root("mux-home-mode-worktree-root-clone");
        std::fs::remove_dir_all(&clone).ok();
        std::fs::create_dir_all(&clone).unwrap();
        crate::repo::run(&clone, "git", &["init", "-q", "-b", "main"]).unwrap();
        let canon = clone.canonical().unwrap();

        let workspace = scratch_home.join(".spoolway").join("ws");
        std::fs::create_dir_all(workspace.join("config")).unwrap();
        std::fs::write(
            workspace.join(crate::repo::BINDING_FILE),
            format!(
                "id = \"ws\"\nclones = [{{ root = \"{}\", dispatcher = \"api\" }}]\n",
                canon.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        crate::platform::test_home::with_home(&scratch_home, || {
            let path = project_home(&canon).unwrap().join(WORKTREES_DIR);
            assert_eq!(
                path,
                workspace.join("dispatchers").join("api").join("worktrees")
            );
        });
        std::fs::remove_dir_all(&clone).ok();
        std::fs::remove_dir_all(&scratch_home).ok();
    }

    /// A branch is a path with a `/` in it, and every backend flattens it to
    /// one directory component the same way — so a tracker slug on the branch
    /// (`task/proj-12-add-endpoint`) rides into the worktree directory name
    /// without any backend doing anything special.
    #[test]
    fn a_branch_becomes_one_directory() {
        assert_eq!(branch_slug("task/add-endpoint"), "task-add-endpoint");
        assert_eq!(
            branch_slug("task/proj-12-add-endpoint"),
            "task-proj-12-add-endpoint"
        );
        assert_eq!(branch_slug("plan/a/b"), "plan-a-b");
    }

    /// A real git repo with one commit, for the [`project_home`] tests
    /// below — real git throughout, since the stamp this resolves against
    /// lives in a real `.git`, not a fixture that only pretends to have one.
    fn git_fixture(name: &str) -> crate::scratch::ScratchRoot {
        let work = crate::scratch::root(&format!("mux-test-project-home-{name}"));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        crate::scratch::git_init(&work, &["-q", "-b", "main"]);
        std::fs::write(work.join("README"), "hi\n").unwrap();
        crate::repo::run(&work, "git", &["add", "-A"]).unwrap();
        crate::repo::run(&work, "git", &["commit", "-q", "-m", "root"]).unwrap();
        work
    }

    /// The one new fact `project_home` resolves off of: the id stamped into
    /// the checkout's own common git directory, not just its basename.
    #[test]
    fn project_home_is_keyed_on_the_stamped_id() {
        let work = git_fixture("keyed");
        let scratch_home = crate::scratch::root("mux-test-project-home-keyed-home");
        crate::platform::test_home::with_home(&scratch_home, || {
            let (id, _minted) = crate::repo::stamped_id(&work)
                .unwrap()
                .expect("a real git repo stamps an id");
            let home = project_home(&work).unwrap();
            assert_eq!(
                home,
                state_root().join(format!("{}-{id}", project_label(&work)))
            );
        });
    }

    /// The same home resolves from a directory nested below the checkout's
    /// own top: `git rev-parse --git-common-dir` answers the same thing from
    /// any subdirectory of the repository, and nothing here should behave
    /// differently.
    #[test]
    fn project_home_resolves_the_same_from_a_nested_subdirectory() {
        let work = git_fixture("nested");
        let nested = work.join("src").join("deep");
        std::fs::create_dir_all(&nested).unwrap();
        crate::repo::stamped_id(&work).unwrap();
        let scratch_home = crate::scratch::root("mux-test-project-home-nested-home");
        crate::platform::test_home::with_home(&scratch_home, || {
            assert_eq!(project_home(&work).unwrap(), project_home(&nested).unwrap());
        });
    }

    /// The same home resolves from a branch that carries no `.spoolway/` at
    /// all: the stamp lives in the common git directory, which is not
    /// branch-specific, so a branch with none of the tracked control plane
    /// checked out must still answer the same home as the branch that does.
    #[test]
    fn project_home_resolves_the_same_from_a_branch_with_no_state_dir() {
        let work = git_fixture("branchless");
        crate::repo::stamped_id(&work).unwrap();

        // A real `.spoolway/`, tracked and committed on `main` — otherwise
        // this test proves nothing: a `bare` branch that never had one
        // either would pass even if `project_home` were, wrongly, coupled
        // to the tracked control plane rather than to the common git
        // directory alone.
        std::fs::create_dir_all(work.join(".spoolway")).unwrap();
        std::fs::write(work.join(".spoolway").join("config.toml"), "").unwrap();
        crate::repo::run(&work, "git", &["add", "-A"]).unwrap();
        crate::repo::run(&work, "git", &["commit", "-q", "-m", "add .spoolway"]).unwrap();

        let scratch_home = crate::scratch::root("mux-test-project-home-branchless-home");
        crate::platform::test_home::with_home(&scratch_home, || {
            let on_main = project_home(&work).unwrap();
            assert!(work.join(".spoolway").exists());

            crate::repo::run(&work, "git", &["checkout", "-q", "-b", "bare"]).unwrap();
            crate::repo::run(&work, "git", &["rm", "-q", "-r", ".spoolway"]).unwrap();
            crate::repo::run(&work, "git", &["commit", "-q", "-m", "drop .spoolway"]).unwrap();
            assert!(!work.join(".spoolway").exists());

            assert_eq!(project_home(&work).unwrap(), on_main);
        });
    }

    /// The same home resolves from inside a linked worktree: its
    /// `--git-common-dir` answers the main checkout's `.git`, the one
    /// directory the stamp actually lives in.
    #[test]
    fn project_home_resolves_the_same_from_a_linked_worktree() {
        let work = git_fixture("linked");
        let wt = crate::scratch::root("mux-test-project-home-linked-wt");
        let _ = std::fs::remove_dir_all(&wt);
        crate::repo::run(
            &work,
            "git",
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/a",
                wt.to_str().unwrap(),
            ],
        )
        .unwrap();
        crate::repo::stamped_id(&work).unwrap();
        let scratch_home = crate::scratch::root("mux-test-project-home-linked-home");
        crate::platform::test_home::with_home(&scratch_home, || {
            assert_eq!(project_home(&work).unwrap(), project_home(&wt).unwrap());
        });
        crate::repo::run(
            &work,
            "git",
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        )
        .unwrap();
    }

    /// A stamped checkout that is renamed or moved keeps the home it had
    /// before: the id and the label it was minted alongside both live in the
    /// checkout's own `.git`, so a rename resolves to the same home even
    /// when nothing has ever created `~/.spoolway/<label>-<id>/` on disk —
    /// there is no directory listing this depends on finding.
    #[test]
    fn a_renamed_or_moved_checkout_resolves_to_the_home_it_had_before() {
        let work = git_fixture("rename-before");
        crate::repo::stamped_id(&work).unwrap();
        let scratch_home = crate::scratch::root("mux-test-project-home-rename-home");
        crate::platform::test_home::with_home(&scratch_home, || {
            let home_before = project_home(&work).unwrap();
            assert!(
                !home_before.exists(),
                "nothing has created this project's home yet"
            );

            let renamed = crate::scratch::root("mux-test-project-home-renamed-checkout");
            let _ = std::fs::remove_dir_all(&renamed);
            std::fs::rename(&work, &renamed).unwrap();

            let home_after = project_home(&renamed).unwrap();
            assert_eq!(
                home_after, home_before,
                "a rename must not orphan the project's existing queue and archive, \
                 even before either directory exists on disk"
            );
        });
    }

    /// Two clones of one repository — same basename, different `.git`
    /// directories — resolve to two different homes, never to one shared
    /// queue. A real `git clone` of one origin, not two independently
    /// `git init`ed directories that only happen to share a basename.
    #[test]
    fn two_clones_of_one_repository_get_two_different_homes() {
        let base = crate::scratch::root("mux-test-project-home-two-clones");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let origin = base.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        crate::scratch::git_init(&origin, &["--bare", "-b", "main"]);
        let seed = base.join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        crate::scratch::git_init(&seed, &["-b", "main"]);
        std::fs::write(seed.join("README"), "hi\n").unwrap();
        crate::repo::run(&seed, "git", &["add", "-A"]).unwrap();
        crate::repo::run(&seed, "git", &["commit", "-q", "-m", "root"]).unwrap();
        crate::repo::run(
            &seed,
            "git",
            &["push", "-q", origin.to_str().unwrap(), "main"],
        )
        .unwrap();

        let a = base.join("work-a").join("api");
        let b = base.join("work-b").join("api");
        for clone in [&a, &b] {
            std::fs::create_dir_all(clone.parent().unwrap()).unwrap();
            crate::repo::run(
                &base,
                "git",
                &[
                    "clone",
                    "-q",
                    origin.to_str().unwrap(),
                    clone.to_str().unwrap(),
                ],
            )
            .unwrap();
            // Stands in for `spoolway init`, run separately in each clone —
            // a plain `git clone` carries no `spoolway-id` of its own.
            crate::repo::stamped_id(clone).unwrap();
        }
        let scratch_home = crate::scratch::root("mux-test-project-home-two-clones-home");
        crate::platform::test_home::with_home(&scratch_home, || {
            assert_ne!(
                project_home(&a).unwrap(),
                project_home(&b).unwrap(),
                "two clones of the same origin, both named `api`, must not share one home"
            );
        });
    }

    /// A directory with no git repository behind it has no home to find, and
    /// asking for one is refused rather than answered with a folder named
    /// after its basename — which would be a different folder from any real
    /// project's, and the wrong one to look for a queue in.
    #[test]
    fn project_home_refuses_a_directory_with_no_git_repository() {
        let base = crate::scratch::root("mux-test-project-home-no-git");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let scratch_home = crate::scratch::root("mux-test-project-home-no-git-home");
        crate::platform::test_home::with_home(&scratch_home, || {
            let err = project_home(&base).unwrap_err().to_string();
            assert!(err.contains("not a git repository"), "{err}");
            assert!(err.contains("spoolway init"), "{err}");
            assert!(!state_root().exists(), "asking must not create ~/.spoolway");
        });
    }

    /// A clone nothing has stamped has no id, so its home cannot be named:
    /// the refusal says which checkout it is, and the one command that gives
    /// it an id. Nothing is written for having asked.
    #[test]
    fn project_home_refuses_a_clone_with_no_id_and_writes_nothing() {
        let work = git_fixture("no-id");
        let scratch_home = crate::scratch::root("mux-test-project-home-no-id-home");
        crate::platform::test_home::with_home(&scratch_home, || {
            let err = project_home(&work).unwrap_err().to_string();
            assert!(err.contains(&work.display().to_string()), "{err}");
            assert!(err.contains("no spoolway id"), "{err}");
            assert!(err.contains("`spoolway init`"), "{err}");
            assert!(!state_root().exists(), "asking must not create ~/.spoolway");
        });
        let stamped: Vec<_> = std::fs::read_dir(work.join(".git"))
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("spoolway-"))
            .collect();
        assert!(
            stamped.is_empty(),
            "asking must not stamp .git: {stamped:?}"
        );
    }

    /// A moved superproject leaves `.git/spoolway-root` naming a folder that
    /// is gone, so the checkout's own path can no longer be read from the
    /// clone. The home is named for the label and the id alone, so it is
    /// still found — the old fallback answered with the basename instead,
    /// and looked for the queue in a folder that never held it.
    #[test]
    fn project_home_survives_a_stale_recorded_root() {
        let work = git_fixture("stale-root");
        let scratch_home = crate::scratch::root("mux-test-project-home-stale-root-home");
        crate::platform::test_home::with_home(&scratch_home, || {
            crate::repo::stamped_id(&work).unwrap();
            let before = project_home(&work).unwrap();
            std::fs::write(work.join(".git").join("spoolway-root"), "/gone/super/sub").unwrap();
            assert_eq!(project_home(&work).unwrap(), before);
        });
    }

    /// A lost `.git/spoolway-label` is read back off the one home whose own
    /// record holds this id, and off nothing else: a folder named like a
    /// home is not enough, and with none the lookup refuses, naming the
    /// label file.
    #[test]
    fn project_home_rebuilds_a_lost_label_only_from_a_home_recording_the_id() {
        let work = git_fixture("lost-label");
        let scratch_home = crate::scratch::root("mux-test-project-home-lost-label-home");
        crate::platform::test_home::with_home(&scratch_home, || {
            let (id, _) = crate::repo::stamped_id(&work).unwrap().unwrap();
            let real = project_home(&work).unwrap();
            std::fs::remove_file(work.join(".git").join("spoolway-label")).unwrap();

            // A folder that merely looks like this clone's home is not one.
            let lookalike = state_root().join(format!("other-{id}"));
            std::fs::create_dir_all(&lookalike).unwrap();
            let err = project_home(&work).unwrap_err().to_string();
            assert!(err.contains("spoolway-label"), "{err}");
            assert!(err.contains("`spoolway init`"), "{err}");

            // One that records this id is.
            std::fs::create_dir_all(&real).unwrap();
            std::fs::write(
                real.join("project.toml"),
                format!("id = \"{id}\"\nroot = \"{}\"\n", work.display()),
            )
            .unwrap();
            assert_eq!(project_home(&work).unwrap(), real);
        });
    }

    /// A real failure resolving the stamp — here, a stamp file that exists
    /// but cannot be read — must be refused rather than silently resolved
    /// to a basename-keyed home: a writer downstream of this
    /// (`Herdr::hand_environment`, a lane's worktree root) landing in the
    /// wrong directory on a resolution failure is worse than the command
    /// refusing to run at all.
    #[test]
    fn project_home_refuses_rather_than_falls_back_on_a_real_error() {
        use std::os::unix::fs::PermissionsExt;
        let work = git_fixture("home-read-failure");
        // A real stamp, established directly rather than through
        // `stamped_id` — `project_home` never writes one itself, so the
        // only way its read can fail here is a file that is already there
        // and already unreadable.
        let id_path = work.join(".git").join("spoolway-id");
        std::fs::write(&id_path, "abc123").unwrap();
        std::fs::set_permissions(&id_path, std::fs::Permissions::from_mode(0o000)).unwrap();

        let scratch_home = crate::scratch::root("mux-test-project-home-read-failure-home");
        let result = crate::platform::test_home::with_home(&scratch_home, || project_home(&work));

        // Restore before asserting, so a failed assertion still leaves this
        // test's own directory cleanup able to remove it.
        std::fs::set_permissions(&id_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        // Root runs (some CI sandboxes) ignore file permissions outright, so
        // this assertion only holds when the restriction actually bit.
        if unsafe { libc::geteuid() } != 0 {
            assert!(
                result.is_err(),
                "an unreadable stamp must not resolve to a basename-keyed home: {result:?}"
            );
        }
    }

    /// The label an earlier release gave its shared workspace. A workspace
    /// carrying it is how a task left there is recognised, so it must keep
    /// the spelling those releases used.
    #[test]
    fn the_retired_shared_workspace_keeps_its_old_label() {
        assert_eq!(DISPATCH_WORKSPACE_LABEL, "spoolway-dispatcher");
    }

    /// The call that binds a task's checkout to its project: `--cwd` is the
    /// dispatch checkout, never the task's own, because that is what herdr
    /// resolves the repository from — and `--path` is the task's checkout
    /// itself.
    #[test]
    fn worktree_open_binds_the_checkout_under_the_project_root() {
        assert_eq!(
            worktree_open_argv(
                "/home/dev/spoolway",
                "/home/dev/spoolway/.worktrees/demo",
                "spoolway/demo"
            ),
            vec![
                "worktree",
                "open",
                "--cwd",
                "/home/dev/spoolway",
                "--path",
                "/home/dev/spoolway/.worktrees/demo",
                "--label",
                "spoolway/demo",
                "--no-focus",
            ]
        );
    }

    /// Two lanes of the same step whose task ids share a tag (`names-a0` and
    /// `names-a1` both hash to `c9e…`), booting on their own threads under
    /// [`crate::dispatch::Dispatcher::start_lanes`], both reach
    /// [`Herdr::reserve_alias`]. This drives [`Herdr::reserve_alias_with`],
    /// the path `start_lane` takes, from two threads lined up on a
    /// [`std::sync::Barrier`]. The stand-in `agent list` waits for the other
    /// thread to arrive too, and counts how many are ever inside at once:
    /// with `alias_reservation` held that is one, and the wait times out;
    /// without it both are inside together and the test fails. The stand-in
    /// list is empty for both, as herdr's is before either agent has started,
    /// so the two names differ only because the first is held as pending.
    #[test]
    fn two_lanes_sharing_a_tag_booting_at_once_get_different_names() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = crate::scratch::root("mux-alias-reservation-race");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // The project home is `root` itself, so the alias file lands under
        // it, never the real `~/.spoolway`.
        let herdr = Herdr::new(&root, &root, &root);

        let lanes = [
            ("names-a0 · implement", "pane-a"),
            ("names-a1 · implement", "pane-b"),
        ];
        let barrier = std::sync::Barrier::new(lanes.len());
        let arrived = AtomicUsize::new(0);
        let inside = AtomicUsize::new(0);
        let most_inside = AtomicUsize::new(0);
        let aliases: Vec<String> = std::thread::scope(|scope| {
            lanes
                .iter()
                .map(|&(lane, pane)| {
                    let (herdr, barrier) = (&herdr, &barrier);
                    let (arrived, inside, most_inside) = (&arrived, &inside, &most_inside);
                    scope.spawn(move || {
                        barrier.wait();
                        herdr
                            .reserve_alias_with(lane, pane, || {
                                let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
                                most_inside.fetch_max(now, Ordering::SeqCst);
                                arrived.fetch_add(1, Ordering::SeqCst);
                                let deadline = Instant::now() + Duration::from_millis(200);
                                while arrived.load(Ordering::SeqCst) < 2
                                    && Instant::now() < deadline
                                {
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                                inside.fetch_sub(1, Ordering::SeqCst);
                                Ok(HashSet::new())
                            })
                            .unwrap()
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect()
        });

        assert_eq!(
            most_inside.load(Ordering::SeqCst),
            1,
            "the two reservations never overlapped — `alias_reservation` held them apart"
        );
        assert_ne!(
            aliases[0], aliases[1],
            "each lane got its own alias rather than colliding on the same one"
        );
        for (&(lane, pane), alias) in lanes.iter().zip(&aliases) {
            assert_eq!(
                crate::lane_alias::alias_for(&herdr.project_home, lane).unwrap(),
                Some(alias.clone()),
                "`{lane}`'s own record still resolves — the other lane's save did not clobber it"
            );
            assert_eq!(
                crate::lane_alias::lane_for(&herdr.project_home, alias, pane).unwrap(),
                Some(lane.to_string())
            );
        }
        assert!(herdr.project_home.starts_with(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Every worktree builds its own `target/debug`. A symlink into one
    /// directory shared by all lanes let the last build of a test binary win,
    /// so a lane could run another lane's code. A fresh worktree therefore
    /// has no `target/` at all, and nothing is created beside the worktree
    /// root.
    #[test]
    fn worktrees_cut_from_the_same_root_get_no_target_directory_and_share_nothing() {
        let root = crate::scratch::root("mux-private-target");
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "main"]);
        std::fs::write(root.join("README"), "seed").unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"seed\"\n").unwrap();
        run(&root, "git", &["add", "README", "Cargo.toml"]).unwrap();
        run(&root, "git", &["commit", "-q", "-m", "seed"]).unwrap();

        let worktrees_dir = root.join("worktrees");
        let one = worktrees_dir.join("task-one");
        let two = worktrees_dir.join("task-two");
        cut_worktree(&root, &one, "task/one", "main").unwrap();
        cut_worktree(&root, &two, "task/two", "main").unwrap();

        for worktree in [&one, &two] {
            assert!(
                std::fs::symlink_metadata(worktree.join("target").join("debug")).is_err(),
                "no `target/debug` link is made: {worktree:?}"
            );
        }
        assert!(
            !root.join(".cargo-target").exists(),
            "and no shared `.cargo-target` is created beside the worktree root"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    /// A cut whose `post-checkout` hook is stopped at its limit leaves nothing
    /// behind. git has already written the files and dropped its
    /// `initializing` lock by then, so a checkout left standing looks
    /// finished and the retry would run the step in it, hook unfinished.
    #[test]
    fn a_cut_whose_hook_is_stopped_leaves_no_worktree_or_branch() {
        use std::os::unix::fs::PermissionsExt;
        let work = crate::scratch::root("mux-cut-hook-stopped");
        std::fs::create_dir_all(&work).unwrap();
        crate::scratch::git_init(&work, &["-b", "main"]);
        run(
            &work,
            "git",
            &["commit", "--allow-empty", "-q", "-m", "seed"],
        )
        .unwrap();
        let hook = work.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nexec sleep 300\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = work.join("worktrees").join("task-new");

        let err = cut_worktree_within(&work, &path, "task/new", "main", Duration::from_secs(3))
            .unwrap_err();

        assert!(format!("{err:#}").contains("post-checkout"), "{err:#}");
        assert!(!path.exists(), "the half-set-up worktree was left standing");
        assert!(
            run(
                &work,
                "git",
                &["rev-parse", "--verify", "--quiet", "refs/heads/task/new"]
            )
            .is_err(),
            "the branch this cut made was left behind"
        );
        assert!(
            !run(&work, "git", &["worktree", "list"])
                .unwrap()
                .contains("task-new"),
            "git still lists the worktree"
        );
    }

    /// A stopped hook whose checkout cannot be removed is not left to be
    /// adopted: the error says what to run, and an entry git still lists is
    /// held under `initializing` again so the dispatcher treats it as
    /// unfinished. (Git may already have dropped the entry, leaving only the
    /// folder, which the next cut refuses to land in.) The hook makes the
    /// folder the checkout sits in read-only, so the checkout cannot be
    /// unlinked from it. Read-only directories inside the checkout no longer
    /// do this, because [`remove_worktree`] makes them writable first. A test
    /// running as root could delete it anyway, so it stops there.
    #[test]
    fn a_stopped_cut_that_cannot_be_removed_is_not_left_to_be_adopted() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid` reads the process's own id and has no failure.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let work = crate::scratch::root("mux-cut-hook-stuck");
        std::fs::create_dir_all(&work).unwrap();
        crate::scratch::git_init(&work, &["-b", "main"]);
        run(
            &work,
            "git",
            &["commit", "--allow-empty", "-q", "-m", "seed"],
        )
        .unwrap();
        let hook = work.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nchmod 555 ..\nexec sleep 300\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = work.join("worktrees").join("task-new");

        let err = cut_worktree_within(&work, &path, "task/new", "main", Duration::from_secs(5))
            .unwrap_err();

        let said = format!("{err:#}");
        assert!(said.contains("could not be removed"), "{said}");
        assert!(
            said.contains("chmod -R u+w") && said.contains("worktree prune"),
            "{said}"
        );
        assert!(path.exists(), "the premise: the removal failed");
        let listing = run(&work, "git", &["worktree", "list", "--porcelain"]).unwrap();
        assert!(
            !listing.contains("task-new") || listing.contains("locked initializing"),
            "git lists the leftover as a finished checkout: {listing}"
        );
        std::fs::set_permissions(
            path.parent().unwrap(),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }

    /// The command printed for a removal by hand quotes a path with a space,
    /// and works from anywhere on a folder that is already gone while git
    /// still lists the entry, locked as `initializing` or not.
    #[test]
    fn the_by_hand_removal_command_clears_what_is_left_whatever_half_it_is() {
        let said = remove_by_hand_command(Path::new("/my repo"), Path::new("/my repo/w t"));
        assert!(
            said.contains("'/my repo/w t'") && said.contains("-C '/my repo'"),
            "{said}"
        );

        for lock in [false, true] {
            let work = crate::scratch::root(&format!("mux-by-hand-{lock}"));
            std::fs::create_dir_all(&work).unwrap();
            crate::scratch::git_init(&work, &["-b", "main"]);
            run(
                &work,
                "git",
                &["commit", "--allow-empty", "-q", "-m", "seed"],
            )
            .unwrap();
            let path = work.join("worktrees").join("task new");
            cut_worktree(&work, &path, "task/new", "main").unwrap();
            if lock {
                run(
                    &work,
                    "git",
                    &[
                        "worktree",
                        "lock",
                        "--reason",
                        "initializing",
                        &path.display().to_string(),
                    ],
                )
                .unwrap();
            }
            std::fs::remove_dir_all(&path).unwrap();

            let command = remove_by_hand_command(&work, &path);
            let status = std::process::Command::new("sh")
                .args(["-c", &command])
                .current_dir(std::env::temp_dir())
                .status()
                .unwrap();

            assert!(status.success(), "{command}");
            assert!(
                !run(&work, "git", &["worktree", "list"])
                    .unwrap()
                    .contains("task new"),
                "git still lists the worktree after: {command}"
            );
        }
    }

    /// A step that leaves a read-only directory in the worktree, as a Go
    /// module cache does, no longer keeps the worktree from being removed.
    /// The walk that makes it writable does not follow a symlink, so a
    /// read-only directory outside the worktree keeps its mode.
    #[test]
    fn a_read_only_directory_in_a_worktree_is_removed_without_touching_a_link_target() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid` reads the process's own id and has no failure.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let work = crate::scratch::root("mux-remove-read-only");
        std::fs::create_dir_all(&work).unwrap();
        crate::scratch::git_init(&work, &["-b", "main"]);
        run(
            &work,
            "git",
            &["commit", "--allow-empty", "-q", "-m", "seed"],
        )
        .unwrap();
        let root = work.join("worktrees");
        let path = root.join("task-new");
        cut_worktree(&work, &path, "task/new", "main").unwrap();
        let outside = work.join("outside");
        std::fs::create_dir_all(outside.join("inner")).unwrap();
        std::fs::write(outside.join("inner/file"), "x").unwrap();
        std::fs::set_permissions(
            outside.join("inner"),
            std::fs::Permissions::from_mode(0o555),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, path.join("link")).unwrap();
        std::fs::create_dir_all(path.join("cache/deep")).unwrap();
        std::fs::write(path.join("cache/deep/file"), "x").unwrap();
        std::fs::set_permissions(
            path.join("cache/deep"),
            std::fs::Permissions::from_mode(0o555),
        )
        .unwrap();
        std::fs::set_permissions(path.join("cache"), std::fs::Permissions::from_mode(0o555))
            .unwrap();

        remove_worktree(&work, &root, &path).unwrap();

        assert!(!path.exists(), "the worktree was left on disk");
        let mode = std::fs::metadata(outside.join("inner"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o555, "a link target was made writable");
        std::fs::set_permissions(
            outside.join("inner"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }

    /// A base only `origin` has — the ordinary shape of a pending pull
    /// request's branch once cleanup deletes its local copy — is cut from
    /// directly, with no local branch of that name left behind: nothing here
    /// runs `git branch <base>` or `git checkout <base>`, only a `worktree
    /// add -b` naming `origin/<base>` as its start point.
    #[test]
    fn a_base_only_origin_has_is_cut_from_with_no_local_branch_left_behind() {
        let origin = crate::scratch::root("mux-cut-remote-only-origin");
        let work = crate::scratch::root("mux-cut-remote-only-work");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        run(&origin, "git", &["init", "-q", "--bare", "-b", "main"]).unwrap();
        crate::scratch::git_init(&work, &["-b", "main"]);
        run(&work, "git", &["config", "user.email", "t@example.com"]).unwrap();
        run(&work, "git", &["config", "user.name", "t"]).unwrap();
        std::fs::write(work.join("README"), "seed").unwrap();
        run(&work, "git", &["add", "README"]).unwrap();
        run(&work, "git", &["commit", "-q", "-m", "seed"]).unwrap();
        run(
            &work,
            "git",
            &["remote", "add", "origin", origin.to_str().unwrap()],
        )
        .unwrap();
        run(&work, "git", &["push", "-q", "origin", "main:main"]).unwrap();
        run(&origin, "git", &["branch", "task/remote-only", "main"]).unwrap();

        let path = work.join("worktrees").join("task-new");
        cut_worktree(&work, &path, "task/new", "task/remote-only").unwrap();

        assert!(path.join("README").is_file(), "the worktree was cut");
        assert!(
            run(
                &work,
                "git",
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "refs/heads/task/remote-only"
                ],
            )
            .is_err(),
            "no local branch was made for the remote-only base"
        );
        assert!(
            run(&path, "git", &["rev-parse", "--abbrev-ref", "task/new@{u}"]).is_err(),
            "cutting from origin/<base> must not set an upstream — a cut from \
             a local base never did, and a lane's own push must not be told \
             to push to the base instead of its own branch (review finding 3)"
        );

        std::fs::remove_dir_all(&origin).ok();
        std::fs::remove_dir_all(&work).ok();
    }

    /// A command that gives up at its deadline returns even when a
    /// descendant in a session of its own still holds the pipe that carries
    /// its stdout. The group sweep cannot reach that descendant, so a wait for
    /// the pipe to close would last as long as the descendant does.
    #[test]
    fn a_timed_out_command_does_not_wait_for_a_pipe_holder_outside_its_group() {
        if std::process::Command::new("setsid")
            .arg("true")
            .status()
            .is_err()
        {
            eprintln!("skipped: no setsid to put a descendant outside the group");
            return;
        }
        let work = crate::scratch::root("mux-git-within-pipe-holder");
        std::fs::create_dir_all(&work).unwrap();
        crate::scratch::git_init(&work, &["-b", "main"]);

        let started = Instant::now();
        let outcome = git_within(
            &work,
            &["-c", "alias.hold=!setsid sleep 20 & sleep 20", "hold"],
            Duration::from_millis(500),
            true,
        );

        assert!(matches!(outcome, GitWithin::TimedOut));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the stop waited for the stdout pipe's last holder: {:?}",
            started.elapsed()
        );
        std::fs::remove_dir_all(&work).ok();
    }

    /// The forge client is held to the same stop as git: a program that never
    /// ends is stopped at the deadline and reported as such, and one that
    /// ends keeps its stdout. Without the stop, a `gh` stuck on the network
    /// would hold a `queue add` for as long as it cared to.
    #[test]
    fn program_within_stops_a_program_that_outlives_its_deadline() {
        let work = crate::scratch::root("mux-program-within");
        std::fs::create_dir_all(&work).unwrap();

        let started = Instant::now();
        let outcome = program_within("sleep", &work, &["30"], Duration::from_millis(300));
        assert!(matches!(outcome, GitWithin::TimedOut));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the stop waited for the program: {:?}",
            started.elapsed()
        );

        let GitWithin::Finished {
            success, stdout, ..
        } = program_within("echo", &work, &["hi"], Duration::from_secs(5))
        else {
            panic!("echo ends on its own");
        };
        assert!(success);
        assert_eq!(String::from_utf8_lossy(&stdout).trim(), "hi");
        std::fs::remove_dir_all(&work).ok();
    }

    /// A base fetch that never finishes — here an ssh transport named by the
    /// person's own `core.sshCommand` that sits for half a minute — is given
    /// up on, and the cut falls through exactly as it does for a fetch that
    /// failed: `base` is named bare. The fetch is not allowed to hold the
    /// dispatcher's pass for as long as the transport cares to take.
    #[test]
    fn a_base_fetch_that_hangs_is_given_up_on_and_the_cut_names_the_base_bare() {
        use std::os::unix::fs::PermissionsExt;

        // `GIT_SSH_COMMAND` and `GIT_SSH` outrank `core.sshCommand`, so with
        // either set the fake transport below never runs and the fetch goes
        // to the real network instead. The variables cannot be removed here,
        // since the environment is shared with every concurrent test.
        for var in ["GIT_SSH_COMMAND", "GIT_SSH"] {
            if std::env::var_os(var).is_some() {
                eprintln!("skipped: {var} is set and outranks the core.sshCommand under test");
                return;
            }
        }

        let work = crate::scratch::root("mux-cut-hung-fetch-work");
        std::fs::create_dir_all(&work).unwrap();
        crate::scratch::git_init(&work, &["-b", "main"]);
        run(
            &work,
            "git",
            &[
                "remote",
                "add",
                "origin",
                "ssh://spoolway-test.invalid/nowhere.git",
            ],
        )
        .unwrap();

        let started = work.join("transport-started");
        let finished = work.join("transport-finished");
        let script = work.join("slow-ssh.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ntouch '{}'\nsleep 30\ntouch '{}'\n",
                started.display(),
                finished.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        run(
            &work,
            "git",
            &["config", "core.sshCommand", script.to_str().unwrap()],
        )
        .unwrap();

        let (got, timed_out) = resolve_cut_base_noting_timeout(&work, "task/remote-hung");

        assert!(
            started.exists(),
            "the fetch went through the person's own core.sshCommand"
        );
        assert!(
            !finished.exists(),
            "the fetch returned while the transport was still running, not after it"
        );
        assert_eq!(
            got, "task/remote-hung",
            "a fetch given up on leaves the base named bare, as a failed fetch does"
        );
        assert!(timed_out, "the stopped fetch is reported to the caller");
        let noted = recorded_fetch("task/remote-hung").expect("the stopped fetch was recorded");
        let problem = noted.expect("a stopped fetch is a failure");
        assert!(
            problem.contains("did not finish within 10s and was stopped"),
            "{}",
            problem.sentence()
        );

        std::fs::remove_dir_all(&work).ok();
    }

    /// The outcome a fetch of `base` left for the dispatcher, read without
    /// taking it: the dispatcher's own tests drain the shared list.
    fn recorded_fetch(base: &str) -> Option<Option<crate::problem_log::Problem>> {
        FETCHES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(base)
            .cloned()
    }

    /// A fetch that fails is recorded as `git.fetch-failed` for its base,
    /// with git's own message and what the cut falls back to. The next fetch
    /// of that base that works records no problem, which is what closes the
    /// condition. A checkout with no `origin` records nothing: every fetch
    /// there fails, and nobody could act on the line.
    #[test]
    fn a_failed_fetch_is_recorded_until_a_good_one_replaces_it() {
        let origin = crate::scratch::root("mux-fetch-record-origin");
        let work = crate::scratch::root("mux-fetch-record-work");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        run(&origin, "git", &["init", "-q", "--bare", "-b", "main"]).unwrap();
        crate::scratch::git_init(&work, &["-b", "main"]);

        assert!(!fetch_within(
            &work,
            "fetch-rec-none",
            Duration::from_secs(10)
        ));
        assert_eq!(
            recorded_fetch("fetch-rec-none"),
            None,
            "no origin, nothing to say"
        );

        let gone = origin.join("not-there.git");
        run(
            &work,
            "git",
            &["remote", "add", "origin", gone.to_str().unwrap()],
        )
        .unwrap();
        assert!(!fetch_within(
            &work,
            "fetch-rec-main",
            Duration::from_secs(10)
        ));
        let problem = recorded_fetch("fetch-rec-main")
            .expect("the failure was recorded")
            .expect("a failed fetch carries its problem");
        assert_eq!(problem.kind(), crate::problem_log::Kind::GitFetchFailed);
        assert_eq!(
            problem.fields(),
            [("base".to_string(), "fetch-rec-main".to_string())]
        );
        let sentence = problem.sentence();
        assert!(
            sentence.starts_with("`git fetch origin fetch-rec-main` failed: "),
            "{sentence}"
        );
        assert!(
            sentence.ends_with("; this checkout has no `fetch-rec-main` to cut from"),
            "{sentence}"
        );

        run(
            &work,
            "git",
            &["remote", "set-url", "origin", origin.to_str().unwrap()],
        )
        .unwrap();
        run(&work, "git", &["commit", "-q", "--allow-empty", "-m", "x"]).unwrap();
        run(
            &work,
            "git",
            &["push", "-q", "origin", "main:fetch-rec-main"],
        )
        .unwrap();
        assert!(!fetch_within(
            &work,
            "fetch-rec-main",
            Duration::from_secs(10)
        ));
        assert_eq!(
            recorded_fetch("fetch-rec-main"),
            Some(None),
            "a good fetch replaces the failure with none"
        );

        std::fs::remove_dir_all(&work).ok();
        std::fs::remove_dir_all(&origin).ok();
    }

    /// `origin` answering that it has no such branch is not a failed fetch: a
    /// base only this checkout has is cut from on every first cut, and the
    /// condition would open on the first and never close. A base the cut then
    /// cannot find anywhere is named in the sentence of a real failure, so the
    /// two stay apart.
    #[test]
    fn a_base_origin_does_not_have_is_not_a_failed_fetch() {
        let origin = crate::scratch::root("mux-fetch-lacks-origin");
        let work = crate::scratch::root("mux-fetch-lacks-work");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        run(&origin, "git", &["init", "-q", "--bare", "-b", "main"]).unwrap();
        crate::scratch::git_init(&work, &["-b", "main"]);
        run(
            &work,
            "git",
            &["remote", "add", "origin", origin.to_str().unwrap()],
        )
        .unwrap();

        assert!(!fetch_within(
            &work,
            "fetch-lacks-local-only",
            Duration::from_secs(10)
        ));
        assert_eq!(
            recorded_fetch("fetch-lacks-local-only"),
            Some(None),
            "origin answered, so there is nothing to open"
        );

        std::fs::remove_dir_all(&work).ok();
        std::fs::remove_dir_all(&origin).ok();
    }

    /// A task's own base is read from `origin` when `origin` has it, and from
    /// the local branch when `origin` is missing or lacks the base. The
    /// local `main` here is one commit ahead of `origin/main`, so the answer
    /// tells the two apart.
    #[test]
    fn a_task_base_follows_origin_and_falls_back_to_the_local_branch() {
        let origin = crate::scratch::root("mux-task-base-origin");
        let work = crate::scratch::root("mux-task-base-work");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        run(&origin, "git", &["init", "-q", "--bare", "-b", "main"]).unwrap();
        crate::scratch::git_init(&work, &["-b", "main"]);
        run(
            &work,
            "git",
            &["commit", "-q", "--allow-empty", "-m", "seed"],
        )
        .unwrap();

        assert_eq!(
            resolve_task_base(&work, "main"),
            "main",
            "no origin remote at all: the local branch"
        );

        run(
            &work,
            "git",
            &["remote", "add", "origin", origin.to_str().unwrap()],
        )
        .unwrap();
        assert_eq!(
            resolve_task_base(&work, "main"),
            "main",
            "origin lacks the base: the local branch"
        );

        run(&work, "git", &["push", "-q", "origin", "main:main"]).unwrap();
        run(
            &work,
            "git",
            &["commit", "-q", "--allow-empty", "-m", "unpushed"],
        )
        .unwrap();
        assert_eq!(resolve_task_base(&work, "main"), "origin/main");
        assert_eq!(
            resolve_cut_base(&work, "main"),
            "main",
            "a branch spoolway made keeps the local-first rule"
        );
        assert_eq!(
            resolve_cut_base(&work, "origin/main"),
            "origin/main",
            "a remote-tracking start point is taken as it is"
        );

        std::fs::remove_dir_all(&origin).ok();
        std::fs::remove_dir_all(&work).ok();
    }

    /// A fetch that fails leaves the `origin/<base>` an earlier fetch brought
    /// in, so an offline dispatcher still cuts from what `origin` last said
    /// and not from a local branch that may carry unpushed commits. Without
    /// that ref the local branch is the only answer left.
    #[test]
    fn a_failed_fetch_still_cuts_from_the_origin_ref_an_earlier_fetch_left() {
        let origin = crate::scratch::root("mux-task-base-offline-origin");
        let work = crate::scratch::root("mux-task-base-offline-work");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        run(&origin, "git", &["init", "-q", "--bare", "-b", "main"]).unwrap();
        crate::scratch::git_init(&work, &["-b", "main"]);
        run(
            &work,
            "git",
            &["commit", "-q", "--allow-empty", "-m", "seed"],
        )
        .unwrap();
        run(
            &work,
            "git",
            &["remote", "add", "origin", origin.to_str().unwrap()],
        )
        .unwrap();
        run(&work, "git", &["push", "-q", "origin", "main:main"]).unwrap();
        run(&work, "git", &["fetch", "-q", "origin"]).unwrap();
        run(
            &work,
            "git",
            &["commit", "-q", "--allow-empty", "-m", "unpushed"],
        )
        .unwrap();

        // `origin` now points at a repository that is not there, so the fetch
        // in `resolve_task_base` fails outright.
        let gone = origin.with_extension("gone");
        run(
            &work,
            "git",
            &["remote", "set-url", "origin", gone.to_str().unwrap()],
        )
        .unwrap();
        assert_eq!(
            resolve_task_base(&work, "main"),
            "origin/main",
            "the ref the earlier fetch left is used, not the local branch"
        );

        run(
            &work,
            "git",
            &["update-ref", "-d", "refs/remotes/origin/main"],
        )
        .unwrap();
        assert_eq!(
            resolve_task_base(&work, "main"),
            "main",
            "with no ref left, the local branch"
        );

        std::fs::remove_dir_all(&origin).ok();
        std::fs::remove_dir_all(&work).ok();
    }

    /// A cut that fails after its fetch was stopped says so, with the bound
    /// and the command to run; one whose fetch finished adds nothing, so an
    /// ordinary bad `base:` keeps the plain reason it always had.
    #[test]
    fn a_cut_failure_after_a_stopped_fetch_names_the_fetch() {
        let stopped = cut_failure("could not cut", "task/big", true);
        assert!(stopped.starts_with("could not cut; "), "{stopped}");
        assert!(stopped.contains("git fetch origin task/big"), "{stopped}");
        assert!(stopped.contains("10s"), "{stopped}");
        assert_eq!(
            cut_failure("could not cut", "task/big", false),
            "could not cut"
        );
    }
}
