//! The live board bare `spoolway` draws on its dispatch tab, which runs no
//! pass itself and draws what the dispatcher it started writes (see
//! [`Phase::Watching`]). `spoolway dispatch` prints a line per pass instead
//! of drawing a board of its own.
//!
//! A renderer, not a participant. Every frame is read from the same two sources
//! of truth a pass reconciles from — the task files and the live lane list —
//! plus the usage ledger for what the run has spent. It writes nothing and
//! decides nothing: the board and the plain run take exactly the same
//! decisions in the same order.
//!
//! Split across three files: this one holds the board's data model — the
//! `Board` and `Row` themselves, their state transitions and key handling,
//! and everything that reads task files, the lane list and the ledger into
//! rows. [`view`] holds the pure rendering that turns that data into
//! terminal output — the table, the task panel, the footer, the masthead —
//! and
//! nothing in it reads a task file or a lane list of its own.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};

use crate::graph::Graph;
use crate::pipeline::Pipelines;
use crate::problem_log::{Kind, Problem};
use crate::repo::Repo;

#[cfg(test)]
pub mod testutil;
mod view;

pub(crate) use view::human_secs;
pub use view::{banner, plain_table};

// Re-exported, not just imported: `screen::key_hint` reads the same dim and
// gutter the board paints its own key line with, rather than spelling either
// out a second time — see `screen::key_hint` — and bare `spoolway`'s tab strip
// the same bold the wordmark is drawn in — see `screen::shell::strip_lines`.
use view::{
    AMBER, Style, board_header, board_masthead, boxed, clamp_rows, config_notice, first_name,
    footer, greeting, greeting_screen, group_totals, jobs_row, pane_height, pane_width,
    pause_answers, pause_confirm_panel, restart_confirm_panel, resume_picker_panel,
    skip_hook_confirm_panel, spool_frame, table_laid_out, table_window, task_panel, tint_available,
    tip_row, unqueue_confirm_panel,
};
pub(crate) use view::{BOLD, DIM, GUTTER, MINT, PINK, RESET, TEAL, WHITE, strip_ansi};

/// The redraw rate every screen's own wait polls stdin at — the queue
/// screen and the dispatcher board, whose wait slices its whole
/// interval into stretches of this on every target. The board's wait also
/// watches the commands directory (see `crate::screen::DirWatch`), which
/// ends a slice early; it never lengthens one.
///
/// One second, not two, because it is also the rate the lockup's mark is
/// sampled at — see [`view::spool_frame`], which turns on every whole second. A
/// redraw slower than that turn would alias it: the screen would sample the
/// same phase every time and the mark would sit still while the run moved.
pub const POLL: Duration = Duration::from_secs(1);

/// How long the board keeps calling a task `Running` after its stage changes
/// with no lane up for it yet — the ordinary gap between `spoolway report`
/// writing the new stage and the dispatcher's next pass starting a lane
/// there. Past this, the row falls back to reading `Queued`, honestly.
///
/// Twenty seconds: two passes at the ten-second `dispatch.interval` a
/// project shipped with before this task removed it — the same figure
/// `crate::dispatch::PROBE_INTERVAL` fixes the poll rate at now, doubled. A
/// named constant of its own rather than the poll rate doubled at read time,
/// on purpose: the two agreeing today is a coincidence of the numbers this
/// task chose, not a fact about what this grace is for, so it must not start
/// moving with the poll rate if that ever changes.
pub(crate) const HANDOFF_GRACE: Duration = Duration::from_secs(20);

/// How often a live session's transcript may be re-read for the CTX column.
///
/// Ten times the redraw interval, because the two are paid for very
/// differently: a frame is a handful of small file reads, and a transcript is
/// the whole conversation, which runs to megabytes on a long session. The
/// figure is therefore up to this stale, which at a one-second redraw nobody
/// can see — a context window does not move fast enough for ten seconds to be
/// the difference between reading it and acting on it.
const CTX_REFRESH: Duration = Duration::from_secs(10);

/// The group a task with no `group:` falls into, and the one group whose
/// position is fixed rather than alphabetical. Never gets a band or a
/// closing total line — there is no group for the ledger to have grouped by.
const NO_GROUP: &str = "no group";

/// What one task is doing, reduced to the thing the board colors by.
#[derive(Clone, Copy, PartialEq)]
pub enum State {
    /// The task's own stage is `paused` — nothing else reaches this state
    /// any more. A person is the one thing between this task and the rest of
    /// its pipeline, and nothing went wrong: a gated step finished and is
    /// waiting to be let past. Next to `blocked` rather than inside it,
    /// since a paused step passed and a blocked one did not.
    Paused,
    /// The task's own stage is `hook_failed`: its issue-tracking hook failed
    /// on `queued`, `started` or `done`, and `r` runs that hook again. Apart
    /// from `Paused` so a task whose `done` hook failed never reads as
    /// finished work someone parked.
    HookFailed,
    /// Something is working the task right now: a live lane, or the run of a
    /// command step, which has no lane at all.
    Running,
    /// A live lane that has not answered the last reminder the dispatcher
    /// sent it, read off its record in `lanes.json` — see
    /// [`crate::dispatch::LaneRecord::silent_since`]. It carries no age: the
    /// STATE cell draws the word alone, so the column stays as wide as its
    /// longest word.
    ///
    /// The task has not moved: a silent lane is reminded again and never
    /// escalated, because a usage limit looks exactly like a dead lane. This
    /// row is the only notice a person gets of the dead kind, which nothing
    /// clears but a restart. It reads `Running` again once the lane writes a
    /// turn.
    Silent,
    /// The dispatcher has claimed a slot for the task and is booting its
    /// lane, which herdr does not list until the boot is well along — or is
    /// cutting a command step's worktree and starting its run, which may
    /// have no pane at all. Read off the dispatcher's boot mark, see
    /// [`crate::claim`]. The row names the step being started, which is not
    /// yet the task's own stage when it is coming off `queued`.
    Starting,
    /// A step whose agent has settled its turn, or whose command run has
    /// exited, while no dispatcher holds the lock — so nothing will route it
    /// until dispatching starts again. Only [`finish_settled`] reaches this
    /// state: with a dispatcher up, a finished step moves on within a pass
    /// and reads `Running` for that moment, exactly as it always has.
    Finished,
    /// At the pipeline's blocked step, carrying its reason.
    Blocked,
    /// On a stage this task's pipeline does not have, usually a hand edit
    /// of `stage:`. Not `Blocked`: that word is a stop a person clears with
    /// `[r]`, and nothing here offers the key.
    Unknown,
    /// A live lane's pane is holding a permission prompt — herdr's own
    /// read, off the lane list, fresh every redraw. The task's own stage has
    /// not moved and is not `paused`: this is a live turn waiting on a
    /// keystroke in its pane, not a stop, so nothing here is resumable.
    Prompt,
    /// In the queue, waiting for a slot or a dependency.
    Queued,
    /// On a `serial: true` command step another task's run still holds, with
    /// nothing of its own started yet. Apart from `Queued` because what it
    /// waits on is one named run, not a slot or a dependency — the NEXT
    /// column names that task.
    Waiting,
    /// The dispatcher starts nothing for the task, for one of two reasons.
    /// Its pipeline name is claimed by both a tracked and a private
    /// pipeline, or its `pipeline:` names one that no longer exists. Apart
    /// from `Unknown` because the NEXT column names the one fix, a command or
    /// a corrected `pipeline:`, and the task then keeps the steps it was
    /// queued with.
    Held,
    /// Archived — its pipeline finished and its file moved to the project's
    /// own `archive/`. Kept on the board, dimmed, for as long as its
    /// group still has a task in the queue: see [`rows_for_board`].
    Done,
}

/// What the run is doing at the moment a frame is drawn, which is the one
/// thing on the board that no task file records.
///
/// A board is only ever drawn one way now: bare `spoolway`'s dispatch tab,
/// via [`Board::hosted_frame`]. `spoolway dispatch` prints a line per pass
/// instead of drawing a board of its own, so the phases that once told a
/// live pass, a wait between passes and the last frame of a stopped run
/// apart are gone with it — `Watching` is what is left standing.
#[derive(Clone, Copy)]
pub enum Phase {
    /// A board no dispatcher is drawing: bare `spoolway`'s dispatch tab,
    /// which runs no pass of its own. `holder` is the pid holding the
    /// dispatch lock, if anything does, so the header names the process
    /// actually dispatching — the child the tab started — rather than the
    /// screen's own, and says `dispatcher stopped`, with no pid at all, when
    /// nothing is. `dispatching` is whether the tab has a child up, which is
    /// what its `enter` would ask how to stop rather than start.
    Watching {
        holder: Option<u32>,
        dispatching: bool,
    },
}

pub struct Row {
    pub id: String,
    /// The routine this task is a queued copy of, from its `routine:` —
    /// [`crate::task::Task::routine`]'s own answer. The board's TASK column
    /// draws it in place of [`Self::id`], whose `-N` only keeps two runs'
    /// files apart. `None` on a task queued any other way, on a copy whose
    /// line was edited away, and on every archived row — see [`done_rows`].
    pub routine: Option<String>,
    /// The group this task came from, verbatim. `None` is a task queued
    /// outside any group — see [`NO_GROUP`].
    pub group: Option<String>,
    /// This task's own issue URL, from its `url:` frontmatter. `key-in-names`
    /// owns setting it, off the tracker hook's answer, and stores it per task
    /// — there is no invariant that the tasks of a group all carry it or
    /// agree on it, only that the hook writes the same issue's url onto each
    /// task of a group it opens. `None` when this task has no `url:`. The
    /// board's group band takes the first row of the group that has one as
    /// its hyperlink target — see the `group_urls` map in [`view::table`].
    pub issue_url: Option<String>,
    /// The other group this row's own group stacks on, named on whichever
    /// row is that group's first task — the one whose `depends_on` crosses
    /// into another group's chain rather than staying inside its own. `None`
    /// on every other row, and on a group that stacks on nothing. The
    /// board's band reads the first `Some` any row of a group carries, the
    /// same way it already does for [`Self::issue_url`]'s `group_urls`.
    pub after: Option<String>,
    /// The step the STEP column names: the task's own stage, the step a boot
    /// mark names, or — on a row stopped on `paused` or an unstaffed
    /// `blocked` — the step the stop came from, read by [`origin_step`].
    /// STATE already says the row is paused or blocked, so this repeats it
    /// only where nothing records the step the stop came from: a task
    /// paused from the board before it started, or an old or hand-edited
    /// file. A task teardown held on its way out of `done` reads `blocked`.
    pub stage: String,
    /// How many times this task has arrived at the step [`Self::stage`] names —
    /// [`crate::task::Frontmatter::arrivals`]'s own entry for it,
    /// [`crate::task::Task::rounds_at`]'s own answer. Whichever route
    /// carried it there each time, and with no budget behind it: a step
    /// reached once is a bare id, since one visit is not yet worth a
    /// reader's notice, and every visit after that draws `↻ <n>` beside it.
    pub arrivals: u32,
    /// The pipeline this task resolves to, by name — what the `PIPELINE`
    /// column draws. A task with no `pipeline:` of its own names its
    /// project's configured default, exactly [`Pipelines::for_task`]'s own
    /// answer; an archived row whose named pipeline has since been deleted
    /// names it verbatim rather than erroring, since nothing here can
    /// resolve it any more.
    pub pipeline: String,
    pub state: State,
    /// How deep this task sits in the run — [`Graph::depth`] of its id. The
    /// first tier `Row::key` sorts a group's live rows by, once whether the
    /// row is done is settled: a dependency this deep below another belongs
    /// above it, whatever either one's state or pipeline says. Zero for an
    /// archived row — see [`done_rows`] — which never matters, since a done
    /// row's own tier already puts it last.
    pub depth: usize,
    /// Steps still ahead of this row in its own pipeline, mirroring
    /// [`crate::dispatch::Candidate::steps_left`] — the tier `Row::key` reads
    /// once two rows of a group tie on depth. Zero for an archived row.
    pub steps_left: i32,
    /// Tasks this one is holding up, transitively — [`Graph::dependents`] of
    /// its id. The last tie-break `Row::key` reads, most first, mirroring the
    /// dispatcher's own last candidate tier. Zero for an archived row.
    pub dependents: usize,
    /// How full the conversation this task's live lane is holding has got, as
    /// a percentage of its model's context window. The same reading
    /// an enabled `session_reuse_ctx` forks a fresh session on, so a row
    /// approaching that ceiling is a row about to lose its session.
    ///
    /// `None` wherever there is no honest answer: no live lane, a model whose
    /// window nothing resolves, or a session that has not taken a turn yet.
    pub ctx: Option<u64>,
    /// Output tokens the step it is on has produced. Read from the live lane's
    /// own transcript while there is one, and from the ledger once there is
    /// not: a step is banked when it settles, by which time the task has moved
    /// to the next one, so a running row asking the ledger would always read
    /// empty. Less whatever the session was already banked for, exactly as the
    /// COST beside it is — see [`live_spend`]. Output alone, of the four
    /// classes, for the reason the footer counts it — it tracks work done
    /// rather than context carried.
    pub out: Option<u64>,
    /// What the step this task is on has cost, read off the live lane's own
    /// transcript while there is one and from the ledger once there is not —
    /// the same two sources, in the same order, as the OUT beside it. The three
    /// figures on a row are then one story: this is what the conversation CTX
    /// measures has spent producing that OUT.
    ///
    /// The step, not the task. A task's whole bill is a different question, and
    /// `spoolway eval --by task` is the thing that answers it; carried here it
    /// meant a fresh session opened at a late step reported the spend of every
    /// session before it, on a row otherwise entirely about the new one.
    ///
    /// `None` where nothing that ran could be priced — a local worker's whole
    /// answer — or where the step has yet to spend anything at all.
    pub cost: Option<f64>,
    /// How long this task's lane has actually been busy: `now - launched_at`
    /// while a lane is live (the round in flight is presumed working, since
    /// nothing banked has settled it yet), and the ledger's summed `wall_s`
    /// — busy time only, banked as a delta the same way tokens are — at the
    /// step it is on once it is not live, every round of it, the same as OUT
    /// and COST. `None` where neither answers: no live lane and nothing
    /// banked. A [`State::Finished`] row holds the figure it read when the
    /// board first saw it finish instead — see [`finish_settled`].
    ///
    /// A stopped row reads the ledger at [`origin_step`] rather than
    /// `task.stage()`: `paused` is not a step any pipeline declares and so
    /// never has a line of its own, and no lane ran at an unstaffed
    /// `blocked` — the lane that stopped it banked under the step it actually
    /// ran. Idle, parked and permission-prompt time bank nothing, so this is
    /// why a paused row's own figures stop moving the moment it lands there
    /// — see gh-378 / issue #380.
    pub lane_time: Option<i64>,
    /// What happens to this task next: the step it goes to, or — when it is
    /// stuck — what has to happen before it goes anywhere.
    pub next: String,
    /// Whether the board's resume key does anything on this row: a gated
    /// pass or a block, both waiting on `spoolway resume`, with every
    /// dependency finished and no lane of the task's own
    /// still mid-turn. `false` everywhere else, including a row that merely
    /// looks parked — `queue list` and every other reader ignores it, so
    /// nothing but the board's own key handling ever asks.
    pub resumable: bool,
}

impl Row {
    /// What the board's TASK column draws: the [`Self::routine`] a queued
    /// copy was made from, and the id otherwise. Everything that acts on a
    /// row — the cursor, a key, a command — still goes by [`Self::id`].
    pub fn name(&self) -> &str {
        self.routine.as_deref().unwrap_or(&self.id)
    }

    /// Where this row sorts. Group first and always: the outer order is the
    /// group's name, so a group stays where a reader last found it rather than
    /// moving up the board as its tasks get into trouble.
    ///
    /// Inside a group the row is placed by where its task stands in the run,
    /// not by its state: whether it is done, then depth, then steps left on
    /// its own pipeline, then how many tasks it holds up (most first), then
    /// task id. A row's state changes far more often than its place in the
    /// run does, so keying on the run order rather than the state is what
    /// keeps a row still while its run does one thing — see the module-level
    /// mockup in `docs/dispatcher.md`. `Done` is the one exception: an
    /// archived row is history, so it always sorts last regardless of depth.
    fn key(&self) -> (u8, &str, bool, usize, i32, std::cmp::Reverse<usize>, &str) {
        let done = self.state == State::Done;
        match &self.group {
            Some(group) => (
                0,
                group.as_str(),
                done,
                self.depth,
                self.steps_left,
                std::cmp::Reverse(self.dependents),
                self.id.as_str(),
            ),
            None => (
                1,
                NO_GROUP,
                done,
                self.depth,
                self.steps_left,
                std::cmp::Reverse(self.dependents),
                self.id.as_str(),
            ),
        }
    }

    /// The group block this row belongs under — what its band names and its
    /// total line closes.
    fn group(&self) -> &str {
        self.group.as_deref().unwrap_or(NO_GROUP)
    }
}

/// The task a collapsed group's one row speaks for: its most urgent. A task
/// waiting on a person comes first, then one with a lane up, then the first
/// queued one. Rows of the same rank go by `group`'s own order, which is the
/// board's, so the row a person would have found first open is the one shown.
///
/// `Silent` and `Starting` rank with `Running`: each is a lane that is up,
/// only quiet or not yet talking, and the row says so in its own STATE. Every
/// other state still gives the group a lead, a live one before an archived
/// one, so a group whose tasks are all waiting, held or done still draws a
/// row with something in its cells. `None` only for an empty group.
fn lead_task<'r>(group: impl IntoIterator<Item = &'r Row>) -> Option<&'r Row> {
    let rank = |row: &Row| match row.state {
        State::Paused | State::Blocked | State::HookFailed | State::Prompt => 0,
        State::Running | State::Silent | State::Starting => 1,
        State::Queued => 2,
        State::Done => 4,
        State::Finished | State::Unknown | State::Waiting | State::Held => 3,
    };
    // `min_by_key` keeps the first of equal keys, which is the group's order.
    group.into_iter().min_by_key(|row| rank(row))
}

/// The board's memory between frames: what it last saw, so it can say what
/// changed, and whatever news the run handed it.
///
/// Held by the dispatch loop, which draws a frame before each pass and then
/// keeps drawing through the wait until the next one is due. There is no
/// separate process and no lock to poll — the thing rendering the run *is* the
/// run, so a frame is up exactly as long as the dispatcher is. The one
/// exception is bare `spoolway`'s dispatch tab, which holds a
/// [`Board::hosted`] of its own and reads the lock only to name who is
/// dispatching.
pub struct Board {
    /// The terminal, taken for as long as the board is up and given back on
    /// `Drop` — the cursor hidden and, on Unix, the tty deaf to whatever gets
    /// typed at it. Held here rather than beside it in the run loop so the
    /// two ways a run ends — the queue emptying and `ctrl-c` — both unwind
    /// through the same `Board` going out of scope and reach the same
    /// restore.
    _term: crate::platform::TermGuard,
    /// The task id the cursor sits on. Starts `None` only until the first
    /// reading lands, which lands it on the first row of the first group
    /// straight away rather than leaving a person's first `↑`/`↓` press go
    /// to discover that row — see [`Board::apply`]. By id rather than a
    /// plain row index, so a state change that resorts the board — a task
    /// passing its step, one landing on `paused` above it — never leaves the
    /// cursor pointing at a different task than the one a person last put it
    /// on. The same seeding re-lands it on the first row whenever the id it
    /// already holds falls out of a later reading's own rows entirely, such
    /// as a group finishing and taking the cursor's row with it — no key
    /// pressed. `None` again only once the board has nothing left to show at
    /// all.
    cursor: Option<String>,
    /// The groups `←` or `c` has collapsed into one row each, by name — see
    /// [`view::table_laid_out`]. A copy of `collapsed-groups.json` in the
    /// project home, read again with every new reading and written on every
    /// change — see [`crate::collapsed_groups`] — so a group stays collapsed
    /// through every reading and every restart, however its tasks move, until
    /// `→` or `c` expands it. The dispatcher also drops a group once its last
    /// task is archived. A group never expands by itself as a task pauses,
    /// which would move rows a person was not looking at. A cursor on one of these
    /// groups always names the group's first task — see
    /// [`Board::settle_cursor`].
    collapsed: BTreeSet<String>,
    /// Whether `d` has hidden the task panel, the slots row and the jobs
    /// row. A copy of `board-view.json` in the project home, read again with
    /// every new reading and written on every change — see
    /// [`crate::board_view`] — so the choice holds through every restart of
    /// bare `spoolway` and `spoolway dispatch` alike.
    hide_details: bool,
    /// What an `o`, `r`, `f` or `k` keypress is waiting on, if anything — see
    /// [`BoardMode`]. `Browsing` on every other key, including the plain
    /// cursor moves, which never open a panel at all.
    mode: BoardMode,
    /// The id of every row the last reading composed, in the order it
    /// composed them — the live queue and the archived rows beside it,
    /// exactly as [`paint`] laid them out, with each collapsed group's tasks
    /// standing as one stop, its first task — see [`cursor_stops`]. A full
    /// board draws only a window of these rows, but the list holds them all,
    /// so `↑`/`↓` walk rows scrolled out of view too and the window follows
    /// the cursor. A cursor move is a step through a list already in memory
    /// rather than a fresh read of every task file: the board reads keys
    /// while a pass is rewriting and archiving those very files, and a read
    /// caught mid-write used to lose the keypress outright. An `unqueue`
    /// works the list out again itself, over the rows that stay — see
    /// [`Board::on_key_unqueue_confirm`]. The cost is that the marker can
    /// sit for a reading or two on a row the queue has already moved — the
    /// next one to land puts it right, the same way [`Board::apply`] already
    /// re-seeds a cursor whose row has left the board.
    ///
    /// Empty until the first reading.
    drawn: Vec<String>,
    /// The last reading this board has folded into its own memory — compared
    /// by pointer against whatever [`Reader::latest`] or a synchronous
    /// [`build`] hands back, so [`Board::cursor`] and [`Board::drawn`] move
    /// forward exactly once per new reading, never once per frame — see
    /// [`Board::apply`]. `None` until the first.
    current: Option<Arc<Snapshot>>,
    /// The one reading a hosted frame no longer makes on the key thread
    /// itself — see [`Reader`]. `None` until the first hosted frame, which
    /// starts it — see [`Board::reader`]; a board whose own tests only ever call
    /// [`Board::frame`] never needs one at all, and never pays a thread for
    /// it.
    reader: Option<Reader<Snapshot>>,
    /// The first word of git's `user.name`, for the empty board's greeting —
    /// `None` until git has answered, then `Some(None)` when it had no name
    /// to give. Asked once per board and kept, so a changed name shows the
    /// next time the board opens. See [`Board::greeting_name`].
    name: Option<Option<String>>,
    /// Where the thread asking git for [`Board::name`] sends its answer.
    /// `None` until the first frame starts that thread, and again once the
    /// answer has been taken.
    name_rx: Option<mpsc::Receiver<Option<String>>>,
    /// The tips the dispatch tab's last row deals from, shuffled when the
    /// board opens. Kept here rather than made per frame, so the tip on
    /// screen and its 30-second clock carry from one redraw to the next —
    /// see [`crate::tips::Deck`].
    tips: crate::tips::Deck,
    /// [`Reader`]'s own memory, kept here instead for a board whose tests
    /// call [`Board::frame`] directly: one synchronous [`build`] per call,
    /// with nothing asynchronous to own a thread of its own.
    #[cfg(test)]
    memory: Memory,
}

impl Board {
    fn with_term(term: crate::platform::TermGuard) -> Board {
        Board {
            _term: term,
            cursor: None,
            collapsed: BTreeSet::new(),
            hide_details: false,
            mode: BoardMode::Browsing,
            drawn: Vec::new(),
            current: None,
            reader: None,
            name: None,
            name_rx: None,
            tips: crate::tips::Deck::for_board(),
            #[cfg(test)]
            memory: Memory::new(),
        }
    }

    /// A board whose terminal guard is inert — for tests, so parallel `Board`s
    /// do not take the process's real terminal raw and race on restore
    /// (finding 53).
    #[cfg(test)]
    pub fn for_test() -> Board {
        Board::with_term(crate::platform::TermGuard::inert())
    }

    /// A board drawn inside bare `spoolway`'s dispatch tab. Its guard is
    /// inert for the same reason [`Board::for_test`]'s is, from the other
    /// side: the screen already holds the terminal's one guard for every
    /// tab, and a second one restoring on this board's drop would hand the
    /// terminal back while the other tabs are still drawing on it.
    pub(crate) fn hosted() -> Board {
        Board::with_term(crate::platform::TermGuard::inert())
    }

    /// Whether no options menu, confirm panel or popup is open — the one
    /// state in which `←`, `→` and `q` belong to the screen around the board
    /// rather than to the menu, panel or popup, which reads every key until
    /// it is answered or closed.
    pub(crate) fn at_rest(&self) -> bool {
        matches!(self.mode, BoardMode::Browsing)
    }

    /// One frame for the dispatch tab: [`Board::frame`] under
    /// [`Phase::Watching`], naming whichever process holds the dispatch lock.
    /// A lock file that cannot be read reads as nobody holding it, since
    /// this must never name a live pid it did not see.
    ///
    /// Drawn inside an untitled box with the key line under it — see
    /// `paint` — so the tab reads like the three beside it.
    ///
    /// `popup` is the tab's own — a start gate, why its dispatcher ended, or
    /// where the reload `u` asked for has got to — drawn over the table the
    /// same way the board's confirm panels are. `tab_takes_enter` is the
    /// tab's half of whether the key line names `enter`: false while its
    /// popup reads keys or its dispatcher has already been asked to stop,
    /// when `enter` does nothing to the dispatcher — see
    /// [`Board::takes_enter`].
    /// The board's own panel wins while one is open: the tab opens no popup
    /// of its own until the board is at rest.
    ///
    /// The dispatch tab asks for this on the first frame each time it is
    /// entered. The board's very first one starts the reader, which reads
    /// once on this thread, so it draws a reading taken just now. Every
    /// entry after that draws the reading the reader last landed at once and
    /// asks for a fresh one without waiting for it. Waiting would hold the
    /// tab blank for a full reading, `herdr` call included. The fresh
    /// reading signals when it lands, and the tab redraws from it then — see
    /// [`Board::landed_signal`]. Until it does, the rows can be up to one
    /// reading old. A failed reading — the queue directory unreadable for
    /// an instant — leaves the one before it standing, and re-entry draws
    /// that one too. The failure happened before the tab was left,
    /// possibly minutes ago, and refusing to draw over it would hold the
    /// screen until the next reading lands, the very wait this skips. Only a failed reading
    /// on the board's very first entry is an error, since it has nothing
    /// before it but an empty board; the caller then leaves the last frame
    /// on screen exactly as it always has. Every other frame comes from
    /// [`Board::hosted_frame_from_memory`].
    pub(crate) fn hosted_frame(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        dispatching: bool,
        popup: Option<&[String]>,
        tab_takes_enter: bool,
    ) -> Result<String> {
        // A reader started by this very call has just read on this thread —
        // see [`Reader::start`] — so a second reading straight after it
        // would only read the same files again.
        let started_here = self.reader.is_none();
        let reader = self.reader(repo, pipelines);
        let snapshot = if started_here {
            reader.last_reading()?
        } else {
            reader.wake();
            reader.latest()
        };
        Ok(self.paint_from(
            repo,
            pipelines,
            dispatching,
            popup,
            tab_takes_enter,
            &snapshot,
        ))
    }

    /// [`Board::hosted_frame`], drawn from whatever reading [`Reader`] last
    /// landed instead of waiting for a new one, so it starts no process and
    /// reads no file. What a key and the dispatch tab's idle tick draw. It
    /// asks for no reading of its own — the caller wakes the reader through
    /// [`Board::wake_reader`] wherever it wants one, which a redraw for a
    /// reading that has just landed must not.
    pub(crate) fn hosted_frame_from_memory(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        dispatching: bool,
        popup: Option<&[String]>,
        tab_takes_enter: bool,
    ) -> String {
        let snapshot = self.reader(repo, pipelines).latest();
        self.paint_from(
            repo,
            pipelines,
            dispatching,
            popup,
            tab_takes_enter,
            &snapshot,
        )
    }

    /// Ask the reader for one more reading, without waiting for it. Every
    /// key on the dispatch tab asks, and so does its idle tick once a
    /// second; asks that arrive while a reading is running collapse into
    /// one more reading after it — see [`Reader::wake`]. Does nothing
    /// before the board's first hosted frame has started the reader.
    pub(crate) fn wake_reader(&self) {
        if let Some(reader) = &self.reader {
            reader.wake();
        }
    }

    /// Whether the reader has landed a reading this board has not drawn
    /// yet. The dispatch tab checks this between keys, so a reading a key
    /// asked for is drawn as soon as it lands rather than at the next tick.
    pub(crate) fn reading_landed(&self) -> bool {
        match (&self.reader, &self.current) {
            (Some(reader), Some(current)) => !Arc::ptr_eq(&reader.latest(), current),
            _ => false,
        }
    }

    /// The signal the board's reader sends when a reading lands, `None`
    /// before the first hosted frame has started it.
    pub(crate) fn landed_signal(&self) -> Option<Arc<crate::screen::Wake>> {
        self.reader.as_ref().and_then(Reader::landed_signal)
    }

    /// The board's [`Reader`], started on its first hosted frame rather than
    /// in a constructor, so a board whose own tests never host anything
    /// never pays for a thread. Starting it reads once on this thread — see
    /// [`Reader::start`] — so the very first frame is never drawn from an
    /// empty reading.
    fn reader(&mut self, repo: &Repo, pipelines: &Pipelines) -> &Reader<Snapshot> {
        self.reader
            .get_or_insert_with(|| Reader::for_board(repo.clone(), pipelines.clone()))
    }

    /// One hosted frame painted from `snapshot`, after folding it into the
    /// board's memory if it is new — see [`Board::apply`].
    fn paint_from(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        dispatching: bool,
        popup: Option<&[String]>,
        tab_takes_enter: bool,
        snapshot: &Arc<Snapshot>,
    ) -> String {
        self.apply(repo, snapshot);
        let name = self.greeting_name(repo);
        let tip = self.current_tip(repo);
        let frame = paint(
            repo,
            pipelines,
            dispatching,
            self.takes_enter(tab_takes_enter),
            snapshot,
            self.cursor.as_deref(),
            &self.collapsed,
            !self.hide_details,
            name.as_deref(),
            tip,
        );
        self.with_popup(frame, popup)
    }

    /// Whether `enter` would start or stop the dispatch tab's dispatcher:
    /// only with the board at rest and `tab_takes_enter`, the tab's own
    /// answer — see [`Board::hosted_frame`]. Under the board's own menu or
    /// panel `enter` answers that instead, and shell.rs hands `enter` to
    /// the tab only with the board at rest.
    fn takes_enter(&self, tab_takes_enter: bool) -> bool {
        self.at_rest() && tab_takes_enter
    }

    /// The tip the dispatch tab's last row shows, or `None` while
    /// `dispatch.tips` is off. Off, the deck is not asked either, so its
    /// clock does not run while nothing is drawn from it.
    fn current_tip(&mut self, repo: &Repo) -> Option<crate::tips::Tip<'static>> {
        if !repo.config.dispatch.tips {
            return None;
        }
        self.tips.current(Instant::now())
    }

    /// [`Board::name`], asked of git on a thread the first call starts and
    /// kept once it answers. Until then this is `None`, so the first frame
    /// draws the greeting without a name rather than waiting on a process;
    /// the idle redraw adds the name on a later frame. Under test the answer
    /// is awaited, so a frame built there never depends on thread timing.
    fn greeting_name(&mut self, repo: &Repo) -> Option<String> {
        self.greeting_name_waiting(repo, cfg!(test))
    }

    /// [`Board::greeting_name`], with whether to wait for git's answer chosen
    /// by the caller, so a test can run the path the screen takes.
    fn greeting_name_waiting(&mut self, repo: &Repo, wait: bool) -> Option<String> {
        if self.name.is_none() {
            let rx = self
                .name_rx
                .get_or_insert_with(|| ask_name(repo, git_first_name));
            let answer = if wait {
                rx.recv().ok()
            } else {
                rx.try_recv().ok()
            };
            if let Some(answer) = answer {
                self.name = Some(answer);
                self.name_rx = None;
            }
        }
        self.name.clone().flatten()
    }

    /// One frame, built whole before anything is written so a slow read never
    /// leaves a half-drawn board on screen.
    ///
    /// Only the tests below call this directly any more — production code
    /// always reaches [`Phase::Watching`] through [`Board::hosted_frame`] or
    /// [`Board::hosted_frame_from_memory`].
    /// Builds synchronously every call, against `phase`'s own `holder`
    /// rather than a real lock file, so a test can drive the "who is
    /// dispatching" display without needing one.
    #[cfg(test)]
    fn frame(&mut self, repo: &Repo, pipelines: &Pipelines, phase: Phase) -> Result<String> {
        self.frame_with(repo, pipelines, phase, None)
    }

    /// [`Board::frame`], with `popup` drawn over it wherever the board has
    /// no panel of its own open — see [`Board::hosted_frame`].
    #[cfg(test)]
    fn frame_with(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        phase: Phase,
        popup: Option<&[String]>,
    ) -> Result<String> {
        let Phase::Watching {
            holder,
            dispatching,
        } = phase;
        let snapshot = Arc::new(build(repo, pipelines, holder, &mut self.memory)?);
        self.apply(repo, &snapshot);
        let name = self.greeting_name(repo);
        let tip = self.current_tip(repo);
        let frame = paint(
            repo,
            pipelines,
            dispatching,
            self.takes_enter(true),
            &snapshot,
            self.cursor.as_deref(),
            &self.collapsed,
            !self.hide_details,
            name.as_deref(),
            tip,
        );
        Ok(self.with_popup(frame, popup))
    }

    /// Folds a new reading into the board's own memory — the cursor and
    /// [`Board::drawn`] — exactly once per reading, never once per frame: a
    /// second call with the very same [`Snapshot`] a key just redrew from is
    /// a no-op, compared by pointer rather than by content, since two
    /// readings over an unchanged queue are allowed to agree down to the
    /// byte without this treating them as the same one.
    fn apply(&mut self, repo: &Repo, snapshot: &Arc<Snapshot>) {
        if self
            .current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, snapshot))
        {
            return;
        }
        // The file is the truth, so a group another board collapsed, or the
        // dispatcher dropped on finishing, shows on this reading too.
        self.collapsed = crate::collapsed_groups::load(repo);
        // The same for the details, which the other of bare `spoolway` and
        // `spoolway dispatch` may have hidden or shown since.
        self.hide_details = crate::board_view::load(repo).hide_details;
        // Lands the cursor on the first row of the first group before the
        // very first reading this board ever draws is shown, rather than
        // leaving a person's first `↑`/`↓` press go to discover it — see
        // [`Board::cursor`]'s own doc comment. Re-seeded, not just seeded
        // once, because a group finishing can carry the row the cursor
        // named off the table between two readings with no key pressed —
        // the same "gone id" case `shift_cursor` already treats as no
        // cursor at all.
        let cursor_still_shown = self
            .cursor
            .as_deref()
            .is_some_and(|id| snapshot.rows.iter().any(|row| row.id == id));
        if !cursor_still_shown {
            self.cursor = snapshot.rows.first().map(|row| row.id.clone());
        }
        self.current = Some(Arc::clone(snapshot));
        self.settle_cursor();
    }

    /// Puts [`Board::drawn`] and the cursor right for [`Board::collapsed`]
    /// over the last reading, after a new reading or a group collapsing or
    /// expanding. A collapsed group is one stop for `↑`/`↓`, named by its
    /// first task, so a cursor on any of its tasks moves onto that one: left
    /// on a task the group hides, `↓` would not find it among the stops and
    /// would send the cursor back to the board's first row instead.
    fn settle_cursor(&mut self) {
        let Some(snapshot) = self.current.as_ref() else {
            return;
        };
        self.cursor = self
            .cursor
            .take()
            .map(|id| stop_of(&snapshot.rows, &self.collapsed, id));
        // What `↑`/`↓` will walk until the next reading replaces it — see
        // [`Board::drawn`].
        self.drawn = cursor_stops(&snapshot.rows, &self.collapsed);
    }

    /// The task `o` and `f` act on: the cursor's, or `None` while the cursor
    /// is on a collapsed group's row, which draws no task of its own — the
    /// same reading [`paint`] draws the key line from, so `f` does nothing
    /// there, as the key line says. `o` opens the group's own menu there
    /// instead — see [`Board::open_group_options`].
    fn selected(&self) -> Option<String> {
        let id = self.cursor.clone()?;
        let hidden = self
            .current
            .as_ref()
            .is_some_and(|snapshot| on_collapsed_row(&snapshot.rows, &self.collapsed, &id));
        (!hidden).then_some(id)
    }

    /// The task `r` and `k` act on: the cursor's, or on a collapsed group's
    /// row the task that row speaks for — see [`folded_lead`] — so either key
    /// acts on the task whose NEXT names it. Worked out over the last reading
    /// when the key is pressed, never kept from an earlier one: that reading
    /// is the one the row on screen was drawn from, and a lead remembered from
    /// before it could resume or skip a task the row no longer names.
    fn acted_on(&self) -> Option<String> {
        let id = self.cursor.as_deref()?;
        let lead = self
            .current
            .as_ref()
            .and_then(|snapshot| folded_lead(&snapshot.rows, &self.collapsed, id));
        Some(lead.map_or(id, |row| row.id.as_str()).to_string())
    }

    /// `←`: collapse the cursor's group into one row, with the cursor on it.
    /// A no-op on the `no group` block, which has no band to fold into, and
    /// on a row already collapsed.
    fn collapse_cursor_group(&mut self, repo: &Repo) {
        let Some(group) = self.cursor_group() else {
            return;
        };
        if group != NO_GROUP {
            self.change_collapsed(repo, |groups| {
                groups.insert(group.clone());
            });
            self.settle_cursor();
        }
    }

    /// Changes the collapsed groups through [`crate::collapsed_groups::update`],
    /// which reads the file again first, and keeps the result as
    /// [`Board::collapsed`]. A file that cannot be written changes nothing:
    /// every new reading reloads the file, so a change kept in memory alone
    /// would unfold again at the next one.
    fn change_collapsed(&mut self, repo: &Repo, change: impl FnOnce(&mut BTreeSet<String>)) {
        if let Ok(groups) = crate::collapsed_groups::update(repo, change) {
            self.collapsed = groups;
        }
    }

    /// `→`: expand the cursor's collapsed group again, with the cursor on its
    /// first task. A no-op on a task row, whose group is open already.
    fn expand_cursor_group(&mut self, repo: &Repo) {
        let Some(group) = self.cursor_group() else {
            return;
        };
        if self.collapsed.contains(&group) {
            self.change_collapsed(repo, |groups| {
                groups.remove(&group);
            });
            if let Some(snapshot) = self.current.as_ref() {
                self.cursor = first_of_group(&snapshot.rows, &group);
            }
            self.settle_cursor();
        }
    }

    /// `c`: collapse every named group on the board into one row each, or
    /// expand every group when [`groups_folded`] finds them all collapsed
    /// already. One action rather than a mode: a group that reaches the board
    /// afterwards arrives expanded. Expanding forgets every collapsed group,
    /// on the board or not, so none folds again by itself later. A cursor on
    /// a task row moves onto its own group's collapsed row, which
    /// [`Board::settle_cursor`] sees to: left on a row the table no longer
    /// draws, it would mark nothing. A no-op on a board with no named group.
    fn toggle_all_groups(&mut self, repo: &Repo) {
        let Some(snapshot) = self.current.as_ref() else {
            return;
        };
        match groups_folded(&snapshot.rows, &self.collapsed) {
            None => return,
            Some(true) => self.change_collapsed(repo, BTreeSet::clear),
            Some(false) => {
                let named = snapshot.rows.iter().map(Row::group);
                let named = named.filter(|group| *group != NO_GROUP);
                let named: Vec<String> = named.map(str::to_string).collect();
                self.change_collapsed(repo, |groups| groups.extend(named.iter().cloned()));
            }
        }
        self.settle_cursor();
    }

    /// `d`: hide the task panel, the slots row and the jobs row, or show
    /// them again — whichever the key line offered, since it was drawn from
    /// this board's own [`Board::hide_details`]. The press sets that value in
    /// the file rather than flipping what the file holds: a change the other
    /// board made since this one last read would otherwise be undone, and
    /// `[d] hide details` would show the details. Written through
    /// [`crate::board_view::update`], which reads the file again first, so a
    /// press that asks for what the file already holds writes nothing. A
    /// file that cannot be written changes nothing, as every new reading
    /// reloads it. A no-op on the empty board, which draws none of the three
    /// and no `d` pair.
    fn toggle_details(&mut self, repo: &Repo) {
        if self
            .current
            .as_ref()
            .is_none_or(|snapshot| snapshot.rows.is_empty())
        {
            return;
        }
        let hide = !self.hide_details;
        let set = |view: &mut crate::board_view::BoardView| view.hide_details = hide;
        if let Ok(view) = crate::board_view::update(repo, set) {
            self.hide_details = view.hide_details;
        }
    }

    /// The group of the cursor's task in the last reading, `None` with no
    /// cursor or with the task gone from it.
    fn cursor_group(&self) -> Option<String> {
        let snapshot = self.current.as_ref()?;
        let id = self.cursor.as_deref()?;
        let row = snapshot.rows.iter().find(|row| row.id == id)?;
        Some(row.group().to_string())
    }

    /// Whether the frame on screen offers `[u] update config` — the same
    /// [`update_hint`] [`paint`] drew that frame's key line with, asked of
    /// [`Board::current`], the reading it was drawn from. The dispatch tab
    /// reads `u` only while this holds, so the key never acts on a reading
    /// newer or older than the one a person is looking at. `false` before
    /// the first reading, when nothing has been drawn.
    pub(crate) fn offers_update(&self) -> bool {
        self.current.as_ref().is_some_and(|snapshot| {
            // `dispatching` plays no part in the `u` pair: it is drawn for a
            // dispatcher started in a terminal as much as for the tab's own.
            let phase = Phase::Watching {
                holder: snapshot.holder,
                dispatching: false,
            };
            !update_hint(phase, &snapshot.waiting).is_empty()
        })
    }

    /// The panel a frame drawn now with `popup` has over it: the board's own
    /// menu or panel while one is open, `popup` otherwise. The one rule
    /// [`Board::with_popup`] lays a panel down by, and the one the dispatch
    /// tab dims its strip by, so the strip is never dim over a bright board
    /// or bright over a dim one.
    pub(crate) fn panel_over(&self, popup: Option<&[String]>) -> Option<Vec<String>> {
        self.mode.panel().or_else(|| popup.map(<[String]>::to_vec))
    }

    /// `frame`, with [`Board::panel_over`] drawn over it and everything
    /// around it dim — see [`Board::hosted_frame`] and
    /// [`crate::screen::dim`].
    fn with_popup(&self, frame: String, popup: Option<&[String]>) -> String {
        match self.panel_over(popup) {
            Some(panel) => {
                // `overlay` lines a panel up by the columns a reader sees,
                // but the rows under it are padded below through `pad_to`
                // and measured by their characters, and both count an
                // escape byte as a column exactly like a visible one. This
                // board's rows carry colour throughout — the state dot, the
                // dimmed footer, the key hint — so a coloured row would pad
                // short of a plain one, with too few columns for the panel
                // to land on. So the frame under a panel loses its colour
                // for the frame this draws — [`strip_ansi`] — and is drawn
                // dim instead once it is padded, with the panel the only
                // bright thing on it. It gets its colour back the moment the
                // panel closes and the next frame is read fresh.
                //
                // Also opens on a blank spacer line, and has other blank
                // rows through the task panel and the rule below it — a row
                // `overlay` cannot write into at all, since it only ever
                // replaces characters a row already has. Padding every row
                // out to the widest one first, never shorter than
                // `pane_width()`, gives every row the same floor to write
                // onto and never truncates anything that already reached it.
                let mut stripped: Vec<String> = frame.lines().map(strip_ansi).collect();
                // Hosted, the rows under the box's bottom border are the
                // key line — see `paint` — one row or several, as
                // `hosted_keys` wrapped it, and a panel lands on the box,
                // never on the key line: padded to one width with the box,
                // a key line wider than the terminal would widen every row
                // of the box past the terminal's last column along with it.
                let mut keys = match crate::screen::shell::hosted() {
                    Some(_) => {
                        let bottom = stripped
                            .iter()
                            .rposition(|line| line.starts_with(crate::screen::corner::BOTTOM_LEFT));
                        stripped.split_off(bottom.map_or(stripped.len(), |at| at + 1))
                    }
                    None => Vec::new(),
                };
                let width = stripped
                    .iter()
                    .map(|line| line.chars().count())
                    .max()
                    .unwrap_or(0)
                    .max(pane_width());
                let mut lines: Vec<String> = stripped
                    .iter()
                    .map(|line| crate::screen::pad_to(line, width))
                    .collect();
                // `overlay` only writes into rows the frame already has,
                // so a panel taller than the frame under it — the
                // dispatch tab's warnings over an empty queue — would
                // lose its bottom rows, key line and all. Blank rows
                // under the frame give it somewhere to land, with one
                // row above and below it to spare.
                while lines.len() < panel.len() + 2 {
                    lines.push(" ".repeat(width));
                }
                // Dimmed after `pad_to`, which would count the codes as
                // columns, and before `overlay`, which closes the dim where
                // the panel starts. The key line is dimmed where it stands
                // and never padded, so it is no wider than it was.
                crate::screen::dim(&mut lines);
                crate::screen::overlay(&mut lines, &panel);
                crate::screen::dim(&mut keys);
                lines.extend(keys);
                lines.join("\n")
            }
            None => frame,
        }
    }

    /// Apply one key read while the board is up.
    ///
    /// Browsing, `↑`/`↓` move the cursor, and `o` opens the options menu of
    /// the row it sits on — see [`Board::open_options`]. The menu lists only
    /// what that row can do right now, in a fixed order: `open task` opens
    /// its task file, `open plan` opens the page its `plan:` names, `pause`
    /// pauses it, `focus` brings the pane of the step it is running forward,
    /// maximized, `restart` restarts its step from scratch, or `unqueue`
    /// sends it back to pending with every still-queued task that depends
    /// on it. Two row actions keep a key of their own. `r` opens a picker of
    /// the cursor's task's steps if its own resume key is live — see
    /// [`Board::resume_cursor`]. `k`, on a `hook_failed` row alone, opens a
    /// panel to skip the hook that stopped it — see
    /// [`Board::begin_skip_hook`]. On a collapsed group's row, `r` and `k`
    /// act on the task that row speaks for — see [`Board::acted_on`] — and
    /// `o` opens the group's own menu — see [`Board::open_group_options`].
    /// The run as a whole is stopped from the dispatch tab's own `enter`,
    /// not from here. An action opens a confirm
    /// panel first wherever what it is about to do is not free to undo —
    /// `unqueue`, `restart` and `k` open one unconditionally, since writing a
    /// task back to pending, throwing a conversation or a command's run away
    /// and archiving a task past its hook are exactly that — see
    /// [`BoardMode`]. With a menu
    /// or panel already open every other key is read by it instead. One
    /// with two or more answers lists them: `↑` and `↓` move its own cursor
    /// rather than the board's, and `enter` runs the answer under it. A
    /// panel with one answer lists none, and `enter` runs that answer. `esc`
    /// closes either with nothing changed. No letter answers one — the letter that opened it, a
    /// `q`, or any other key it does not read is ignored, the same as it is
    /// while browsing. A pause panel's second answer leaves every named abort
    /// running and schedules its task's `gate_at` on the step it is on
    /// instead. A refused open's or focus's popup has no answers and closes
    /// on `enter` alone.
    ///
    /// Reads the queue fresh rather than trusting the last frame drawn: a key
    /// can land in the gap between two redraws, and moving the cursor — or
    /// acting on a row order that has since changed — would pick the wrong
    /// task.
    pub(crate) fn on_key(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        key: crate::screen::Key,
    ) -> Result<()> {
        // Taken rather than borrowed: every arm below either answers the
        // panel this was and moves on, or hands a fresh one straight back —
        // `BoardMode` holds no lock a mutable borrow would fight, so this is
        // only about letting each arm build its own replacement without
        // fighting the borrow checker over `self.mode` at the same time.
        match std::mem::take(&mut self.mode) {
            BoardMode::Browsing => self.on_key_browsing(repo, pipelines, key)?,
            BoardMode::Options(menu) => self.on_key_options(repo, pipelines, menu, key)?,
            BoardMode::ConfirmPause(confirm) => self.on_key_pause_confirm(repo, confirm, key)?,
            BoardMode::ResumePicker(picker) => {
                self.on_key_resume_picker(repo, pipelines, picker, key)?
            }
            BoardMode::ConfirmUnqueue(confirm) => {
                self.on_key_unqueue_confirm(repo, pipelines, confirm, key)?
            }
            BoardMode::ConfirmRestart(confirm) => {
                self.on_key_restart_confirm(repo, pipelines, confirm, key)?
            }
            BoardMode::ConfirmSkipHook(confirm) => {
                self.on_key_skip_hook_confirm(repo, pipelines, confirm, key)?
            }
            // `enter` closes it, and nothing else does, the same as the
            // pending screen's: a key meant for the board under it cannot
            // slip past a refusal not yet read.
            BoardMode::Outcome(notice) => {
                if key != crate::screen::Key::Enter {
                    self.mode = BoardMode::Outcome(notice);
                }
            }
        }
        Ok(())
    }

    /// [`Board::on_key`] for the dispatch tab, under the loading spool in
    /// [`crate::screen::spool`] whenever the key does work — see
    /// [`Board::key_works`]. A key that does none runs as it is, so it can
    /// never show the spool or have the keys typed after it thrown away.
    pub(crate) fn on_key_under_spool(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        key: crate::screen::Key,
        writer: &mut crate::screen::frame_writer::FrameWriter,
        out: &mut (impl std::io::Write + Send),
        input: &mut impl crate::screen::PollableRead,
    ) -> Result<()> {
        if !self.key_works(key) {
            return self.on_key(repo, pipelines, key);
        }
        crate::screen::spool::under_spool(writer, out, input, || self.on_key(repo, pipelines, key))
    }

    /// Whether [`Board::on_key`] does work on `key` in the mode the board is
    /// in now: reads the queue, asks the multiplexer, writes a task, or opens
    /// an editor or a browser. Browsing, that is `o`, `r`, `f` and `k`. In a menu,
    /// picker or confirm panel it is `enter`, which runs the answer under the
    /// cursor. Every other key only moves a cursor or closes what is open, and
    /// a refusal's popup does nothing on `enter` but close.
    fn key_works(&self, key: crate::screen::Key) -> bool {
        use crate::screen::Key;
        match &self.mode {
            BoardMode::Browsing => matches!(key, Key::Char('o' | 'r' | 'f' | 'k')),
            BoardMode::Outcome(_) => false,
            BoardMode::Options(_)
            | BoardMode::ConfirmPause(_)
            | BoardMode::ResumePicker(_)
            | BoardMode::ConfirmUnqueue(_)
            | BoardMode::ConfirmRestart(_)
            | BoardMode::ConfirmSkipHook(_) => key == Key::Enter,
        }
    }

    fn on_key_browsing(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        key: crate::screen::Key,
    ) -> Result<()> {
        use crate::screen::Key;
        match key {
            // Off the last frame's own rows, with no read of any task file
            // behind it — see [`Board::drawn`]. An arrow is the one key that
            // cannot fail, whatever a pass is doing to the queue right now.
            Key::Up => self.cursor = shift_cursor(&self.drawn, self.cursor.as_deref(), -1),
            Key::Down => self.cursor = shift_cursor(&self.drawn, self.cursor.as_deref(), 1),
            Key::Left => self.collapse_cursor_group(repo),
            Key::Right => self.expand_cursor_group(repo),
            Key::Char('c') => self.toggle_all_groups(repo),
            Key::Char('d') => self.toggle_details(repo),
            Key::Char('o') => self.open_options(repo, pipelines)?,
            Key::Char('r') => self.resume_cursor(repo, pipelines)?,
            Key::Char('f') => self.focus_cursor(repo, pipelines)?,
            Key::Char('k') => self.begin_skip_hook(repo, pipelines)?,
            _ => {}
        }
        Ok(())
    }

    /// `o`: open [`BoardMode::Options`] on the cursor's row, titled with its
    /// task's name and listing only the [`RowAction`]s that row can take now
    /// — see [`row_actions`]. A no-op with no cursor. A cursor on a task
    /// neither the queue nor the archive has still opens the menu, with
    /// nothing in it: `o` always answers with a popup, so a press never
    /// seems lost. A collapsed group's row opens the group's menu instead —
    /// see [`Board::open_group_options`].
    fn open_options(&mut self, repo: &Repo, pipelines: &Pipelines) -> Result<()> {
        if self.open_group_options(repo) {
            return Ok(());
        }
        let Some(id) = self.selected() else {
            return Ok(());
        };
        let items = row_actions(repo, pipelines, &id, &*crate::mux::backend(repo)?)?;
        // A task neither the queue nor the archive has still opens the
        // menu, so its title falls back to the id the cursor carries.
        let name = repo
            .task(&id)
            .map_or_else(|_| id.clone(), |task| task.display_name().to_string());
        self.mode = BoardMode::Options(OptionsMenu {
            id,
            name,
            items,
            cursor: 0,
            group: None,
        });
        Ok(())
    }

    /// `o` on a collapsed group's row: open [`BoardMode::Options`] titled
    /// with the group, holding `open plan` alone, while any of its tasks
    /// names a plan — see [`group_plans`], read off the task files now. A
    /// group whose tasks name none opens nothing, as its key line draws no
    /// `[o] group options`. Whether the cursor was on a collapsed row at all,
    /// so [`Board::open_options`] knows to leave the key there either way.
    fn open_group_options(&mut self, repo: &Repo) -> bool {
        let (Some(snapshot), Some(id)) = (self.current.as_ref(), self.cursor.as_deref()) else {
            return false;
        };
        let Some((group, members)) = folded_group(&snapshot.rows, &self.collapsed, id) else {
            return false;
        };
        if group_plans(repo, members.iter().map(|row| row.id.as_str())).is_empty() {
            return true;
        }
        self.mode = BoardMode::Options(OptionsMenu {
            id: id.to_string(),
            name: group.to_string(),
            items: vec![RowAction::OpenPlan],
            cursor: 0,
            group: Some(group.to_string()),
        });
        true
    }

    /// The group menu's `open plan`: open every distinct plan `group`'s tasks
    /// name, in the board's order — see [`group_plans`] — each read again
    /// here rather than trusted from when the menu opened, so a group that
    /// has lost every `plan:` since gets nothing done. The tasks are the
    /// group's in the last reading. A page that does not open comes back as
    /// the popup [`BoardMode::Outcome`] draws, for the reason [`open_task`]
    /// gives — see [`crate::commands::pending::open_plans`].
    fn open_group_plans(&self, repo: &Repo, group: &str) -> Option<crate::screen::Notice> {
        let snapshot = self.current.as_ref()?;
        let ids = snapshot.rows.iter().filter(|row| row.group() == group);
        let plans = group_plans(repo, ids.map(|row| row.id.as_str()));
        crate::commands::pending::open_plans(&plans)
    }

    /// `f`: bring the cursor's task's pane forward — see [`focus_step`]. A
    /// no-op with no cursor, and with no pane to find, which a row the
    /// footer drew `[f] focus` for may have lost since the last reading.
    fn focus_cursor(&mut self, repo: &Repo, pipelines: &Pipelines) -> Result<()> {
        let Some(id) = self.selected() else {
            return Ok(());
        };
        let mux = crate::mux::backend(repo)?;
        if let Some(notice) = focus_step(repo, pipelines, &id, &*mux) {
            self.mode = BoardMode::Outcome(notice);
        }
        Ok(())
    }

    fn on_key_options(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        mut menu: OptionsMenu,
        key: crate::screen::Key,
    ) -> Result<()> {
        use crate::screen::Key;
        match key {
            // Nothing was touched while the menu was open.
            Key::Esc => {}
            // The item runs its action on the task the menu was opened on,
            // not wherever the cursor is now: a reading that drops the row
            // re-seeds the cursor while the menu is up. Each action
            // asks its own check again, so a row that changed state since
            // the menu opened gets nothing done to it.
            Key::Enter => match menu.items.get(menu.cursor) {
                Some(RowAction::Open) => {
                    if let Some(notice) = open_task(repo, &menu.id) {
                        self.mode = BoardMode::Outcome(notice);
                    }
                }
                Some(RowAction::OpenPlan) => {
                    let notice = match &menu.group {
                        Some(group) => self.open_group_plans(repo, group),
                        None => open_plan(repo, &menu.id),
                    };
                    if let Some(notice) = notice {
                        self.mode = BoardMode::Outcome(notice);
                    }
                }
                Some(RowAction::Pause) => self.begin_pause(repo, pipelines, menu.id)?,
                Some(RowAction::Restart) => self.begin_restart(repo, pipelines, menu.id)?,
                Some(RowAction::Unqueue) => self.begin_unqueue(repo, pipelines, menu.id)?,
                // An empty menu offers nothing to confirm; it stays open
                // until `esc`, as its key row says.
                None => self.mode = BoardMode::Options(menu),
            },
            _ => {
                menu.cursor = crate::screen::move_cursor(menu.cursor, menu.items.len(), key);
                self.mode = BoardMode::Options(menu);
            }
        }
        Ok(())
    }

    /// `r`: open [`BoardMode::ResumePicker`] on the highlighted row, so a
    /// person picks the step the task resumes at — preselected on the one a
    /// bare `spoolway resume` would send it to. On a collapsed group's row
    /// that is the task the row speaks for — see [`Board::acted_on`].
    ///
    /// A no-op wherever there is nothing to do: no cursor yet, a cursor
    /// sitting on a row the queue no longer has, or a row whose own
    /// `resumable` says the key does nothing here — the dependency or
    /// busy-lane rule that decided the NEXT column already decided this, for
    /// a row with a real step to check; a row parked off `queued` carries no
    /// such rule at all and reads `resumable` outright — see `build_rows`'s
    /// `paused` arm.
    ///
    /// Two roads skip the picker and resume at once, because neither has a
    /// step to choose: a task that never started goes back onto `queued`,
    /// and a task whose `done` hook failed goes back onto `done`. Every
    /// `hook_failed` row takes one of the two, since its `queued` or
    /// `started` hook failed before it ever started. `--stage`
    /// names neither, so a picker there could offer only the one answer.
    fn resume_cursor(&mut self, repo: &Repo, pipelines: &Pipelines) -> Result<()> {
        let Some(id) = self.acted_on() else {
            return Ok(());
        };
        let rows = match rows(repo, pipelines) {
            Ok(rows) => rows,
            Err(err) => return self.refuse_resume(repo, &id, &err),
        };
        let Some(row) = rows.iter().find(|r| r.id == id) else {
            return Ok(());
        };
        if !row.resumable {
            return Ok(());
        }
        let Ok(task) = repo.task(&id) else {
            return Ok(());
        };
        // The picker's `(next)` row must name the step `enter` resumes to,
        // and `resume_task` routes on the dispatcher's copy of the pipelines.
        let routed = match routed_for(repo, pipelines, &id) {
            Ok(routed) => routed,
            Err(err) => return self.refuse_resume(repo, &id, &err),
        };
        let pipelines = &*routed;
        if let Ok(crate::commands::ResumeRoad::Queued | crate::commands::ResumeRoad::HookDone) =
            crate::commands::resume_road(&task, pipelines)
        {
            return resume_task(repo, pipelines, &id);
        }
        // Read once, on the key: the picker is a snapshot, not redrawn from
        // the queue every frame.
        let dependents = crate::dispatch::queue_dependents(repo, pipelines, &task)?;
        self.mode = BoardMode::ResumePicker(resume_picker(&task, pipelines, dependents)?);
        Ok(())
    }

    /// Opens the picker with no steps and `err` under it, for an `r` refused
    /// before there was a list to draw: the board's own reading failed, or
    /// the dispatcher's copy of the pipelines changed between that reading
    /// and the key and now refuses the task. The dispatch loop drops an `Err` out of `on_key` without
    /// a word, so returning it would leave a key that does nothing and says
    /// nothing; the person gets the refusal, with its remedy, instead. Silent
    /// about a task the queue no longer has, like `r` itself.
    fn refuse_resume(&mut self, repo: &Repo, id: &str, err: &anyhow::Error) -> Result<()> {
        let Ok(task) = repo.task(id) else {
            return Ok(());
        };
        note_refused(repo, "resume", id, &format!("{err:#}"));
        self.mode = BoardMode::ResumePicker(ResumePicker {
            id: id.to_string(),
            name: task.display_name().to_string(),
            hold: Hold::of(&task),
            header: format!("`{id}` cannot be resumed from the board right now."),
            rows: Vec::new(),
            listed: 0,
            labelled: None,
            cursor: 0,
            error: Some(format!("{err:#}")),
        });
        Ok(())
    }

    fn on_key_resume_picker(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        mut picker: ResumePicker,
        key: crate::screen::Key,
    ) -> Result<()> {
        use crate::screen::Key;
        match key {
            Key::Up => picker.cursor = picker.cursor.saturating_sub(1),
            Key::Down => {
                picker.cursor = (picker.cursor + 1).min(picker.rows.len().saturating_sub(1))
            }
            // Nothing was touched while the picker was open, so there is
            // nothing to undo.
            Key::Esc => return Ok(()),
            Key::Enter => {
                let Some(row) = picker.rows.get(picker.cursor) else {
                    return Ok(());
                };
                // The picker can sit open for minutes, and `resume_held_row`
                // skips `spoolway resume`'s not-stopped refusal on purpose —
                // see its own doc. So whether the task is still held the way
                // it was when `r` opened the picker is asked again here, at
                // the keypress: a task resumed from a shell or an unblocker
                // in the meantime would otherwise be rewound, or moved under
                // a lane still working it.
                if let Some(refusal) = picker_gone_stale(repo, pipelines, &picker) {
                    note_refused(repo, "resume", &picker.id, &refusal);
                    picker.error = Some(refusal);
                    self.mode = BoardMode::ResumePicker(picker);
                    return Ok(());
                }
                // The `(next)` row sends no stage at all, not its own step as
                // one: a gate, a park and a block each take their own road
                // out — see `resume_road` — and `--stage` would send every
                // one of them down the ordinary road onto that step instead.
                let resumed = match row.next {
                    true => resume_task(repo, pipelines, &picker.id),
                    false => routed_for(repo, pipelines, &picker.id).and_then(|routed| {
                        crate::commands::resume_held_row(
                            repo,
                            &routed,
                            &crate::cli::ResumeArgs {
                                task: picker.id.clone(),
                                stage: Some(row.step.clone()),
                                message: None,
                                skip_hook: false,
                            },
                        )
                    }),
                };
                // The dispatch loop drops an `Err` out of `on_key` without a
                // word, so a refused pick would close the picker and leave
                // the person guessing. It stays open with the refusal above
                // the list instead.
                match resumed {
                    Ok(()) => return Ok(()),
                    Err(err) => {
                        note_refused(repo, "resume", &picker.id, &format!("{err:#}"));
                        picker.error = Some(format!("{err:#}"));
                    }
                }
            }
            _ => {}
        }
        self.mode = BoardMode::ResumePicker(picker);
        Ok(())
    }

    /// The options menu's `pause`: park task `id`, opening
    /// [`BoardMode::ConfirmPause`] first — titled with its name — only when
    /// that task's own step has an agent turn or a command run live right
    /// now. A no-op on a task the queue no longer has, or on one
    /// [`pausable`] refuses — a `paused` or `hook_failed` one.
    fn begin_pause(&mut self, repo: &Repo, pipelines: &Pipelines, id: String) -> Result<()> {
        let tasks = repo.tasks()?;
        let Some(i) = tasks.iter().position(|t| t.id() == id) else {
            return Ok(());
        };
        if !pausable(&tasks[i]) {
            return Ok(());
        }
        let mux = crate::mux::backend(repo)?;
        let lanes = mux.list_lanes().unwrap_or_default();
        let aborts: Vec<Abort> = live_aborts(repo, &tasks, pipelines, &lanes)
            .into_iter()
            .filter(|a| a.task == id)
            .collect();
        if aborts.is_empty() {
            park_under_lock(repo, &id, ParkedBy::Board)?;
            return Ok(());
        }
        // Read once, here, so the panel's second answer can say whether it
        // schedules a pause or cancels the one already set.
        let scheduled = tasks[i].front.gate_at.as_deref() == Some(aborts[0].step.as_str());
        self.mode = BoardMode::ConfirmPause(PauseConfirm {
            aborts,
            name: tasks[i].display_name().to_string(),
            scheduled,
            cursor: 0,
        });
        Ok(())
    }

    fn on_key_pause_confirm(
        &mut self,
        repo: &Repo,
        mut confirm: PauseConfirm,
        key: crate::screen::Key,
    ) -> Result<()> {
        use crate::screen::Key;
        match key {
            // The first answer, `pause now`: abort what the panel named — an
            // agent turn interrupted through `Mux::interrupt_lane`, a command
            // run stopped through `Runs::stop` — and park the task that named
            // abort belongs to.
            Key::Enter if confirm.cursor == 0 => {
                let mux = crate::mux::backend(repo)?;
                let runs = crate::command_step::Runs::new(&repo.commands_dir());
                for abort in &confirm.aborts {
                    // A command run is stopped after its task is parked: from
                    // the kill until its files are cleared the run reads as one
                    // that died without an exit code, and a dispatcher pass
                    // landing there with the task still on the step would log
                    // that it is running the command again. An agent turn is
                    // interrupted first, since its settling is what the park
                    // answers.
                    match abort.kind {
                        AbortKind::Agent => {
                            carry_out_abort(mux.as_ref(), &runs, abort);
                            park_under_lock(repo, &abort.task, ParkedBy::Board)?;
                        }
                        AbortKind::Command => {
                            park_under_lock(repo, &abort.task, ParkedBy::Board)?;
                            carry_out_abort(mux.as_ref(), &runs, abort);
                        }
                    }
                }
            }
            // The second answer, `pause when <step> finishes`: leave every
            // named abort running and write `gate_at` onto its task instead
            // — whatever that step reports, whenever it reports it, is what
            // parks it now. The agent step's report parks it through
            // `commands::report`, and is not limited to the pass a pipeline's
            // own `gate:` catches. A command step is never offered this
            // answer, so only an agent step's name lands here. On a row that
            // already carried a schedule for its step when the panel opened,
            // the same answer reads `cancel the scheduled pause` and clears
            // it instead.
            //
            // It does what its label said, not the opposite of what `gate_at`
            // reads now: the step can report while the panel is open, and
            // the gate firing clears `gate_at`, so toggling a fresh read
            // would write a cancelled pause back onto a step the task has
            // left. A cancel clears only a schedule that still names the
            // step, and leaves one another board wrote meanwhile alone.
            Key::Enter => {
                for abort in &confirm.aborts {
                    let mut task = repo.task(&abort.task)?;
                    let named = task.front.gate_at.as_deref() == Some(abort.step.as_str());
                    task.front.gate_at = match (confirm.scheduled, named) {
                        (false, _) => Some(abort.step.clone()),
                        (true, true) => None,
                        (true, false) => continue,
                    };
                    task.save()?;
                }
            }
            // Backing out with `esc` leaves the task, every lane and every
            // run exactly as they were — nothing here to undo, since nothing
            // was touched while the panel was open.
            Key::Esc => {}
            _ => {
                let answers = pause_answers(&confirm.aborts[0], confirm.scheduled).len();
                confirm.cursor = crate::screen::move_cursor(confirm.cursor, answers, key);
                self.mode = BoardMode::ConfirmPause(confirm);
            }
        }
        Ok(())
    }

    /// The options menu's `restart`: open [`BoardMode::ConfirmRestart`] on
    /// task `id`, naming the step a restart would start over and what it
    /// ends there: the lane and session of an agent step, or the run of a
    /// command step, which has neither — see [`RestartEnds`].
    ///
    /// A no-op on a task the queue and the archive no longer have, or one
    /// `spoolway restart` itself would refuse — one that never started, one
    /// that is done, one held by a hook or one held at cleanup.
    /// [`crate::commands::restart_step`] is asked rather than the row's
    /// state, so the panel only ever offers a restart the command carries
    /// out.
    ///
    /// Reads the step on [`restart_graph`]'s graph, the one
    /// [`Board::on_key_restart_confirm`] restarts on: a pipeline file edited
    /// mid-run can turn the step from a command into an agent step or back,
    /// and a panel drawn from the board's own copy would then name what the
    /// restart does not end. When the running dispatcher's copy refuses the
    /// task outright, the panel still opens, with that refusal printed in it.
    fn begin_restart(&mut self, repo: &Repo, pipelines: &Pipelines, id: String) -> Result<()> {
        let Ok(task) = repo.task(&id) else {
            return Ok(());
        };
        let (routed, refused) = restart_graph(repo, pipelines, &id);
        let Ok(step) = restartable_step(&task, &routed) else {
            return Ok(());
        };
        let on_command = routed.for_task(&task).is_ok_and(|pipeline| {
            pipeline
                .step(&step)
                .is_some_and(|declared| declared.kind() == crate::pipeline::StepKind::Command)
        });
        let ends = if on_command {
            // Only a run still going gets a `run` line: an exited run keeps
            // its pid file until the dispatcher reads the exit, and that
            // file's age would read as a command still at work.
            let runs = crate::command_step::Runs::new(&repo.commands_dir());
            let key = crate::command_step::Runs::key(&step, task.id());
            RestartEnds::Command {
                elapsed: (runs.state(&key) == crate::command_step::RunState::Running)
                    .then(|| runs.elapsed(&key))
                    .flatten(),
            }
        } else {
            RestartEnds::Agent {
                session: crate::commands::abandoned_session(repo, &step, &task),
                lane: crate::mux::lane_name(&step, &task),
            }
        };
        if let Some(why) = &refused {
            note_refused(repo, "restart", &id, why);
        }
        self.mode = BoardMode::ConfirmRestart(RestartConfirm {
            id,
            name: task.display_name().to_string(),
            step,
            ends,
            error: refused,
        });
        Ok(())
    }

    fn on_key_restart_confirm(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        mut confirm: RestartConfirm,
        key: crate::screen::Key,
    ) -> Result<()> {
        use crate::screen::Key;
        match key {
            // Nothing was touched while the panel was open.
            Key::Esc => return Ok(()),
            // Its one answer, `restart`.
            Key::Enter => {
                // The panel can sit open while the task moves on: a report
                // passing the step, or a resume from a shell. `restart`
                // reads the step afresh and would start over whichever one
                // the task is on now, so a step that is no longer the one
                // the panel named is refused here rather than restarted
                // unseen.
                let restarted = routed_for(repo, pipelines, &confirm.id).and_then(|routed| {
                    let now = repo
                        .task(&confirm.id)
                        .and_then(|task| restartable_step(&task, &routed));
                    match now {
                        Ok(step) if step == confirm.step => crate::commands::restart(
                            repo,
                            &routed,
                            &crate::cli::RestartArgs {
                                task: confirm.id.clone(),
                                step: None,
                                message: None,
                            },
                            None,
                        ),
                        Ok(step) => Err(anyhow::anyhow!(
                            "task `{}` moved to `{step}` since this panel opened — press esc, \
                             then pick restart from `o` again to restart the step it is on now.",
                            confirm.id
                        )),
                        Err(err) => Err(err),
                    }
                });
                // The dispatch loop drops an `Err` out of `on_key` without a
                // word, so a refused restart would close the panel and look
                // like it happened. It stays open with the refusal in it.
                match restarted {
                    Ok(()) => return Ok(()),
                    Err(err) => {
                        note_refused(repo, "restart", &confirm.id, &format!("{err:#}"));
                        confirm.error = Some(format!("{err:#}"));
                    }
                }
            }
            _ => {}
        }
        self.mode = BoardMode::ConfirmRestart(confirm);
        Ok(())
    }

    /// `k`: open [`BoardMode::ConfirmSkipHook`] on the cursor's row, or on a
    /// collapsed group's row on the task it speaks for — see
    /// [`Board::acted_on`] — naming the hook it would skip and where the
    /// task goes without it. A no-op
    /// on any row but a `hook_failed` one that records which hook failed,
    /// so `k` means nothing anywhere else on the board.
    ///
    /// Where the task goes is read on the running dispatcher's copy of the
    /// pipelines, the one the skip itself routes on, so the step the panel
    /// names is the step the task starts on. When that copy refuses the
    /// task, the panel still opens, with the refusal printed in it and the
    /// step read on the board's own copy in its place. When neither copy
    /// can place the task, `k` shows the refusal in a popup instead.
    fn begin_skip_hook(&mut self, repo: &Repo, pipelines: &Pipelines) -> Result<()> {
        let Some(id) = self.acted_on() else {
            return Ok(());
        };
        let Ok(task) = repo.task(&id) else {
            return Ok(());
        };
        if task.stage() != crate::pipeline::HOOK_FAILED {
            return Ok(());
        }
        let Some(event) = task.front.hook_paused.clone() else {
            return Ok(());
        };
        let routed = routed_for(repo, pipelines, &id)
            .and_then(|routed| crate::commands::skip_then(repo, &routed, &task, &event));
        let (then, error) = match routed {
            Ok(then) => (then, None),
            Err(err) => match crate::commands::skip_then(repo, pipelines, &task, &event) {
                Ok(then) => (then, Some(format!("{err:#}"))),
                // Neither copy can say where it goes, so there is no panel
                // to draw. The dispatch loop drops an `Err` out of `on_key`
                // without a word; the refusal is shown instead.
                Err(_) => {
                    note_refused(repo, "skip", &id, &format!("{err:#}"));
                    self.mode = BoardMode::Outcome(crate::screen::Notice::new(
                        "skip hook",
                        format!("k: {err:#}"),
                    ));
                    return Ok(());
                }
            },
        };
        if let Some(why) = &error {
            note_refused(repo, "skip", &id, why);
        }
        self.mode = BoardMode::ConfirmSkipHook(SkipHookConfirm {
            id,
            event,
            then,
            error,
        });
        Ok(())
    }

    fn on_key_skip_hook_confirm(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        mut confirm: SkipHookConfirm,
        key: crate::screen::Key,
    ) -> Result<()> {
        use crate::screen::Key;
        match key {
            // The panel wrote nothing, so the task is left wherever it now
            // is: on `hook_failed`, held for its hook, unless a shell moved
            // it since.
            Key::Esc => return Ok(()),
            // Its one answer: skip and archive, or skip and start.
            Key::Enter => {
                let skipped = routed_for(repo, pipelines, &confirm.id).and_then(|routed| {
                    let task = repo.task(&confirm.id)?;
                    // The panel can sit open while the task moves: a rerun
                    // from a shell, or a skip there. A task no longer held by
                    // the hook the panel named is refused rather than moved
                    // on unseen; `skip_hook_quietly` refuses one that left
                    // `hook_failed` on its own, but not one stopped again by
                    // another hook since.
                    let held_by = (task.stage() == crate::pipeline::HOOK_FAILED)
                        .then_some(task.front.hook_paused.as_deref())
                        .flatten();
                    if held_by != Some(confirm.event.as_str()) {
                        anyhow::bail!(
                            "task `{}` is no longer held by its `{}` hook — press esc; its \
                             row says what holds it now.",
                            confirm.id,
                            confirm.event
                        );
                    }
                    crate::commands::skip_hook_quietly(repo, &routed, task, None)
                });
                // The dispatch loop drops an `Err` out of `on_key` without a
                // word, so a refused skip would close the panel and look like
                // it happened. It stays open with the refusal in it.
                match skipped {
                    Ok(_) => return Ok(()),
                    Err(err) => {
                        note_refused(repo, "skip", &confirm.id, &format!("{err:#}"));
                        confirm.error = Some(format!("{err:#}"));
                    }
                }
            }
            _ => {}
        }
        self.mode = BoardMode::ConfirmSkipHook(confirm);
        Ok(())
    }

    /// The options menu's `unqueue`: open [`BoardMode::ConfirmUnqueue`] for
    /// task `id` and every task after it in its group — see
    /// [`unqueue_confirm`]. A no-op on a task the queue no longer has, or
    /// one that is neither unstarted nor stopped; also on a started task
    /// whose lanes cannot be listed, since a live unblocker lane could not
    /// then be ruled out. A task that never started needs no listing.
    fn begin_unqueue(&mut self, repo: &Repo, pipelines: &Pipelines, id: String) -> Result<()> {
        let tasks = repo.tasks()?;
        let mux = crate::mux::backend(repo)?;
        let Ok(lanes) = unqueue_lanes(&tasks, &id, || mux.list_lanes()) else {
            return Ok(());
        };
        if let Some(confirm) = unqueue_confirm(repo, pipelines, &tasks, &lanes, &id)? {
            self.mode = BoardMode::ConfirmUnqueue(confirm);
        }
        Ok(())
    }

    fn on_key_unqueue_confirm(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        confirm: UnqueueConfirm,
        key: crate::screen::Key,
    ) -> Result<()> {
        use crate::screen::Key;
        match key {
            Key::Enter => {
                // Every row the chain sits on is about to leave the table,
                // so asking where `↓` would go has to happen against the
                // rows as they stand right now — the same list every removed
                // row is still part of. `shift_cursor` already wraps and
                // already falls back to the first row, so this only adds
                // what it can't see on its own: a dependent removed in the
                // same batch is no row to land on either, and with nothing
                // else queued the walk comes back around to the chain's own
                // head, at which point the cursor clears instead of pointing
                // at a task the board no longer shows.
                let before: Vec<String> = rows(repo, pipelines)?
                    .into_iter()
                    .map(|row| row.id)
                    .collect();
                let next = next_cursor_after_chain(&before, &confirm.chain);
                match self.answer_unqueue(repo, pipelines, &confirm) {
                    Ok(()) => {
                        self.cursor = next;
                        // The walk above went row by row, so it can land on
                        // a task a collapsed group hides, and the chain can
                        // take a collapsed group's first task, the one its
                        // stop was named by. Both are worked out again over
                        // the last reading's rows less the chain — archived
                        // rows included, as `Board::drawn` holds them — so
                        // `↑`/`↓` find the cursor among the stops before the
                        // next reading lands — see [`Board::settle_cursor`].
                        if let Some(snapshot) = self.current.as_ref() {
                            let removed: HashSet<&str> = confirm
                                .chain
                                .iter()
                                .map(|entry| entry.id.as_str())
                                .collect();
                            let after = snapshot
                                .rows
                                .iter()
                                .filter(|row| !removed.contains(row.id.as_str()));
                            self.cursor = self
                                .cursor
                                .take()
                                .map(|id| stop_of(after.clone(), &self.collapsed, id));
                            self.drawn = cursor_stops(after, &self.collapsed);
                        }
                    }
                    // The dispatch loop drops an `Err` out of `on_key`
                    // without a word, so a refused unqueue would close the
                    // panel and look like it happened. It stays open with
                    // the refusal in it.
                    Err(err) => match err.downcast::<Redrawn>() {
                        Ok(Redrawn(fresh)) => {
                            if let Some(why) = &fresh.error {
                                note_refused(repo, "unqueue", head_id(&fresh), why);
                            }
                            self.mode = BoardMode::ConfirmUnqueue(fresh)
                        }
                        Err(err) => {
                            note_refused(repo, "unqueue", head_id(&confirm), &format!("{err:#}"));
                            self.mode = BoardMode::ConfirmUnqueue(UnqueueConfirm {
                                error: Some(format!("{err:#}")),
                                ..confirm
                            })
                        }
                    },
                }
            }
            Key::Esc => {}
            _ => self.mode = BoardMode::ConfirmUnqueue(confirm),
        }
        Ok(())
    }

    /// `enter` on the `unqueue` panel: the tasks are read again under the
    /// head's task lock, and anything the panel drew that differs now —
    /// the stop, the chain, a routine copy, either warning — refuses with
    /// [`Redrawn`] before anything is touched. A resume from a shell or an
    /// unblocker lane the dispatcher started can land while the panel is
    /// open, and the panel must not act on what it no longer shows.
    ///
    /// A task that never started goes through [`unqueue_in`], the road it
    /// always took. One that started goes through
    /// [`crate::commands::unqueue_stopped`], the teardown `spoolway queue
    /// unqueue` runs, which takes the lock itself and asks the same
    /// comparison under it. What its teardown could not do lands in the
    /// problem log after a success, and in the refusal after a failure.
    fn answer_unqueue(
        &mut self,
        repo: &Repo,
        pipelines: &Pipelines,
        confirm: &UnqueueConfirm,
    ) -> Result<()> {
        let Some(head) = confirm.chain.first() else {
            return Ok(());
        };
        let drawn = UnqueueConfirm {
            error: None,
            ..confirm.clone()
        };
        let unchanged = |tasks: &[crate::task::Task], lanes: &[crate::mux::Lane]| -> Result<()> {
            match unqueue_confirm(repo, pipelines, tasks, lanes, &head.id)? {
                Some(fresh) if fresh == drawn => Ok(()),
                Some(fresh) => Err(Redrawn(UnqueueConfirm {
                    error: Some(REDRAWN.to_string()),
                    ..fresh
                })
                .into()),
                None => Err(Redrawn(UnqueueConfirm {
                    error: Some(format!(
                        "`{}` is no longer stopped, or has left the queue, so nothing was \
                         unqueued. press esc; its row says where it is now.",
                        head.name
                    )),
                    ..drawn.clone()
                })
                .into()),
            }
        };
        if !confirm.started {
            let ids: Vec<String> = confirm.chain.iter().map(|e| e.id.clone()).collect();
            let drafted = {
                let _task_lock = crate::lock::TaskLock::acquire(&repo.task_lock_file(&head.id))
                    .with_context(|| {
                        format!(
                            "did not unqueue `{}`: its task lock could not be taken, because \
                             another process holds it or the lock file could not be written \
                             (its cause follows). press enter again in a moment. nothing was \
                             unqueued.",
                            head.name
                        )
                    })?;
                let tasks = repo.tasks()?;
                let list = || crate::mux::backend(repo)?.list_lanes();
                let lanes = unqueue_lanes(&tasks, &head.id, list).with_context(|| {
                    format!(
                        "did not unqueue `{}`: it has started since this opened, and the \
                         multiplexer would not list its lanes, so it cannot tell whether one \
                         is working on it. check that the multiplexer is running, then press \
                         enter again. nothing was unqueued.",
                        head.name
                    )
                })?;
                unchanged(&tasks, &lanes)?;
                // A draft already in pending under any task of the chain
                // refuses before the head moves, as `unqueue_stopped` does:
                // otherwise a draft near the end would leave the head in
                // pending and a task after it queued on a dependency that is
                // nowhere.
                let drafted = drafted_in_batch(repo, &ids)?;
                let carried = carried_to_pending(repo, &tasks, &ids, &drafted);
                crate::commands::refuse_draft_in_the_way(
                    repo,
                    &head.id,
                    &carried,
                    "nothing was unqueued.",
                )?;
                drafted
            };
            // The head's lock is let go above, since `unqueue_in` takes it
            // again, so the dispatcher can launch the head in the gap. Its
            // `unqueue_in` then leaves it queued, and the refusal comes
            // before any task after it is carried away from a head still
            // running. A dependent refused later stops the rest the same
            // way, as `unqueue_stopped` does for a started head.
            for id in &ids {
                let outcome = unqueue_in(repo, id, &drafted)?;
                crate::commands::unqueued_line(repo, id, outcome)?;
            }
            return Ok(());
        }
        let mut problems = Vec::new();
        let unqueued =
            crate::commands::unqueue_stopped(repo, pipelines, &head.id, &unchanged, &mut |said| {
                if let crate::commands::Said::Problem(problem) = said {
                    problems.push(problem);
                }
            });
        match unqueued {
            Ok(()) => {
                for problem in &problems {
                    crate::problem_log::append(repo, problem);
                }
                Ok(())
            }
            // Its refusal says "see above", so the problems go above it.
            Err(err) if !problems.is_empty() && err.downcast_ref::<Redrawn>().is_none() => {
                let said: Vec<String> = problems.iter().map(ToString::to_string).collect();
                Err(anyhow::anyhow!("{}\n{err:#}", said.join("\n")))
            }
            Err(err) => Err(err),
        }
    }
}

/// The line a redrawn `unqueue` panel carries: what it shows changed while
/// it was open, so the `enter` that redrew it did nothing.
const REDRAWN: &str = "this changed since it opened, so nothing was unqueued. \
                       read it again, then press enter.";

/// Writes `board.refused`: the board's `panel` refused `why` for task `id`,
/// and the panel shows it. The line is the only record once the panel is
/// closed, and a panel that keeps refusing is a task a person keeps trying.
fn note_refused(repo: &Repo, panel: &str, id: &str, why: &str) {
    crate::problem_log::append(
        repo,
        &crate::problem_log::Problem::new(crate::problem_log::Kind::BoardRefused, why)
            .task(id)
            .field("panel", panel),
    );
}

/// [`Board::answer_unqueue`]'s refusal when the panel no longer shows what
/// `enter` would do: the panel to draw in its place.
#[derive(Debug)]
struct Redrawn(UnqueueConfirm);

impl std::fmt::Display for Redrawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.error.as_deref().unwrap_or(REDRAWN))
    }
}

impl std::error::Error for Redrawn {}

/// The options menu's `open task`: open task `id`'s file in the editor
/// [`crate::editor::open`] picks — a terminal editor in a pane the
/// multiplexer opens, a window editor in the background — a no-op on a task the queue and the archive no
/// longer have. `repo.task` reads both, so this reaches a done row's task
/// exactly as it does a live one — [`build`]'s own composed row list, which
/// [`Board::drawn`] is taken from, is what lets the cursor land on that row
/// in the first place. Never blocks: the pane runs the editor on its own,
/// and the board keeps redrawing and the pass loop keeps running while it
/// is open, exactly as if nothing had happened.
///
/// A refused open comes back as the popup [`BoardMode::Outcome`] draws —
/// [`crate::editor::refusal`], the same one the pending screen shows —
/// rather than as an `Err`: the dispatch loop that calls `on_key` swallows
/// an `Err`, so a person picking open task would see nothing at all. Among
/// the refusals are a terminal editor on a backend with no pane to open one
/// in — headless, which refuses the way `Mux::open_command`'s default does
/// — an editor program that is not on `PATH`, and a path `wslpath` cannot
/// convert. The task file it would have
/// opened is left exactly as it was.
fn open_task(repo: &Repo, id: &str) -> Option<crate::screen::Notice> {
    let task = repo.task(id).ok()?;
    crate::editor::open(repo, &format!("{id} · edit"), &task.path)
        .err()
        .map(|err| crate::editor::refusal(&err))
}

/// The options menu's `open plan`: open the page task `id`'s `plan:` names
/// in the default browser, through [`crate::browser::open_plan`], which
/// starts it in the background so the pass loop never waits on it.
///
/// The task is read again here rather than trusted from when the menu
/// opened: a task that lost its `plan:` since then gets nothing done, the
/// same as every other item asks its own check again. A page that is gone,
/// or a machine with no opener, comes back as the popup
/// [`BoardMode::Outcome`] draws, for the reason [`open_task`] gives.
fn open_plan(repo: &Repo, id: &str) -> Option<crate::screen::Notice> {
    let task = repo.task(id).ok()?;
    crate::browser::open_plan(plan_page(&task)?)
}

/// Task `task`'s `plan:`, when it is set and not empty: whether the
/// options menu lists `open plan`, and what [`open_plan`] opens. Whether
/// the file exists is left to the open, which says so in a popup.
fn plan_page(task: &crate::task::Task) -> Option<&str> {
    let plan = task.front.plan.as_deref()?.trim();
    (!plan.is_empty()).then_some(plan)
}

/// The board's `f`: bring the pane [`focus_target`] finds for
/// task `id` in front of the person, maximized, through
/// [`crate::mux::Mux::focus_pane`]. Nothing unzooms it again; that stays the
/// person's, in herdr.
///
/// The pane is looked up again here rather than trusted from the reading
/// that drew `[f] focus`: the lane or the run can end in between, and a step
/// with no pane left gets nothing done and no popup.
///
/// A herdr refusal comes back as the popup [`BoardMode::Outcome`] draws, for
/// the reason [`open_task`] gives. For the pane of a running step it says
/// what to do about it: a pane that is gone most likely went with the step,
/// and `restart` is the item that starts the step again in a new one. For a pane [`stopped_pane`] found it ends after
/// saying the pane may have been closed: nothing is running there to start
/// again, and what resumes a stopped task is the person's call, not advice
/// this popup can give. The text follows which lookup found the pane, not
/// the row's stage alone, so a blocked row an unblocker lane is working on
/// keeps the running row's advice.
fn focus_step(
    repo: &Repo,
    pipelines: &Pipelines,
    id: &str,
    mux: &dyn crate::mux::Mux,
) -> Option<crate::screen::Notice> {
    let tasks = repo.tasks().ok()?;
    let (pane, found) = focus_target(repo, pipelines, &tasks, id, mux, &|| mux.list_lanes().ok())?;
    mux.focus_pane(&pane).err().map(|err| {
        let advice = match found {
            FoundBy::Stopped => "The step's pane may have been closed.",
            FoundBy::Step => {
                "The step's pane may have been closed. restart in the options menu \
                 starts the step again in a new pane."
            }
        };
        crate::screen::Notice::new("focus", format!("f: {err:#}\n\n{advice}"))
    })
}

/// Whether `task` sits on `paused`, `blocked` or `hook_failed`: a row whose
/// `focus` falls back to [`stopped_pane`] when no step of it is running in a
/// pane. A blocked row usually has none, but an unattended run that staffs
/// `blocked` runs an unblocker lane on it, which [`focus_target`] finds first.
fn stopped(task: &crate::task::Task) -> bool {
    [
        crate::pipeline::PAUSED,
        crate::pipeline::BLOCKED,
        crate::pipeline::HOOK_FAILED,
    ]
    .contains(&task.stage())
}

/// The ids among `ids` that [`focus_target`] finds a pane for, which is what
/// the footer's `[f] focus` is drawn from. `lanes` is the reading's own lane
/// list, handed to every lookup instead of each one asking `mux` again: a
/// board of many rows on agent steps would otherwise make a herdr call per
/// row on every reading.
pub(crate) fn focusable_ids<'a>(
    repo: &Repo,
    pipelines: &Pipelines,
    tasks: &[crate::task::Task],
    ids: impl Iterator<Item = &'a str>,
    mux: &dyn crate::mux::Mux,
    lanes: &[crate::mux::Lane],
) -> BTreeSet<String> {
    ids.filter(|id| {
        focus_target(repo, pipelines, tasks, id, mux, &|| Some(lanes.to_vec())).is_some()
    })
    .map(str::to_string)
    .collect()
}

/// Which lookup [`focus_target`] found its pane by, which decides the advice
/// [`focus_step`] gives when herdr refuses the zoom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FoundBy {
    /// The pane of the step the task is running right now.
    Step,
    /// A [`stopped`] task's newest open pane, from [`stopped_pane`].
    Stopped,
}

/// The pane `focus` brings forward for task `id`, and how it was found.
///
/// First the pane of the step the task is running right now. An agent
/// step's pane is its live lane's, found by the rule
/// [`live_agent_lane_tasks`] answers on, so a lane waiting on a person counts
/// and a kept one does not; that includes an unblocker lane on a staffed
/// `blocked` step. A command step's is the pane its run recorded, while
/// [`running_command_steps`] still has the run going; a run that never
/// landed in a pane has none. A queued task, a finished step and a task the
/// queue no longer has find nothing. Only when that finds nothing does a
/// [`stopped`] row fall back to its newest open pane, through
/// [`stopped_pane`].
///
/// The capability check comes first, and `lanes` is only called for a task
/// on an agent step or a stopped one, so headless and every other row cost no
/// lane list. `lanes` is where the list comes from: [`focus_step`] asks `mux`
/// afresh, and [`focusable_ids`] hands every row one list read once.
fn focus_target(
    repo: &Repo,
    pipelines: &Pipelines,
    tasks: &[crate::task::Task],
    id: &str,
    mux: &dyn crate::mux::Mux,
    lanes: &dyn Fn() -> Option<Vec<crate::mux::Lane>>,
) -> Option<(String, FoundBy)> {
    if !mux.can_focus_pane() {
        return None;
    }
    let i = tasks.iter().position(|t| t.id() == id)?;
    let task = &tasks[i];
    if let Some(pane) = running_step_pane(repo, pipelines, tasks, i, lanes) {
        return Some((pane, FoundBy::Step));
    }
    if !stopped(task) {
        return None;
    }
    stopped_pane(repo, tasks, task, lanes).map(|pane| (pane, FoundBy::Stopped))
}

/// The pane of the step `tasks[i]` is running right now: the first lookup
/// [`focus_target`] makes.
fn running_step_pane(
    repo: &Repo,
    pipelines: &Pipelines,
    tasks: &[crate::task::Task],
    i: usize,
    lanes: &dyn Fn() -> Option<Vec<crate::mux::Lane>>,
) -> Option<String> {
    let task = &tasks[i];
    let step = pipelines.for_task(task).ok()?.step(task.stage())?;
    match step.kind() {
        crate::pipeline::StepKind::Agent => {
            let lanes = lanes()?;
            live_agent_lanes(repo, tasks, pipelines, &lanes)
                .into_iter()
                .find(|(at, _)| *at == i)
                .map(|(_, lane)| lane.pane_id.clone())
        }
        crate::pipeline::StepKind::Command => {
            running_command_steps(repo, std::slice::from_ref(task), pipelines).first()?;
            crate::command_step::Runs::new(&repo.commands_dir())
                .pane(&crate::command_step::Runs::key(task.stage(), task.id()))
        }
    }
}

/// The pane of stopped `task` that started last among those still open:
/// what `focus` zooms on a paused, blocked or hook_failed row with no step
/// running in a pane.
///
/// Under herdr a finished step's lane is kept with its pane open until the
/// task is done, so a stopped task can have several. Every one counts: its
/// agent lanes, kept or not, and the panes its command runs recorded. They
/// are ordered by start time the way [`crate::dispatch`] orders them when it
/// closes a task's oldest panes, a lane by its record's start time and a
/// command pane by [`crate::command_step::Runs::pane_started`]. Both are
/// compared in milliseconds, so two lanes that started in the same second
/// still have a newest. A lane counts
/// only when [`crate::mux::lane_of_task`] names this task and
/// [`crate::dispatch::owns_cwd`] finds it in one of this project's
/// checkouts, so another task's lane, or another project's under the same
/// herdr, is never brought forward for it.
///
/// This is its own path rather than a change to [`live_agent_lanes`], which
/// skips every paused row on purpose: `pause` and `spoolway queue pause`
/// read that rule to choose what to interrupt, and a stopped task's lane is
/// never theirs to interrupt.
///
/// A recorded command pane may have been closed by hand, leaving a record
/// that points at nothing; the zoom then fails, and [`focus_step`] says the
/// pane may have been closed.
fn stopped_pane(
    repo: &Repo,
    tasks: &[crate::task::Task],
    task: &crate::task::Task,
    lanes: &dyn Fn() -> Option<Vec<crate::mux::Lane>>,
) -> Option<String> {
    let lanes = lanes()?;
    let mine = crate::dispatch::our_checkouts(repo, tasks);
    let records = crate::dispatch::peek_lane_records(repo);
    // A lane with no record — one this dispatcher never started — sorts as
    // the oldest, the way `lanes_to_close` treats it.
    let agents = lanes
        .iter()
        .filter(|l| crate::mux::lane_of_task(&l.name, task))
        .filter(|l| crate::dispatch::owns_cwd(&mine, &l.cwd))
        .map(|l| {
            let started = records.get(&l.name).map_or(0, |r| r.started_ms());
            (started, l.pane_id.clone())
        });
    let runs = crate::command_step::Runs::new(&repo.commands_dir());
    let commands = runs.keys_for_task(task.id()).into_iter().filter_map(|key| {
        let pane = runs.pane(&key)?;
        Some((runs.pane_started(&key).unwrap_or_default() * 1000, pane))
    });
    agents
        .chain(commands)
        .max_by_key(|(started, _)| *started)
        .map(|(_, pane)| pane)
}

/// What an `o`, `r`, `f` or `k` keypress is waiting to be answered — a menu
/// or panel drawn over the table, and the one thing standing between an
/// accidental press and the run it would otherwise change. Every panel here is
/// answered the same way: `enter` runs its answer, and `esc` closes it with
/// nothing changed. A panel with two or more answers lists them, and the
/// arrows move its cursor to the one `enter` runs; one with a single
/// answer — restart, skip hook, unqueue, a command step's pause — lists
/// none. [`BoardMode::Outcome`] alone has nothing to answer and
/// closes on `enter` only, the way the pending screen's popup does.
/// `Default` is `Browsing`, both for [`Board::with_term`] and for
/// [`std::mem::take`] inside [`Board::on_key`], which is what lets each key
/// handler build the mode's replacement without holding a borrow of
/// `self.mode` open across it.
#[derive(Default)]
enum BoardMode {
    #[default]
    Browsing,
    /// `o` on a row: what that row's task can do right now — see
    /// [`OptionsMenu`].
    Options(OptionsMenu),
    /// `pause` found an agent turn or a command run live on its task's own
    /// step — see [`PauseConfirm`].
    ConfirmPause(PauseConfirm),
    /// `r` on a held row: every step of its pipeline the task runs, with the
    /// one a bare resume goes to preselected — see [`ResumePicker`].
    ResumePicker(ResumePicker),
    /// `unqueue` on a task that has not started or has stopped: what the
    /// answer deletes and carries — see [`UnqueueConfirm`].
    ConfirmUnqueue(UnqueueConfirm),
    /// `restart` on a task `spoolway restart` accepts: the step it would start
    /// over and the session it would abandon, or on a command step the run it
    /// would end. Its one answer, `restart`, carries the restart out, and
    /// `esc` leaves the task, its lane and its run exactly as they were.
    ConfirmRestart(RestartConfirm),
    /// `k` on a `hook_failed` row: the hook it would skip and where the task
    /// goes without it — see [`SkipHookConfirm`]. Its one answer skips the
    /// hook the way `spoolway resume --skip-hook` does, and `esc` leaves the
    /// task held.
    ConfirmSkipHook(SkipHookConfirm),
    /// The options menu's `open task` or `open plan`, or the board's `f`,
    /// was refused — see [`open_task`], [`open_plan`] and [`focus_step`]. Held
    /// until `enter` closes it, with no other answer to pick. The pass loop
    /// keeps running under it, as it does under every panel here.
    Outcome(crate::screen::Notice),
}

impl BoardMode {
    /// The panel this mode draws over the table, if any.
    fn panel(&self) -> Option<Vec<String>> {
        match self {
            BoardMode::Browsing => None,
            BoardMode::Options(menu) => Some(options_panel(menu)),
            BoardMode::ConfirmPause(confirm) => Some(pause_confirm_panel(
                &confirm.name,
                &confirm.aborts[0],
                confirm.scheduled,
                confirm.cursor,
            )),
            BoardMode::ResumePicker(picker) => Some(resume_picker_panel(picker, pane_height())),
            BoardMode::ConfirmUnqueue(confirm) => {
                Some(unqueue_confirm_panel(confirm, pane_height()))
            }
            BoardMode::ConfirmRestart(confirm) => Some(restart_confirm_panel(confirm)),
            BoardMode::ConfirmSkipHook(confirm) => Some(skip_hook_confirm_panel(confirm)),
            // Wrapped no wider than the board has room for, so a narrow
            // terminal still sees the popup's right border: a notice line
            // spends 6 columns around its text, a border and two spaces of
            // padding on each side.
            BoardMode::Outcome(notice) => Some(
                notice.panel(crate::screen::NOTICE_WRAP.min(pane_width().saturating_sub(6).max(1))),
            ),
        }
    }
}

/// [`BoardMode::Options`]'s state: the task `o` was pressed on, the
/// actions [`row_actions`] found it could take then, and which of them the
/// cursor is on. The list is a snapshot, not redrawn from the queue every
/// frame; `enter` asks the picked action's own check again before acting.
struct OptionsMenu {
    id: String,
    /// What the title calls the task: its
    /// [`crate::task::Task::display_name`], so a routine copy reads as its
    /// routine. Everything the menu acts on goes by `id`. A collapsed
    /// group's menu is titled with the group instead.
    name: String,
    items: Vec<RowAction>,
    cursor: usize,
    /// The collapsed group `o` opened this menu on, by name, whose `open
    /// plan` opens every plan the group's tasks name rather than `id`'s
    /// alone — see [`Board::open_group_options`]. `None` on a task row's
    /// menu.
    group: Option<String>,
}

/// One thing the board's options menu can do to a row, listed in this
/// order wherever it applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowAction {
    Open,
    OpenPlan,
    Pause,
    Restart,
    Unqueue,
}

impl RowAction {
    /// The item's line in the menu: its verb, and for the two opens what
    /// each one opens, since the menu's own title already names the task.
    fn label(self) -> &'static str {
        match self {
            RowAction::Open => "open task",
            RowAction::OpenPlan => "open plan",
            RowAction::Pause => "pause",
            RowAction::Restart => "restart",
            RowAction::Unqueue => "unqueue",
        }
    }
}

/// The options menu for `menu`, titled with its task's name.
fn options_panel(menu: &OptionsMenu) -> Vec<String> {
    let items: Vec<&str> = menu.items.iter().map(|item| item.label()).collect();
    crate::screen::options(&menu.name, &items, menu.cursor)
}

/// Every [`RowAction`] task `id` can take right now, in menu order.
///
/// Each item is asked through the same check its action makes before it
/// acts, so the menu never offers what would then silently do nothing:
/// `open task` reads the task from the queue or the archive, as
/// [`open_task`] does; `open plan` needs [`plan_page`] to find a `plan:` on
/// it, as [`open_plan`] does; `pause` needs it in the queue and
/// [`pausable`]; `restart` needs [`restartable_step`] to accept it on
/// [`restart_graph`]'s graph, the one [`Board::begin_restart`] opens its
/// panel on; `unqueue` needs it in the queue and either [`not_started`] or
/// [`stopped_for_unqueue`], as [`unqueue_confirm`] does, so a started task
/// is not offered it while the lanes cannot be listed. Resume is never
/// listed: it stays on the board's `r`, and so does focus, on `f`.
///
/// `mux` is the backend `unqueue` asks for the lane list.
fn row_actions(
    repo: &Repo,
    pipelines: &Pipelines,
    id: &str,
    mux: &dyn crate::mux::Mux,
) -> Result<Vec<RowAction>> {
    let tasks = repo.tasks()?;
    let queued = tasks.iter().find(|t| t.id() == id);
    let task = repo.task(id).ok();
    let applies = |action| match action {
        RowAction::Open => task.is_some(),
        RowAction::OpenPlan => task.as_ref().and_then(plan_page).is_some(),
        RowAction::Pause => queued.is_some_and(pausable),
        RowAction::Restart => task.as_ref().is_some_and(|task| {
            restartable_step(task, &restart_graph(repo, pipelines, id).0).is_ok()
        }),
        RowAction::Unqueue => queued.is_some_and(|task| {
            not_started(task)
                || mux
                    .list_lanes()
                    .is_ok_and(|lanes| stopped_for_unqueue(repo, &tasks, pipelines, &lanes, id))
        }),
    };
    Ok([
        RowAction::Open,
        RowAction::OpenPlan,
        RowAction::Pause,
        RowAction::Restart,
        RowAction::Unqueue,
    ]
    .into_iter()
    .filter(|action| applies(*action))
    .collect())
}

/// Whether the options menu's `pause` acts on `task`: everywhere but a
/// `paused` or `hook_failed` row. Each is already stopped and already
/// waiting on a person, so parking it again would only overwrite
/// `parked_from` with the state it is already stuck in, and on
/// `hook_failed` would leave the failed hook for no resume to run again. A
/// `blocked` row has no such guard — the unblocker can be mid-turn on it,
/// and `pause` reaches that turn exactly as it does any other live step.
fn pausable(task: &crate::task::Task) -> bool {
    task.stage() != crate::pipeline::PAUSED && task.stage() != crate::pipeline::HOOK_FAILED
}

/// [`BoardMode::ConfirmPause`]'s state: what pausing a task would abort,
/// named, and nothing acted on yet. The cursor opens on `pause now`,
/// which carries the pause out; the second answer leaves every named abort
/// running and schedules its task's `gate_at` for the step it is on instead
/// — or clears that schedule, while `scheduled` says it is already set.
struct PauseConfirm {
    aborts: Vec<Abort>,
    /// What the title calls the task: its
    /// [`crate::task::Task::display_name`], so a routine copy reads as its
    /// routine. Everything the panel acts on goes by each abort's `task`.
    name: String,
    /// Whether the task's `gate_at` already names the step it is on, read
    /// when `pause` opened the panel.
    scheduled: bool,
    cursor: usize,
}

/// Every panel the board draws to ask something, drawn once each with
/// made-up content — for the test that walks every popup in the project
/// that asks something; see `crate::screen`'s own tests.
#[cfg(test)]
pub(crate) fn asking_panels() -> Vec<(&'static str, Vec<String>)> {
    let abort = |kind| Abort {
        task: "login".to_string(),
        lane: "login · implement".to_string(),
        step: "implement".to_string(),
        kind,
        elapsed: Some(Duration::from_secs(141)),
    };
    let row = |step: &str, note: &str, next| PickRow {
        step: step.to_string(),
        note: note.to_string(),
        next,
    };
    let picker = ResumePicker {
        id: "login".to_string(),
        name: "login".to_string(),
        hold: Hold {
            stage: crate::pipeline::PAUSED.to_string(),
            paused_at: Some("review".to_string()),
            parked_from: None,
            blocked_from: None,
        },
        header: "paused at review — it passed".to_string(),
        rows: vec![
            row("implement", "on fail", false),
            row("review", "paused", false),
            row("handover", "on pass (next)", true),
        ],
        listed: 3,
        labelled: Some((0, 2)),
        cursor: 2,
        error: None,
    };
    let restart = RestartConfirm {
        id: "login".to_string(),
        name: "login".to_string(),
        step: "implement".to_string(),
        ends: RestartEnds::Agent {
            lane: "login · implement".to_string(),
            session: None,
        },
        error: None,
    };
    let restart_command = RestartConfirm {
        id: "login".to_string(),
        name: "login".to_string(),
        step: "handover".to_string(),
        ends: RestartEnds::Command {
            elapsed: Some(Duration::from_secs(141)),
        },
        error: None,
    };
    let entry = |id: &str, depends_on: &[&str]| ChainEntry {
        id: id.to_string(),
        name: id.to_string(),
        depends_on: depends_on.iter().map(|d| d.to_string()).collect(),
        routine_file: None,
    };
    let copy = |id: &str, routine: &str, depends_on: &[&str]| ChainEntry {
        name: routine.to_string(),
        routine_file: Some(PathBuf::from(format!(
            ".spoolway/routines/{routine}/{routine}.md"
        ))),
        ..entry(id, depends_on)
    };
    let pending = std::path::Path::new("/pending");
    vec![
        (
            "pause, agent step",
            pause_confirm_panel("login", &abort(AbortKind::Agent), false, 0),
        ),
        (
            "pause, command step",
            pause_confirm_panel("login", &abort(AbortKind::Command), false, 0),
        ),
        ("restart", restart_confirm_panel(&restart)),
        (
            "restart, command step",
            restart_confirm_panel(&restart_command),
        ),
        (
            "unqueue",
            unqueue_confirm_panel(
                &UnqueueConfirm::unstarted(&[entry("login", &[])], pending),
                None,
            ),
        ),
        (
            "unqueue, with a dependent",
            unqueue_confirm_panel(
                &UnqueueConfirm::unstarted(
                    &[entry("login", &[]), entry("logout", &["login"])],
                    pending,
                ),
                None,
            ),
        ),
        (
            "unqueue, a routine copy",
            unqueue_confirm_panel(
                &UnqueueConfirm::unstarted(&[copy("nightly-3", "nightly", &[])], pending),
                None,
            ),
        ),
        (
            "unqueue, a chain with a routine copy",
            unqueue_confirm_panel(
                &UnqueueConfirm::unstarted(
                    &[
                        entry("login", &[]),
                        copy("nightly-3", "nightly", &["login"]),
                    ],
                    pending,
                ),
                None,
            ),
        ),
        ("resume picker", resume_picker_panel(&picker, None)),
        (
            "skip hook, done",
            skip_hook_confirm_panel(&SkipHookConfirm {
                id: "login".to_string(),
                event: crate::pipeline::DONE.to_string(),
                then: crate::commands::SkipThen::Archive {
                    ticket: Some("#1025".to_string()),
                },
                error: None,
            }),
        ),
        (
            "skip hook, queued",
            skip_hook_confirm_panel(&SkipHookConfirm {
                id: "login".to_string(),
                event: crate::pipeline::QUEUED.to_string(),
                then: crate::commands::SkipThen::Start {
                    entry: "implement".to_string(),
                },
                error: None,
            }),
        ),
        (
            "options",
            options_panel(&OptionsMenu {
                id: "login".to_string(),
                name: "login".to_string(),
                items: vec![
                    RowAction::Open,
                    RowAction::OpenPlan,
                    RowAction::Pause,
                    RowAction::Restart,
                ],
                cursor: 0,
                group: None,
            }),
        ),
    ]
}

/// [`BoardMode::ResumePicker`]'s state: one held task, every step of its
/// pipeline it can be sent to, and which of them the cursor is on.
///
/// Built once when `r` opens it, not re-read per frame: the rows are a
/// snapshot of the pipeline and the task as they stood then. `enter` checks
/// that snapshot against the task as it stands now before acting on it —
/// see [`picker_gone_stale`].
struct ResumePicker {
    /// The task being resumed.
    id: String,
    /// What the title calls the task: its
    /// [`crate::task::Task::display_name`], so a routine copy reads as its
    /// routine. Everything the picker acts on goes by `id`.
    name: String,
    /// The task's hold when the picker opened — see [`Hold`].
    hold: Hold,
    /// Where the task stopped, in words — the line above the list.
    header: String,
    /// The steps the task runs, in pipeline order, then the one pinned row a
    /// plain resume to `blocked` or `done` adds under them — see
    /// [`resume_picker`].
    rows: Vec<PickRow>,
    /// How many of `rows` are the pipeline's own steps — the part that
    /// scrolls. Any row past these is pinned under the list.
    listed: usize,
    /// The rows the list keeps in view while the cursor is on a pinned row:
    /// the stopped step and its `on_pass` and `on_fail` targets.
    labelled: Option<(usize, usize)>,
    cursor: usize,
    /// The last refusal `enter` met, printed above the list until `esc`.
    error: Option<String>,
}

/// [`BoardMode::ConfirmRestart`]'s state, read once when `restart` opens it.
struct RestartConfirm {
    /// The task being restarted.
    id: String,
    /// What the title calls the task: its
    /// [`crate::task::Task::display_name`], so a routine copy reads as its
    /// routine. Everything the panel acts on goes by `id`.
    name: String,
    /// The step it would start over — [`crate::commands::restart_step`]'s.
    step: String,
    /// What the restart ends on that step, which decides the panel's form.
    ends: RestartEnds,
    /// The last refusal `restart` met, printed in the panel until `esc`.
    error: Option<String>,
}

/// [`BoardMode::ConfirmSkipHook`]'s state, read once when `k` opens it.
struct SkipHookConfirm {
    /// The task whose hook would be skipped.
    id: String,
    /// The hook event that failed, from `hook_paused:`.
    event: String,
    /// Where the skip sends the task: archived, or started on a step.
    then: crate::commands::SkipThen,
    /// The refusal the dispatcher's copy of the pipelines gave when `k`
    /// opened the panel, or the last one `enter` met; printed in the panel
    /// until `esc`.
    error: Option<String>,
}

/// What a restart ends on its step: an agent's lane and conversation, or a
/// command's run. A command step has no lane and no session, so the panel
/// names neither for it and says what happens to the command instead.
enum RestartEnds {
    Agent {
        /// The lane it would start over, named as the multiplexer and
        /// `spoolway lane` name it — see [`crate::mux::lane_name`].
        lane: String,
        /// The conversation the restart throws away, if one is on record.
        session: Option<crate::commands::AbandonedSession>,
    },
    Command {
        /// How long the command's run has been going, or `None` when no run
        /// is going — a task paused on or blocked off the step.
        elapsed: Option<Duration>,
    },
}

/// The graph the options menu's `restart` reads task `id` on, and the
/// refusal the running dispatcher's copy gave it, if it gave one.
///
/// That copy, from [`routed_for`], is what confirming the panel restarts on,
/// so the menu and the panel read it too. When it refuses the task — one on
/// a pipeline added or renamed since the run started, say — the board's own
/// graph stands in for drawing, and the refusal goes into the panel: an
/// `Err` out of `on_key` is dropped without a word, so returning it would
/// leave a menu item that does nothing and says nothing. Confirming asks the
/// dispatcher's copy again, so nothing is restarted on the stand-in graph.
fn restart_graph<'a>(
    repo: &Repo,
    pipelines: &'a Pipelines,
    id: &str,
) -> (std::borrow::Cow<'a, Pipelines>, Option<String>) {
    match routed_for(repo, pipelines, id) {
        Ok(routed) => (routed, None),
        Err(err) => (
            std::borrow::Cow::Borrowed(pipelines),
            Some(format!("{err:#}")),
        ),
    }
}

/// The step `spoolway restart` would start over for `task`, or its refusal.
fn restartable_step(task: &crate::task::Task, pipelines: &Pipelines) -> Result<String> {
    crate::commands::restart_step(task, pipelines.for_task(task)?)
}

/// What a held task's stop is made of: its stage and the three fields that
/// say which road a resume takes out of it. Two readings that agree on all
/// four are the same stop; any difference means the task was resumed, moved
/// or stopped again somewhere else since the first.
#[derive(PartialEq, Eq)]
struct Hold {
    stage: String,
    paused_at: Option<String>,
    parked_from: Option<String>,
    blocked_from: Option<String>,
}

impl Hold {
    fn of(task: &crate::task::Task) -> Hold {
        Hold {
            stage: task.stage().to_string(),
            paused_at: task.front.paused_at.clone(),
            parked_from: task.front.parked_from.clone(),
            blocked_from: task.front.blocked_from.clone(),
        }
    }
}

/// Why `enter` must not act on `picker` any more, as the line printed under
/// its list — or `None` while the task is still held exactly as it was when
/// the picker opened, and its row still offers the resume key.
///
/// The same guard `r` itself applies — [`Board::resume_cursor`] reads the
/// row fresh and checks `resumable` — taken again, since the picker opened
/// on a reading that may be minutes old.
fn picker_gone_stale(repo: &Repo, pipelines: &Pipelines, picker: &ResumePicker) -> Option<String> {
    let id = &picker.id;
    let Ok(task) = repo.task(id) else {
        return Some(format!(
            "`{id}` is no longer in the queue, so nothing was resumed. press esc to close this."
        ));
    };
    if Hold::of(&task) != picker.hold {
        return Some(format!(
            "`{id}` has moved on to `{}` since this opened, so nothing was resumed. press esc \
             and press r again to see where it stands now.",
            task.stage()
        ));
    }
    let resumable = match rows(repo, pipelines) {
        Ok(rows) => rows.iter().any(|row| row.id == *id && row.resumable),
        Err(err) => return Some(format!("{err:#}")),
    };
    match resumable {
        true => None,
        false => Some(format!(
            "`{id}` cannot be resumed right now: a task it depends on has not finished, or its \
             own lane is still working. nothing was resumed."
        )),
    }
}

/// One row of a [`ResumePicker`].
struct PickRow {
    step: String,
    /// What this step is to the stop: the row's state word on the step it
    /// stopped at, `on pass` and `on fail` on that step's own targets, and
    /// `(next)` on wherever a plain resume goes.
    note: String,
    /// Whether this is the `(next)` row, which resumes with no `--stage`.
    next: bool,
}

/// The step a held task stopped at, read off the field its stop recorded —
/// `None` only for a task held before it ever started, which `r` resumes
/// without a picker anyway.
///
/// A gate's `paused_at` first, then a park's `parked_from`, then a block's
/// `blocked_from` — the order `resume_road` tries its roads in. Each is taken
/// as recorded, even when the pipeline no longer has that step, so the
/// picker can name the missing step rather than whatever `resume_target`
/// would fall back to. A `pause` on a blocked row writes
/// `parked_from: blocked`, which names no step, so its `blocked_from`
/// answers instead.
pub(crate) fn stopped_at(
    task: &crate::task::Task,
    pipeline: &crate::pipeline::Pipeline,
) -> Option<String> {
    let front = &task.front;
    let real = |step: &Option<String>| step.clone().filter(|s| s != crate::pipeline::BLOCKED);
    real(&front.paused_at)
        .or_else(|| real(&front.parked_from))
        .or_else(|| real(&front.blocked_from))
        .or_else(|| {
            let target = crate::commands::resume_target(task, pipeline);
            (target != crate::pipeline::QUEUED).then_some(target)
        })
}

/// The line above the picker's list: the row's state word, the step it
/// stopped at, and what a gate caught there — the same reading
/// `resume_road` routes by, through `caught_at`.
fn picker_header(
    task: &crate::task::Task,
    pipeline: &crate::pipeline::Pipeline,
    stopped: Option<&str>,
) -> String {
    let word = task.stage();
    let Some(step) = stopped else {
        return word.to_string();
    };
    if pipeline.step(step).is_none() {
        return format!(
            "{word} at {step}, a step pipeline `{}` no longer has",
            pipeline.name
        );
    }
    if task.front.paused_at.is_some() {
        // A command step held on an unblocker's pass by an earlier release
        // reads as a caught pass to `caught_at`, but the command never
        // exited 0 — the (next) row hands it back to the step, so the header
        // says its block was cleared.
        let handed_back = pipeline
            .step(step)
            .is_some_and(|s| crate::commands::command_pass_handed_back(task, s, step));
        // `gate_at: blocked` holds an unblocker's pass with `paused_at` on
        // `blocked` and `blocked_from` still naming the step the task stopped
        // at. `caught_at` reads that step as a caught block, but the
        // unblocker cleared it, so the header says that instead.
        let held_unblocker = task
            .front
            .paused_at
            .as_deref()
            .is_some_and(|gated| crate::commands::held_unblocker_pass(task, gated));
        let caught = match crate::commands::caught_at(task, step) {
            _ if handed_back || held_unblocker => " — its block was cleared",
            Some(crate::commands::Caught::Pass) => " — it passed",
            Some(crate::commands::Caught::Fail) => " — it failed",
            Some(crate::commands::Caught::Blocked) => " — it blocked",
            None if task.front.blocked_from.as_deref() == Some(step) => " — its block was cleared",
            None => "",
        };
        return format!("{word} at {step}{caught}");
    }
    if task.front.parked_from.as_deref() == Some(crate::pipeline::BLOCKED) {
        return format!("{word} while blocked at {step}");
    }
    format!("{word} at {step}")
}

/// The picker `r` opens on `task`: every step of its pipeline but `blocked`
/// and `done`, labelled against the step it stopped at, then a pinned `done`
/// row that closes the task.
///
/// A step the task walks past is left out, since `resume --stage` refuses it.
/// Two are kept anyway. The step it stopped at is listed so the person sees
/// where the task is, even if that step has become hidden since; picking it
/// sends it as `--stage`, which refuses it, unless it is also the `(next)`
/// row. The step a plain resume lands on is listed so the `(next)` row is
/// never missing; that row sends no `--stage`, so picking it is accepted. It
/// is only ever hidden for a hidden step with no `on_pass` to carry the task
/// on.
/// `dependents` is [`crate::dispatch::same_group_dependents`]'s count.
///
/// The `(next)` row is placed from `resume_road`, the function a bare resume
/// acts on and `spoolway queue route` prints, landed past hidden steps the
/// way the resume lands it — see `ResumeRoad::landing` — so the preselected
/// row cannot name a step the resume would not go to. The `on pass` and
/// `on fail` labels are landed the same way. When that destination is
/// `blocked` or `done`, one pinned row under the steps names it, since
/// `--stage` does not accept `blocked` and `--stage done` would close the
/// task rather than resume it. A stopped step the pipeline no longer has
/// leaves no `(next)` row at all: `resume_road` either refuses it or, for a
/// block whose `blocked_from` is gone, falls back to the step it last
/// reported from. The cursor starts on the first step instead, for a person
/// to pick a real one.
///
/// A task on `blocked` or `paused` always ends with a `done` row, with no
/// note, so a person can close a task whose last step can never pass; it
/// sends `--stage done`, which skips every step left. It is the `(next)`
/// row itself when a plain resume lands on `done`, since nothing is skipped
/// then. Otherwise the cursor never starts on it, so `r` `enter` never skips
/// work by accident.
fn resume_picker(
    task: &crate::task::Task,
    pipelines: &Pipelines,
    dependents: usize,
) -> Result<ResumePicker> {
    let pipeline = pipelines.for_task(task)?;
    let stopped = stopped_at(task, pipeline);
    let stopped_step = stopped.as_deref().and_then(|id| pipeline.step(id));
    let next = match (stopped.is_some(), stopped_step) {
        (true, None) => None,
        _ => crate::commands::resume_road(task, pipelines)
            .ok()
            .map(|road| road.landing(pipeline, task, dependents)),
    };
    let target = |outcome| {
        stopped_step
            .and_then(|step| step.destination(outcome))
            .map(|destination| landed(pipeline, task, destination.to_string(), dependents))
    };
    let on_pass = target(crate::pipeline::Outcome::Pass);
    let on_fail = target(crate::pipeline::Outcome::Fail);
    let (on_pass, on_fail) = (on_pass.as_deref(), on_fail.as_deref());

    let mut rows: Vec<PickRow> = Vec::new();
    for step in &pipeline.steps {
        let id = step.id.as_str();
        if id == crate::pipeline::BLOCKED || id == crate::pipeline::DONE {
            continue;
        }
        let kept = stopped.as_deref() == Some(id) || next.as_deref() == Some(id);
        if !kept && crate::dispatch::walk_past(step, task, dependents).is_some() {
            continue;
        }
        let mut notes: Vec<&str> = Vec::new();
        if stopped.as_deref() == Some(id) {
            notes.push(task.stage());
        }
        if on_pass == Some(id) {
            notes.push("on pass");
        }
        if on_fail == Some(id) {
            notes.push("on fail");
        }
        let is_next = next.as_deref() == Some(id);
        let mut note = notes.join(", ");
        if is_next {
            note = format!("{note} (next)").trim_start().to_string();
        }
        rows.push(PickRow {
            step: id.to_string(),
            note,
            next: is_next,
        });
    }
    let listed = rows.len();
    let labelled = {
        let marked: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.note.is_empty())
            .map(|(i, _)| i)
            .collect();
        marked.first().zip(marked.last()).map(|(a, b)| (*a, *b))
    };
    if let Some(pinned) = next
        .as_deref()
        .filter(|step| *step == crate::pipeline::BLOCKED || *step == crate::pipeline::DONE)
    {
        rows.push(PickRow {
            step: pinned.to_string(),
            note: "(next)".to_string(),
            next: true,
        });
    }
    let stopped_off_a_step =
        task.stage() == crate::pipeline::BLOCKED || task.stage() == crate::pipeline::PAUSED;
    if stopped_off_a_step && next.as_deref() != Some(crate::pipeline::DONE) {
        rows.push(PickRow {
            step: crate::pipeline::DONE.to_string(),
            note: String::new(),
            next: false,
        });
    }
    let closes = |row: &PickRow| row.step == crate::pipeline::DONE && !row.next;
    let cursor = rows
        .iter()
        .position(|row| row.next)
        .or_else(|| rows.iter().position(|row| !closes(row)))
        .unwrap_or(0);
    Ok(ResumePicker {
        id: task.id().to_string(),
        name: task.display_name().to_string(),
        hold: Hold::of(task),
        header: picker_header(task, pipeline, stopped.as_deref()),
        rows,
        listed,
        labelled,
        cursor,
        error: None,
    })
}

/// One command step `pause` found running, named for
/// `commands::queue::queue_pause`'s own refusal — the task it belongs to,
/// the step, and how long it has been going, off the same clock the board's
/// own TIME column reads.
///
/// `pub(crate)`: `spoolway queue pause` reads [`running_command_steps`]
/// directly, since a running command step is the one case it cannot just act
/// on without a person there to answer a confirm panel — see
/// `commands::queue::queue_pause`. The board itself no longer holds a
/// `CommandRunning` list of its own past the moment a panel opens: see
/// [`Abort`], which folds this together with an agent turn into the one
/// shape [`BoardMode::ConfirmPause`] actually draws and answers.
pub(crate) struct CommandRunning {
    pub(crate) task: String,
    pub(crate) step: String,
    pub(crate) elapsed: Option<Duration>,
}

/// What pausing would cut short if it went ahead right now — an agent turn
/// mid-turn, or a command step's run in flight — named for
/// [`BoardMode::ConfirmPause`]'s panel and for carrying out the pause once
/// `enter` answers it. The one shape both kinds share, in place of the
/// pre-interrupted agent lane and the still-pending [`CommandRunning`] list
/// this task replaced: neither an agent lane nor a command run is touched
/// any more until the panel naming it is actually answered.
struct Abort {
    task: String,
    /// The agent lane this would interrupt, by [`crate::mux::lane_name`] —
    /// blank for a command run, which is stopped by its run key instead.
    lane: String,
    step: String,
    kind: AbortKind,
    /// How long this abort has been running, off the same two clocks the
    /// board's own TIME column reads: `now - launched_at` for a live agent
    /// lane, `Runs::elapsed` for a command run. `None` where neither answers.
    elapsed: Option<Duration>,
}

/// What kind of thing an [`Abort`] would cut short — read by the panel for
/// its own `agent`/`command` column, and by [`Board::on_key_pause_confirm`]
/// for which of `Mux::interrupt_lane` or `Runs::stop` carries the abort out.
#[derive(Clone, Copy)]
enum AbortKind {
    Agent,
    Command,
}

impl AbortKind {
    fn word(self) -> &'static str {
        match self {
            AbortKind::Agent => "agent",
            AbortKind::Command => "command",
        }
    }
}

/// Every live agent turn and running command step across `tasks`, one
/// [`Abort`] each — [`live_agent_lane_tasks`] and [`running_command_steps`]
/// folded into the one shape `pause` draws a panel from, and the dispatch tab's
/// stop popup interrupts — see [`interrupt_for_stop`] — answer
/// against. Both of those already skip a `paused` task — the one state
/// nothing is ever live on — so there is nothing further to filter out here.
/// A `blocked` task is not skipped: the unblocker can be mid-turn on it, and
/// that turn is exactly what `pause` and a stop's `interrupt them now` reach.
fn live_aborts(
    repo: &Repo,
    tasks: &[crate::task::Task],
    pipelines: &Pipelines,
    lanes: &[crate::mux::Lane],
) -> Vec<Abort> {
    let mut out = Vec::new();
    for i in live_agent_lane_tasks(repo, tasks, pipelines, lanes) {
        let task = &tasks[i];
        // The same clock `build_rows` reads for a live row's own TIME column
        // — the round in flight's own launch, not banked yet.
        let elapsed = task.front.launched_at.map(|launched| {
            Duration::from_secs((jiff::Timestamp::now().as_second() - launched).max(0) as u64)
        });
        out.push(Abort {
            task: task.id().to_string(),
            lane: crate::mux::lane_name(task.stage(), task),
            step: task.stage().to_string(),
            kind: AbortKind::Agent,
            elapsed,
        });
    }
    for cr in running_command_steps(repo, tasks, pipelines) {
        out.push(Abort {
            task: cr.task,
            lane: String::new(),
            step: cr.step,
            kind: AbortKind::Command,
            elapsed: cr.elapsed,
        });
    }
    out
}

/// Cut one named abort short — an agent turn interrupted through
/// `Mux::interrupt_lane`, a command run stopped through `Runs::stop`.
/// Best-effort: a lane that has already gone quiet on its own has nothing
/// left to interrupt, and one lane's failure here must never leave the rest
/// of what a panel or popup promised half kept. Shared by `pause`'s panel and
/// [`interrupt_for_stop`], so the two cut a step short the same way.
fn carry_out_abort(mux: &dyn crate::mux::Mux, runs: &crate::command_step::Runs, abort: &Abort) {
    match abort.kind {
        AbortKind::Agent => {
            let _ = mux.interrupt_lane(&abort.lane);
        }
        AbortKind::Command => {
            runs.stop(&crate::command_step::Runs::key(&abort.step, &abort.task));
        }
    }
}

/// The dispatch tab's stop popup's `interrupt them now`: interrupt every
/// live agent turn and kill every running command step, parking each of
/// those tasks on `paused` with [`crate::task::Frontmatter::parked_by_stop`]
/// set, so the next start can resume exactly these — see [`resume_stop_parked`]. Nothing else in
/// the queue is touched. The caller stops the dispatcher afterwards.
///
/// Parks before it aborts, for an agent turn as well as a command run —
/// `pause`'s panel does that only for a command run — because the dispatcher is
/// still running while this does its work. Aborted first, a lane can settle
/// and be seen by a pass before the park lands — the pass then parks it as a
/// person's own Escape (`Dispatcher::park_after_interrupt`), and this park,
/// finding the task already on `paused`, would leave it unmarked and never
/// resumed. Parked first, the pass leaves a `paused` task alone, and any
/// stale copy it is holding fails `persist_task`'s fingerprint check.
pub(crate) fn interrupt_for_stop(repo: &Repo, pipelines: &Pipelines) -> Result<()> {
    let tasks = repo.tasks()?;
    let mux = crate::mux::backend(repo)?;
    let lanes = mux.list_lanes().unwrap_or_default();
    let runs = crate::command_step::Runs::new(&repo.commands_dir());
    for abort in live_aborts(repo, &tasks, pipelines, &lanes) {
        park_under_lock(repo, &abort.task, ParkedBy::Stop)?;
        carry_out_abort(mux.as_ref(), &runs, &abort);
    }
    Ok(())
}

/// Whether anything is running that [`interrupt_for_stop`] would act on —
/// the dispatch tab's `enter` opens its stop popup only when this is true,
/// since with nothing running the popup's two answers do the same thing.
/// It reads the set [`live_aborts`] builds, so the two cannot disagree. When
/// the tasks or the lane list cannot be read, this says `true`: a popup that
/// was not needed costs a keypress, a stop that skipped a live step costs
/// the step.
pub(crate) fn anything_running_for_stop(repo: &Repo, pipelines: &Pipelines) -> bool {
    let Ok(tasks) = repo.tasks() else {
        return true;
    };
    let Ok(mux) = crate::mux::backend(repo) else {
        return true;
    };
    let Ok(lanes) = mux.list_lanes() else {
        return true;
    };
    !live_aborts(repo, &tasks, pipelines, &lanes).is_empty()
}

/// How many tasks sit on `queued` — what a stop leaves waiting, and what the
/// dispatch tab's `enter` names before it stops a dispatcher with no step
/// running. `None` when the queue cannot be read, which the caller takes the
/// way [`anything_running_for_stop`] takes a failed read: as a reason to ask.
pub(crate) fn queued_for_stop(repo: &Repo) -> Option<usize> {
    let tasks = repo.tasks().ok()?;
    Some(
        tasks
            .iter()
            .filter(|task| task.stage() == crate::pipeline::QUEUED)
            .count(),
    )
}

/// Resume every task a stop's interrupt parked — [`crate::task::Frontmatter::
/// parked_by_stop`] set and still on `paused` — through [`resume_task`],
/// the same code the board's `r` sends one row through, which spends the
/// mark. Called by `spoolway dispatch` once it holds the lock and before its
/// first pass, so a start from the dispatch tab and one typed at a terminal
/// both resume them. A task a person paused with `pause`, or interrupted by
/// hand in its pane, carries no mark and stays where it is.
///
/// One task that will not resume does not hold the rest back, nor the start:
/// each failure comes back as a problem line for the caller to report, and
/// that task keeps its mark for the next start to try again.
pub(crate) fn resume_stop_parked(repo: &Repo, pipelines: &Pipelines) -> Result<Vec<Problem>> {
    let mut problems = Vec::new();
    for task in repo.tasks()? {
        if task.stage() != crate::pipeline::PAUSED || !task.front.parked_by_stop {
            continue;
        }
        if let Err(err) = resume_task(repo, pipelines, task.id()) {
            problems.push(
                Problem::new(
                    Kind::ResumeFailed,
                    format!("could not resume what stopping interrupted: {err:#}"),
                )
                .task(task.id()),
            );
        }
    }
    Ok(problems)
}

/// Who is parking a task, which decides the Status Log line and whether the
/// park carries a stop's mark. See [`park_under_lock`].
#[derive(Clone, Copy)]
pub(crate) enum ParkedBy {
    /// A person's `pause` on the board.
    Board,
    /// A dispatching stop, marked so the next start resumes the task — see
    /// [`interrupt_for_stop`].
    Stop,
    /// `spoolway queue pause`, for a person with no board in front of them.
    QueuePause,
}

/// Park one task by id: read, [`park`] and save under the same per-task
/// lock a lane's `spoolway report` and the dispatcher's own `persist` take,
/// so the park cannot land in the middle of either one's read-modify-write
/// and lose it — or be lost to it. Read fresh under the lock rather than
/// from the queue as the board last saw it, and silent about a task the
/// queue no longer has, or one already stopped on `paused`: a stop walks
/// every running step, and one row archived since it read the queue must
/// not leave the rest unparked (jobs review finding 5). A task already on
/// `paused` is left alone because [`park`] would overwrite `parked_from`
/// with `paused`, and `resume` could then only land back on `paused`.
/// Shared by the board's `pause`, a stop and `spoolway queue pause`, so a rule
/// learned by one reaches the others; a caller that must refuse a task the
/// queue no longer has checks for it first, as `queue_pause` does.
/// `by` picks the log line and, for a stop, sets the mark. The answer says
/// what was found under the lock, so a caller that reports the pause says
/// what happened rather than what it read before taking the lock.
pub(crate) fn park_under_lock(repo: &Repo, id: &str, by: ParkedBy) -> Result<Parked> {
    let _task_lock = crate::lock::TaskLock::acquire(&repo.task_lock_file(id));
    let Ok(mut task) = repo.task(id) else {
        return Ok(Parked::Gone);
    };
    if task.stage() == crate::pipeline::PAUSED {
        return Ok(Parked::Paused);
    }
    // A hook-failed task is already held for a person, and parking it would
    // move it off the stage that tells `spoolway resume` to rerun its hook.
    if task.stage() == crate::pipeline::HOOK_FAILED {
        return Ok(Parked::HookFailed);
    }
    match by {
        ParkedBy::Stop => {
            park(&mut task, "interrupted when dispatching stopped", false);
            task.front.parked_by_stop = true;
        }
        ParkedBy::Board => park(&mut task, "paused from the board", false),
        ParkedBy::QueuePause => park(&mut task, "paused via `spoolway queue pause`", false),
    }
    task.save()?;
    Ok(Parked::Paused)
}

/// What [`park_under_lock`] found once it held the task's lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Parked {
    /// On `paused` now, parked by this call or already there before it.
    Paused,
    /// Left on `hook_failed`, where `spoolway resume` reruns its hook.
    HookFailed,
    /// The queue no longer has the task.
    Gone,
}

/// Send one task through `spoolway resume`'s body, as a person typing the
/// command would — [`crate::commands::resume_held_row`], not a second copy of
/// it. It differs in one way: a task on a live step is restarted rather than
/// refused, because a row holding an unanswered question stands on one.
/// Shared between the `(next)` row of `r`'s picker, `r` on a row it resumes
/// without a picker, and [`resume_stop_parked`], so none of them can resume
/// the same task a different way. `pub(crate)`: `spoolway queue resume` is
/// another caller, for a person with no board in front of them at all — see
/// `commands::queue::queue_resume`.
///
/// Silent about a task the queue no longer has — every caller has read it
/// fresh a moment before, so it knows the task is there, and racing a
/// second process that archived or removed it since is not this key's to
/// report.
/// The pipelines a key that moves task `id` routes on.
///
/// `pipelines` is the board's own, read from the files when the screen
/// opened. While a dispatcher runs, the task goes where that dispatcher's
/// copy says instead, the same as `spoolway resume` and `spoolway restart` —
/// or a pipeline edited since would send it to a step the run never loaded.
/// See `crate::pipeline_snapshot::for_task`.
fn routed_for<'a>(
    repo: &Repo,
    pipelines: &'a Pipelines,
    id: &str,
) -> Result<std::borrow::Cow<'a, Pipelines>> {
    Ok(
        match crate::pipeline_snapshot::for_task(repo, Some(id)).transpose()? {
            Some(routed) => std::borrow::Cow::Owned(routed),
            None => std::borrow::Cow::Borrowed(pipelines),
        },
    )
}

pub(crate) fn resume_task(repo: &Repo, pipelines: &Pipelines, id: &str) -> Result<()> {
    if repo.task(id).is_err() {
        return Ok(());
    }
    let routed = routed_for(repo, pipelines, id)?;
    let pipelines = &*routed;
    // `paused_at` is a gate passed, waiting to be sent on past it;
    // `parked_from` is a person's own interrupt, and `blocked_from` is a
    // real block — all three waiting to be sent back to where they stopped.
    // `parked_from` and `blocked_from` can both be set at once now: `pause` on
    // a `blocked` row writes `parked_from: blocked` beside the `blocked_from`
    // already there, and `resume_road` checks `parked_from` first, so
    // it is the one that decides — see `unpark`, which never touches
    // `blocked_from` and leaves it to route the task again once cleared.
    //
    // There is no guard on any of that here, because neither the fields nor
    // the stage can refuse anything any more. Two ordinary rows carry none
    // of the three:
    //
    //   * a park off `queued`, which had no step to record — see `park`; it
    //     sits on `paused` with all three absent, so refusing on absence
    //     would refuse a genuine park;
    //   * a task holding a person-answered *question*, which never reaches
    //     `paused` at all and is still standing on its own live step, so
    //     refusing on `stage()` would refuse that one instead.
    //
    // The two are the same shape as the race this used to catch — another
    // process answering the row since it was built — and nothing readable
    // here tells them apart. Firing `commands::resume` on a raced row is a
    // repeat, not a wrong move: it sends the task to the step it is already
    // going to. Whether the key does anything at all is decided before this
    // is reached, by the row's own `resumable`, read fresh at the keypress —
    // see `resume_cursor`, and `picker_gone_stale` for the picker's `enter`.
    //
    // This goes through `resume_held_row`, not `spoolway resume`'s own entry:
    // that one refuses a task on a live step, which is exactly this question row.
    //
    // Nothing here has to say which of the three, if any, applies:
    // `commands::resume` reads `paused_at.is_some()` itself to route a gate
    // one way and everything else the other, so naming a step here would
    // only risk disagreeing with it — see `resume_road`, which finds
    // `parked_from` and `blocked_from` on its own, falls back to `queued`
    // when a task that never started leaves every field `resume_target`
    // reads unset, and handles the question-pane case through
    // `resume_target`'s `last_report.step`: pressing `r` there restarts the
    // step the pane was never answered on.
    crate::commands::resume_held_row(
        repo,
        pipelines,
        &crate::cli::ResumeArgs {
            task: id.to_string(),
            stage: None,
            message: None,
            skip_hook: false,
        },
    )
}

/// Whether `task` has not started at all — still sitting on the pipeline's
/// own `queued` step, with no worktree cut and no lane ever begun. Such a
/// task is unqueued by moving its file alone; one further along has a
/// checkout to tear down first, and only once it has stopped — see
/// [`stopped_for_unqueue`].
pub(crate) fn not_started(task: &crate::task::Task) -> bool {
    task.stage() == crate::pipeline::QUEUED
}

/// Whether the task `id` is stopped in the sense unqueuing a started task
/// needs: parked on `paused`, `blocked` or `hook_failed`, with no agent lane
/// mid-turn on it (an unblocker's included) and no worktree cut going.
/// Teardown removes its checkout, so only a task nothing is moving may be
/// torn down while a dispatcher runs.
///
/// No check is made for a running command step. A parked stage is never a
/// command step, since a pipeline's `blocked` step may not run a command, so
/// the only command that can still be going is one an earlier step left in the
/// background. Nothing is moving the task on its account, and the teardown
/// stops it before the checkout goes.
///
/// A task that is not in `tasks` is not stopped.
pub(crate) fn stopped_for_unqueue(
    repo: &Repo,
    tasks: &[crate::task::Task],
    pipelines: &Pipelines,
    lanes: &[crate::mux::Lane],
    id: &str,
) -> bool {
    let Some(idx) = tasks.iter().position(|t| t.id() == id) else {
        return false;
    };
    let parked = [
        crate::pipeline::PAUSED,
        crate::pipeline::BLOCKED,
        crate::pipeline::HOOK_FAILED,
    ]
    .contains(&tasks[idx].stage());
    parked
        && !live_agent_lane_tasks(repo, tasks, pipelines, lanes).contains(&idx)
        && crate::cut::running(repo, id).is_none()
}

/// The not-started tasks that come after `id` in its group: every one that
/// reaches it through `depends_on`, however many hops away, in the order
/// [`unqueue_chain`] lists them. They cannot run without `id`, so unqueuing it
/// carries them to pending with it.
pub(crate) fn unqueue_dependents(tasks: &[crate::task::Task], id: &str) -> Vec<String> {
    unqueue_chain(tasks, id)
        .into_iter()
        .skip(1)
        .map(|entry| entry.id)
        .collect()
}

/// The routine file a started routine copy `task` was made from, when
/// unqueuing it deletes the copy rather than carrying it to pending: the
/// routine still exists, and no task in `drafted` (see [`drafted_in_batch`]
/// over `dependents`) depends on the copy. A drafted dependent keeps its
/// `depends_on:` naming the copy, so the copy is carried with it, or that
/// draft would name a task that is nowhere.
///
/// The started task's own counterpart of [`deleted_on_unqueue`]:
/// [`drafted_in_batch`] reads only tasks that have not started, so it cannot
/// answer for this one. `spoolway queue unqueue` deletes by it and
/// the board's `unqueue` panel marks the copy by it, so the two agree.
pub(crate) fn stopped_routine_file(
    repo: &Repo,
    tasks: &[crate::task::Task],
    task: &crate::task::Task,
    dependents: &[String],
    drafted: &[String],
) -> Option<PathBuf> {
    task.routine()
        .and_then(|routine| crate::commands::routine_file(repo, routine))
        .filter(|_| {
            !dependents.iter().any(|dependent| {
                drafted.contains(dependent)
                    && tasks.iter().any(|t| {
                        t.id() == dependent && t.front.depends_on.iter().any(|d| d == task.id())
                    })
            })
        })
}

/// A task left at the end of its group by an unqueue that has already gone
/// past `last:` steps it never ran: what the `unqueue` panel warns about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkippedLast {
    /// The task's [`crate::task::Task::display_name`].
    pub(crate) task: String,
    /// Its `last:` steps it is past, in pipeline order.
    pub(crate) steps: Vec<String>,
}

/// Every task that unqueuing `ids` leaves at the end of its group after it
/// walked past its `last:` steps, with those steps.
///
/// A task walks past a `last:` step while a task after it in its group still
/// runs one — see [`crate::dispatch::walk_past`]. Nothing records that it
/// did, so it is worked out from the queue: a task some task in `ids`
/// depends on, outside `ids` and in the queue or the archive, counts when the
/// open tasks held its `last:` steps back before the unqueue and none will
/// once `ids` are gone. Of its pipeline's `last:` steps its `skip:` does not
/// name, those it is past are named — see [`past_on_route`]. A done or
/// archived task is past them all.
///
/// Nothing reruns a step named here. The panel only says no task is left to
/// run it.
pub(crate) fn skipped_last_steps(
    repo: &Repo,
    pipelines: &Pipelines,
    tasks: &[crate::task::Task],
    ids: &[String],
) -> Vec<SkippedLast> {
    let gone = |id: &str| ids.iter().any(|g| g == id);
    let remaining: Vec<crate::task::Task> =
        tasks.iter().filter(|t| !gone(t.id())).cloned().collect();
    let before = crate::graph::Graph::build(tasks, &repo.archive_dir());
    let after = crate::graph::Graph::build(&remaining, &repo.archive_dir());
    let mut looked_at: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for dep in tasks
        .iter()
        .filter(|t| gone(t.id()))
        .flat_map(|t| &t.front.depends_on)
    {
        if gone(dep) || looked_at.contains(&dep.as_str()) {
            continue;
        }
        looked_at.push(dep);
        let Ok(left) = repo.task(dep) else {
            continue;
        };
        let held = |tasks: &[crate::task::Task], graph: &crate::graph::Graph| {
            crate::dispatch::same_group_dependents(repo, pipelines, tasks, graph, &left) > 0
        };
        if !held(tasks, &before) || held(&remaining, &after) {
            continue;
        }
        let Ok(pipeline) = pipelines.for_task(&left) else {
            continue;
        };
        let in_queue = tasks.iter().any(|t| t.id() == left.id());
        let steps: Vec<String> = pipeline
            .steps
            .iter()
            .filter(|step| step.last && !left.front.skip.contains(&step.id))
            .filter(|step| !in_queue || past_on_route(pipeline, &left, &step.id))
            .map(|step| step.id.clone())
            .collect();
        if !steps.is_empty() {
            out.push(SkippedLast {
                task: left.display_name().to_string(),
                steps,
            });
        }
    }
    out
}

/// The sentences that name `skipped`, one per task and then the closing one:
/// the `unqueue` panel draws them as lines, and the command joins them into
/// one.
pub(crate) fn skipped_last_lines(skipped: &[SkippedLast]) -> Vec<String> {
    let mut lines: Vec<String> = skipped
        .iter()
        .map(|skipped| match skipped.steps.as_slice() {
            [step] => format!("{} is past its last: step {step}.", skipped.task),
            steps => format!(
                "{} is past its last: steps {}.",
                skipped.task,
                steps.join(", ")
            ),
        })
        .collect();
    if !lines.is_empty() {
        lines.push("unqueueing leaves no other task to run them.".to_string());
    }
    lines
}

/// Whether `task` is past `step` on `pipeline`'s route: `step` is on the
/// `on_pass` road from the pipeline's entry, and not on the one from where
/// the task stands now, so a pass from here never reaches it. A task on
/// `done`, or held by its `done` hook, is past every step.
///
/// Where a task stands is its stage when that is a step. A task parked on
/// `paused` stands on the step `parked_from` names, and one parked anywhere
/// else on the step [`crate::commands::resume_target`] sends it back to;
/// a task that never started stands at the entry. Only `on_pass` is
/// followed, since passing is how a task reaches the end of its pipeline: a
/// step a failure sends it to leads back onto that road through its own
/// `on_pass`.
fn past_on_route(
    pipeline: &crate::pipeline::Pipeline,
    task: &crate::task::Task,
    step: &str,
) -> bool {
    let stage = task.stage();
    let done_hook = stage == crate::pipeline::HOOK_FAILED
        && task.front.hook_paused.as_deref() == Some(crate::pipeline::DONE);
    if stage == crate::pipeline::DONE || done_hook {
        return true;
    }
    let at = if pipeline.step(stage).is_some() {
        stage.to_string()
    } else {
        task.front
            .parked_from
            .clone()
            .filter(|from| stage == crate::pipeline::PAUSED && pipeline.step(from).is_some())
            .unwrap_or_else(|| crate::commands::resume_target(task, pipeline))
    };
    // A position that is no step — `queued`, for a task that never started —
    // is the entry: everything is still ahead of it.
    let at = match pipeline.step(&at) {
        Some(_) => at,
        None => pipeline.entry().to_string(),
    };
    let road = |from: &str| {
        let mut road = vec![from.to_string()];
        // Bounded by the step count, so `on_pass` wiring that cycles cannot
        // loop here.
        for _ in 0..pipeline.steps.len() {
            match pipeline.next_running_step(road.last().map_or("", String::as_str)) {
                Some(next) if !road.iter().any(|s| s == next) => road.push(next.to_string()),
                _ => break,
            }
        }
        road
    };
    road(pipeline.entry()).iter().any(|s| s == step) && !road(&at).iter().any(|s| s == step)
}

/// [`BoardMode::ConfirmUnqueue`]'s state: everything its panel says, read
/// once when it opened by [`unqueue_confirm`]. `enter` builds it again and
/// acts only when the two are equal, `error` aside — see
/// [`Board::answer_unqueue`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct UnqueueConfirm {
    /// The task under the cursor first, then every task after it in its
    /// group — see [`unqueue_chain`]. Each entry's `routine_file` marks a
    /// routine copy the answer deletes instead of carrying.
    chain: Vec<ChainEntry>,
    /// This run's own [`Repo::pending_dir`], where the tasks land.
    dir: PathBuf,
    /// The head has left `queued`, so the answer tears its checkout down
    /// through [`crate::commands::unqueue_stopped`].
    started: bool,
    /// What the panel says about the head's own run — see [`UnqueueLead`].
    lead: UnqueueLead,
    /// The tasks left at the end of their group past `last:` steps they never
    /// ran — see [`skipped_last_steps`].
    skipped_last: Vec<SkippedLast>,
    /// Why `enter` did nothing, when it did nothing.
    error: Option<String>,
}

/// The task the `unqueue` panel is about: the head of its chain.
fn head_id(confirm: &UnqueueConfirm) -> &str {
    confirm.chain.first().map_or("", |head| head.id.as_str())
}

/// The first thing the `unqueue` panel says, about the task under the
/// cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnqueueLead {
    /// Nothing has run for it: it never left `queued`, or was paused off it
    /// before anything was cut.
    NothingRan,
    /// It has a branch or a worktree of its own, which the answer deletes for
    /// good.
    Deletes,
    /// Something ran for it, but it has no branch or worktree the answer
    /// deletes: it ran in a checkout it borrowed, which stays. Neither line
    /// is true of it, so the panel says neither.
    Neither,
}

/// The lanes the `unqueue` panel for task `id` is read against: `list`'s
/// answer when `id` has started, and none, without asking `list`, when it
/// has not or has left the queue. Only a started task can have a lane at
/// work, so a multiplexer that will not list its lanes keeps no task that
/// never started from being unqueued.
fn unqueue_lanes(
    tasks: &[crate::task::Task],
    id: &str,
    list: impl FnOnce() -> Result<Vec<crate::mux::Lane>>,
) -> Result<Vec<crate::mux::Lane>> {
    match tasks.iter().find(|t| t.id() == id) {
        Some(task) if !not_started(task) => list(),
        _ => Ok(Vec::new()),
    }
}

/// The `unqueue` panel for task `id`, from the queue `tasks` and the
/// multiplexer's `lanes`: `None` when `id` is not in the queue, or has
/// started and is not [`stopped_for_unqueue`].
///
/// Which routine copies the answer deletes is read through the same rules
/// it deletes by — [`drafted_in_batch`] and [`deleted_on_unqueue`] for the
/// tasks that have not started, [`stopped_routine_file`] for a started head —
/// so the panel names exactly what it will do.
fn unqueue_confirm(
    repo: &Repo,
    pipelines: &Pipelines,
    tasks: &[crate::task::Task],
    lanes: &[crate::mux::Lane],
    id: &str,
) -> Result<Option<UnqueueConfirm>> {
    let Some(head) = tasks.iter().find(|t| t.id() == id) else {
        return Ok(None);
    };
    let started = !not_started(head);
    if started && !stopped_for_unqueue(repo, tasks, pipelines, lanes, id) {
        return Ok(None);
    }
    let mut chain = unqueue_chain(tasks, id);
    let ids: Vec<String> = chain.iter().map(|e| e.id.clone()).collect();
    let drafted = drafted_in_batch(repo, &ids)?;
    for entry in &mut chain {
        let Some(task) = tasks.iter().find(|t| t.id() == entry.id) else {
            continue;
        };
        let routine_file = match entry.id == id && started {
            true => stopped_routine_file(repo, tasks, task, &ids[1..], &drafted),
            false => deleted_on_unqueue(repo, task, &drafted),
        };
        // Shown relative to the checkout the routines are read from, as
        // `.spoolway/routines/...`; a routine directory outside it (a
        // workspace clone's) keeps its full path for the panel to shorten.
        entry.routine_file = routine_file.map(|path| {
            path.strip_prefix(&repo.checkout)
                .map(Path::to_path_buf)
                .unwrap_or(path)
        });
    }
    Ok(Some(UnqueueConfirm {
        chain,
        dir: repo.pending_dir(),
        started,
        lead: unqueue_lead(repo, head),
        skipped_last: skipped_last_steps(repo, pipelines, tasks, &ids),
        error: None,
    }))
}

#[cfg(test)]
impl UnqueueConfirm {
    /// The panel for `chain` with nothing started: what the panel drew
    /// before a started task could be unqueued.
    fn unstarted(chain: &[ChainEntry], dir: &Path) -> UnqueueConfirm {
        UnqueueConfirm {
            chain: chain.to_vec(),
            dir: dir.to_path_buf(),
            started: false,
            lead: UnqueueLead::NothingRan,
            skipped_last: Vec::new(),
            error: None,
        }
    }
}

/// What unqueuing `task` deletes for good: its local branch when one exists,
/// and the worktree it cut when that directory is still there. `None` for a
/// task that borrowed its checkout, which the teardown spares, and for one
/// with neither. A worktree a person already removed by hand is not listed,
/// since nothing is left for the teardown to delete.
///
/// The panel's [`unqueue_lead`] and the command's `deleted branch` line both
/// read this, so the two cannot disagree about what is deleted.
fn unqueue_deletes(
    repo: &Repo,
    task: &crate::task::Task,
) -> Option<(Option<String>, Option<PathBuf>)> {
    let branch = task
        .front
        .branch
        .as_deref()
        .filter(|branch| {
            repo.git(&[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ])
            .is_ok()
        })
        .map(str::to_string);
    let worktree = task
        .front
        .worktree_path
        .clone()
        .filter(|path| path.exists());
    (!task.front.borrowed && (worktree.is_some() || branch.is_some())).then_some((branch, worktree))
}

/// The line `spoolway queue unqueue` prints once it has deleted `task`'s
/// branch or worktree, read before the teardown removes them. `None` when it
/// deletes neither, which is when the panel's [`unqueue_lead`] is not
/// [`UnqueueLead::Deletes`].
pub(crate) fn unqueue_deletion_line(repo: &Repo, task: &crate::task::Task) -> Option<String> {
    let (branch, worktree) = unqueue_deletes(repo, task)?;
    Some(match (branch, worktree) {
        (Some(branch), Some(_)) => format!("deleted branch {branch} and its worktree"),
        (Some(branch), None) => format!("deleted branch {branch}"),
        (None, Some(path)) => format!("deleted worktree {}", path.display()),
        (None, None) => return None,
    })
}

/// What the `unqueue` panel says first about `task`. It deletes the task's
/// worktree when it cut one, and its branch when that is a local branch:
/// the same two the teardown takes, neither of them for a borrowed checkout
/// — see [`crate::dispatch::Dispatcher::tear_down_stopped`]. A task paused
/// off `queued` has started by stage but has neither, and nothing has run
/// for it.
fn unqueue_lead(repo: &Repo, task: &crate::task::Task) -> UnqueueLead {
    if unqueue_deletes(repo, task).is_some() {
        UnqueueLead::Deletes
    } else if task.front.worktree_path.is_none() && task.front.last_report.is_none() {
        UnqueueLead::NothingRan
    } else {
        UnqueueLead::Neither
    }
}

/// One task in a `unqueue`-panel's chain: its id, and — for everything but the
/// chain's own head — the ids elsewhere in the chain its own `depends_on`
/// names, for [`view::unqueue_confirm_panel`]'s "(depends on ...)"
/// annotation. Empty for the head, which by construction depends on nothing
/// else in its own chain — the chain is exactly what depends on *it*.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChainEntry {
    id: String,
    /// [`crate::task::Task::display_name`]: the routine's name for a copy,
    /// the id otherwise — what the board shows for the row.
    name: String,
    depends_on: Vec<String>,
    /// The routine file this copy was made from, when the unqueue deletes it
    /// rather than writing it to pending — see [`deleted_on_unqueue`].
    /// Relative to the checkout when the file is inside it. `None` from
    /// [`unqueue_chain`], which reads no routine files; [`unqueue_confirm`]
    /// fills it in.
    routine_file: Option<PathBuf>,
}

/// `id`, then every not-started task that reaches it through `depends_on`,
/// however many hops away — what `unqueue`'s panel lists and unqueues
/// together, each to pending or, for a routine copy, deleted (see
/// [`deleted_on_unqueue`]). Breadth first, each new level sorted by id, so the
/// panel reads the way a person would explain the chain: the task under the
/// cursor, then what leans on it, then what leans on that.
///
/// Only a task that has not started can lean on a still-`queued` one at all
/// — see [`crate::graph::Graph::ready`] — so the walk never has to reason
/// about a task already running: everything it finds by chasing
/// `depends_on` backwards is itself fair game for the same carry.
fn unqueue_chain(tasks: &[crate::task::Task], id: &str) -> Vec<ChainEntry> {
    let mut ids: Vec<String> = vec![id.to_string()];
    let mut frontier: Vec<String> = vec![id.to_string()];
    while !frontier.is_empty() {
        let mut found: Vec<String> = tasks
            .iter()
            .filter(|t| not_started(t) && !ids.contains(&t.id().to_string()))
            .filter(|t| t.front.depends_on.iter().any(|d| frontier.contains(d)))
            .map(|t| t.id().to_string())
            .collect();
        if found.is_empty() {
            break;
        }
        found.sort();
        found.dedup();
        ids.extend(found.iter().cloned());
        frontier = found;
    }
    ids.iter()
        .map(|entry_id| {
            let depends_on = if entry_id == id {
                Vec::new()
            } else {
                tasks
                    .iter()
                    .find(|t| t.id() == entry_id)
                    .map(|t| {
                        t.front
                            .depends_on
                            .iter()
                            .filter(|d| ids.contains(d))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default()
            };
            ChainEntry {
                id: entry_id.clone(),
                name: tasks
                    .iter()
                    .find(|t| t.id() == entry_id)
                    .map_or(entry_id.as_str(), |t| t.display_name())
                    .to_string(),
                depends_on,
                routine_file: None,
            }
        })
        .collect()
}

/// Move one task from the queue back to pending (or delete a routine copy, see
/// below), dropping every
/// [`crate::commands::RESERVED_KEYS`] field from its frontmatter so `queue
/// add --from` accepts it exactly as it would a task that had never been
/// queued — the same fields `queue_add::parse_submission` refuses to see set
/// on a task coming in.
///
/// `Task::save` cannot do this alone: `stage` is a plain `String` with no
/// `skip_serializing_if`, so it always round-trips, and it is one of the
/// keys that has to disappear entirely rather than clear to empty. The
/// frontmatter goes through a bare YAML mapping instead, exactly as
/// `parse_submission` reads one coming in, so the same keys that task
/// path refuses are the ones this path removes.
///
/// Re-reads `id` fresh rather than trusting whatever `Task` a caller already
/// has — the same reason [`resume_task`] does — and checks `not_started`
/// again before touching anything: a task this key already refused a moment
/// ago, or one a second process moved on since the panel opened, is left
/// exactly where it is rather than risk carrying an archived task back
/// to pending.
///
/// A copy of a routine whose routine file still exists is deleted rather than
/// carried: the routine is still in `.spoolway/routines/` for the routines tab
/// to queue again, so a draft in pending would be a duplicate of it. The copy
/// is carried as any other task when that file is gone, because the copy is
/// then the only record of the task. The rule is decided per task, so a batch
/// that mixes both kinds treats each its own way; [`drafted_in_batch`] names the
/// one exception, a copy that a task drafted alongside it depends on.
///
/// Tests only: the board and `spoolway queue unqueue` both unqueue a chain, so
/// they call [`unqueue_in`] with the batch's [`drafted_in_batch`].
#[cfg(test)]
pub(crate) fn unqueue_task(repo: &Repo, id: &str) -> Result<Unqueued> {
    unqueue_in(repo, id, &[])
}

/// The ids in `ids` that [`unqueue_in`] must write to pending, whatever they
/// are, when the whole of `ids` is unqueued together.
///
/// A routine copy is deleted only if nothing drafted in the same batch
/// depends on it. A drafted dependent keeps its `depends_on:` naming the copy,
/// and `queue add` refuses a task whose dependency is in neither the queue nor
/// the archive, so deleting the copy would leave that draft stuck until a
/// person edited it. Carried to pending together, both queue again as they did
/// before. The same holds up the chain: a copy kept for a dependent that is
/// itself drafted is a drafted dependent for the copy under it.
pub(crate) fn drafted_in_batch(repo: &Repo, ids: &[String]) -> Result<Vec<String>> {
    let tasks = repo.tasks()?;
    let in_batch: Vec<&crate::task::Task> = tasks
        .iter()
        .filter(|t| ids.iter().any(|id| id == t.id()) && not_started(t))
        .collect();
    let deletable = |t: &crate::task::Task| {
        t.routine()
            .and_then(|routine| crate::commands::routine_file(repo, routine))
            .is_some()
    };
    // Every task in the batch that will be written to pending. Grown until no
    // copy is left that one of them depends on.
    let mut drafted: Vec<&str> = in_batch
        .iter()
        .filter(|t| !deletable(t))
        .map(|t| t.id())
        .collect();
    loop {
        let before = drafted.len();
        for t in &in_batch {
            let needed = in_batch.iter().any(|d| {
                drafted.contains(&d.id()) && d.front.depends_on.iter().any(|x| x == t.id())
            });
            if needed && !drafted.contains(&t.id()) {
                drafted.push(t.id());
            }
        }
        if drafted.len() == before {
            break;
        }
    }
    Ok(drafted.into_iter().map(str::to_string).collect())
}

/// Move one task of a batch that has not started from the queue back to
/// pending through [`carry_to_pending`], or delete it when it is a routine
/// copy whose file still exists ([`deleted_on_unqueue`]). `drafted` is
/// [`drafted_in_batch`]'s answer for the whole batch, and a routine copy in it
/// is written to pending rather than deleted.
///
/// The task is read fresh under its lock and left alone when it has started
/// since the caller looked, with [`Unqueued::Untouched`].
pub(crate) fn unqueue_in(repo: &Repo, id: &str, drafted: &[String]) -> Result<Unqueued> {
    // The same per-task lock the dispatcher and `spoolway report` take, so
    // this rename cannot land in the middle of one of their read-modify-
    // writes. See [`crate::lock::TaskLock`] and review finding 49.
    let _task_lock = crate::lock::TaskLock::acquire(&repo.task_lock_file(id));

    let Ok(task) = repo.task(id) else {
        return Ok(Unqueued::Untouched);
    };
    if !not_started(&task) {
        return Ok(Unqueued::Untouched);
    }
    // A task still on `queued` may have its worktree being cut. Ended before
    // the task leaves: afterwards the dispatcher's sweep no longer reaches
    // it, and a cut that finished on its own would leave a checkout and a
    // branch for the next queue of this task to trip over.
    crate::cut::stop_and_reclaim(repo, id, "unqueue it again")?;
    if let Some(routine_file) = deleted_on_unqueue(repo, &task, drafted) {
        std::fs::remove_file(&task.path)
            .with_context(|| format!("removing {}", task.path.display()))?;
        // The same teardown `carry_to_pending` ends with: left behind, the
        // next queue of the routine would read this copy's old exit codes.
        crate::tracking::stop_and_reclaim(repo, task.id());
        return Ok(Unqueued::Deleted { routine_file });
    }
    // The reason goes to the problem log rather than breaking the board
    // loop this runs inside: the row simply stays queued.
    match carry_to_pending(repo, &task)? {
        Some(dest) => Ok(Unqueued::Drafted(dest)),
        None => {
            crate::problem_log::append(
                repo,
                &crate::problem_log::Problem::new(
                    crate::problem_log::Kind::UnqueueSkipped,
                    "did not unqueue: a newer draft is already in the pending directory",
                )
                .task(id),
            );
            Ok(Unqueued::NewerDraft)
        }
    }
}

/// The routine file `task` was copied from, when [`unqueue_in`] deletes it
/// rather than writing it to pending: `task` is a copy of a routine whose
/// file still exists, and `drafted` (see [`drafted_in_batch`]) does not keep
/// it. `None` for every task that goes to pending instead.
///
/// The one place that rule is read, so the board's `unqueue` panel cannot
/// promise a deletion the unqueue it confirms would not make.
pub(crate) fn deleted_on_unqueue(
    repo: &Repo,
    task: &crate::task::Task,
    drafted: &[String],
) -> Option<PathBuf> {
    task.routine()
        .and_then(|routine| crate::commands::routine_file(repo, routine))
        .filter(|_| !drafted.iter().any(|d| d == task.id()))
}

/// The ids of `ids` that [`unqueue_in`] writes to pending rather than
/// deleting, for a chain of tasks that have not started: the ones a draft
/// already in pending would stop. An id the queue no longer has is left out,
/// since there is nothing of it to carry.
pub(crate) fn carried_to_pending(
    repo: &Repo,
    tasks: &[crate::task::Task],
    ids: &[String],
    drafted: &[String],
) -> Vec<String> {
    ids.iter()
        .filter(|id| {
            tasks
                .iter()
                .find(|t| t.id() == id.as_str())
                .is_some_and(|t| deleted_on_unqueue(repo, t, drafted).is_none())
        })
        .cloned()
        .collect()
}

/// The first of `carried` that already has a draft in pending, and the path
/// of that draft: the one thing that makes [`carry_to_pending`] stop short.
/// Asked of the whole chain before anything in it moves, so a draft under a
/// task near the end cannot leave the head in pending and a task after it
/// queued with a `depends_on:` that names nothing.
pub(crate) fn draft_in_the_way(repo: &Repo, carried: &[String]) -> Option<(String, PathBuf)> {
    carried.iter().find_map(|id| {
        let dest = repo.pending_dir().join(format!("{id}.md"));
        dest.exists().then(|| (id.clone(), dest))
    })
}

/// What [`unqueue_in`] did, for the command that tells a person.
pub(crate) enum Unqueued {
    /// Written to pending at this path, the queue file removed.
    Drafted(PathBuf),
    /// A routine copy removed outright; `routine_file` is the routine it was
    /// copied from, still under `.spoolway/routines/`.
    Deleted { routine_file: PathBuf },
    /// Left queued: a task already sits in pending under this id.
    NewerDraft,
    /// Nothing changed: the task is gone or has started.
    Untouched,
}

/// The move itself, shared with `spoolway queue unqueue`: `task`'s task
/// written to pending with every reserved key and the dispatcher's pause
/// records dropped, except that a `gate_at:` which already fired is written
/// back, then its queue file removed and its hook runs under `tracking/`
/// stopped and reclaimed. The caller decides whether `task` may
/// go — [`unqueue_in`] only carries a task that has not started, and
/// `commands::queue::unqueue_stopped`, which the board's `unqueue` and
/// `queue unqueue` run on a stopped task, one whose checkout it has
/// just torn down — and holds the task's lock while it does.
///
/// `None` when a task already sits in `pending/` under this id: that is
/// a newer draft — a producer re-ran over work already submitted — and
/// putting the queued copy back on top of it would silently lose that
/// draft. Nothing is touched in that case.
pub(crate) fn carry_to_pending(repo: &Repo, task: &crate::task::Task) -> Result<Option<PathBuf>> {
    let id = task.id();
    let dest = repo.pending_dir().join(format!("{id}.md"));
    if dest.exists() {
        return Ok(None);
    }
    let mut front = serde_norway::to_value(&task.front)
        .with_context(|| format!("serialising {id}'s frontmatter"))?;
    if let serde_norway::Value::Mapping(map) = &mut front {
        for key in crate::commands::RESERVED_KEYS {
            map.remove(*key);
        }
        // `starts_from:` is a person's to set, but once a worktree has been
        // cut spoolway has stamped it with the branch it used, and nothing
        // tells that apart from a person's value. Carried back, the stamp
        // would outrank a `base:` or `depends_on:` the person edits in the
        // pending copy, and pause the task over a branch they never chose.
        // The start kept the person's own value in `starts_from_given`, so
        // that is what goes back, and the stamp is dropped. A cut task with
        // none, queued before the field existed or without a `starts_from:`,
        // comes back with none. An uncut task has neither `run` nor
        // `base_commit`, so its value was never stamped and survives as it is.
        if task.front.run.is_some() || task.front.base_commit.is_some() {
            map.remove("starts_from");
            if let Some(given) = &task.front.starts_from_given {
                map.insert("starts_from".into(), given.as_str().into());
            }
        }
        // The dispatcher's records of why it paused this task. They describe
        // the run being left behind, and a copy that kept `hook_paused` would
        // be sent straight to `done` by its first `resume`.
        map.remove("hook_paused");
        map.remove("hook_error");
        map.remove("missing_start_branch");
        map.remove("parent_work_tip");
        // A `gate_at:` that fired was cleared from the task so a loop back
        // onto the step would not gate twice, and `paused_at` with
        // `paused_by: schedule` is the mark it leaves. The person unqueueing
        // to redo the work wrote that gate, so it is written back and the
        // redo stops at the same step. A pause by any other mark is a
        // step's own `gate:` and is not turned into a `gate_at:`.
        if task.front.gate_at.is_none()
            && task.front.paused_by.as_deref() == Some(crate::commands::Gate::Schedule.as_str())
            && let Some(step) = &task.front.paused_at
        {
            map.insert("gate_at".into(), step.clone().into());
        }
    }
    let yaml =
        serde_norway::to_string(&front).with_context(|| format!("rendering {id}'s frontmatter"))?;
    let rendered = format!("---\n{yaml}---\n{}", task.body);
    crate::task::write_atomic(&dest, &rendered)
        .with_context(|| format!("writing {}", dest.display()))?;
    // Only once the pending copy is safely on disk — a crash before this
    // leaves the queue file in place, so the task is still queued rather
    // than lost between the two directories.
    std::fs::remove_file(&task.path)
        .with_context(|| format!("removing {}", task.path.display()))?;
    // The hook runs belong to the run just left, and one still going is
    // stopped first (see [`crate::tracking::stop_and_reclaim`]). Kept, the next queue would
    // find an exit code for `queued` and `started` already on disk, and
    // `tracking_gate` would read that old code as the new run's answer
    // without firing the hook again.
    crate::tracking::stop_and_reclaim(repo, task.id());
    Ok(Some(dest))
}

/// Park one task on `paused` with `parked_from` naming the step it was on —
/// the record `pause` leaves behind, read back by [`resume_task`] exactly as a
/// block's own `blocked_from` is, but never confused with one: `blocked_from`
/// is left untouched, since nothing here failed the way a block does. Never
/// touches `paused_at` either: this task passed no gate, so there is no step
/// to release it past, only one to send it back to.
///
/// Sets no `parked_from` at all when the task is still on `queued`: `queued`
/// is not a step any pipeline declares, so a `parked_from: queued` would
/// never match the step a launch is starting and would never be spent by
/// `finish_launch_bookkeeping` — it would sit in the task for the rest of the
/// run. `resume_target` already answers `queued` itself when nothing names a
/// step, which is where a task that never started belongs — see
/// [`build_rows`]'s `paused` arm, which reads the same answer to skip the
/// dependency and lane check a real step still needs.
///
/// Goes through [`crate::task::Task::set_stage_unbanked`] rather than
/// `set_stage`: the task never left `implement` (or wherever it was), so
/// arriving at `paused` and leaving it again are not laps of anything, and
/// counting them would let a `loop:` budget see two moves nothing routed.
///
/// `pub(crate)`, and taking `message` rather than hard-coding one, so
/// `dispatch::Dispatcher` can write the same two fields the same way for a
/// person's own Escape in a pane, or a lane it gave up on — see
/// `Dispatcher::park_after_interrupt` and `Dispatcher::tear_down_and_escalate`
/// — with a `## Status Log` line that says why *that* park happened, which is
/// not "paused from the board". `escalated` is the one difference between
/// those callers: `false` for a person's own keypress or Escape, `true` for a
/// lane `escalate_clock` gave up on — see [`crate::task::Frontmatter::
/// escalated`], which this sets alongside `parked_from`.
///
/// `parked_from` is left unset for a task parked off `queued`: it had not
/// started, so there is no step to send it back to, and `resume_task` puts
/// it back on `queued` itself instead. `escalated` is written either way —
/// it says why the park happened, not where it happened from.
pub(crate) fn park(task: &mut crate::task::Task, message: &str, escalated: bool) {
    if task.stage() != crate::pipeline::QUEUED {
        task.front.parked_from = Some(task.stage().to_string());
    }
    task.front.escalated = escalated;
    // Any park is a fresh one: a stop's mark left from an earlier stop must
    // not make the next start resume a task a person has since parked.
    task.front.parked_by_stop = false;
    task.set_stage_unbanked(crate::pipeline::PAUSED, message);
}

/// Tasks (by index into `tasks`) with a live agent lane at the step they are
/// on right now — exactly what `pause` sends an interrupt to.
///
/// Addressed by the task's own current step, the same way [`build_rows`]
/// finds a row's `live_lane`, rather than by parsing every lane name back
/// into a task and step the way [`slots_used`] does: a stale lane left over
/// from a step this task has since moved past must never be interrupted on
/// its behalf, and comparing against `task.stage()` directly is what rules
/// that out.
///
/// `pub(crate)`: `spoolway queue pause` reads this too, for the same
/// interrupt-before-park `pause` does — see `commands::queue::queue_pause`.
pub(crate) fn live_agent_lane_tasks(
    repo: &Repo,
    tasks: &[crate::task::Task],
    pipelines: &Pipelines,
    lanes: &[crate::mux::Lane],
) -> Vec<usize> {
    live_agent_lanes(repo, tasks, pipelines, lanes)
        .into_iter()
        .map(|(i, _)| i)
        .collect()
}

/// [`live_agent_lane_tasks`], with the lane each task was found by: the one
/// rule both answer on, so the board's `f` on a running row brings
/// forward exactly the lane `pause` would interrupt — see [`focus_target`]. A
/// stopped row with no step running finds its pane through [`stopped_pane`]
/// instead.
fn live_agent_lanes<'a>(
    repo: &Repo,
    tasks: &[crate::task::Task],
    pipelines: &Pipelines,
    lanes: &'a [crate::mux::Lane],
) -> Vec<(usize, &'a crate::mux::Lane)> {
    let mine = crate::dispatch::our_checkouts(repo, tasks);
    let kept = crate::dispatch::kept_lane_names(repo);
    let mut out = Vec::new();
    for (i, task) in tasks.iter().enumerate() {
        if task.stage() == crate::pipeline::PAUSED {
            continue;
        }
        let Ok(pipeline) = pipelines.for_task(task) else {
            continue;
        };
        let Some(step) = pipeline.step(task.stage()) else {
            continue;
        };
        if step.kind() != crate::pipeline::StepKind::Agent {
            continue;
        }
        let name = crate::mux::lane_name(task.stage(), task);
        if let Some(lane) = lanes.iter().find(|l| {
            l.name == name && !kept.contains(&name) && crate::dispatch::owns_cwd(&mine, &l.cwd)
        }) {
            out.push((i, lane));
        }
    }
    out
}

/// Every task on a command step whose run is still going — one half of what
/// [`live_aborts`] folds into its own list for the board's confirm panel,
/// the `AbortKind::Command` entries; the other half is [`live_agent_lane_tasks`].
///
/// `pub(crate)`: `spoolway queue pause` reads it directly rather than through
/// [`live_aborts`], since a running command step is the one case it cannot
/// just act on — killing one throws away whatever it was doing — so it
/// refuses instead of showing a panel nobody is there to answer; see
/// `commands::queue::queue_pause`.
pub(crate) fn running_command_steps(
    repo: &Repo,
    tasks: &[crate::task::Task],
    pipelines: &Pipelines,
) -> Vec<CommandRunning> {
    let runs = crate::command_step::Runs::new(&repo.commands_dir());
    let mut out = Vec::new();
    for task in tasks {
        if task.stage() == crate::pipeline::PAUSED {
            continue;
        }
        let Ok(pipeline) = pipelines.for_task(task) else {
            continue;
        };
        let Some(step) = pipeline.step(task.stage()) else {
            continue;
        };
        if step.kind() != crate::pipeline::StepKind::Command {
            continue;
        }
        let key = crate::command_step::Runs::key(task.stage(), task.id());
        if runs.state(&key) == crate::command_step::RunState::Running {
            out.push(CommandRunning {
                task: task.id().to_string(),
                step: task.stage().to_string(),
                elapsed: runs.elapsed(&key),
            });
        }
    }
    out
}

/// Where the cursor lands after moving `delta` rows from `current` among
/// `ids`, wrapping at either end. `None` only when there is nowhere to put
/// it — an empty board. Landing on the first row rather than nowhere both
/// when `current` is `None` — the cursor has never moved — and when it names
/// a task the board no longer shows, so a resort or a task's own state
/// change never strands the cursor on a row that is gone.
///
/// Row ids alone, rather than the rows themselves: a cursor move needs an
/// ordered list and nothing else, and the list it is given is the one the
/// last frame composed, rows scrolled out of view included — see
/// [`Board::drawn`].
fn shift_cursor(ids: &[String], current: Option<&str>, delta: i32) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    let next = match current.and_then(|id| ids.iter().position(|row| row == id)) {
        Some(at) => {
            let len = ids.len() as i32;
            (((at as i32 + delta) % len) + len) % len
        }
        None => 0,
    };
    Some(ids[next as usize].clone())
}

/// Whether the task `id` is drawn only inside its collapsed group's one row —
/// see [`Board::collapsed`]. `false` for a task not in `rows` at all.
fn on_collapsed_row(rows: &[Row], collapsed: &BTreeSet<String>, id: &str) -> bool {
    rows.iter()
        .find(|row| row.id == id)
        .is_some_and(|row| row.group() != NO_GROUP && collapsed.contains(row.group()))
}

/// The collapsed group the task `id` is folded into, by name, with every
/// one of its tasks in `rows`' own order: the rows its one row is drawn
/// from. `None` for a task with a row of its own, or one not in `rows`.
fn folded_group<'r>(
    rows: &'r [Row],
    collapsed: &BTreeSet<String>,
    id: &str,
) -> Option<(&'r str, Vec<&'r Row>)> {
    if !on_collapsed_row(rows, collapsed, id) {
        return None;
    }
    let group = rows.iter().find(|row| row.id == id)?.group();
    let members = rows.iter().filter(|row| row.group() == group).collect();
    Some((group, members))
}

/// The task a collapsed group's row speaks for, while the task `id` is folded
/// into that row: its [`lead_task`] over `rows`, the rule and the reading
/// the row's own cells and NEXT are drawn from. `None` while `id` has a row
/// of its own.
fn folded_lead<'r>(rows: &'r [Row], collapsed: &BTreeSet<String>, id: &str) -> Option<&'r Row> {
    folded_group(rows, collapsed, id).and_then(|(_, members)| lead_task(members))
}

/// Every distinct plan the tasks `ids` name, in `ids`' order, each task file
/// read again now from the queue or the archive — see
/// [`crate::commands::pending::plans_of`], the rule the queue screen's group
/// menu opens by too. A task neither holds adds nothing.
fn group_plans<'i>(repo: &Repo, ids: impl IntoIterator<Item = &'i str>) -> Vec<String> {
    let paths: Vec<PathBuf> = ids
        .into_iter()
        .filter_map(|id| repo.task(id).ok())
        .map(|task| task.path)
        .collect();
    crate::commands::pending::plans_of(paths.iter().map(PathBuf::as_path))
}

/// Whether every named group among `rows` is collapsed: what `c` does next
/// and what the key line calls it — see [`Board::toggle_all_groups`]. `None`
/// with no named group on the board, where `c` has nothing to fold; the
/// `no group` block never counts, having no row to fold into.
fn groups_folded(rows: &[Row], collapsed: &BTreeSet<String>) -> Option<bool> {
    let mut named = rows
        .iter()
        .map(Row::group)
        .filter(|group| *group != NO_GROUP)
        .peekable();
    named.peek()?;
    Some(named.all(|group| collapsed.contains(group)))
}

/// The stop `id` stands on among `rows`: its own row, or, for a task a
/// collapsed group hides, that group's first task — see [`cursor_stops`].
/// `id` itself for a task not in `rows`, which `shift_cursor` already treats
/// as no cursor at all.
fn stop_of<'r>(
    rows: impl IntoIterator<Item = &'r Row> + Clone,
    collapsed: &BTreeSet<String>,
    id: String,
) -> String {
    rows.clone()
        .into_iter()
        .find(|row| row.id == id)
        .map(Row::group)
        .filter(|group| *group != NO_GROUP && collapsed.contains(*group))
        .and_then(|group| rows.into_iter().find(|row| row.group() == group))
        .map_or(id, |first| first.id.clone())
}

/// The id of `group`'s first task in `rows`, the board's own order.
fn first_of_group(rows: &[Row], group: &str) -> Option<String> {
    rows.iter()
        .find(|row| row.group() == group)
        .map(|row| row.id.clone())
}

/// The rows `↑`/`↓` stop on, by id, in the board's order: every task row,
/// and one stop for each collapsed group, its first task standing for the
/// whole group — the task [`Board::settle_cursor`] keeps a cursor on that
/// group on.
fn cursor_stops<'r>(
    rows: impl IntoIterator<Item = &'r Row>,
    collapsed: &BTreeSet<String>,
) -> Vec<String> {
    let mut stops = Vec::new();
    let mut previous: Option<&str> = None;
    for row in rows {
        let folded = row.group() != NO_GROUP && collapsed.contains(row.group());
        let seen = previous == Some(row.group());
        previous = Some(row.group());
        if folded && seen {
            continue;
        }
        stops.push(row.id.clone());
    }
    stops
}

/// Where the cursor lands once an `unqueue` chain leaves the table together —
/// the nearest row `↓` would reach that survives the whole carry, not just the
/// row directly beneath the chain's head. Walks [`shift_cursor`] forward
/// until it lands outside `chain`, or wraps back onto the chain's own head,
/// at which point nothing in the table survives and the cursor clears —
/// see [`Board::on_key_unqueue_confirm`].
fn next_cursor_after_chain(ids: &[String], chain: &[ChainEntry]) -> Option<String> {
    let head = chain.first()?.id.as_str();
    let removed: HashSet<&str> = chain.iter().map(|e| e.id.as_str()).collect();
    let mut cursor = head.to_string();
    loop {
        let next = shift_cursor(ids, Some(&cursor), 1)?;
        if !removed.contains(next.as_str()) {
            return Some(next);
        }
        if next == head {
            return None;
        }
        cursor = next;
    }
}

/// A row per task, whatever needs a person first.
///
/// The board's own reading of the queue, available to anything that wants the
/// same answer without the redraw — `spoolway queue list`, above all. Reads the
/// task files and the live lane list, and writes nothing.
pub fn rows(repo: &Repo, pipelines: &Pipelines) -> Result<Vec<Row>> {
    rows_of(repo, pipelines, &repo.tasks()?)
}

/// [`rows`] over tasks the caller has already read. `spoolway queue list`
/// reads the queue once, for its rows and for the files that did not parse,
/// so a file edited between two reads cannot land in neither list or both.
pub fn rows_of(
    repo: &Repo,
    pipelines: &Pipelines,
    tasks: &[crate::task::Task],
) -> Result<Vec<Row>> {
    let graph = Graph::build(tasks, &repo.archive_dir());
    let mux = crate::mux::backend(repo)?;
    let lanes = mux.list_lanes().unwrap_or_default();
    let ledger = crate::usage::totals(repo);
    // A plain snapshot, not the live board: it holds no memory of a task's
    // last stage between calls, so it has nothing to tell "just arrived"
    // apart from "genuinely queued" with, and keeps reading the latter —
    // see `Board::arrived`.
    let mut rows = build_rows(repo, tasks, pipelines, &graph, &lanes, &ledger, None)?;
    rows.extend(opening_rows(repo, tasks));
    Ok(rows)
}

/// One row per routine firing that is waiting on its `open` hook. The firing
/// has minted its task ids but saved nothing, so no task file backs the row;
/// it is drawn from the hook's own run files, and goes the moment the hook
/// settles and the task takes its place in the queue.
fn opening_rows(repo: &Repo, tasks: &[crate::task::Task]) -> Vec<Row> {
    crate::tracking::opening(repo, tasks)
        .into_iter()
        .map(|(id, ran)| Row {
            id,
            routine: None,
            group: None,
            issue_url: None,
            after: None,
            stage: crate::pipeline::QUEUED.to_string(),
            arrivals: 0,
            pipeline: String::new(),
            state: State::Queued,
            depth: 0,
            steps_left: 0,
            dependents: 0,
            ctx: None,
            out: None,
            cost: None,
            lane_time: None,
            next: format!(
                "opening ticket {} (stopped at {})",
                crate::tracking::minutes(ran),
                crate::tracking::minutes(crate::tracking::OPEN_FETCH_TIMEOUT),
            ),
            resumable: false,
        })
        .collect()
}

/// Everything [`build`] read and computed once, for [`paint`] to draw from
/// as many times as a key or an idle tick asks for a frame with no new
/// reading behind it — see the `board-reader-thread` decision this split
/// exists for.
struct Snapshot {
    holder: Option<u32>,
    rows: Vec<Row>,
    load_problems: Vec<crate::task::LoadProblem>,
    totals: BTreeMap<String, view::GroupTotal>,
    finishing: Option<usize>,
    used: BTreeMap<String, usize>,
    model_used: BTreeMap<String, usize>,
    agent_model: BTreeMap<String, Vec<String>>,
    /// How many slots `reserve` holds on each cap, for the footer's
    /// `· <n> held` — see [`held_slots`].
    held: BTreeMap<crate::dispatch::Cap, usize>,
    active_jobs: Vec<crate::jobs::ActiveJob>,
    /// What a reload would load — see [`Waiting`]. Read here, off the key
    /// thread, rather than while painting, since it reads every pipeline
    /// file and `config.toml`.
    waiting: Waiting,
    /// The ids of the rows [`focus_target`] finds a pane for, which is what
    /// decides the footer's `[f] focus`. Read here, off the key thread,
    /// because the check can list the multiplexer's lanes, and a herdr call
    /// on every redraw would slow the board.
    focusable: BTreeSet<String>,
    /// What the task panel says about each row, by task id — see
    /// [`task_details`]. Read here, off the key thread, because a done row's
    /// Status Log is in its archived file.
    details: BTreeMap<String, view::TaskDetails>,
}

impl Snapshot {
    /// What a board draws before its first real reading has ever landed, or
    /// in place of one a failed reading could not replace — the same
    /// tolerance a failed frame gets today.
    fn empty() -> Snapshot {
        Snapshot {
            holder: None,
            rows: Vec::new(),
            load_problems: Vec::new(),
            totals: BTreeMap::new(),
            finishing: None,
            used: BTreeMap::new(),
            model_used: BTreeMap::new(),
            agent_model: BTreeMap::new(),
            held: BTreeMap::new(),
            active_jobs: Vec::new(),
            waiting: Waiting::default(),
            focusable: BTreeSet::new(),
            details: BTreeMap::new(),
        }
    }
}

/// What a reload would bring into the running dispatcher, kept as the two
/// lists it is read from rather than one joined list. The board's notice
/// names the kinds of change, and a kind read back from a name would take a
/// pipeline file called `config.toml.yml` for a config key.
#[derive(Debug, Default)]
struct Waiting {
    /// Every pipeline file edited since the running dispatcher loaded them
    /// — see [`crate::pipeline_snapshot::changed_since_start`].
    pipelines: Vec<String>,
    /// Every `config.toml` key whose edit waits for a reload — see
    /// [`crate::pipeline_snapshot::config_changed_since_start`].
    keys: Vec<String>,
}

impl Waiting {
    /// Whether a reload would load nothing at all.
    fn is_empty(&self) -> bool {
        self.pipelines.is_empty() && self.keys.is_empty()
    }
}

/// [`Reader<Snapshot>`] needs this to fall back on when its lock is
/// poisoned, or when a reading fails before the very first one has ever
/// landed — see [`Reader::start`]. Identical to [`Snapshot::empty`], kept
/// as a trait impl only because the generic reader is written against it
/// rather than a `Snapshot`-specific method.
impl Default for Snapshot {
    fn default() -> Snapshot {
        Snapshot::empty()
    }
}

/// What [`build`] carries forward from one reading to the next — the
/// board's own memory, same as it always was, just no longer living on
/// `Board` itself. Owned by the [`Reader`] thread for a hosted board, so it
/// moves once per reading there rather than once per frame; owned by
/// `Board` itself for a board whose own tests call [`Board::frame`]
/// directly, with nothing asynchronous about it.
struct Memory {
    stages: BTreeMap<String, String>,
    arrived: BTreeMap<String, Instant>,
    frozen: BTreeMap<String, Option<i64>>,
    jobs_next: Option<crate::jobs::ActiveJobsMemo>,
    /// The lane list the multiplexer last gave, kept for a reading whose
    /// listing times out — see [`board_lanes`].
    lanes: Vec<crate::mux::Lane>,
    /// The Status Log counts and complexity of each archived task a done
    /// row shows, keyed by id and the time it was archived, or `None` for a
    /// file that could not be read — see [`task_details`].
    archived: BTreeMap<(String, i64), Option<ArchivedDetails>>,
}

impl Memory {
    fn new() -> Memory {
        Memory {
            stages: BTreeMap::new(),
            arrived: BTreeMap::new(),
            frozen: BTreeMap::new(),
            jobs_next: None,
            lanes: Vec::new(),
            archived: BTreeMap::new(),
        }
    }
}

/// How long a reading waits for the multiplexer's lane list. A normal answer
/// takes milliseconds, so two seconds is far past healthy and short enough
/// that a hung herdr costs a reading little more than that.
const LANES_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The lane list a reading draws from. A listing that answers is kept; one
/// that times out is replaced by the last one that answered, so the board
/// keeps showing the last known lane states instead of freezing on herdr.
/// Any other failure reads as no lanes, as it always has, and leaves the kept
/// list alone. A first reading that times out has no earlier list to reuse,
/// so it reads as no lanes too. The next reading asks again either way.
fn board_lanes(mux: &dyn crate::mux::Mux, memory: &mut Memory) -> Vec<crate::mux::Lane> {
    match mux.list_lanes_within(LANES_LIMIT) {
        Ok(lanes) => {
            memory.lanes = lanes.clone();
            lanes
        }
        Err(e) if e.is::<crate::mux::ListTimedOut>() => memory.lanes.clone(),
        Err(_) => Vec::new(),
    }
}

/// One reading: the task files, the lane list, the lock, the ledger, the
/// archive and the command runs — every one of them a dispatch-tab frame
/// used to pay for again on every key before this, now read once here and
/// drawn from by [`paint`] as many times as asked. `holder` is taken as a
/// plain argument rather than read in here with the rest, because a test
/// drives this against a `Phase` of its own choosing rather than a lock file
/// it would have to fake — see [`Board::frame`].
fn build(
    repo: &Repo,
    pipelines: &Pipelines,
    holder: Option<u32>,
    memory: &mut Memory,
) -> Result<Snapshot> {
    // `cached_queue`, not `repo.tasks_and_problems()`: the board's own
    // per-file byte cache, so a reading over an unchanged queue parses
    // nothing — see `cached_queue`. `tasks_and_problems` stays the
    // uncached read of the dispatcher pass (`dispatch.rs`) and of `queue list`,
    // which must see a just-written file immediately and run far less often
    // than a reading.
    let (tasks, mut load_problems, _parsed) = cached_queue(&repo.queue_dir())?;
    // The archive check is a stat per task, not a parse, so it sits outside
    // the byte cache and runs on every reading.
    let tasks = crate::task::skip_archived_ids(tasks, &mut load_problems, &repo.archive_dir());
    let graph = Graph::build(&tasks, &repo.archive_dir());
    let mux = crate::mux::backend(repo)?;
    let lanes = board_lanes(&*mux, memory);

    // Each task's stage as this reading found it, against the last reading's,
    // so a stage that changed is seen the reading it changes.
    let mut current: BTreeMap<String, String> = BTreeMap::new();
    for task in &tasks {
        current.insert(task.id().to_string(), task.stage().to_string());
    }
    for (id, stage) in &current {
        if let Some(was) = memory.stages.get(id)
            && was != stage
        {
            // Starts this row's grace clock: `build_rows`' state arm reads it
            // back to tell a task that just handed off, with no lane up for
            // it yet, apart from one genuinely out of workers.
            memory.arrived.insert(id.clone(), Instant::now());
        }
    }
    memory.stages = current;
    // Dropped alongside `stages` above rather than left to grow forever: a
    // task done or archived never clears its own entry, and the dispatcher
    // stays up for weeks (the same kind of leak `forget_dead_live_sessions`,
    // below, prunes for the session cache).
    let stages = &memory.stages;
    memory.arrived.retain(|id, _| stages.contains_key(id));

    // Read once and shared: the rows want it for the OUT column and the
    // footer wants it for the spend, and it is the largest file the board
    // opens.
    let ledger = crate::usage::totals(repo);
    // One routing, one lane walk and one reading of the slot holds for the
    // whole frame: the rows' NEXT and the footer below both draw from them,
    // so the two cannot disagree about who holds a slot.
    let routing = route(repo, &tasks, pipelines);
    let slots = slots_used(repo, &tasks, &routing.pipelines, &lanes);
    let holds = held_slots(repo, &routing.pipelines, &tasks, &graph, &slots);
    let mut active_rows = rows_on(
        repo,
        &tasks,
        &routing,
        &graph,
        &lanes,
        &ledger,
        Some(&memory.arrived),
        &slots,
        &holds,
        holder.is_none(),
    )?;
    active_rows.extend(opening_rows(repo, &tasks));
    // How many steps are still working with no dispatcher up to move them on
    // — `None` while one holds the lock, whose rows read exactly as they
    // always have. See `finish_settled`.
    let finishing = if holder.is_none() {
        Some(finish_settled(
            repo,
            &tasks,
            &mut active_rows,
            &lanes,
            &mut memory.frozen,
        ))
    } else {
        memory.frozen.clear();
        None
    };

    // Archived tasks stay on the board, dimmed, only as long as their group
    // still has something in the queue — `done_rows` reads which groups
    // those are, and which of them are routines, off the active rows.
    let done = done_rows(repo, pipelines, &active_rows)?;
    let mut rows = active_rows;
    rows.extend(done);
    rows.sort_by(|a, b| a.key().cmp(&b.key()));

    let totals = group_totals(&ledger, &rows);

    // Slots: how many live lanes each profile is paying for, against its cap
    // — or, where the model a profile's lanes are running has `slots` of its
    // own, how many that model is paying for against its own cap instead.
    // Owned as `String`s rather than the borrowed `&str`s `slots_used`
    // itself hands back, so a `Snapshot` can outlive the `tasks` and
    // `pipelines` those borrows are tied to.
    let SlotsUsed {
        agents,
        models,
        agent_model,
        ..
    } = slots;
    let used = agents
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let model_used = models
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let agent_model = agent_model
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.into_iter().map(str::to_string).collect()))
        .collect();

    // The footer's count of each hold, off the very holds a running board's
    // NEXT was read from above. A stopped board's queued rows name no hold,
    // since the dispatcher is what they wait on.
    let held = holds
        .into_iter()
        .map(|(cap, groups)| (cap, groups.len()))
        .collect();

    // What the jobs row reads — every enabled job, ordered by next firing
    // — memoised, so a reading over an unchanged calendar does not re-scan
    // it for every enabled job.
    let active_jobs = crate::jobs::active_jobs_cached(repo, &mut memory.jobs_next);
    let waiting = Waiting {
        pipelines: crate::pipeline_snapshot::changed_since_start(repo),
        keys: crate::pipeline_snapshot::config_changed_since_start(repo),
    };
    let focusable = focusable_ids(
        repo,
        pipelines,
        &tasks,
        rows.iter().map(|row| row.id.as_str()),
        &*mux,
        &lanes,
    );
    let details = task_details(
        repo,
        pipelines,
        &routing.pipelines,
        &tasks,
        &rows,
        &mut memory.archived,
    );

    Ok(Snapshot {
        holder,
        rows,
        load_problems,
        totals,
        finishing,
        used,
        model_used,
        agent_model,
        held,
        active_jobs,
        waiting,
        focusable,
        details,
    })
}

/// The reading [`build`] does, kept off the key thread by a thread of its
/// own — see the `board-reader-thread` decision. Before this, every key on
/// the dispatch tab waited for a full read of the project, two `git` and one
/// `herdr` process included, before its frame was drawn, and keys typed
/// behind a slow read queued up behind it. Started lazily on a board's first
/// hosted frame, which reads once before anything draws. From then on every
/// key, the dispatch tab's idle tick and every entry to the tab ask for one
/// more reading, and a frame draws from [`Reader::latest`] without waiting
/// for it. A failed or slow reading leaves [`Reader::latest`] holding
/// whatever the last one landed.
///
/// Generic over what a reading actually builds — the queue and routines
/// tabs read their own groups and branch the same way, through
/// `commands::queue`'s own `Reader<commands::queue::QueueSnapshot>`, rather
/// than a second copy of this thread. `T` only has to be `Default`, for the
/// empty value a poisoned lock or a reading that fails before the very
/// first one ever lands falls back to; everything else is read off
/// `build`, the one thing that differs between a board's own [`Snapshot`]
/// and the queue tab's.
pub(crate) struct Reader<T> {
    /// `None` once the owner has dropped this — see [`Reader`]'s own
    /// `Drop`. A thread waiting for a wake notices the drop by its `recv`
    /// failing once the sender is gone.
    wake: Option<mpsc::Sender<()>>,
    /// The last reading to land, paired with `generation` — the count of
    /// readings started so far as of the one that built it — so a caller
    /// that mutates its own copy of `T` directly between readings (the
    /// queue tab's own `finish_submit`, which edits `groups` the moment a
    /// submission lands) can tell a reading already in flight at that
    /// moment from one that actually started after it — see
    /// [`Reader::latest_with_generation`] and [`Reader::started_count`].
    snapshot: Arc<Mutex<(Arc<T>, u64)>>,
    /// How many readings have started and finished, and whether the last
    /// one to finish succeeded — see [`Readings`].
    readings: Arc<(Mutex<Readings>, std::sync::Condvar)>,
    /// Signalled each time a reading lands, so a screen waiting on its
    /// input can wake for it rather than look every few milliseconds. `None`
    /// where no descriptor can be made.
    landed_signal: Option<Arc<crate::screen::Wake>>,
}

/// The reader thread's own count of its readings, kept so
/// [`Reader::wake_and_wait`] can wait for one that started after it was
/// called. Counting finished readings alone is not enough: a reading
/// already running when the call came in finishes next, and it may have
/// read the queue before whatever the caller is waiting to see was written.
struct Readings {
    started: u64,
    finished: u64,
    /// Whether the last reading to finish built a snapshot. A failed one
    /// leaves the snapshot before it standing.
    last_ok: bool,
    /// Set by [`Reader`]'s own `Drop`, under this same lock the thread
    /// takes to count a reading as started. A wake sent before the drop
    /// can still be waiting in the channel when the reading in flight
    /// ends, and without this the thread would answer it with one more
    /// reading of a repo nobody is watching any more.
    dropped: bool,
}

/// How long a reading must run before [`Reader`] hands freed memory back.
const LARGE_READING: std::time::Duration = std::time::Duration::from_millis(250);

/// One reading from `build`, followed by a trim when it ran for
/// [`LARGE_READING`] or more. A reading that long read a lot, and its
/// buffers are freed by the time `build` returns. Trimming after every
/// reading would walk every arena on each keypress for nothing.
fn timed_reading<R>(build: &mut impl FnMut() -> R) -> R {
    let began = std::time::Instant::now();
    let reading = build();
    if began.elapsed() >= LARGE_READING {
        crate::memory::trim();
    }
    reading
}

/// What one run of a [`Reader`]'s build closure found.
pub(crate) enum Attempt<T> {
    /// A new reading, which replaces the standing one.
    Fresh(T),
    /// Nothing the reading looks at has changed, so the standing reading,
    /// its generation and the reader's success state all stay as they are.
    Unchanged,
    /// The reading could not be taken. The standing one stays, and
    /// [`Reader::last_reading`] reports the failure.
    Failed,
}

impl<T: Send + Sync + Default + 'static> Reader<T> {
    /// Reads once, here, on the caller's own thread — so the very first
    /// hosted frame is never drawn from an empty reading, the same
    /// guarantee the inline call this replaces always gave, and with the
    /// same timing: a plain call, not a thread's first reading raced
    /// against whatever else on the machine is doing its own. `build` is
    /// called once right here for that reading, then moved onto the thread
    /// for every one after it — so whatever state it closes over (a board's
    /// own [`Memory`], say) carries over between readings exactly as a
    /// loop's own local would.
    pub(crate) fn start(mut build: impl FnMut() -> Option<T> + Send + 'static) -> Reader<T> {
        Self::start_watching(move || build().map_or(Attempt::Failed, Attempt::Fresh))
    }

    /// [`Reader::start`] for a build that can tell "nothing changed" from
    /// "could not read" — see [`Attempt`]. The very first call must be
    /// [`Attempt::Fresh`]; anything else leaves the empty default standing
    /// and counts as a failed reading.
    pub(crate) fn start_watching(
        mut build: impl FnMut() -> Attempt<T> + Send + 'static,
    ) -> Reader<T> {
        // Nothing stands in for an empty one on the very first reading —
        // there is no earlier one to keep instead.
        let initial = match timed_reading(&mut build) {
            Attempt::Fresh(initial) => Some(initial),
            Attempt::Unchanged | Attempt::Failed => None,
        };
        let last_ok = initial.is_some();
        let snapshot = Arc::new(Mutex::new((Arc::new(initial.unwrap_or_default()), 0)));
        let (wake_tx, wake_rx) = mpsc::channel::<()>();
        let readings = Arc::new((
            Mutex::new(Readings {
                started: 0,
                finished: 0,
                last_ok,
                dropped: false,
            }),
            std::sync::Condvar::new(),
        ));

        let landed_signal = crate::screen::Wake::new().map(Arc::new);
        let thread_signal = landed_signal.clone();
        let thread_snapshot = Arc::clone(&snapshot);
        let thread_readings = Arc::clone(&readings);
        // Never joined: a reading in flight when the owner drops this runs
        // to its end on its own, and the thread exits after it — see
        // [`Reader`]'s own `Drop`.
        std::thread::spawn(move || {
            let (state, landed) = &*thread_readings;
            loop {
                if wake_rx.recv().is_err() {
                    // The owner dropped its sender: nothing will ever ask
                    // for another reading, so there is nothing left to wait
                    // for.
                    return;
                }
                // Keys typed while a reading was running collapse into the
                // one reading that follows it, never one per key.
                while wake_rx.try_recv().is_ok() {}
                let generation = if let Ok(mut state) = state.lock() {
                    if state.dropped {
                        return;
                    }
                    state.started += 1;
                    state.started
                } else {
                    0
                };
                // A failed reading — the queue directory unreadable for an
                // instant — leaves the last one standing, the same
                // tolerance a failed frame always had.
                let reading = timed_reading(&mut build);
                let ok = match reading {
                    Attempt::Fresh(fresh) => {
                        if let Ok(mut guard) = thread_snapshot.lock() {
                            *guard = (Arc::new(fresh), generation);
                            if let Some(signal) = &thread_signal {
                                signal.notify();
                            }
                        }
                        Some(true)
                    }
                    Attempt::Unchanged => None,
                    Attempt::Failed => Some(false),
                };
                if let Ok(mut state) = state.lock() {
                    state.finished += 1;
                    if let Some(ok) = ok {
                        state.last_ok = ok;
                    }
                }
                landed.notify_all();
            }
        });

        Reader {
            wake: Some(wake_tx),
            snapshot,
            readings,
            landed_signal,
        }
    }

    /// The signal sent each time a reading lands — see
    /// [`crate::screen::PollableRead::wait_pending`].
    pub(crate) fn landed_signal(&self) -> Option<Arc<crate::screen::Wake>> {
        self.landed_signal.clone()
    }

    /// Ask for one more reading. Never blocks, and a wake with a reading
    /// already running is free: the thread drains every wake still waiting
    /// once that reading is done, rather than running one per wake.
    pub(crate) fn wake(&self) {
        if let Some(tx) = &self.wake {
            let _ = tx.send(());
        }
    }

    /// Whatever the last reading landed, cloned out from under the thread's
    /// own lock — cheap, since cloning an `Arc` is a refcount, not the rows
    /// behind it.
    pub(crate) fn latest(&self) -> Arc<T> {
        self.latest_with_generation().0
    }

    /// [`Reader::latest`], paired with the generation it landed on — see
    /// [`Reader`]'s own doc comment for what a caller needs that for.
    pub(crate) fn latest_with_generation(&self) -> (Arc<T>, u64) {
        self.snapshot
            .lock()
            .map(|guard| (Arc::clone(&guard.0), guard.1))
            .unwrap_or_else(|_| (Arc::new(T::default()), 0))
    }

    /// How many readings the thread has started so far, including one
    /// still running — what a caller compares a landed reading's own
    /// generation against to tell one that started before some edit of its
    /// own from one that actually started after it.
    pub(crate) fn started_count(&self) -> u64 {
        self.readings
            .0
            .lock()
            .map(|state| state.started)
            .unwrap_or(0)
    }

    /// Ask for one more reading and wait for a reading that started after
    /// this call to finish, rather than drawing from whatever is already
    /// there. An error when that reading failed. Only tests wait like this:
    /// every screen draws from [`Reader::latest`] and redraws when
    /// [`Reader::landed_signal`] fires.
    #[cfg(test)]
    pub(crate) fn wake_and_wait(&self) -> Result<Arc<T>> {
        let (state, landed) = &*self.readings;
        let poisoned = || anyhow::anyhow!("the reader thread panicked mid-reading");
        let guard = state.lock().map_err(|_| poisoned())?;
        // Every reading numbered above `started` begins after this line,
        // and they finish in order, so the first of them is done once
        // `finished` passes `started`.
        let wanted = guard.started + 1;
        drop(guard);
        self.wake();
        let guard = state.lock().map_err(|_| poisoned())?;
        drop(
            landed
                .wait_while(guard, |state| state.finished < wanted)
                .map_err(|_| poisoned())?,
        );
        self.last_reading()
    }

    /// [`Reader::latest`], or an error when the last reading to finish
    /// failed and left an older one standing — so the board's very first
    /// [`Board::hosted_frame`], whose seed reading has nothing before it but
    /// an empty default, can leave the last frame on screen, as a failed
    /// frame always did.
    pub(crate) fn last_reading(&self) -> Result<Arc<T>> {
        let (state, _) = &*self.readings;
        let ok = state.lock().map(|state| state.last_ok).unwrap_or(false);
        if !ok {
            anyhow::bail!("the reader could not read just now; the last frame stays on screen");
        }
        Ok(self.latest())
    }
}

impl Reader<Snapshot> {
    /// [`Reader::start`], seeded the way the dispatch tab's board always
    /// has: a fresh [`Memory`], closed over so it carries its caches
    /// forward between readings the same way a loop's own local would, and
    /// [`build_now`] run against `repo` and `pipelines` for as long as this
    /// reader lives.
    fn for_board(repo: Repo, pipelines: Pipelines) -> Reader<Snapshot> {
        let mut memory = Memory::new();
        Reader::start(move || build_now(&repo, &pipelines, &mut memory))
    }
}

impl<T> Drop for Reader<T> {
    /// Returns at once, without waiting for the thread. Leaving the queue
    /// or routines tab drops its reader, and joining here held the screen
    /// for as long as a reading in flight took, `herdr` call included.
    /// Marks the drop first, so the thread starts no reading after it, then
    /// drops the sending half, so a thread waiting for a wake returns on
    /// its own. A reading already in flight runs to its end and the thread
    /// exits straight after it: it checks for the drop only between
    /// readings, never partway through one.
    fn drop(&mut self) {
        if let Ok(mut state) = self.readings.0.lock() {
            state.dropped = true;
        }
        self.wake.take();
    }
}

/// [`build`], reading the real lock file itself rather than taking `holder`
/// as an argument — the one caller that always wants it, both on
/// [`Reader::start`]'s first, synchronous reading and on every one its
/// thread does after. `None` on failure — the queue directory unreadable
/// for an instant — so a caller can leave the last good reading standing
/// rather than take the whole board down with an empty one, the same
/// tolerance a failed frame gets today.
fn build_now(repo: &Repo, pipelines: &Pipelines, memory: &mut Memory) -> Option<Snapshot> {
    let holder = crate::lock::Lock::holder(&repo.lock_file()).unwrap_or(None);
    build(repo, pipelines, holder, memory).ok()
}

/// Everything [`build`] already read and computed, painted as text — no
/// reading of its own, so a key or an idle tick can call this as many times
/// as it likes over the same [`Snapshot`], paying only for the string work.
/// `cursor` is live rather than carried in the snapshot, since moving it is
/// the one thing a key does that never needs a fresh reading behind it —
/// see [`Board::apply`] — and it is also the row the task panel under the
/// table describes. `collapsed` is the board's collapsed groups, live for the
/// same reason — see [`Board::collapsed`]. A cursor on a collapsed group's
/// row selects no task of its own: the panel and `[r] resume` then go by the
/// task the row speaks for, `[f] focus` is never drawn, and `[o] group
/// options` only while the group's tasks name a plan. `details` is whether
/// the task panel, the slots row and the jobs row are drawn, live for the
/// same reason as `collapsed` — see [`Board::hide_details`]. `takes_enter`
/// is whether `enter` would reach the tab and start or stop dispatching —
/// see [`Board::takes_enter`] — and the key line names it only then. `tip`
/// is the one the board's deck has up, drawn on the box's last row inside
/// the dispatch tab and nowhere else — see [`last_row`].
#[allow(clippy::too_many_arguments)]
fn paint(
    repo: &Repo,
    pipelines: &Pipelines,
    dispatching: bool,
    takes_enter: bool,
    snapshot: &Snapshot,
    cursor: Option<&str>,
    collapsed: &BTreeSet<String>,
    details: bool,
    name: Option<&str>,
    tip: Option<crate::tips::Tip<'_>>,
) -> String {
    paint_at(
        repo,
        pipelines,
        dispatching,
        takes_enter,
        snapshot,
        cursor,
        collapsed,
        details,
        name,
        tip,
        pane_height(),
    )
}

/// The row under the blank row that ends the board: the `config changed:`
/// line while a reload has something to load — see [`config_notice`] — and
/// otherwise, inside the dispatch tab, `tip`. The notice wins because it is
/// the one of the two that asks for a key press. Off the dispatch tab no tip
/// is drawn, so a board printed on its own ends as it always has.
fn last_row(waiting: &Waiting, tip: Option<crate::tips::Tip<'_>>, hosted: bool) -> Option<String> {
    match config_notice(waiting) {
        Some(notice) => Some(format!(" {notice}")),
        None => tip.filter(|_| hosted).map(tip_row),
    }
}

/// [`paint`], against a pane `height` rows tall rather than the terminal's
/// own — so a test can draw a full board in a pane of the height it names.
/// An empty snapshot is the exception: it goes to [`paint_empty`], which
/// still measures the terminal itself and ignores `height`.
#[allow(clippy::too_many_arguments)]
fn paint_at(
    repo: &Repo,
    pipelines: &Pipelines,
    dispatching: bool,
    takes_enter: bool,
    snapshot: &Snapshot,
    cursor: Option<&str>,
    collapsed: &BTreeSet<String>,
    details: bool,
    name: Option<&str>,
    tip: Option<crate::tips::Tip<'_>>,
    height: Option<usize>,
) -> String {
    let phase = Phase::Watching {
        holder: snapshot.holder,
        dispatching,
    };
    // Borrowed back out to `&str` keys for `footer`, which wants the same
    // shape `slots_used` once handed this function directly — see `build`'s
    // own note on why the snapshot itself owns `String`s instead.
    let used: BTreeMap<&str, usize> = snapshot
        .used
        .iter()
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    let model_used: BTreeMap<&str, usize> = snapshot
        .model_used
        .iter()
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    let agent_model: BTreeMap<&str, Vec<&str>> = snapshot
        .agent_model
        .iter()
        .map(|(k, v)| (k.as_str(), v.iter().map(String::as_str).collect()))
        .collect();

    // ---- the frame ----
    let mut frame = String::new();
    // No pass clock, and no run clock either. Neither is a figure a person
    // can act on: when the next pass is due changes nothing they would do,
    // and how long the run has been up only ever said the board was alive —
    // which is not worth the room the version now takes. The spool beside
    // the wordmark turns while a dispatcher holds the lock, whether or not
    // it has anything to run, so a turning mark says the dispatcher is up.
    // With none up it turns while a step is still finishing, the count the
    // header gives, and holds still the moment none is.
    let installed = crate::release::installed_newer();
    let published = published_newer(
        repo.config.housekeeping.update_check,
        std::env::var_os(crate::release::ENV_SKIP).is_some(),
        crate::release::published_newer,
    );
    let version = version_label(installed.as_deref(), published.as_deref());
    let available = available_label(installed.as_deref(), published.as_deref());
    let header = header_cells(phase, snapshot.finishing, version);
    let pane = pane_width();
    if snapshot.rows.is_empty() {
        // Jobs fire only inside a dispatcher's pass, so a board with nothing
        // holding the lock would list firings that never come.
        let jobs = match snapshot.holder {
            Some(_) => snapshot.active_jobs.as_slice(),
            None => &[],
        };
        return paint_empty(
            &header.join(" · "),
            available.as_deref(),
            pane,
            phase,
            takes_enter,
            &snapshot.waiting,
            name,
            tip,
            jobs,
            spool_frame(snapshot.holder.is_some()),
        );
    }
    // One blank row before the lockup, so its ascenders have a margin to sit
    // in rather than landing flush on the pane's own top row. The row is
    // pushed here rather than by `board_masthead`, which draws only the
    // lockup and the header, as the `masthead` behind `init`'s banner does.
    // Inside bare `spoolway`'s dispatch tab the blank row under the tab strip
    // is that margin already, and a second one would push the board a row
    // lower than the mockup draws it.
    if crate::screen::shell::hosted().is_none() {
        frame.push('\n');
    }
    let running = spool_turns(snapshot.holder, snapshot.finishing);
    frame.push_str(&tint_available(
        &board_masthead(&header.join(" · "), pane, spool_frame(running)),
        available.as_deref(),
    ));
    frame.push('\n');

    // Built before anything under it is pushed, although it is drawn first,
    // because how many rows it gets is what the rest of the frame leaves.
    let (table, layout) = table_laid_out(
        &snapshot.rows,
        Style::board(pane),
        &snapshot.totals,
        cursor,
        collapsed,
    );

    // A queue file that would not parse is skipped rather than freezing the
    // board — see [`crate::task::load_dir`] — and named here so the fix is
    // visible on the frame itself, not only in the log.
    let mut problems = String::new();
    for problem in &snapshot.load_problems {
        let name = problem
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("a queue file");
        let why = if problem.duplicate {
            "holds an id another file holds"
        } else {
            "does not parse"
        };
        problems.push_str(&format!(" {AMBER}⚠ {name} {why} and was skipped{RESET}\n"));
    }

    // Built before the table and the task panel although it is printed after
    // them, because the rows they share are what is left once this is counted.
    let mut tail = String::new();
    // The rule under the board, cut to the pane rather than wrapped: a rule
    // that wraps is two rules, and the second one lands where the footer goes.
    // With the details hidden the rule stays, to close the table, and the
    // slots and jobs rows under it go, so the table takes their rows.
    let rule = "─".repeat(60.min(pane.saturating_sub(1)));
    tail.push_str(&format!("\n {DIM}{rule}{RESET}\n"));
    let footer_lines = match details {
        true => footer(
            repo,
            pipelines,
            &used,
            &model_used,
            &agent_model,
            &snapshot.held,
            &snapshot.active_jobs,
            pane,
        ),
        false => Vec::new(),
    };
    for line in footer_lines {
        tail.push_str(&format!(" {line}\n"));
    }
    // The `config changed:` line, while a reload has something to load, or
    // else inside the dispatch tab the tip: the box's last row inside the
    // dispatch tab, and the row above the key line anywhere else, under the
    // blank row either way — see [`last_row`].
    let hosted = crate::screen::shell::hosted().is_some();
    let last = last_row(&snapshot.waiting, tip, hosted);
    // The key hint, last of all. Every row action but resume and focus sits
    // behind `[o] task options`, drawn whenever the board has a row: the
    // menu itself lists what that row can do. On a collapsed group's row it
    // reads `[o] group options` and is drawn only while one of the group's
    // tasks names a plan, since the group's menu holds `open plan` alone.
    // `[r] resume` is drawn only while the row `r` acts on is `resumable`,
    // the same flag `r` checks before it acts, so it shows exactly where the
    // key would do something: the cursor's own row, or on a collapsed
    // group's row the task that row speaks for. `[f] focus` is drawn only
    // while the cursor's row is in [`Snapshot::focusable`], the reading's
    // answer to the check `f` makes again before it acts, and never on a
    // collapsed group's row, where `f` does nothing. A board with no row
    // drops all three in `paint_empty`.
    //
    // Built by `crate::screen::key_hint_lit`, `crate::screen::key_hint` with
    // the `u` pair out of the dim — see `key_hint`'s own doc comment for why
    // this is the one place left to build it, rather than
    // spelling it out by hand — and, now that the cursor reaches the first
    // row on its own, without naming `↑↓`: every screen this project draws
    // leaves the arrows and `q` off its own key line, since a person reads
    // those the same way everywhere.
    //
    // `q` joins it only inside bare `spoolway`'s dispatch tab, the one place
    // it quits — see `crate::screen::shell::quit_hint` — and so does `enter`,
    // the one place it starts or stops dispatching, and only while pressing
    // it would: not under a menu or popup that reads keys, nor once a stop
    // has been asked — see [`enter_hint`]. `[c] collapse all`, or `[c]
    // expand all` once every named group is collapsed, follows the `o` pair
    // while the board has a named group to fold — see [`groups_folded`].
    // `[d] hide details`, or `[d] show details` once they are hidden,
    // follows it on every board with a row — see [`Board::toggle_details`].
    // `[u] update config` sits between that and `q` while a dispatcher
    // holds the lock and a reload has something to load, drawn out of the
    // dim — see [`update_hint`].
    let folded = cursor.and_then(|id| folded_group(&snapshot.rows, collapsed, id));
    let on_collapsed = folded.is_some();
    let selected = cursor.filter(|_| !on_collapsed);
    // The row `r` acts on and the panel describes: the cursor's own, or on a
    // collapsed group's row the task that row speaks for — see
    // [`Board::acted_on`], which works it out by the same rule on the key.
    let described = match &folded {
        Some((_, members)) => lead_task(members.iter().copied()),
        None => cursor.and_then(|id| snapshot.rows.iter().find(|row| row.id == id)),
    };
    let resumable = described.is_some_and(|row| row.resumable);
    let resume: &[(&str, &str)] = match resumable {
        true => &[("r", "resume")],
        false => &[],
    };
    let focusable = selected.is_some_and(|id| snapshot.focusable.contains(id));
    let focus: &[(&str, &str)] = match focusable {
        true => &[("f", "focus")],
        false => &[],
    };
    // A collapsed group's menu holds `open plan` alone, so its `[o]` goes
    // with whether any of the group's tasks names a plan — the reading's
    // answer to the check `o` makes again before it opens the menu. The pair
    // names the row the menu acts on, since `o` opens a task's menu on a
    // task row and the group's own on a collapsed group's row.
    let offers_options = match &folded {
        Some((_, members)) => members
            .iter()
            .any(|row| snapshot.details.get(&row.id).is_some_and(|d| d.planned)),
        None => true,
    };
    let options: &[(&str, &str)] = match (offers_options, on_collapsed) {
        (false, _) => &[],
        (true, false) => &[("o", "task options")],
        (true, true) => &[("o", "group options")],
    };
    let fold: &[(&str, &str)] = match groups_folded(&snapshot.rows, collapsed) {
        None => &[],
        Some(false) => &[("c", "collapse all")],
        Some(true) => &[("c", "expand all")],
    };
    let toggle: &[(&str, &str)] = match details {
        true => &[("d", "hide details")],
        false => &[("d", "show details")],
    };
    let enter = enter_hint(phase, takes_enter);
    let keys = [
        enter.as_slice(),
        resume,
        focus,
        options,
        fold,
        toggle,
        update_hint(phase, &snapshot.waiting),
        crate::screen::shell::quit_hint(),
    ]
    .concat();
    let (keys, height) = hosted_keys(crate::screen::key_hint_lit(&keys, UPDATE_KEY), height);

    // The rows the table's body and the task panel share: everything under the
    // column header but the parse warnings, the footer, and the blank row,
    // the last row and the key line pushed below. One more is held back for
    // the reason `clamp_rows` gives. Hosted, the count comes out the same:
    // `boxed` gives the body two rows fewer than `height`, the key line goes
    // under the box, and the blank row and the last row sit inside the box.
    // The last row comes out of these, whether it holds the notice or the
    // tip, so a board with it is no taller than one without, and the tab
    // strip stays on screen.
    let header_rows = frame.lines().count() + 1;
    let body_rows = table.lines().count() - 1;
    let rows = height.map(|height| {
        height
            .saturating_sub(1)
            .saturating_sub(header_rows)
            .saturating_sub(problems.lines().count())
            .saturating_sub(tail.lines().count())
            .saturating_sub(2)
            .saturating_sub(usize::from(last.is_some()))
    });
    // Only the table scrolls: the lockup keeps its rows, and so do the slots
    // and the jobs while the details show. Only a pane too short for them
    // alone loses any, to `clamp_rows` below. The task panel keeps its rows
    // too, and the table gives up its own and scrolls under the cursor
    // instead. The panel goes only once the rows it leaves are too few for
    // the cursor's row and the marker under it, and then it goes whole,
    // never cut short, and the table takes every row back.
    //
    // No cursor row, no panel: a board whose cursor names no row on it has
    // no task to describe, and an empty bracket would say nothing. On a
    // collapsed group's row the panel describes the task the row speaks
    // for, and its title names that task, since the row itself names the
    // group. With the details hidden there is no panel, and the table takes
    // its rows.
    let panel = described
        .filter(|_| details)
        .map(|row| task_panel(row.name(), snapshot.details.get(&row.id), pane))
        .filter(|panel| match rows {
            // Nothing to overflow: draw it whole. See [`pane_height`].
            None => true,
            Some(rows) => {
                let left = rows.saturating_sub(panel.lines().count());
                body_rows <= left || left >= CURSOR_AND_MARKER
            }
        });
    let rows = rows.map(|rows| rows - panel.as_deref().map_or(0, |panel| panel.lines().count()));
    match rows {
        Some(rows) if body_rows > rows => {
            let at = cursor.and_then(|id| snapshot.rows.iter().position(|row| row.id == id));
            for line in table_window(&table, &layout, at, rows, pane) {
                frame.push_str(&line);
                frame.push('\n');
            }
        }
        _ => frame.push_str(&table),
    }
    frame.push_str(&problems);
    frame.push_str(panel.as_deref().unwrap_or_default());
    frame.push_str(&tail);

    // Inside bare `spoolway`'s dispatch tab the board draws in an untitled box
    // the way the other three tabs draw theirs, with the key
    // line under the box rather than inside it. The blank row above the key
    // line stays inside, as the row above the box's last row, which holds
    // the notice or the tip. Only with neither — no tip to draw at all — is
    // the blank row the box's last.
    //
    // `boxed` pads a short body with blank rows under it, which would leave
    // the last row under a short table rather than on the box's last row. So
    // with one to draw the body above the blank row is cut or padded here to
    // the `height - 2` rows `boxed` gives, less the blank row and the last
    // row, and `boxed` has nothing left to pad.
    if let (true, Some(_), Some(height)) = (hosted, &last, height) {
        let room = height.saturating_sub(4);
        frame = frame
            .lines()
            .chain(std::iter::repeat(""))
            .take(room)
            .map(|line| format!("{line}\n"))
            .collect();
    }
    frame.push('\n');
    if let Some(last) = &last {
        frame.push_str(&format!("{last}\n"));
    }
    if hosted {
        return boxed(&frame, &keys, pane, height);
    }
    frame.push_str(&format!("{keys}\n"));

    clamp_rows(&frame, height)
}

/// The fewest rows a scrolled table can be left beside the task panel: the
/// cursor's row and the marker saying what is out of view. With fewer, the
/// table could not show the row the panel describes, so the panel is left
/// off and the table takes its rows back.
const CURSOR_AND_MARKER: usize = 2;

/// The board's key line `keys`, and the pane `height` the rest of the frame
/// gets beside it. Inside bare `spoolway`'s dispatch tab the line is broken
/// between its pairs to the drawing area's width — see
/// [`crate::screen::key_rows`] — rather than left for the terminal to wrap
/// into the margin, and every row it takes past its first comes off
/// `height`, or the box would push the strip off the top of the screen.
/// Anywhere else both come back as they were: a board printed on its own
/// keeps its one line.
fn hosted_keys(keys: String, height: Option<usize>) -> (String, Option<usize>) {
    if crate::screen::shell::hosted().is_none() {
        return (keys, height);
    }
    let rows = crate::screen::key_rows(&keys);
    let extra = rows.len() - 1;
    (
        rows.join("\n"),
        height.map(|height| height.saturating_sub(extra)),
    )
}

/// The key that asks the running dispatcher to reload, which the key line
/// draws out of the dim — see [`crate::screen::key_hint_lit`].
const UPDATE_KEY: &str = "u";

/// The key line's `u` pair, drawn while any dispatcher holds the lock — the
/// tab's own child, or one started in a terminal, since the request `u`
/// writes is read by whichever holds it — and `waiting`, the reading's
/// [`Snapshot::waiting`], names something a reload would load. Empty with no
/// dispatcher, as there is no run to update, and empty with nothing waiting,
/// as a reload would load nothing. `u` acts only while this is drawn — see
/// [`Board::offers_update`], and `crate::screen::shell`, where the key is
/// read.
fn update_hint(phase: Phase, waiting: &Waiting) -> &'static [(&'static str, &'static str)] {
    match phase {
        Phase::Watching {
            holder: Some(_), ..
        } if !waiting.is_empty() => &[(UPDATE_KEY, "update config")],
        Phase::Watching { .. } => &[],
    }
}

/// The key line's `enter` pair: what pressing it would do to the tab's own
/// dispatcher, given whether it has one up. `None` unless `takes_enter`:
/// under a menu, a confirm panel or a tab popup that reads keys, `enter`
/// answers that instead, and over a dispatcher already asked to stop it
/// does nothing — see [`Board::takes_enter`].
fn enter_hint(phase: Phase, takes_enter: bool) -> Option<(&'static str, &'static str)> {
    if !takes_enter {
        return None;
    }
    Some(match phase {
        Phase::Watching {
            dispatching: false, ..
        } => ("enter", "start dispatching"),
        Phase::Watching {
            dispatching: true, ..
        } => ("enter", "stop dispatching"),
    })
}

/// [`paint`]'s frame for a board with no rows: the header alone in the
/// top-right corner, then [`view::greeting_screen`] centred down the rest of
/// the pane, and a key line of `enter` while `takes_enter` holds, `u` by the
/// same rule the busy board keeps — see [`update_hint`], fed `waiting` —
/// and, inside the dispatch tab, `q`.
/// Under the greeting, `jobs` is drawn as the busy board's own jobs row —
/// see [`view::jobs_row`]. The caller passes none when no dispatcher holds
/// the lock, and none is what a project with no enabled job has anyway.
///
/// The busy board's last row is drawn by the same rule, under a blank row:
/// the `config changed:` line while a reload has something to load, and
/// otherwise, inside the dispatch tab, `tip` — see [`last_row`]. It is the
/// box's last row inside the dispatch tab and the row above the key line
/// anywhere else. Its two rows come out of the greeting's, so the frame is
/// no taller with it.
///
/// Everything else the busy board draws is left off, so an idle board reads
/// as idle at a glance: the rule, the slots row and the parse warning.
/// Each comes back
/// once the board has a row again. A queue file that fails to parse makes no
/// row, so a broken file on an otherwise empty queue is not named on the
/// board at all. The keys that act on a row go too, since there is no row to
/// act on. The task panel goes as well, since there is no row under the
/// cursor for it to describe.
///
/// The lockup is drawn on `lockup_frame`: the caller passes
/// [`view::spool_frame`] of whether a dispatcher holds the lock, the test the
/// busy board's masthead uses, so it turns under a dispatcher and holds
/// frame 0 otherwise.
#[allow(clippy::too_many_arguments)]
fn paint_empty(
    header: &str,
    available: Option<&str>,
    pane: usize,
    phase: Phase,
    takes_enter: bool,
    waiting: &Waiting,
    name: Option<&str>,
    tip: Option<crate::tips::Tip<'_>>,
    jobs: &[crate::jobs::ActiveJob],
    lockup_frame: usize,
) -> String {
    let hosted = crate::screen::shell::hosted().is_some();
    let enter = enter_hint(phase, takes_enter);
    let (keys, height) = hosted_keys(
        crate::screen::key_hint_lit(
            &[
                enter.as_slice(),
                update_hint(phase, waiting),
                crate::screen::shell::quit_hint(),
            ]
            .concat(),
            UPDATE_KEY,
        ),
        pane_height(),
    );
    let mut frame = String::new();
    // The same top margin the busy board keeps — see `paint`.
    if !hosted {
        frame.push('\n');
    }
    frame.push_str(&tint_available(&board_header(header, pane), available));
    // The rows between the header and the key line. Hosted, `boxed` gives
    // the body `height - 2` rows, the header one of them. On its own the
    // frame also spends the top margin above, the key line, and the row
    // `clamp_rows` holds back so the cursor never scrolls the pane. The
    // last row, the notice or the tip, spends two more: its own and the
    // blank row above it, pushed here rather than left to the greeting's
    // bottom padding, which a short pane leaves at none.
    let last = last_row(waiting, tip, hosted);
    let last_rows = match last {
        Some(_) => 2,
        None => 0,
    };
    let region = height.map(|height| match hosted {
        true => height.saturating_sub(3 + last_rows),
        false => height.saturating_sub(4 + last_rows),
    });
    let hour = jiff::ZonedDateTime::now().hour() as u32;
    // One column clear of either edge, as the greeting's own lines are.
    let jobs = jobs_row(jobs, pane.saturating_sub(2));
    frame.push_str(&greeting_screen(
        &greeting(hour, name),
        pane,
        region,
        jobs.as_deref(),
        lockup_frame,
    ));
    if let Some(last) = &last {
        frame.push_str(&format!("\n{last}\n"));
    }
    if hosted {
        return boxed(&frame, &keys, pane, height);
    }
    frame.push_str(&format!("{keys}\n"));
    clamp_rows(&frame, height)
}

/// Run `read` on its own thread and hand back the receiver its answer comes
/// on. A function of its own, with `read` passed in, so a test can see which
/// thread the read ran on without starting git.
fn ask_name(repo: &Repo, read: fn(&Repo) -> Option<String>) -> mpsc::Receiver<Option<String>> {
    let (tx, rx) = mpsc::channel();
    let repo = repo.clone();
    std::thread::spawn(move || {
        let _ = tx.send(read(&repo));
    });
    rx
}

/// The first word of git's `user.name` in `repo`, for an empty board's
/// greeting. Asked of git once per board — see [`Board::name`] — rather than
/// once per frame, which would start a process several times a second.
/// `git config` falls back to the global setting by itself; no git, a key
/// that is not set (git exits 1) or a blank value all read as no name.
fn git_first_name(repo: &Repo) -> Option<String> {
    repo.git(&["config", "user.name"])
        .ok()
        .and_then(|value| first_name(&value))
}

/// How many live lanes each agent profile is paying for, keyed by profile name.
///
/// A lane maps to a profile through the step that started it. Four things have
/// to hold before a session in the multiplexer is one of those lanes, and all
/// four are the pass's own tests — [`crate::dispatch::Dispatcher::pass`] counts
/// exactly this set against the cap, and a board that counted a different one
/// was describing a run that wasn't happening:
///
/// - It runs in a checkout of ours. A multiplexer is shared with the person
///   using it, and a lane name carries a `<task> · <step>` separator no task
///   or step id can hold, so a session they started in a worktree cut from
///   `fix/herdr-layout` is named after the branch — it neither parses as a
///   lane nor is meant to. Counting it anyway reads as `cloud slots 3/5` on a
///   run with one lane in flight.
/// - Its task is still queued. A pane can outlive the task it ran.
/// - Its task is not parked. A `paused` task's pane, or a `blocked` one whose
///   pipeline does not staff that step, is kept open for a person to read, and
///   the dispatcher gave the slot back when it did that — counted here it
///   would read as a full profile with nothing running in it, the board
///   saying no work can start while the dispatcher starts some. A staffed
///   `blocked` lane is not parked at all — see
///   [`crate::pipeline::Pipeline::blocked_is_staffed`] — and does count.
/// - It is on the task's own step. A lane whose task has moved on counts for
///   nothing, idle or `Working`: it is a finished session someone may still
///   type into, the same as one started by hand. The dispatcher applies the
///   same rule through [`crate::dispatch::lane_counts`], and so does this walk
///   for the parked check above.
///
/// `agent_model`, on its own, is wider than the counts: after the live walk
/// above it is widened again over every task's whole pipeline, so a profile
/// whose model carries its own `slots` gets a footer figure as soon as some
/// task's pipeline names it, not only once a lane is actually open on it.
/// `agents`, `models` and `caps` stay live-only — the footer's `used` and
/// `model_used`, and the board's reading of a slot hold, must keep agreeing
/// with the dispatcher about what is actually running. `lane_steps` keeps
/// every lane of ours the walk parsed, before the last two tests, because
/// `slot_holds` applies those itself.
///
/// A profile's entry holds every distinct model name its steps — live or
/// queued — name, in the order first seen, rather than only the first: a
/// pipeline may run two pooled models on the same profile's different agent
/// steps, and `footer` draws one line per name here, not one for the whole
/// profile.
fn slots_used<'a>(
    repo: &Repo,
    tasks: &[crate::task::Task],
    pipelines: &'a Pipelines,
    lanes: &[crate::mux::Lane],
) -> SlotsUsed<'a> {
    let step_ids = pipelines.all_step_ids();
    let mine = crate::dispatch::our_checkouts(repo, tasks);
    // A kept lane holds no slot: the dispatcher partitions it out before it
    // counts, so the footer must too or it reads a profile as busy while
    // nothing runs.
    let kept = crate::dispatch::kept_lane_names(repo);
    let mut out = SlotsUsed::default();
    for lane in lanes {
        if kept.contains(&lane.name) || !crate::dispatch::owns_cwd(&mine, &lane.cwd) {
            continue;
        }
        let Some((step_id, task)) = crate::mux::parse_lane(&lane.name, &step_ids, tasks) else {
            continue;
        };
        out.lane_steps
            .push((step_id.to_string(), task.id().to_string()));
        let Ok(pipeline) = pipelines.for_task(task) else {
            continue;
        };
        if !crate::dispatch::lane_counts(task, pipeline, step_id) {
            continue;
        }
        let Some(step) = pipeline.step(step_id) else {
            continue;
        };
        for cap in crate::dispatch::running_caps(&repo.config, step) {
            *out.caps.entry(cap).or_default() += 1;
        }
        if let Some(agent) = step.agent.as_deref() {
            *out.agents.entry(agent).or_default() += 1;
            // A model's own cap is counted separately from its profile's: a
            // server holding one set of weights at a time is the thing being
            // rationed, not the binary that talks to it.
            if let Some(model) = step.model.as_deref().filter(|m| !m.trim().is_empty()) {
                *out.models.entry(model).or_default() += 1;
                let models = out.agent_model.entry(agent).or_default();
                if !models.contains(&model) {
                    models.push(model);
                }
            }
        }
    }

    // Widen `agent_model` past the live lanes above with every agent step of
    // every task's own pipeline, whatever stage that task sits on. A profile
    // whose model carries its own `slots` is then a pool the footer can show
    // as soon as some task's pipeline routes onto it, rather than only once a
    // lane is actually open — see the footer section of `docs/dispatcher.md`
    // for what a slots figure means. A model a live lane above already named
    // is skipped rather than pushed again — the live lane is the truth about
    // what is actually running, already first in the list, and a step that
    // has since moved the model on must not un-count it or duplicate its
    // figure.
    for task in tasks {
        let Ok(pipeline) = pipelines.for_task(task) else {
            continue;
        };
        for step in &pipeline.steps {
            if step.kind() != crate::pipeline::StepKind::Agent {
                continue;
            }
            let Some(agent) = step.agent.as_deref() else {
                continue;
            };
            let Some(model) = step.model.as_deref().filter(|m| !m.trim().is_empty()) else {
                continue;
            };
            let models = out.agent_model.entry(agent).or_default();
            if !models.contains(&model) {
                models.push(model);
            }
        }
    }
    out
}

/// Which groups hold a slot on which cap under `dispatch.priority =
/// "reserve"`, from [`crate::dispatch::slot_holds`], the very function the
/// dispatcher's pass calls. A board that worked the holds out for itself could
/// name a group the dispatcher is not holding a slot for. Empty under any
/// other priority.
///
/// `pipelines` is the frame's routed copy, see [`route`], since that is what
/// the pass holds slots by. `used` is this frame's [`slots_used`] walk over
/// the same pipelines, whose `lane_steps` are the lanes the pass would hand
/// `slot_holds`.
fn held_slots(
    repo: &Repo,
    pipelines: &Pipelines,
    tasks: &[crate::task::Task],
    graph: &Graph,
    used: &SlotsUsed,
) -> BTreeMap<crate::dispatch::Cap, Vec<String>> {
    if repo.config.dispatch.priority != crate::config::Priority::Reserve {
        return BTreeMap::new();
    }
    let lane_steps: Vec<(&str, &str)> = used
        .lane_steps
        .iter()
        .map(|(step, task)| (step.as_str(), task.as_str()))
        .collect();
    crate::dispatch::slot_holds(repo, pipelines, graph, tasks, &[], &lane_steps)
}

/// The NEXT-column line for a queued task a slot hold keeps out:
/// `<cap> slot held for group <group>`. `None` for a task no hold keeps out,
/// which includes one whose cap is full of running lanes, since that task
/// waits for a worker slot whatever is held.
///
/// Asks [`crate::dispatch::held_out`], the dispatcher's own check, of the step
/// the task would start on, against `held` and the running lanes `used`
/// counted. A profile's cap is named by the profile, and a model's by
/// [`view::pool_label`] over the same spellings the footer labels that pool
/// with, so the row and the footer name one pool alike.
fn held_note(
    repo: &Repo,
    pipeline: &crate::pipeline::Pipeline,
    graph: &Graph,
    task: &crate::task::Task,
    dependents: usize,
    used: &SlotsUsed,
    held: &BTreeMap<crate::dispatch::Cap, Vec<String>>,
) -> Option<String> {
    if held.is_empty()
        || !crate::dispatch::group_gate_holds(repo.config.dispatch.priority, graph, task)
    {
        return None;
    }
    let start =
        crate::dispatch::land_past_hidden(pipeline, task, pipeline.entry().to_string(), dependents)
            .destination;
    let step = pipeline
        .step(&start)
        .filter(|step| step.kind() == crate::pipeline::StepKind::Agent)?;
    let running = |cap: &crate::dispatch::Cap| used.caps.get(cap).copied().unwrap_or(0);
    let kept_out = crate::dispatch::held_out(&repo.config, step, running, held)?;
    let cap = match &kept_out.cap {
        crate::dispatch::Cap::Profile(name) => name.as_str(),
        // The step's own spelling is in `agent_model` whenever the pool has
        // a footer figure, since that map is widened over every task's
        // pipeline; it stands in only if the map somehow lacks it.
        crate::dispatch::Cap::Model(key) => step
            .agent
            .as_deref()
            .and_then(|agent| used.agent_model.get(agent))
            .and_then(|spellings| view::pool_label(&repo.config.models, spellings, key))
            .or(step.model.as_deref())
            .unwrap_or_default(),
    };
    Some(format!("{cap} slot held for group {}", kept_out.holders[0]))
}

/// What the run's live lanes are consuming, counted per profile, per model,
/// and per cap as the dispatcher keys its own counts.
///
/// A lane maps to a profile, and to a model, through the step that started it.
/// Every count comes off the same walk because they must agree about which
/// lanes are ours and which are parked — counting them apart is how the board
/// ends up saying a profile is full while the dispatcher starts another lane.
#[derive(Debug, Default)]
struct SlotsUsed<'a> {
    /// Live lanes per agent profile, against its `concurrency`.
    agents: BTreeMap<&'a str, usize>,
    /// Live lanes per model, against that model's own `slots`.
    models: BTreeMap<&'a str, usize>,
    /// Every distinct model each profile is running or queued to run — a live
    /// lane's models first, in the order their lanes were found, then any
    /// further model named by some task's own pipeline for that profile's
    /// step. See [`slots_used`].
    agent_model: BTreeMap<&'a str, Vec<&'a str>>,
    /// Live lanes per cap, on every cap [`crate::dispatch::running_caps`]
    /// names, the way the pass counts them before it starts anything. What
    /// [`held_note`] asks `held_out` with.
    caps: BTreeMap<crate::dispatch::Cap, usize>,
    /// The `(step, task)` of every lane of ours, counted or not, as the pass
    /// hands its own lanes to [`crate::dispatch::slot_holds`], which asks
    /// `lane_counts` of each itself.
    lane_steps: Vec<(String, String)>,
}

/// Whether the busy board's spool turns this frame.
///
/// Always while a dispatcher holds the lock (`holder`), working or idle.
/// With none, `finishing` is `Some` — the board sets it whenever no
/// dispatcher holds the lock — and the spool turns until the last step it
/// counts stops.
fn spool_turns(holder: Option<u32>, finishing: Option<usize>) -> bool {
    holder.is_some() || finishing.is_some_and(|n| n > 0)
}

/// The NEXT-column line for a queued task whose first dependency was closed
/// with nothing to hand over: it is cut from where that dependency stood,
/// and the row says so. `None` for any other task,
/// including one whose `starts_from:` a person set, since that is the branch
/// it uses whatever its dependency did.
fn closed_dependency_note(repo: &Repo, task: &crate::task::Task) -> Option<String> {
    if task.front.starts_from.is_some() {
        return None;
    }
    let dep = task.front.depends_on.first()?;
    let base = repo.closed_dependency_base(dep)?;
    Some(format!(
        "based on `{base}`: `{dep}` closed without a pull request"
    ))
}

/// Where `task` goes once `step_id` passes, for the NEXT column of a row
/// working that step — a running one, or a starting one whose boot mark
/// names it.
///
/// One step ahead and no further. The whole remaining chain is a fact about
/// the pipeline, which does not change and is one `spoolway pipeline show`
/// away; what moves — and so what is worth a column that redraws every
/// second — is where this task goes when the step it is on passes.
///
/// A gated step used to read its lane's question out of `## Blocker` here.
/// There is no question: a gated lane works and reports like any other, and
/// the waiting happens after it, on `paused`, which has a row of its own.
///
/// A `gate_at` naming this step is the pause panel's schedule, still live: the
/// step it names is where it is headed regardless of what the pipeline's own
/// `on_pass` would otherwise carry it to, since the task is about to be
/// parked there the moment this step reports — `commands::report` — whatever
/// the outcome, not only a pass.
///
/// Every step named here is the one the move lands on, past any step the
/// task walks past — see [`landed`]. `dependents` is
/// [`crate::dispatch::same_group_dependents`]'s count for `task`.
fn onward(
    task: &crate::task::Task,
    pipeline: &crate::pipeline::Pipeline,
    step_id: &str,
    dependents: usize,
) -> String {
    // A `gate_at` naming a command step is not honoured (the row's own line
    // reports it as stale), so no pause is promised for one.
    let holds = pipeline
        .step(step_id)
        .is_some_and(|step| step.kind() == crate::pipeline::StepKind::Agent);
    if holds && task.front.gate_at.as_deref() == Some(step_id) {
        format!("→ paused after {step_id}")
    } else if step_id == crate::pipeline::BLOCKED {
        // A cleanup hold's pass goes back to `done`, whatever step it names.
        // Outside one, `blocked` names no `on_pass` of its own, and its
        // resumability is a person's question, not a lane's — a staffed lane
        // working it right now reads the same destination a cleared block
        // would, and nothing else. Not resumable: a lane is already working
        // this step, so there is no `[r]` action to offer here.
        if task.front.cleanup_hold {
            return "→ done".to_string();
        }
        let target = crate::commands::cleared_block_target(task, pipeline, true);
        format!("→ {}", landed(pipeline, task, target, dependents))
    } else {
        match pipeline.next_running_step(step_id) {
            // Plain text, no colour: this string is clipped to the room the
            // pane has left, and a cut through an escape sequence dyes the
            // rest of the board. No arrival count here — see `arrivals` in
            // `build_rows`, which counts the step this task is *on* rather
            // than the one named here.
            Some(next) => format!("→ {}", landed(pipeline, task, next.to_string(), dependents)),
            None => "→ done".to_string(),
        }
    }
}

/// The non-zero code a command step's run exited with, when the dispatcher
/// has read it but not yet moved the task. The code stays on disk until the
/// move lands, which waits for a free slot at an agent destination.
fn failed_command_exit(
    runs: &crate::command_step::Runs,
    key: &str,
    step: &crate::pipeline::Step,
) -> Option<i32> {
    if step.kind() != crate::pipeline::StepKind::Command {
        return None;
    }
    match runs.state(key) {
        crate::command_step::RunState::Exited(code) if code != 0 => Some(code),
        _ => None,
    }
}

/// The step a move to `destination` writes as `task`'s stage: `destination`
/// itself, or the first step past it along `on_pass` that the task runs.
///
/// Every move that names a step for a task lands it there through
/// [`crate::dispatch::land_past_hidden`] — a report, a command step's exit,
/// a resume. A board that named the raw destination would point at a step
/// the task never stands on: a `last:` step below a chain's top, a `first:`
/// step off its root, or one its own `skip:` names.
fn landed(
    pipeline: &crate::pipeline::Pipeline,
    task: &crate::task::Task,
    destination: String,
    dependents: usize,
) -> String {
    crate::dispatch::land_past_hidden(pipeline, task, destination, dependents).destination
}

/// Why teardown held `task` on `blocked` rather than archive it, when it did:
/// the task moved there from `done`, which nothing but teardown's hold does,
/// so the latest `→ `blocked`` line in its status log carries the reason.
fn teardown_hold(task: &crate::task::Task) -> Option<String> {
    if task.stage() != crate::pipeline::BLOCKED
        || task.front.arrived_from.as_deref() != Some(crate::pipeline::DONE)
    {
        return None;
    }
    let marker = format!("→ `{}`: ", crate::pipeline::BLOCKED);
    task.section("## Status Log")?
        .lines()
        .rev()
        .find_map(|line| {
            line.split_once(&marker)
                .map(|(_, reason)| reason.trim().to_string())
        })
        .filter(|reason| !reason.is_empty())
}

/// The NEXT column of a blocked row parked for a person, prefixed for the
/// column. Normally `resume_target`, the step `spoolway resume` sends the task
/// back to, and the only way off a parked block — so the row names one step
/// whether or not the key is on offer yet. A block whose recorded steps the
/// pipeline dropped is the exception: a plain resume refuses it, so the row
/// names the missing step and says to pick one instead of promising the entry.
///
/// The key, then the arrow, exactly like a paused row's own `next` below.
/// No command follows, because the key opens the step picker. The key shows
/// only when `resumable` actually offers it: a block still waiting on a
/// dependency or a busy lane of its own has no action here for `[r]` to
/// name, and gets the bare arrow to the same step.
///
/// A staffed block is not this row: an unblocker lane works it, and where its
/// pass goes is `cleared_block_target`, which [`onward`] draws.
///
/// The step named is where the resume lands, past any step the task walks
/// past — see [`landed`].
///
/// A task teardown held on its way out of `done` names the hold's reason
/// instead, such as `worktree on a detached HEAD, not `task/t3`, holding
/// commit abc1234: put the work back on `task/t3` (merge or fast-forward it
/// to abc1234)`. Its remedy is in the worktree, not in picking a step. Any
/// other cleanup hold names `done`, where a plain resume sends it.
fn blocked_next(
    task: &crate::task::Task,
    pipeline: &crate::pipeline::Pipeline,
    resumable: bool,
    dependents: usize,
) -> String {
    if let Some(reason) = teardown_hold(task) {
        return match resumable {
            true => format!("[r] {reason}"),
            false => reason,
        };
    }
    // A cleanup hold resumes at `done`, whatever step `blocked_from` names:
    // the step already passed and only cleanup is left, so a step the
    // pipeline lost strands nothing either.
    if task.front.cleanup_hold {
        return match resumable {
            true => "[r] → done".to_string(),
            false => "→ done".to_string(),
        };
    }
    if let Some(missing) = crate::commands::stranded_step(task, pipeline) {
        let note = format!("pick a step — `{missing}` is gone");
        return match resumable {
            true => format!("[r] {note}"),
            false => note,
        };
    }
    let target = crate::commands::resume_target(task, pipeline);
    let target = landed(pipeline, task, target, dependents);
    match resumable {
        true => format!("[r] → {target}"),
        false => format!("→ {target}"),
    }
}

/// Where resuming a paused task would carry it, if there is an answer to
/// give — `None` only for a task hand-edited onto `paused` with neither
/// `paused_at` nor `parked_from` recorded, which is a step nothing here can
/// guess.
///
/// Two different roads out of `paused`, told apart the same way
/// `commands::report::resume_road` tells them apart, through
/// `commands::caught_at`: a pause raised from `blocked` itself resumes to
/// `cleared_block_target`, a caught block or loop-max (`Caught::Blocked`)
/// resumes straight to `blocked` — exactly where it would have landed
/// unheld — a caught fail resumes by the step's own `on_fail` (at a command
/// step only for a task an earlier release held), a command step that release
/// held on a pass `blocked` gave rather than its own exit resumes onto the
/// step itself, an unblocker's
/// pass held by `gate_at: blocked` resumes through `cleared_block_target` to
/// the `on_pass` of the step the task stopped at, and everything else, a
/// plain gated pass, resumes by the step's own `on_pass`. A `parked_from` with no
/// gate — a person's own keypress, or a lane `escalate_clock` gave up on —
/// names nothing to pass: `unpark` sends the task straight back onto that
/// exact step, so this names the step itself rather than whatever comes
/// after it.
///
/// A gate's resume lands past the steps the task walks past, so its target is
/// named where it lands — see [`landed`]. `unpark` lands nowhere but the step
/// it names, so a park's is not.
fn paused_next(
    task: &crate::task::Task,
    pipeline: &crate::pipeline::Pipeline,
    dependents: usize,
) -> Option<String> {
    // A cleanup hold's park resumes at `done`, ahead of the gate it names —
    // see `resume_road`.
    if task.front.cleanup_hold {
        return Some(crate::pipeline::DONE.to_string());
    }
    if let Some(gated) = task.front.paused_at.as_deref() {
        let step = pipeline.step(gated)?;
        let caught = crate::commands::caught_at(task, gated);
        let target = match caught {
            // A pass an unblocker gave in place of a command that never exited 0:
            // handed back to the step itself — see `resume_road`.
            _ if crate::commands::command_pass_handed_back(task, step, gated) => gated.to_string(),
            None if task.front.blocked_from.as_deref() == Some(gated) => {
                crate::commands::cleared_block_target(task, pipeline, false)
            }
            // `gate_at: blocked` held an unblocker's pass: it resumes where the
            // pass would have gone unheld — see `resume_road`.
            Some(crate::commands::Caught::Pass)
                if crate::commands::held_unblocker_pass(task, gated) =>
            {
                crate::commands::held_pass_target(task, pipeline)
            }
            Some(crate::commands::Caught::Blocked) => crate::pipeline::BLOCKED.to_string(),
            // A held failure resumes down the step's `on_fail` — see
            // `resume_road`.
            Some(crate::commands::Caught::Fail) => step
                .destination(crate::pipeline::Outcome::Fail)
                .map(str::to_string)?,
            _ => step
                .destination(crate::pipeline::Outcome::Pass)
                .map(str::to_string)?,
        };
        return Some(landed(pipeline, task, target, dependents));
    }
    // A park on a step the pipeline dropped is refused by a plain resume, so
    // naming it as the destination would promise a resume that fails.
    task.front
        .parked_from
        .clone()
        .filter(|from| pipeline.step(from).is_some())
}

/// The step a paused task was held or parked on, when its pipeline no longer
/// defines it: a plain resume refuses such a task, so its row names the loss
/// in place of a destination.
///
/// Only `paused_at` and `parked_from` are read. [`crate::commands::
/// stranded_step`] also weighs `last_report`, which a gate that is still
/// defined does not need.
fn paused_on_missing_step<'a>(
    task: &'a crate::task::Task,
    pipeline: &crate::pipeline::Pipeline,
) -> Option<&'a str> {
    let front = &task.front;
    front
        .paused_at
        .as_deref()
        .or(front.parked_from.as_deref())
        .filter(|step| !crate::pipeline::RESERVED.contains(step) && pipeline.step(step).is_none())
}

/// The word this pause caught, prefixed onto the arrow the NEXT column draws
/// in front of [`paused_next`]'s own target — `None` for a plain gated pass,
/// which reads exactly as it always has, and for a pause raised from
/// `blocked` itself, which is not a catch of anything to name.
fn paused_arrow(task: &crate::task::Task) -> Option<String> {
    let gated = task.front.paused_at.as_deref()?;
    match crate::commands::caught_at(task, gated)? {
        crate::commands::Caught::Fail => Some(format!("{gated} failed")),
        crate::commands::Caught::Blocked => Some(format!("{gated} {}", crate::pipeline::BLOCKED)),
        crate::commands::Caught::Pass => None,
    }
}

/// The step a row names in its STEP column, and the step whose ledger lines
/// answer its OUT, COST and TIME: `task.stage()` itself, except on a row
/// that is stopped, where it is the step the stop came from.
///
/// A stopped task sits on `paused`, `hook_failed` or `blocked`, and the
/// row's STATE already says which, so a STEP repeating it would leave the
/// step the stop came from off the row entirely. `paused` is never a step a
/// lane banks under, and at an unstaffed `blocked` no lane ran for this
/// stop: `spent_at`, `cost_at` and `lane_time_at` all filter on
/// `entry.step`, and the lane that stopped banked under the step it ran.
///
/// `paused` reads `parked_from` first: a board park moves the task with
/// `set_stage_unbanked`, which leaves `arrived_from` naming the step before
/// the one it was parked on. Then `arrived_from`, which `set_stage` writes
/// on a gate's own move and on an unblocker's `--pause` alike — the latter
/// reads `blocked` there, the step that paused it, where its `paused_at`
/// still names the step that first blocked. `paused_at` comes last, for a
/// file with no `arrived_from` at all.
///
/// `blocked` reads `blocked_from`, then `arrived_from`, only when
/// `parked_on_blocked` says nobody staffs it: a staffed `blocked` runs an
/// unblocker lane, so `blocked` is the step at work and the row says so.
///
/// None of them set — a task paused from the board before it ever started,
/// or an old or hand-edited file — answers the stage itself, so such a row
/// draws exactly as it did before any of this was read.
fn origin_step(task: &crate::task::Task, parked_on_blocked: bool) -> &str {
    let front = &task.front;
    let origin = match task.stage() {
        crate::pipeline::PAUSED => front
            .parked_from
            .as_deref()
            .or(front.arrived_from.as_deref())
            .or(front.paused_at.as_deref()),
        crate::pipeline::BLOCKED if parked_on_blocked => front
            .blocked_from
            .as_deref()
            .or(front.arrived_from.as_deref()),
        // The stage the hook stopped it on: `queued` for a `queued` or
        // `started` hook, which both fire before the task leaves it, and
        // `done` for a `done` hook. `hook_paused` names the hook instead,
        // for a file with no `arrived_from`.
        crate::pipeline::HOOK_FAILED => front
            .arrived_from
            .as_deref()
            .or(front.hook_paused.as_deref()),
        _ => None,
    };
    origin.unwrap_or_else(|| task.stage())
}

/// What the next column says for a task whose worktree is being cut, and for
/// how long that has gone on.
fn cutting_line(ran: Duration) -> String {
    format!(
        "cutting worktree {} (stopped at {})",
        crate::tracking::minutes(ran),
        crate::tracking::minutes(crate::repo::GIT_HOOK_TIMEOUT),
    )
}

/// The rows themselves, from state already read. Split out so the board can
/// read the queue and the lane list once per frame and share both.
///
/// Routes, walks the lanes and reads the slot holds for itself, for a caller
/// with no footer to share them with; [`build`] reads those once and calls
/// [`rows_on`] instead.
///
/// `grace` is [`Board`]'s per-task memory of when a row's stage last changed
/// — `Some` only from the live `Board::frame`, so a task fresh off a handoff
/// with no lane up yet reads `Running` rather than `Queued` for one ordinary
/// gap. `rows()`'s one-shot snapshot, and every test call here, pass `None`
/// and keep the plain `Queued` reading — there is no such memory to read.
///
/// Every argument is a distinct piece of state already read once per frame
/// — bundling them into a struct only to pass one reference would hide that.
#[allow(clippy::too_many_arguments)]
fn build_rows(
    repo: &Repo,
    tasks: &[crate::task::Task],
    pipelines: &Pipelines,
    graph: &Graph,
    lanes: &[crate::mux::Lane],
    ledger: &crate::usage::LedgerTotals,
    grace: Option<&BTreeMap<String, Instant>>,
) -> Result<Vec<Row>> {
    let routing = route(repo, tasks, pipelines);
    let used = slots_used(repo, tasks, &routing.pipelines, lanes);
    let held = held_slots(repo, &routing.pipelines, tasks, graph, &used);
    rows_on(
        repo, tasks, &routing, graph, lanes, ledger, grace, &used, &held, false,
    )
}

/// The pipelines a frame reads its rows and its slots by, and every task
/// those pipelines cannot route.
struct Routing<'p> {
    pipelines: std::borrow::Cow<'p, Pipelines>,
    /// Each task the running dispatcher's copy cannot route, by id, with
    /// the reason in a sentence a row can print.
    refused: BTreeMap<String, String>,
}

/// Every row's NEXT names the step a resume takes, and while a dispatcher
/// runs `spoolway resume` takes it on the dispatcher's copy of the
/// pipelines. So both readers of these rows — the board and `queue list` —
/// route here, on each reading, rather than on whatever files their caller
/// loaded: a dispatcher can start or stop while a board is open. A task
/// naming a pipeline that dispatcher never loaded is drawn as an unroutable
/// row, so one such task does not stop the board redrawing every other.
///
/// Read once a frame: the rows, the slots the footer counts and the slots
/// `reserve` holds all route on the one answer, so the footer and NEXT
/// cannot read a dispatcher that started or stopped between two reads.
fn route<'p>(repo: &Repo, tasks: &[crate::task::Task], pipelines: &'p Pipelines) -> Routing<'p> {
    match crate::pipeline_snapshot::for_tasks(repo, tasks) {
        Some(snapshot) => Routing {
            pipelines: std::borrow::Cow::Owned(snapshot.pipelines),
            refused: snapshot.refused,
        },
        None => Routing {
            pipelines: std::borrow::Cow::Borrowed(pipelines),
            refused: BTreeMap::new(),
        },
    }
}

/// [`build_rows`] over a frame's [`route`], its [`slots_used`] walk and its
/// [`held_slots`], all three read once by the caller, so [`build`] can hand
/// the same reading to the footer.
///
/// `stopped` is true only for the dispatch tab while no dispatcher holds the
/// lock: a queued task that nothing but the dispatcher holds back then reads
/// `dispatcher is not running`, since no worker slot will ever free up for
/// it. `spoolway queue list` reads with `false`, so its rows do not depend on
/// whether a dispatcher is up.
#[allow(clippy::too_many_arguments)]
fn rows_on(
    repo: &Repo,
    tasks: &[crate::task::Task],
    routing: &Routing,
    graph: &Graph,
    lanes: &[crate::mux::Lane],
    ledger: &crate::usage::LedgerTotals,
    grace: Option<&BTreeMap<String, Instant>>,
    used: &SlotsUsed,
    held: &BTreeMap<crate::dispatch::Cap, Vec<String>>,
    stopped: bool,
) -> Result<Vec<Row>> {
    let pipelines = &*routing.pipelines;
    let refused = &routing.refused;
    // The dispatcher's own record of what it has started outside a lane. Built
    // once: it is a handle on a directory, and every task below asks it the
    // same question.
    let runs = crate::command_step::Runs::new(&repo.commands_dir());
    // Every step id any pipeline here declares, for parsing a lane name back
    // into the step and task it belongs to — the same lookup `slots_used`
    // and `spoolway resume` both already do, needed here for `lane_busy`.
    let step_ids = pipelines.all_step_ids();
    // Every session a live lane still backs this frame. `live_session` caches
    // one transcript reading per session process-wide, and nothing ever
    // dropped an entry once the lane behind it was gone — a dispatcher up for
    // weeks held thousands of dead ones (review finding 54). The set collected
    // here prunes the cache at the end of the reading.
    let mut live_sessions: HashSet<String> = HashSet::new();
    // Every task a live dispatcher is booting a lane or starting a command
    // step for this frame, and the step it is booting — empty with no
    // dispatcher behind the lock, so a mark a killed one left never pins a
    // row on `starting`.
    let claims = crate::claim::live(repo);
    // The dispatcher's own record of every lane, read once a frame: whether
    // a lane's last reminder went unanswered lives here and nowhere the
    // board can see otherwise, since the board is a separate process. Read
    // without the dispatcher's own loader, which logs a corrupt file to the
    // problem log on every call.
    let lane_records = crate::dispatch::peek_lane_records(repo);
    let mut rows: Vec<Row> = Vec::new();
    for task in tasks {
        if let Some(refusal) = refused.get(task.id()) {
            rows.push(unroutable_row(repo, tasks, graph, task, refusal));
            continue;
        }
        let pipeline = match pipelines.for_task(task) {
            Ok(pipeline) => pipeline,
            // A task naming a pipeline that is not on disk is one row's
            // problem, not the whole listing's: failing here made one stale
            // `pipeline:` hide every other task from `queue list` and the
            // board. The dispatcher holds it and starts the rest; this keeps
            // the row drawn, saying why.
            Err(_) => {
                let name = task.front.pipeline.as_deref().unwrap_or("");
                if let Some(clash) = pipelines.clashes.get(name) {
                    let mut row = unroutable_row(repo, tasks, graph, task, &clash.held_line(name));
                    row.state = State::Held;
                    rows.push(row);
                    continue;
                }
                if !name.trim().is_empty() {
                    let why = Pipelines::missing_line(task, name.trim());
                    let mut row = unroutable_row(repo, tasks, graph, task, &why);
                    row.state = State::Held;
                    rows.push(row);
                    continue;
                }
                let why = "has no pipeline — set `pipeline:` in the task file".to_string();
                rows.push(unroutable_row(repo, tasks, graph, task, &why));
                continue;
            }
        };
        let step = pipeline.step(task.stage());
        // Read off the graph this frame already built, for every step NEXT
        // names: the `last:` rule needs the open tasks above this one.
        let dependents =
            crate::dispatch::same_group_dependents(repo, pipelines, tasks, graph, task);
        // The step a boot mark names, when there is one. It is what STEP
        // reads for this row: a task coming off `queued` keeps that stage
        // on disk until its boot has returned, and the row should name the
        // step being booted rather than the queue it is leaving.
        let claimed = claims.get(task.id()).map(String::as_str);
        // Parked in front of a person, rather than a lane spoolway is about to
        // start there — the one question that decides whether a task on
        // `blocked` reads as a row like any other running step or as a wait.
        let parked_on_blocked =
            task.stage() == crate::pipeline::BLOCKED && !pipeline.blocked_is_staffed();
        // The step a stopped row came from, and the stage itself on every
        // other row. STEP, the arrival count and the ledger's figures all
        // read it, so a stopped row describes one step throughout.
        let origin = origin_step(task, parked_on_blocked);
        let shown_stage = claimed.unwrap_or(origin);
        // How many times the task has reached the step STEP names, whichever
        // route carried it there each time. Computed once, ahead of the
        // match below, because it is a fact about the step a task sits on
        // and not about any one of the states that match branches out into.
        let arrivals = task.rounds_at(shown_stage);
        let lane = crate::mux::lane_name(task.stage(), task);
        let key = crate::mux::run_key(task.stage(), task.id());
        // By name alone: a task's lane runs in its own worktree, so the
        // checkout path is no test of ownership here the way it is in a pass.
        //
        // A lane whose record says `kept` is not the step's live lane: it is
        // an idle pane left open from an earlier visit, and the dispatcher
        // leaves it out of every count of what is running. Reading it as
        // live made a task the dispatcher was holding show `running` for as
        // long as the hold lasted. A fresh lane's record is written with
        // `kept: false`, so the row turns to running when one starts.
        let live_lane = lanes
            .iter()
            .find(|l| l.name == lane)
            .filter(|_| !lane_records.get(&lane).is_some_and(|r| r.is_kept()));
        let live = live_lane.is_some();
        // One read of the transcript, for the three figures that come off it.
        let session = live
            .then(|| live_session(repo, ledger, &lane, &key, &mut live_sessions))
            .flatten();

        // A command step's run is not a lane. It is a detached process the
        // dispatcher tracks under the project's own `commands/`, and the
        // multiplexer has never heard of it — so asking the lane list alone,
        // a task halfway through a three-quarter-hour `gate` read as
        // `queued`, the very word a task waiting for a worker slot gets. A
        // board of queued rows that do not move is a board saying the
        // dispatcher has stopped, which is the one thing it was not doing.
        //
        // Asked by `key`, not `lane`: a run is filed under the numbered id,
        // where a routine's lane drops it.
        let command_run = step
            .filter(|step| step.kind() == crate::pipeline::StepKind::Command)
            .filter(|_| runs.state(&key) == crate::command_step::RunState::Running)
            .and(Some(&key));

        // A serial step this task has not started because another task's run
        // of it is still going — the same question
        // [`crate::dispatch::Dispatcher::run_command`]'s `Fresh` arm asks
        // before it will start one, over the same peers: every other task in
        // the project, since a run's key names no pipeline of its own.
        let serial_holder = step
            .filter(|step| step.kind() == crate::pipeline::StepKind::Command)
            .filter(|_| runs.state(&key) == crate::command_step::RunState::Fresh)
            .and_then(|step| {
                runs.serial_holder(
                    &step.id,
                    pipelines.serial_peers(&step.id, task.id(), tasks.iter().map(|t| t.id())),
                )
            });

        // How long this task's worktree cut has been going, when one is. Only
        // a task not yet running a step can have one.
        let cutting = (!live)
            .then(|| crate::cut::running(repo, task.id()))
            .flatten();

        // What happens to this task next. For one that is moving that is the
        // step it goes to; for one that is stuck it is whatever has to happen
        // before it moves at all, which is a person far more often than a step.
        let (state, next, resumable) = match step {
            // Ahead of every other arm, the task's own stage included: while
            // the mark stands the dispatcher is booting this step, whatever
            // the task file still says.
            _ if claimed.is_some() => (
                State::Starting,
                onward(task, pipeline, shown_stage, dependents),
                false,
            ),
            // The dispatcher's own states. `queued` names the dependency it is
            // held by, which is the only thing worth saying about a task there
            // — a fixed description said the same thing at every one of them.
            _ if task.stage() == crate::pipeline::QUEUED => {
                let dependency = crate::commands::dependency_note(graph, task.id());
                // Every task on `queued` reads `queued`, whatever it is
                // waiting for. A dependency that can never arrive — one
                // that is blocked, one that is paused, or a
                // cycle — used to be drawn apart, but the dispatcher has
                // never treated it apart: `graph.ready()` passes over any
                // task whose dependencies have not all finished, so a dead
                // wait and an ordinary one sit on the same step for the
                // same reason. The graph is not asked here at all, which
                // also retires the substring-matching that once decided
                // this — `starts_with("unreachable")`, `contains("cycle")`
                // over the rendered note made `waiting on: park-lifecycle`
                // report itself as a dependency cycle.
                //
                // The gate only ranks a candidate now, it does not drop one
                // — so a task it has ranked behind another group is not
                // held apart from every other task waiting on a worker
                // slot, and reads the same line the rest of them do. Only a
                // slot `reserve` holds for a started group is named apart,
                // since the footer can then show a free slot the task may
                // not take — see `held_note`.
                //
                // A lifecycle hook still running is the real wait: the task
                // cannot leave `queued` until it exits, and it is stopped at
                // its limit, so the row names it, how long it has run and
                // when it will be stopped.
                let hook = crate::tracking::running_hook(repo, task).map(|(event, ran)| {
                    format!(
                        "`{event}` hook running {} (stopped at {})",
                        crate::tracking::minutes(ran),
                        crate::tracking::minutes(crate::tracking::LIFECYCLE_TIMEOUT),
                    )
                });
                //
                // So is a worktree cut still going: an agent step's task
                // stays on `queued` for the whole cut, and the cut is what it
                // waits on, not a worker slot.
                //
                // The dispatcher parks a task with a stale `gate_at:` at its
                // next pass, so the row says why now rather than "waiting for
                // a worker slot".
                let stale = crate::commands::stale_gate_at(task, pipeline)
                    .map(|gate_at| crate::commands::stale_gate_line(task, pipeline, gate_at));
                match (stale, hook, cutting, dependency) {
                    (Some(stale), _, _, _) => (State::Queued, stale, false),
                    (None, Some(hook), _, _) => (State::Queued, hook, false),
                    (None, None, Some(ran), _) => (State::Starting, cutting_line(ran), false),
                    (None, None, None, Some(d)) => (State::Queued, d, false),
                    // Once nothing else holds the task, a slot held for a
                    // started group under `reserve` is what keeps it out,
                    // and the row names the group. Otherwise, when its
                    // dependency has finished, the base it is cut from and
                    // opens against is not the dependency's branch. With no
                    // dispatcher running, all three give way to the one
                    // thing actually missing, which is the dispatcher.
                    (None, None, None, None) if stopped => (
                        State::Queued,
                        "dispatcher is not running".to_string(),
                        false,
                    ),
                    (None, None, None, None) => (
                        State::Queued,
                        held_note(repo, pipeline, graph, task, dependents, used, held)
                            .or_else(|| closed_dependency_note(repo, task))
                            .unwrap_or_else(|| "waiting for a worker slot to free up".to_string()),
                        false,
                    ),
                }
            }
            _ if parked_on_blocked => {
                // A block only offers the resume key once whatever put it
                // here is actually clear: every dependency finished, exactly
                // as `queued` demanded to let this task start at all, and no
                // lane of its own still mid-turn — resuming into a pane a
                // person or an agent is actively using would race it.
                let resumable = graph.ready(task.id()) && !lane_busy(lanes, &step_ids, task);
                (
                    State::Blocked,
                    blocked_next(task, pipeline, resumable, dependents),
                    resumable,
                )
            }
            // The step a pass would carry it to, not a description of what it
            // is waiting on — the same two conditions a block reads its
            // resumability by, dependencies and a busy lane, except for a
            // `pause`/Escape park, whose own lane being busy does not count
            // against it below. Also except when nothing here names a real
            // step at all: no gate (`paused_at`) and no
            // `pause`/`escalate_clock` park (`parked_from`) is exactly the
            // shape `park` leaves on a task still on `queued` — see `park`'s
            // own docs — and `resume_target` is the same answer `resume_road`
            // itself reads for that shape. Its `queued` means there is
            // no step of this task's own to check a dependency or a lane
            // against: `queued` is where that check belongs, and this row
            // goes straight back to it.
            None if task.stage() == crate::pipeline::PAUSED => {
                let never_started = task.front.paused_at.is_none()
                    && task.front.parked_from.is_none()
                    && crate::commands::resume_target(task, pipeline) == crate::pipeline::QUEUED;
                if never_started {
                    // Parked for a `gate_at:` no hold honours (no such step,
                    // or a command step): a resume only parks it again until
                    // the task file is changed.
                    let next = match crate::commands::stale_gate_at(task, pipeline) {
                        Some(gate_at) => crate::commands::stale_gate_line(task, pipeline, gate_at),
                        None => "→ queued — [r] resumes it".to_string(),
                    };
                    (State::Paused, next, true)
                } else {
                    // A row parked by a person's own Escape or the board's
                    // `pause` (`parked_from` set, `escalated: false`) is a
                    // different case from a gate: its own lane is expected
                    // to still be alive, typed into or working away, and `r`
                    // has to reach it anyway rather than wait for that lane
                    // to go quiet — see `dispatch::auto_restore_parked`,
                    // which does the same thing on its own once the lane is
                    // next seen `Working`. A gate (`paused_at` set, no
                    // `parked_from`) and an escalated park still follow the
                    // ordinary rule below unchanged — a person's own hand is
                    // expected to look at those, and `r` racing a lane still
                    // mid-turn there is exactly what `lane_busy` guards
                    // against.
                    let parked_by_a_person =
                        task.front.parked_from.is_some() && !task.front.escalated;
                    let resumable = graph.ready(task.id())
                        && (parked_by_a_person || !lane_busy(lanes, &step_ids, task));
                    let target = paused_next(task, pipeline, dependents);
                    // The word this pause caught, ahead of the arrow — "review
                    // failed → implement" rather than a bare "→ implement" —
                    // so a caught fail or block never reads like the plain
                    // pass a gate always used to mean. `None` for that plain
                    // pass leaves the arrow exactly as it always drew.
                    let arrow = match paused_arrow(task) {
                        Some(label) => format!("{label} →"),
                        None => "→".to_string(),
                    };
                    let next = match (target, resumable) {
                        // The step it was held or parked on is gone, so there
                        // is no destination to draw; the row says what was
                        // lost, and a resume asks for a `--stage`.
                        (None, _) if let Some(missing) = paused_on_missing_step(task, pipeline) => {
                            format!(
                                "stopped at `{missing}`, which `{}` no longer defines",
                                pipeline.name
                            )
                        }
                        // A stop's own park: the next start resumes it on its
                        // own — see `resume_stop_parked` — so the row says
                        // that rather than offering a key. `r` still works.
                        (Some(step), _) if task.front.parked_by_stop => {
                            format!("{arrow} {step} — resumes when dispatching starts")
                        }
                        (Some(step), true) => format!("[r] {arrow} {step}"),
                        (Some(step), false) => format!("{arrow} {step}"),
                        // Nothing to name: a gated step has no pass
                        // destination, or neither `paused_at` nor
                        // `parked_from` is set. The row must still say
                        // something, and `r` may resume at once with no picker.
                        // A step the pipeline dropped is the arm above.
                        (None, true) => "[r] resume".to_string(),
                        (None, false) => "no step named".to_string(),
                    };
                    (State::Paused, next, resumable)
                }
            }
            // Always resumable: rerunning a hook races no lane, since a
            // `queued` or `started` hook fires before any lane starts and a
            // `done` hook after every lane has finished. `r` skips the
            // picker here, as `resume_cursor` says. `k` skips the hook
            // instead, and is offered on no other row.
            None if task.stage() == crate::pipeline::HOOK_FAILED => (
                State::HookFailed,
                "[r] rerun hook  [k] skip hook".to_string(),
                true,
            ),
            None if task.stage() == crate::pipeline::DONE => {
                // The `done` hook runs before the task archives, so a hung
                // one holds the row here; name it the way `queued` does.
                let next = match crate::tracking::running_hook(repo, task) {
                    Some((event, ran)) => format!(
                        "`{event}` hook running {} (stopped at {})",
                        crate::tracking::minutes(ran),
                        crate::tracking::minutes(crate::tracking::LIFECYCLE_TIMEOUT),
                    ),
                    None => "finished".to_string(),
                };
                (State::Queued, next, false)
            }
            None => (
                State::Unknown,
                format!("unknown step `{}` — not in this pipeline", task.stage()),
                false,
            ),
            // A pane holding a permission prompt — herdr's own read of
            // `live_lane.status`, never inferred from silence and never
            // sticky: asked fresh every redraw, so the row flips back to
            // `Running` the instant the prompt is answered, with nothing
            // here to un-mark. Not resumable: the task has not stopped, and
            // the one thing to do about a live prompt is press a key in the
            // pane holding it, not reroute the task through `spoolway
            // resume`.
            //
            // A claude lane whose launch found its folder untrusted is held
            // on Claude's trust dialog, so the row names the folder and the
            // button. Nothing more: a Yes in the lane saves trust for the
            // lane's repo, filed under its main checkout, so no second fix is
            // needed. Any other prompt, the pre-approved-settings dialog
            // included, keeps the plain line.
            Some(_) if live_lane.is_some_and(|l| l.status == crate::mux::LaneStatus::Blocked) => (
                State::Prompt,
                match lane_records.get(&lane).and_then(|r| r.untrusted()) {
                    Some(folder) => format!(
                        "trust {}: press Yes in pane `{lane}`",
                        crate::repo::shorten_home(folder)
                    ),
                    None => format!("press a key in pane `{lane}`"),
                },
                false,
            ),
            // The task's worktree is being cut by a run beside the
            // dispatcher's pass: a repository hook is slow, and only this task
            // waits on it.
            Some(_) if cutting.is_some() => (
                State::Starting,
                cutting_line(cutting.unwrap_or_default()),
                false,
            ),
            Some(_) if serial_holder.is_some() => (
                State::Waiting,
                format!("serial: after {}", serial_holder.unwrap_or_default()),
                false,
            ),
            Some(step) => {
                // A handoff just landed and no lane is up for it yet — the
                // ordinary gap between `spoolway report` writing the new
                // stage and the dispatcher's next pass starting a lane
                // there. Indistinguishable on disk from a task genuinely out
                // of workers, so only the board's own memory of when this
                // row's stage last changed can tell the two apart; a task
                // still on `queued` has no such memory to consult in the
                // first place, since that arm above never reaches here.
                let mid_handoff = grace
                    .and_then(|arrived| arrived.get(task.id()))
                    .is_some_and(|since| since.elapsed() < HANDOFF_GRACE);
                // Only a lane herdr calls settled can be silent. The record
                // is a pass behind the pane, so a lane already back at work
                // would otherwise read silent until the next pass cleared it.
                // An `Unknown` lane may be at work too, and the dispatcher
                // refreshes the flag only for a settled one, so for it the
                // flag is stale.
                let silent = live_lane
                    .filter(|l| l.status.is_settled())
                    .and_then(|_| lane_records.get(&lane))
                    .is_some_and(|record| record.silent_since().is_some());
                let state = match (silent, live || command_run.is_some() || mid_handoff) {
                    (true, _) => State::Silent,
                    (false, true) => State::Running,
                    (false, false) => State::Queued,
                };
                // A command that already exited non-zero is only waiting for
                // a slot to land its `on_fail` destination, so that is where
                // the row points, not at the `on_pass` one.
                let next = match failed_command_exit(&runs, &key, step) {
                    Some(_) if task.front.gate_at.as_deref() != Some(step.id.as_str()) => {
                        let to = step
                            .on_fail
                            .clone()
                            .unwrap_or_else(|| crate::pipeline::BLOCKED.to_string());
                        let landing =
                            crate::dispatch::land_past_hidden(pipeline, task, to, dependents);
                        let walked = crate::commands::walked_past_budgets(pipeline, &landing);
                        // The dispatcher turns a fail aside to `blocked`
                        // when its destination's `loop:` is spent or its
                        // route leads back to a step past its own. A pass
                        // is never turned aside, so `onward` below asks
                        // nothing.
                        let to = crate::commands::budgeted_destination(
                            pipeline,
                            task,
                            landing.destination,
                            crate::commands::Move::Fail { walked: &walked },
                        );
                        format!("→ {to}")
                    }
                    _ => onward(task, pipeline, &step.id, dependents),
                };
                (state, next, false)
            }
        };
        // The lane's clock, which runs from the launch of the round in flight
        // — so it is the round's own time, and nothing has banked it yet.
        let elapsed = match live {
            true => task
                .front
                .launched_at
                .map(|launched| (jiff::Timestamp::now().as_second() - launched).max(0)),
            false => None,
        };
        // Live goes by whether the lane itself is open, not by whether a
        // transcript could be read from it — a lane that has just launched is
        // live before it has written a byte, and its clock still runs.
        // A command run's clock comes off its own pid file rather than
        // `launched_at`, which is the last *lane*'s launch and would date a
        // running `gate` to whatever agent step ran before it.
        let lane_time = match (command_run, live) {
            (Some(key), _) => runs.elapsed(key).map(|ran| ran.as_secs() as i64),
            (None, true) => elapsed,
            (None, false) => lane_time_at(ledger, task.id(), origin),
        };
        let held_by_teardown = parked_on_blocked && teardown_hold(task).is_some();
        let row_stage = match held_by_teardown {
            true => crate::pipeline::BLOCKED,
            false => shown_stage,
        };
        rows.push(Row {
            id: task.id().to_string(),
            routine: task.routine().map(str::to_string),
            group: task.front.group.clone(),
            issue_url: issue_url_of(task),
            after: stacked_after(repo, tasks, task),
            // A task teardown held reads `blocked`, since the step it came
            // from is not where the work stands: it is in the worktree. The
            // arrival count follows the stage drawn beside it, as
            // [`Row::arrivals`] promises; the ledger figures stay with the
            // step that spent them.
            stage: row_stage.to_string(),
            arrivals: match held_by_teardown {
                true => task.rounds_at(row_stage),
                false => arrivals,
            },
            pipeline: pipeline.name.clone(),
            state,
            depth: graph.depth(task.id()),
            // Mirrors `Candidate::steps_left`: the pipeline's own length less
            // one, less the step's raw index — comparable across pipelines of
            // different lengths, which a raw index alone is not.
            steps_left: pipeline.steps.len() as i32 - 1 - pipeline.priority(task.stage()),
            dependents: graph.dependents(task.id()),
            ctx: session
                .as_ref()
                .and_then(|session| percent_of(repo, session, step)),
            // While a lane is live the conversation itself is the better
            // answer, and the only one there is: the ledger banks a step when
            // it settles, by which time the task has moved on to the next one.
            out: match &session {
                Some(session) => Some(session.output),
                None => spent_at(ledger, task.id(), origin),
            },
            // Same two sources as OUT, in the same order and for the same
            // reason: a running step is banked only once it settles, by which
            // time the task has moved on.
            cost: match &session {
                Some(session) => session.cost,
                None => cost_at(ledger, task.id(), origin),
            },
            lane_time,
            next,
            resumable,
        });
    }
    rows.sort_by(|a, b| a.key().cmp(&b.key()));

    forget_dead_live_sessions(&live_sessions);
    Ok(rows)
}

/// Whether any of `task`'s own lanes — wherever the pipeline last put one,
/// not necessarily the step it is parked on — is mid-turn right now.
///
/// A parked task's lane keeps the name of the step it paused or blocked at,
/// not `paused`/`blocked` itself: nothing ever starts a lane *at* either of
/// those, so building a lane name from the task's current stage — the way an
/// ordinary running row does — would look for a lane that can never exist.
/// Matched by task alone instead, the same way `spoolway resume` frees a
/// stale one.
fn lane_busy(lanes: &[crate::mux::Lane], step_ids: &[&str], task: &crate::task::Task) -> bool {
    lanes.iter().any(|lane| {
        crate::mux::parse_lane_name(&lane.name, step_ids).is_some()
            && crate::mux::lane_of_task(&lane.name, task)
            // Spelled out rather than `is_busy()`: resuming into a lane on a
            // permission prompt would race the prompt exactly as resuming
            // into a working one would race the turn, so `Blocked` keeps a
            // parked or paused task non-resumable too.
            && matches!(
                lane.status,
                crate::mux::LaneStatus::Working | crate::mux::LaneStatus::Blocked
            )
    })
}

/// The masthead's header cells, joined with ` · ` by [`paint`]: who is
/// dispatching and which build this is. `finishing` is [`finish_settled`]'s
/// count, `Some` exactly while no dispatcher holds the lock.
fn header_cells(phase: Phase, finishing: Option<usize>, version: String) -> Vec<String> {
    match phase {
        Phase::Watching {
            holder: Some(pid), ..
        } => {
            vec![
                "dispatcher running".to_string(),
                format!("pid {pid}"),
                version,
            ]
        }
        // Nothing is dispatching, so there is no pid to name — this
        // process's own would read as a dispatcher that is not there.
        Phase::Watching { holder: None, .. } => {
            let mut header = vec!["dispatcher stopped".to_string()];
            // Left out at zero: a stopped board with nothing still working
            // has nothing to count down.
            match finishing {
                Some(1) => header.push("1 step finishing".to_string()),
                Some(n) if n > 1 => header.push(format!("{n} steps finishing")),
                _ => {}
            }
            header.push(version);
            header
        }
    }
}

/// What a stopped board makes of the rows [`build_rows`] drew: every step
/// still working is counted, and every one that has finished reads
/// [`State::Finished`] instead. Returns the count, which is what the header's
/// `N steps finishing` and the spool's turning both read.
///
/// Only called while no dispatcher holds the lock. With one up a finished
/// step moves on within a pass, so the `Running` it reads for that moment is
/// honest; with none up it would read `Running` until someone started one,
/// with its clock still counting and the spool still turning over a board on
/// which nothing is working at all.
///
/// Working is herdr's own read of the lane — anything not settled, so
/// `Working`, a `Blocked` prompt and an `Unknown` all count — or a command
/// run still in flight. A lane that has settled, or a command run that has
/// exited, has finished: an exited run already reads `Queued` off
/// [`build_rows`], since no lane or running run backs it, so that state is
/// taken here too. A `Silent` lane is a settled one, so it finishes here
/// like any other: with no dispatcher up, nothing is reminding it either.
///
/// `frozen` is the board's memory of the TIME each finished step read the
/// first frame it was seen finished, by run key, so its clock stops there
/// rather than going on counting from `launched_at` — the same kind of
/// memory `Board::arrived` keeps for the handoff grace. A lane that starts
/// working again, or leaves the board, drops its entry, so it counts live
/// once more.
fn finish_settled(
    repo: &Repo,
    tasks: &[crate::task::Task],
    rows: &mut [Row],
    lanes: &[crate::mux::Lane],
    frozen: &mut BTreeMap<String, Option<i64>>,
) -> usize {
    let runs = crate::command_step::Runs::new(&repo.commands_dir());
    // A kept lane is an idle pane left from an earlier visit to the step, not
    // this visit's lane: matched here it would turn a `queued` row into
    // `finished` while dispatching is stopped.
    let kept = crate::dispatch::kept_lane_names(repo);
    let mut working = 0;
    let mut finished: BTreeSet<String> = BTreeSet::new();
    for row in rows.iter_mut() {
        if !matches!(
            row.state,
            State::Running | State::Silent | State::Prompt | State::Queued
        ) {
            continue;
        }
        // `Row` holds no task, only its id, so the lane name comes from the
        // task the row was built from. A row whose task has left the queue
        // since has no lane of its own to find.
        let lane = tasks
            .iter()
            .find(|task| task.id() == row.id)
            .map(|task| crate::mux::lane_name(&row.stage, task));
        let key = crate::mux::run_key(&row.stage, &row.id);
        // The TIME this row reads if it has finished, before any frozen
        // figure: a lane's own `now - launched_at`, already on the row, or an
        // exited run's time since it started, which `build_rows` never put
        // there because it only times a run still in flight.
        let time = match lanes
            .iter()
            .find(|l| Some(&l.name) == lane.as_ref() && !kept.contains(&l.name))
        {
            Some(live) if live.status.is_settled() => row.lane_time,
            Some(_) => {
                working += 1;
                continue;
            }
            None => match runs.state(&key) {
                crate::command_step::RunState::Running => {
                    working += 1;
                    continue;
                }
                crate::command_step::RunState::Exited(_) => {
                    runs.elapsed(&key).map(|ran| ran.as_secs() as i64)
                }
                _ => continue,
            },
        };
        row.state = State::Finished;
        row.next = "moves on when dispatching starts".to_string();
        row.lane_time = *frozen.entry(key.clone()).or_insert(time);
        finished.insert(key);
    }
    frozen.retain(|key, _| finished.contains(key));
    working
}

/// What [`cached_archive`] last read, and the archive directory's own mtime
/// at that read — the one signal that changes when a task is filed into it,
/// whatever the platform.
struct ArchiveCache {
    dir: PathBuf,
    dir_mtime: SystemTime,
    tasks: Arc<Vec<crate::archive_index::Entry>>,
}

/// [`crate::archive_index::read_at`] over an archive directory, cached
/// process-wide and re-read only once the directory's own mtime moves.
///
/// A directory's mtime changes exactly when an entry is added to or removed
/// from it — a POSIX guarantee independent of any one file's own content —
/// and an archived task file is never rewritten in place once filed: nothing
/// edits a task already there, so that one signal is enough to know a re-read
/// is worth its cost. The re-read is of the archive index, one small file,
/// and never of the task files themselves, so a task being archived adds one
/// entry here however many are already held. Holding index entries rather
/// than whole tasks also keeps every archived task's full text out of memory.
/// This is the same shape [`crate::usage::totals`] takes for the ledger
/// beside it.
///
/// Returns a shared handle rather than an owned `Vec`, for the same reason
/// `totals` does: a warm cache the directory's mtime says is still
/// current hands back a clone of the `Arc` — a refcount bump — never a copy
/// of however many tasks are archived. Only the pass that finds the mtime
/// has moved pays to re-read the index, not every idle frame after.
fn cached_archive(dir: &Path) -> Result<Arc<Vec<crate::archive_index::Entry>>> {
    static CACHE: OnceLock<Mutex<Option<ArchiveCache>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let dir_mtime = std::fs::metadata(dir).and_then(|meta| meta.modified()).ok();

    if let Ok(mut guard) = cache.lock() {
        if let (Some(cached), Some(dir_mtime)) = (guard.as_ref(), dir_mtime)
            && cached.dir == dir
            && cached.dir_mtime == dir_mtime
        {
            return Ok(Arc::clone(&cached.tasks));
        }
        let tasks = Arc::new(crate::archive_index::read_at(dir)?);
        if let Some(dir_mtime) = dir_mtime {
            *guard = Some(ArchiveCache {
                dir: dir.to_path_buf(),
                dir_mtime,
                tasks: Arc::clone(&tasks),
            });
        }
        return Ok(tasks);
    }
    Ok(Arc::new(crate::archive_index::read_at(dir)?))
}

/// One queue file [`cached_queue`] has already parsed: the bytes it parsed
/// from, and what came of them — a [`Task`](crate::task::Task) on success, or
/// the message a [`LoadProblem`](crate::task::LoadProblem) would carry on
/// failure. Keeping the outcome rather than just the `Task` means a cache hit
/// on a file that does not parse still reports the same problem it did the
/// first time, instead of silently dropping it the second frame.
struct CachedQueueFile {
    bytes: String,
    outcome: Result<crate::task::Task, String>,
}

/// [`cached_queue`]'s own state between calls: the directory it last read,
/// and every file in it that is still on disk, keyed by path.
struct QueueCache {
    dir: PathBuf,
    files: HashMap<PathBuf, CachedQueueFile>,
}

/// Every queue file [`cached_queue_in`] has read the bytes of so far in this
/// process, with the thread that read it — test-only, the same shape as
/// [`crate::repo::runs_under`] and for the same reasons: scoped by path so
/// a test counts only its own queue, and by thread so it can tell its own
/// reads from the board's reader thread's.
#[cfg(test)]
static QUEUE_READS: Mutex<Vec<(PathBuf, std::thread::ThreadId)>> = Mutex::new(Vec::new());

/// How many files under `dir` [`cached_queue_in`] has read so far on the
/// calling thread — see [`QUEUE_READS`].
#[cfg(test)]
pub(crate) fn queue_reads_here_under(dir: &Path) -> usize {
    let here = std::thread::current().id();
    QUEUE_READS
        .lock()
        .map(|reads| {
            reads
                .iter()
                .filter(|(path, thread)| *thread == here && path.starts_with(dir))
                .count()
        })
        .unwrap_or(0)
}

/// [`crate::task::load_dir`] over the queue directory, parsing a file again
/// only when its bytes differ from the bytes this cached it from last — the
/// per-file sibling of [`cached_archive`]'s directory-wide one.
///
/// A queue file is rewritten in place on nearly every pass that touches
/// it — a stage move, a round banked, `touched` stamped — so, unlike the
/// archive, there is no single directory-mtime that tells "nothing in here
/// changed"; each file has to be compared on its own. The file is still read
/// in full on every call, same as
/// [`Repo::tasks_and_problems`](crate::repo::Repo::tasks_and_problems) does —
/// this only skips the YAML parse once the bytes just read are the ones
/// already parsed. That parse, not the read, is what scaled with the queue
/// and ran on every one-second frame.
///
/// A poisoned lock falls back to a plain, uncached [`crate::task::load_dir`]
/// and counts every file as freshly parsed, the same fallback shape
/// [`cached_archive`] takes — one frame paying full price rather than the
/// whole board failing to draw.
///
/// Returns the parsed tasks, the load problems for files that would not
/// parse — reported exactly as [`crate::task::load_dir`] reports them — and
/// how many files were freshly parsed this call, the count the acceptance
/// test reads rather than timing the call.
fn cached_queue(
    dir: &Path,
) -> Result<(Vec<crate::task::Task>, Vec<crate::task::LoadProblem>, usize)> {
    static CACHE: OnceLock<Mutex<Option<QueueCache>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));

    if let Ok(mut guard) = cache.lock() {
        let needs_reset = !matches!(guard.as_ref(), Some(cached) if cached.dir == dir);
        if needs_reset {
            *guard = Some(QueueCache {
                dir: dir.to_path_buf(),
                files: HashMap::new(),
            });
        }
        let state = guard.as_mut().expect("just set above");
        return cached_queue_in(dir, state);
    }
    let (tasks, problems) = crate::task::load_dir(dir)?;
    let parsed = tasks.len() + problems.len();
    Ok((tasks, problems, parsed))
}

/// [`cached_queue`]'s own logic, taking its cache state as a plain argument
/// rather than reaching into the process-wide static itself.
///
/// Split out so a test can drive it against a [`QueueCache`] of its own: the
/// static in `cached_queue` is one slot shared by every caller in the
/// process, and `Board::frame`'s own tests call `build` — so `cached_queue`
/// — from several tests that can run in parallel. One landing between two
/// calls of another resets that shared slot out from under it, which was
/// read as a reparse the test did not expect (review finding 1, caught by 40
/// runs of `status::` at `--test-threads=16` failing once).
fn cached_queue_in(
    dir: &Path,
    state: &mut QueueCache,
) -> Result<(Vec<crate::task::Task>, Vec<crate::task::LoadProblem>, usize)> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        // An empty queue is a normal state, not an error — matching
        // `load_dir`'s own handling of the same case.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            state.files.clear();
            return Ok((Vec::new(), Vec::new(), 0));
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };

    let mut seen = HashSet::new();
    let mut tasks = Vec::new();
    let mut problems = Vec::new();
    let mut parsed = 0usize;

    for entry in entries {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        seen.insert(path.clone());

        // Read in full every call, same as `load_dir` — only the parse below
        // is conditional. A read error is wrapped and reported the same way
        // `Task::load` reports one, so `LoadProblem.error` reads identically
        // whichever of the two loaded the file. Counted here rather than
        // after the cache check below, since this is the one line that
        // actually touches the disk — see [`QUEUE_READS`].
        #[cfg(test)]
        if let Ok(mut reads) = QUEUE_READS.lock() {
            reads.push((path.clone(), std::thread::current().id()));
        }
        let bytes = match std::fs::read_to_string(&path)
            .with_context(|| format!("reading task file {}", path.display()))
        {
            Ok(bytes) => bytes,
            Err(e) => {
                problems.push(crate::task::LoadProblem {
                    path,
                    error: format!("{e:#}"),
                    duplicate: false,
                });
                continue;
            }
        };

        if let Some(cached) = state.files.get(&path)
            && cached.bytes == bytes
        {
            match &cached.outcome {
                Ok(task) => tasks.push(task.clone()),
                Err(error) => problems.push(crate::task::LoadProblem {
                    path: path.clone(),
                    error: error.clone(),
                    duplicate: false,
                }),
            }
            continue;
        }

        parsed += 1;
        let outcome = crate::task::Task::parse(path.clone(), &bytes)
            .with_context(|| format!("parsing task file {}", path.display()))
            .map_err(|e| format!("{e:#}"));
        match &outcome {
            Ok(task) => tasks.push(task.clone()),
            Err(error) => problems.push(crate::task::LoadProblem {
                path: path.clone(),
                error: error.clone(),
                duplicate: false,
            }),
        }
        state.files.insert(path, CachedQueueFile { bytes, outcome });
    }

    // Files no longer on disk are dropped here rather than left to grow the
    // cache forever — the same pruning `forget_dead_live_sessions` does for
    // the session cache beside this one.
    state.files.retain(|path, _| seen.contains(path));

    // The same pass `load_dir` ends with, so the board never draws a second
    // row for an id the dispatcher is skipping.
    let tasks = crate::task::skip_duplicate_ids(tasks, &mut problems);
    problems.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((tasks, problems, parsed))
}

/// The row for a task the running dispatcher's copy of the pipelines cannot
/// route, with `refusal` in NEXT.
///
/// Drawn from the task alone: its pipeline is the one thing nothing can read
/// a step, a state or a destination from. It reads `unknown` and offers no
/// resume unless the caller sets another state, and `spoolway resume` refuses
/// the task with whatever `refusal` says.
fn unroutable_row(
    repo: &Repo,
    tasks: &[crate::task::Task],
    graph: &Graph,
    task: &crate::task::Task,
    refusal: &str,
) -> Row {
    Row {
        id: task.id().to_string(),
        routine: task.routine().map(str::to_string),
        group: task.front.group.clone(),
        issue_url: issue_url_of(task),
        after: stacked_after(repo, tasks, task),
        stage: task.stage().to_string(),
        arrivals: task.rounds_at(task.stage()),
        pipeline: task.front.pipeline.clone().unwrap_or_default(),
        state: State::Unknown,
        depth: graph.depth(task.id()),
        steps_left: 0,
        dependents: graph.dependents(task.id()),
        ctx: None,
        out: None,
        cost: None,
        lane_time: None,
        next: refusal.to_string(),
        resumable: false,
    }
}

/// The other group `task`'s own group stacks on, if any — the bare group its
/// `depends_on` crosses into, only ever set when `task` is its own group's
/// first task (no dependency inside its own group). `None` for a task with
/// no group, one with an in-group dependency (not first), or one whose
/// `depends_on` never leaves its own group — read by the board's group band
/// to draw `after <group>`, mirroring the shape `commands::queue::
/// check_dependencies_set` already refuses anything else than.
fn stacked_after(
    repo: &Repo,
    tasks: &[crate::task::Task],
    task: &crate::task::Task,
) -> Option<String> {
    let mine = crate::commands::bare_group(repo, task)?;
    let group_of = |id: &str| -> Option<String> {
        tasks
            .iter()
            .find(|t| t.id() == id)
            .and_then(|t| crate::commands::bare_group(repo, t))
    };
    let has_in_group_dep = task
        .front
        .depends_on
        .iter()
        .any(|dep| group_of(dep).is_some_and(|g| g == mine));
    if has_in_group_dep {
        return None;
    }
    task.front
        .depends_on
        .iter()
        .find_map(|dep| group_of(dep).filter(|g| g != &mine))
}

/// The issue URL a task carries as `url:`, or `None` when it carries none —
/// `key-in-names` owns storing it, off the tracker hook's `open` answer. The
/// board reads it only to point the group band's hyperlink somewhere.
fn issue_url_of(task: &crate::task::Task) -> Option<String> {
    let url = task.extra_str("url");
    (!url.is_empty()).then(|| url.to_string())
}

/// Every task whose file has moved to the project's own `archive/`, as
/// dimmed `● done` rows — but only for a group one of the `live` rows
/// belongs to. A group with nothing left in the queue is not on the board at
/// all, so its archived tasks are not either: this is what keeps a finished
/// group from lingering on the board forever.
///
/// A group with a live row carrying [`Row::routine`] gets no archived rows
/// either. Its archive holds every earlier run of the routine, and drawing
/// them would add every run's spend to the group's total line, which
/// [`view::group_totals`] sums over the rows drawn. That covers copies
/// archived before `routine:` existed too, since the rule reads the live
/// copy, never the archived ones.
fn done_rows(repo: &Repo, pipelines: &Pipelines, live: &[Row]) -> Result<Vec<Row>> {
    let mut active_groups: BTreeSet<&str> = BTreeSet::new();
    let mut routine_groups: BTreeSet<&str> = BTreeSet::new();
    for row in live {
        let Some(group) = row.group.as_deref() else {
            continue;
        };
        active_groups.insert(group);
        if row.routine.is_some() {
            routine_groups.insert(group);
        }
    }
    let archived = cached_archive(&repo.archive_dir())?;
    Ok(archived
        .iter()
        .filter_map(|entry| {
            let group = Some(entry.group.clone()).filter(|group| !group.is_empty())?;
            if !active_groups.contains(group.as_str()) || routine_groups.contains(group.as_str()) {
                return None;
            }
            Some(Row {
                id: entry.id.clone(),
                // The archive index keeps no `routine:`. A group with a live
                // routine copy draws no archived row at all, so a done row
                // only ever shows its id.
                routine: None,
                group: Some(group),
                issue_url: entry.url.clone(),
                // An archived task's own group has already landed, so the
                // board has nothing left to say about what it stacked onto —
                // `stacked_after` is not even asked, since `done_rows` never
                // holds the live queue this would need to look a dependency
                // up in.
                after: None,
                stage: crate::pipeline::DONE.to_string(),
                // A task is archived at `done`, which is not a step, so no
                // launch is ever banked there and a done row draws no count.
                arrivals: 0,
                pipeline: archived_pipeline_name(
                    pipelines,
                    Some(entry.pipeline.as_str()).filter(|name| !name.is_empty()),
                ),
                state: State::Done,
                // An archived row's `Done` tier already puts it last within
                // its group — see `Row::key` — so none of the run-order tiers
                // beneath it are ever compared.
                depth: 0,
                steps_left: 0,
                dependents: 0,
                ctx: None,
                out: None,
                cost: None,
                lane_time: None,
                next: String::new(),
                resumable: false,
            })
        })
        .collect())
}

/// The name [`done_rows`] prints in its PIPELINE column: the pipeline an
/// archived task named, resolved the same way [`Pipelines::for_task`] would
/// — but never an error, and never a project default, since there is none
/// any more.
///
/// A live task's pipeline is read through `for_task`, which fails the whole
/// row-building pass if the name it carries is not one this project defines
/// any more — right for a task still running, since a pipeline it cannot be
/// read against is a project misconfigured, not a row that can be drawn
/// wrong. An archived task already finished under whatever pipeline it named,
/// possibly a run or two ago, so the same name going missing since is not a
/// misconfiguration to fail on — it is only a name nothing here can resolve,
/// and the row still has to print *something*, so it prints that name
/// verbatim instead. One predating `pipeline:` altogether named none at all,
/// and prints as much rather than a name it never carried.
fn archived_pipeline_name(pipelines: &Pipelines, declared: Option<&str>) -> String {
    match declared {
        Some(name) => pipelines
            .get(name)
            .map(|p| p.name.clone())
            .unwrap_or_else(|_| name.to_string()),
        None => "(none)".to_string(),
    }
}

/// A done row's half of [`view::TaskDetails`]: what only its archived file
/// says. Kept in [`Memory`] because an archived file is finished with, so a
/// board opens each one once rather than once a reading.
#[derive(Clone, Copy)]
struct ArchivedDetails {
    stops: view::Stops,
    complexity: Option<u32>,
    planned: bool,
}

/// What the task panel says about each of `rows`, by task id.
///
/// The pipeline and the running step come from `routed`, the pipelines the
/// rows route on: while a dispatcher runs, its own copy with private
/// overrides merged, so the panel names the model a lane really runs rather
/// than the one a tracked file says. A name that copy does not hold is
/// looked up in the board's own `pipelines` instead: one only a done row
/// names, which the copy never decoded, or one added since the dispatcher
/// started, which it refuses. Either way no lane runs on it, so only the
/// version is read from there — off files the dispatcher may never have
/// loaded.
///
/// A live row's counts come off the task already parsed. A done row's come
/// off its archived file, which the index does not copy: read once per
/// archiving and kept in `archived`, which drops every entry no row shows any
/// more. A done row whose file cannot be read keeps its pipeline line and
/// reads a dash for stops and complexity; the failure is kept too, so a
/// broken file is not parsed again every reading. Any other row the queue
/// does not hold — an open hook's row for a task not queued yet — has
/// nothing to read and gets no entry, so its panel reads a dash on every
/// line.
fn task_details(
    repo: &Repo,
    pipelines: &Pipelines,
    routed: &Pipelines,
    tasks: &[crate::task::Task],
    rows: &[Row],
    archived: &mut BTreeMap<(String, i64), Option<ArchivedDetails>>,
) -> BTreeMap<String, view::TaskDetails> {
    let live: BTreeMap<&str, &crate::task::Task> =
        tasks.iter().map(|task| (task.id(), task)).collect();
    let index = cached_archive(&repo.archive_dir()).unwrap_or_default();
    let archived_at: BTreeMap<&str, i64> = index
        .iter()
        .map(|entry| (entry.id.as_str(), entry.archived_at))
        .collect();
    let mut kept = BTreeMap::new();
    let mut details = BTreeMap::new();
    for row in rows {
        let pipeline = routed
            .get(&row.pipeline)
            .or_else(|_| pipelines.get(&row.pipeline))
            .ok();
        let (stops, complexity, step, planned) = match live.get(row.id.as_str()) {
            Some(task) => (
                Some(stops(task)),
                task.complexity(),
                running_step(row, pipeline),
                plan_page(task).is_some(),
            ),
            None if matches!(row.state, State::Done) => {
                let key = (
                    row.id.clone(),
                    archived_at
                        .get(row.id.as_str())
                        .copied()
                        .unwrap_or_default(),
                );
                let read = archived
                    .remove(&key)
                    .unwrap_or_else(|| read_archived(repo, &row.id));
                kept.insert(key, read);
                (
                    read.map(|read| read.stops),
                    read.and_then(|read| read.complexity),
                    None,
                    read.is_some_and(|read| read.planned),
                )
            }
            None => continue,
        };
        details.insert(
            row.id.clone(),
            view::TaskDetails {
                pipeline: row.pipeline.clone(),
                version: pipeline.map(|pipeline| pipeline.version.clone()),
                step,
                stops,
                complexity,
                planned,
            },
        );
    }
    *archived = kept;
    details
}

/// The counts and complexity of archived task `id`, off its own file, or
/// `None` when that file cannot be read.
fn read_archived(repo: &Repo, id: &str) -> Option<ArchivedDetails> {
    let task = crate::task::Task::load(&repo.archive_dir().join(format!("{id}.md"))).ok()?;
    Some(ArchivedDetails {
        stops: stops(&task),
        complexity: task.complexity(),
        planned: plan_page(&task).is_some(),
    })
}

/// The step a lane is running for `row`, off its `pipeline`, or `None` when
/// nothing runs the task.
///
/// Running covers every state with a lane up or coming up for the step the
/// row names: working, silent, holding a prompt, or starting. A queued,
/// paused, waiting, finished or parked row runs nothing, so it has no step
/// to describe; a staffed block is `Running` at the `blocked` step, and
/// names the unblocker's model.
fn running_step(
    row: &Row,
    pipeline: Option<&crate::pipeline::Pipeline>,
) -> Option<view::RunningStep> {
    if !matches!(
        row.state,
        State::Running | State::Silent | State::Prompt | State::Starting
    ) {
        return None;
    }
    let step = pipeline?.step(&row.stage)?;
    // Blank is how a step writes "none" for either key — see
    // `crate::pipeline::Step::effort` — so it reads as absent here.
    let set = |value: &Option<String>| value.clone().filter(|value| !value.trim().is_empty());
    let runs = match &step.run {
        Some(command) => view::Runs::Command(command.clone()),
        None => view::Runs::Agent {
            model: set(&step.model),
            effort: set(&step.effort),
        },
    };
    Some(view::RunningStep {
        runs,
        skills: step.skills.clone(),
    })
}

/// How many times `task`'s own `## Status Log` moved it to `blocked`, and
/// to `paused`. Every block and every pause writes such a line, whatever
/// caused it, so the log counts them with no key of its own on the task.
fn stops(task: &crate::task::Task) -> view::Stops {
    let mut stops = view::Stops::default();
    let Some(log) = task.section("## Status Log") else {
        return stops;
    };
    for stage in log.lines().filter_map(|line| moved_to(line, task.id())) {
        match stage {
            crate::pipeline::BLOCKED => stops.blocked += 1,
            crate::pipeline::PAUSED => stops.paused += 1,
            _ => {}
        }
    }
    stops
}

/// The stage a `## Status Log` line moved task `id` to, or `None` for a line
/// that moved it nowhere.
///
/// Read by shape, never by a word anywhere in the line: a reason that says
/// "blocked" is not a block. The stamp — a date and a time, see
/// [`crate::task::Task::log_status`] — comes first, then one of the two
/// lines a move writes. [`crate::task::Task::set_stage`] writes an arrow and
/// the stage in backticks, alone or before `: <reason>`. Teardown's park
/// writes the task's id, `: parked at `, the stage in backticks, then ` — `
/// and its reason. A note, a lane's own line opening on its step, and the
/// advice indented under a park match neither.
fn moved_to<'l>(line: &'l str, id: &str) -> Option<&'l str> {
    let mut parts = line.strip_prefix("- ")?.splitn(3, ' ');
    let (_date, _time, text) = (parts.next()?, parts.next()?, parts.next()?);
    if let Some(rest) = text.strip_prefix("→ `") {
        let (stage, after) = rest.split_once('`')?;
        return (after.is_empty() || after.starts_with(':')).then_some(stage);
    }
    let (stage, after) = text
        .strip_prefix(id)?
        .strip_prefix(": parked at `")?
        .split_once('`')?;
    after.starts_with(" —").then_some(stage)
}

/// `wall_s` banked for `task` at `stage`, every round of it summed — the same
/// shape as [`spent_at`] and [`cost_at`], for the same reason: a task that
/// came back round to a step has spent both rounds' time getting through it.
fn lane_time_at(ledger: &crate::usage::LedgerTotals, task: &str, stage: &str) -> Option<i64> {
    // A command step's run is timed on its own wall clock, not by a lane's
    // busy time, and the board's TIME has never held it: the totals leave it
    // out.
    ledger.lane_time_at(task, stage)
}

/// How full the conversation `session` holds has got, against the window of the
/// model `step` names.
///
/// The same arithmetic `dispatch::carried_session` decides on — a last turn
/// over the model's `context_window` — which is the whole point of the column:
/// the number on the board is the number the dispatcher will act on, so a row
/// nearing an enabled `session_reuse_ctx` is a row about to be given a fresh
/// session.
///
/// `None` where the model resolves to no window at all, which is a `[models]`
/// row missing rather than a session measured and found small.
fn percent_of(repo: &Repo, session: &Reading, step: Option<&crate::pipeline::Step>) -> Option<u64> {
    let window = crate::models::resolve(&repo.config.models, step?.model.as_deref()?)
        .price
        .map(|price| price.context_window)
        .filter(|window| *window > 0)?;
    Some(session.context * 100 / window as u64)
}

/// Output tokens banked for `task` at `stage`, every round of it summed, or
/// `None` where the step has never been paid for at all.
///
/// Not bounded to this run, unlike the footer: a task's spend at the step it
/// is sitting on is a fact about the task, and a run that picked the task up
/// again inherits what the last one already spent getting it there.
///
/// A command step's run is not counted. It spent no tokens, and counting it
/// would turn a step that was never paid for into `Some(0)`, so the board
/// would show `0` where it shows `—`.
fn spent_at(ledger: &crate::usage::LedgerTotals, task: &str, stage: &str) -> Option<u64> {
    ledger.spent_at(task, stage)
}

/// What `task` has cost at `stage`, every round of it summed, or `None` where
/// nothing banked there carried a price at all.
///
/// Bounded to the step and not to the run, exactly as [`spent_at`] is: a task
/// that came back round to a step has spent both rounds getting through it, and
/// a run that picked the task up again inherits what the last one spent there.
/// An entry with no `cost_usd` is a lane nothing could price — a local worker —
/// and adds nothing rather than adding zero. A command step's run is such an
/// entry: it carries no `cost_usd`, so it adds nothing here without a guard.
fn cost_at(ledger: &crate::usage::LedgerTotals, task: &str, stage: &str) -> Option<f64> {
    ledger.cost_at(task, stage)
}

/// What the conversation `harvest` reads has spent that nothing has banked yet
/// — the step in flight's own output and its own bill, read before it settles.
///
/// The arithmetic is `dispatch::record_usage`'s, deliberately: what the board
/// shows while a step runs and what the ledger records when it ends are then
/// the same numbers, arrived at the same way, rather than figures that happen
/// to be close. Both rest on the ledger being the record of what was banked, so
/// it is also the check.
///
/// Subtracting is what makes a *reused* session honest here. A lane resumed on
/// the session its previous step ran under is reading a transcript that already
/// holds that step's turns, and reading the whole of it would put the earlier
/// step's output and bill on the running step's row — the same misreading at a
/// smaller scale as summing the task. A freshly minted session appears nowhere
/// in the ledger, so its delta is its total and this costs it nothing.
///
/// Both figures subtract the same banked total, so OUT and COST on a row are
/// one reading of one step rather than two windows onto it.
fn live_spend(
    ledger: &crate::usage::LedgerTotals,
    session: &str,
    harvest: &crate::usage::Harvest,
) -> (u64, Option<f64>) {
    let banked = ledger.session(session);
    let (banked, banked_cost) = (banked.tokens, banked.cost_usd);
    let unbanked = harvest.tokens.since(&banked);
    // The harvest priced each turn at its own tier, so what is left is the
    // part not banked before. Absent when some turn had no price, as the
    // ledger line banked for it will be.
    let cost = harvest.cost_usd.map(|total| (total - banked_cost).max(0.0));
    (unbanked.output, cost)
}

/// What one live lane's transcript says: how big its conversation has got, what
/// it has produced so far, and what that has cost.
#[derive(Clone, Copy)]
struct Reading {
    context: u64,
    /// Output tokens the step in flight has produced — what the transcript
    /// holds beyond what the ledger has already banked under this session, not
    /// the whole conversation's. See [`live_spend`].
    output: u64,
    /// `None` where the model that answered carries no price — a local worker,
    /// or a `[models]` row nobody has written.
    cost: Option<f64>,
}

/// What the board last read out of one session's transcript, and when.
struct Cached {
    /// Resolved once and kept: the lookup is a walk over every session the
    /// agent has ever written, which is far too much to pay per frame.
    path: Option<PathBuf>,
    mtime: Option<SystemTime>,
    reading: Option<Reading>,
    read_at: Instant,
}

/// What `lane`'s live conversation has come to, re-read at most every
/// [`CTX_REFRESH`] and only when the transcript has actually moved.
///
/// Both figures on one row come from this one read. Process-wide rather than
/// held by the [`Board`], because `queue list` asks the same question from the
/// same code and should not have to carry a cache to do it — a one-shot
/// command reads once and drops it with the process. A frame is drawn every
/// second and a transcript runs to megabytes; without this the board
/// would be the most expensive thing in a run that decides nothing.
///
/// `touched` collects every session id this frame still has a live lane for,
/// so [`forget_dead_live_sessions`] can drop the rest — a long-lived
/// dispatcher used to keep an entry for every lane it had ever seen (review
/// finding 54).
static LIVE_SESSION_CACHE: OnceLock<Mutex<HashMap<String, Cached>>> = OnceLock::new();

fn live_session(
    repo: &Repo,
    ledger: &crate::usage::LedgerTotals,
    lane: &str,
    key: &str,
    touched: &mut HashSet<String>,
) -> Option<Reading> {
    // `lane_session_in`, not `lane_session`: the latter reads the whole
    // ledger fresh with no cache, which this call already holds as `ledger`
    // — see `build`'s own comment on why it is read once and shared.
    let (kind, session) = crate::dispatch::lane_session_in(repo, ledger, lane, key)?;
    touched.insert(session.clone());
    let cache = LIVE_SESSION_CACHE.get_or_init(Mutex::default);
    let mut cache = cache.lock().ok()?;

    let cached = cache.entry(session.clone()).or_insert_with(|| Cached {
        path: crate::usage::session_path(&kind, &session),
        mtime: None,
        reading: None,
        // Far enough back that the first ask is always a read.
        read_at: Instant::now() - CTX_REFRESH,
    });
    if cached.read_at.elapsed() < CTX_REFRESH {
        return cached.reading;
    }
    cached.read_at = Instant::now();

    // A path that did not resolve is looked for again, once per refresh: a
    // lane launched a moment ago has a session id before it has a transcript.
    if cached.path.is_none() {
        cached.path = crate::usage::session_path(&kind, &session);
    }
    let path = cached.path.clone()?;

    let own_subagents = ledger.lane_owns_subagents(&session);
    let mtime = if own_subagents {
        crate::usage::lane_touched_at(&path, &session)
    } else {
        crate::usage::touched_at(&path)
    };
    if mtime.is_some() && mtime == cached.mtime {
        return cached.reading;
    }
    cached.mtime = mtime;
    cached.reading =
        crate::usage::live_of(&kind, &session, own_subagents, &path, &repo.config.models).map(
            |live| {
                let (output, cost) = live_spend(ledger, &session, &live.harvest);
                Reading {
                    context: live.context,
                    output,
                    cost,
                }
            },
        );
    cached.reading
}

/// Drop every [`live_session`] cache entry whose session no longer backs a
/// live lane, called once at the end of each reading. Entries are small, but
/// nothing else ever removed one, so a dispatcher left up for weeks
/// accumulated one per lane it had ever drawn (review finding 54).
fn forget_dead_live_sessions(live: &HashSet<String>) {
    if let Some(cache) = LIVE_SESSION_CACHE.get()
        && let Ok(mut cache) = cache.lock()
    {
        cache.retain(|session, _| live.contains(session));
    }
}

/// The header's version cell: what this dispatcher is running, and a nudge to
/// restart it when a newer `spoolway` has been installed underneath it, or
/// else word that a newer one has been published.
///
/// The version is the running process's own, compiled in — not the
/// executable's on disk. An install swaps that file while a dispatcher goes on
/// running the code it started with, and naming that gap is the whole point of
/// the restart label; reading the version off disk would hide it.
///
/// `installed` is what the `spoolway` on `PATH` reports, already filtered to a
/// genuinely newer version by [`crate::release::installed_newer`] — so an
/// equal, older, unparseable or missing executable arrives here as `None` and
/// leaves the label off. `published` is [`published_newer`]'s answer, already
/// filtered the same way and already gated on the check being wanted. Both are
/// taken as arguments rather than read here so the wording is checked without
/// a test standing up an executable on `PATH` or a version cache.
///
/// The restart nudge wins over the published version whatever npm or brew
/// says: a newer binary on `PATH` is one restart from running, and naming a
/// release beside it would read as a second thing to do. The published version
/// is named with no command beside it. Only an npm or Homebrew install ever
/// sees one, since any other binary never looks for a release.
fn version_label(installed: Option<&str>, published: Option<&str>) -> String {
    let running = format!("v{}", crate::release::current());
    if installed.is_some() {
        return format!("{running} (restart to use latest installed version)");
    }
    match available_label(installed, published) {
        Some(available) => format!("{running} {available}"),
        None => running,
    }
}

/// The part of [`version_label`]'s cell the header paints yellow: the
/// bracketed published version, under the same rule that decides whether
/// the cell carries it — so the two can never disagree about it. `None`
/// whenever the cell has nothing to paint.
fn available_label(installed: Option<&str>, published: Option<&str>) -> Option<String> {
    match installed {
        Some(_) => None,
        None => published.map(|version| format!("({version} available)")),
    }
}

/// A published version newer than this build, when this project and this
/// machine want to hear about one.
///
/// `update_check` is `housekeeping.update_check` and `skipped` is whether
/// [`crate::release::ENV_SKIP`] is set — the two switches that silence the
/// header's version. Either one turned off means `read` is never called,
/// so a board told to keep quiet does not start a cache reading, or the
/// refresh child behind it, either. `read` is
/// [`crate::release::published_newer`] on the board, and a stub in tests.
fn published_newer(
    update_check: bool,
    skipped: bool,
    read: impl FnOnce() -> Option<String>,
) -> Option<String> {
    match update_check && !skipped {
        true => read(),
        false => None,
    }
}

/// When this run began: the moment the dispatcher wrote its lock, as an
/// RFC 3339 timestamp comparable with the ledger's own. A reload that switches
/// the run's mode rewrites the lock, and so begins the window again.
///
/// Shared with the dispatcher's own `max_output_tokens` and `max_cost_usd`
/// checks, so that what the footer reports the run has spent and what either
/// ceiling measures are the same figure over the same window — two readings
/// of "this run" that disagreed would be a board saying one thing while the
/// dispatcher acted on another.
pub fn run_start(repo: &Repo) -> Option<String> {
    let modified = std::fs::metadata(repo.lock_file())
        .and_then(|meta| meta.modified())
        .ok()?;
    Some(crate::clock::rfc3339(
        jiff::Timestamp::try_from(modified).ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::corner::{BOTTOM_LEFT, BOTTOM_RIGHT, TOP_LEFT, TOP_RIGHT};
    use crate::status::testutil::*;

    /// The totals the board reads, of exactly these ledger lines.
    fn totals_of(entries: &[crate::usage::Entry]) -> crate::usage::LedgerTotals {
        crate::usage::LedgerTotals::from_entries(entries)
    }
    use crate::status::view::{GUTTER, OSC8, ST};

    /// The shipped pipelines minus their `blocked` step. Every run is
    /// unattended, so a block is parked for a person only where no `blocked`
    /// step stages a lane for it, which a pipeline built by hand can lack.
    fn unstaffed_builtin() -> Pipelines {
        let mut pipelines = Pipelines::builtin();
        for pipeline in pipelines.pipelines.values_mut() {
            pipeline.steps.retain(|s| s.id != crate::pipeline::BLOCKED);
        }
        pipelines
    }

    // ---- Unqueuing a started task ----

    /// Only a task parked on `paused`, `blocked` or `hook_failed` counts as
    /// stopped. One on a step does not, nor does one that is not there.
    #[test]
    fn only_a_parked_task_is_stopped_for_unqueue() {
        let (repo, _root_guard) = fixture("stopped-for-unqueue");
        let pipelines = Pipelines::builtin();
        for (id, stage, stopped) in [
            ("p", "paused", true),
            ("b", "blocked", true),
            ("h", "hook_failed", true),
            ("i", "implement", false),
        ] {
            add_to(&repo, id, &[], Some(stage), Some(id));
            let tasks = repo.tasks().unwrap();
            assert_eq!(
                stopped_for_unqueue(&repo, &tasks, &pipelines, &[], id),
                stopped,
                "{stage}"
            );
        }
        let tasks = repo.tasks().unwrap();
        assert!(!stopped_for_unqueue(
            &repo,
            &tasks,
            &pipelines,
            &[],
            "ghost"
        ));
    }

    /// An unblocker's lane working on a `blocked` task keeps it from being
    /// stopped, so a teardown under a running dispatcher refuses it. The same
    /// lane in a directory that is not one of ours, such as another project's
    /// session of the same name, does not.
    #[test]
    fn a_blocked_task_with_a_live_unblocker_lane_is_not_stopped_for_unqueue() {
        let (repo, _root_guard) = fixture("stopped-for-unqueue-lane");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "b", &[], Some("blocked"), Some("b"));
        let tasks = repo.tasks().unwrap();
        let ours = lane("b · blocked", &repo.root);
        let theirs = lane("b · blocked", Path::new("/somewhere/else"));

        assert!(!stopped_for_unqueue(
            &repo,
            &tasks,
            &pipelines,
            &[ours],
            "b"
        ));
        assert!(stopped_for_unqueue(
            &repo,
            &tasks,
            &pipelines,
            &[theirs],
            "b"
        ));
        assert!(stopped_for_unqueue(&repo, &tasks, &pipelines, &[], "b"));
    }

    /// A worktree cut still going keeps a parked task from being stopped: the
    /// teardown would remove the checkout the cut is writing.
    #[test]
    fn a_paused_task_whose_cut_is_going_is_not_stopped_for_unqueue() {
        use std::os::unix::fs::PermissionsExt;
        let (repo, _root_guard) = fixture("stopped-for-unqueue-cut");
        let pipelines = Pipelines::builtin();
        add(&repo, "solo", &[], Some("paused"));
        let hook = repo.root.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nsleep 300\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = repo.worktree_root().join("task-solo");
        let began = crate::cut::begin(&repo, "solo", &path, "task/solo", "group/demo");
        assert!(
            began
                .unwrap_err()
                .downcast_ref::<crate::cut::CutPending>()
                .is_some()
        );
        let tasks = repo.tasks().unwrap();

        assert!(!stopped_for_unqueue(&repo, &tasks, &pipelines, &[], "solo"));

        crate::cut::stop_and_reclaim(&repo, "solo", "run it again").unwrap();
        assert!(stopped_for_unqueue(&repo, &tasks, &pipelines, &[], "solo"));
    }

    // ---- Reader: coalescing and shutdown ----

    /// A burst of wakes sent faster than any one reading could possibly
    /// finish must collapse into the one reading that follows, never one
    /// per wake — see [`Reader::wake`].
    #[test]
    fn a_burst_of_wakes_collapses_into_one_more_reading() {
        let (repo, _root_guard) = fixture("reader-coalesces-a-burst");
        let pipelines = Pipelines::builtin();
        let reader = Reader::for_board(repo.clone(), pipelines.clone());
        let before = crate::repo::runs_under(&repo.root);

        for _ in 0..50 {
            reader.wake();
        }
        // Waits for one more reading to land — whichever of the fifty wakes
        // above it answers, since every one of them that found a reading
        // already under way asked only to be covered by whatever follows
        // it, not to start a reading of its own.
        reader.wake_and_wait().unwrap();

        let after = crate::repo::runs_under(&repo.root);
        assert!(
            after > before,
            "the burst should have landed at least one more reading: \
             {before} -> {after}"
        );
        assert!(
            after - before < 50,
            "fifty wakes sent at once must not run fifty readings: \
             {before} -> {after}"
        );
    }

    /// A reading a key asked for is noticed once it lands and folded into
    /// the board by the next frame drawn from memory — and only once, so a
    /// second frame over the same reading has nothing new to draw. This is
    /// what lets the dispatch tab draw a reading when it lands.
    #[test]
    fn a_landed_reading_is_noticed_once_and_drawn_from_memory() {
        let (repo, _root_guard) = fixture("reader-landed-reading-is-noticed");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], None);

        let mut board = Board::for_test();
        board
            .hosted_frame(&repo, &pipelines, false, None, true)
            .unwrap();
        assert!(!board.reading_landed(), "nothing new before any wake");

        board.wake_reader();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !board.reading_landed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(board.reading_landed(), "the woken reading should land");

        board.hosted_frame_from_memory(&repo, &pipelines, false, None, true);
        assert!(
            !board.reading_landed(),
            "a frame drawn from memory takes the landed reading in"
        );
    }

    /// A reading that finds nothing changed keeps the standing snapshot and
    /// its generation and leaves the reader reporting success; one that
    /// fails reports it. Before [`Attempt`], an unchanged reading could only
    /// be a `None`, which reads as a failure.
    #[test]
    fn an_unchanged_reading_is_not_a_failed_one() {
        let mut calls = 0;
        let reader = Reader::<Vec<u8>>::start_watching(move || {
            calls += 1;
            match calls {
                1 => Attempt::Fresh(vec![1]),
                2 => Attempt::Unchanged,
                _ => Attempt::Failed,
            }
        });
        assert!(reader.wake_and_wait().is_ok(), "unchanged is not a failure");
        let (snapshot, generation) = reader.latest_with_generation();
        assert_eq!((*snapshot).clone(), vec![1]);
        assert_eq!(generation, 0);

        assert!(reader.wake_and_wait().is_err(), "a failed reading is");
        assert_eq!((*reader.latest()).clone(), vec![1]);
    }

    /// The reader signals the screen waiting on its input each time a
    /// reading lands, so the dispatch tab can sleep until it does.
    #[cfg(unix)]
    #[test]
    fn a_landed_reading_signals_the_waiting_screen() {
        let (repo, _root_guard) = fixture("reader-landed-reading-signals");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], None);

        let mut board = Board::for_test();
        assert!(board.landed_signal().is_none(), "no reader before a frame");
        board
            .hosted_frame(&repo, &pipelines, false, None, true)
            .unwrap();
        let signal = board.landed_signal().expect("a reader makes a signal");
        let ready = |wait| crate::screen::poll_ready(&[signal.read_fd()], wait)[0];
        assert!(!ready(Duration::ZERO), "the seed reading is not signalled");

        board.wake_reader();
        assert!(ready(Duration::from_secs(10)), "a landed reading signals");
        signal.drain();
        assert!(!ready(Duration::ZERO), "draining forgets the signal");
    }
    /// Entering the dispatch tab after the first time draws the reader's
    /// last reading at once, while a fresh reading is still running, and the
    /// fresh one replaces it when it lands — see [`Board::hosted_frame`].
    /// Every reading after the seed waits here for the test's word, so one
    /// is still in flight when the frame is asked for. A frame that waited
    /// for it would block until that wait timed out and the reading failed.
    #[test]
    fn hosted_frame_draws_the_last_reading_at_once_and_the_fresh_one_when_it_lands() {
        let (repo, _root_guard) = fixture("reader-hosted-frame-draws-last-reading");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], None);

        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (read_repo, read_pipelines) = (repo.clone(), pipelines.clone());
        let mut memory = Memory::new();
        let mut seed = true;
        let mut board = Board::for_test();
        // The seed reading stands for the tab's first entry, which reads
        // before it draws.
        board.reader = Some(Reader::start(move || {
            if !std::mem::take(&mut seed) && go_rx.recv_timeout(Duration::from_secs(10)).is_err() {
                return None;
            }
            build_now(&read_repo, &read_pipelines, &mut memory)
        }));
        add(&repo, "late-task", &["login"], None);

        let began = Instant::now();
        let frame = board
            .hosted_frame(&repo, &pipelines, false, None, true)
            .expect("the last reading should be drawn while a fresh one runs");
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "entering the tab waited {:?} for the fresh reading",
            began.elapsed()
        );
        assert!(frame.contains("login"), "last reading missing:\n{frame}");
        assert!(
            !frame.contains("late-task"),
            "the fresh reading cannot have landed yet:\n{frame}"
        );

        go_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !board.reading_landed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(board.reading_landed(), "the fresh reading should land");
        let frame = board.hosted_frame_from_memory(&repo, &pipelines, false, None, true);
        assert!(
            frame.contains("late-task"),
            "the fresh reading should replace the last one:\n{frame}"
        );
    }

    /// Re-entering the dispatch tab after a failed reading still draws at
    /// once, from the good reading the failure left standing — see
    /// [`Board::hosted_frame`]. A frame refused over that failure would
    /// leave the screen on the tab just left until a later reading landed.
    #[test]
    fn hosted_frame_after_a_failed_reading_draws_the_one_before_it() {
        let (repo, _root_guard) = fixture("reader-hosted-frame-after-a-failure");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], None);

        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (read_repo, read_pipelines) = (repo.clone(), pipelines.clone());
        let mut memory = Memory::new();
        let mut calls = 0;
        let mut board = Board::for_test();
        // The seed reads, the next reading fails, and every one after it
        // waits for the test's word, so the re-entry below finds the
        // failure still the last reading to finish.
        board.reader = Some(Reader::start(move || {
            calls += 1;
            match calls {
                1 => build_now(&read_repo, &read_pipelines, &mut memory),
                2 => None,
                _ => {
                    let _ = go_rx.recv_timeout(Duration::from_secs(10));
                    None
                }
            }
        }));
        let reader = board.reader.as_ref().unwrap();
        assert!(reader.wake_and_wait().is_err(), "the second reading fails");

        let frame = board
            .hosted_frame(&repo, &pipelines, false, None, true)
            .expect("re-entry should draw the reading the failure left");
        assert!(
            frame.contains("login"),
            "standing reading missing:\n{frame}"
        );
        let _ = go_tx.send(());
    }

    /// Leaving the queue or routines tab drops its reader while a reading
    /// may be running, and that drop returns at once rather than waiting
    /// for the reading — see [`Reader`]'s own `Drop`. The thread still ends
    /// the reading in flight, then exits without answering the wake that
    /// was waiting behind it. A `Drop` that joined the thread would wait
    /// here until the held reading timed out, ten seconds and more.
    #[test]
    fn leaving_a_tab_while_its_reader_reads_returns_at_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        // Owned by the build closure, so it disconnects once the thread has
        // exited and dropped it.
        let (gone_tx, gone_rx) = mpsc::channel::<()>();
        let readings = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&readings);
        let reader = Reader::<Vec<u8>>::start(move || {
            let _gone = &gone_tx;
            if counted.fetch_add(1, Ordering::SeqCst) > 0 {
                let _ = entered_tx.send(());
                let _ = go_rx.recv_timeout(Duration::from_secs(10));
            }
            Some(vec![1])
        });

        reader.wake();
        entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the woken reading should start");
        // Waits in the channel behind the reading in flight.
        reader.wake();
        let began = Instant::now();
        drop(reader);
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "dropping the reader waited {:?} for its reading",
            began.elapsed()
        );

        let _ = go_tx.send(());
        assert_eq!(
            gone_rx.recv_timeout(Duration::from_secs(10)),
            Err(mpsc::RecvTimeoutError::Disconnected),
            "the thread should exit after the reading in flight"
        );
        assert_eq!(
            readings.load(Ordering::SeqCst),
            2,
            "the seed and the reading in flight, and none after the drop"
        );
    }

    /// An archived task that named a pipeline no longer defined prints that
    /// name verbatim rather than failing the row, and one that predates
    /// `pipeline:` altogether — never having named one at all — prints
    /// `(none)` rather than a project default that no longer exists.
    #[test]
    fn archived_pipeline_name_covers_a_retired_name_and_a_task_predating_the_key() {
        let pipelines = Pipelines::builtin();
        assert_eq!(
            archived_pipeline_name(&pipelines, Some("default")),
            "default"
        );
        assert_eq!(
            archived_pipeline_name(&pipelines, Some("retired-pipeline")),
            "retired-pipeline"
        );
        assert_eq!(archived_pipeline_name(&pipelines, None), "(none)");
    }

    /// The footer's slot count is what says whether more work can start, so it
    /// has to count the lanes the dispatcher counts and nothing else. A
    /// multiplexer holds a person's own sessions too, and a lane name carries
    /// a `<task> · <step>` separator no task or step id can hold: a session
    /// in a worktree cut from `fix/herdr-layout` is named after the branch,
    /// and parses as no lane at all. Counting those had a run with one lane
    /// in flight reporting `cloud slots 3/5`.
    #[test]
    fn only_lanes_in_our_own_checkouts_take_a_slot() {
        let (repo, _root_guard) = fixture("slots-ownership");
        let pipelines = Pipelines::builtin();
        let worktree = repo.root.join("wt").join("page-and-skills");
        add(&repo, "page-and-skills", &[], Some("review"));
        let mut task = repo.task("page-and-skills").unwrap();
        task.front.worktree_path = Some(worktree.clone());
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let elsewhere = PathBuf::from("/home/someone/.herdr/worktrees/spoolway/fix-herdr-layout");
        let used = slots_used(
            &repo,
            &tasks,
            &pipelines,
            &[
                // Ours: the task's own worktree, at the step it is on.
                lane("page-and-skills · review", &worktree),
                // A person's own agent, in a checkout that is not ours. `fix`
                // is a step id and `herdr-layout` parses as a task, so the name
                // alone proves nothing.
                lane("herdr-layout · fix", &elsewhere),
                // A pane that outlived its task — archived, or never queued
                // here — even in a checkout of ours.
                lane("old-thing · review", &repo.root),
            ],
        );

        assert_eq!(used.agents.get("claude").copied(), Some(1), "{used:#?}");
        assert_eq!(used.agents.get("pi").copied(), None, "{used:#?}");
    }

    /// A profile whose model carries its own `slots` gets a footer entry
    /// straight off a queued task's own pipeline, with no live lane anywhere
    /// to have counted it instead — the walk this task widens `agent_model`
    /// with. The built-in `default` pipeline's `implement` step already names
    /// `pi` and the placeholder, so a sized placeholder and queuing a task
    /// onto it is the whole of the setup.
    #[test]
    fn agent_model_names_a_queued_pipelines_model_with_no_live_lane() {
        let (mut repo, _root_guard) = fixture("queued-agent-model");
        add(&repo, "login", &[], Some("implement"));
        let pipelines = Pipelines::builtin();
        let tasks = repo.tasks().unwrap();

        repo.config.models.insert(
            crate::models::PLACEHOLDER.to_string(),
            crate::usage::ModelPrice {
                slots: 3,
                ..Default::default()
            },
        );

        let used = slots_used(&repo, &tasks, &pipelines, &[]);

        assert_eq!(
            used.agent_model.get("pi").cloned(),
            Some(vec![crate::models::PLACEHOLDER]),
            "{:#?}",
            used.agent_model
        );
    }

    /// A profile whose steps name two different pooled models widens
    /// `agent_model` with both, in the order their steps are found, rather
    /// than keeping only the first — the fact `footer` draws its second pool
    /// line from.
    #[test]
    fn agent_model_widens_with_every_pooled_model_a_profiles_steps_name() {
        let (repo, _root_guard) = fixture("queued-agent-model-two-pools");
        let pipeline = crate::pipeline::Pipeline::parse(
            "impl_ui",
            "steps:\n\
             \x20 - id: implement\n\
             \x20   agent: pi\n\
             \x20   model: ornith/Ornith-1.5-35B-A3B\n\
             \x20   on_pass: review\n\
             \x20 - id: review\n\
             \x20   agent: pi\n\
             \x20   model: qwen/Qwen3.6-35B-A3B\n\
             \x20   on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines {
            pipelines: [("impl_ui".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };
        add(&repo, "login", &[], Some("implement"));
        let mut login = repo.task("login").unwrap();
        login.front.pipeline = Some("impl_ui".to_string());
        login.save().unwrap();
        let tasks = repo.tasks().unwrap();

        let used = slots_used(&repo, &tasks, &pipelines, &[]);

        assert_eq!(
            used.agent_model.get("pi").cloned(),
            Some(vec!["ornith/Ornith-1.5-35B-A3B", "qwen/Qwen3.6-35B-A3B"]),
            "{:#?}",
            used.agent_model
        );
    }

    /// A parked task's pane is kept open for a person to read, and the
    /// dispatcher hands the slot back the moment it does that. Counted here it
    /// would read as a profile with nothing running in it — the board saying no
    /// work can start while the dispatcher happily starts some.
    #[test]
    fn a_parked_lane_gives_its_slot_back() {
        let (repo, _root_guard) = fixture("slots-parked");
        let pipelines = Pipelines::builtin();
        for (id, stage) in [
            ("blocked-one", crate::pipeline::BLOCKED),
            ("paused-one", crate::pipeline::PAUSED),
        ] {
            // Each its own group: two tasks with no dependency between them
            // is now a two-root group, refused by `queue add` — these two
            // are independent tasks, not a chain.
            add_to(&repo, id, &[], Some(stage), Some(id));
        }

        let tasks = repo.tasks().unwrap();
        let used = slots_used(
            &repo,
            &tasks,
            &pipelines,
            &[
                lane("blocked-one · review", &repo.root),
                lane("paused-one · review", &repo.root),
            ],
        );

        assert!(used.agents.is_empty(), "{used:#?}");
    }

    /// A staffed `blocked` lane is not parked at all — it is a running lane
    /// like any other, and does count against its agent's cap. Only in an
    /// unattended run, on a pipeline that stages `blocked`, which the shipped
    /// pipelines now do.
    #[test]
    fn a_staffed_blocked_lane_keeps_its_slot() {
        let (repo, _root_guard) = fixture("slots-staffed-blocked");
        let pipelines = Pipelines::builtin();
        add(&repo, "blocked-one", &[], Some(crate::pipeline::BLOCKED));

        let tasks = repo.tasks().unwrap();
        let used = slots_used(
            &repo,
            &tasks,
            &pipelines,
            &[lane("blocked-one · blocked", &repo.root)],
        );

        assert_eq!(used.agents.get("claude").copied(), Some(1), "{used:#?}");
    }

    /// A settled lane whose task has moved off the step that lane belongs to
    /// stays open, idle, until the task is done. `start_lanes` does not count
    /// it, and counting it here would read as a full profile while the
    /// dispatcher has a slot free for the next lane.
    ///
    /// A `Working` lane off its step counts for nothing either.
    /// `only_the_lane_on_the_tasks_current_step_counts` covers that one.
    #[test]
    fn a_finished_lane_still_open_gives_its_slot_back() {
        let (repo, _root_guard) = fixture("slots-finished-still-open");
        let pipelines = Pipelines::builtin();
        add(&repo, "moved-on", &[], Some("review"));

        let tasks = repo.tasks().unwrap();
        let mut stale = lane("moved-on · implement", &repo.root);
        stale.status = crate::mux::LaneStatus::Idle;
        let used = slots_used(&repo, &tasks, &pipelines, &[stale]);

        assert!(used.agents.is_empty(), "{used:#?}");
    }

    /// One lane on the task's current step and three on steps it has left, one
    /// of them `Working` because a person typed into it. The task sits on
    /// `document` of `bugfix`, with `reproduce`, `fix` and `review` behind it.
    /// The footer counts one. The dispatcher's start check is held to the same
    /// task by `only_the_lane_on_the_current_step_takes_a_slot`, and both go
    /// through `lane_counts`.
    #[test]
    fn only_the_lane_on_the_tasks_current_step_counts() {
        let (repo, _root_guard) = fixture("slots-current-step-only");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("document"));
        let mut login = repo.task("login").unwrap();
        login.front.pipeline = Some("bugfix".to_string());
        login.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let named = |name: &str, status| {
            let mut l = lane(name, &repo.root);
            l.status = status;
            l
        };
        use crate::mux::LaneStatus::{Idle, Working};
        let used = slots_used(
            &repo,
            &tasks,
            &pipelines,
            &[
                named("login · document", Idle),
                named("login · reproduce", Idle),
                named("login · fix", Working),
                named("login · review", Idle),
            ],
        );

        assert_eq!(used.agents.get("pi").copied(), Some(1), "{used:#?}");
        assert_eq!(used.agents.get("claude").copied(), None, "{used:#?}");
    }

    /// The whole point of the column: a task that is moving is described by
    /// where it goes, and a task that is stuck by what is holding it. Also
    /// where a blocked row, a paused row and a row with arrivals on file are
    /// checked, alongside the plain moving and stuck cases, since all of
    /// them share this one column — the arrival count itself belongs to the
    /// STEP column now, so it is read off `Row::arrivals`, not off `next`.
    #[test]
    fn the_next_column_names_a_step_for_a_moving_task_and_a_reason_for_a_stuck_one() {
        let (repo, _root_guard) = fixture("next-column");
        let pipelines = unstaffed_builtin();
        add(&repo, "login", &[], Some("implement"));
        add(&repo, "sessions", &["login"], None);

        // Blocked, parked for a person: the step `spoolway resume` sends it
        // back to — `resume_target`'s own answer, the step it stopped on —
        // the key is offered, since every dependency is met and no lane of
        // its own is busy. Its own group: unrelated to `login`'s chain, and
        // a group is one chain now.
        add_to(&repo, "wall", &[], None, Some("wall"));
        let mut wall = repo.task("wall").unwrap();
        wall.front.blocked_from = Some("implement".into());
        wall.append_to_section("## Blocker", "waiting on a person\n");
        wall.set_stage(crate::pipeline::BLOCKED, None);
        wall.save().unwrap();

        // Paused at a gate: the step passing it would carry the task to,
        // with the resume hint after it.
        add_to(&repo, "ship", &[], None, Some("ship"));
        let mut ship = repo.task("ship").unwrap();
        ship.front.paused_at = Some("implement".into());
        ship.set_stage(crate::pipeline::PAUSED, None);
        ship.save().unwrap();

        // A second arrival at `review`. `add`'s own `set_stage` already
        // banked one; this stands in for a hand-edited second visit.
        add_to(&repo, "spinner", &[], Some("review"), Some("spinner"));
        let mut spinner = repo.task("spinner").unwrap();
        spinner.front.arrivals.insert("review".into(), 2);
        spinner.save().unwrap();

        let rows = rows(&repo, &pipelines).unwrap();
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();

        // No lane is live in a fixture, so `login` reads as queued at its step —
        // what matters here is the column, which names the step it goes to and
        // not the whole chain behind it.
        assert_eq!(row("login").stage, "implement");
        assert_eq!(row("login").next, "→ review");
        assert!(
            row("sessions").next.contains("login"),
            "{}",
            row("sessions").next
        );

        assert_eq!(row("wall").next, "[r] → implement");
        assert_eq!(row("ship").next, "[r] → review");
        // No counter text on NEXT at all — it moved to the STEP column, read
        // off `Row::arrivals` instead.
        assert_eq!(row("spinner").next, "→ document");
        assert_eq!(row("spinner").arrivals, 2);
    }

    /// A paused row that caught something other than a plain pass carries the
    /// caught outcome ahead of the arrow — `review failed → implement` and
    /// `review blocked → blocked` — so nobody resumes blind; a plain caught
    /// pass still reads exactly as it always has, with no word in front of
    /// the arrow at all.
    #[test]
    fn a_paused_rows_next_names_what_it_caught_when_it_was_not_a_pass() {
        let (repo, _root_guard) = fixture("paused-next-caught");
        let pipelines = Pipelines::builtin();

        add_to(&repo, "pause-reach", &[], None, Some("pause-reach"));
        let mut fail = repo.task("pause-reach").unwrap();
        fail.front.last_report = Some(crate::task::LastReport {
            step: "review".into(),
            outcome: "fail".into(),
            ..crate::task::LastReport::neutral()
        });
        fail.front.paused_at = Some("review".into());
        fail.set_stage(crate::pipeline::PAUSED, None);
        fail.save().unwrap();

        add_to(&repo, "look-holds", &[], None, Some("look-holds"));
        let mut blocked = repo.task("look-holds").unwrap();
        blocked.front.last_report = Some(crate::task::LastReport {
            step: "review".into(),
            outcome: "block".into(),
            ..crate::task::LastReport::neutral()
        });
        blocked.front.blocked_from = Some("review".into());
        blocked.front.paused_at = Some("review".into());
        blocked.set_stage(crate::pipeline::PAUSED, None);
        blocked.save().unwrap();

        add_to(&repo, "sweep-own-tabs", &[], None, Some("sweep-own-tabs"));
        let mut passed = repo.task("sweep-own-tabs").unwrap();
        passed.front.last_report = Some(crate::task::LastReport {
            step: "implement".into(),
            outcome: "pass".into(),
            ..crate::task::LastReport::neutral()
        });
        passed.front.paused_at = Some("implement".into());
        passed.set_stage(crate::pipeline::PAUSED, None);
        passed.save().unwrap();

        let rows = rows(&repo, &pipelines).unwrap();
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();

        assert_eq!(row("pause-reach").next, "[r] review failed → implement");
        assert_eq!(row("look-holds").next, "[r] review blocked → blocked");
        assert_eq!(
            row("sweep-own-tabs").next,
            "[r] → review",
            "a caught pass reads exactly as an ordinary gate always has"
        );
    }

    /// The mockup `escalate_clock` draws: `parked_from` naming the step a
    /// lane stopped reporting at, with no `paused_at` beside it — there is no
    /// gate here, so `paused_next` must not read `None` and fall back to a
    /// bare `[r]`. `unpark` sends the task straight
    /// back onto `parked_from` itself, and the NEXT column has to name that
    /// same step.
    #[test]
    fn a_task_paused_for_going_quiet_names_the_step_its_resume_carries_it_back_to() {
        let (repo, _root_guard) = fixture("parked-from-next");
        let pipelines = Pipelines::builtin();
        add(&repo, "release-publishing", &[], None);
        let mut task = repo.task("release-publishing").unwrap();
        task.front.parked_from = Some("review".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let rows = rows(&repo, &pipelines).unwrap();
        let row = rows.iter().find(|r| r.id == "release-publishing").unwrap();
        assert!(matches!(row.state, State::Paused));
        assert_eq!(row.next, "[r] → review");
    }

    /// A dependency archived at `done` with an empty patch was closed with
    /// nothing to hand over, so the dependent's row says which base it is
    /// cut from and why.
    #[test]
    fn a_queued_row_names_the_base_a_closed_dependency_handed_on() {
        let (repo, _root_guard) = fixture("closed-parent-note");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "a-noop", &[], Some("implement"), Some("a-noop"));
        let mut task = repo.task("a-noop").unwrap();
        task.front.patch = Some(crate::task::Patch::default());
        task.save().unwrap();
        archive_on(&repo, "a-noop", crate::pipeline::DONE);
        add_to(&repo, "b-dep", &["a-noop"], None, Some("a-noop"));

        let rows = rows(&repo, &pipelines).unwrap();
        let row = rows.iter().find(|r| r.id == "b-dep").unwrap();

        assert_eq!(
            row.next,
            "based on `group/demo`: `a-noop` closed without a pull request"
        );
    }

    /// The NEXT of `id` on the dispatch tab's board, built with `holder`.
    fn board_next(repo: &Repo, pipelines: &Pipelines, holder: Option<u32>, id: &str) -> String {
        let snapshot = build(repo, pipelines, holder, &mut Memory::new()).unwrap();
        snapshot.rows.into_iter().find(|r| r.id == id).unwrap().next
    }

    /// A stopped board tells a queued task nothing but the dispatcher holds
    /// back to wait for the dispatcher, in each of the three readings that
    /// otherwise blame a slot or a base. A running board and `queue list`
    /// keep those readings. Fails without `rows_on`'s `stopped` arm: the
    /// stopped board reads "waiting for a worker slot to free up" and the
    /// held note.
    #[test]
    fn a_stopped_board_says_the_dispatcher_is_not_running_on_a_queued_row() {
        // A free slot's wait.
        let (repo, _root_guard) = fixture("stopped-queued-free");
        let pipelines = Pipelines::builtin();
        add(&repo, "idle", &[], None);
        assert_eq!(
            board_next(&repo, &pipelines, None, "idle"),
            "dispatcher is not running"
        );
        assert_eq!(
            board_next(&repo, &pipelines, Some(1), "idle"),
            "waiting for a worker slot to free up"
        );
        let listed = rows(&repo, &pipelines).unwrap();
        assert_eq!(
            listed.iter().find(|r| r.id == "idle").unwrap().next,
            "waiting for a worker slot to free up"
        );

        // A slot held for another group.
        let (repo, _root_guard) = cart_on_a_command_step("stopped-queued-held", 1);
        let pipelines = reserve_pipelines();
        assert_eq!(
            board_next(&repo, &pipelines, None, "zed"),
            "dispatcher is not running"
        );
        assert_eq!(
            board_next(&repo, &pipelines, Some(1), "zed"),
            "pi slot held for group cart"
        );
        assert_eq!(
            next_of(&repo, &pipelines, &[], "zed"),
            "pi slot held for group cart"
        );

        // A closed dependency's base.
        let (repo, _root_guard) = fixture("stopped-queued-closed");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "a-noop", &[], Some("implement"), Some("a-noop"));
        let mut task = repo.task("a-noop").unwrap();
        task.front.patch = Some(crate::task::Patch::default());
        task.save().unwrap();
        archive_on(&repo, "a-noop", crate::pipeline::DONE);
        add_to(&repo, "b-dep", &["a-noop"], None, Some("a-noop"));
        assert_eq!(
            board_next(&repo, &pipelines, None, "b-dep"),
            "dispatcher is not running"
        );
        assert_eq!(
            board_next(&repo, &pipelines, Some(1), "b-dep"),
            "based on `group/demo`: `a-noop` closed without a pull request"
        );
    }

    /// A queued task waiting on a dependency or a running hook keeps its own
    /// reason on a stopped board, since the dispatcher is not what holds it.
    /// Fails if the stopped line were chosen by `State::Queued` alone.
    #[test]
    fn a_stopped_board_keeps_a_dependency_and_a_hook_reason() {
        let (repo, _root_guard) = fixture("stopped-queued-reasons");
        let pipelines = Pipelines::builtin();
        add(&repo, "first", &[], Some("implement"));
        add(&repo, "second", &["first"], None);
        assert_eq!(
            board_next(&repo, &pipelines, None, "second"),
            "waiting on: first"
        );

        add_to(
            &repo,
            "other",
            &[],
            Some(crate::pipeline::QUEUED),
            Some("other"),
        );
        let runs = crate::command_step::Runs::new(&repo.tracking_dir());
        let key = crate::command_step::Runs::key(crate::pipeline::STARTED, "other");
        runs.start(&key, "sleep 60", &repo.root, &Default::default())
            .unwrap();
        let hook = board_next(&repo, &pipelines, None, "other");
        // Stopped before the assertion, so a failure leaves no `sleep` behind.
        runs.stop(&key);
        assert!(hook.starts_with("`started` hook running"), "{hook}");
    }

    /// A task the gate has ranked behind another group is not held by the
    /// graph, so `dependency_note` reads `None` for it — the NEXT column
    /// falls through to the same "waiting for a worker slot" wording every
    /// other slot-starved queued row prints, since the gate only ranks a
    /// candidate now rather than reserving anything for the group ahead of
    /// it. Read through `rows`, the same reading the board and `spoolway
    /// queue list` both draw from.
    #[test]
    fn a_gate_ranked_row_waits_for_a_worker_slot_like_any_other() {
        let (repo, _root_guard) = fixture("gate-note");
        let pipelines = Pipelines::builtin();
        add_to(
            &repo,
            "billing",
            &[],
            Some("implement"),
            Some("dispatcher-ui"),
        );
        add_to(&repo, "gate-filter", &[], None, Some("slot-priority"));

        let rows = rows(&repo, &pipelines).unwrap();
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();

        assert_eq!(
            row("gate-filter").next,
            "waiting for a worker slot to free up"
        );
    }

    /// An agent step, a command step, then another agent step, all on `pi`.
    /// A task on `test` runs no lane, so its group holds a `pi` slot for
    /// `shots` under `reserve`, and a queued task enters on `implement`.
    const AGENT_COMMAND_AGENT: &str = "steps:\n  \
         - id: implement\n    agent: pi\n    prompt: implementer\n    \
         model: test-model\n    on_pass: test\n  \
         - id: test\n    run: true\n    on_pass: shots\n  \
         - id: shots\n    agent: pi\n    prompt: implementer\n    \
         model: test-model\n    on_pass: done\n";

    /// [`AGENT_COMMAND_AGENT`] as the `default` pipeline, beside the
    /// builtin ones.
    fn reserve_pipelines() -> Pipelines {
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse("default", AGENT_COMMAND_AGENT).unwrap(),
        );
        pipelines
    }

    /// `cart-totals` of group `cart` on its command step, and `zed` of a
    /// group that has never run, queued behind it, on a `pi` profile of
    /// `slots` lanes.
    fn cart_on_a_command_step(name: &str, slots: usize) -> (Repo, crate::scratch::ScratchRoot) {
        let (mut repo, root_guard) = fixture(name);
        repo.config.dispatch.priority = crate::config::Priority::Reserve;
        repo.config.agents.get_mut("pi").unwrap().concurrency = slots;
        add_to(&repo, "cart-totals", &[], Some("test"), Some("cart"));
        add_to(&repo, "zed", &[], None, Some("zed"));
        (repo, root_guard)
    }

    /// The NEXT the board draws for `id`, with `lanes` live.
    fn next_of(repo: &Repo, pipelines: &Pipelines, lanes: &[crate::mux::Lane], id: &str) -> String {
        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            repo,
            &tasks,
            pipelines,
            &graph,
            lanes,
            &Default::default(),
            None,
        )
        .unwrap();
        rows.into_iter().find(|r| r.id == id).unwrap().next
    }

    /// Under `reserve`, a queued task a held slot keeps out names the cap and
    /// the group holding it, where a free slot on the footer would otherwise
    /// make its wait look like a stall. Fails without `held_note`: the row
    /// reads "waiting for a worker slot to free up".
    #[test]
    fn a_task_a_hold_keeps_out_names_the_group_holding_its_slot() {
        let (repo, _root_guard) = cart_on_a_command_step("held-next", 1);

        assert_eq!(
            next_of(&repo, &reserve_pipelines(), &[], "zed"),
            "pi slot held for group cart"
        );
    }

    /// The same queue under `group` and `any` holds nothing, so no row
    /// says a slot is held.
    #[test]
    fn no_row_says_held_under_group_or_any() {
        let (mut repo, _root_guard) = cart_on_a_command_step("held-next-other-priorities", 1);
        for priority in [crate::config::Priority::Group, crate::config::Priority::Any] {
            repo.config.dispatch.priority = priority;
            assert_eq!(
                next_of(&repo, &reserve_pipelines(), &[], "zed"),
                "waiting for a worker slot to free up",
                "{priority:?}"
            );
        }
    }

    /// A cap already full of running lanes keeps the task out whatever is
    /// held, so the row says it waits for a worker slot and blames no group.
    /// Fails if `held_out` blamed a hold for a cap its running lanes already
    /// fill.
    #[test]
    fn a_task_waiting_on_a_full_cap_still_waits_for_a_worker_slot() {
        let (repo, _root_guard) = cart_on_a_command_step("held-next-full", 2);
        add_to(&repo, "bill", &[], Some("implement"), Some("bill"));
        add_to(&repo, "ann", &[], Some("implement"), Some("ann"));
        let lanes = [
            lane("bill · implement", &repo.root),
            lane("ann · implement", &repo.root),
        ];

        assert_eq!(
            next_of(&repo, &reserve_pipelines(), &lanes, "zed"),
            "waiting for a worker slot to free up"
        );
    }

    /// One lane running on a two-slot profile and one slot held: the hold is
    /// what keeps `zed` out, so the row names it. Fails if the board leaves
    /// `bill`'s lane out of either half: out of the running count, one held
    /// of two lets `zed` in; out of `slot_holds`, `bill`'s group holds a slot
    /// of its own and the row names it instead of `cart`.
    #[test]
    fn a_running_lane_and_a_hold_together_keep_a_task_out() {
        let (repo, _root_guard) = cart_on_a_command_step("held-next-one-running", 2);
        add_to(&repo, "bill", &[], Some("implement"), Some("bill"));
        let lanes = [lane("bill · implement", &repo.root)];

        assert_eq!(
            next_of(&repo, &reserve_pipelines(), &lanes, "zed"),
            "pi slot held for group cart"
        );
    }

    /// A hold on a model's own `slots` row is named by the model, as the
    /// footer names that row's figure, not by the profile.
    #[test]
    fn a_hold_on_a_models_own_slots_names_the_model() {
        let (mut repo, _root_guard) = cart_on_a_command_step("held-next-model", 2);
        repo.config.models.insert(
            "test-model".into(),
            crate::usage::ModelPrice {
                slots: 1,
                ..Default::default()
            },
        );

        assert_eq!(
            next_of(&repo, &reserve_pipelines(), &[], "zed"),
            "test-model slot held for group cart"
        );
    }

    /// `held_slots` names the group holding each cap under `reserve`, and
    /// nothing under `group`.
    #[test]
    fn held_slots_reads_holds_only_under_reserve() {
        let (mut repo, _root_guard) = cart_on_a_command_step("held-slots-priority", 1);
        let pipelines = reserve_pipelines();
        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let used = slots_used(&repo, &tasks, &pipelines, &[]);

        assert_eq!(
            held_slots(&repo, &pipelines, &tasks, &graph, &used),
            BTreeMap::from([(
                crate::dispatch::Cap::Profile("pi".into()),
                vec!["cart".to_string()]
            )])
        );

        repo.config.dispatch.priority = crate::config::Priority::Group;
        assert!(held_slots(&repo, &pipelines, &tasks, &graph, &used).is_empty());
    }

    /// A reading over `pipelines` painted as the board draws it, stripped,
    /// with a dispatcher holding the lock: a stopped board does not read the
    /// slot notes these tests look for.
    fn painted(repo: &Repo, pipelines: &Pipelines) -> (Snapshot, String) {
        let snapshot = build(repo, pipelines, Some(1), &mut Memory::new()).unwrap();
        let frame = strip(&paint_at(
            repo,
            pipelines,
            false,
            true,
            &snapshot,
            None,
            &BTreeSet::new(),
            true,
            None,
            None,
            Some(60),
        ));
        (snapshot, frame)
    }

    /// The whole road from a reading to the painted footer: `build` fills
    /// `Snapshot::held` and `paint_at` hands it to `footer`. Fails if either
    /// passes an empty map instead, which no `footer` test alone can see.
    #[test]
    fn a_reading_under_reserve_paints_the_held_slot_in_the_footer() {
        let (repo, _root_guard) = cart_on_a_command_step("held-painted", 1);

        let (snapshot, frame) = painted(&repo, &reserve_pipelines());

        let zed = snapshot.rows.iter().find(|r| r.id == "zed").unwrap();
        assert_eq!(zed.next, "pi slot held for group cart");
        assert!(
            frame
                .lines()
                .any(|l| l.contains("slots") && l.contains("pi 0/1 (1 held)")),
            "{frame}"
        );
    }

    /// Two spellings of one `[models]` row draw one footer figure, under the
    /// spelling the profile's steps named first. A row a hold on that pool
    /// keeps out names it by the same spelling, not its own step's. Fails
    /// with the step's own `local/qwen3` in NEXT while the footer reads
    /// `qwen3`.
    #[test]
    fn a_held_pool_is_named_alike_in_next_and_the_footer() {
        let (mut repo, _root_guard) = cart_on_a_command_step("held-pool-spelling", 2);
        repo.config.models.insert(
            "qwen3".into(),
            crate::usage::ModelPrice {
                slots: 1,
                ..Default::default()
            },
        );
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse(
                "default",
                &AGENT_COMMAND_AGENT.replace("model: test-model", "model: qwen3"),
            )
            .unwrap(),
        );
        pipelines.pipelines.insert(
            "solo".into(),
            crate::pipeline::Pipeline::parse(
                "solo",
                "steps:\n  - id: work\n    agent: pi\n    prompt: implementer\n    \
                 model: local/qwen3\n    on_pass: done\n",
            )
            .unwrap(),
        );
        let mut zed = repo.task("zed").unwrap();
        zed.front.pipeline = Some("solo".into());
        zed.save().unwrap();

        let (snapshot, frame) = painted(&repo, &pipelines);

        let zed = snapshot.rows.iter().find(|r| r.id == "zed").unwrap();
        assert_eq!(zed.next, "qwen3 slot held for group cart");
        assert!(
            frame
                .lines()
                .any(|l| l.contains("slots") && l.contains("qwen3 0/1 (1 held)")),
            "{frame}"
        );
        assert!(!frame.contains("local/qwen3"), "{frame}");
    }

    /// `Row::arrivals` reads [`crate::task::Frontmatter::arrivals`]'s own
    /// entry for the step directly — no `loop:` bound involved at all, and,
    /// since this is its own map rather than a sum over `rounds`, no route
    /// behind it either: a task that reached a step several times over
    /// several different routes still banks one arrival count, not one per
    /// route.
    #[test]
    fn arrivals_read_the_step_s_own_entry_regardless_of_any_loop_bound() {
        let (repo, _root_guard) = fixture("arrival-counter");
        let pipelines = Pipelines::builtin();

        // A route the shipped pipeline does bound: the arrival count is
        // banked all the same, since it carries no budget of its own.
        add_to(&repo, "once", &[], Some("review"), Some("once"));

        // Several arrivals at `implement`, however many different routes
        // carried them — the shipped pipeline gives `implement` no `loop:`
        // of its own, so there is no budget behind this count either.
        add_to(&repo, "twice", &[], Some("implement"), Some("twice"));
        let mut twice = repo.task("twice").unwrap();
        twice.front.arrivals.insert("implement".into(), 5);
        twice.save().unwrap();

        let rows = rows(&repo, &pipelines).unwrap();
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();

        assert_eq!(row("once").arrivals, 1);
        assert_eq!(row("twice").arrivals, 5);
    }

    /// The frame carries the run's own header, because whose process this is
    /// and which build it is running are the two things the task files cannot
    /// say. What it carries is no clock of either kind: when the next pass is
    /// due is not something a person can act on, and how long the run has been
    /// up only ever said the board was alive — neither earns the room the
    /// version now takes.
    #[test]
    fn a_frame_carries_the_run_and_its_version_but_no_clock() {
        let (repo, _root_guard) = fixture("frame-header");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));

        let version = format!("v{}", crate::release::current());
        let mut board = Board::for_test();
        let running = board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: Some(1234),
                    dispatching: true,
                },
            )
            .unwrap();
        assert!(running.contains("dispatcher running · "), "{running}");
        assert!(running.contains(&format!("· {version}")), "{running}");
        assert!(running.contains("→ review"), "{running}");
        assert!(!running.contains("next pass"), "{running}");
        // The run clock the version replaced. `up ` rather than `up`, which
        // is a substring of ordinary words elsewhere on the frame.
        assert!(!running.contains("· up "), "{running}");

        // The one phase a frame in front of you cannot be read off the frame.
        let over = board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        assert!(over.contains("dispatcher stopped · "), "{over}");
        // A stopped board still says which build it was, which is what
        // somebody reads it for once it has stopped.
        assert!(over.contains(&format!("· {version}")), "{over}");
    }

    /// The restart hint is added to the version and nothing else — no second
    /// version printed, no wording that changes with what was installed. It
    /// is there exactly when a newer executable was found, and the running
    /// version stays the one the header names either way.
    #[test]
    fn the_version_cell_names_the_running_build_and_hints_only_at_a_newer_one() {
        let running = format!("v{}", crate::release::current());

        assert_eq!(version_label(None, None), running);
        assert_eq!(available_label(None, None), None);
        assert_eq!(
            version_label(Some("99.0.0"), None),
            format!("{running} (restart to use latest installed version)")
        );
        // What was installed is not printed: the header says what is running,
        // and a second version beside it would read as the running one.
        assert!(!version_label(Some("99.0.0"), None).contains("99.0.0"));
    }

    /// A newer published version is named beside the running one, bracketed,
    /// with no command in it — and the bracketed part is exactly what the
    /// header paints.
    #[test]
    fn the_version_cell_names_a_newer_published_version_without_a_command() {
        let running = format!("v{}", crate::release::current());

        let cell = version_label(None, Some("99.0.0"));
        assert_eq!(cell, format!("{running} (99.0.0 available)"));
        assert!(!cell.contains("spoolway"), "{cell}");
        assert_eq!(
            available_label(None, Some("99.0.0")).as_deref(),
            Some("(99.0.0 available)")
        );
    }

    /// A newer binary on `PATH` wins over anything npm says: the cell carries
    /// the restart hint alone, and nothing is left for the header to paint.
    #[test]
    fn the_restart_hint_wins_over_a_published_version() {
        let running = format!("v{}", crate::release::current());

        let cell = version_label(Some("98.0.0"), Some("99.0.0"));
        assert_eq!(
            cell,
            format!("{running} (restart to use latest installed version)")
        );
        assert!(!cell.contains("99.0.0"), "{cell}");
        assert_eq!(available_label(Some("98.0.0"), Some("99.0.0")), None);
    }

    /// `housekeeping.update_check = false` or `SPOOLWAY_SKIP_VERSION_CHECK`
    /// leaves the published version off — and without even asking for it, so
    /// a board told to keep quiet starts no reading behind the header.
    #[test]
    fn a_check_turned_off_never_asks_for_the_published_version() {
        let never = || -> Option<String> { panic!("the published version was read") };
        assert_eq!(published_newer(false, false, never), None);
        assert_eq!(published_newer(true, true, never), None);
        assert_eq!(published_newer(false, true, never), None);

        assert_eq!(
            published_newer(true, false, || Some("99.0.0".to_string())).as_deref(),
            Some("99.0.0")
        );
    }

    /// The notice is painted yellow in the laid-out header, at full strength
    /// rather than inside the header's dim, and the header's visible text and
    /// width are what they were before it was painted.
    #[test]
    fn the_available_notice_is_painted_yellow_in_the_masthead() {
        let header = "dispatcher running · pid 4120 · v0.9.0 (0.10.0 available)";
        let plain = board_masthead(header, 120, 0);
        let painted = tint_available(&plain, Some("(0.10.0 available)"));

        assert!(
            painted.contains(&format!("{RESET}{AMBER}(0.10.0 available){RESET}{DIM}")),
            "{painted:?}"
        );
        assert_eq!(strip_ansi(&painted), strip_ansi(&plain));
        assert_eq!(tint_available(&plain, None), plain);

        // The empty board's header row is painted the same way.
        let row = tint_available(&board_header(header, 120), Some("(0.10.0 available)"));
        assert!(
            row.contains(&format!("{AMBER}(0.10.0 available){RESET}")),
            "{row:?}"
        );
    }

    /// An empty board with no dispatcher is the greeting and nothing else: no
    /// rule, no slots row, no jobs row even with a job enabled and no
    /// parse warning — and only `enter` on the key line.
    #[test]
    fn an_empty_board_draws_only_its_greeting() {
        let (repo, _root_guard) = fixture("board-empty-greeting");
        let pipelines = Pipelines::builtin();
        std::fs::create_dir_all(repo.home()).unwrap();
        std::fs::write(
            repo.user_jobs_file(),
            "[jobs.nightly]\nschedule = \"0 3 * * *\"\npipeline = \"default\"\nroutine = \"nightly\"\n",
        )
        .unwrap();

        let mut board = Board::for_test();
        let frame = strip(
            &board
                .frame(
                    &repo,
                    &pipelines,
                    Phase::Watching {
                        holder: None,
                        dispatching: false,
                    },
                )
                .unwrap(),
        );
        // Once: the board's own line under the greeting. The plain run's
        // `nothing queued` line, which a job keeps resident, is the same
        // words, and drawing it as well would double the line.
        assert_eq!(frame.matches("nothing queued").count(), 1, "{frame}");
        assert!(frame.contains("dispatcher stopped"), "{frame}");
        // The fixture's own `user.name` is `spoolway t`.
        assert!(frame.contains(", spoolway."), "{frame}");
        assert!(!frame.contains("nightly"), "{frame}");
        assert!(!frame.contains("slots"), "{frame}");
        assert!(!frame.contains("────"), "{frame}");
        assert!(frame.contains("[enter] start dispatching"), "{frame}");
        assert!(!frame.contains("[o] "), "{frame}");

        // A file that would not parse stays off an empty board too, and an
        // edited pipeline is named only by its kind, never by its file.
        let snapshot = Snapshot {
            load_problems: vec![crate::task::LoadProblem {
                path: "broken.md".into(),
                error: "no frontmatter".to_string(),
                duplicate: false,
            }],
            waiting: Waiting {
                pipelines: vec!["default".to_string()],
                keys: Vec::new(),
            },
            ..Snapshot::empty()
        };
        let frame = strip(&paint(
            &repo,
            &pipelines,
            false,
            true,
            &snapshot,
            None,
            &BTreeSet::new(),
            true,
            None,
            None,
        ));
        assert!(!frame.contains("broken.md"), "{frame}");
        assert!(!frame.contains("default"), "{frame}");
        assert!(frame.contains("nothing queued"), "{frame}");
    }

    /// An empty board draws no task panel, whether a dispatcher holds the
    /// lock or not, even with a cursor left over from a row that has gone:
    /// the greeting and `nothing queued` stand alone under the header.
    #[test]
    fn an_empty_board_draws_no_task_panel_with_or_without_a_dispatcher() {
        let (repo, _root_guard) = fixture("board-empty-panel");
        let pipelines = Pipelines::builtin();
        for (dispatching, holder, header, enter) in [
            (
                false,
                None,
                "dispatcher stopped",
                "[enter] start dispatching",
            ),
            (
                true,
                Some(4242),
                "dispatcher running · pid 4242",
                "[enter] stop dispatching",
            ),
        ] {
            let frame = strip(&paint(
                &repo,
                &pipelines,
                dispatching,
                true,
                &Snapshot {
                    holder,
                    ..Snapshot::empty()
                },
                Some("task-0"),
                &BTreeSet::new(),
                true,
                Some("Marvin"),
                None,
            ));
            assert!(frame.contains(header), "{frame}");
            assert!(frame.contains(enter), "{frame}");
            assert!(frame.contains("nothing queued"), "{frame}");
            assert!(!frame.contains("details current selected task"), "{frame}");
            assert!(!frame.contains("task-0"), "{frame}");
        }
    }

    /// The jobs row a frame draws, its spacing collapsed: the empty board
    /// centres it and the busy board indents it one column, so only the
    /// words and their order compare.
    fn jobs_words(frame: &str) -> String {
        frame
            .lines()
            .find(|line| line.trim_start().starts_with("jobs "))
            .unwrap_or_else(|| panic!("no jobs row in {frame}"))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// An empty board under a dispatcher holding the lock draws the jobs
    /// row under `nothing queued`, in the busy board's own words for the
    /// same jobs — and none at all once nothing holds the lock.
    #[test]
    fn an_idle_dispatcher_draws_the_busy_boards_jobs_row() {
        let (repo, _root_guard) = fixture("board-empty-ledger");
        let pipelines = Pipelines::builtin();
        let jobs = full_board().active_jobs;
        let busy = strip(&paint_at(
            &repo,
            &pipelines,
            true,
            true,
            &Snapshot {
                holder: Some(4242),
                ..full_board()
            },
            Some("cart-empty-state"),
            &BTreeSet::new(),
            true,
            None,
            None,
            Some(60),
        ));
        let empty = |holder: Option<u32>| {
            strip(&paint(
                &repo,
                &pipelines,
                holder.is_some(),
                true,
                &Snapshot {
                    holder,
                    active_jobs: jobs.clone(),
                    ..Snapshot::empty()
                },
                None,
                &BTreeSet::new(),
                true,
                None,
                None,
            ))
        };

        let idle = empty(Some(4242));
        let row = jobs_words(&idle);
        assert_eq!(
            row, "jobs next nightly-audit in 6h · 1 more active",
            "{idle}"
        );
        assert_eq!(row, jobs_words(&busy), "{idle}\n{busy}");
        let rows: Vec<&str> = idle.lines().map(str::trim).collect();
        let queued = rows
            .iter()
            .position(|row| *row == "nothing queued")
            .unwrap();
        assert_eq!(rows[queued + 1], "", "{idle}");
        assert!(rows[queued + 2].starts_with("jobs "), "{idle}");
        // One row: nothing of the jobs runs on under it.
        assert!(!rows[queued + 3].contains("weekly-deps"), "{idle}");

        let stopped = empty(None);
        assert!(stopped.contains("nothing queued"), "{stopped}");
        assert!(!stopped.contains("active"), "{stopped}");
        assert!(!stopped.contains("nightly-audit"), "{stopped}");
    }

    /// A board that drew the greeting with its jobs row switches to the busy
    /// layout — table, footer and all — once its reading has rows: a job
    /// firing queues its routine, and nothing else has to notice.
    #[test]
    fn an_idle_board_switches_to_the_progress_view_once_a_job_queues_rows() {
        let (repo, _root_guard) = fixture("board-empty-fires");
        let pipelines = Pipelines::builtin();
        let draw = |snapshot: &Snapshot| {
            strip(&paint_at(
                &repo,
                &pipelines,
                true,
                true,
                snapshot,
                None,
                &BTreeSet::new(),
                true,
                None,
                None,
                Some(60),
            ))
        };
        let idle = draw(&Snapshot {
            holder: Some(4242),
            active_jobs: full_board().active_jobs,
            ..Snapshot::empty()
        });
        assert!(idle.contains("nothing queued"), "{idle}");
        assert!(idle.contains("1 more active"), "{idle}");
        assert!(!idle.contains("TASK"), "{idle}");

        let busy = draw(&Snapshot {
            holder: Some(4242),
            ..full_board()
        });
        assert!(!busy.contains("nothing queued"), "{busy}");
        assert!(busy.contains("TASK"), "{busy}");
        assert!(busy.contains("cart-empty-state"), "{busy}");
        assert!(busy.contains("slots"), "{busy}");
        assert!(busy.contains("1 more active"), "{busy}");
    }

    /// The greeting's name is read off git once per board and kept: a name
    /// changed under an open board shows on the next board, not this one,
    /// and a blank `user.name` greets nobody — no comma, the full stop kept.
    #[test]
    fn the_greeting_reads_the_git_name_once_per_board() {
        let (repo, _root_guard) = fixture("board-greeting-name");
        let pipelines = Pipelines::builtin();
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };
        let greeting_of = |board: &mut Board| {
            let frame = strip(&board.frame(&repo, &pipelines, watching).unwrap());
            frame
                .lines()
                .map(str::trim)
                .find(|line| line.starts_with("Good ") || line.starts_with("Working late"))
                .unwrap_or_else(|| panic!("no greeting in {frame}"))
                .to_string()
        };

        let mut board = Board::for_test();
        assert!(greeting_of(&mut board).ends_with(", spoolway."));
        repo.git(&["config", "user.name", "Ada Lovelace"]).unwrap();
        assert!(greeting_of(&mut board).ends_with(", spoolway."));
        assert!(greeting_of(&mut Board::for_test()).ends_with(", Ada."));

        repo.git(&["config", "user.name", "  "]).unwrap();
        let nameless = greeting_of(&mut Board::for_test());
        assert!(!nameless.contains(','), "{nameless}");
        assert!(nameless.ends_with('.'), "{nameless}");
    }

    /// A task's `url:` frontmatter reaches the group band as a real OSC 8
    /// hyperlink in the frame the board hands back — the whole path from the
    /// saved task through `Row::issue_url` into the painted bytes, not
    /// just `view::table` exercised in isolation. Stripped, the band is still
    /// the plain heading a group search matches.
    #[test]
    fn a_saved_task_url_becomes_the_group_bands_hyperlink_in_the_frame() {
        let (repo, _root_guard) = fixture("band-url-frame");
        let pipelines = Pipelines::builtin();
        add_to(
            &repo,
            "auth-01",
            &[],
            Some("implement"),
            Some("proj-12-auth"),
        );

        let url = "https://acme.atlassian.net/browse/PROJ-12";
        let mut task = repo.task("auth-01").unwrap();
        task.set_extra_str("url", url);
        task.save().unwrap();

        let mut board = Board::for_test();
        let frame = board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        assert!(
            frame.contains(&format!("▌{OSC8}{url}{ST}proj-12-auth{OSC8}{ST}")),
            "the band should carry the issue hyperlink — {frame}"
        );
        assert!(
            strip(&frame)
                .lines()
                .any(|l| l.trim_end().ends_with("▌proj-12-auth")),
            "a group search still finds the band — {frame}"
        );
    }

    /// A board with a row on it keeps only the keys that act on the whole
    /// screen, plus `[o] task options` for the cursor's row. `[r] resume`
    /// joins it, between the `enter` pair and the `o` pair, only while the
    /// cursor sits on a resumable row, and leaves again as soon as the
    /// cursor moves off it. An empty board has no row for `o` to act on, so
    /// its key line keeps only `enter`.
    #[test]
    fn the_key_hint_names_options_and_resume_only_where_it_applies() {
        let (repo, _root_guard) = fixture("key-hint");
        let pipelines = Pipelines::builtin();

        let mut board = Board::for_test();
        let frame = |board: &mut Board| {
            strip(
                &board
                    .frame(
                        &repo,
                        &pipelines,
                        Phase::Watching {
                            holder: None,
                            dispatching: false,
                        },
                    )
                    .unwrap(),
            )
        };
        let empty = frame(&mut board);
        assert!(empty.contains("[enter] start dispatching"), "{empty}");
        assert!(
            !empty.contains("[o] "),
            "an empty queue's frame has no row for `o` — {empty}"
        );

        add_to(&repo, "login", &[], Some("implement"), Some("login"));
        add_to(&repo, "logout", &[], None, Some("logout"));
        let mut paused = repo.task("logout").unwrap();
        paused.front.paused_at = Some("implement".into());
        paused.set_stage(crate::pipeline::PAUSED, None);
        paused.save().unwrap();

        board.cursor = Some("login".to_string());
        let running = frame(&mut board);
        let keys = running.lines().last().unwrap().trim();
        assert_eq!(
            keys,
            "[enter] start dispatching   [o] task options   [c] collapse all   [d] hide details",
            "{running}"
        );

        board.cursor = Some("logout".to_string());
        let held = frame(&mut board);
        assert!(
            rows(&repo, &pipelines)
                .unwrap()
                .iter()
                .any(|row| row.id == "logout" && row.resumable),
            "{held}"
        );
        let keys = held.lines().last().unwrap().trim();
        assert_eq!(
            keys,
            "[enter] start dispatching   [r] resume   [o] task options   [c] collapse all   [d] hide details",
            "{held}"
        );
        assert!(
            held.contains("[r] → "),
            "the NEXT column keeps its own `[r]`: {held}"
        );
    }

    /// `[u] update config` is offered while a dispatcher holds the lock and
    /// a reload has something to load, after the `o` pair and `[c] collapse
    /// all` and before `[q] quit`, on a board with rows and on an empty one alike. It goes
    /// once nothing holds the lock, and is never drawn while nothing waits.
    /// Fails before the change: a held lock alone drew the pair.
    #[test]
    fn the_key_hint_offers_update_config_only_while_a_reload_has_something_to_load() {
        let (repo, _root_guard) = fixture("key-hint-update");
        let pipelines = Pipelines::builtin();
        let _hosting = crate::screen::shell::Hosting::open(crate::screen::shell::Tab::Dispatch);
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(&repo, &pipelines, &repo.config.unattended).unwrap();
        let mut board = Board::for_test();
        // Hosted, the key line sits under the box, the frame's last row.
        let keys = |board: &mut Board, holder: Option<u32>| {
            let frame = strip(
                &board
                    .frame(
                        &repo,
                        &pipelines,
                        Phase::Watching {
                            holder,
                            dispatching: false,
                        },
                    )
                    .unwrap(),
            );
            frame
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap()
                .trim()
                .to_string()
        };

        // Nothing edited since the run started: no pair on either board.
        assert_eq!(
            keys(&mut board, Some(4242)),
            "[enter] start dispatching   [q] quit"
        );
        assert!(!board.offers_update());
        add_to(&repo, "login", &[], Some("implement"), Some("login"));
        board.cursor = Some("login".to_string());
        assert_eq!(
            keys(&mut board, Some(4242)),
            "[enter] start dispatching   [o] task options   [c] collapse all   [d] hide details   [q] quit"
        );

        crate::status::testutil::edit_a_pipeline_since_start(&repo);
        assert_eq!(
            keys(&mut board, Some(4242)),
            "[enter] start dispatching   [o] task options   [c] collapse all   [d] hide details   \
             [u] update config   [q] quit"
        );
        assert!(board.offers_update());
        assert_eq!(
            keys(&mut board, None),
            "[enter] start dispatching   [o] task options   [c] collapse all   [d] hide details   [q] quit"
        );
        assert!(!board.offers_update());
        let task = repo.task("login").unwrap();
        std::fs::remove_file(&task.path).unwrap();
        assert_eq!(
            keys(&mut board, Some(4242)),
            "[enter] start dispatching   [u] update config   [q] quit"
        );
        assert_eq!(
            keys(&mut board, None),
            "[enter] start dispatching   [q] quit"
        );
    }

    /// While a reload has something to load, both boards draw the
    /// `config changed:` line under a blank row: inside the dispatch tab as
    /// the box's last row, however few rows the table above it takes, and
    /// on its own as the row above the key line. With the line up the frame
    /// keeps the row count it had without it, so the tab strip never
    /// scrolls off. With nothing waiting neither board draws it, and the
    /// footer's old `update` line is gone. Fails before the change: neither
    /// board drew the line, and the busy one named `t.yml` among its slots
    /// lines instead.
    #[test]
    fn both_boards_draw_the_config_changed_line_above_the_key_line() {
        let (repo, _root_guard) = fixture("board-config-notice");
        let pipelines = Pipelines::builtin();
        let _terminal = crate::screen::test_terminal((100, 30));
        let waiting = || Waiting {
            pipelines: vec!["t.yml".to_string()],
            keys: Vec::new(),
        };
        let busy = |waiting: Waiting| Snapshot {
            holder: Some(4242),
            waiting,
            ..full_board()
        };
        // One row, far short of the pane, so the box has rows to spare
        // under the table.
        let short = |waiting: Waiting| {
            let mut snapshot = busy(waiting);
            snapshot.rows.truncate(1);
            snapshot
        };
        let empty = |waiting: Waiting| Snapshot {
            holder: Some(4242),
            waiting,
            ..Snapshot::empty()
        };
        for hosted in [false, true] {
            let _hosting = hosted
                .then(|| crate::screen::shell::Hosting::open(crate::screen::shell::Tab::Dispatch));
            let draw = |snapshot: &Snapshot| {
                strip(&paint(
                    &repo,
                    &pipelines,
                    true,
                    true,
                    snapshot,
                    None,
                    &BTreeSet::new(),
                    true,
                    None,
                    None,
                ))
            };
            let boards: [(&str, &dyn Fn(Waiting) -> Snapshot); 3] =
                [("busy", &busy), ("short", &short), ("empty", &empty)];
            for (board, snapshot) in boards {
                let quiet = draw(&snapshot(Waiting::default()));
                let changed = draw(&snapshot(waiting()));
                assert!(!quiet.contains("config changed"), "{board}:\n{quiet}");
                assert!(!changed.contains("t.yml"), "{board}:\n{changed}");
                // Outside the tab a short busy board is not padded to the
                // pane, so the line adds its row there; it still fits.
                match (board, hosted) {
                    ("short", false) => assert!(
                        changed.lines().count() < 30,
                        "{board}, hosted {hosted}:\n{changed}"
                    ),
                    _ => assert_eq!(
                        changed.lines().count(),
                        quiet.lines().count(),
                        "{board}, hosted {hosted}:\n{quiet}\n{changed}"
                    ),
                }
                // The box's borders taken off, so a row reads the same in
                // and out of the tab.
                let rows: Vec<&str> = changed
                    .lines()
                    .map(|row| row.trim_matches(|c| c == '│' || c == ' '))
                    .collect();
                let at = rows
                    .iter()
                    .position(|row| *row == "config changed: pipelines updated")
                    .unwrap_or_else(|| panic!("{board}, hosted {hosted}:\n{changed}"));
                assert_eq!(rows[at - 1], "", "{board}, hosted {hosted}:\n{changed}");
                let under = match hosted {
                    true => "╰",
                    false => "[enter] stop dispatching",
                };
                assert!(
                    rows[at + 1].starts_with(under),
                    "{board}, hosted {hosted}:\n{changed}"
                );
            }
        }
    }

    /// Inside the dispatch tab the busy board, a short one and the empty one
    /// all end on the tip, under a blank row, as the box's last row:
    /// `tip:` and the sentence in grey teal, the section label and its ` · `
    /// in dim grey between them. The frame keeps the row count it had
    /// without the tip, so the tab strip stays on screen. While a reload has
    /// something to load the notice takes the row and no tip is drawn, the
    /// frame the same height again. A board printed on its own draws no tip.
    /// Fails before the change: no board drew the tip at all.
    #[test]
    fn the_dispatch_tab_ends_on_the_tip_unless_the_notice_is_up() {
        let (repo, _root_guard) = fixture("board-tip-row");
        let pipelines = Pipelines::builtin();
        let _terminal = crate::screen::test_terminal((100, 30));
        let tip = crate::tips::Tip::drawn(Some("queue"), "a tip drawn for the test.");
        let busy = |waiting: Waiting| Snapshot {
            holder: Some(4242),
            waiting,
            ..full_board()
        };
        let short = |waiting: Waiting| {
            let mut snapshot = busy(waiting);
            snapshot.rows.truncate(1);
            snapshot
        };
        let empty = |waiting: Waiting| Snapshot {
            holder: Some(4242),
            waiting,
            ..Snapshot::empty()
        };
        let changed = || Waiting {
            pipelines: vec!["t.yml".to_string()],
            keys: Vec::new(),
        };
        let draw = |snapshot: &Snapshot, tip: Option<crate::tips::Tip<'_>>| {
            paint(
                &repo,
                &pipelines,
                true,
                true,
                snapshot,
                None,
                &BTreeSet::new(),
                true,
                None,
                tip,
            )
        };
        let boards: [(&str, &dyn Fn(Waiting) -> Snapshot); 3] =
            [("busy", &busy), ("short", &short), ("empty", &empty)];
        for (board, snapshot) in boards {
            let alone = strip(&draw(&snapshot(Waiting::default()), Some(tip)));
            assert!(!alone.contains("tip: "), "{board}, on its own:\n{alone}");

            let _hosting = crate::screen::shell::Hosting::open(crate::screen::shell::Tab::Dispatch);
            let without = strip(&draw(&snapshot(Waiting::default()), None));
            let raw = draw(&snapshot(Waiting::default()), Some(tip));
            assert!(
                raw.contains(&format!(
                    "\x1b[38;5;109mtip: {RESET}{DIM}queue · {RESET}\x1b[38;5;109m\
                     a tip drawn for the test.{RESET}"
                )),
                "{board}:\n{raw}"
            );
            let with = strip(&raw);
            assert_eq!(
                with.lines().count(),
                without.lines().count(),
                "{board}:\n{without}\n{with}"
            );
            let rows: Vec<&str> = with.lines().collect();
            let bottom = rows.iter().position(|row| row.starts_with('╰')).unwrap();
            assert!(
                rows[bottom - 1].starts_with("│ tip: queue · a tip drawn for the test. "),
                "{board}:\n{with}"
            );
            assert_eq!(
                rows[bottom - 2].trim_matches(|c| c == '│' || c == ' '),
                "",
                "{board}:\n{with}"
            );

            let notice = strip(&draw(&snapshot(changed()), Some(tip)));
            assert!(!notice.contains("tip: "), "{board}:\n{notice}");
            assert_eq!(
                notice.lines().count(),
                with.lines().count(),
                "{board}:\n{with}\n{notice}"
            );
            let rows: Vec<&str> = notice.lines().collect();
            let bottom = rows.iter().position(|row| row.starts_with('╰')).unwrap();
            assert!(
                rows[bottom - 1].starts_with("│ config changed: pipelines updated "),
                "{board}:\n{notice}"
            );
        }
    }

    /// With `dispatch.tips = false` the hosted dispatch tab draws the frame
    /// it drew without any tip row — no blank row where the tip was, and the
    /// table keeps that row — on the busy board and the empty one, while the
    /// same board with tips on does draw one. Fails before the setting: the
    /// board dealt a tip whatever the config said.
    #[test]
    fn the_dispatch_tab_draws_no_tip_row_with_tips_off() {
        let (mut repo, _root_guard) = fixture("board-tips-off");
        let pipelines = Pipelines::builtin();
        let _terminal = crate::screen::test_terminal((100, 30));
        let _hosting = crate::screen::shell::Hosting::open(crate::screen::shell::Tab::Dispatch);
        let boards = [
            (
                "busy",
                Snapshot {
                    holder: Some(4242),
                    ..full_board()
                },
            ),
            (
                "empty",
                Snapshot {
                    holder: Some(4242),
                    ..Snapshot::empty()
                },
            ),
        ];
        for (board_name, snapshot) in boards {
            let snapshot = Arc::new(snapshot);
            let mut board = Board::for_test();
            repo.config.dispatch.tips = true;
            let with = strip(&board.paint_from(&repo, &pipelines, true, None, true, &snapshot));
            assert!(with.contains("tip: "), "{board_name}:\n{with}");

            repo.config.dispatch.tips = false;
            let mut board = Board::for_test();
            let off = board.paint_from(&repo, &pipelines, true, None, true, &snapshot);
            let name = board.greeting_name(&repo);
            let without = paint(
                &repo,
                &pipelines,
                true,
                board.takes_enter(true),
                &snapshot,
                board.cursor.as_deref(),
                &BTreeSet::new(),
                true,
                name.as_deref(),
                None,
            );
            assert_eq!(off, without, "{board_name}");
            assert!(!strip(&off).contains("tip: "), "{board_name}");
        }
    }

    /// In a pane too short for the whole table, the tip's row comes out of
    /// the rows the table shares with the task panel: the table window shows
    /// one row fewer, the slots and jobs rows and the key line keep their
    /// places, and the frame is no taller, so the tab strip above it stays on
    /// screen. Fails before the change: no tip row was drawn, so the window
    /// kept its rows.
    #[test]
    fn the_tip_row_comes_out_of_the_tables_rows_in_a_short_pane() {
        let (repo, _root_guard) = fixture("board-tip-short-pane");
        let pipelines = Pipelines::builtin();
        let _terminal = crate::screen::test_terminal((100, 26));
        let _hosting = crate::screen::shell::Hosting::open(crate::screen::shell::Tab::Dispatch);
        let snapshot = Snapshot {
            holder: Some(4242),
            ..full_board()
        };
        let draw = |tip: Option<crate::tips::Tip<'_>>| {
            strip(&paint(
                &repo,
                &pipelines,
                true,
                true,
                &snapshot,
                Some("cart-empty-state"),
                &BTreeSet::new(),
                true,
                None,
                tip,
            ))
        };
        let without = draw(None);
        let with = draw(Some(crate::tips::Tip::drawn(
            Some("queue"),
            "a tip drawn for the test.",
        )));
        assert_eq!(
            with.lines().count(),
            without.lines().count(),
            "{without}\n{with}"
        );
        // The rule under the table, drawn one row higher.
        let rule = |frame: &str| {
            frame
                .lines()
                .position(|row| row.starts_with("│ ────"))
                .unwrap_or_else(|| panic!("{frame}"))
        };
        assert_eq!(rule(&with), rule(&without) - 1, "{without}\n{with}");
        assert!(with.contains("tasks below"), "{with}");
        assert!(
            with.contains("│ tip: queue · a tip drawn for the test."),
            "{with}"
        );
        assert!(
            with.lines().last().unwrap().contains("[o] task options"),
            "{with}"
        );
    }

    /// A hosted board draws the tip its deck has up, and keeps drawing it
    /// frame after frame until 30 seconds on the deck's clock have passed,
    /// when the next tip takes the row. Fails before the change: the board
    /// had no deck and drew no tip.
    #[test]
    fn a_hosted_board_moves_to_the_next_tip_after_30_seconds() {
        let (repo, _root_guard) = fixture("board-tip-clock");
        let pipelines = Pipelines::builtin();
        let _terminal = crate::screen::test_terminal((120, 30));
        let _hosting = crate::screen::shell::Hosting::open(crate::screen::shell::Tab::Dispatch);
        let mut board = Board::for_test();
        let tips = crate::tips::all();
        let row =
            |tip: crate::tips::Tip<'_>| format!("tip: {} · {}", tip.section.unwrap(), tip.text);
        let phase = Phase::Watching {
            holder: None,
            dispatching: false,
        };
        let tip_row = |board: &mut Board| {
            let frame = strip(&board.frame(&repo, &pipelines, phase).unwrap());
            let rows: Vec<&str> = frame.lines().collect();
            let bottom = rows.iter().position(|row| row.starts_with('╰')).unwrap();
            rows[bottom - 1]
                .trim_matches(|c| c == '│' || c == ' ')
                .to_string()
        };
        assert_eq!(tip_row(&mut board), row(tips[0]));
        assert_eq!(tip_row(&mut board), row(tips[0]));
        board.tips.current(Instant::now() + crate::tips::SHOWN_FOR);
        assert_eq!(tip_row(&mut board), row(tips[1]));
    }

    /// In an 80-column pane the longest tip a `pipeline` label allows, 58
    /// characters, fills the box's last row whole with the one-column margin
    /// kept on both sides, the `·` before it measured as the one column it
    /// takes. Fails if the row grows wider than the length check in
    /// `src/tips.rs` allows for, so the box would cut the tip short, or if
    /// the box pads the row by the `·`'s two bytes rather than its one
    /// column, so its right border would no longer line up.
    #[test]
    fn the_longest_tip_beside_its_label_fits_80_columns() {
        let (repo, _root_guard) = fixture("board-tip-80-columns");
        let pipelines = Pipelines::builtin();
        let _terminal = crate::screen::test_terminal((80, 30));
        let _hosting = crate::screen::shell::Hosting::open(crate::screen::shell::Tab::Dispatch);
        let text = format!("{}.", "a".repeat(57));
        let tip = crate::tips::Tip::drawn(Some("pipeline"), &text);
        let snapshot = Snapshot {
            holder: Some(4242),
            ..full_board()
        };
        let frame = strip(&paint(
            &repo,
            &pipelines,
            true,
            true,
            &snapshot,
            None,
            &BTreeSet::new(),
            true,
            None,
            Some(tip),
        ));
        let rows: Vec<&str> = frame.lines().collect();
        let bottom = rows.iter().position(|row| row.starts_with('╰')).unwrap();
        let row = rows[bottom - 1];
        assert_eq!(row, format!("│ tip: pipeline · {text} │"), "{frame}");
        assert_eq!(row.chars().count(), rows[bottom].chars().count(), "{frame}");
        assert!(rows[bottom].chars().count() <= 80, "{frame}");
    }

    /// The `[u] update config` pair is drawn out of the dim on the busy
    /// board and the empty one, while every other pair on the key line
    /// stays inside it. Fails before the change: the whole line was one dim
    /// run, the pair with it.
    #[test]
    fn the_update_pair_alone_is_drawn_out_of_the_dim() {
        let (repo, _root_guard) = fixture("key-hint-update-lit");
        let pipelines = Pipelines::builtin();
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::status::testutil::edit_a_pipeline_since_start(&repo);
        let watching = Phase::Watching {
            holder: Some(4242),
            dispatching: false,
        };
        let lit = format!("{RESET}[u] update config{DIM}");
        let mut board = Board::for_test();
        let empty = board.frame(&repo, &pipelines, watching).unwrap();
        assert!(
            empty.contains(&format!(
                "{DIM} [enter] start dispatching{GUTTER}{lit}{RESET}"
            )),
            "{empty:?}"
        );
        add_to(&repo, "login", &[], Some("implement"), Some("login"));
        let busy = board.frame(&repo, &pipelines, watching).unwrap();
        assert!(
            busy.contains(&format!(
                "{DIM} [enter] start dispatching{GUTTER}[o] task options{GUTTER}\
                 [c] collapse all{GUTTER}[d] hide details{GUTTER}{lit}{RESET}"
            )),
            "{busy:?}"
        );
    }

    /// `paused` means the stage and nothing else now: a lane's own status —
    /// `Working`, or merely `Done`/settled with no report yet — never reads
    /// as `paused` on its own any more. Both draw `Running`, exactly as a
    /// task on a live step always has, because `live_lane` is present either
    /// way; only `LaneStatus::Blocked` (see the sibling test below) and the
    /// task's own stage move the state off `Running`.
    #[test]
    fn a_settled_lane_with_no_report_still_reads_as_running() {
        let (repo, _root_guard) = fixture("waiting-but-working");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());

        let mut working = lane("login · implement", &repo.root);
        working.status = crate::mux::LaneStatus::Working;
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[working],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(matches!(row.state, State::Running), "{}", row.next);

        let mut settled = lane("login · implement", &repo.root);
        settled.status = crate::mux::LaneStatus::Done;
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[settled],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(
            matches!(row.state, State::Running),
            "settled-but-unreported is no longer a source of `paused`: {}",
            row.next
        );
    }

    /// A claude lane whose launch found its folder untrusted sits on Claude's
    /// trust dialog, so its prompt row names the folder from `~` and the
    /// button to press. Without that finding the row keeps the plain line.
    #[test]
    fn a_blocked_lane_with_an_untrusted_folder_names_it() {
        let (repo, _root_guard) = fixture("blocked-lane-names-untrusted");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let folder = crate::platform::home_dir()
            .unwrap()
            .join(".spoolway/shop/worktrees/login");
        let record = serde_json::json!({
            "login · implement": {
                "started_at": 1,
                "last_progress": 1,
                "output_hash": 0,
                "untrusted": folder,
            }
        });
        std::fs::write(repo.lanes_file(), record.to_string()).unwrap();

        let mut prompting = lane("login · implement", &repo.root);
        prompting.status = crate::mux::LaneStatus::Blocked;
        let draw = |lanes: &[crate::mux::Lane]| {
            let rows = build_rows(
                &repo,
                &tasks,
                &pipelines,
                &graph,
                lanes,
                &Default::default(),
                None,
            )
            .unwrap();
            rows.into_iter().find(|r| r.id == "login").unwrap()
        };
        let row = draw(std::slice::from_ref(&prompting));
        assert!(matches!(row.state, State::Prompt), "{}", row.next);
        assert_eq!(
            row.next,
            "trust ~/.spoolway/shop/worktrees/login: press Yes in pane `login · implement`"
        );

        write_lane_records(&repo, &[("login · implement", 1, false)]);
        let row = draw(std::slice::from_ref(&prompting));
        assert_eq!(row.next, "press a key in pane `login · implement`");
    }

    /// The one live source of a lane-level stop the board still draws: herdr
    /// reading a permission prompt off the pane, this frame, with nothing
    /// remembered from the last one.
    #[test]
    fn a_blocked_lane_reads_as_prompt_live_and_never_sticky() {
        let (repo, _root_guard) = fixture("blocked-lane-reads-prompt");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());

        let mut prompting = lane("login · implement", &repo.root);
        prompting.status = crate::mux::LaneStatus::Blocked;
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[prompting],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(matches!(row.state, State::Prompt), "{}", row.next);
        assert_eq!(row.next, "press a key in pane `login · implement`");
        assert!(!row.resumable);

        // The very next frame, with the modal answered: nothing sticky left
        // to un-mark, the row is just `Running` again.
        let mut answered = lane("login · implement", &repo.root);
        answered.status = crate::mux::LaneStatus::Working;
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[answered],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(matches!(row.state, State::Running), "{}", row.next);
    }

    /// A settled lane whose record in `lanes.json` holds an unanswered
    /// reminder reads `Silent`, with or without a model turn on it. The same
    /// lane reads `Running` with no record, with its reminder answered, the
    /// moment herdr sees it working again — before any pass has rewritten
    /// the record — and while herdr cannot tell. A stopped board finishes it
    /// like any other settled lane.
    #[test]
    fn a_lane_with_an_unanswered_reminder_reads_silent() {
        let (repo, _root_guard) = fixture("silent-lane");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let now = jiff::Timestamp::now().as_second();
        let record = |unanswered: bool, last_model_turn: Option<i64>| {
            let mut fields = serde_json::json!({
                "started_at": now - 7200,
                "last_progress": now - 600,
                "output_hash": 0,
                "reminder_unanswered": unanswered,
            });
            if let Some(turn) = last_model_turn {
                fields["last_model_turn"] = turn.into();
            }
            let records = serde_json::json!({ "login · implement": fields });
            std::fs::write(repo.lanes_file(), records.to_string()).unwrap();
        };
        let state = |status: crate::mux::LaneStatus| {
            let mut l = lane("login · implement", &repo.root);
            l.status = status;
            let rows = build_rows(
                &repo,
                &tasks,
                &pipelines,
                &graph,
                &[l],
                &Default::default(),
                None,
            )
            .unwrap();
            rows.into_iter().find(|r| r.id == "login").unwrap()
        };
        let idle = crate::mux::LaneStatus::Idle;

        // No record at all: a lane never reminded.
        assert!(matches!(state(idle).state, State::Running));

        record(true, Some(now - 1860));
        assert!(matches!(state(idle).state, State::Silent));

        // No model turn on the record: still silent, the reminder being
        // what makes it so.
        record(true, None);
        assert!(matches!(state(idle).state, State::Silent));

        // Back at work: the record still says silent, herdr does not.
        record(true, Some(now - 1860));
        assert!(matches!(
            state(crate::mux::LaneStatus::Working).state,
            State::Running
        ));

        // herdr cannot tell: the lane may be at work, and the flag is one
        // the dispatcher has stopped refreshing.
        assert!(matches!(
            state(crate::mux::LaneStatus::Unknown).state,
            State::Running
        ));

        // Answered: the pass has cleared the flag.
        record(false, Some(now - 5));
        assert!(matches!(state(idle).state, State::Running));

        record(true, Some(now - 1860));
        let mut rows = vec![state(idle)];
        let mut l = lane("login · implement", &repo.root);
        l.status = idle;
        finish_settled(&repo, &tasks, &mut rows, &[l], &mut BTreeMap::new());
        assert!(matches!(rows[0].state, State::Finished));
    }

    /// A `lanes.json` that does not parse draws the row as `Running` and
    /// leaves the file and the problem log alone. The board reads it every
    /// frame, so the dispatcher's own loader, which keeps a `.bad` copy and
    /// logs it, appended the same line once a second while the board stayed
    /// open.
    #[test]
    fn a_corrupt_lane_records_file_is_read_quietly_by_the_board() {
        let (repo, _root_guard) = fixture("corrupt-lane-records");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        std::fs::write(repo.lanes_file(), "{ not json").unwrap();
        let mut l = lane("login · implement", &repo.root);
        l.status = crate::mux::LaneStatus::Idle;

        for _ in 0..2 {
            let rows = build_rows(
                &repo,
                &tasks,
                &pipelines,
                &graph,
                &[l.clone()],
                &Default::default(),
                None,
            )
            .unwrap();
            let row = rows.iter().find(|r| r.id == "login").unwrap();
            assert!(matches!(row.state, State::Running), "{}", row.state.word());
        }
        assert!(!repo.lanes_file().with_extension("json.bad").exists());
        assert!(!crate::problem_log::path(&repo).exists());
    }

    /// A task whose only lane for its current step is one the dispatcher has
    /// marked `kept` — over, with its pane left open and idle — reads
    /// `Queued`, because nothing is running for it. The same task reads
    /// `Running` once a new lane for that step has a record with `kept`
    /// false.
    #[test]
    fn a_task_whose_only_lane_for_its_step_is_kept_reads_queued_not_running() {
        let (repo, _root_guard) = fixture("kept-lane-queued");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let now = jiff::Timestamp::now().as_second();
        let write_record = |kept: bool| {
            let records = serde_json::json!({ "login · implement": {
                "started_at": now - 7200,
                "last_progress": now - 600,
                "output_hash": 0,
                "kept": kept,
            }});
            std::fs::write(repo.lanes_file(), records.to_string()).unwrap();
        };
        let state = || {
            let mut l = lane("login · implement", &repo.root);
            l.status = crate::mux::LaneStatus::Idle;
            let rows = build_rows(
                &repo,
                &tasks,
                &pipelines,
                &graph,
                &[l],
                &Default::default(),
                None,
            )
            .unwrap();
            rows.into_iter().find(|r| r.id == "login").unwrap()
        };

        write_record(true);
        let row = state();
        assert!(matches!(row.state, State::Queued), "{}", row.state.word());

        write_record(false);
        let row = state();
        assert!(matches!(row.state, State::Running), "{}", row.state.word());
    }

    /// Writes a `lanes.json` holding one record for `name`, `kept` as given.
    fn write_kept_record(repo: &Repo, name: &str, kept: bool) {
        let now = jiff::Timestamp::now().as_second();
        let records = serde_json::json!({ name: {
            "started_at": now - 7200,
            "last_progress": now - 600,
            "output_hash": 0,
            "kept": kept,
        }});
        std::fs::write(repo.lanes_file(), records.to_string()).unwrap();
    }

    /// The footer reads the dispatcher's own count, and the dispatcher leaves
    /// a kept lane out of it. Counted here, a held task whose old lane is
    /// still open would show a busy profile with nothing running.
    #[test]
    fn a_kept_lane_on_the_tasks_own_step_takes_no_footer_slot() {
        let (repo, _root_guard) = fixture("slots-kept-own-step");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let tasks = repo.tasks().unwrap();
        let mut l = lane("login · implement", &repo.root);
        l.status = crate::mux::LaneStatus::Idle;

        write_kept_record(&repo, "login · implement", false);
        let used = slots_used(&repo, &tasks, &pipelines, &[l.clone()]);
        assert_eq!(used.agents.get("pi").copied(), Some(1), "{used:#?}");

        write_kept_record(&repo, "login · implement", true);
        let used = slots_used(&repo, &tasks, &pipelines, &[l]);
        assert!(used.agents.is_empty(), "{used:#?}");
    }

    /// With no dispatcher up, a settled lane on the task's step turns its row
    /// to `Finished`. A kept lane is not this visit's lane, so the row the
    /// board read as `Queued` stays `Queued` and is not counted as working.
    #[test]
    fn a_kept_lane_does_not_finish_a_queued_row() {
        let (repo, _root_guard) = fixture("finish-kept-lane");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let mut l = lane("login · implement", &repo.root);
        l.status = crate::mux::LaneStatus::Idle;
        write_kept_record(&repo, "login · implement", true);

        let mut rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[l.clone()],
            &Default::default(),
            None,
        )
        .unwrap();
        let working = finish_settled(&repo, &tasks, &mut rows, &[l], &mut BTreeMap::new());
        assert!(
            matches!(rows[0].state, State::Queued),
            "{}",
            rows[0].state.word()
        );
        assert_eq!(working, 0);
    }

    /// `pause` and the stop popup interrupt the lanes this returns. A kept
    /// lane is idle, and the board shows its task as queued, so it must not
    /// be named as an agent turn to interrupt.
    #[test]
    fn a_kept_lane_is_not_a_live_agent_lane() {
        let (repo, _root_guard) = fixture("live-agent-kept");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let tasks = repo.tasks().unwrap();
        let mut l = lane("login · implement", &repo.root);
        l.status = crate::mux::LaneStatus::Idle;

        write_kept_record(&repo, "login · implement", false);
        let live = live_agent_lane_tasks(&repo, &tasks, &pipelines, &[l.clone()]);
        assert_eq!(live, vec![0]);

        write_kept_record(&repo, "login · implement", true);
        let live = live_agent_lane_tasks(&repo, &tasks, &pipelines, &[l]);
        assert!(live.is_empty(), "{live:?}");
    }

    /// With no dispatcher up, a lane still in its turn counts — `Working`, a
    /// `Blocked` prompt and an `Unknown` alike — and one that has settled,
    /// `Done` or `Idle`, reads `✓ finished` with what moves it on.
    #[test]
    fn a_stopped_board_counts_working_lanes_and_finishes_settled_ones() {
        let (repo, _root_guard) = fixture("stopped-board-lanes");
        let pipelines = Pipelines::builtin();
        let statuses = [
            ("working", crate::mux::LaneStatus::Working),
            ("prompting", crate::mux::LaneStatus::Blocked),
            ("unknown", crate::mux::LaneStatus::Unknown),
            ("done", crate::mux::LaneStatus::Done),
            ("idle", crate::mux::LaneStatus::Idle),
        ];
        let mut lanes = Vec::new();
        for (id, status) in statuses {
            add_to(&repo, id, &[], Some("implement"), Some(id));
            let mut l = lane(&format!("{id} · implement"), &repo.root);
            l.status = status;
            lanes.push(l);
        }

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let mut rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &lanes,
            &Default::default(),
            None,
        )
        .unwrap();
        let mut frozen = BTreeMap::new();
        let working = finish_settled(&repo, &tasks, &mut rows, &lanes, &mut frozen);

        assert_eq!(working, 3);
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();
        assert!(matches!(row("working").state, State::Running));
        assert!(matches!(row("prompting").state, State::Prompt));
        assert!(matches!(row("unknown").state, State::Running));
        for id in ["done", "idle"] {
            assert!(matches!(row(id).state, State::Finished), "{id}");
            assert_eq!(row(id).next, "moves on when dispatching starts");
        }
    }

    /// A routine copy's lane is named for its routine, so a stopped board
    /// finds a settled copy's lane by that name and reads it finished. A
    /// name built from the row's numbered id would match no lane and leave
    /// the copy reading `Running`.
    #[test]
    fn a_stopped_board_finishes_a_settled_routine_copy() {
        let (repo, _root_guard) = fixture("stopped-board-routine");
        let pipelines = Pipelines::builtin();
        add(&repo, "release-6", &[], Some("implement"));
        let mut task = repo.task("release-6").unwrap();
        task.front.routine = Some("release".into());
        task.save().unwrap();
        let mut settled = lane("release · implement", &repo.root);
        settled.status = crate::mux::LaneStatus::Done;
        let lanes = [settled];

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let mut rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &lanes,
            &Default::default(),
            None,
        )
        .unwrap();
        let working = finish_settled(&repo, &tasks, &mut rows, &lanes, &mut BTreeMap::new());

        assert_eq!(working, 0);
        assert!(
            matches!(rows[0].state, State::Finished),
            "{}",
            rows[0].state.word()
        );
    }

    /// A finished step's TIME is the figure the board read the first frame
    /// it saw it finished, however long it then sits there — and it counts
    /// live again the moment the lane goes back to work.
    #[test]
    fn a_finished_steps_clock_stops_where_the_board_first_saw_it_settle() {
        let (repo, _root_guard) = fixture("stopped-board-clock");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let mut task = repo.task("login").unwrap();
        task.front.launched_at = Some(jiff::Timestamp::now().as_second() - 90);
        task.save().unwrap();

        let mut settled = lane("login · implement", &repo.root);
        settled.status = crate::mux::LaneStatus::Done;
        let lanes = [settled];
        let mut frozen = BTreeMap::new();
        let frame = |frozen: &mut BTreeMap<String, Option<i64>>, lanes: &[crate::mux::Lane]| {
            let tasks = repo.tasks().unwrap();
            let graph = Graph::build(&tasks, &repo.archive_dir());
            let mut rows = build_rows(
                &repo,
                &tasks,
                &pipelines,
                &graph,
                lanes,
                &Default::default(),
                None,
            )
            .unwrap();
            let working = finish_settled(&repo, &tasks, &mut rows, lanes, frozen);
            (working, rows.into_iter().find(|r| r.id == "login").unwrap())
        };

        let (working, first) = frame(&mut frozen, &lanes);
        assert_eq!(working, 0);
        let stopped_at = first.lane_time.unwrap();
        assert!((90..95).contains(&stopped_at), "{stopped_at}");

        // Later frames: the launch now reads ten minutes back, which a live
        // clock would count from. The finished row keeps its first figure.
        let mut task = repo.task("login").unwrap();
        task.front.launched_at = Some(jiff::Timestamp::now().as_second() - 600);
        task.save().unwrap();
        let (_, later) = frame(&mut frozen, &lanes);
        assert!(matches!(later.state, State::Finished));
        assert_eq!(later.lane_time, Some(stopped_at));

        // Back to work: counted, `Running`, on its own live clock, and the
        // frozen figure forgotten.
        let mut busy = lanes[0].clone();
        busy.status = crate::mux::LaneStatus::Working;
        let (working, again) = frame(&mut frozen, &[busy]);
        assert_eq!(working, 1);
        assert!(matches!(again.state, State::Running));
        assert!(again.lane_time.unwrap() >= 600);
        assert!(frozen.is_empty());
    }

    /// A command step counts while its run is in flight and reads finished
    /// once the run has written its exit code — the row `build_rows` alone
    /// draws `queued`, since nothing running backs it any more.
    #[test]
    fn a_stopped_board_counts_a_running_command_and_finishes_an_exited_one() {
        let (repo, _root_guard) = fixture("stopped-board-command");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("handover"));

        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        let dir = runs.log_path(&key).parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{key}.pid")),
            std::process::id().to_string(),
        )
        .unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let mut frozen = BTreeMap::new();
        let mut rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        assert_eq!(
            finish_settled(&repo, &tasks, &mut rows, &[], &mut frozen),
            1
        );
        assert!(matches!(rows[0].state, State::Running));

        std::fs::write(dir.join(format!("{key}.exit")), "0").unwrap();
        let mut rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        assert!(matches!(rows[0].state, State::Queued), "the premise");
        assert_eq!(
            finish_settled(&repo, &tasks, &mut rows, &[], &mut frozen),
            0
        );
        assert!(matches!(rows[0].state, State::Finished));
        assert_eq!(rows[0].next, "moves on when dispatching starts");
        assert!(rows[0].lane_time.is_some(), "an exited run keeps its time");
    }

    /// A stopped header counts the steps still working, singular for one and
    /// left out at none; a running one reads exactly as it did.
    #[test]
    fn a_stopped_header_counts_the_steps_still_finishing() {
        let stopped = Phase::Watching {
            holder: None,
            dispatching: false,
        };
        let header = |finishing| header_cells(stopped, finishing, "v1".to_string()).join(" · ");
        assert_eq!(header(Some(0)), "dispatcher stopped · v1");
        assert_eq!(
            header(Some(1)),
            "dispatcher stopped · 1 step finishing · v1"
        );
        assert_eq!(
            header(Some(3)),
            "dispatcher stopped · 3 steps finishing · v1"
        );

        let running = Phase::Watching {
            holder: Some(1234),
            dispatching: true,
        };
        assert_eq!(
            header_cells(running, None, "v1".to_string()).join(" · "),
            "dispatcher running · pid 1234 · v1"
        );
    }

    /// A routine firing waiting on its `open` hook has no task file yet, but
    /// the queue shows it: one `opening ticket` row, for as long as the hook
    /// runs, and none for an id that is already a queued task.
    #[test]
    fn a_routine_waiting_on_its_open_hook_reads_opening_ticket() {
        let (repo, _root_guard) = fixture("opening-row");
        add(&repo, "queued-one", &[], Some(crate::pipeline::QUEUED));
        let runs = crate::command_step::Runs::new(&repo.tracking_dir());
        for id in ["nite-1", "queued-one"] {
            let key = crate::command_step::Runs::key("open", id);
            runs.start(&key, "sleep 60", &repo.root, &Default::default())
                .unwrap();
        }

        let rows = rows(&repo, &Pipelines::builtin()).unwrap();
        for id in ["nite-1", "queued-one"] {
            runs.stop(&crate::command_step::Runs::key("open", id));
        }

        let opening: Vec<_> = rows
            .iter()
            .filter(|row| row.next.contains("opening ticket"))
            .collect();
        assert_eq!(
            opening.len(),
            1,
            "{:?}",
            rows.iter().map(|r| &r.id).collect::<Vec<_>>()
        );
        assert_eq!(opening[0].id, "nite-1");
        assert!(matches!(opening[0].state, State::Queued));
        assert!(
            opening[0].next.contains("(stopped at 1m)"),
            "{}",
            opening[0].next
        );
    }

    /// A task whose worktree is being cut beside the dispatcher's pass reads
    /// `cutting worktree`, not the line of a task waiting for a slot, and a
    /// task with no cut running keeps the line it had.
    #[test]
    fn a_task_whose_worktree_is_being_cut_reads_cutting_worktree() {
        let (repo, _root_guard) = fixture("cutting-row");
        add(&repo, "cutting-one", &[], Some("implement"));
        add(&repo, "idle-one", &["cutting-one"], Some("implement"));
        // An agent step's task stays on `queued` while its worktree is cut.
        add_to(&repo, "cutting-queued", &[], None, Some("other"));
        let runs = crate::command_step::Runs::new(&repo.cuts_dir());
        for id in ["cutting-one", "cutting-queued"] {
            runs.start(
                &crate::command_step::Runs::key("cut", id),
                "sleep 60",
                &repo.root,
                &Default::default(),
            )
            .unwrap();
        }

        let rows = rows(&repo, &Pipelines::builtin()).unwrap();
        for id in ["cutting-one", "cutting-queued"] {
            runs.stop(&crate::command_step::Runs::key("cut", id));
        }

        let next = |id: &str| rows.iter().find(|r| r.id == id).unwrap().next.clone();
        assert!(
            next("cutting-queued").starts_with("cutting worktree"),
            "{}",
            next("cutting-queued")
        );
        assert!(
            next("cutting-one").starts_with("cutting worktree"),
            "{}",
            next("cutting-one")
        );
        assert!(
            !next("idle-one").contains("cutting worktree"),
            "{}",
            next("idle-one")
        );
    }

    /// Unqueuing a task whose worktree is being cut ends the cut: the hook and
    /// everything it started stop, and no checkout or branch is left for the
    /// task's next queue to trip over. An agent step's task is `queued` for
    /// its whole cut, so this is the road a person takes when `cutting
    /// worktree` sits there.
    #[test]
    fn unqueuing_a_task_mid_cut_stops_the_hook_and_leaves_no_checkout() {
        use std::os::unix::fs::PermissionsExt;
        let (repo, _root_guard) = fixture("unqueue-mid-cut");
        add(&repo, "solo", &[], None);
        let child = repo.root.join("child.pid");
        let hook = repo.root.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\nsleep 300 & echo $! >'{}'; wait\n",
                child.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = repo.worktree_root().join("task-solo");
        let began = crate::cut::begin(&repo, "solo", &path, "task/solo", "group/demo");
        assert!(
            began
                .unwrap_err()
                .downcast_ref::<crate::cut::CutPending>()
                .is_some()
        );
        assert!(crate::cut::running(&repo, "solo").is_some());

        let outcome = unqueue_task(&repo, "solo").unwrap();

        assert!(matches!(outcome, Unqueued::Drafted(_)));
        assert_eq!(crate::cut::running(&repo, "solo"), None);
        let child: u32 = std::fs::read_to_string(&child)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(!crate::headless::alive(child), "the hook's child lived on");
        assert!(!path.exists(), "the half checkout was left standing");
        assert!(
            repo.git(&["rev-parse", "--verify", "--quiet", "task/solo"])
                .is_err(),
            "the branch the cut made was left behind"
        );
    }

    /// A task held by a lifecycle hook that is still running reads the hook,
    /// how long it has run and its limit, in place of the line that said it
    /// was waiting for a worker slot: the hook is what the task waits on.
    #[test]
    fn a_running_hook_is_named_on_the_queued_row() {
        let (repo, _root_guard) = fixture("hook-row");
        let pipelines = Pipelines::builtin();
        add(&repo, "other", &[], Some(crate::pipeline::QUEUED));
        let runs = crate::command_step::Runs::new(&repo.tracking_dir());
        let key = crate::command_step::Runs::key(crate::pipeline::STARTED, "other");
        runs.start(&key, "sleep 60", &repo.root, &Default::default())
            .unwrap();

        // Backdated through the pid file's timestamp, which is what the row
        // reads, so the figure does not depend on how long the test took.
        std::fs::File::options()
            .write(true)
            .open(repo.tracking_dir().join(format!("{key}.pid")))
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(150))
            .unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        runs.stop(&key);

        let row = rows.iter().find(|r| r.id == "other").unwrap();
        assert!(matches!(row.state, State::Queued));
        assert!(
            row.next
                .contains("`started` hook running 2m (stopped at 10m)"),
            "{}",
            row.next
        );
    }

    /// A dependency whose id happens to contain one of the words the state
    /// used to be sniffed out of is still an ordinary dependency.
    ///
    /// The `queued` state was once decided by substring-matching the
    /// rendered note: `contains("cycle")` over `waiting on: park-lifecycle`
    /// is true, so a task waiting on a perfectly healthy dependency was
    /// drawn in red as one caught in a dependency cycle. Nothing is read
    /// back out of the note now — a task on `queued` reads `queued` — and
    /// this holds that line against the id that first broke it.
    #[test]
    fn a_dependency_named_for_a_lifecycle_is_not_a_dependency_cycle() {
        let (repo, _root_guard) = fixture("cycle-in-the-name");
        let pipelines = Pipelines::builtin();
        add(&repo, "park-lifecycle", &[], Some(crate::pipeline::QUEUED));
        add(
            &repo,
            "paused-board",
            &["park-lifecycle"],
            Some(crate::pipeline::QUEUED),
        );

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();

        let row = rows.iter().find(|r| r.id == "paused-board").unwrap();
        assert!(
            matches!(row.state, State::Queued),
            "an unmet dependency is `queued`: {}",
            row.next
        );
        assert!(
            row.next.contains("waiting on: park-lifecycle"),
            "{}",
            row.next
        );
    }

    /// A wait that can never end is still a wait, and reads like one.
    ///
    /// `search-facets` depends on a task parked on `blocked`, so nothing
    /// will ever make it ready — the shape the board used to draw apart, in
    /// red, as `unreachable`. The dispatcher never told the two apart:
    /// `graph.ready()` passes over any task whose dependencies have not all
    /// finished, so a dead wait sits on `queued` exactly as an ordinary one
    /// does, and the NEXT column names the direct dependency rather than
    /// diagnosing it as stranded.
    #[test]
    fn a_dependency_that_can_never_arrive_still_reads_queued() {
        let (repo, _root_guard) = fixture("dead-dependency");
        let pipelines = Pipelines::builtin();
        add(&repo, "search-typo", &[], Some(crate::pipeline::BLOCKED));
        add(
            &repo,
            "search-facets",
            &["search-typo"],
            Some(crate::pipeline::QUEUED),
        );

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        // The premise: the dependency really is stuck — nothing will ever
        // ready it. The board draws `search-facets` `queued` anyway.
        assert!(!graph.ready("search-facets"));

        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "search-facets").unwrap();
        assert!(matches!(row.state, State::Queued), "{}", row.next);
        assert_eq!(row.state.word(), "○ queued");
        assert_eq!(row.next, "waiting on: search-typo");
    }

    /// A task the dispatcher is booting reads `◌ starting` on the step its
    /// boot mark names, with that step's next hop in NEXT — though the task
    /// file still says `queued`.
    #[test]
    fn a_claimed_task_reads_starting_on_its_claimed_step() {
        let (repo, _root_guard) = fixture("claimed-starting");
        let pipelines = Pipelines::builtin();
        add_to(
            &repo,
            "login",
            &[],
            Some(crate::pipeline::QUEUED),
            Some("login"),
        );
        add_to(
            &repo,
            "profile",
            &[],
            Some(crate::pipeline::QUEUED),
            Some("profile"),
        );
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        let mut claims = crate::claim::Claims::new(&repo);
        claims.claim("login", "implement");

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();

        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(matches!(row.state, State::Starting), "{}", row.next);
        assert_eq!(row.state.word(), "◌ starting");
        assert_eq!(row.stage, "implement");
        let pipeline = pipelines.get("default").unwrap();
        let hop = pipeline.next_running_step("implement").unwrap();
        assert_eq!(row.next, format!("→ {hop}"));
        let other = rows.iter().find(|r| r.id == "profile").unwrap();
        assert!(matches!(other.state, State::Queued), "{}", other.next);

        // The boot returned: the mark is gone and the row reads as before.
        claims.release("login");
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(matches!(row.state, State::Queued), "{}", row.next);
        assert_eq!(row.stage, crate::pipeline::QUEUED);
    }

    /// A dispatcher holding the lock turns the spool even when every row is
    /// queued; with none up it turns only while steps are still finishing.
    #[test]
    fn the_spool_turns_whenever_a_dispatcher_holds_the_lock() {
        let (repo, _root_guard) = fixture("spool-idle-holder");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some(crate::pipeline::QUEUED));
        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        assert!(matches!(rows[0].state, State::Queued));

        assert!(spool_turns(Some(42), None));
        assert!(!spool_turns(None, Some(0)));
        assert!(spool_turns(None, Some(2)));
    }

    /// An empty board draws the lockup frame `paint` hands it, so a turned
    /// frame reaches the screen and a held one stays on frame 0.
    #[test]
    fn an_empty_board_draws_the_frame_it_is_handed() {
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };
        let board = |frame| {
            paint_empty(
                "",
                None,
                96,
                watching,
                true,
                &Waiting::default(),
                None,
                None,
                &[],
                frame,
            )
        };
        let held = board(0);
        assert!(held.contains(view::LOCKUP[0][1]), "{held}");
        assert!(!held.contains(view::LOCKUP[1][1]), "{held}");
        let turned = board(1);
        assert!(turned.contains(view::LOCKUP[1][1]), "{turned}");
        assert!(!turned.contains(view::LOCKUP[0][1]), "{turned}");
    }

    /// A mark with no live dispatcher behind the lock is one a killed
    /// dispatcher left: the row reads `queued`, never `starting`.
    #[test]
    fn a_boot_mark_with_no_live_dispatcher_is_ignored() {
        let (repo, _root_guard) = fixture("claimed-stale");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some(crate::pipeline::QUEUED));
        let mut claims = crate::claim::Claims::new(&repo);
        claims.claim("login", "implement");

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(matches!(row.state, State::Queued), "{}", row.next);
        assert_eq!(row.stage, crate::pipeline::QUEUED);
    }

    /// A live lane's clock is its own: `now - launched_at`, not whatever the
    /// ledger has banked for a step still in flight.
    #[test]
    fn lane_time_reads_now_minus_launched_at_for_a_live_lane() {
        let (repo, _root_guard) = fixture("lane-time-live");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let mut task = repo.task("login").unwrap();
        task.front.launched_at = Some(jiff::Timestamp::now().as_second() - 90);
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let lanes = [lane("login · implement", &repo.root)];
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &lanes,
            &Default::default(),
            None,
        )
        .unwrap();

        let row = rows.iter().find(|r| r.id == "login").unwrap();
        let secs = row.lane_time.expect("a live lane answers");
        assert!((85..=95).contains(&secs), "{secs}");
    }

    /// A command step's run is a detached process, not a lane, so the
    /// multiplexer's list has nothing to say about it. Read from that list
    /// alone — as this was — a task halfway through a `gate` reads `queued`,
    /// the same word as a task waiting for a worker slot, and a board of
    /// queued rows that never move says the dispatcher has stopped.
    #[test]
    fn a_command_step_reads_as_running_while_its_own_run_is_in_flight() {
        let (repo, _root_guard) = fixture("command-step-running");
        let pipelines = Pipelines::builtin();
        // `handover` is the default pipeline's command step.
        add(&repo, "login", &[], Some("handover"));

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());

        // Nothing started yet: the step is where the task sits, not what it is
        // doing, so this half is what the running half below is measured
        // against.
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(matches!(row.state, State::Queued));

        // The wrapper's own two files as `Runs::start` leaves them: a pid that
        // is alive — this test's own — and no exit code written yet.
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        let dir = runs.log_path(&key).parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{key}.pid")),
            std::process::id().to_string(),
        )
        .unwrap();

        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(matches!(row.state, State::Running));
        // Its own clock, off the pid file, and not the last lane's
        // `launched_at` — which this task never set at all.
        assert!(row.lane_time.is_some(), "a run in flight answers with one");
    }

    /// A running hidden command step reads the bare `● running` in
    /// `queue list`'s table, like an agent lane and a command shown in a
    /// pane, and its run's time is the row's TIME figure. A run not started
    /// and a run that has exited have no time to show.
    #[test]
    fn a_running_hidden_command_step_reads_running_and_times_its_run() {
        let (mut repo, _root_guard) = fixture("command-step-hidden-elapsed");
        let mut pipelines = Pipelines::builtin();
        // The project hides its commands, and `bugfix`'s own step is shown
        // in spite of it: the step's `hide:` is the one that decides.
        repo.config.dispatch.hide_commands = true;
        let bugfix = pipelines.pipelines.get_mut("bugfix").unwrap();
        let shown = bugfix
            .steps
            .iter_mut()
            .find(|s| s.kind() == crate::pipeline::StepKind::Command)
            .unwrap();
        shown.hide = Some(false);
        let shown_step = shown.id.clone();
        // `handover` is the default pipeline's command step.
        // A group apiece, since one group is one chain.
        add_to(&repo, "a-hidden", &[], Some("handover"), Some("group-one"));
        add_to(&repo, "b-agent", &[], Some("implement"), Some("group-two"));
        add_to(
            &repo,
            "c-shown",
            &[],
            Some(&shown_step),
            Some("group-three"),
        );
        let mut task = repo.task("c-shown").unwrap();
        task.front.pipeline = Some("bugfix".to_string());
        task.save().unwrap();
        let mut task = repo.task("b-agent").unwrap();
        task.front.launched_at = Some(jiff::Timestamp::now().as_second() - 90);
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let lanes = [lane("b-agent · implement", &repo.root)];
        let build = || {
            build_rows(
                &repo,
                &tasks,
                &pipelines,
                &graph,
                &lanes,
                &Default::default(),
                None,
            )
            .unwrap()
        };
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        // The wrapper's pid file as `Runs::start` leaves it — a live pid,
        // this test's own — dated `ago` seconds back, which is the start
        // `Runs::elapsed` reads.
        let start = |step: &str, id: &str, ago: u64| {
            let key = crate::command_step::Runs::key(step, id);
            let dir = runs.log_path(&key).parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            let pid = dir.join(format!("{key}.pid"));
            std::fs::write(&pid, std::process::id().to_string()).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&pid)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(ago))
                .unwrap();
            key
        };
        let line = |table: &str, id: &str| {
            table
                .lines()
                .find(|l| l.contains(id))
                .unwrap_or_else(|| panic!("no line for {id}: {table}"))
                .to_string()
        };

        // Not started yet: nothing to time.
        let rows = build();
        let hidden = rows.iter().find(|r| r.id == "a-hidden").unwrap();
        assert!(matches!(hidden.state, State::Queued));
        assert_eq!(hidden.lane_time, None);

        let hidden_key = start("handover", "a-hidden", 3840);
        start(&shown_step, "c-shown", 3840);
        let rows = build();
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();
        assert!(matches!(row("a-hidden").state, State::Running));
        let ran = row("a-hidden").lane_time.expect("a hidden run answers");
        assert!((3840..=3845).contains(&ran), "{ran}");
        for id in ["b-agent", "c-shown"] {
            assert!(matches!(row(id).state, State::Running), "{id}");
        }
        let table = plain_table(&rows);
        for id in ["a-hidden", "b-agent", "c-shown"] {
            assert!(line(&table, id).contains("● running  "), "{table}");
            assert!(!line(&table, id).contains("1h 04m"), "{table}");
        }
        // NEXT starts in one column on every row.
        let next_at = |id: &str| {
            let line = line(&table, id);
            let next = &row(id).next;
            line[..line.find(next.as_str()).unwrap()].chars().count()
        };
        assert_eq!(next_at("a-hidden"), next_at("b-agent"), "{table}");
        assert_eq!(next_at("a-hidden"), next_at("c-shown"), "{table}");

        // Exited: the run is over, so the row no longer reads running.
        runs.record_exit(&hidden_key, 0).unwrap();
        let rows = build();
        let hidden = rows.iter().find(|r| r.id == "a-hidden").unwrap();
        assert!(!matches!(hidden.state, State::Running));
    }

    /// A task held on a `serial:` step reads `○ waiting` and names the task
    /// whose run holds it — on the board and in `queue list`'s plain table,
    /// which both draw these rows — and falls back to an ordinary row the
    /// moment that run is no longer going.
    #[test]
    fn a_task_held_on_a_serial_step_reads_as_waiting_on_the_run_ahead() {
        let (repo, _root_guard) = fixture("command-step-serial");
        let mut pipelines = Pipelines::builtin();
        // `handover` is the default pipeline's command step.
        let default = pipelines.pipelines.get_mut("default").unwrap();
        let step = default
            .steps
            .iter_mut()
            .find(|s| s.id == "handover")
            .unwrap();
        step.serial = true;
        // Different groups, and named so neither's own band line contains
        // the other's id — `table.lines().find(|l| l.contains("b-export"))`
        // below would otherwise match `b-export`'s own group band instead of
        // its row.
        add_to(&repo, "a-login", &[], Some("handover"), Some("group-one"));
        add_to(&repo, "b-export", &[], Some("handover"), Some("group-two"));

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());

        // `a-login`'s run in flight, as `Runs::start` leaves it: a live pid
        // — this test's own — and no exit code yet.
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "a-login");
        let dir = runs.log_path(&key).parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let pid = dir.join(format!("{key}.pid"));
        std::fs::write(&pid, std::process::id().to_string()).unwrap();

        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let login = rows.iter().find(|r| r.id == "a-login").unwrap();
        assert!(matches!(login.state, State::Running));
        let export = rows.iter().find(|r| r.id == "b-export").unwrap();
        assert!(matches!(export.state, State::Waiting), "{}", export.next);
        assert_eq!(export.next, "serial: after a-login");
        let table = plain_table(&rows);
        let line = table.lines().find(|l| l.contains("b-export")).unwrap();
        assert!(line.contains("○ waiting"), "{table}");
        assert!(line.contains("serial: after a-login"), "{table}");

        // The run ahead exited: nothing holds the step any more, and the
        // row reads as any other task a pass is about to start.
        std::fs::write(dir.join(format!("{key}.exit")), "0").unwrap();
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let export = rows.iter().find(|r| r.id == "b-export").unwrap();
        assert!(matches!(export.state, State::Queued), "{}", export.next);
    }

    /// The hold is per step id across the project: a task on `other`, whose
    /// own `handover` is not marked serial, reads as waiting on a run going
    /// on `default`, where the step is marked.
    #[test]
    fn a_task_on_another_pipeline_reads_as_waiting_on_a_serial_run() {
        let (repo, _root_guard) = fixture("command-step-serial-across");
        let mut pipelines = Pipelines::builtin();
        let default = pipelines.pipelines.get_mut("default").unwrap();
        default
            .steps
            .iter_mut()
            .find(|s| s.id == "handover")
            .unwrap()
            .serial = true;
        let mut other = default.clone();
        other.name = "other".to_string();
        other
            .steps
            .iter_mut()
            .find(|s| s.id == "handover")
            .unwrap()
            .serial = false;
        pipelines.pipelines.insert("other".to_string(), other);
        add_to(&repo, "a-login", &[], Some("handover"), Some("group-one"));
        add_to(&repo, "b-export", &[], Some("handover"), Some("group-two"));

        let mut tasks = repo.tasks().unwrap();
        tasks
            .iter_mut()
            .find(|t| t.id() == "b-export")
            .unwrap()
            .front
            .pipeline = Some("other".into());
        let graph = Graph::build(&tasks, &repo.archive_dir());

        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "a-login");
        let dir = runs.log_path(&key).parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{key}.pid")),
            std::process::id().to_string(),
        )
        .unwrap();

        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let export = rows.iter().find(|r| r.id == "b-export").unwrap();
        assert!(matches!(export.state, State::Waiting), "{}", export.next);
        assert_eq!(export.next, "serial: after a-login");
    }

    /// A task fresh off a handoff, with no lane up for it yet, reads
    /// `Running` for the ordinary gap before the dispatcher's next pass
    /// starts one there — the same gap `spoolway report` opens by writing
    /// the new stage the instant a lane's turn ends. Once [`HANDOFF_GRACE`]
    /// has passed with still no lane, the row falls back to reading
    /// `Queued`, honestly. Faked forward by moving the clock in `grace` back
    /// rather than sleeping through it for real.
    #[test]
    fn a_stage_that_just_changed_reads_running_until_the_grace_window_passes() {
        let (repo, _root_guard) = fixture("mid-handoff-grace");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let window = HANDOFF_GRACE;

        // Just arrived: well inside the window, no lane anywhere.
        let mut grace = BTreeMap::new();
        grace.insert("login".to_string(), Instant::now());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            Some(&grace),
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(matches!(row.state, State::Running), "{}", row.next);

        // The same row, the window already spent — still no lane.
        grace.insert(
            "login".to_string(),
            Instant::now() - window - Duration::from_secs(1),
        );
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            Some(&grace),
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(matches!(row.state, State::Queued), "{}", row.next);
    }

    /// `launch_landed` forgives `attempts` the first pass that sees a lane
    /// busy — about two seconds after it started — but the clock is
    /// `launched_at`'s other reading, and it has to survive that forgiveness
    /// for the rest of the step: a `launch_landed` that cleared both, as it
    /// once did, made the board read a dash from the second frame onward.
    #[test]
    fn lane_time_survives_launch_landed() {
        let (repo, _root_guard) = fixture("lane-time-survives-launch-landed");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let mut task = repo.task("login").unwrap();
        task.front.launched_at = Some(jiff::Timestamp::now().as_second() - 90);
        task.front.attempts = 1;
        // What the busy-lane branch in `Dispatcher::pass` does the first pass
        // that sees the lane working: forgive the counter, nothing else.
        assert!(task.launch_landed(), "attempts was set, so this counted");
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let lanes = [lane("login · implement", &repo.root)];
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &lanes,
            &Default::default(),
            None,
        )
        .unwrap();

        let row = rows.iter().find(|r| r.id == "login").unwrap();
        let secs = row
            .lane_time
            .expect("the clock still answers after launch_landed");
        assert!((85..=95).contains(&secs), "{secs}");
    }

    /// Once a lane is not live, TIME is the ledger's own summed `wall_s` at
    /// the step the task is on — every round of it, the same shape as
    /// [`spent_at`] and [`cost_at`].
    #[test]
    fn lane_time_sums_the_ledgers_wall_s_once_the_lane_is_not_live() {
        let entry = |wall_s: i64| {
            let mut entry = banked("login", "implement", "s1", None);
            entry.wall_s = wall_s;
            entry
        };
        assert_eq!(
            lane_time_at(&totals_of(&[entry(30), entry(45)]), "login", "implement"),
            Some(75)
        );
        assert_eq!(
            lane_time_at(&totals_of(&[entry(30)]), "login", "review"),
            None
        );
    }

    /// A paused task's own `stage()` is `paused` — not a step any pipeline
    /// declares, and so not the step its lane actually banked under. TIME
    /// (and OUT and COST beside it) must still read the ledger at the step
    /// named by `parked_from` or `paused_at`, or a paused row would show a
    /// dash for figures the task plainly has — and, worse, a row that
    /// *froze* on the wrong step's total would happen to read as "the same
    /// on every pass" for the wrong reason. See gh-378 / issue #380.
    #[test]
    fn a_paused_rows_time_reads_the_step_it_actually_paused_from() {
        let (repo, _root_guard) = fixture("paused-row-reads-its-own-step");
        let pipelines = Pipelines::builtin();
        add(&repo, "cart-totals", &[], Some("implement"));
        let mut task = repo.task("cart-totals").unwrap();
        task.front.parked_from = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let mut held = banked("cart-totals", "implement", "s1", Some(0.04));
        held.wall_s = 62;
        held.tokens.output = 2_100;
        let ledger = vec![held];

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());

        let ledger = crate::usage::LedgerTotals::from_entries(&ledger);
        let first = build_rows(&repo, &tasks, &pipelines, &graph, &[], &ledger, None).unwrap();
        let row = first.iter().find(|r| r.id == "cart-totals").unwrap();
        assert!(matches!(row.state, State::Paused));
        assert_eq!(row.lane_time, Some(62), "the busy time it already banked");
        assert_eq!(row.out, Some(2_100));
        assert_eq!(row.cost, Some(0.04));

        // A later pass, nothing else banked in the meantime — a paused row
        // is never re-banked while it stays paused, so this reads the same
        // ledger and must draw the same figures.
        let second = build_rows(&repo, &tasks, &pipelines, &graph, &[], &ledger, None).unwrap();
        let row2 = second.iter().find(|r| r.id == "cart-totals").unwrap();
        assert_eq!(
            row2.lane_time, row.lane_time,
            "TIME never moves while paused"
        );
    }

    /// A stopped row names the step the stop came from in STEP, where STATE
    /// already says `paused` or `blocked`. Each task here reaches its stop
    /// the way the real move does, so `arrived_from` holds what `set_stage`
    /// and `set_stage_unbanked` leave there rather than a value set by hand.
    #[test]
    fn a_stopped_rows_step_names_the_step_the_stop_came_from() {
        use crate::pipeline::{BLOCKED, PAUSED};
        let (repo, _root_guard) = fixture("stopped-row-origin");
        let pipelines = unstaffed_builtin();
        let stop = |id: &str, then: &dyn Fn(&mut crate::task::Task)| {
            add_to(&repo, id, &[], Some("implement"), Some(id));
            let mut task = repo.task(id).unwrap();
            task.set_stage("review", None);
            then(&mut task);
            task.save().unwrap();
        };

        // Review blocked: nobody staffs `blocked` here.
        stop("add-api", &|task| {
            task.front.blocked_from = Some("review".into());
            task.set_stage(BLOCKED, None);
        });
        // The unblocker paused it: `paused_at` still names the step that
        // first blocked, and `arrived_from` names `blocked`.
        stop("ship-ui", &|task| {
            task.front.blocked_from = Some("review".into());
            task.set_stage(BLOCKED, None);
            task.front.paused_at = Some("review".into());
            task.set_stage(PAUSED, None);
        });
        // Review's gate held its pass.
        stop("gate-it", &|task| {
            task.front.paused_at = Some("review".into());
            task.set_stage(PAUSED, None);
        });
        // A blocked row parked from the board: `parked_from: blocked`.
        stop("park-wall", &|task| {
            task.front.blocked_from = Some("review".into());
            task.set_stage(BLOCKED, None);
            park(task, "paused from the board", false);
        });
        // A running step parked from the board: `arrived_from` still names
        // `implement`, the step before, so `parked_from` has to win.
        stop("park-run", &|task| {
            park(task, "paused from the board", false)
        });
        // A hand-edited file naming nothing draws as it always did.
        stop("bare", &|task| {
            task.set_stage(PAUSED, None);
            task.front.arrived_from = None;
        });

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();

        assert_eq!(row("add-api").stage, "review");
        assert!(matches!(row("add-api").state, State::Blocked));
        assert_eq!(row("ship-ui").stage, BLOCKED);
        assert!(matches!(row("ship-ui").state, State::Paused));
        assert_eq!(row("gate-it").stage, "review");
        assert!(matches!(row("gate-it").state, State::Paused));
        assert_eq!(row("park-wall").stage, BLOCKED);
        assert!(matches!(row("park-wall").state, State::Paused));
        assert_eq!(row("park-run").stage, "review");
        assert_eq!(row("bare").stage, PAUSED);
        // The arrival count is the origin step's, not the stage's: `review`
        // was reached once, `paused` never by `set_stage_unbanked`.
        assert_eq!(row("park-run").arrivals, 1);
    }

    /// A task a failed hook stopped reads `hook failed` in STATE, offers
    /// `[r] rerun hook  [k] skip hook` in NEXT, and keeps the stage the hook
    /// stopped it on in STEP: `done` for its `done` hook, `queued` for its
    /// `queued` hook. A queued task beside them is offered no `[k]`.
    #[test]
    fn a_hook_failed_row_reads_hook_failed_and_offers_a_rerun_and_a_skip() {
        use crate::pipeline::{DONE, HOOK_FAILED, QUEUED};
        let (repo, _root_guard) = fixture("hook-failed-row");
        let pipelines = Pipelines::builtin();
        let fail = |id: &str, event: &str| {
            add_to(&repo, id, &[], None, Some(id));
            let mut task = repo.task(id).unwrap();
            if event == DONE {
                task.set_stage("handover", None);
                task.set_stage(DONE, None);
            }
            task.front.hook_paused = Some(event.into());
            task.front.hook_error = Some("error connecting to api.github.com".into());
            task.set_stage(HOOK_FAILED, Some("error connecting to api.github.com"));
            task.save().unwrap();
        };
        fail("release", DONE);
        fail("retry-flag", QUEUED);
        add_to(&repo, "plain", &[], None, Some("plain"));

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();

        for (id, step) in [("release", DONE), ("retry-flag", QUEUED)] {
            assert_eq!(row(id).stage, step, "{id}");
            assert!(matches!(row(id).state, State::HookFailed), "{id}");
            assert_eq!(row(id).state.word(), "● hook failed", "{id}");
            assert_eq!(row(id).next, "[r] rerun hook  [k] skip hook", "{id}");
            assert!(row(id).resumable, "{id}");
        }
        assert!(!row("plain").next.contains("[k]"), "{}", row("plain").next);
    }

    /// A `blocked` an unblocker lane staffs is the step at work, so a running
    /// row on it keeps STEP `blocked` even with `blocked_from` on file.
    #[test]
    fn a_staffed_blocked_row_with_a_live_lane_keeps_its_step() {
        let (repo, _root_guard) = fixture("staffed-blocked-step");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "fix-auth", &[], Some("review"), Some("fix-auth"));
        let mut task = repo.task("fix-auth").unwrap();
        task.front.blocked_from = Some("review".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let live = lane(
            &crate::mux::lane_name(crate::pipeline::BLOCKED, &task),
            &repo.root,
        );
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[live],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "fix-auth").unwrap();
        assert!(matches!(row.state, State::Running), "{}", row.next);
        assert_eq!(row.stage, crate::pipeline::BLOCKED);
    }

    /// A block no lane staffs reads OUT, COST and TIME at the step it blocked
    /// from, the same step STEP names: no lane banks under `blocked` there.
    #[test]
    fn an_unstaffed_blocked_rows_figures_read_the_step_it_blocked_from() {
        let (repo, _root_guard) = fixture("blocked-row-reads-its-own-step");
        let pipelines = unstaffed_builtin();
        add_to(&repo, "add-api", &[], Some("review"), Some("add-api"));
        let mut task = repo.task("add-api").unwrap();
        task.front.blocked_from = Some("review".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        let mut held = banked("add-api", "review", "s1", Some(0.07));
        held.wall_s = 41;
        held.tokens.output = 900;
        let ledger = vec![held];

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let ledger = crate::usage::LedgerTotals::from_entries(&ledger);
        let rows = build_rows(&repo, &tasks, &pipelines, &graph, &[], &ledger, None).unwrap();
        let row = rows.iter().find(|r| r.id == "add-api").unwrap();
        assert_eq!(row.stage, "review");
        assert_eq!(row.lane_time, Some(41));
        assert_eq!(row.out, Some(900));
        assert_eq!(row.cost, Some(0.07));
    }

    /// An archived task is only worth a row while its group still has
    /// something in the queue — a group whose last task has archived leaves
    /// the board entirely rather than lingering as a block of nothing but
    /// `● done` rows.
    #[test]
    fn done_rows_only_appear_for_a_group_still_in_the_queue() {
        let (repo, _root_guard) = fixture("done-rows");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("implement"), Some("auth"));

        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        std::fs::write(
            repo.archive_dir().join("signup.md"),
            "---\nid: signup\nstage: done\ngroup: auth\n---\n",
        )
        .unwrap();
        std::fs::write(
            repo.archive_dir().join("gone.md"),
            "---\nid: gone\nstage: done\ngroup: finished-group\n---\n",
        )
        .unwrap();

        let active = rows(&repo, &pipelines).unwrap();
        let done = done_rows(&repo, &pipelines, &active).unwrap();

        let ids: Vec<&str> = done.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["signup"], "`finished-group` has nothing queued");
        assert!(matches!(done[0].state, State::Done));
        assert_eq!(done[0].group.as_deref(), Some("auth"));
    }

    /// A group whose live task is a routine copy gets no archived rows, even
    /// from copies archived before `routine:` existed. A plan's group keeps
    /// them, and so does a copy whose `routine:` was edited away: the rule
    /// reads the live task's line and nothing else.
    #[test]
    fn a_group_with_a_live_routine_copy_draws_no_archived_rows() {
        let (repo, _root_guard) = fixture("done-rows-routine");
        let pipelines = Pipelines::builtin();
        let queue_copy = |id: &str, group: &str, routine: &str| {
            add_to(&repo, id, &[], Some("implement"), Some(group));
            let mut task = repo.task(id).unwrap();
            task.front.routine = Some(routine.into());
            task.save().unwrap();
        };
        queue_copy("release-6", "release", "release");
        queue_copy("fix-2", "fix", " ");
        add_to(&repo, "login", &[], Some("implement"), Some("auth"));

        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        for (id, group) in [
            ("release-4", "release"),
            ("release-5", "release"),
            ("fix-1", "fix"),
            ("signup", "auth"),
        ] {
            std::fs::write(
                repo.archive_dir().join(format!("{id}.md")),
                format!("---\nid: {id}\nstage: done\ngroup: {group}\n---\n"),
            )
            .unwrap();
        }

        let active = rows(&repo, &pipelines).unwrap();
        let copy = active.iter().find(|r| r.id == "release-6").unwrap();
        assert_eq!(copy.routine.as_deref(), Some("release"));
        let blank = active.iter().find(|r| r.id == "fix-2").unwrap();
        assert_eq!(blank.routine, None, "a blank line counts as edited away");

        let done = done_rows(&repo, &pipelines, &active).unwrap();
        let mut ids: Vec<&str> = done.iter().map(|r| r.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["fix-1", "signup"]);
    }

    /// `cached_archive` reads the directory once and again only past a
    /// change in its own mtime — the whole point of caching it rather than
    /// reparsing every file on every one-second frame.
    #[test]
    fn cached_archive_refreshes_once_the_directorys_mtime_moves() {
        let (repo, _root_guard) = fixture("archive-cache-refresh");
        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        std::fs::write(
            repo.archive_dir().join("first.md"),
            "---\nid: first\nstage: done\ngroup: g\n---\n",
        )
        .unwrap();

        let first = cached_archive(&repo.archive_dir()).unwrap();
        assert_eq!(first.len(), 1, "the first read finds the one archived task");

        std::fs::write(
            repo.archive_dir().join("second.md"),
            "---\nid: second\nstage: done\ngroup: g\n---\n",
        )
        .unwrap();
        // A new file bumps a directory's own mtime on any real filesystem —
        // pushed a few seconds ahead here so a coarse clock cannot make this
        // assertion flaky against the first read's own timestamp.
        let ahead = SystemTime::now() + Duration::from_secs(5);
        crate::scratch::set_mtime(&repo.archive_dir(), ahead);

        let second = cached_archive(&repo.archive_dir()).unwrap();
        assert_eq!(
            second.len(),
            2,
            "the cache must refresh once the directory's own mtime moves"
        );
    }

    /// The board's done rows come from the archive index: none of the three
    /// readings below opens a task file, a task archived under a warm cache
    /// adds its own entry and nothing else, and the rows are the ones the
    /// files give after adds, a sweep and a rebuild.
    #[test]
    fn done_rows_read_the_index_and_match_the_files() {
        use crate::archive_index::testutil::*;
        let (repo, _root_guard) = fixture("done-rows-index");
        let pipelines = Pipelines::builtin();
        let active = [Row {
            group: Some("auth".into()),
            ..crate::status::testutil::row("login")
        }];
        let url = "url: https://acme.example/1\n";
        let rows_now = || {
            let rows = done_rows(&repo, &pipelines, &active).unwrap();
            rows.iter()
                .map(|r| (r.id.clone(), r.issue_url.clone(), r.pipeline.clone()))
                .collect::<Vec<_>>()
        };
        // What the files say, read the way the board read them before.
        let from_files = || {
            let (tasks, _) = crate::task::load_dir(&repo.archive_dir()).unwrap();
            tasks
                .iter()
                .filter(|t| t.front.group.as_deref() == Some("auth"))
                .map(|t| {
                    (
                        t.id().to_string(),
                        issue_url_of(t),
                        archived_pipeline_name(&pipelines, t.front.pipeline.as_deref()),
                    )
                })
                .collect::<Vec<_>>()
        };

        archive(&repo, "a", &format!("group: auth\npipeline: impl\n{url}"));
        archive(&repo, "b", "group: auth\n");
        archive(&repo, "other", "group: elsewhere\n");
        assert_eq!(rows_now(), from_files());
        assert_eq!(rows_now().len(), 2, "the other group has nothing queued");

        // Warm now. With every file unreadable only the index can answer.
        reset_rebuilds();
        let before = cached_archive(&repo.archive_dir()).unwrap().len();
        let unreadable = with_unreadable_files(&repo, rows_now);
        assert_eq!(unreadable, from_files());
        assert_eq!(rebuilds(), 0, "a screen read opened task files");

        archive(&repo, "c", "group: auth\n");
        let after = cached_archive(&repo.archive_dir()).unwrap();
        assert_eq!(after.len(), before + 1, "the new task adds one entry");
        assert_eq!(rebuilds(), 0, "archiving one task opened another's file");
        assert_eq!(rows_now(), from_files());

        // A sweep and a rebuild agree with the files that remain.
        sweep(&repo, "a");
        assert_eq!(rows_now(), from_files());
        assert_eq!(rebuilds(), 0);
        lose_index(&repo);
        assert_eq!(rows_now(), from_files());
        assert_eq!(rows_now().len(), 2, "b and c remain");
    }

    /// The board's reading must skip a queue copy whose id the archive holds,
    /// the same as the dispatcher does, or it would draw a live row for a
    /// task that is never run.
    #[test]
    fn a_reading_skips_a_queue_file_whose_id_is_archived() {
        let (repo, _root_guard) = fixture("reading-archived-id");
        let doc = "---\nid: dd1\nstage: implement\ngroup: g\n---\n";
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        std::fs::write(repo.queue_dir().join("dd1 - Copy.md"), doc).unwrap();
        std::fs::write(repo.archive_dir().join("dd1.md"), doc).unwrap();
        let mut memory = Memory::new();

        let snapshot = build(&repo, &Pipelines::builtin(), None, &mut memory).unwrap();

        assert!(snapshot.rows.is_empty(), "{:?}", snapshot.rows.len());
        assert_eq!(snapshot.load_problems.len(), 1);
        assert!(snapshot.load_problems[0].duplicate);
    }

    /// The board reads the queue through the cache, so it must skip a second
    /// file holding one id the same way `load_dir` does, or it would draw a
    /// row for a task the dispatcher is not running.
    #[test]
    fn cached_queue_skips_a_second_file_holding_one_id() {
        let (repo, _root_guard) = fixture("queue-cache-duplicate-id");
        let dir = repo.queue_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let doc = "---\nid: dd1\nstage: implement\ngroup: g\n---\n";
        std::fs::write(dir.join("dd1.md"), doc).unwrap();
        std::fs::write(dir.join("dd1 - Copy.md"), doc).unwrap();
        let mut state = QueueCache {
            dir: dir.clone(),
            files: HashMap::new(),
        };

        let (tasks, problems, _) = cached_queue_in(&dir, &mut state).unwrap();

        assert_eq!(tasks.len(), 1);
        assert!(tasks[0].path.ends_with("dd1.md"));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].path.ends_with("dd1 - Copy.md"));
    }

    /// `board-reads-changed-only`: `render` used to call
    /// `repo.tasks_and_problems()`, which parsed every queued task file on
    /// every frame even when none changed — the cost the board's own comment
    /// already called out for the archive, left unfixed there. A frame over
    /// unchanged files must parse none of them, and a frame after one file
    /// is rewritten in place must parse only that one — counted directly,
    /// not timed, so the assertion does not depend on how fast this machine
    /// happens to be (unlike `a_second_load_with_nothing_changed_rereads_no_transcript`
    /// in `src/eval.rs`, which times it). `cached_queue` is the per-file,
    /// byte-compared cache this task asked for, in the same shape
    /// `cached_archive` already takes for the directory beside it.
    ///
    /// Drives `cached_queue_in` directly, against a `QueueCache` this test
    /// owns, rather than `cached_queue` and its one process-wide static: that
    /// static is shared with every other test that calls `build` in this
    /// module, and one landing between two calls here was free to reset it
    /// out from under this test and make it parse again when nothing of its
    /// own had changed (review finding 1).
    #[test]
    fn cached_queue_reparses_only_a_file_whose_bytes_changed() {
        let (repo, _root_guard) = fixture("queue-cache-reparse");
        let dir = repo.queue_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.md"),
            "---\nid: a\nstage: implement\ngroup: g\n---\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("b.md"),
            "---\nid: b\nstage: implement\ngroup: g\n---\n",
        )
        .unwrap();

        let mut state = QueueCache {
            dir: dir.clone(),
            files: HashMap::new(),
        };

        let (_, _, parsed_first) = cached_queue_in(&dir, &mut state).unwrap();
        assert_eq!(parsed_first, 2, "both files are new, so both are parsed");

        let (tasks_second, _, parsed_second) = cached_queue_in(&dir, &mut state).unwrap();
        assert_eq!(
            parsed_second, 0,
            "nothing on disk changed, so a second reading parses nothing"
        );
        assert_eq!(tasks_second.len(), 2);

        // Rewritten in place, same byte length, new content.
        std::fs::write(
            dir.join("b.md"),
            "---\nid: b\nstage: implement\ngroup: h\n---\n",
        )
        .unwrap();

        let (tasks_third, _, parsed_third) = cached_queue_in(&dir, &mut state).unwrap();
        assert_eq!(
            parsed_third, 1,
            "only the file whose bytes changed is parsed again"
        );
        assert_eq!(
            tasks_third
                .iter()
                .find(|t| t.id() == "b")
                .unwrap()
                .front
                .group
                .as_deref(),
            Some("h"),
            "the board must show the rewritten file's new contents"
        );
    }

    /// `board-reads-changed-only`: `live_session` already held the ledger
    /// `build` reads once through `usage::totals`, as its own `ledger`
    /// parameter — but it used to resolve a lane's session through
    /// `crate::dispatch::lane_session`, which ignored that parameter and ran
    /// its own full, uncached `usage::read` instead. A frame with ten live
    /// lanes paid for the whole ledger ten times over. It now goes through
    /// `crate::dispatch::lane_session_in` with the `ledger` it was given.
    ///
    /// Proven here without a real transcript: the lane is on the ledger only
    /// (no `lanes.json` record), with a different session on disk than the
    /// one the in-memory `ledger` argument carries. `live_session` records
    /// whichever session it resolved in `touched` before it ever looks for a
    /// transcript, so which one lands there says which ledger it actually
    /// used.
    #[test]
    fn live_session_uses_the_ledger_render_already_holds() {
        let (repo, _root_guard) = fixture("live-session-ledger-reuse");
        let lane = crate::mux::run_key("implement", "demo");

        crate::usage::append(
            &repo,
            &testutil::banked("demo", "implement", "disk-session", None),
        )
        .unwrap();
        let ledger = totals_of(&[testutil::banked(
            "demo",
            "implement",
            "memory-session",
            None,
        )]);

        let mut touched = HashSet::new();
        live_session(&repo, &ledger, &lane, &lane, &mut touched);

        assert!(
            touched.contains("memory-session"),
            "live_session must resolve the lane from the ledger it was \
             already given: {touched:?}"
        );
        assert!(
            !touched.contains("disk-session"),
            "it must not fall back to its own fresh read of the ledger on \
             disk: {touched:?}"
        );
    }

    /// Every row names the pipeline its task resolves to: a task with no
    /// `pipeline:` of its own reads the project's configured default, one
    /// that names a real pipeline reads that name, and an archived task
    /// whose named pipeline has since been deleted reads that name verbatim
    /// rather than failing the whole board.
    #[test]
    fn every_row_names_the_pipeline_its_task_resolves_to() {
        let (repo, _root_guard) = fixture("pipeline-column-name");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("implement"), Some("auth"));
        // Its own group: `login` and `hotfix` have no dependency between
        // them, and a group is one chain now.
        add_to(&repo, "hotfix", &[], Some("implement"), Some("hotfix"));
        let mut hotfix = repo.task("hotfix").unwrap();
        hotfix.front.pipeline = Some("bugfix".into());
        hotfix.save().unwrap();

        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        std::fs::write(
            repo.archive_dir().join("signup.md"),
            // Same group as `login`, which stays active — `done_rows` only
            // shows an archived task whose group is still in the queue.
            "---\nid: signup\nstage: done\ngroup: auth\npipeline: retired\n---\n",
        )
        .unwrap();

        let active = rows(&repo, &pipelines).unwrap();
        let login = active.iter().find(|r| r.id == "login").unwrap();
        assert_eq!(login.pipeline, "default", "{}", login.pipeline);
        let hotfix_row = active.iter().find(|r| r.id == "hotfix").unwrap();
        assert_eq!(hotfix_row.pipeline, "bugfix");

        let done = done_rows(&repo, &pipelines, &active).unwrap();
        assert_eq!(
            done[0].pipeline, "retired",
            "a deleted pipeline's name still prints — done_rows must never fail the board over it"
        );
    }

    /// The decision this whole change implements: a group orders by where its
    /// tasks stand in the run, not by steps left and not by id. `alpha` is
    /// alphabetically first, and its `default` pipeline leaves it fewer steps
    /// than `zeta`'s `bugfix` — both tiers a stale key would reach for before
    /// ever asking about the dependency. Only depth gets it right: `alpha`
    /// depends on `zeta`, so `zeta` runs first and belongs above it.
    #[test]
    fn a_dependency_sorts_above_its_dependent_despite_fewer_steps_left_and_an_earlier_id() {
        let (repo, _root_guard) = fixture("run-order-depth");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "zeta", &[], None, Some("pair"));
        add_to(&repo, "alpha", &["zeta"], None, Some("pair"));
        let mut alpha = repo.task("alpha").unwrap();
        alpha.front.pipeline = Some("default".into());
        alpha.save().unwrap();
        let mut zeta = repo.task("zeta").unwrap();
        zeta.front.pipeline = Some("bugfix".into());
        zeta.save().unwrap();

        let active = rows(&repo, &pipelines).unwrap();
        let ids: Vec<&str> = active.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            ["zeta", "alpha"],
            "the dependency belongs first, whatever the alphabet or the pipeline lengths say: {ids:?}"
        );
    }

    /// A row's place in its group is settled by the run, not by the state a
    /// pass happens to catch it in: the same pair, sorted once with the
    /// dependency `queued` and once with it `implement`ing, comes out in the
    /// same order both times — the mockup's "no row having moved" one pass
    /// later.
    #[test]
    fn a_groups_row_order_survives_a_dependency_moving_from_queued_to_running() {
        let (repo, _root_guard) = fixture("run-order-stable");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "gate-ranks", &[], None, Some("gate"));
        add_to(
            &repo,
            "gate-priority-docs",
            &["gate-ranks"],
            None,
            Some("gate"),
        );

        let before = rows(&repo, &pipelines).unwrap();
        let before_ids: Vec<&str> = before.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(before_ids, ["gate-ranks", "gate-priority-docs"]);

        let mut ranks = repo.task("gate-ranks").unwrap();
        ranks.set_stage("implement", None);
        ranks.save().unwrap();

        let after = rows(&repo, &pipelines).unwrap();
        let after_ids: Vec<&str> = after.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            before_ids, after_ids,
            "a state move must never reorder the group"
        );
    }

    /// The ledger is what says how much a step has cost so far, and every
    /// round of it counts — a task that went back through `fix` twice has
    /// spent both.
    #[test]
    fn the_out_column_sums_every_round_of_the_step_it_is_on() {
        let entry = |task: &str, step: &str, output: u64| {
            let mut entry = banked(task, step, "", None);
            entry.tokens.output = output;
            entry
        };
        let ledger = [
            entry("login", "implement", 1_200),
            entry("login", "implement", 800),
            entry("login", "review", 400),
            entry("billing", "implement", 9_000),
        ];

        let ledger = totals_of(&ledger);
        assert_eq!(spent_at(&ledger, "login", "implement"), Some(2_000));
        assert_eq!(spent_at(&ledger, "login", "review"), Some(400));
        assert_eq!(spent_at(&ledger, "login", "handover"), None);
    }

    /// A command step's run holds no tokens, so a task sitting at a command
    /// step has not been paid for there, and OUT stays `—` for it.
    #[test]
    fn a_command_steps_run_does_not_make_the_out_column_zero() {
        let mut run = banked("login", "test", "", None);
        run.command = Some(crate::usage::CommandRun {
            id: "test@1".into(),
            ended: crate::usage::CommandEnd::Exited,
            exit: Some(1),
        });

        let ledger = totals_of(&[run]);
        assert_eq!(spent_at(&ledger, "login", "test"), None);
        assert_eq!(cost_at(&ledger, "login", "test"), None);
    }

    /// COST is the step's, not the task's. A task deep in a pipeline has spent
    /// most of its bill at steps it has already left, and putting that on the
    /// row said the step in flight had cost it — beside a CTX and an OUT that
    /// were only ever about that step.
    #[test]
    fn the_cost_column_is_the_step_it_is_on_and_not_the_whole_task() {
        let ledger = [
            banked("login", "implement", "s1", Some(10.0)),
            banked("login", "review", "s2", Some(4.0)),
            banked("login", "fix", "s1", Some(3.5)),
            banked("login", "review", "s2", Some(2.0)),
            banked("billing", "implement", "s3", Some(9.0)),
        ];

        let ledger = totals_of(&ledger);
        assert_eq!(cost_at(&ledger, "login", "implement"), Some(10.0));
        // Both rounds of the step, as OUT sums both rounds of it.
        assert_eq!(cost_at(&ledger, "login", "review"), Some(6.0));
        // Not the $19.50 the task has run up getting here.
        assert_eq!(cost_at(&ledger, "login", "handover"), None);
    }

    /// A lane whose transcript reports its own cost — a local worker, or any
    /// agent that prices itself — is trusted over the price map, and what it
    /// has already been banked for comes off just the same. A cost the price
    /// table gave the harvest turn by turn is subtracted the same way.
    #[test]
    fn a_reported_cost_is_taken_at_its_word_less_whatever_is_banked() {
        let ledger = totals_of(&[banked("login", "implement", "s1", Some(1.5))]);
        let harvest = |cost: f64| crate::usage::Harvest {
            tier_tokens: Default::default(),
            model: "claude-sonnet-5".into(),
            tokens: crate::usage::Tokens::default(),
            turns: 1,
            cost_usd: Some(cost),
            reported_usd: None,
            reported_models: Default::default(),
            ctx_peak: 0,
        };

        assert_eq!(live_spend(&ledger, "s1", &harvest(4.0)).1, Some(2.5));
        // A transcript that reads lower than the ledger is a torn read, not a
        // refund: nothing here ever hands back a negative.
        assert_eq!(live_spend(&ledger, "s1", &harvest(0.5)).1, Some(0.0));
        // A session nothing has banked keeps the whole of its own reading.
        assert_eq!(live_spend(&ledger, "s9", &harvest(4.0)).1, Some(4.0));
    }

    /// The reason the subtraction is there at all: a step resumed on the
    /// session its predecessor ran under reads a transcript that already holds
    /// the predecessor's turns, and showing the whole of it would put that
    /// step's bill on this one's row.
    #[test]
    fn a_reused_session_is_priced_from_what_it_has_spent_since_it_was_banked() {
        // The previous step banked 1M output ($15) against this session; the
        // transcript, cumulative, now reads 1.5M, priced turn by turn to $22.50.
        let mut entry = banked("login", "implement", "s1", Some(15.0));
        entry.tokens.output = 1_000_000;
        let harvest = crate::usage::Harvest {
            tier_tokens: Default::default(),
            model: "claude-sonnet-5".into(),
            tokens: crate::usage::Tokens {
                output: 1_500_000,
                ..Default::default()
            },
            turns: 4,
            cost_usd: Some(22.5),
            reported_usd: None,
            reported_models: Default::default(),
            ctx_peak: 0,
        };

        // The half-million this step has produced, at $15/M — not $22.50. OUT
        // is that same half-million, off the same subtraction: the two figures
        // beside each other on a row are one reading of one step.
        let (out, cost) = live_spend(&totals_of(&[entry]), "s1", &harvest);
        assert_eq!(out, 500_000);
        assert_eq!(cost, Some(7.5));

        // And a fresh session, which is what a step ordinarily gets, is read
        // in full: its delta is its total.
        let (out, cost) = live_spend(&Default::default(), "s2", &harvest);
        assert_eq!(out, 1_500_000);
        assert_eq!(cost, Some(22.5));
    }

    /// A harvest with no cost has a turn nothing prices. The row shows no
    /// cost, as the ledger line banked for it will, rather than pricing the
    /// summed tokens at the last turn's model.
    #[test]
    fn a_harvest_with_no_cost_shows_no_cost() {
        let harvest = crate::usage::Harvest {
            tier_tokens: Default::default(),
            model: "claude-sonnet-5".into(),
            tokens: crate::usage::Tokens {
                output: 1_000_000,
                ..Default::default()
            },
            turns: 2,
            cost_usd: None,
            reported_usd: None,
            reported_models: Default::default(),
            ctx_peak: 0,
        };

        let (out, cost) = live_spend(&crate::usage::LedgerTotals::default(), "s1", &harvest);
        assert_eq!(out, 1_000_000);
        assert_eq!(cost, None);
    }

    /// The STATE column is as wide as the longest state word there is, even
    /// on a board where every row is queued: CTX starts where it would with
    /// a `● hook failed` row on the board, so it never moves when a row
    /// changes state. The gutter is what gives the columns room, and it is
    /// three.
    #[test]
    fn the_state_column_is_as_wide_as_the_longest_state_word() {
        let (repo, _root_guard) = fixture("state-column");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));

        let mut board = Board::for_test();
        let frame = strip(
            &board
                .frame(
                    &repo,
                    &pipelines,
                    Phase::Watching {
                        holder: None,
                        dispatching: false,
                    },
                )
                .unwrap(),
        );
        let header = frame
            .lines()
            .find(|l| l.contains("STATE"))
            .expect("a header row");
        let row = frame.lines().find(|l| l.contains("login")).unwrap();

        // `○ queued` is the only state here, yet CTX starts out where the
        // longest word, `● hook failed`, would end.
        let ctx_at = header.find("CTX").unwrap() - header.find("STATE").unwrap();
        assert_eq!(
            ctx_at,
            "● hook failed".chars().count() + GUTTER.len(),
            "{header}"
        );
        assert!(row.contains("○ queued"), "{row}");
    }

    /// A paused task has exactly one thing anybody can do about it, and the row
    /// is where they will be looking when they decide to — so the row carries
    /// the command rather than a description of the state.
    #[test]
    fn a_paused_row_names_the_resume_that_frees_it() {
        let (repo, _root_guard) = fixture("paused-row");
        let pipelines = Pipelines::builtin();
        add(&repo, "ship", &[], Some("handover"));
        let mut task = repo.task("ship").unwrap();
        task.front.paused_at = Some("handover".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let rows = rows(&repo, &pipelines).unwrap();
        let row = rows.iter().find(|r| r.id == "ship").unwrap();
        assert!(matches!(row.state, State::Paused));
        // Nothing holds this task back — no dependency, no lane of its own —
        // so the resume key is offered, then the arrow and the step passing
        // the gate would carry it to, `done` — `handover` is the last step
        // in the pipeline now.
        assert!(row.resumable);
        assert_eq!(row.next, "[r] → done");
    }

    /// `task`'s file moved out of the queue into the archive on `stage`, the
    /// same rename the teardown makes once a task is finished.
    fn archive_on(repo: &Repo, id: &str, stage: &str) {
        let mut task = repo.task(id).unwrap();
        task.set_stage(stage, None);
        task.save().unwrap();
        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        std::fs::rename(
            repo.queue_dir().join(format!("{id}.md")),
            repo.archive_dir().join(format!("{id}.md")),
        )
        .unwrap();
    }

    // ---- board-resume: cursor, resume key ----

    /// The row ids of one drawn frame, in order — what [`shift_cursor`]
    /// walks. See [`Board::drawn`].
    fn ids<const N: usize>(names: [&str; N]) -> Vec<String> {
        names.iter().map(|id| id.to_string()).collect()
    }

    /// `↓` from no cursor at all lands on the first row rather than the
    /// second — there is nothing to move away from yet.
    #[test]
    fn moving_the_cursor_with_nothing_selected_lands_on_the_first_row() {
        let rows = ids(["a", "b", "c"]);
        assert_eq!(shift_cursor(&rows, None, 1), Some("a".to_string()));
        assert_eq!(shift_cursor(&rows, None, -1), Some("a".to_string()));
    }

    /// `↓` and `↑` step through the board's own row order and wrap at either
    /// end, rather than sticking or landing off the table.
    #[test]
    fn the_cursor_steps_through_rows_and_wraps_at_either_end() {
        let rows = ids(["a", "b", "c"]);
        assert_eq!(shift_cursor(&rows, Some("a"), 1), Some("b".to_string()));
        assert_eq!(shift_cursor(&rows, Some("c"), 1), Some("a".to_string()));
        assert_eq!(shift_cursor(&rows, Some("a"), -1), Some("c".to_string()));
    }

    /// A row the board no longer shows — its task passed its step, or
    /// vanished between two frames — must not strand the cursor: the next
    /// press lands on the first row still there rather than nowhere.
    #[test]
    fn the_cursor_resets_to_the_first_row_when_its_own_row_is_gone() {
        let rows = ids(["a", "b"]);
        assert_eq!(shift_cursor(&rows, Some("gone"), 1), Some("a".to_string()));
    }

    /// An empty board has nowhere for the cursor to sit.
    #[test]
    fn the_cursor_has_nowhere_to_go_on_an_empty_board() {
        assert_eq!(shift_cursor(&[], Some("a"), 1), None);
    }

    /// A fresh board already has its cursor on the first row before any key
    /// is read at all — `o` and `r` both act on it from the very
    /// first frame, rather than only after a first `↓` discovers it.
    #[test]
    fn a_fresh_board_starts_with_the_cursor_on_the_first_row() {
        let (repo, _root_guard) = fixture("cursor-starts-on-first-row");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));

        let mut board = Board::for_test();
        assert_eq!(board.cursor, None, "nothing has drawn a frame yet");
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("login"));
    }

    /// `↑`/`↓` walk the last frame's own rows and read nothing off disk, so
    /// an arrow answers even while a pass is rewriting and archiving the
    /// very task files the cursor used to be worked out from. The queue
    /// emptying under the board here stands in for that window: the rows are
    /// gone from disk, and the marker still steps through the frame that is
    /// on screen.
    #[test]
    fn an_arrow_walks_the_last_frame_even_with_the_queue_gone_from_disk() {
        let (repo, _root_guard) = fixture("cursor-walks-the-drawn-frame");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("implement"), Some("login"));
        add_to(&repo, "signup", &[], Some("implement"), Some("signup"));

        let mut board = Board::for_test();
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        assert_eq!(board.drawn, vec!["login".to_string(), "signup".to_string()]);

        std::fs::remove_dir_all(repo.queue_dir()).unwrap();
        assert!(repo.tasks().unwrap().is_empty(), "the queue is gone");

        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("signup"));
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Up)
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("login"));
    }

    /// `←` folds the cursor's group into one row and moves the cursor onto
    /// it, `↑`/`↓` then stop on that row once rather than once per hidden
    /// task, and `→` opens it again with the cursor on the group's first
    /// task. The group stays folded through a fresh reading, and the
    /// unnamed block at the bottom has no row to fold into.
    #[test]
    fn left_collapses_the_cursors_group_into_one_stop_and_right_expands_it() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("cursor-collapses-a-group");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("implement"), Some("auth"));
        add_to(&repo, "logout", &["login"], Some("implement"), Some("auth"));
        add_to(&repo, "charge", &[], Some("implement"), Some("billing"));
        add_to(&repo, "loose", &[], None, None);
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };

        let mut board = Board::for_test();
        board.frame(&repo, &pipelines, watching).unwrap();
        board.on_key(&repo, &pipelines, Key::Down).unwrap();
        assert_eq!(board.cursor.as_deref(), Some("logout"));

        board.on_key(&repo, &pipelines, Key::Left).unwrap();
        assert_eq!(
            board.cursor.as_deref(),
            Some("login"),
            "the cursor moves onto the collapsed row, named by its first task"
        );
        let frame = strip(&board.frame(&repo, &pipelines, watching).unwrap());
        assert!(
            frame.lines().any(|line| line.starts_with("▸▌auth")),
            "{frame}"
        );
        assert!(!frame.contains("logout"), "{frame}");

        // One stop for the whole group, both ways round the board.
        for (key, lands) in [
            (Key::Down, "charge"),
            (Key::Down, "loose"),
            (Key::Down, "login"),
            (Key::Up, "loose"),
            (Key::Up, "charge"),
            (Key::Up, "login"),
        ] {
            board.on_key(&repo, &pipelines, key).unwrap();
            assert_eq!(board.cursor.as_deref(), Some(lands), "{key:?}");
        }
        // None of the group's tasks names a plan, so `o` opens nothing on
        // its collapsed row.
        board.on_key(&repo, &pipelines, Key::Char('o')).unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing));

        // A fresh reading never expands it by itself.
        let frame = strip(&board.frame(&repo, &pipelines, watching).unwrap());
        assert!(!frame.contains("logout"), "{frame}");

        board.on_key(&repo, &pipelines, Key::Right).unwrap();
        assert_eq!(board.cursor.as_deref(), Some("login"));
        let frame = strip(&board.frame(&repo, &pipelines, watching).unwrap());
        assert!(frame.contains("logout"), "{frame}");
        assert!(
            frame.lines().any(|line| line.starts_with(" ▌auth")),
            "{frame}"
        );

        // The `no group` block has no band, so `←` leaves it be.
        board.cursor = Some("loose".to_string());
        board.on_key(&repo, &pipelines, Key::Left).unwrap();
        assert!(board.collapsed.is_empty());
    }

    /// A collapse is written to the project home, and a board built afresh
    /// over that file, as after spoolway restarts, draws the group collapsed.
    /// Expanding writes the file again, and a group another board collapsed
    /// shows on this one's next reading.
    #[test]
    fn collapsed_groups_are_saved_and_a_fresh_board_draws_them() {
        use crate::screen::Key;

        let (repo, _root_guard) = fixture("collapse-saved");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("implement"), Some("auth"));
        add_to(&repo, "logout", &["login"], Some("implement"), Some("auth"));
        add_to(&repo, "charge", &[], Some("implement"), Some("pay"));
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };

        let mut board = Board::for_test();
        board.frame(&repo, &pipelines, watching).unwrap();
        board.on_key(&repo, &pipelines, Key::Left).unwrap();
        assert_eq!(
            std::fs::read_to_string(crate::collapsed_groups::path(&repo))
                .unwrap()
                .split('"')
                .nth(1),
            Some("auth")
        );

        let mut restarted = Board::for_test();
        let frame = strip(&restarted.frame(&repo, &pipelines, watching).unwrap());
        assert!(!frame.contains("logout"), "{frame}");
        assert!(frame.contains("charge"), "{frame}");

        // The first board reads the file afresh before its own change, so
        // the group the other board collapsed is not undone.
        restarted.on_key(&repo, &pipelines, Key::Down).unwrap();
        restarted.on_key(&repo, &pipelines, Key::Left).unwrap();
        board.on_key(&repo, &pipelines, Key::Right).unwrap();
        let saved: Vec<String> = crate::collapsed_groups::load(&repo).into_iter().collect();
        assert_eq!(saved, ["pay"]);

        let frame = strip(&board.frame(&repo, &pipelines, watching).unwrap());
        assert!(frame.contains("logout"), "{frame}");
        assert!(
            frame.lines().any(|line| line.starts_with("▹▌pay")),
            "{frame}"
        );
    }

    /// A file that is missing, empty or broken never stops the board drawing.
    #[test]
    fn a_broken_collapsed_file_still_draws_the_board() {
        let (repo, _root_guard) = fixture("collapse-broken-file");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("implement"), Some("auth"));
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };
        for text in [None, Some(""), Some("{broken")] {
            let path = crate::collapsed_groups::path(&repo);
            match text {
                Some(text) => std::fs::write(&path, text).unwrap(),
                None => drop(std::fs::remove_file(&path)),
            }
            let frame = strip(
                &Board::for_test()
                    .frame(&repo, &pipelines, watching)
                    .unwrap(),
            );
            assert!(frame.contains("login"), "{text:?}\n{frame}");
        }
    }

    /// `r` on a collapsed group's row resumes the task the row names, its
    /// paused lead: the row and the key line name it, `r` opens the picker
    /// on it, and `enter` releases it while the task after it stays queued.
    /// `f` does nothing there, as the key line draws no `[f] focus`.
    #[test]
    fn r_on_a_collapsed_row_resumes_the_lead_task_the_row_names() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("collapsed-row-resumes-lead");
        let pipelines = Pipelines::builtin();
        // A paused task resumes only once its dependency is done, so the
        // chain's head is archived and the paused task follows it.
        add_to(&repo, "checkout-auth", &[], None, Some("checkout"));
        add_to(
            &repo,
            "checkout-charge",
            &["checkout-auth"],
            None,
            Some("checkout"),
        );
        add_to(
            &repo,
            "checkout-receipt",
            &["checkout-charge"],
            None,
            Some("checkout"),
        );
        archive_on(&repo, "checkout-auth", crate::pipeline::DONE);
        let mut task = repo.task("checkout-charge").unwrap();
        task.front.paused_at = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };

        let mut board = Board::for_test();
        board.frame(&repo, &pipelines, watching).unwrap();
        board.cursor = Some("checkout-receipt".to_string());
        board.on_key(&repo, &pipelines, Key::Left).unwrap();
        let frame = strip(&board.frame(&repo, &pipelines, watching).unwrap());
        let row = frame
            .lines()
            .find(|line| line.starts_with("▸▌checkout"))
            .unwrap_or_else(|| panic!("{frame}"));
        assert!(row.contains("checkout-charge"), "{row}");
        let keys = frame.lines().last().unwrap();
        assert!(keys.contains("[r] resume"), "{keys}");
        assert!(!keys.contains("[f] focus"), "{keys}");

        board.on_key(&repo, &pipelines, Key::Char('f')).unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing));

        board.on_key(&repo, &pipelines, Key::Char('r')).unwrap();
        let BoardMode::ResumePicker(picker) = &board.mode else {
            panic!("no picker");
        };
        assert_eq!(picker.id, "checkout-charge");
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        assert_eq!(repo.task("checkout-charge").unwrap().stage(), "review");
        assert_eq!(
            repo.task("checkout-receipt").unwrap().stage(),
            crate::pipeline::QUEUED
        );
    }

    /// `k` and `r` on a collapsed group's row act on the task the row names,
    /// the group's `hook_failed` task, and not on the group's first task,
    /// whose stop the cursor is on: `k` opens the skip panel on it, and `r`
    /// reruns its hook, leaving the first task queued.
    #[test]
    fn k_and_r_on_a_collapsed_row_act_on_its_lead_not_its_first_task() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("collapsed-row-skips-lead");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "release-notes", &[], None, Some("release"));
        add_to(
            &repo,
            "release-tag",
            &["release-notes"],
            None,
            Some("release"),
        );
        let mut task = repo.task("release-tag").unwrap();
        task.front.hook_paused = Some(crate::pipeline::QUEUED.into());
        task.front.hook_error = Some("error connecting to api.github.com".into());
        task.set_stage(
            crate::pipeline::HOOK_FAILED,
            Some("error connecting to api.github.com"),
        );
        task.save().unwrap();

        let mut board = board_after(&repo, &pipelines, &[]);
        board.cursor = Some("release-tag".to_string());
        board.on_key(&repo, &pipelines, Key::Left).unwrap();
        assert_eq!(board.cursor.as_deref(), Some("release-notes"));
        board.on_key(&repo, &pipelines, Key::Char('k')).unwrap();
        let BoardMode::ConfirmSkipHook(confirm) = &board.mode else {
            panic!("no skip panel");
        };
        assert_eq!(confirm.id, "release-tag");
        board.on_key(&repo, &pipelines, Key::Esc).unwrap();

        board.on_key(&repo, &pipelines, Key::Char('r')).unwrap();
        assert_ne!(
            repo.task("release-tag").unwrap().stage(),
            crate::pipeline::HOOK_FAILED
        );
        assert_eq!(
            repo.task("release-notes").unwrap().stage(),
            crate::pipeline::QUEUED
        );
    }

    /// `o` on a collapsed group's row opens a menu titled with the group,
    /// holding `open plan` alone, and picking it opens every distinct page
    /// the group's tasks name, once each, in the group's own order. The
    /// key line offers `[o] group options` there.
    #[test]
    fn o_on_a_collapsed_row_opens_every_plan_its_tasks_name() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("collapsed-row-plans");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "cart-a", &[], None, Some("cart"));
        add_to(&repo, "cart-b", &["cart-a"], None, Some("cart"));
        add_to(&repo, "cart-c", &["cart-b"], None, Some("cart"));
        add_to(&repo, "cart-d", &["cart-c"], None, Some("cart"));
        let first = repo.root.join("first.html");
        let second = repo.root.join("second.html");
        for page in [&first, &second] {
            std::fs::write(page, "<html>").unwrap();
        }
        set_plan(&repo, "cart-b", Some(second.to_str().unwrap()));
        set_plan(&repo, "cart-c", Some(first.to_str().unwrap()));
        set_plan(&repo, "cart-d", Some(second.to_str().unwrap()));
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };

        let mut board = board_after(&repo, &pipelines, &[Key::Left]);
        let frame = strip(&board.frame(&repo, &pipelines, watching).unwrap());
        let keys = frame.lines().last().unwrap();
        assert!(keys.contains("[o] group options"), "{keys}");

        board.on_key(&repo, &pipelines, Key::Char('o')).unwrap();
        let BoardMode::Options(menu) = &board.mode else {
            panic!("no menu");
        };
        assert_eq!(menu.name, "cart");
        assert_eq!(menu.items, [RowAction::OpenPlan]);
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing));
        assert_eq!(crate::browser::opened(), [second, first]);
    }

    /// `c` collapses every named group at once, a group `←` folded already
    /// among them, and moves a cursor on a task row onto its own group's
    /// collapsed row, since the task's own row is no longer drawn. With every
    /// group collapsed, `c` expands them all and the cursor stays on that
    /// group's first task. The unnamed block is never collapsed, and a cursor
    /// in it stays where it is. `c` is no mode: a group queued after it
    /// arrives expanded, and the next `c` collapses it with the rest. Fails
    /// before the change: `c` did nothing.
    #[test]
    fn c_collapses_every_group_then_expands_them_all() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("collapse-all-groups");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("implement"), Some("auth"));
        add_to(&repo, "logout", &["login"], Some("implement"), Some("auth"));
        add_to(&repo, "charge", &[], Some("implement"), Some("billing"));
        add_to(
            &repo,
            "refund",
            &["charge"],
            Some("implement"),
            Some("billing"),
        );
        add_to(&repo, "loose", &[], None, None);
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };
        let auth_and_billing = BTreeSet::from(["auth".to_string(), "billing".to_string()]);

        let mut board = Board::for_test();
        board.frame(&repo, &pipelines, watching).unwrap();
        board.cursor = Some("charge".to_string());
        board.on_key(&repo, &pipelines, Key::Left).unwrap();
        board.cursor = Some("logout".to_string());

        board.on_key(&repo, &pipelines, Key::Char('c')).unwrap();
        assert_eq!(board.collapsed, auth_and_billing);
        assert_eq!(
            board.cursor.as_deref(),
            Some("login"),
            "the cursor moves onto its own group's collapsed row"
        );
        let frame = strip(&board.frame(&repo, &pipelines, watching).unwrap());
        assert!(
            frame.lines().any(|line| line.starts_with("▸▌auth")),
            "{frame}"
        );
        assert!(
            frame.lines().any(|line| line.starts_with("▹▌billing")),
            "{frame}"
        );
        assert!(frame.contains("loose"), "{frame}");
        for hidden in ["logout", "refund"] {
            assert!(!frame.contains(hidden), "{hidden}: {frame}");
        }

        board.on_key(&repo, &pipelines, Key::Char('c')).unwrap();
        assert!(board.collapsed.is_empty());
        assert_eq!(board.cursor.as_deref(), Some("login"));
        let frame = strip(&board.frame(&repo, &pipelines, watching).unwrap());
        for shown in ["logout", "refund"] {
            assert!(frame.contains(shown), "{shown}: {frame}");
        }

        board.cursor = Some("loose".to_string());
        board.on_key(&repo, &pipelines, Key::Char('c')).unwrap();
        assert_eq!(board.collapsed, auth_and_billing);
        assert_eq!(board.cursor.as_deref(), Some("loose"));

        add_to(&repo, "export", &[], Some("implement"), Some("reports"));
        let frame = strip(&board.frame(&repo, &pipelines, watching).unwrap());
        assert!(frame.contains("export"), "arrives expanded: {frame}");
        board.on_key(&repo, &pipelines, Key::Char('c')).unwrap();
        assert!(board.collapsed.contains("reports"));
        assert!(!board.collapsed.contains(NO_GROUP));
    }

    /// The key line offers `[c] collapse all` right after the `o` pair
    /// while any named group is open, and `[c] expand all` once every one is
    /// collapsed, a cursor on a collapsed row drawing it with no `[o]`
    /// before it. A board whose every task is in the unnamed block has
    /// nothing to fold and draws no `[c]` at all. Fails before the change:
    /// the key line never named `c`.
    #[test]
    fn the_key_hint_names_c_by_what_it_would_do() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("key-hint-collapse-all");
        let pipelines = Pipelines::builtin();
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };
        let mut board = Board::for_test();
        let keys = |board: &mut Board| {
            let frame = strip(&board.frame(&repo, &pipelines, watching).unwrap());
            frame.lines().last().unwrap().trim().to_string()
        };

        add_to(&repo, "loose", &[], None, None);
        board.cursor = Some("loose".to_string());
        assert_eq!(
            keys(&mut board),
            "[enter] start dispatching   [o] task options   [d] hide details",
            "no named group, nothing to fold"
        );

        add_to(&repo, "login", &[], Some("implement"), Some("auth"));
        add_to(&repo, "charge", &[], Some("implement"), Some("billing"));
        assert_eq!(
            keys(&mut board),
            "[enter] start dispatching   [o] task options   [c] collapse all   [d] hide details"
        );
        board.cursor = Some("login".to_string());
        board.on_key(&repo, &pipelines, Key::Left).unwrap();
        assert_eq!(
            keys(&mut board),
            "[enter] start dispatching   [c] collapse all   [d] hide details",
            "one group of two still open"
        );
        board.on_key(&repo, &pipelines, Key::Char('c')).unwrap();
        assert_eq!(
            keys(&mut board),
            "[enter] start dispatching   [c] expand all   [d] hide details"
        );
        board.cursor = Some("loose".to_string());
        assert_eq!(
            keys(&mut board),
            "[enter] start dispatching   [o] task options   [c] expand all   [d] hide details"
        );
    }

    /// `d` hides the task panel and names `[d] show details` after the `c`
    /// pair, and saves the choice in `board-view.json`, so a fresh board —
    /// the other of bare `spoolway` and `spoolway dispatch`, or the same one
    /// restarted — opens with the details hidden. `d` again shows them and
    /// saves that too. Fails before the change: `d` was read by no arm, so
    /// the panel stayed and nothing was saved.
    #[test]
    fn d_hides_the_details_and_a_fresh_board_keeps_the_choice() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("details-toggle");
        let pipelines = Pipelines::builtin();
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };
        add_to(&repo, "login", &[], Some("implement"), Some("auth"));
        let frame = |board: &mut Board| strip(&board.frame(&repo, &pipelines, watching).unwrap());
        let panel = "details current selected task · login";

        let mut board = Board::for_test();
        let shown = frame(&mut board);
        assert!(shown.contains(panel), "{shown}");
        assert_eq!(
            shown.lines().last().unwrap().trim(),
            "[enter] start dispatching   [o] task options   [c] collapse all   [d] hide details"
        );

        board.on_key(&repo, &pipelines, Key::Char('d')).unwrap();
        assert!(crate::board_view::load(&repo).hide_details);
        let hidden = frame(&mut board);
        assert!(!hidden.contains(panel), "{hidden}");
        assert!(hidden.contains("────"), "the rule stays: {hidden}");
        assert_eq!(
            hidden.lines().last().unwrap().trim(),
            "[enter] start dispatching   [o] task options   [c] collapse all   [d] show details"
        );

        let mut fresh = Board::for_test();
        let reopened = frame(&mut fresh);
        assert!(!reopened.contains(panel), "{reopened}");
        assert!(reopened.contains("[d] show details"), "{reopened}");

        fresh.on_key(&repo, &pipelines, Key::Char('d')).unwrap();
        assert!(!crate::board_view::load(&repo).hide_details);
        let again = frame(&mut fresh);
        assert!(again.contains(panel), "{again}");
        assert!(again.contains("[d] hide details"), "{again}");
    }

    /// `d` does what the key line offered, not the opposite of what the file
    /// holds: a board that drew `[d] hide details` still hides the details
    /// when the other board hid them first and this one has not read the file
    /// since. Fails before the change: the press flipped the file's `true`
    /// back to `false` and showed the details in both boards.
    #[test]
    fn d_does_what_its_pair_offered_after_the_other_board_changed_the_file() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("details-toggle-race");
        let pipelines = Pipelines::builtin();
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };
        add_to(&repo, "login", &[], Some("implement"), Some("auth"));
        let mut board = Board::for_test();
        let shown = strip(&board.frame(&repo, &pipelines, watching).unwrap());
        assert!(shown.contains("[d] hide details"), "{shown}");

        crate::board_view::update(&repo, |view| view.hide_details = true).unwrap();
        board.on_key(&repo, &pipelines, Key::Char('d')).unwrap();
        assert!(board.hide_details);
        assert!(crate::board_view::load(&repo).hide_details);
    }

    /// `d` does nothing where `c` does nothing of its own: on the empty
    /// board, which draws no `d` pair, and while a menu reads the keys.
    /// Neither press writes `board-view.json`. Fails before the change
    /// only through its last step: a `d` pressed after the menu closes is
    /// the one press that hides the details.
    #[test]
    fn d_does_nothing_on_the_empty_board_or_under_a_menu() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("details-toggle-inert");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };
        let mut board = Board::for_test();
        let empty = strip(&board.frame(&repo, &pipelines, watching).unwrap());
        assert!(!empty.contains("[d]"), "{empty}");
        board.on_key(&repo, &pipelines, Key::Char('d')).unwrap();
        assert!(!crate::board_view::path(&repo).exists());

        add_to(&repo, "login", &[], Some("implement"), Some("auth"));
        board.frame(&repo, &pipelines, watching).unwrap();
        board.on_key(&repo, &pipelines, Key::Char('o')).unwrap();
        assert!(!board.at_rest());
        board.on_key(&repo, &pipelines, Key::Char('d')).unwrap();
        assert!(!crate::board_view::path(&repo).exists());
        assert!(!board.hide_details);

        board.on_key(&repo, &pipelines, Key::Esc).unwrap();
        board.on_key(&repo, &pipelines, Key::Char('d')).unwrap();
        assert!(board.hide_details);
    }

    /// A group finishing takes its last row off the board entirely — see
    /// `done_rows_only_appear_for_a_group_still_in_the_queue` — and a cursor
    /// still naming that row must not strand there with nothing drawn under
    /// it. The very next frame, with no key pressed, lands it back on the
    /// first row still on the board.
    #[test]
    fn the_cursor_falls_back_to_the_first_row_when_its_group_finishes() {
        let (repo, _root_guard) = fixture("cursor-group-finishes");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("implement"), Some("auth"));
        add(&repo, "other", &[], None);

        let mut board = Board::for_test();
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board.cursor = Some("login".to_string());

        // "login" finishes and leaves the queue; nothing else in "auth" is
        // still queued, so the group drops off the board entirely rather
        // than lingering as a done row.
        std::fs::remove_file(repo.queue_dir().join("login.md")).unwrap();

        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        assert_eq!(
            board.cursor.as_deref(),
            Some("other"),
            "the cursor falls back to the first remaining row once its own row is gone"
        );
    }

    /// The cursor walks the archived rows the board draws too, not just the
    /// live queue: with a group holding one live task and one done one, `↓`
    /// from the live row reaches the done row, and the menu's `open task`
    /// opens its task by way of `repo.task`'s own archive lookup rather than
    /// refusing because the queue no longer holds the file. `open task` is
    /// the only thing a done row with no `plan:` offers.
    #[test]
    fn the_cursor_reaches_a_done_row_and_its_menu_opens_its_task() {
        let (repo, _root_guard) = fixture("cursor-reaches-done-row");
        let _editor = crate::editor::pin_editor("/bin/sh");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("implement"), Some("auth"));
        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        std::fs::write(
            repo.archive_dir().join("signup.md"),
            "---\nid: signup\nstage: done\ngroup: auth\n---\n",
        )
        .unwrap();

        let mut board = Board::for_test();
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        assert_eq!(
            board.cursor.as_deref(),
            Some("login"),
            "the live row still sorts first within the group"
        );

        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        assert_eq!(
            board.cursor.as_deref(),
            Some("signup"),
            "`↓` walks onto the archived row"
        );

        assert_eq!(menu_items(&mut board, &repo, &pipelines), [RowAction::Open]);
        // Headless refuses to open a pane at all, and only a task `repo.task`
        // found gets that far: a task treated as gone opens nothing and
        // shows no popup. So the headless refusal's popup proves the
        // archived task resolved.
        pick(&mut board, &repo, &pipelines, RowAction::Open);
        assert!(matches!(board.mode, BoardMode::Outcome(_)));
    }

    /// `o` lists, in a fixed order, only what each row can do: a running
    /// row can be opened, paused and restarted; a paused, resumable row
    /// opened, restarted and unqueued, with resume left to `r`; a queued row
    /// opened, paused and unqueued. The done row's own list is pinned by
    /// [`the_cursor_reaches_a_done_row_and_its_menu_opens_its_task`].
    #[test]
    fn the_options_menu_lists_only_what_each_row_can_do() {
        let (repo, _root_guard) = fixture("options-per-row");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add_to(&repo, "running", &[], Some("implement"), Some("running"));
        add_to(&repo, "held", &[], None, Some("held"));
        let mut held = repo.task("held").unwrap();
        held.front.paused_at = Some("implement".into());
        held.set_stage(crate::pipeline::PAUSED, None);
        held.save().unwrap();
        add_to(&repo, "waiting", &[], None, Some("waiting"));
        assert!(
            rows(&repo, &pipelines)
                .unwrap()
                .iter()
                .any(|row| row.id == "held" && row.resumable)
        );

        let mut board = Board::for_test();
        let cases = [
            (
                "running",
                &[RowAction::Open, RowAction::Pause, RowAction::Restart][..],
            ),
            (
                "held",
                &[RowAction::Open, RowAction::Restart, RowAction::Unqueue][..],
            ),
            (
                "waiting",
                &[RowAction::Open, RowAction::Pause, RowAction::Unqueue][..],
            ),
        ];
        for (id, expected) in cases {
            board.cursor = Some(id.to_string());
            assert_eq!(menu_items(&mut board, &repo, &pipelines), expected, "{id}");
        }
    }

    /// Task `id`'s `plan:` set to `plan`, or taken off with `None`.
    fn set_plan(repo: &Repo, id: &str, plan: Option<&str>) {
        let mut task = repo.task(id).unwrap();
        task.front.plan = plan.map(str::to_string);
        task.save().unwrap();
    }

    /// `open plan` is listed directly under `open task` exactly when the
    /// task's `plan:` is set and not empty, whether or not the file is
    /// there: a missing page is the open's to report, not the menu's.
    #[test]
    fn the_options_menu_lists_open_plan_only_with_a_plan_key() {
        let (repo, _root_guard) = fixture("options-open-plan");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "planned", &[], None, Some("planned"));
        set_plan(&repo, "planned", Some("/nowhere/plan.html"));
        add_to(&repo, "blank", &[], None, Some("blank"));
        set_plan(&repo, "blank", Some("  "));
        add_to(&repo, "bare", &[], None, Some("bare"));

        let mut board = Board::for_test();
        let listed = [
            RowAction::Open,
            RowAction::OpenPlan,
            RowAction::Pause,
            RowAction::Unqueue,
        ];
        let unlisted = [RowAction::Open, RowAction::Pause, RowAction::Unqueue];
        for (id, expected) in [
            ("planned", &listed[..]),
            ("blank", &unlisted[..]),
            ("bare", &unlisted[..]),
        ] {
            board.cursor = Some(id.to_string());
            assert_eq!(menu_items(&mut board, &repo, &pipelines), expected, "{id}");
        }
        assert_eq!(RowAction::Open.label(), "open task");
        assert_eq!(RowAction::OpenPlan.label(), "open plan");
    }

    /// Picking `open plan` on a page that exists hands it to the browser
    /// opener and closes the menu with no popup.
    #[test]
    fn open_plan_opens_the_page_and_closes_the_menu() {
        let (repo, _root_guard) = fixture("open-plan-opens");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "planned", &[], None, Some("planned"));
        let page = repo.root.join("plan.html");
        std::fs::write(&page, "<html>").unwrap();
        set_plan(&repo, "planned", Some(page.to_str().unwrap()));

        let mut board = Board::for_test();
        board.cursor = Some("planned".to_string());
        pick(&mut board, &repo, &pipelines, RowAction::OpenPlan);
        assert!(matches!(board.mode, BoardMode::Browsing));
        assert_eq!(crate::browser::opened(), [page]);
    }

    /// A page that is gone, or an opener that refuses, leaves the `open
    /// plan` popup up until `enter` closes it.
    #[test]
    fn open_plan_refusals_show_a_popup_closed_by_enter() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("open-plan-refused");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "gone", &[], None, Some("gone"));
        set_plan(&repo, "gone", Some("/nowhere/plan.html"));
        add_to(&repo, "refused", &[], None, Some("refused"));
        let page = repo.root.join("plan.html");
        std::fs::write(&page, "<html>").unwrap();
        set_plan(&repo, "refused", Some(page.to_str().unwrap()));
        crate::browser::refuse_opens("could not open the plan page: xdg-open is not on PATH.");

        let mut board = Board::for_test();
        for (id, text) in [
            ("gone", "o: the plan page is gone.\n/nowhere/plan.html\n"),
            (
                "refused",
                "o: could not open the plan page: xdg-open is not on PATH.",
            ),
        ] {
            board.cursor = Some(id.to_string());
            pick(&mut board, &repo, &pipelines, RowAction::OpenPlan);
            let BoardMode::Outcome(notice) = &board.mode else {
                panic!("{id}: no popup");
            };
            assert_eq!(notice.title, "open plan", "{id}");
            assert!(notice.text.starts_with(text), "{id}: {}", notice.text);
            board.on_key(&repo, &pipelines, Key::Esc).unwrap();
            assert!(matches!(board.mode, BoardMode::Outcome(_)), "{id}");
            board.on_key(&repo, &pipelines, Key::Enter).unwrap();
            assert!(matches!(board.mode, BoardMode::Browsing), "{id}");
        }
        assert!(crate::browser::opened().is_empty());
    }

    /// A task that lost its `plan:` between `o` and `enter` gets nothing
    /// done: no open, and no popup.
    #[test]
    fn open_plan_reads_the_plan_again_on_enter() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("open-plan-dropped");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "planned", &[], None, Some("planned"));
        let page = repo.root.join("plan.html");
        std::fs::write(&page, "<html>").unwrap();
        set_plan(&repo, "planned", Some(page.to_str().unwrap()));

        let mut board = Board::for_test();
        board.cursor = Some("planned".to_string());
        board.on_key(&repo, &pipelines, Key::Char('o')).unwrap();
        board.on_key(&repo, &pipelines, Key::Down).unwrap();
        let BoardMode::Options(menu) = &board.mode else {
            panic!("`o` opened no menu");
        };
        assert_eq!(menu.items[menu.cursor], RowAction::OpenPlan);
        set_plan(&repo, "planned", None);
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing));
        assert!(crate::browser::opened().is_empty());
    }

    /// `o` lists `restart` on a row standing on a command step, whether its
    /// task is running the command, paused on the step or blocked off it.
    #[test]
    fn the_options_menu_lists_restart_on_a_command_step_row() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("options-command-step");
        let pipelines = Pipelines::builtin();
        // `handover` is the default pipeline's command step.
        add_to(&repo, "running", &[], Some("handover"), Some("running"));
        add_to(&repo, "paused", &[], Some("handover"), Some("paused"));
        let mut paused = repo.task("paused").unwrap();
        paused.front.parked_from = Some("handover".into());
        paused.set_stage(crate::pipeline::PAUSED, Some("parked by hand"));
        paused.save().unwrap();
        add_to(&repo, "blocked", &[], Some("handover"), Some("blocked"));
        let mut blocked = repo.task("blocked").unwrap();
        blocked.front.blocked_from = Some("handover".into());
        blocked.set_stage(crate::pipeline::BLOCKED, Some("blocked by hand"));
        blocked.save().unwrap();

        let mut board = board_after(&repo, &pipelines, &[Key::Down]);
        for id in ["running", "paused", "blocked"] {
            board.cursor = Some(id.to_string());
            let items = menu_items(&mut board, &repo, &pipelines);
            assert!(items.contains(&RowAction::Restart), "{id}: {items:?}");
        }
    }

    /// A multiplexer for the options menu's `focus`: it answers
    /// [`crate::mux::Mux::can_focus_pane`] with `can`, lists `lanes`, and
    /// writes down every pane it is asked to focus, refusing each when
    /// `refuse` is set: that is the stderr herdr answers `pane zoom` with,
    /// worded by [`crate::mux::herdr_refusal`] exactly as the real backend
    /// words it. A call that opens, closes or types into a pane panics,
    /// since `focus` must make none.
    #[derive(Default)]
    struct FocusMux {
        can: bool,
        lanes: Vec<crate::mux::Lane>,
        refuse: Option<&'static str>,
        focused: std::sync::Mutex<Vec<String>>,
        listed: std::sync::atomic::AtomicUsize,
        /// While set, the bounded listing the board uses gives up as a slow
        /// herdr does.
        slow: std::sync::atomic::AtomicBool,
        /// While set, the bounded listing fails with an ordinary error.
        broken: std::sync::atomic::AtomicBool,
    }

    impl FocusMux {
        fn with(lanes: Vec<crate::mux::Lane>) -> FocusMux {
            FocusMux {
                can: true,
                lanes,
                ..FocusMux::default()
            }
        }
        fn focused(&self) -> Vec<String> {
            self.focused.lock().unwrap().clone()
        }
    }

    impl crate::mux::Mux for FocusMux {
        fn name(&self) -> &'static str {
            "herdr"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn unavailable(&self) -> String {
            unimplemented!()
        }
        fn resident_while_waiting(&self) -> bool {
            true
        }
        fn list_lanes(&self) -> Result<Vec<crate::mux::Lane>> {
            self.listed
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(self.lanes.clone())
        }
        fn list_lanes_within(&self, limit: std::time::Duration) -> Result<Vec<crate::mux::Lane>> {
            if self.broken.load(std::sync::atomic::Ordering::Relaxed) {
                anyhow::bail!("herdr agent list failed");
            }
            if self.slow.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(crate::mux::ListTimedOut(format!("no answer in {limit:?}")).into());
            }
            self.list_lanes()
        }
        fn can_focus_pane(&self) -> bool {
            self.can
        }
        fn focus_pane(&self, pane_id: &str) -> Result<()> {
            self.focused.lock().unwrap().push(pane_id.to_string());
            match self.refuse {
                Some(stderr) => Err(crate::mux::herdr_refusal(
                    &["pane", "zoom", pane_id, "--on"],
                    "exit status: 1",
                    stderr,
                )),
                None => Ok(()),
            }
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
        fn close_pane(&self, _pane_id: &str) -> Result<()> {
            unimplemented!()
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
        fn interrupt_lane(&self, _name: &str) -> Result<()> {
            unimplemented!()
        }
        fn stop_lane(&self, _name: &str, _pane_id: &str) -> Result<()> {
            unimplemented!()
        }
        fn focus_lane(&self, _name: &str) -> Result<()> {
            unimplemented!()
        }
        fn rename_pane(&self, _pane_id: &str, _label: &str) -> Result<()> {
            unimplemented!()
        }
    }

    /// The pane [`focus_target`] finds for `id`, listing lanes through `mux`.
    fn step_pane(
        repo: &Repo,
        pipelines: &Pipelines,
        tasks: &[crate::task::Task],
        id: &str,
        mux: &dyn crate::mux::Mux,
    ) -> Option<String> {
        focus_target(repo, pipelines, tasks, id, mux, &|| mux.list_lanes().ok())
            .map(|(pane, _)| pane)
    }

    /// Task `id`'s live lane on step `step`, in pane `pane`, in a checkout
    /// of ours: the lane [`live_agent_lane_tasks`] counts.
    fn lane_in(repo: &Repo, id: &str, step: &str, pane: &str) -> crate::mux::Lane {
        crate::mux::Lane {
            pane_id: pane.to_string(),
            ..lane(&format!("{id} · {step}"), &repo.root)
        }
    }

    /// A second reading over an unchanged project with live lanes parses no
    /// `lanes.json` and resolves no worktree path again, and a rewritten
    /// `lanes.json` or a task moved to another worktree is read again on the
    /// very next one. Fails before the caches existed, when every row of every
    /// reading parsed the file and resolved every task's path.
    #[test]
    fn a_second_reading_with_live_lanes_parses_and_resolves_nothing_again() {
        use crate::file_stamp::parsed::{LANES, RESOLVED};
        let count = |counter: &'static std::thread::LocalKey<std::cell::Cell<u32>>| {
            counter.with(|c| c.get())
        };
        let (repo, _root_guard) = fixture("reading-reuses-lanes");
        let pipelines = Pipelines::builtin();
        let ids = ["one", "two", "three"];
        let mut lanes = Vec::new();
        let mut records = std::collections::HashMap::new();
        for (n, id) in ids.iter().enumerate() {
            add_to(&repo, id, &[], Some("implement"), Some(id));
            let worktree = repo.root.join(format!("worktree-{id}"));
            std::fs::create_dir_all(&worktree).unwrap();
            let mut task = repo.task(id).unwrap();
            task.front.worktree_path = Some(worktree);
            task.save().unwrap();
            lanes.push(lane_in(&repo, id, "implement", &format!("w2:p{n}")));
            let name = format!("{id} · implement");
            let record = crate::dispatch::LaneRecord::readopted(
                &repo,
                &name,
                0,
                &crate::usage::LedgerTotals::default(),
            );
            records.insert(name, record);
        }
        crate::dispatch::save_lane_records(&repo, &records).unwrap();
        let mux = FocusMux::with(lanes.clone());
        let tasks = repo.tasks().unwrap();
        let reading = || {
            focusable_ids(&repo, &pipelines, &tasks, ids.iter().copied(), &mux, &lanes);
        };

        reading();
        let (parsed, resolved) = (count(&LANES), count(&RESOLVED));
        assert!(parsed > 0, "the first reading never read lanes.json");
        assert_eq!(resolved, 4, "the checkout and one worktree per task");
        reading();
        assert_eq!(count(&LANES), parsed, "lanes.json was parsed again");
        assert_eq!(count(&RESOLVED), resolved, "a path was resolved again");

        records.remove("one · implement");
        crate::dispatch::save_lane_records(&repo, &records).unwrap();
        reading();
        assert_eq!(count(&LANES), parsed + 1, "the rewrite was not read");

        let moved = repo.root.join("worktree-moved");
        std::fs::create_dir_all(&moved).unwrap();
        let mut task = repo.task("one").unwrap();
        task.front.worktree_path = Some(moved);
        task.save().unwrap();
        let tasks = repo.tasks().unwrap();
        focusable_ids(&repo, &pipelines, &tasks, ids.iter().copied(), &mux, &lanes);
        assert_eq!(
            count(&RESOLVED),
            resolved + 1,
            "the new path was not resolved"
        );
    }

    /// A listing that times out is drawn from the last one that answered, a
    /// failure of any other kind reads as no lanes and keeps that list for
    /// the next reading, and a first reading that times out has nothing to
    /// reuse. Fails without `board_lanes`, which a timed-out listing then
    /// reads as no lanes at all.
    #[test]
    fn a_slow_lane_listing_is_drawn_from_the_last_answer() {
        use std::sync::atomic::Ordering::Relaxed;
        let (repo, _root_guard) = fixture("board-lanes-slow");
        let mux = FocusMux::with(vec![lane_in(&repo, "one", "implement", "w2:p1")]);
        let mut memory = Memory::new();

        mux.slow.store(true, Relaxed);
        assert!(board_lanes(&mux, &mut memory).is_empty());

        mux.slow.store(false, Relaxed);
        let fresh = board_lanes(&mux, &mut memory);
        assert_eq!(fresh.len(), 1);

        mux.slow.store(true, Relaxed);
        let reused = board_lanes(&mux, &mut memory);
        assert_eq!(reused.len(), 1);
        assert_eq!(reused[0].pane_id, "w2:p1");

        mux.slow.store(false, Relaxed);
        mux.broken.store(true, Relaxed);
        assert!(board_lanes(&mux, &mut memory).is_empty());

        mux.slow.store(true, Relaxed);
        mux.broken.store(false, Relaxed);
        assert_eq!(board_lanes(&mux, &mut memory).len(), 1);
    }

    /// A running agent row whose lane is live has a pane to focus, and it is
    /// that lane's, not another task's beside it. The options menu no longer
    /// lists `focus`: `f` does it.
    #[test]
    fn a_live_agent_row_has_its_own_lanes_pane_to_focus() {
        let (repo, _root_guard) = fixture("options-focus-agent");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "running", &[], Some("implement"), Some("running"));
        add_to(&repo, "other", &[], Some("implement"), Some("other"));
        let mux = FocusMux::with(vec![
            lane_in(&repo, "other", "implement", "w2:p9"),
            lane_in(&repo, "running", "implement", "w2:p3"),
        ]);

        assert_eq!(
            row_actions(&repo, &pipelines, "running", &mux).unwrap(),
            [RowAction::Open, RowAction::Pause, RowAction::Restart]
        );
        let tasks = repo.tasks().unwrap();
        assert_eq!(
            step_pane(&repo, &pipelines, &tasks, "running", &mux).as_deref(),
            Some("w2:p3")
        );
    }

    /// A row has no pane to focus wherever `f` would bring nothing forward: a
    /// backend that cannot focus a pane, headless included, a running row's
    /// kept lane, a lane left on a step the task has since moved past, a
    /// paused row with no pane open and a queued one. A paused row whose lane
    /// is still open has one, on every backend that can focus a pane.
    #[test]
    fn a_row_has_a_pane_to_focus_only_when_one_can_be_brought_forward() {
        let (repo, _root_guard) = fixture("options-focus-none");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "running", &[], Some("implement"), Some("running"));
        add_to(&repo, "moved", &[], Some("review"), Some("moved"));
        add_to(&repo, "waiting", &[], None, Some("waiting"));
        for id in ["held", "stranded"] {
            add_to(&repo, id, &[], Some("implement"), Some(id));
            let mut held = repo.task(id).unwrap();
            held.front.parked_from = Some("implement".into());
            held.set_stage(crate::pipeline::PAUSED, Some("parked by hand"));
            held.save().unwrap();
        }
        let lanes = vec![
            lane_in(&repo, "running", "implement", "w2:p3"),
            lane_in(&repo, "moved", "implement", "w2:p4"),
            lane_in(&repo, "held", "implement", "w2:p5"),
        ];
        let lists = |mux: &dyn crate::mux::Mux, id: &str| {
            let tasks = repo.tasks().unwrap();
            step_pane(&repo, &pipelines, &tasks, id, mux).is_some()
        };

        let cannot = FocusMux {
            can: false,
            ..FocusMux::with(lanes.clone())
        };
        for id in ["running", "held"] {
            assert!(!lists(&cannot, id), "{id}: a backend that cannot focus");
        }
        crate::mux::force_headless_for_test();
        let headless = crate::mux::backend(&repo).unwrap();
        for id in ["running", "held"] {
            assert!(!lists(&*headless, id), "{id}: headless");
        }

        let mux = FocusMux::with(lanes);
        assert!(lists(&mux, "running"));
        assert!(lists(&mux, "held"), "a paused row with its lane open");
        for id in ["moved", "waiting", "stranded"] {
            assert!(!lists(&mux, id), "{id}");
        }
        write_kept_record(&repo, "running · implement", true);
        assert!(!lists(&mux, "running"), "a kept lane");
    }

    /// A command step's row has a pane to focus while its run is going and
    /// recorded the pane it landed in, and focuses that pane. A run that
    /// never landed in a pane has none, and neither does a run that has
    /// ended with its pane still on record.
    #[test]
    fn a_paned_command_row_has_its_runs_pane_to_focus() {
        let (repo, _root_guard) = fixture("options-focus-command");
        let pipelines = Pipelines::builtin();
        // `handover` is the default pipeline's command step.
        add_to(&repo, "paned", &[], Some("handover"), Some("paned"));
        add_to(&repo, "bare", &[], Some("handover"), Some("bare"));
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let paned = crate::command_step::Runs::key("handover", "paned");
        let bare = crate::command_step::Runs::key("handover", "bare");
        for key in [&paned, &bare] {
            runs.start(key, "sleep 30", &repo.root, &BTreeMap::new())
                .unwrap();
        }
        runs.record_pane(&paned, "w4:p2").unwrap();
        let mux = FocusMux::with(Vec::new());
        let lists = |id: &str| {
            let tasks = repo.tasks().unwrap();
            step_pane(&repo, &pipelines, &tasks, id, &mux).is_some()
        };

        assert!(lists("paned"));
        assert!(!lists("bare"), "a run with no pane");
        assert!(focus_step(&repo, &pipelines, "paned", &mux).is_none());
        assert_eq!(mux.focused(), ["w4:p2"]);

        runs.stop(&paned);
        runs.stop(&bare);
        assert_ne!(runs.state(&paned), crate::command_step::RunState::Running);
        assert!(!lists("paned"), "an ended run");
    }

    /// Write `lanes.json` with a record for each `(name, started_at, kept)`,
    /// so a test can order a task's lanes by when they started.
    fn write_lane_records(repo: &Repo, records: &[(&str, i64, bool)]) {
        let records: serde_json::Map<String, serde_json::Value> = records
            .iter()
            .map(|(name, started_at, kept)| {
                let record = serde_json::json!({
                    "started_at": started_at,
                    "last_progress": started_at,
                    "output_hash": 0,
                    "kept": kept,
                });
                (name.to_string(), record)
            })
            .collect();
        std::fs::write(
            repo.lanes_file(),
            serde_json::Value::from(records).to_string(),
        )
        .unwrap();
    }

    /// A paused, blocked or hook_failed row has a pane to focus, and
    /// `focus_step` zooms the task's open pane that started last, counting
    /// kept agent lanes and recorded command panes alike. Another task's
    /// newer lane, and one of this task's outside every checkout of ours, are
    /// never picked.
    /// `pause`'s own lookup still finds the running task's lane alone.
    #[test]
    fn a_stopped_row_focuses_its_newest_open_pane() {
        let (repo, _root_guard) = fixture("options-focus-stopped");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "running", &[], Some("implement"), Some("running"));
        add_to(&repo, "parked", &[], Some("review"), Some("parked"));
        let mut parked = repo.task("parked").unwrap();
        parked.front.parked_from = Some("review".into());
        parked.set_stage(crate::pipeline::PAUSED, Some("parked by hand"));
        parked.save().unwrap();
        add_to(&repo, "stuck", &[], Some("review"), Some("stuck"));
        let mut stuck = repo.task("stuck").unwrap();
        stuck.front.blocked_from = Some("review".into());
        stuck.set_stage(crate::pipeline::BLOCKED, Some("blocked by hand"));
        stuck.save().unwrap();
        add_to(&repo, "hooked", &[], Some("review"), Some("hooked"));
        let mut hooked = repo.task("hooked").unwrap();
        hooked.set_stage(crate::pipeline::HOOK_FAILED, Some("hook failed"));
        hooked.save().unwrap();

        let now = jiff::Timestamp::now().as_second();
        write_lane_records(
            &repo,
            &[
                ("running · implement", now - 50, false),
                ("parked · plan", now - 300, true),
                ("parked · implement", now - 200, true),
                ("parked · review", now - 100, false),
                ("other · review", now + 500, true),
                ("stuck · implement", now - 100, true),
                ("hooked · review", now - 100, true),
            ],
        );
        let elsewhere = crate::mux::Lane {
            pane_id: "w9:p9".to_string(),
            ..lane("parked · review", Path::new("/elsewhere/checkout"))
        };
        let mux = FocusMux::with(vec![
            lane_in(&repo, "running", "implement", "w2:p1"),
            lane_in(&repo, "parked", "plan", "w2:p2"),
            lane_in(&repo, "parked", "review", "w2:p4"),
            lane_in(&repo, "parked", "implement", "w2:p3"),
            lane_in(&repo, "other", "review", "w2:p8"),
            elsewhere,
            lane_in(&repo, "stuck", "implement", "w3:p1"),
            lane_in(&repo, "hooked", "review", "w3:p2"),
        ]);
        let tasks = repo.tasks().unwrap();
        let pane = |id: &str| step_pane(&repo, &pipelines, &tasks, id, &mux);

        assert_eq!(
            row_actions(&repo, &pipelines, "parked", &mux).unwrap(),
            [RowAction::Open, RowAction::Restart, RowAction::Unqueue]
        );
        assert_eq!(pane("parked").as_deref(), Some("w2:p4"));
        assert_eq!(pane("stuck").as_deref(), Some("w3:p1"));
        assert_eq!(pane("hooked").as_deref(), Some("w3:p2"));
        assert!(focus_step(&repo, &pipelines, "parked", &mux).is_none());
        assert_eq!(mux.focused(), ["w2:p4"]);

        // A command pane recorded now started after every lane above.
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        runs.record_pane(
            &crate::command_step::Runs::key("handover", "parked"),
            "w4:p2",
        )
        .unwrap();
        assert_eq!(pane("parked").as_deref(), Some("w4:p2"));

        let running = tasks.iter().position(|t| t.id() == "running").unwrap();
        assert_eq!(
            live_agent_lane_tasks(&repo, &tasks, &pipelines, &mux.lanes),
            [running],
            "pause interrupts the running lane alone"
        );
    }

    /// On a stopped row a refused zoom says the pane may have been closed and
    /// nothing after it: here the pane a command run recorded, which was
    /// closed by hand and left its record pointing at nothing.
    #[test]
    fn a_refused_focus_on_a_stopped_row_gives_no_advice() {
        let (repo, _root_guard) = fixture("focus-refused-stopped");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "parked", &[], Some("handover"), Some("parked"));
        let mut parked = repo.task("parked").unwrap();
        parked.front.parked_from = Some("handover".into());
        parked.set_stage(crate::pipeline::PAUSED, Some("parked by hand"));
        parked.save().unwrap();
        crate::command_step::Runs::new(&repo.commands_dir())
            .record_pane(
                &crate::command_step::Runs::key("handover", "parked"),
                "w2:p3",
            )
            .unwrap();
        let refusing = FocusMux {
            refuse: Some(r#"{"error":{"code":"pane_not_found","message":"no pane w2:p3"}}"#),
            ..FocusMux::with(Vec::new())
        };

        let notice = focus_step(&repo, &pipelines, "parked", &refusing).unwrap();
        assert_eq!(refusing.focused(), ["w2:p3"]);
        assert_eq!(notice.title, "focus");
        assert_eq!(
            notice.text,
            "f: herdr pane zoom w2:p3 --on: no pane w2:p3\n\n\
             The step's pane may have been closed."
        );
    }

    /// A blocked row an unblocker lane is working on keeps the running row's
    /// rule: `focus` zooms that live lane, not the task's newer kept pane,
    /// and a refused zoom still names `restart`.
    #[test]
    fn a_staffed_blocked_row_focuses_its_unblocker_lane() {
        let (repo, _root_guard) = fixture("options-focus-unblocker");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "stuck", &[], Some("implement"), Some("stuck"));
        let mut stuck = repo.task("stuck").unwrap();
        stuck.front.blocked_from = Some("implement".into());
        stuck.set_stage(crate::pipeline::BLOCKED, Some("blocked by hand"));
        stuck.save().unwrap();
        let now = jiff::Timestamp::now().as_second();
        write_lane_records(
            &repo,
            &[
                ("stuck · blocked", now - 500, false),
                ("stuck · implement", now - 100, true),
            ],
        );
        let lanes = vec![
            lane_in(&repo, "stuck", "implement", "w2:p3"),
            lane_in(&repo, "stuck", "blocked", "w2:p5"),
        ];
        let tasks = repo.tasks().unwrap();

        let mux = FocusMux::with(lanes.clone());
        assert_eq!(
            step_pane(&repo, &pipelines, &tasks, "stuck", &mux).as_deref(),
            Some("w2:p5")
        );

        let refusing = FocusMux {
            refuse: Some(r#"{"error":{"code":"pane_not_found","message":"no pane w2:p5"}}"#),
            ..FocusMux::with(lanes)
        };
        let notice = focus_step(&repo, &pipelines, "stuck", &refusing).unwrap();
        assert_eq!(refusing.focused(), ["w2:p5"]);
        assert_eq!(
            notice.text,
            "f: herdr pane zoom w2:p5 --on: no pane w2:p5\n\n\
             The step's pane may have been closed. restart in the options \
             menu starts the step again in a new pane."
        );
    }

    /// The menu on a running row with a `plan:` and a live lane draws no
    /// `focus`: `pause` sits straight over `restart`. Fails before the
    /// change: `focus` was drawn between them.
    #[test]
    fn the_options_menu_on_a_live_row_draws_no_focus() {
        let (repo, _root_guard) = fixture("options-focus-drawn");
        let pipelines = Pipelines::builtin();
        add_to(
            &repo,
            "state-word-only",
            &[],
            Some("implement"),
            Some("board"),
        );
        set_plan(&repo, "state-word-only", Some("/plans/board.html"));
        let mux = FocusMux::with(vec![lane_in(
            &repo,
            "state-word-only",
            "implement",
            "w2:p3",
        )]);
        let menu = OptionsMenu {
            id: "state-word-only".to_string(),
            name: "state-word-only".to_string(),
            items: row_actions(&repo, &pipelines, "state-word-only", &mux).unwrap(),
            cursor: 0,
            group: None,
        };
        let rows: Vec<String> = options_panel(&menu)
            .iter()
            .map(|line| line.trim_end_matches('│').trim_end().to_string())
            .collect();
        assert_eq!(
            rows,
            [
                format!("{TOP_LEFT}─ state-word-only {}{TOP_RIGHT}", "─".repeat(15)),
                "│  > open task".to_string(),
                "│    open plan".to_string(),
                "│    pause".to_string(),
                "│    restart".to_string(),
                "│".to_string(),
                "│  [enter] confirm   [esc] close".to_string(),
                format!("{BOTTOM_LEFT}{}{BOTTOM_RIGHT}", "─".repeat(33)),
            ]
        );
    }

    /// A herdr refusal of the zoom comes back as a popup titled `focus`:
    /// the error on an `f:` line, then what to do instead. A lane that has
    /// ended since the last reading gets nothing focused and no popup.
    #[test]
    fn a_refused_focus_names_the_error_and_restart() {
        let (repo, _root_guard) = fixture("focus-refused");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "running", &[], Some("implement"), Some("running"));
        let refusing = FocusMux {
            // What the herdr double in `scripts/e2e/herdr-stub.sh` writes for
            // a pane it does not know.
            refuse: Some(r#"{"error":{"code":"pane_not_found","message":"no pane w2:p3"}}"#),
            ..FocusMux::with(vec![lane_in(&repo, "running", "implement", "w2:p3")])
        };

        let notice = focus_step(&repo, &pipelines, "running", &refusing).unwrap();
        assert_eq!(refusing.focused(), ["w2:p3"]);
        assert_eq!(notice.title, "focus");
        assert_eq!(
            notice.text,
            "f: herdr pane zoom w2:p3 --on: no pane w2:p3\n\n\
             The step's pane may have been closed. restart in the options \
             menu starts the step again in a new pane."
        );

        let gone = FocusMux::with(Vec::new());
        assert!(focus_step(&repo, &pipelines, "running", &gone).is_none());
        assert!(gone.focused().is_empty());
    }

    /// The footer's set of focusable rows is worked out from one lane list
    /// the reading already holds: with several agent and stopped rows on the
    /// board, the multiplexer is asked for no lanes at all. Fails before the
    /// change: each row listed lanes again.
    #[test]
    fn the_focusable_rows_are_worked_out_from_the_readings_own_lanes() {
        let (repo, _root_guard) = fixture("focusable-one-list");
        let pipelines = Pipelines::builtin();
        for id in ["a", "b", "c"] {
            add_to(&repo, id, &[], Some("implement"), Some(id));
        }
        add_to(&repo, "held", &[], Some("implement"), Some("held"));
        let mut held = repo.task("held").unwrap();
        held.front.parked_from = Some("implement".into());
        held.set_stage(crate::pipeline::PAUSED, Some("parked by hand"));
        held.save().unwrap();
        let lanes = vec![
            lane_in(&repo, "a", "implement", "w2:p1"),
            lane_in(&repo, "c", "implement", "w2:p3"),
            lane_in(&repo, "held", "implement", "w2:p4"),
        ];
        let mux = FocusMux::with(Vec::new());
        let tasks = repo.tasks().unwrap();

        let found = focusable_ids(
            &repo,
            &pipelines,
            &tasks,
            ["a", "b", "c", "held"].into_iter(),
            &mux,
            &lanes,
        );
        assert_eq!(found, BTreeSet::from(["a", "c", "held"].map(String::from)));
        assert_eq!(mux.listed.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    /// `f` on a row with no pane to find does nothing and opens no popup —
    /// here headless, which has no pane to focus — and so does `f` with no
    /// cursor. The pane is asked for again when the key is pressed, not
    /// trusted from the reading that drew the footer.
    #[test]
    fn f_with_no_pane_found_does_nothing() {
        let (repo, _root_guard) = fixture("focus-nothing-found");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add_to(&repo, "running", &[], Some("implement"), Some("running"));

        let mut board = Board::for_test();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('f'))
            .unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing), "no cursor");
        board.cursor = Some("running".to_string());
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('f'))
            .unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing));
    }

    /// `[f] focus` is drawn between `[r] resume` and `[o] task options` while
    /// the cursor's row is in the reading's `focusable` set, and never with no
    /// cursor or on a row outside it. Painting reads that stored answer and
    /// asks no multiplexer: the repo here is headless, which cannot focus
    /// anything and would never have answered yes. Fails before the change:
    /// the board had no `f` pair.
    #[test]
    fn the_key_hint_draws_focus_only_for_a_focusable_cursor_row() {
        let (repo, _root_guard) = fixture("key-hint-focus");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        let _terminal = crate::screen::test_terminal((100, 30));
        let mut snapshot = full_board();
        let id = snapshot.rows[0].id.clone();
        let other = snapshot.rows[1].id.clone();
        snapshot.focusable.insert(id.clone());
        let keys = |cursor: Option<&str>| {
            let frame = strip(&paint(
                &repo,
                &pipelines,
                true,
                true,
                &snapshot,
                cursor,
                &BTreeSet::new(),
                true,
                None,
                None,
            ));
            frame.lines().last().unwrap().trim().to_string()
        };

        let focus = keys(Some(&id));
        assert!(
            focus.contains("[f] focus   [o] task options"),
            "focus sits just before options: {focus}"
        );
        assert!(!keys(Some(&other)).contains("[f] focus"));
        assert!(!keys(None).contains("[f] focus"));
    }

    /// A cursor on a collapsed group's row speaks for the group's lead task,
    /// not its first: the key line draws `[r] resume` for a paused lead
    /// though the first task cannot resume, and the task panel describes the
    /// lead and names it in its title. `[f] focus` is never drawn there, even
    /// with the first task focusable, and `[o] group options` only once one
    /// of the group's tasks names a plan. With the group open, the same cursor
    /// on the first task draws that task's own keys and panel again, with
    /// `[o] task options`.
    #[test]
    fn a_collapsed_row_draws_its_lead_tasks_resume_and_panel_and_no_focus() {
        let (repo, _root_guard) = fixture("collapsed-row-keys");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        let _terminal = crate::screen::test_terminal((100, 30));
        let mut snapshot = full_board();
        let id = snapshot.rows[0].id.clone();
        snapshot.focusable.insert(id.clone());
        snapshot.rows[1].state = State::Paused;
        snapshot.rows[1].resumable = true;
        let lead = snapshot.rows[1].id.clone();
        let group = snapshot.rows[0].group().to_string();
        let frame = |snapshot: &Snapshot, collapsed: &BTreeSet<String>| {
            strip(&paint_at(
                &repo,
                &pipelines,
                true,
                true,
                snapshot,
                Some(&id),
                collapsed,
                true,
                None,
                None,
                None,
            ))
        };
        let folded_group = BTreeSet::from([group.clone()]);

        let folded = frame(&snapshot, &folded_group);
        assert!(
            folded
                .lines()
                .any(|line| line.starts_with(&format!("▸▌{group}"))),
            "{folded}"
        );
        let keys = folded.lines().last().unwrap();
        assert!(keys.contains("[r] resume"), "the lead resumes: {keys}");
        for pair in ["[f] focus", "[o] "] {
            assert!(!keys.contains(pair), "{pair} on a collapsed row: {keys}");
        }
        assert!(
            folded.contains(&format!("details current selected task · {lead}")),
            "{folded}"
        );

        // A plan on any of the group's tasks, here neither its first nor
        // its lead, brings back the `o` pair, named for the group's menu.
        let mut planned = full_board();
        planned.rows[1].state = State::Paused;
        planned.details.insert(
            snapshot.rows[2].id.clone(),
            view::TaskDetails {
                pipeline: snapshot.rows[2].pipeline.clone(),
                version: None,
                step: None,
                stops: None,
                complexity: None,
                planned: true,
            },
        );
        let keys = frame(&planned, &folded_group);
        let keys = keys.lines().last().unwrap();
        assert!(keys.contains("[o] group options"), "{keys}");

        let open = frame(&snapshot, &BTreeSet::new());
        let keys = open.lines().last().unwrap();
        assert!(!keys.contains("[r] resume"), "{keys}");
        for pair in ["[f] focus", "[o] task options"] {
            assert!(keys.contains(pair), "{pair} on a task row: {keys}");
        }
        assert!(
            open.contains(&format!("details current selected task · {id}")),
            "{open}"
        );
    }

    /// The menu is a popup titled with the task's id, its items named by
    /// what they do straight under the title, the cursor on the first,
    /// closed on `[enter] confirm   [esc] close`. `↓` moves the cursor and
    /// holds at the last item; a menu with nothing in it — a row whose task
    /// is in neither the queue nor the archive — says so over `[esc] close`,
    /// and `enter` there leaves it open.
    #[test]
    fn the_options_menu_draws_its_items_under_the_task_id() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("options-drawn");
        let pipelines = Pipelines::builtin();
        add(&repo, "cart-empty-state", &[], Some("implement"));

        let mut board = Board::for_test();
        board.cursor = Some("cart-empty-state".to_string());
        board.on_key(&repo, &pipelines, Key::Char('o')).unwrap();
        let rows = |board: &Board| -> Vec<String> {
            board
                .mode
                .panel()
                .unwrap()
                .iter()
                .map(|line| line.trim_end_matches('│').trim_end().to_string())
                .collect()
        };
        assert_eq!(
            rows(&board),
            [
                format!("{TOP_LEFT}─ cart-empty-state {}{TOP_RIGHT}", "─".repeat(14)),
                "│  > open task".to_string(),
                "│    pause".to_string(),
                "│    restart".to_string(),
                "│".to_string(),
                "│  [enter] confirm   [esc] close".to_string(),
                format!("{BOTTOM_LEFT}{}{BOTTOM_RIGHT}", "─".repeat(33)),
            ]
        );
        for _ in 0..3 {
            board.on_key(&repo, &pipelines, Key::Down).unwrap();
        }
        assert_eq!(rows(&board)[3], "│  > restart");

        board.on_key(&repo, &pipelines, Key::Esc).unwrap();
        board.cursor = Some("gone".to_string());
        board.on_key(&repo, &pipelines, Key::Char('o')).unwrap();
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        assert_eq!(
            rows(&board),
            [
                format!("{TOP_LEFT}─ gone {}{TOP_RIGHT}", "─".repeat(15)),
                "│  nothing to do here".to_string(),
                "│".to_string(),
                "│  [esc] close".to_string(),
                format!("{BOTTOM_LEFT}{}{BOTTOM_RIGHT}", "─".repeat(22)),
            ]
        );
        board.on_key(&repo, &pipelines, Key::Esc).unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing));
    }

    /// A running task with a `plan:` draws `open plan` straight under `open
    /// task`, the cursor moved onto it; a queued task with none draws `open
    /// task` and no `open plan`.
    #[test]
    fn the_options_menu_draws_open_plan_under_open_task() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("options-drawn-plan");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "cart-totals", &[], Some("implement"), Some("cart"));
        set_plan(&repo, "cart-totals", Some("/plans/2026-10-17-cart.html"));
        add_to(&repo, "checkout-receipt", &[], None, Some("checkout"));

        let mut board = Board::for_test();
        let mut drawn = |id: &str, keys: &[Key]| -> Vec<String> {
            board.cursor = Some(id.to_string());
            board.on_key(&repo, &pipelines, Key::Char('o')).unwrap();
            for key in keys {
                board.on_key(&repo, &pipelines, *key).unwrap();
            }
            let rows = board.mode.panel().unwrap();
            board.on_key(&repo, &pipelines, Key::Esc).unwrap();
            rows
        };
        assert_eq!(
            drawn("cart-totals", &[Key::Down]),
            [
                format!("{TOP_LEFT}─ cart-totals {}{TOP_RIGHT}", "─".repeat(19)),
                "│    open task                    │".to_string(),
                "│  > open plan                    │".to_string(),
                "│    pause                        │".to_string(),
                "│    restart                      │".to_string(),
                "│                                 │".to_string(),
                "│  [enter] confirm   [esc] close  │".to_string(),
                format!("{BOTTOM_LEFT}{}{BOTTOM_RIGHT}", "─".repeat(33)),
            ]
        );
        assert_eq!(
            drawn("checkout-receipt", &[]),
            [
                format!("{TOP_LEFT}─ checkout-receipt {}{TOP_RIGHT}", "─".repeat(14)),
                "│  > open task                    │".to_string(),
                "│    pause                        │".to_string(),
                "│    unqueue                      │".to_string(),
                "│                                 │".to_string(),
                "│  [enter] confirm   [esc] close  │".to_string(),
                format!("{BOTTOM_LEFT}{}{BOTTOM_RIGHT}", "─".repeat(33)),
            ]
        );
    }

    /// A paused task offers the resume key only once its own dependencies
    /// have finished — the same rule that let it start at all, checked again
    /// because a board reads the graph fresh rather than trusting that a
    /// task already past `queued` must still pass it.
    #[test]
    fn a_paused_row_is_not_resumable_while_its_own_dependency_is_unfinished() {
        let (repo, _root_guard) = fixture("resume-deps");
        let pipelines = Pipelines::builtin();
        add(&repo, "blocker", &[], Some("implement"));
        add(&repo, "gate-board", &["blocker"], None);
        let mut task = repo.task("gate-board").unwrap();
        task.front.paused_at = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "gate-board").unwrap();

        assert!(!row.resumable, "{}", row.next);
        assert_eq!(row.next, "→ review");
    }

    /// A paused task whose `paused_at` names a step the pipeline does not
    /// have has nowhere to send it. The row names the step it lost rather than
    /// going blank, and the key follows whether the row is resumable.
    #[test]
    fn a_paused_row_with_no_named_step_still_says_something() {
        let (repo, _root_guard) = fixture("paused-no-step");
        let pipelines = Pipelines::builtin();
        add(&repo, "blocker", &[], Some("implement"));
        add_to(&repo, "free", &[], None, Some("free"));
        add(&repo, "held", &["blocker"], None);
        for id in ["free", "held"] {
            let mut task = repo.task(id).unwrap();
            task.front.paused_at = Some("no-such-step".into());
            task.set_stage(crate::pipeline::PAUSED, None);
            task.save().unwrap();
        }

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let free = rows.iter().find(|r| r.id == "free").unwrap();
        assert!(free.resumable);
        let lost = "stopped at `no-such-step`, which `default` no longer defines";
        assert_eq!(free.next, lost);
        let held = rows.iter().find(|r| r.id == "held").unwrap();
        assert!(!held.resumable);
        assert_eq!(held.next, lost);
    }

    /// A paused task offers the resume key only once no lane of its own is
    /// mid-turn — a held pane a person is actively typing into, or an agent
    /// still running in it. Settled again, the same row is resumable.
    #[test]
    fn a_paused_row_is_not_resumable_while_its_lane_is_busy() {
        let (repo, _root_guard) = fixture("resume-busy");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "gate-board", &[], None, Some("gate-board"));
        let mut task = repo.task("gate-board").unwrap();
        task.front.paused_at = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());

        // Held pane, still working — the lane keeps the name of the step it
        // paused at, not `paused` itself, which never starts a lane of its
        // own.
        let mut busy = lane("gate-board · implement", &repo.root);
        busy.status = crate::mux::LaneStatus::Working;
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[busy],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "gate-board").unwrap();
        assert!(!row.resumable, "{}", row.next);
        assert_eq!(row.next, "→ review");

        // Same pane, settled: the round is over and the key comes back.
        let mut settled = lane("gate-board · implement", &repo.root);
        settled.status = crate::mux::LaneStatus::Done;
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[settled],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "gate-board").unwrap();
        assert!(row.resumable, "{}", row.next);
        assert_eq!(row.next, "[r] → review");
    }

    /// A row parked by a person's own Escape or the board's `pause`
    /// (`parked_from` set, `escalated: false`) is a different case from a
    /// gate: its own lane is expected to still be alive, typed into or
    /// working away, and `r` has to reach it anyway — bug gh group
    /// `parked-task-resume`'s "`r` does nothing" case. A gate's row still
    /// follows `a_paused_row_is_not_resumable_while_its_lane_is_busy`'s rule
    /// unchanged; this is the one shape that does not.
    #[test]
    fn a_parked_row_is_resumable_even_while_its_lane_is_working_or_blocked() {
        let (repo, _root_guard) = fixture("resume-parked-busy");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "gate-board", &[], None, Some("gate-board"));
        let mut task = repo.task("gate-board").unwrap();
        task.front.parked_from = Some("implement".into());
        task.front.escalated = false;
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());

        let mut working = lane("gate-board · implement", &repo.root);
        working.status = crate::mux::LaneStatus::Working;
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[working],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "gate-board").unwrap();
        assert!(
            row.resumable,
            "a parked row's own lane being Working must not hide the key: {}",
            row.next
        );

        let mut blocked = lane("gate-board · implement", &repo.root);
        blocked.status = crate::mux::LaneStatus::Blocked;
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[blocked],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "gate-board").unwrap();
        assert!(row.resumable, "nor Blocked: {}", row.next);
    }

    /// A blocked row that is actually parked for a person — nobody staffs
    /// that step — follows the same dependency and busy-lane rule as a
    /// paused one for whether the key does anything, and now says so the
    /// same way a paused row does: the key, then the arrow.
    #[test]
    fn a_parked_blocked_row_is_resumable_by_the_same_rule_as_a_paused_one() {
        let (repo, _root_guard) = fixture("resume-blocked");
        let pipelines = unstaffed_builtin();
        add(&repo, "wall", &[], None);
        let mut task = repo.task("wall").unwrap();
        task.front.blocked_from = Some("implement".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "wall").unwrap();

        assert!(row.resumable, "{}", row.next);
        assert_eq!(row.next, "[r] → implement");
    }

    /// A task paused by a `--pause`, `--fail` or `--block` from `blocked` —
    /// told apart from an ordinary gate by `blocked_from` naming the same
    /// step as `paused_at` — reads its NEXT column as the step it blocked on,
    /// not past it: `paused_next`'s cleared-block branch now passes
    /// `takes_over: false` to `cleared_block_target`, the same rule
    /// `resume_road` resumes it by.
    #[test]
    fn a_cleared_block_row_names_the_step_it_blocked_on_not_past_it() {
        let (repo, _root_guard) = fixture("paused-cleared-block");
        let pipelines = Pipelines::builtin();
        add(&repo, "wall", &[], None);
        let mut task = repo.task("wall").unwrap();
        task.front.blocked_from = Some("implement".into());
        task.front.paused_at = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "wall").unwrap();

        assert_eq!(
            row.next, "[r] → implement",
            "never past `implement`, unlike an ordinary gate's own `on_pass`"
        );
    }

    /// `r` then `enter` on a paused row goes through exactly the code
    /// `spoolway release` runs: the task moves off `paused` onto its gate's
    /// `on_pass` destination, with `paused_at` cleared.
    #[test]
    fn r_on_a_resumable_paused_row_releases_it() {
        let (repo, _root_guard) = fixture("resume-key-release");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "gate-board", &[], None, Some("gate-board"));
        let mut task = repo.task("gate-board").unwrap();
        task.front.paused_at = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("gate-board"));
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('r'))
            .unwrap();
        assert!(matches!(board.mode, BoardMode::ResumePicker(_)));
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();

        let task = repo.task("gate-board").unwrap();
        assert_eq!(task.stage(), "review", "{}", task.stage());
        assert_eq!(task.front.paused_at, None);
    }

    /// A blocked row's `[r]` hint names the step `spoolway resume` actually
    /// sends the task to: the step it stopped on, not the one a pass from it
    /// would reach.
    #[test]
    fn a_blocked_rows_resume_hint_names_the_step_resume_goes_to() {
        let (repo, _root_guard) = fixture("blocked-hint-matches-resume");
        let pipelines = unstaffed_builtin();
        add(&repo, "wall", &[], None);
        let mut task = repo.task("wall").unwrap();
        task.front.blocked_from = Some("implement".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "wall").unwrap();

        let pipeline = pipelines.pipelines.get("default").unwrap();
        let goes_to = crate::commands::resume_target(&task, pipeline);
        assert_eq!(
            row.next,
            format!("[r] → {goes_to}"),
            "the hint and `spoolway resume` must agree"
        );
    }

    /// A parked block still waiting on a dependency has no key to offer yet,
    /// and still names the step `spoolway resume` will send it to.
    #[test]
    fn a_parked_block_not_yet_resumable_names_the_same_step_as_when_ready() {
        let (repo, _root_guard) = fixture("blocked-not-ready");
        let pipelines = unstaffed_builtin();
        add(&repo, "base", &[], None);
        add(&repo, "wall", &["base"], None);
        let mut task = repo.task("wall").unwrap();
        task.front.blocked_from = Some("implement".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        let rows = rows(&repo, &pipelines).unwrap();
        let row = rows.iter().find(|r| r.id == "wall").unwrap();
        assert!(!row.resumable, "{}", row.next);
        assert_eq!(row.next, "→ implement");
    }

    /// A task on a stage its pipeline lacks reads as an unknown step, not as
    /// a blocked one: nothing on that row can be resumed.
    #[test]
    fn a_row_on_an_unknown_step_is_not_blocked() {
        let (repo, _root_guard) = fixture("unknown-step-row");
        let pipelines = Pipelines::builtin();
        add(&repo, "lost", &[], None);
        let mut task = repo.task("lost").unwrap();
        task.set_stage("nowhere", None);
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "lost").unwrap();
        assert!(matches!(row.state, State::Unknown));
        assert_eq!(row.state.word(), "● unknown");
        assert!(!row.resumable);
    }

    /// `r` then `enter` on a blocked row goes through exactly the code
    /// `spoolway unblock` runs: the task resumes at the step it stopped on,
    /// with `blocked_from` cleared.
    #[test]
    fn r_on_a_resumable_blocked_row_unblocks_it() {
        let (repo, _root_guard) = fixture("resume-key-unblock");
        let pipelines = unstaffed_builtin();
        add(&repo, "wall", &[], None);
        let mut task = repo.task("wall").unwrap();
        task.front.blocked_from = Some("implement".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('r'))
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();

        let task = repo.task("wall").unwrap();
        assert_eq!(task.stage(), "implement", "{}", task.stage());
        assert_eq!(task.front.blocked_from, None);
    }

    /// `r` on a task parked before it ever started — no `paused_at`,
    /// `parked_from` or `blocked_from` at all, exactly what `park` leaves on
    /// a task still on `queued` — still resumes it, back onto `queued` where
    /// the dependency and hook gates apply again (jobs review finding 1):
    /// `resume_task`'s guard reads `stage()`, not the three fields, exactly
    /// so this case is never mistaken for "nothing to resume".
    #[test]
    fn r_on_a_task_parked_before_it_started_puts_it_back_on_queued() {
        let (repo, _root_guard) = fixture("resume-key-queued-park");
        let pipelines = Pipelines::builtin();
        add(&repo, "never-run", &[], None);
        let mut task = repo.task("never-run").unwrap();
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("never-run"));
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('r'))
            .unwrap();

        let task = repo.task("never-run").unwrap();
        assert_eq!(task.stage(), crate::pipeline::QUEUED, "{}", task.stage());
        assert_eq!(task.front.parked_from, None);
        assert_eq!(task.front.resume, None);
    }

    /// A row parked off `queued` has no step of its own to check a
    /// dependency or a lane against — `resumable` reads `true` outright, and
    /// NEXT says so plainly, even while the dependency that would have gated
    /// it on `queued` is still unfinished. The complement of
    /// [`a_paused_row_is_not_resumable_while_its_own_dependency_is_unfinished`],
    /// which is about a row with a real step to check.
    #[test]
    fn a_row_parked_off_queued_is_resumable_however_its_dependency_stands() {
        let (repo, _root_guard) = fixture("resume-queued-park-deps");
        let pipelines = Pipelines::builtin();
        add(&repo, "blocker", &[], Some("implement"));
        add(&repo, "never-run", &["blocker"], None);
        let mut task = repo.task("never-run").unwrap();
        park(&mut task, "paused from the board", false);
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "never-run").unwrap();

        assert!(row.resumable, "{}", row.next);
        assert_eq!(row.next, "→ queued — [r] resumes it");
    }

    /// `R` is no longer bound: a paused gate and a park beside it both stay
    /// exactly where they were, and no panel opens.
    #[test]
    fn shift_r_does_nothing() {
        let (repo, _root_guard) = fixture("shift-r-unbound");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "gate-board", &[], None, Some("gate-board"));
        let mut gated = repo.task("gate-board").unwrap();
        gated.front.paused_at = Some("implement".into());
        gated.set_stage(crate::pipeline::PAUSED, None);
        gated.save().unwrap();
        add_to(&repo, "quiet-pane", &[], None, Some("quiet-pane"));
        let mut parked = repo.task("quiet-pane").unwrap();
        parked.front.parked_from = Some("review".into());
        parked.set_stage(crate::pipeline::PAUSED, None);
        parked.save().unwrap();

        let mut board = Board::for_test();
        board.cursor = Some("gate-board".to_string());
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('R'))
            .unwrap();

        assert!(matches!(board.mode, BoardMode::Browsing));
        for id in ["gate-board", "quiet-pane"] {
            assert_eq!(repo.task(id).unwrap().stage(), crate::pipeline::PAUSED);
        }
    }

    /// `r` on a row whose own rule says it is not resumable does
    /// nothing: the task stays exactly where it was.
    #[test]
    fn r_on_a_row_that_is_not_resumable_does_nothing() {
        let (repo, _root_guard) = fixture("resume-key-refused");
        let pipelines = Pipelines::builtin();
        add(&repo, "blocker", &[], Some("implement"));
        add(&repo, "gate-board", &["blocker"], None);
        let mut task = repo.task("gate-board").unwrap();
        task.front.paused_at = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('r'))
            .unwrap();

        assert!(matches!(board.mode, BoardMode::Browsing), "no picker opens");
        let task = repo.task("gate-board").unwrap();
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("implement"));
    }

    /// `enter` and `q` are read while browsing but do nothing: resuming now
    /// belongs to `r`, and quitting to `ctrl-c` alone.
    #[test]
    fn enter_and_q_are_ignored_while_browsing() {
        let (repo, _root_guard) = fixture("enter-and-q-ignored");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "gate-board", &[], None, Some("gate-board"));
        let mut task = repo.task("gate-board").unwrap();
        task.front.paused_at = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('q'))
            .unwrap();

        // Resumable and gated, so a `enter` or `q` that secretly still acted
        // would have moved it past `implement` or opened a panel over it.
        let task = repo.task("gate-board").unwrap();
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.paused_at.as_deref(), Some("implement"));
        let frame = board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        // A popup is a full box, so its right corner is what says one is
        // open: the task panel under the table opens on the same `╭─` but
        // leaves its right side open.
        assert!(!frame.contains(TOP_RIGHT), "{frame}");
    }

    /// A popup taller than the frame under it — the dispatch tab's warnings
    /// over an empty queue — still draws whole, down to its key line: the
    /// frame grows blank rows for it rather than cutting it off.
    #[test]
    fn a_popup_taller_than_the_frame_still_draws_its_key_line() {
        let (repo, _root_guard) = fixture("popup-taller-than-frame");
        let pipelines = Pipelines::builtin();
        let body: Vec<String> = (0..40).map(|i| format!("finding {i}")).collect();
        let panel = crate::screen::panel("before dispatching", &body, "[enter] its own key");

        let mut board = Board::for_test();
        let frame = board
            .hosted_frame(&repo, &pipelines, false, Some(&panel), false)
            .unwrap();
        assert!(frame.contains("finding 39"), "{frame}");
        assert!(frame.contains("[enter] its own key"), "{frame}");
    }

    /// Inside the dispatch tab the board draws in an untitled box,
    /// and a popup the tab opens still lands on it: every row of the box,
    /// the popup's included, ends in the box's right border, and the key
    /// line stays under the bottom border. It keeps `enter` under a popup
    /// that passes keys through, and drops it under one that reads them.
    #[test]
    fn a_hosted_board_draws_in_a_box_and_a_popup_lands_inside_it() {
        let (repo, _root_guard) = fixture("hosted-board-boxed");
        let pipelines = Pipelines::builtin();
        add(&repo, "boxed-row", &[], None);
        let _hosting = crate::screen::shell::Hosting::open(crate::screen::shell::Tab::Dispatch);
        let mut board = Board::for_test();
        let width = pane_width() + 2;
        let panel = crate::screen::panel("a popup", &["over it".into()], &crate::screen::confirm());
        // No popup, then one that passes keys through, then one that reads
        // them: `Some` holds whether it reads keys.
        for popup in [None, Some(false), Some(true)] {
            let frame = board
                .hosted_frame(
                    &repo,
                    &pipelines,
                    false,
                    popup.map(|_| panel.as_slice()),
                    popup != Some(true),
                )
                .unwrap();
            let lines: Vec<String> = frame.lines().map(strip_ansi).collect();
            assert!(lines[0].starts_with(&format!("{TOP_LEFT}──")), "{frame}");
            let bottom = lines
                .iter()
                .position(|l| l.starts_with(BOTTOM_LEFT))
                .unwrap();
            for line in &lines[..=bottom] {
                assert_eq!(line.chars().count(), width, "{line:?}");
            }
            for line in &lines[1..bottom] {
                assert!(line.starts_with('│') && line.ends_with('│'), "{line:?}");
            }
            assert_eq!(
                lines[bottom + 1].contains("[enter] start dispatching"),
                popup != Some(true),
                "{frame}"
            );
            assert!(lines[bottom + 1].contains("[o] task options"), "{frame}");
            if popup.is_some() {
                assert!(frame.contains("over it"), "{frame}");
            }
        }
    }

    /// A confirm panel is built in plain text, and painted only as it is
    /// laid over a frame the table beneath it colours throughout — the
    /// state dot, the dimmed footer, the key hint. An overlay that counted
    /// an escape byte as a column exactly like a visible one wrote panel
    /// text at the wrong column for it, slicing a `DIM`/`RESET` pair in two and leaving what survived of the
    /// code sitting in the frame as stray text — this pins that every
    /// escape sequence in the raw, unstripped frame is still whole, an
    /// `ESC[` opened and a bare `m` closing it with nothing but digits and
    /// `;` between, panel open or not.
    #[test]
    fn a_confirm_panel_never_slices_a_coloured_rows_escape_sequence() {
        let (repo, _root_guard) = fixture("panel-colour-safe");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "gate-board", &[], None, Some("gate-board"));
        let mut task = repo.task("gate-board").unwrap();
        task.front.paused_at = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let mut board = Board::for_test();
        board.cursor = Some("gate-board".to_string());
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('r'))
            .unwrap();
        let frame = board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        assert!(
            frame.contains("resume gate-board"),
            "the panel itself must have opened: {frame}"
        );

        let mut chars = frame.chars();
        while let Some(c) = chars.next() {
            if c != '\u{1b}' {
                continue;
            }
            assert_eq!(
                chars.next(),
                Some('['),
                "an escape byte must open a CSI sequence, not sit on its own: {frame}"
            );
            let mut closed = false;
            for c in chars.by_ref() {
                if c == 'm' {
                    closed = true;
                    break;
                }
                assert!(
                    c.is_ascii_digit() || c == ';',
                    "a CSI sequence held something other than digits and `;`: {c:?} in {frame}"
                );
            }
            assert!(
                closed,
                "an escape sequence opened but never closed: {frame}"
            );
        }
    }

    /// A stop's interrupt kills a running command step and parks its task with
    /// the stop's mark beside `parked_from` — and touches nothing that had
    /// nothing running: an idle task on a step stays exactly where it was.
    #[test]
    fn a_stop_interrupt_kills_a_running_command_step_and_marks_its_park() {
        let (repo, _root_guard) = fixture("stop-interrupt-command-step");
        let pipelines = Pipelines::builtin();
        // `handover` is the default pipeline's command step.
        add_to(&repo, "login", &[], Some("handover"), Some("login"));
        add_to(&repo, "idle", &[], Some("implement"), Some("idle"));

        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        runs.start(&key, "sleep 30", &repo.root, &BTreeMap::new())
            .unwrap();

        interrupt_for_stop(&repo, &pipelines).unwrap();

        assert_ne!(runs.state(&key), crate::command_step::RunState::Running);
        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.parked_from.as_deref(), Some("handover"));
        assert!(task.front.parked_by_stop);
        assert_eq!(task.front.blocked_from, None);
        assert_eq!(task.front.paused_at, None);

        let idle = repo.task("idle").unwrap();
        assert_eq!(idle.stage(), "implement");
        assert!(!idle.front.parked_by_stop);

        runs.stop(&key);
    }

    /// The pause panel's `pause now`, answered the way the dispatch tab
    /// answers it, under the loading spool. The park waits on the task's
    /// lock, held here until the spool has drawn, so the confirm runs as
    /// long as a slow one does on any machine. Without `enter` on a confirm
    /// counted as work, nothing is drawn, the park waits the lock out, and
    /// the keys typed meanwhile are left for the board.
    #[test]
    fn pause_now_on_the_board_turns_the_spool_while_the_park_waits() {
        use crate::screen::spool::testutil::{BACKSTOP, Typed, watched};

        let (repo, _root_guard) = fixture("pause-under-spool");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("handover"), Some("login"));
        let mut board = Board::for_test();
        board.mode = BoardMode::ConfirmPause(PauseConfirm {
            aborts: vec![Abort {
                task: "login".into(),
                lane: String::new(),
                step: "handover".into(),
                kind: AbortKind::Command,
                elapsed: None,
            }],
            name: "login".into(),
            scheduled: false,
            cursor: 0,
        });
        // The board on screen, the way the dispatch tab's writer holds it
        // by the time a key is pressed.
        let mut writer = crate::screen::frame_writer::FrameWriter::new();
        writer.write_frame(&vec!["x".repeat(40); 12], (41, 12), &mut Vec::new());

        let lock = crate::lock::TaskLock::acquire(&repo.task_lock_file("login")).unwrap();
        let ((mut out, seen), mut input) = (watched(), Typed::default());
        let holder = std::thread::spawn(move || {
            let drew = seen.recv_timeout(BACKSTOP).is_ok();
            drop(lock);
            drew
        });
        board
            .on_key_under_spool(
                &repo,
                &pipelines,
                crate::screen::Key::Enter,
                &mut writer,
                &mut out,
                &mut input,
            )
            .unwrap();

        assert!(holder.join().unwrap(), "no spool while the park waited");
        assert!(out.drew_spool());
        assert!(input.discarded);
        assert_eq!(repo.task("login").unwrap().stage(), crate::pipeline::PAUSED);
    }

    /// Which board keys go under the spool. Moving a cursor, in a menu, a
    /// picker or a panel, and closing one never do; `o`, `r`, `f` and `k`, and
    /// `enter` on whatever is open, do. A refusal's popup does nothing on
    /// `enter` but close.
    #[test]
    fn only_keys_that_do_work_go_under_the_spool() {
        use crate::screen::Key;

        let mut board = Board::for_test();
        for key in [
            Key::Char('o'),
            Key::Char('r'),
            Key::Char('f'),
            Key::Char('k'),
        ] {
            assert!(board.key_works(key), "{key:?} browsing");
        }
        for key in [Key::Up, Key::Down, Key::Esc, Key::Enter, Key::Char('j')] {
            assert!(!board.key_works(key), "{key:?} browsing");
        }

        board.mode = BoardMode::Options(OptionsMenu {
            id: "login".into(),
            name: "login".into(),
            items: vec![RowAction::Open, RowAction::Pause],
            cursor: 0,
            group: None,
        });
        assert!(board.key_works(Key::Enter));
        for key in [Key::Up, Key::Down, Key::Esc, Key::Char('o')] {
            assert!(!board.key_works(key), "{key:?} in the menu");
        }

        board.mode = BoardMode::ConfirmPause(PauseConfirm {
            aborts: Vec::new(),
            name: "login".into(),
            scheduled: false,
            cursor: 0,
        });
        assert!(board.key_works(Key::Enter));
        for key in [Key::Up, Key::Down, Key::Esc] {
            assert!(!board.key_works(key), "{key:?} on the panel");
        }

        board.mode = BoardMode::Outcome(crate::screen::Notice::new("focus", "f: refused"));
        assert!(!board.key_works(Key::Enter));
    }

    /// `pause`, on the cursor's row, opens a panel scoped to just that task —
    /// titled with its id, and worded in the singular since killing it only
    /// ever stops this one task's step.
    #[test]
    fn picking_pause_with_a_command_step_running_opens_a_panel_scoped_to_the_task() {
        let (repo, _root_guard) = fixture("pause-cursor-command-step");
        let pipelines = Pipelines::builtin();
        // `handover` is the default pipeline's command step.
        add_to(&repo, "login", &[], Some("handover"), Some("login"));
        add_to(&repo, "other", &[], Some("implement"), Some("other"));

        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        runs.start(&key, "sleep 30", &repo.root, &BTreeMap::new())
            .unwrap();

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("login"));
        pick(&mut board, &repo, &pipelines, RowAction::Pause);
        let frame = strip(
            &board
                .frame(
                    &repo,
                    &pipelines,
                    Phase::Watching {
                        holder: None,
                        dispatching: false,
                    },
                )
                .unwrap(),
        );
        assert!(frame.contains("pause login"), "{frame}");
        assert!(frame.contains("handover"), "{frame}");
        assert!(frame.contains("command"), "{frame}");
        assert!(
            frame.contains("pausing terminates the command's process."),
            "{frame}"
        );
        assert!(frame.contains("resuming restarts the command."), "{frame}");
        assert!(
            !frame.contains("> pause now"),
            "one answer, so no row: {frame}"
        );
        assert!(
            !frame.contains("pause when"),
            "a command step is never offered a scheduled pause: {frame}"
        );
        assert!(frame.contains("[enter] confirm   [esc] close"), "{frame}");

        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();
        assert_ne!(runs.state(&key), crate::command_step::RunState::Running);
        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.parked_from.as_deref(), Some("handover"));

        // The other task never entered the picture.
        assert_eq!(repo.task("other").unwrap().stage(), "implement");

        runs.stop(&key);
    }

    /// Only an agent step is offered `pause when <step> finishes`, or its
    /// `cancel the scheduled pause` form; a command step's exit is never held,
    /// so it has `pause now` alone. Fails without the kind check in
    /// `pause_answers`: a command gets both.
    #[test]
    fn only_an_agent_step_is_offered_a_scheduled_pause() {
        let abort = |kind| Abort {
            task: "login".into(),
            lane: String::new(),
            step: "implement".into(),
            kind,
            elapsed: None,
        };
        assert_eq!(
            pause_answers(&abort(AbortKind::Agent), false),
            ["pause now", "pause when implement finishes"]
        );
        assert_eq!(
            pause_answers(&abort(AbortKind::Agent), true),
            ["pause now", "cancel the scheduled pause"]
        );
        for scheduled in [false, true] {
            assert_eq!(
                pause_answers(&abort(AbortKind::Command), scheduled),
                ["pause now"]
            );
        }
    }

    /// The stop popup's `interrupt them now` interrupts a live agent lane
    /// this run owns and parks its task with the stop's mark, exercised
    /// against the headless backend, whose "interrupt" is ending the turn's
    /// process outright, the same as [`Mux::stop_lane`]. The next start's [`resume_stop_parked`] sends it
    /// back onto its step to continue its session, and spends the mark.
    #[test]
    fn a_stop_interrupt_ends_a_live_agent_turn_and_the_next_start_resumes_it() {
        let (repo, _root_guard) = fixture("stop-interrupt-live-lane");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));

        let (mux, name) = live_headless_lane(&repo);
        assert!(mux.list_lanes().unwrap().iter().any(|l| l.name == name));

        interrupt_for_stop(&repo, &pipelines).unwrap();

        assert!(
            mux.list_lanes().unwrap().iter().all(|l| l.name != name),
            "headless has no keyboard, so an interrupt ends the turn"
        );
        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(task.front.parked_from.as_deref(), Some("implement"));
        assert!(task.front.parked_by_stop);

        let problems = resume_stop_parked(&repo, &pipelines).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), "implement");
        assert_eq!(task.front.resume.as_deref(), Some("implement"));
        assert!(!task.front.parked_by_stop, "the resume spends the mark");
    }

    /// A task on `hook_failed` is held for its hook, and a park would move
    /// it to `paused` with `parked_from: hook_failed`, which `resume` sends
    /// back onto `hook_failed` without rerunning the hook. Neither the
    /// board's `pause` nor any park touches it.
    #[test]
    fn a_park_leaves_a_hook_failed_task_where_it_is() {
        let (repo, _root_guard) = fixture("park-hook-failed");
        add_to(&repo, "hooked", &[], None, None);
        let mut task = repo.task("hooked").unwrap();
        task.front.hook_paused = Some(crate::pipeline::DONE.into());
        task.front.hook_error = Some("error connecting to api.github.com".into());
        task.set_stage_unbanked(crate::pipeline::HOOK_FAILED, "test setup");
        task.save().unwrap();
        let before = std::fs::read_to_string(&task.path).unwrap();

        assert!(!pausable(&repo.task("hooked").unwrap()));
        for by in [ParkedBy::Board, ParkedBy::Stop, ParkedBy::QueuePause] {
            assert_eq!(
                park_under_lock(&repo, "hooked", by).unwrap(),
                Parked::HookFailed
            );
        }
        assert_eq!(std::fs::read_to_string(&task.path).unwrap(), before);
    }

    /// Task `id` held on `hook_failed` by its `event` hook, with `ticket:`
    /// set when one is given — the shape the dispatcher's own hook stop
    /// leaves behind.
    fn hook_failed_task(repo: &Repo, id: &str, event: &str, ticket: Option<&str>) {
        use crate::pipeline::{DONE, HOOK_FAILED};
        add_to(repo, id, &[], None, Some(id));
        let mut task = repo.task(id).unwrap();
        if event == DONE {
            task.set_stage("handover", None);
            task.set_stage(DONE, None);
        }
        if let Some(ticket) = ticket {
            task.set_extra_str("ticket", ticket);
        }
        task.front.hook_paused = Some(event.into());
        task.front.hook_error = Some("error connecting to api.github.com".into());
        task.set_stage(HOOK_FAILED, Some("error connecting to api.github.com"));
        task.save().unwrap();
    }

    /// `k` on a row held by its `done` hook opens the skip panel and writes
    /// nothing: the panel names the archive, the worktree and the ticket as
    /// `ticket:` stores it, and answers `skip and archive` on enter.
    #[test]
    fn k_on_a_done_hook_opens_the_skip_panel_naming_the_archive() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("skip-hook-panel-done");
        let pipelines = Pipelines::builtin();
        let ticket = "https://github.com/acme/app/issues/1025";
        hook_failed_task(&repo, "release", crate::pipeline::DONE, Some(ticket));
        let before = std::fs::read_to_string(&repo.task("release").unwrap().path).unwrap();

        let mut board = board_after(&repo, &pipelines, &[Key::Down, Key::Char('k')]);

        assert!(matches!(board.mode, BoardMode::ConfirmSkipHook(_)));
        let frame = watching_frame(&mut board, &repo, &pipelines);
        assert!(
            frame.contains(&format!("{TOP_LEFT}─ skip the done hook? ─")),
            "{frame}"
        );
        assert!(
            frame.contains("release is archived and its worktree removed."),
            "{frame}"
        );
        assert!(
            frame.contains(&format!("ticket {ticket} stays as it is.")),
            "{frame}"
        );
        assert!(
            !frame.contains("> skip and archive"),
            "one answer, so no row: {frame}"
        );
        assert!(frame.contains("[enter] confirm   [esc] close"), "{frame}");
        let after = std::fs::read_to_string(&repo.task("release").unwrap().path).unwrap();
        assert_eq!(before, after);
    }

    /// `k` on a row held by its `queued` hook names the step the task starts
    /// on, and a task with no `ticket:` gets no ticket line.
    #[test]
    fn k_on_a_queued_hook_names_the_step_it_starts_on() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("skip-hook-panel-queued");
        let pipelines = Pipelines::builtin();
        hook_failed_task(&repo, "retry-flag", crate::pipeline::QUEUED, None);

        let mut board = board_after(&repo, &pipelines, &[Key::Down, Key::Char('k')]);

        let frame = watching_frame(&mut board, &repo, &pipelines);
        assert!(
            frame.contains(&format!("{TOP_LEFT}─ skip the queued hook? ─")),
            "{frame}"
        );
        assert!(
            frame.contains("retry-flag starts on implement, without its queued hook."),
            "{frame}"
        );
        assert!(
            !frame.contains("> skip and start implement"),
            "one answer, so no row: {frame}"
        );
        assert!(!frame.contains("Ticket"), "{frame}");
    }

    /// `k` means nothing on a row no hook holds: a queued task's opens no
    /// panel and writes nothing.
    #[test]
    fn k_does_nothing_on_a_row_no_hook_holds() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("skip-hook-panel-other-row");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "plain", &[], None, Some("plain"));
        let before = std::fs::read_to_string(&repo.task("plain").unwrap().path).unwrap();

        let board = board_after(&repo, &pipelines, &[Key::Down, Key::Char('k')]);

        assert!(matches!(board.mode, BoardMode::Browsing));
        let after = std::fs::read_to_string(&repo.task("plain").unwrap().path).unwrap();
        assert_eq!(before, after);
    }

    /// `esc` closes the skip panel with the task still on `hook_failed`, its
    /// file untouched, and a stray key leaves the panel open.
    #[test]
    fn esc_on_the_skip_panel_leaves_the_task_held() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("skip-hook-panel-esc");
        let pipelines = Pipelines::builtin();
        hook_failed_task(&repo, "release", crate::pipeline::DONE, None);
        let before = std::fs::read_to_string(&repo.task("release").unwrap().path).unwrap();

        let board = board_after(
            &repo,
            &pipelines,
            &[Key::Down, Key::Char('k'), Key::Char('y')],
        );
        assert!(matches!(board.mode, BoardMode::ConfirmSkipHook(_)), "y");
        let board = board_after(&repo, &pipelines, &[Key::Down, Key::Char('k'), Key::Esc]);
        assert!(matches!(board.mode, BoardMode::Browsing));

        let task = repo.task("release").unwrap();
        assert_eq!(task.stage(), crate::pipeline::HOOK_FAILED);
        assert_eq!(std::fs::read_to_string(&task.path).unwrap(), before);
    }

    /// `enter` on a `done` hook's skip panel skips it the way `spoolway
    /// resume --skip-hook` does — the task on `done`, the event recorded as
    /// passed.
    #[test]
    fn enter_on_the_skip_panel_skips_a_done_hook() {
        use crate::pipeline::DONE;
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("skip-hook-panel-enter-done");
        let pipelines = Pipelines::builtin();
        hook_failed_task(&repo, "release", DONE, None);

        let board = board_after(&repo, &pipelines, &[Key::Down, Key::Char('k'), Key::Enter]);

        assert!(matches!(board.mode, BoardMode::Browsing));
        let task = repo.task("release").unwrap();
        assert_eq!(task.stage(), DONE);
        assert!(task.front.hook_paused.is_none());
        assert!(
            !std::fs::read_to_string(&task.path)
                .unwrap()
                .contains("hook_skipped")
        );
        assert_eq!(crate::tracking::exit_code(&repo, &task, DONE), Some(0));
    }

    /// `enter` on a `queued` hook's skip panel puts the task back on
    /// `queued`, with nothing written to the file to say it was skipped.
    #[test]
    fn enter_on_the_skip_panel_skips_a_queued_hook() {
        use crate::pipeline::QUEUED;
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("skip-hook-panel-enter-queued");
        let pipelines = Pipelines::builtin();
        hook_failed_task(&repo, "retry-flag", QUEUED, None);

        board_after(&repo, &pipelines, &[Key::Down, Key::Char('k'), Key::Enter]);

        let task = repo.task("retry-flag").unwrap();
        assert_eq!(task.stage(), QUEUED);
        assert!(
            !std::fs::read_to_string(&task.path)
                .unwrap()
                .contains("hook_skipped")
        );
        assert_eq!(crate::tracking::exit_code(&repo, &task, QUEUED), Some(0));
    }

    /// A task no longer held by the hook the panel named — rerun from a
    /// shell while the panel was open — is not moved by `enter`: the panel
    /// stays open with the refusal in it, and nothing is recorded.
    #[test]
    fn a_task_rerun_since_the_skip_panel_opened_is_not_skipped() {
        use crate::pipeline::DONE;
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("skip-hook-panel-stale");
        let pipelines = Pipelines::builtin();
        hook_failed_task(&repo, "release", DONE, None);
        let mut board = board_after(&repo, &pipelines, &[Key::Down, Key::Char('k')]);

        let mut task = repo.task("release").unwrap();
        task.front.hook_paused = None;
        task.front.hook_error = None;
        task.set_stage(DONE, Some("hook run forgotten by `spoolway resume`"));
        task.save().unwrap();
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();

        let BoardMode::ConfirmSkipHook(confirm) = &board.mode else {
            panic!("the panel closed on a refused skip");
        };
        let error = confirm.error.as_deref().unwrap_or_default();
        assert!(
            error.contains("no longer held by its `done` hook"),
            "{error}"
        );
        let task = repo.task("release").unwrap();
        assert_eq!(crate::tracking::exit_code(&repo, &task, DONE), None);
    }

    /// A refusal a board panel shows is also written to the problem log as
    /// `board.refused`, with the task, the panel and the reason. Before the
    /// kind existed it reached the panel and nothing else, so a refusal that
    /// closed with the panel left no trace.
    #[test]
    fn a_refusal_a_panel_shows_is_written_to_the_problem_log() {
        use crate::pipeline::DONE;
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("skip-hook-panel-refusal-logged");
        let pipelines = Pipelines::builtin();
        hook_failed_task(&repo, "release", DONE, None);
        let mut board = board_after(&repo, &pipelines, &[Key::Down, Key::Char('k')]);

        let mut task = repo.task("release").unwrap();
        task.front.hook_paused = None;
        task.front.hook_error = None;
        task.set_stage(DONE, Some("hook run forgotten by `spoolway resume`"));
        task.save().unwrap();
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();

        let log = std::fs::read_to_string(crate::problem_log::path(&repo)).unwrap_or_default();
        let line = log
            .lines()
            .find(|line| line.contains("board.refused"))
            .unwrap_or_else(|| panic!("no board.refused line in:\n{log}"));
        assert!(line.contains("task=release panel=skip"), "{line}");
        assert!(line.contains("no longer held by its `done` hook"), "{line}");
    }

    /// A task stopped again by another hook while the panel was open — the
    /// panel named its `queued` hook, and a shell's skip let it start, only
    /// for its `started` hook to fail — is still on `hook_failed`, so only
    /// the board's own check of the event refuses it: `enter` leaves the
    /// panel open with the refusal, and skips neither hook.
    #[test]
    fn a_task_held_by_another_hook_since_the_skip_panel_opened_is_not_skipped() {
        use crate::pipeline::{QUEUED, STARTED};
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("skip-hook-panel-other-event");
        let pipelines = Pipelines::builtin();
        hook_failed_task(&repo, "retry-flag", QUEUED, None);
        let mut board = board_after(&repo, &pipelines, &[Key::Down, Key::Char('k')]);

        let mut task = repo.task("retry-flag").unwrap();
        task.front.hook_paused = Some(STARTED.into());
        task.save().unwrap();
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();

        let BoardMode::ConfirmSkipHook(confirm) = &board.mode else {
            panic!("the panel closed on a refused skip");
        };
        let error = confirm.error.as_deref().unwrap_or_default();
        assert!(
            error.contains("no longer held by its `queued` hook"),
            "{error}"
        );
        let task = repo.task("retry-flag").unwrap();
        assert_eq!(task.stage(), crate::pipeline::HOOK_FAILED);
        assert_eq!(task.front.hook_paused.as_deref(), Some(STARTED));
        assert_eq!(crate::tracking::exit_code(&repo, &task, QUEUED), None);
        assert_eq!(crate::tracking::exit_code(&repo, &task, STARTED), None);
    }

    /// When the running dispatcher's copy refuses the task — its pipeline
    /// was renamed since the run started — `k` still opens the skip panel,
    /// with that refusal printed in it and the step read on the board's own
    /// pipelines.
    #[test]
    fn a_skip_the_running_dispatchers_copy_refuses_says_so_in_its_panel() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("skip-hook-panel-routed-refused");
        let pipelines = Pipelines::builtin();
        let mut loaded = pipelines.clone();
        let default = loaded.pipelines.remove("default").unwrap();
        loaded.pipelines.insert("renamed".into(), default);
        hook_failed_task(&repo, "retry-flag", crate::pipeline::QUEUED, None);
        define_since_start(&repo, "default");
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(&repo, &loaded, &repo.config.unattended).unwrap();

        let mut board = board_after(&repo, &pipelines, &[Key::Down, Key::Char('k')]);

        let refused = "is not one the running dispatcher";
        let BoardMode::ConfirmSkipHook(confirm) = &board.mode else {
            panic!("k opened no panel");
        };
        assert!(
            confirm
                .error
                .as_deref()
                .is_some_and(|e| e.contains(refused)),
            "{:?}",
            confirm.error
        );
        let frame = watching_frame(&mut board, &repo, &pipelines);
        assert!(frame.contains(refused), "{frame}");
        assert!(
            !frame.contains("> skip and start implement"),
            "one answer, so no row: {frame}"
        );
    }

    /// When neither the running dispatcher's copy nor the board's own
    /// pipelines can place the task, there is no step for a panel to name:
    /// `k` shows the dispatcher's refusal in a `skip hook` popup instead,
    /// and writes nothing.
    #[test]
    fn a_skip_no_copy_of_the_pipelines_can_place_shows_the_refusal() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("skip-hook-panel-both-refused");
        let mut renamed = Pipelines::builtin();
        let default = renamed.pipelines.remove("default").unwrap();
        renamed.pipelines.insert("renamed".into(), default);
        hook_failed_task(&repo, "retry-flag", crate::pipeline::QUEUED, None);
        let before = std::fs::read_to_string(&repo.task("retry-flag").unwrap().path).unwrap();
        define_since_start(&repo, "default");
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(&repo, &renamed, &repo.config.unattended).unwrap();

        let board = board_after(&repo, &renamed, &[Key::Down, Key::Char('k')]);

        let BoardMode::Outcome(notice) = &board.mode else {
            panic!("k showed no popup");
        };
        assert_eq!(notice.title, "skip hook");
        assert!(notice.text.starts_with("k: "), "{}", notice.text);
        assert!(
            notice.text.contains("is not one the running dispatcher"),
            "{}",
            notice.text
        );
        let after = std::fs::read_to_string(&repo.task("retry-flag").unwrap().path).unwrap();
        assert_eq!(before, after);
    }

    /// A start resumes only what a stop parked. A task a person paused with
    /// `pause`, and one whose own Escape parked it (`park`, the same call
    /// `Dispatcher::park_after_interrupt` makes), carry no mark and stay on
    /// `paused`.
    #[test]
    fn a_start_resumes_only_the_tasks_a_stop_parked() {
        let (repo, _root_guard) = fixture("stop-resume-only-marked");
        let pipelines = Pipelines::builtin();
        for id in ["stopped", "by-hand", "escaped"] {
            add_to(&repo, id, &[], Some("implement"), Some(id));
        }
        park_under_lock(&repo, "stopped", ParkedBy::Stop).unwrap();
        park_under_lock(&repo, "by-hand", ParkedBy::Board).unwrap();
        let mut escaped = repo.task("escaped").unwrap();
        park(
            &mut escaped,
            "`implement` ended its turn on a person's own Escape",
            false,
        );
        escaped.save().unwrap();

        resume_stop_parked(&repo, &pipelines).unwrap();

        assert_eq!(repo.task("stopped").unwrap().stage(), "implement");
        for id in ["by-hand", "escaped"] {
            let task = repo.task(id).unwrap();
            assert_eq!(task.stage(), crate::pipeline::PAUSED, "{id}");
            assert!(!task.front.parked_by_stop, "{id}");
        }
    }

    /// The picker's reroute and the board's `restart` route on what
    /// `routed_for` hands them: the running dispatcher's copy while one is up,
    /// the board's own otherwise — so a pipeline file broken since the run
    /// started fails neither key.
    #[test]
    fn a_key_moving_a_task_routes_on_the_running_dispatchers_pipelines() {
        let (repo, _root_guard) = fixture("routed-for-snapshot");
        add(&repo, "t1", &[], Some("implement"));
        // The board's graph: the files, with the pipeline renamed since the
        // run started.
        let mut board = Pipelines::builtin();
        let default = board.pipelines.remove("default").unwrap();
        board.pipelines.insert("edited".into(), default);

        assert!(
            routed_for(&repo, &board, "t1")
                .unwrap()
                .names()
                .contains(&"edited")
        );

        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(&repo, &Pipelines::builtin(), &repo.config.unattended)
            .unwrap();
        assert_eq!(
            routed_for(&repo, &board, "t1").unwrap().names(),
            vec!["default"]
        );
    }

    /// `r` on a gate sends the task where the running dispatcher's copy of
    /// its pipeline says, not where the board's own file-read graph says: a
    /// pipeline edited mid-run must not move a task onto a step the run
    /// never loaded. With no dispatcher running, the board's graph decides.
    #[test]
    fn r_on_a_gate_routes_on_the_running_dispatchers_pipelines() {
        let (repo, _root_guard) = fixture("resume-on-snapshot");
        let loaded = Pipelines::builtin();
        let loaded_next = loaded
            .get("default")
            .unwrap()
            .step("implement")
            .unwrap()
            .on_pass
            .clone()
            .unwrap();
        // The board's graph: the same file, edited so a gate passed at
        // `implement` skips straight to `document`.
        let mut edited = loaded.clone();
        let default = edited.pipelines.get_mut("default").unwrap();
        default
            .steps
            .iter_mut()
            .find(|s| s.id == "implement")
            .unwrap()
            .on_pass = Some("document".into());
        assert_ne!(loaded_next, "document", "the edit must change the route");

        let gate = |id: &str| {
            add_to(&repo, id, &[], Some("implement"), Some(id));
            let mut task = repo.task(id).unwrap();
            task.front.paused_at = Some("implement".into());
            task.set_stage(crate::pipeline::PAUSED, None);
            task.save().unwrap();
        };

        gate("unwatched");
        resume_task(&repo, &edited, "unwatched").unwrap();
        assert_eq!(repo.task("unwatched").unwrap().stage(), "document");

        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(&repo, &loaded, &repo.config.unattended).unwrap();
        gate("running");
        resume_task(&repo, &edited, "running").unwrap();
        assert_eq!(repo.task("running").unwrap().stage(), loaded_next);
    }

    /// A gate passed at `implement`, on a board whose own graph was read
    /// from files edited since the run started — `implement` passes to
    /// `document` there, and to the builtin's own step in the dispatcher's
    /// copy. Returns `(board's graph, dispatcher's copy, the step the copy
    /// resumes to)`, and holds the project lock under a snapshot of the copy
    /// until the returned guard drops.
    fn gate_on_edited_pipeline(repo: &Repo, id: &str) -> (Pipelines, String, crate::lock::Lock) {
        let loaded = Pipelines::builtin();
        let loaded_next = loaded
            .get("default")
            .unwrap()
            .step("implement")
            .unwrap()
            .on_pass
            .clone()
            .unwrap();
        let mut edited = loaded.clone();
        edited
            .pipelines
            .get_mut("default")
            .unwrap()
            .steps
            .iter_mut()
            .find(|s| s.id == "implement")
            .unwrap()
            .on_pass = Some("document".into());
        assert_ne!(loaded_next, "document", "the edit must change the route");

        add_to(repo, id, &[], Some("implement"), Some(id));
        let mut task = repo.task(id).unwrap();
        task.front.paused_at = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(repo, &loaded, &repo.config.unattended).unwrap();
        (edited, loaded_next, lock)
    }

    /// The `(next)` row the `r` picker preselects sits on the step `enter`
    /// resumes to — the dispatcher's copy of the pipeline — and not on the
    /// step the board's own, since edited, files name.
    #[test]
    fn the_resume_pickers_next_row_names_the_step_the_running_dispatcher_resumes_to() {
        let (repo, _root_guard) = fixture("picker-next-on-snapshot");
        let (edited, loaded_next, _lock) = gate_on_edited_pipeline(&repo, "gate");

        let mut board = Board::for_test();
        board.cursor = Some("gate".into());
        board
            .on_key(&repo, &edited, crate::screen::Key::Char('r'))
            .unwrap();
        let picker = open_picker(&board);
        let next = picker.rows.iter().find(|row| row.next).unwrap();
        assert_eq!(next.step, loaded_next);
        assert_eq!(
            picker.cursor,
            picker.rows.iter().position(|r| r.next).unwrap()
        );

        press(&mut board, &repo, &edited, &[crate::screen::Key::Enter]);
        assert_eq!(repo.task("gate").unwrap().stage(), loaded_next);
    }

    /// A second reading over an unchanged project parses no snapshot, reads no
    /// pipeline file and loads no `config.toml`; an edit, an added file or a
    /// removed one is read again on the very next reading. Fails before the
    /// caches existed, when every reading parsed all three.
    #[test]
    fn a_second_reading_over_unchanged_files_parses_none_of_them() {
        let (repo, _root_guard) = fixture("reading-reuses-files");
        let dir = Pipelines::dir_in(&repo.root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("t.yml"), "# as loaded\n").unwrap();
        repo.config.save(&repo.root).unwrap();
        let pipelines = Pipelines::builtin();
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(&repo, &pipelines, &repo.config.unattended).unwrap();

        let waiting = || {
            let reading = build(&repo, &pipelines, None, &mut Memory::new()).unwrap();
            (reading.waiting.pipelines, reading.waiting.keys)
        };
        let counts = crate::file_stamp::parsed::counts;

        assert_eq!(waiting(), (vec![], vec![]));
        let first = counts();
        assert!(first.0 > 0 && first.1 > 0 && first.2 > 0, "{first:?}");
        assert_eq!(waiting(), (vec![], vec![]));
        assert_eq!(counts(), first, "the second reading read a file again");

        // A different length from the old text, so the size differs whatever
        // the clock says.
        std::fs::write(dir.join("t.yml"), "# edited by a person\n").unwrap();
        assert_eq!(waiting().0, vec!["t.yml".to_string()]);
        std::fs::write(dir.join("added.yml"), "steps: []\n").unwrap();
        assert_eq!(waiting().0, vec!["added.yml", "t.yml"]);
        std::fs::remove_file(dir.join("added.yml")).unwrap();
        std::fs::write(dir.join("t.yml"), "# as loaded\n").unwrap();
        assert_eq!(waiting().0, Vec::<String>::new());

        // `config.toml` is read again once it changes: the snapshot records
        // the model the unblocker started with, and the file now names
        // another.
        let mut config = repo.config.clone();
        config.unattended.blocked_model = "another-model".into();
        config.save(&repo.root).unwrap();
        assert_eq!(waiting().1, vec!["unattended.blocked_model".to_string()]);
    }

    /// A `config.toml` that could not be read when a reading cached it is read
    /// again once its permission is fixed, though the fix changes neither its
    /// size nor its modification time.
    #[cfg(unix)]
    #[test]
    fn a_config_made_readable_again_shows_on_the_next_reading() {
        use std::os::unix::fs::PermissionsExt;
        let (repo, _root_guard) = fixture("reading-sees-chmod");
        let mut config = repo.config.clone();
        config.unattended.blocked_model = "another-model".into();
        config.save(&repo.root).unwrap();
        let file = crate::config::Config::path_in(&repo.root);
        let pipelines = Pipelines::builtin();
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(&repo, &pipelines, &repo.config.unattended).unwrap();
        let keys = || {
            let reading = build(&repo, &pipelines, None, &mut Memory::new()).unwrap();
            reading.waiting.keys
        };

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Running as a user that ignores permissions would read it anyway.
        if std::fs::read_to_string(&file).is_ok() {
            return;
        }
        assert_eq!(keys(), Vec::<String>::new());
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(keys(), vec!["unattended.blocked_model".to_string()]);
    }

    /// A row's NEXT — the board's column and `queue list`'s — names the step
    /// `spoolway resume` takes: the dispatcher's copy while one runs, the
    /// files once none does.
    #[test]
    fn a_rows_next_names_the_step_the_running_dispatcher_resumes_to() {
        let (repo, _root_guard) = fixture("rows-next-on-snapshot");
        let (edited, loaded_next, lock) = gate_on_edited_pipeline(&repo, "gate");

        let next = |repo: &Repo| {
            let rows = rows(repo, &edited).unwrap();
            rows.iter().find(|r| r.id == "gate").unwrap().next.clone()
        };
        assert!(
            next(&repo).ends_with(&format!("→ {loaded_next}")),
            "{}",
            next(&repo)
        );
        assert!(!next(&repo).contains("document"));

        drop(lock);
        assert!(next(&repo).ends_with("→ document"), "{}", next(&repo));
    }

    /// A task on a pipeline the running dispatcher never loaded — one the
    /// board's own queue tab can still queue — is drawn as a row that says so,
    /// and the reading goes on drawing every other task on the dispatcher's
    /// copy. Failing the reading instead would stop the board redrawing.
    #[test]
    fn a_task_the_running_dispatcher_cannot_route_gets_a_row_that_says_so() {
        let (repo, _root_guard) = fixture("row-unroutable-by-snapshot");
        let (mut edited, loaded_next, _lock) = gate_on_edited_pipeline(&repo, "gate");
        let default = edited.pipelines.get("default").unwrap().clone();
        edited.pipelines.insert("added".into(), default);
        add_to(&repo, "newcomer", &[], Some("implement"), Some("newcomer"));
        let mut task = repo.task("newcomer").unwrap();
        task.front.pipeline = Some("added".into());
        task.save().unwrap();
        define_since_start(&repo, "added");

        let rows = rows(&repo, &edited).unwrap();
        let row = rows.iter().find(|r| r.id == "newcomer").unwrap();
        assert!(matches!(row.state, State::Unknown));
        assert!(!row.resumable);
        assert!(row.next.contains("restart the dispatcher"), "{}", row.next);
        assert_eq!(row.pipeline, "added");
        let gate = rows.iter().find(|r| r.id == "gate").unwrap();
        assert!(
            gate.next.ends_with(&format!("→ {loaded_next}")),
            "{}",
            gate.next
        );
    }

    /// One live task naming a pipeline that is not on disk is drawn `held`,
    /// naming it and the way out, and every other task is still drawn.
    /// Before, the whole reading failed on the one task.
    #[test]
    fn a_task_naming_a_missing_pipeline_is_drawn_and_the_rest_still_are() {
        let (repo, _root_guard) = fixture("row-missing-pipeline");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "fine", &[], Some("implement"), Some("fine"));
        add_to(&repo, "stale", &[], Some("implement"), Some("stale"));
        let mut task = repo.task("stale").unwrap();
        task.front.pipeline = Some("deleted-pipeline".into());
        task.save().unwrap();

        let rows = rows(&repo, &pipelines).unwrap();
        assert!(rows.iter().any(|r| r.id == "fine"));
        let row = rows.iter().find(|r| r.id == "stale").unwrap();
        assert!(matches!(row.state, State::Held));
        assert!(!row.resumable);
        assert!(
            row.next.contains("`deleted-pipeline` is gone"),
            "{}",
            row.next
        );
        // On a step, not stopped: `resume` would refuse it, so the line says
        // it carries on by itself instead of sending the person there.
        assert!(
            row.next.contains("set `pipeline:` in the task file")
                && row.next.contains("it then carries on by itself"),
            "the row names the way out: {}",
            row.next
        );
        // The board clips NEXT to the pane, so the way out must come early.
        let at = row.next.find("set `pipeline:`").unwrap();
        assert!(at < 40, "the way out leads the line: {}", row.next);

        // A blocked task is stopped, and is the one `resume` takes.
        let mut task = repo.task("stale").unwrap();
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();
        let blocked_rows = super::rows(&repo, &pipelines).unwrap();
        let row = blocked_rows.iter().find(|r| r.id == "stale").unwrap();
        assert!(row.next.contains("then resume it"), "{}", row.next);
    }

    /// With a dispatcher running, a task on a pipeline no file defines is
    /// drawn `held` with the line that names the way out, not `unknown` with
    /// a restart that could never bring the file back. Fails before the
    /// change: the dispatcher's refusal was drawn first.
    #[test]
    fn a_task_on_a_deleted_pipeline_is_held_while_a_dispatcher_runs() {
        let (repo, _root_guard) = fixture("row-missing-pipeline-live");
        let (edited, _next, _lock) = gate_on_edited_pipeline(&repo, "gate");
        add_to(&repo, "stale", &[], Some("implement"), Some("stale"));
        let mut task = repo.task("stale").unwrap();
        task.front.pipeline = Some("deleted-pipeline".into());
        task.save().unwrap();

        let all = rows(&repo, &edited).unwrap();
        let row = all.iter().find(|r| r.id == "stale").unwrap();
        assert!(matches!(row.state, State::Held), "{}", row.next);
        assert!(
            row.next.contains("`deleted-pipeline` is gone"),
            "{}",
            row.next
        );
        assert!(!row.next.contains("restart"), "{}", row.next);
    }

    /// A task on a clashing pipeline name is drawn `held`, with the one
    /// command that settles it, and every other task is still drawn on its
    /// own state.
    #[test]
    fn a_task_on_a_clashing_pipeline_is_held_and_the_rest_still_run() {
        let (repo, _root_guard) = fixture("row-clash-held");
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.remove("bugfix").unwrap();
        pipelines.clashes.insert(
            "bugfix".into(),
            crate::pipeline::Clash {
                tracked: "tracked/bugfix.yml".into(),
                private: "local/bugfix.yml".into(),
            },
        );
        add_to(&repo, "fine", &[], Some("implement"), Some("fine"));
        add_to(&repo, "stuck", &[], Some("queued"), Some("stuck"));
        let mut task = repo.task("stuck").unwrap();
        task.front.pipeline = Some("bugfix".into());
        task.save().unwrap();

        let rows = rows(&repo, &pipelines).unwrap();
        let fine = rows.iter().find(|r| r.id == "fine").unwrap();
        assert!(!matches!(fine.state, State::Held));
        let stuck = rows.iter().find(|r| r.id == "stuck").unwrap();
        assert!(matches!(stuck.state, State::Held));
        assert_eq!(stuck.state.word(), "○ held");
        assert_eq!(
            stuck.next,
            "private `bugfix` clashes with the tracked one: spoolway pipeline rename bugfix \
             <new-name>"
        );
        assert!(!stuck.resumable);
    }

    /// A command step whose non-zero exit is waiting to land is drawn going
    /// to its `on_fail` destination. The default pipeline's `handover` has
    /// none, so that is `blocked`; before, the row said `done`.
    #[test]
    fn a_failed_command_step_row_points_at_its_fail_destination() {
        let (repo, _root_guard) = fixture("row-failed-command-next");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("handover"), Some("login"));
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        runs.start(&key, "exit 1", &repo.root, &BTreeMap::new())
            .unwrap();
        let started = Instant::now();
        while !matches!(runs.state(&key), crate::command_step::RunState::Exited(1)) {
            assert!(started.elapsed() < Duration::from_secs(10), "never exited");
            std::thread::sleep(Duration::from_millis(20));
        }

        let rows = rows(&repo, &pipelines).unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(row.next.ends_with("→ blocked"), "{}", row.next);

        runs.stop(&key);
    }

    /// A task with no `pipeline:` at all gets its own wording, telling the
    /// person to set the key, and is drawn like the missing-pipeline row.
    #[test]
    fn a_task_with_no_pipeline_is_drawn_and_told_to_set_one() {
        let (repo, _root_guard) = fixture("row-no-pipeline");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "bare", &[], Some("implement"), Some("bare"));
        let mut task = repo.task("bare").unwrap();
        task.front.pipeline = None;
        task.save().unwrap();

        let rows = rows(&repo, &pipelines).unwrap();
        let row = rows.iter().find(|r| r.id == "bare").unwrap();
        assert!(matches!(row.state, State::Unknown));
        assert!(row.next.contains("set `pipeline:`"), "{}", row.next);
    }

    /// A failed command whose `on_fail` step has spent its `loop:` lands on
    /// that step's exit, `blocked`, in the dispatcher; the row names the same.
    #[test]
    fn a_failed_command_row_follows_a_spent_loop_to_its_exit() {
        let (repo, _root_guard) = fixture("row-failed-command-spent-loop");
        let mut pipelines = Pipelines::builtin();
        let default = pipelines.pipelines.get_mut("default").unwrap();
        default
            .steps
            .iter_mut()
            .find(|s| s.id == "handover")
            .unwrap()
            .on_fail = Some("implement".into());
        add_to(&repo, "login", &[], Some("handover"), Some("login"));
        let mut task = repo.task("login").unwrap();
        // `implement` carries `loop: 2`.
        task.front.arrivals.insert("implement".into(), 2);
        task.save().unwrap();
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        runs.start(&key, "exit 1", &repo.root, &BTreeMap::new())
            .unwrap();
        let started = Instant::now();
        while !matches!(runs.state(&key), crate::command_step::RunState::Exited(1)) {
            assert!(started.elapsed() < Duration::from_secs(10), "never exited");
            std::thread::sleep(Duration::from_millis(20));
        }

        let rows = rows(&repo, &pipelines).unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(row.next.ends_with("→ blocked"), "{}", row.next);

        runs.stop(&key);
    }

    /// A task on a step whose `on_pass` names a step that has used its `loop:`
    /// is drawn going there: a pass is never turned aside, so the row does not
    /// say `blocked`.
    #[test]
    fn a_pass_row_onto_a_spent_step_names_the_real_destination() {
        let (repo, _root_guard) = fixture("row-pass-spent-loop");
        let mut pipelines = Pipelines::builtin();
        let default = pipelines.pipelines.get_mut("default").unwrap();
        default
            .steps
            .iter_mut()
            .find(|s| s.id == "handover")
            .unwrap()
            .on_pass = Some("implement".into());
        add_to(&repo, "login", &[], Some("handover"), Some("login"));
        let mut task = repo.task("login").unwrap();
        // `implement` carries `loop: 2`.
        task.front.arrivals.insert("implement".into(), 2);
        task.save().unwrap();

        let rows = rows(&repo, &pipelines).unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(row.next.ends_with("→ implement"), "{}", row.next);
    }

    /// A failed command whose `on_fail` step is not spent, but whose route
    /// leads back to a step past its `loop:`, is drawn going to `blocked`, as
    /// the dispatcher sends it.
    #[test]
    fn a_failed_command_row_follows_a_route_back_to_a_step_over_its_loop() {
        let (repo, _root_guard) = fixture("row-failed-command-over-loop");
        let mut pipelines = Pipelines::builtin();
        let default = pipelines.pipelines.get_mut("default").unwrap();
        default
            .steps
            .iter_mut()
            .find(|s| s.id == "handover")
            .unwrap()
            .on_fail = Some("review".into());
        add_to(&repo, "login", &[], Some("handover"), Some("login"));
        let mut task = repo.task("login").unwrap();
        // `review` has no `loop:`, so it is not spent, but it fails back to
        // `implement`, which carries `loop: 2` and has had three arrivals.
        task.front.arrivals.insert("implement".into(), 3);
        task.save().unwrap();
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        runs.start(&key, "exit 1", &repo.root, &BTreeMap::new())
            .unwrap();
        let started = Instant::now();
        while !matches!(runs.state(&key), crate::command_step::RunState::Exited(1)) {
            assert!(started.elapsed() < Duration::from_secs(10), "never exited");
            std::thread::sleep(Duration::from_millis(20));
        }

        let rows = rows(&repo, &pipelines).unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(row.next.ends_with("→ blocked"), "{}", row.next);

        runs.stop(&key);
    }

    /// An `r` the dispatcher's copy refuses after the row was read — it
    /// changed in between — opens the picker with the refusal rather than
    /// doing nothing, and with only `esc` offered: there is no step to pick.
    #[test]
    fn a_refused_resume_opens_a_picker_that_shows_why_and_offers_only_esc() {
        let (repo, _root_guard) = fixture("resume-refused-picker");
        let (_edited, _, _lock) = gate_on_edited_pipeline(&repo, "gate");

        let mut board = Board::for_test();
        board
            .refuse_resume(&repo, "gate", &anyhow::anyhow!("restart the dispatcher"))
            .unwrap();
        let picker = open_picker(&board);
        assert_eq!(picker.error.as_deref(), Some("restart the dispatcher"));
        assert!(picker.rows.is_empty());
        let panel = view::resume_picker_panel(picker, None).join("\n");
        assert!(panel.contains("restart the dispatcher"), "{panel}");
        assert!(panel.contains("esc"), "{panel}");
        assert!(!panel.contains("enter"), "{panel}");
        assert_eq!(repo.task("gate").unwrap().stage(), crate::pipeline::PAUSED);
    }

    /// A task a stop parked and a person then resumed by hand, then parked
    /// again with `pause`, is the person's park now: neither `r` nor `pause`
    /// leaves the stop's mark behind for the next start to find.
    #[test]
    fn a_stop_mark_never_outlives_the_stop_that_wrote_it() {
        let (repo, _root_guard) = fixture("stop-mark-spent");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        park_under_lock(&repo, "login", ParkedBy::Stop).unwrap();
        assert!(repo.task("login").unwrap().front.parked_by_stop);

        resume_task(&repo, &pipelines, "login").unwrap();
        assert!(!repo.task("login").unwrap().front.parked_by_stop);

        // A mark somehow left on a task still at work is cleared by the
        // next park, whoever makes it.
        let mut task = repo.task("login").unwrap();
        task.front.parked_by_stop = true;
        task.save().unwrap();
        park_under_lock(&repo, "login", ParkedBy::Board).unwrap();
        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert!(!task.front.parked_by_stop);
    }

    /// A stop-parked row's NEXT says the start will resume it, in place of
    /// the `[r]` offer a person's own park reads.
    #[test]
    fn a_stop_parked_row_says_it_resumes_when_dispatching_starts() {
        let (repo, _root_guard) = fixture("stop-parked-next");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "login", &[], Some("implement"), Some("login"));
        add_to(&repo, "by-hand", &[], Some("implement"), Some("by-hand"));
        park_under_lock(&repo, "login", ParkedBy::Stop).unwrap();
        park_under_lock(&repo, "by-hand", ParkedBy::Board).unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();

        assert_eq!(
            row("login").next,
            "→ implement — resumes when dispatching starts"
        );
        assert!(row("login").resumable, "`r` still works on it");
        assert!(
            row("by-hand").next.starts_with("[r] → implement"),
            "{}",
            row("by-hand").next
        );
    }

    /// `P` is no longer a key: stopping the run is the dispatch tab's own
    /// `enter`. Pressed on the board it opens nothing and parks nothing.
    #[test]
    fn shift_p_is_no_longer_a_board_key() {
        let (repo, _root_guard) = fixture("shift-p-gone");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));

        let mut board = Board::for_test();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('P'))
            .unwrap();

        assert!(matches!(board.mode, BoardMode::Browsing));
        assert_eq!(repo.task("login").unwrap().stage(), "implement");
    }

    /// `pause` on the cursor's own live agent turn — the mockup's own panel —
    /// names the step, the word `agent` and an elapsed time, then lists its
    /// two answers with the cursor on `pause now`. An agent step carries no
    /// closing pair of lines, which only a command step needs. Nothing is
    /// touched before `enter` answers it: the task file it would write is
    /// still exactly what it was when the panel opened.
    #[test]
    fn picking_pause_on_a_live_agent_lane_names_the_turn_and_lists_its_answers() {
        let (repo, _root_guard) = fixture("pause-cursor-agent-lane");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let mut task = repo.task("login").unwrap();
        task.front.launched_at = Some(jiff::Timestamp::now().as_second() - 260);
        task.save().unwrap();
        let before = std::fs::read_to_string(&task.path).unwrap();

        let (_mux, _name) = live_headless_lane(&repo);

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("login"));
        pick(&mut board, &repo, &pipelines, RowAction::Pause);

        let frame = strip(
            &board
                .frame(
                    &repo,
                    &pipelines,
                    Phase::Watching {
                        holder: None,
                        dispatching: false,
                    },
                )
                .unwrap(),
        );
        assert!(frame.contains("pause login"), "{frame}");
        assert!(frame.contains("implement"), "{frame}");
        assert!(frame.contains("agent"), "{frame}");
        // ~4m20s, off `launched_at` set 260 seconds ago.
        assert!(frame.contains("4m"), "{frame}");
        assert!(!frame.contains("The turn is interrupted"), "{frame}");
        assert!(!frame.contains("resuming"), "{frame}");
        assert!(frame.contains("> pause now"), "{frame}");
        assert!(frame.contains("  pause when implement finishes"), "{frame}");
        assert!(frame.contains("[enter] confirm   [esc] close"), "{frame}");

        // Nothing written until the panel is answered.
        let after = std::fs::read_to_string(&repo.task("login").unwrap().path).unwrap();
        assert_eq!(before, after);
        assert_eq!(repo.task("login").unwrap().stage(), "implement");
    }

    /// `board-reader-thread`'s own acceptance test: `pause` must open the pause
    /// panel for a lane that started after the board's last reading, not
    /// park the task silently as if nothing were live on it —
    /// `begin_pause` reads the lane list itself, fresh, every time,
    /// rather than trusting whatever `status::Reader` already had on hand.
    #[test]
    fn picking_pause_opens_the_pause_panel_for_a_lane_that_started_after_the_last_reading() {
        let (repo, _root_guard) = fixture("pause-panel-after-stale-reading");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));

        let mut board = Board::for_test();
        // Drawn through `hosted_frame`, not `Board::frame`: this is the one
        // path with a `status::Reader` of its own to go stale, and the
        // snapshot it reads here carries nothing live — no lane exists yet.
        board
            .hosted_frame(&repo, &pipelines, false, None, true)
            .unwrap();

        // Only now does a lane start for it — after the reading above, with
        // nothing telling the board to read again before the key below.
        let (_mux, _name) = live_headless_lane(&repo);

        pick(&mut board, &repo, &pipelines, RowAction::Pause);
        assert!(
            matches!(board.mode, BoardMode::ConfirmPause { .. }),
            "`pause` against a stale reading must still open the pause panel \
             for a lane that has since gone live, not park it silently"
        );
    }

    /// The second answer on the pause panel leaves the live turn running and
    /// writes `gate_at` naming the step instead of interrupting anything: the
    /// board answers back to `Browsing`, the task's stage never moves off
    /// `implement`, and the lane the panel named is still there afterwards.
    /// `s`, the letter that used to schedule it, does nothing.
    #[test]
    fn pausing_when_the_step_finishes_schedules_a_gate_and_leaves_the_lane_running() {
        let (repo, _root_guard) = fixture("schedule-pause-cursor");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));

        let (mux, name) = live_headless_lane(&repo);

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        pick(&mut board, &repo, &pipelines, RowAction::Pause);
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('s'))
            .unwrap();
        assert!(matches!(board.mode, BoardMode::ConfirmPause(_)));
        assert_eq!(repo.task("login").unwrap().front.gate_at, None);

        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();

        assert!(matches!(board.mode, BoardMode::Browsing));
        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), "implement");
        assert_eq!(task.front.gate_at.as_deref(), Some("implement"));
        assert_eq!(task.front.parked_from, None);
        assert!(mux.list_lanes().unwrap().iter().any(|l| l.name == name));
    }

    /// A board over one task, drawn once so the cursor has a row to sit on,
    /// with `keys` pressed in order — the shape every restart test below
    /// starts from.
    fn board_after(repo: &Repo, pipelines: &Pipelines, keys: &[crate::screen::Key]) -> Board {
        let mut board = Board::for_test();
        board
            .frame(
                repo,
                pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        for key in keys {
            board.on_key(repo, pipelines, *key).unwrap();
        }
        board
    }

    /// [`board_after`] with `↓`, then `action` picked from the cursor's
    /// options menu — see [`pick`] — then `keys` pressed in order.
    fn board_picking(
        repo: &Repo,
        pipelines: &Pipelines,
        action: RowAction,
        keys: &[crate::screen::Key],
    ) -> Board {
        let mut board = board_after(repo, pipelines, &[crate::screen::Key::Down]);
        pick(&mut board, repo, pipelines, action);
        for key in keys {
            board.on_key(repo, pipelines, *key).unwrap();
        }
        board
    }

    /// What `o` lists on the cursor's row, read off the menu it opens, which
    /// `esc` then closes again.
    fn menu_items(board: &mut Board, repo: &Repo, pipelines: &Pipelines) -> Vec<RowAction> {
        use crate::screen::Key;
        board.on_key(repo, pipelines, Key::Char('o')).unwrap();
        let BoardMode::Options(menu) = &board.mode else {
            panic!("`o` opened no menu");
        };
        let items = menu.items.clone();
        board.on_key(repo, pipelines, Key::Esc).unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing));
        items
    }

    /// `o` on the cursor's row, `↓` until the menu's cursor sits on
    /// `action`, then `enter` — what a person does to run `action` from the
    /// board. Panics when the menu does not list `action`.
    fn pick(board: &mut Board, repo: &Repo, pipelines: &Pipelines, action: RowAction) {
        use crate::screen::Key;
        board.on_key(repo, pipelines, Key::Char('o')).unwrap();
        let BoardMode::Options(menu) = &board.mode else {
            panic!("`o` opened no menu");
        };
        let Some(at) = menu.items.iter().position(|item| *item == action) else {
            panic!("the menu lists {:?}, not {action:?}", menu.items);
        };
        for _ in 0..at {
            board.on_key(repo, pipelines, Key::Down).unwrap();
        }
        board.on_key(repo, pipelines, Key::Enter).unwrap();
    }

    fn watching_frame(board: &mut Board, repo: &Repo, pipelines: &Pipelines) -> String {
        strip(
            &board
                .frame(
                    repo,
                    pipelines,
                    Phase::Watching {
                        holder: None,
                        dispatching: false,
                    },
                )
                .unwrap(),
        )
    }

    /// Every popup a row opens titles a routine copy with its routine's name,
    /// never its numbered id: the options menu, and the pause, restart,
    /// resume and unqueue panels. The unqueue panel's body still names the
    /// file the copy goes back to by its id.
    #[test]
    fn every_row_popup_titles_a_routine_copy_by_its_routine() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("routine-popup-titles");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        let queue_copy = |id: &str, stage: Option<&str>, routine: &str| {
            add_to(&repo, id, &[], stage, Some(id));
            let mut task = repo.task(id).unwrap();
            task.front.routine = Some(routine.into());
            task.save().unwrap();
        };
        queue_copy("review-prs-24", Some("implement"), "review-prs");
        queue_copy("nightly-3", None, "nightly");
        queue_copy("docs-5", None, "docs");
        let mut held = repo.task("nightly-3").unwrap();
        held.front.paused_at = Some("implement".into());
        held.set_stage(crate::pipeline::PAUSED, None);
        held.save().unwrap();
        let (_mux, _name) =
            live_headless_lane_at(&repo, "review-prs-24", "implement", "implementer");

        // `Some` picks that action from the options menu; `None` presses
        // `key` instead, `o` for the menu itself or `r` for the resume picker.
        let mut board = Board::for_test();
        let mut panel_on = |id: &str, open: Option<RowAction>, key: Key| {
            board.cursor = Some(id.to_string());
            match open {
                Some(action) => pick(&mut board, &repo, &pipelines, action),
                None => board.on_key(&repo, &pipelines, key).unwrap(),
            }
            let Some(panel) = board.mode.panel() else {
                panic!("no popup opened on {id}");
            };
            board.on_key(&repo, &pipelines, Key::Esc).unwrap();
            assert!(matches!(board.mode, BoardMode::Browsing), "{panel:?}");
            panel
        };

        let options = panel_on("review-prs-24", None, Key::Char('o'));
        assert!(options[0].contains("─ review-prs ─"), "{options:?}");
        let pause = panel_on("review-prs-24", Some(RowAction::Pause), Key::Esc);
        assert!(pause[0].contains("─ pause review-prs ─"), "{pause:?}");
        let restart = panel_on("review-prs-24", Some(RowAction::Restart), Key::Esc);
        assert!(restart[0].contains("─ restart review-prs ─"), "{restart:?}");
        let resume = panel_on("nightly-3", None, Key::Char('r'));
        assert!(resume[0].contains("─ resume nightly ─"), "{resume:?}");
        let unqueue = panel_on("docs-5", Some(RowAction::Unqueue), Key::Esc);
        assert!(unqueue[0].contains("─ unqueue docs ─"), "{unqueue:?}");
        assert!(
            unqueue.iter().any(|line| line.contains("docs-5.md")),
            "{unqueue:?}"
        );
    }

    /// `restart` on the row list opens the restart panel, not the pause panel's
    /// schedule: nothing is written, `gate_at` stays unset, the lane keeps
    /// running, and the panel names the step and the lane it would end.
    #[test]
    fn picking_restart_opens_the_restart_panel() {
        let (repo, _root_guard) = fixture("restart-panel-opens");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let (mux, name) = live_headless_lane(&repo);
        let before = std::fs::read_to_string(&repo.task("login").unwrap().path).unwrap();

        let mut board = board_picking(&repo, &pipelines, RowAction::Restart, &[]);

        assert!(matches!(board.mode, BoardMode::ConfirmRestart(_)));
        let frame = watching_frame(&mut board, &repo, &pipelines);
        assert!(
            frame.contains(&format!("{TOP_LEFT}─ restart login ─")),
            "{frame}"
        );
        assert!(frame.contains("step      implement"), "{frame}");
        assert!(frame.contains("lane      login · implement"), "{frame}");
        assert!(
            !frame.contains("> restart"),
            "one answer, so no row: {frame}"
        );
        assert!(frame.contains("[enter] confirm   [esc] close"), "{frame}");
        let after = std::fs::read_to_string(&repo.task("login").unwrap().path).unwrap();
        assert_eq!(before, after);
        assert_eq!(repo.task("login").unwrap().front.gate_at, None);
        assert!(mux.list_lanes().unwrap().iter().any(|l| l.name == name));
    }

    /// The menu offers no `restart` on a row `spoolway restart` would
    /// refuse: a task still on `queued`, and one parked before it ever
    /// started a step.
    #[test]
    fn the_menu_offers_no_restart_on_a_task_that_never_started() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("restart-panel-never-started");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], None);

        let mut board = board_after(&repo, &pipelines, &[Key::Down]);
        let items = menu_items(&mut board, &repo, &pipelines);
        assert!(!items.contains(&RowAction::Restart), "queued: {items:?}");

        let mut task = repo.task("login").unwrap();
        task.set_stage(crate::pipeline::PAUSED, Some("parked by hand"));
        task.save().unwrap();
        let items = menu_items(&mut board, &repo, &pipelines);
        assert!(
            !items.contains(&RowAction::Restart),
            "parked off queued: {items:?}"
        );
    }

    /// `esc` closes the restart panel and changes nothing; `s`, the letter
    /// that opened it, no longer answers it.
    #[test]
    fn esc_on_the_restart_panel_changes_nothing() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("restart-panel-esc");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let (mux, name) = live_headless_lane(&repo);
        let before = std::fs::read_to_string(&repo.task("login").unwrap().path).unwrap();

        let board = board_picking(&repo, &pipelines, RowAction::Restart, &[Key::Char('s')]);
        assert!(matches!(board.mode, BoardMode::ConfirmRestart(_)), "s");
        let board = board_picking(&repo, &pipelines, RowAction::Restart, &[Key::Esc]);
        assert!(matches!(board.mode, BoardMode::Browsing));

        let after = std::fs::read_to_string(&repo.task("login").unwrap().path).unwrap();
        assert_eq!(before, after);
        assert!(mux.list_lanes().unwrap().iter().any(|l| l.name == name));
    }

    /// `enter` on the restart panel's one answer carries the restart out:
    /// the task stays on its step with `restart:` naming it, and the lane is
    /// gone.
    #[test]
    fn confirming_the_restart_panel_restarts_the_step() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("restart-panel-confirm");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let (mux, name) = live_headless_lane(&repo);

        let board = board_picking(&repo, &pipelines, RowAction::Restart, &[Key::Enter]);

        assert!(matches!(board.mode, BoardMode::Browsing));
        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), "implement");
        assert_eq!(task.front.restart.as_deref(), Some("implement"));
        assert!(!mux.list_lanes().unwrap().iter().any(|l| l.name == name));
    }

    /// A task that moved to another step while the panel was open is not
    /// restarted on the step it is on now, which the panel never named:
    /// `enter` refuses, the panel stays open saying where it went, and the task and
    /// the lane are left as they were.
    #[test]
    fn a_task_moved_to_another_step_is_not_restarted_from_a_stale_panel() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("restart-panel-moved");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let (mux, name) = live_headless_lane(&repo);

        let mut board = board_picking(&repo, &pipelines, RowAction::Restart, &[]);
        let mut task = repo.task("login").unwrap();
        task.set_stage("review", Some("passed while the panel was open"));
        task.save().unwrap();
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();

        let BoardMode::ConfirmRestart(confirm) = &board.mode else {
            panic!("the panel closed on a task that moved");
        };
        assert!(
            confirm
                .error
                .as_deref()
                .is_some_and(|e| e.contains("moved to `review` since this panel opened")),
            "{:?}",
            confirm.error
        );
        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), "review");
        assert_eq!(task.front.restart, None);
        assert!(mux.list_lanes().unwrap().iter().any(|l| l.name == name));
    }

    /// A refused restart keeps the panel open with the refusal printed in
    /// it, rather than closing as if the restart had happened: here the
    /// task went back to `queued` while the panel was open.
    #[test]
    fn a_refused_restart_keeps_the_panel_open_with_the_error() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("restart-panel-refused");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let (mux, name) = live_headless_lane(&repo);

        let mut board = board_picking(&repo, &pipelines, RowAction::Restart, &[]);
        let mut task = repo.task("login").unwrap();
        task.set_stage(crate::pipeline::QUEUED, Some("sent back by hand"));
        task.save().unwrap();
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();

        let BoardMode::ConfirmRestart(confirm) = &board.mode else {
            panic!("the panel closed on a refused restart");
        };
        assert!(
            confirm
                .error
                .as_deref()
                .is_some_and(|e| e.contains("no step has started")),
            "{:?}",
            confirm.error
        );
        let frame = watching_frame(&mut board, &repo, &pipelines);
        assert!(frame.contains("no step has started"), "{frame}");
        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), crate::pipeline::QUEUED);
        assert_eq!(task.front.restart, None);
        assert!(mux.list_lanes().unwrap().iter().any(|l| l.name == name));
    }

    /// `restart` on a row running a command step opens the panel's command
    /// form, naming the run rather than a lane or a session, and `enter`
    /// carries out what `spoolway restart` does there: the command's
    /// process is ended, the task stays on the step and no `restart:` is
    /// written, since a command holds no conversation.
    #[test]
    fn confirming_the_restart_panel_on_a_command_step_stops_its_run() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("restart-panel-command");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("handover"));
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        let pid = runs
            .start(&key, "sleep 30", &repo.root, &BTreeMap::new())
            .unwrap();

        let mut board = board_picking(&repo, &pipelines, RowAction::Restart, &[]);
        let frame = watching_frame(&mut board, &repo, &pipelines);
        assert!(frame.contains("step      handover"), "{frame}");
        assert!(frame.contains("run       command · "), "{frame}");
        assert!(!frame.contains("lane      "), "{frame}");
        assert!(!frame.contains("session   "), "{frame}");
        assert!(
            frame.contains("the running command is stopped and started again."),
            "{frame}"
        );
        assert_eq!(runs.state(&key), crate::command_step::RunState::Running);

        board.on_key(&repo, &pipelines, Key::Enter).unwrap();

        assert!(matches!(board.mode, BoardMode::Browsing));
        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), "handover");
        assert_eq!(task.front.restart, None);
        assert_eq!(runs.state(&key), crate::command_step::RunState::Fresh);
        assert!(!crate::headless::alive(pid), "the command must be gone");
    }

    /// A command step's panel refuses the same way an agent step's does
    /// when the task moved on while it was open, and leaves the command
    /// running.
    #[test]
    fn a_command_step_moved_on_is_not_restarted_from_a_stale_panel() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("restart-panel-command-moved");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("handover"));
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        runs.start(&key, "sleep 30", &repo.root, &BTreeMap::new())
            .unwrap();

        let mut board = board_picking(&repo, &pipelines, RowAction::Restart, &[]);
        let mut task = repo.task("login").unwrap();
        task.set_stage("review", Some("sent back while the panel was open"));
        task.save().unwrap();
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();

        let BoardMode::ConfirmRestart(confirm) = &board.mode else {
            panic!("the panel closed on a task that moved");
        };
        assert!(
            confirm
                .error
                .as_deref()
                .is_some_and(|e| e.contains("moved to `review` since this panel opened")),
            "{:?}",
            confirm.error
        );
        assert_eq!(repo.task("login").unwrap().stage(), "review");
        assert_eq!(runs.state(&key), crate::command_step::RunState::Running);
        runs.stop(&key);
    }

    /// The panel's form is read off the running dispatcher's copy of the
    /// pipeline, the one `enter` restarts on, and not the board's own: here
    /// `handover` was edited into an agent step since the run started, but
    /// the run still treats it as the command it loaded, so the panel names
    /// the command's run rather than a lane, and `enter` ends that run.
    #[test]
    fn the_restart_panel_names_what_the_running_dispatchers_copy_restarts() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("restart-panel-command-routed");
        crate::mux::force_headless_for_test();
        let loaded = Pipelines::builtin();
        let mut edited = loaded.clone();
        edited
            .pipelines
            .get_mut("default")
            .unwrap()
            .steps
            .iter_mut()
            .find(|s| s.id == "handover")
            .unwrap()
            .run = None;
        add(&repo, "login", &[], Some("handover"));
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        let pid = runs
            .start(&key, "sleep 30", &repo.root, &BTreeMap::new())
            .unwrap();
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(&repo, &loaded, &repo.config.unattended).unwrap();

        let mut board = board_picking(&repo, &edited, RowAction::Restart, &[]);
        let frame = watching_frame(&mut board, &repo, &edited);
        assert!(frame.contains("run       command · "), "{frame}");
        assert!(!frame.contains("lane      "), "{frame}");

        board.on_key(&repo, &edited, Key::Enter).unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing));
        assert_eq!(runs.state(&key), crate::command_step::RunState::Fresh);
        assert!(!crate::headless::alive(pid), "the command must be gone");
    }

    /// When the running dispatcher's copy refuses the task — its pipeline
    /// was renamed since the run started — `restart` still opens its panel,
    /// with that refusal printed in it, rather than closing the menu on
    /// nothing; and `enter` restarts nothing, leaving the command running.
    #[test]
    fn a_restart_the_running_dispatchers_copy_refuses_says_so_in_its_panel() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("restart-panel-routed-refused");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        let mut loaded = pipelines.clone();
        let default = loaded.pipelines.remove("default").unwrap();
        loaded.pipelines.insert("renamed".into(), default);
        add(&repo, "login", &[], Some("handover"));
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        runs.start(&key, "sleep 30", &repo.root, &BTreeMap::new())
            .unwrap();
        define_since_start(&repo, "default");
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(&repo, &loaded, &repo.config.unattended).unwrap();

        let mut board = board_picking(&repo, &pipelines, RowAction::Restart, &[]);
        let refused = "is not one the running dispatcher";
        let BoardMode::ConfirmRestart(confirm) = &board.mode else {
            panic!("restart opened no panel");
        };
        assert!(
            confirm
                .error
                .as_deref()
                .is_some_and(|e| e.contains(refused)),
            "{:?}",
            confirm.error
        );
        let frame = watching_frame(&mut board, &repo, &pipelines);
        assert!(frame.contains(refused), "{frame}");

        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        let BoardMode::ConfirmRestart(confirm) = &board.mode else {
            panic!("the panel closed on a refused restart");
        };
        assert!(
            confirm
                .error
                .as_deref()
                .is_some_and(|e| e.contains(refused)),
            "{:?}",
            confirm.error
        );
        assert_eq!(runs.state(&key), crate::command_step::RunState::Running);
        runs.stop(&key);
    }

    /// The menu asks the running dispatcher's copy whether `restart` applies,
    /// the same copy picking it opens the panel on: a task on a step added to
    /// the board's files since the run started is one the run cannot restart,
    /// so its row does not list `restart` to then do nothing.
    #[test]
    fn the_options_menu_asks_the_running_dispatchers_copy_about_restart() {
        let (repo, _root_guard) = fixture("restart-menu-routed");
        let loaded = Pipelines::builtin();
        let mut edited = loaded.clone();
        let default = edited.pipelines.get_mut("default").unwrap();
        let mut added = default.step("handover").unwrap().clone();
        added.id = "polish".into();
        default.steps.push(added);
        add(&repo, "login", &[], Some("polish"));

        let mut board = board_after(&repo, &edited, &[crate::screen::Key::Down]);
        assert!(menu_items(&mut board, &repo, &edited).contains(&RowAction::Restart));

        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(&repo, &loaded, &repo.config.unattended).unwrap();
        assert!(!menu_items(&mut board, &repo, &edited).contains(&RowAction::Restart));
    }

    /// The second answer a second time, on a fresh panel over the same
    /// still-live step, clears the schedule it wrote rather than writing it
    /// again — and the panel says so, reading `cancel the scheduled pause`
    /// in its place.
    #[test]
    fn answering_a_scheduled_pause_again_cancels_it() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("schedule-pause-toggle");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let (_mux, _name) = live_headless_lane(&repo);

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        pick(&mut board, &repo, &pipelines, RowAction::Pause);
        for key in [Key::Down, Key::Enter] {
            board.on_key(&repo, &pipelines, key).unwrap();
        }
        assert_eq!(
            repo.task("login").unwrap().front.gate_at.as_deref(),
            Some("implement")
        );

        pick(&mut board, &repo, &pipelines, RowAction::Pause);
        let frame = watching_frame(&mut board, &repo, &pipelines);
        assert!(frame.contains("  cancel the scheduled pause"), "{frame}");
        assert!(!frame.contains("pause when implement finishes"), "{frame}");
        board.on_key(&repo, &pipelines, Key::Down).unwrap();
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        assert_eq!(repo.task("login").unwrap().front.gate_at, None);
    }

    /// `cancel the scheduled pause` cancels, never schedules: when the
    /// schedule is gone by the time it is answered — the step reported and
    /// its gate fired while the panel was open — it leaves `gate_at` empty
    /// rather than writing the pause back.
    #[test]
    fn cancelling_a_pause_already_gone_leaves_it_gone() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("schedule-pause-gone");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let mut task = repo.task("login").unwrap();
        task.front.gate_at = Some("implement".into());
        task.save().unwrap();
        let (_mux, _name) = live_headless_lane(&repo);

        let mut board = Board::for_test();
        watching_frame(&mut board, &repo, &pipelines);
        board.on_key(&repo, &pipelines, Key::Down).unwrap();
        pick(&mut board, &repo, &pipelines, RowAction::Pause);
        let frame = watching_frame(&mut board, &repo, &pipelines);
        assert!(frame.contains("  cancel the scheduled pause"), "{frame}");

        let mut task = repo.task("login").unwrap();
        task.front.gate_at = None;
        task.save().unwrap();
        board.on_key(&repo, &pipelines, Key::Down).unwrap();
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        assert_eq!(repo.task("login").unwrap().front.gate_at, None);
    }

    /// The NEXT column names a scheduled pause rather than the pipeline's
    /// own route once `gate_at` matches the step a running task sits on.
    #[test]
    fn the_next_column_names_a_scheduled_pause() {
        let (repo, _root_guard) = fixture("schedule-pause-next-column");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let mut task = repo.task("login").unwrap();
        task.front.gate_at = Some("implement".into());
        task.save().unwrap();

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert_eq!(row.next, "→ paused after implement");
    }

    /// A held failure resumes down its step's `on_fail`, so the NEXT column
    /// names that step, not `on_pass` — for a command step and an agent step
    /// alike.
    #[test]
    fn the_next_column_names_on_fail_for_a_held_failure() {
        let (repo, _root_guard) = fixture("held-command-failure-next-column");
        let mut pipelines = Pipelines::builtin();
        let pipeline = pipelines.pipelines.get_mut("default").unwrap();
        let step = pipeline
            .steps
            .iter_mut()
            .find(|s| s.id == "implement")
            .unwrap();
        step.run = Some("exit 2".into());
        step.agent = None;
        step.prompt = None;
        step.session = false;
        step.on_fail = Some("rebase".into());
        let on_pass = step.on_pass.clone().unwrap();
        add(&repo, "login", &[], Some("implement"));
        let mut task = repo.task("login").unwrap();
        task.front.paused_at = Some("implement".into());
        task.front.paused_by = Some("schedule".into());
        task.front.last_report = Some(crate::task::LastReport {
            outcome: "fail".into(),
            at: 1,
            step: "implement".into(),
            ..crate::task::LastReport::neutral()
        });
        let pipeline = pipelines.pipelines.get("default").unwrap();

        assert_eq!(paused_next(&task, pipeline, 0).as_deref(), Some("rebase"));

        let mut agent_pipelines = Pipelines::builtin();
        let agent = agent_pipelines.pipelines.get_mut("default").unwrap();
        agent
            .steps
            .iter_mut()
            .find(|s| s.id == "implement")
            .unwrap()
            .on_fail = Some("rebase".into());
        let agent = agent_pipelines.pipelines.get("default").unwrap();
        assert_ne!(on_pass, "rebase");
        assert_eq!(paused_next(&task, agent, 0).as_deref(), Some("rebase"));
    }

    /// A command step an earlier release held for a pass its command never
    /// gave — an unblocker's, filed from `blocked` — is shown going back onto
    /// the step, the way `resume_road` sends it. A pass filed from the step
    /// itself still shows `on_pass`. The step carries no `gate:`: this release
    /// refuses one on a command step, and the state is read from the task.
    #[test]
    fn the_next_column_names_a_command_step_an_unblocker_passed() {
        let (repo, _root_guard) = fixture("next-unblocker-command-pass");
        let yaml = "steps:\n  \
                     - id: deploy\n    run: 'exit 1'\n    on_pass: done\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        add(&repo, "login", &[], Some("deploy"));
        let mut task = repo.task("login").unwrap();
        task.front.paused_at = Some("deploy".into());
        task.front.paused_by = Some("gate".into());
        task.front.last_report = Some(crate::task::LastReport {
            step: "blocked".into(),
            at: 1,
            outcome: "pass".into(),
            ..crate::task::LastReport::neutral()
        });

        assert_eq!(paused_next(&task, &pipeline, 0).as_deref(), Some("deploy"));

        task.front.last_report.as_mut().unwrap().step = "deploy".into();
        assert_eq!(paused_next(&task, &pipeline, 0).as_deref(), Some("done"));
    }

    /// A `gate_at: blocked` hold on an unblocker's pass shows the step the
    /// pass would have reached unheld, not `blocked` again, which has no
    /// `on_pass` for the row to read.
    #[test]
    fn the_next_column_names_where_a_held_unblocker_pass_goes() {
        let (repo, _root_guard) = fixture("next-gate-at-blocked");
        let yaml = "steps:\n  \
                     - id: implement\n    agent: pi\n    on_pass: review\n  \
                     - id: review\n    agent: pi\n    on_pass: done\n  \
                     - id: blocked\n    agent: pi\n    session: true\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        add(&repo, "login", &[], Some("blocked"));
        let mut task = repo.task("login").unwrap();
        task.front.blocked_from = Some("implement".into());
        task.front.paused_at = Some("blocked".into());
        task.front.paused_by = Some("gate".into());
        task.front.last_report = Some(crate::task::LastReport {
            step: "blocked".into(),
            at: 1,
            outcome: "pass".into(),
            ..crate::task::LastReport::neutral()
        });

        assert_eq!(paused_next(&task, &pipeline, 0).as_deref(), Some("review"));
    }

    /// The picker's header on a `gate_at: blocked` hold of an unblocker's pass
    /// says the block was cleared. `blocked_from` still names the stopped step
    /// for the resume to read, which `caught_at` reads as a caught block, so
    /// without the check the header says the unblocker blocked while the
    /// `(next)` row names the step it passed to.
    #[test]
    fn the_picker_header_says_a_held_unblocker_pass_cleared_the_block() {
        let (repo, _root_guard) = fixture("picker-gate-at-blocked");
        let yaml = "steps:\n  \
                     - id: implement\n    agent: pi\n    on_pass: review\n  \
                     - id: review\n    agent: pi\n    on_pass: done\n  \
                     - id: blocked\n    agent: pi\n    session: true\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        add(&repo, "login", &[], Some("blocked"));
        let mut task = repo.task("login").unwrap();
        task.front.blocked_from = Some("implement".into());
        task.front.paused_at = Some("blocked".into());
        task.front.paused_by = Some("schedule".into());
        task.front.last_report = Some(crate::task::LastReport {
            step: "blocked".into(),
            at: 1,
            outcome: "pass".into(),
            ..crate::task::LastReport::neutral()
        });

        assert_eq!(
            picker_header(&task, &pipeline, Some("implement")),
            format!("{} at implement — its block was cleared", task.stage())
        );

        // An unblocker that blocked again is still a caught block.
        task.front.last_report.as_mut().unwrap().outcome = "block".into();
        assert_eq!(
            picker_header(&task, &pipeline, Some("implement")),
            format!("{} at implement — it blocked", task.stage())
        );
    }

    /// The picker's header for the same task says the block was cleared, not
    /// that the command passed: it never exited 0. A pass filed from the step
    /// itself still reads as a pass.
    #[test]
    fn the_picker_header_does_not_say_an_unblockers_pass_was_the_commands() {
        let (repo, _root_guard) = fixture("picker-unblocker-command-pass");
        let yaml = "steps:\n  \
                     - id: deploy\n    run: 'exit 1'\n    on_pass: done\n";
        let pipeline = crate::pipeline::Pipeline::parse("default", yaml).unwrap();
        add(&repo, "login", &[], Some("deploy"));
        let mut task = repo.task("login").unwrap();
        task.front.paused_at = Some("deploy".into());
        task.front.paused_by = Some("gate".into());
        task.front.last_report = Some(crate::task::LastReport {
            step: "blocked".into(),
            at: 1,
            outcome: "pass".into(),
            ..crate::task::LastReport::neutral()
        });

        assert_eq!(
            picker_header(&task, &pipeline, Some("deploy")),
            format!("{} at deploy — its block was cleared", task.stage())
        );

        task.front.last_report.as_mut().unwrap().step = "deploy".into();
        assert_eq!(
            picker_header(&task, &pipeline, Some("deploy")),
            format!("{} at deploy — it passed", task.stage())
        );
    }

    /// A task teardown held on its way out of `done` names the hold's reason
    /// where a block names its resume step, the way the plan's morning draws
    /// it. A block reached any other way still names the step.
    #[test]
    fn the_next_column_names_why_teardown_held_a_task() {
        let (repo, _root_guard) = fixture("teardown-held-next-column");
        let pipelines = Pipelines::builtin();
        let pipeline = pipelines.pipelines.get("default").unwrap();
        add(&repo, "t3", &[], Some("done"));
        let mut task = repo.task("t3").unwrap();
        task.front.worktree_path = Some("/tmp/spoolway-never-cut-worktree".into());
        task.front.blocked_from = Some("handover".into());
        task.set_stage(
            crate::pipeline::BLOCKED,
            Some("worktree on a detached HEAD, not `task/t3`"),
        );
        assert_eq!(
            blocked_next(&task, pipeline, true, 0),
            "[r] worktree on a detached HEAD, not `task/t3`"
        );
        assert_eq!(
            blocked_next(&task, pipeline, false, 0),
            "worktree on a detached HEAD, not `task/t3`"
        );

        task.front.arrived_from = Some("handover".into());
        assert_eq!(
            blocked_next(&task, pipeline, true, 0),
            "[r] → handover",
            "a block from a step is not teardown's hold"
        );
    }

    /// The NEXT column of a cleanup hold names `done`, where a plain resume
    /// goes, for the hold, for its park on `paused` and for the unblocker's
    /// own pass, whichever step `blocked_from` records and whether or not
    /// the task arrived from `done`.
    #[test]
    fn the_next_column_of_a_cleanup_hold_names_done() {
        let (repo, _root_guard) = fixture("cleanup-hold-next-column");
        let pipelines = Pipelines::builtin();
        let pipeline = pipelines.pipelines.get("default").unwrap();
        add(&repo, "login", &[], Some("implement"));
        let mut task = repo.task("login").unwrap();
        task.front.worktree_path = Some("/tmp/spoolway-fake-worktree".into());
        task.front.blocked_from = Some("implement".into());
        task.front.last_report = Some(crate::task::LastReport {
            step: "implement".into(),
            outcome: "pass".into(),
            at: 1,
            ..crate::task::LastReport::neutral()
        });
        assert_eq!(blocked_next(&task, pipeline, true, 0), "[r] → implement");

        task.front.cleanup_hold = true;
        assert_eq!(blocked_next(&task, pipeline, true, 0), "[r] → done");
        assert_eq!(blocked_next(&task, pipeline, false, 0), "→ done");
        assert_eq!(
            onward(&task, pipeline, crate::pipeline::BLOCKED, 0),
            "→ done"
        );

        task.front.paused_at = Some("implement".into());
        assert_eq!(
            paused_next(&task, pipeline, 0).as_deref(),
            Some("done"),
            "the park of a hold resumes at `done`, not at the gate it names"
        );
    }

    /// The STEP column of a task teardown held reads `blocked`, as the plan's
    /// morning draws it, while a block reached from a step still names it.
    #[test]
    fn the_step_column_reads_blocked_for_a_teardown_hold() {
        let (repo, _root_guard) = fixture("teardown-held-step-column");
        let pipelines = unstaffed_builtin();
        for (id, from) in [("t3", "done"), ("t5", "handover")] {
            add_to(&repo, id, &[], Some(from), Some(id));
            let mut task = repo.task(id).unwrap();
            task.front.blocked_from = Some("handover".into());
            task.front.arrivals.insert("handover".into(), 4);
            task.set_stage(
                crate::pipeline::BLOCKED,
                Some("worktree on a detached HEAD, not `task/t3`"),
            );
            task.save().unwrap();
        }
        let rows = rows(&repo, &pipelines).unwrap();
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();
        assert_eq!(row("t3").stage, "blocked");
        assert_eq!(row("t5").stage, "handover");
        assert_eq!(row("t5").arrivals, 4);
        assert_ne!(
            row("t3").arrivals,
            4,
            "the count belongs to the stage drawn beside it, not the step it came from"
        );
    }

    /// A plain resume refuses a task whose recorded step the pipeline no
    /// longer has, so the NEXT column must not promise it a destination: a
    /// stranded block names the missing step and says to pick one, and a
    /// park on a missing step names nothing. A step that still exists reads
    /// as it always did.
    #[test]
    fn the_next_column_promises_nothing_a_plain_resume_refuses() {
        let (repo, _root_guard) = fixture("stranded-next-column");
        let pipelines = Pipelines::builtin();
        let pipeline = pipelines.pipelines.get("default").unwrap();
        add(&repo, "login", &[], Some("implement"));
        let mut task = repo.task("login").unwrap();
        task.front.worktree_path = Some("/tmp/spoolway-fake-worktree".into());
        task.front.blocked_from = Some("old-name".into());
        task.front.last_report = Some(crate::task::LastReport {
            step: "old-name".into(),
            outcome: "block".into(),
            at: 1,
            ..crate::task::LastReport::neutral()
        });
        assert_eq!(
            blocked_next(&task, pipeline, true, 0),
            "[r] pick a step — `old-name` is gone"
        );
        assert_eq!(
            blocked_next(&task, pipeline, false, 0),
            "pick a step — `old-name` is gone"
        );

        task.front.blocked_from = Some("implement".into());
        assert_eq!(
            blocked_next(&task, pipeline, true, 0),
            "[r] → implement",
            "a recorded step the pipeline still has is the destination"
        );

        task.front.paused_at = None;
        task.front.parked_from = Some("old-name".into());
        assert_eq!(paused_next(&task, pipeline, 0), None);
        task.front.parked_from = Some("implement".into());
        assert_eq!(
            paused_next(&task, pipeline, 0).as_deref(),
            Some("implement")
        );
    }

    /// A queued task whose `gate_at:` names no step of its pipeline says so in
    /// its row, as the dispatcher's park will, instead of waiting for a slot.
    /// Fails without the row's check: the row reads "waiting for a worker slot".
    #[test]
    fn a_queued_row_names_a_gate_at_its_pipeline_lacks() {
        let (repo, _root_guard) = fixture("queued-stale-gate-row");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some(crate::pipeline::QUEUED));
        let mut task = repo.task("login").unwrap();
        task.front.gate_at = Some("review-renamed".into());
        task.save().unwrap();

        let rows = rows_of(&repo, &pipelines, &repo.tasks().unwrap()).unwrap();
        assert!(
            rows[0].next.contains("`gate_at: review-renamed`")
                && rows[0].next.contains("change `gate_at:` in the task"),
            "{}",
            rows[0].next
        );
    }

    /// The row a person sees after the dispatcher's park of a stale gate: the
    /// task is on `paused` with no step recorded, and the row names the gate
    /// and keeps the resume key. Fails without the row's check: it reads
    /// "→ queued — [r] resumes it".
    #[test]
    fn a_parked_row_names_the_gate_at_its_pipeline_lacks() {
        let (repo, _root_guard) = fixture("parked-stale-gate-row");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some(crate::pipeline::QUEUED));
        let mut task = repo.task("login").unwrap();
        task.front.gate_at = Some("review-renamed".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let rows = rows_of(&repo, &pipelines, &repo.tasks().unwrap()).unwrap();
        assert!(rows[0].resumable);
        assert!(
            rows[0].next.contains("`gate_at: review-renamed`")
                && rows[0].next.contains("change `gate_at:` in the task"),
            "{}",
            rows[0].next
        );
    }

    /// A paused row whose held or parked step the pipeline dropped says what
    /// was lost, in place of "no step named" or a resume that would refuse.
    #[test]
    fn a_paused_row_names_the_step_its_pipeline_no_longer_defines() {
        let (repo, _root_guard) = fixture("paused-missing-step-row");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let mut task = repo.task("login").unwrap();
        task.front.worktree_path = Some("/tmp/spoolway-fake-worktree".into());
        task.front.paused_at = Some("old-name".into());
        task.front.blocked_from = Some("old-name".into());
        task.set_stage_unbanked(crate::pipeline::PAUSED, "stopped");
        task.save().unwrap();

        let rows = rows_of(&repo, &pipelines, &repo.tasks().unwrap()).unwrap();
        assert_eq!(
            rows[0].next,
            "stopped at `old-name`, which `default` no longer defines"
        );
    }

    /// `o` on a headless run, with a terminal editor named, only opens the
    /// row's menu: nothing is opened until `open task` is picked in it, and
    /// the task file is left exactly as it was.
    #[test]
    fn pressing_o_with_no_multiplexer_leaves_the_task_file_unchanged() {
        let (repo, _root_guard) = fixture("open-key-headless");
        let _editor = crate::editor::pin_editor("/bin/sh");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let before = std::fs::read_to_string(repo.task("login").unwrap().path).unwrap();

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("login"));
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('o'))
            .unwrap();

        let after = std::fs::read_to_string(repo.task("login").unwrap().path).unwrap();
        assert_eq!(before, after);
    }

    /// Picking `open task` with `$VISUAL` naming a program that is not on
    /// `PATH` shows the refusal in an `open task` popup, remedy and all,
    /// rather than dropping it. The board keeps drawing under it, every key
    /// but `enter` leaves it open, and `enter` closes it onto the board.
    #[test]
    fn picking_open_with_a_missing_program_shows_the_refusal() {
        use crate::screen::Key;

        let (repo, _root_guard) = fixture("open-key-missing-program");
        let _editor = crate::editor::pin_editor("notepd.exe");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board.frame(&repo, &pipelines, watching).unwrap();
        for key in [Key::Down, Key::Char('o'), Key::Enter] {
            board.on_key(&repo, &pipelines, key).unwrap();
        }

        let BoardMode::Outcome(notice) = &board.mode else {
            panic!("no popup");
        };
        assert_eq!(notice.title, "open task");
        assert_eq!(
            notice.text,
            "o: `notepd.exe` is not on PATH — set $VISUAL or $EDITOR to an editor on PATH, \
             or unset both to use vim"
        );
        assert!(!board.at_rest(), "the popup reads every key");
        let drawn = strip_ansi(&board.frame(&repo, &pipelines, watching).unwrap());
        assert!(drawn.contains("─ open task "), "{drawn}");
        assert!(drawn.contains("`notepd.exe` is not on PATH"), "{drawn}");
        assert!(drawn.contains("login"), "the board under it: {drawn}");

        for key in [Key::Esc, Key::Up, Key::Char('o')] {
            board.on_key(&repo, &pipelines, key).unwrap();
            assert!(matches!(board.mode, BoardMode::Outcome(_)), "{key:?}");
        }
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing));
    }

    /// `pause` then `r` `enter` parks a task and puts it straight back — the
    /// round trip the board leaves nothing behind for: `steps`, `rounds`,
    /// `arrivals` and `arrived_from` come back byte-for-byte,
    /// `rounds_via("implement", "paused")` stays zero, and the row's own NEXT
    /// column carries no loop counter across it.
    #[test]
    fn picking_pause_then_r_round_trips_a_task_without_banking_a_lap() {
        let (repo, _root_guard) = fixture("park-round-trip");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));

        let before = repo.task("login").unwrap();
        let rounds_before = before.front.rounds.clone();
        let arrivals_before = before.front.arrivals.clone();
        let prompts_before = before.front.steps.clone();
        let arrived_from_before = before.front.arrived_from.clone();

        let (_mux, _name) = live_headless_lane(&repo);

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        pick(&mut board, &repo, &pipelines, RowAction::Pause);
        // A live agent lane opens a confirm panel, as a command run does.
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();
        assert_eq!(repo.task("login").unwrap().stage(), crate::pipeline::PAUSED);

        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('r'))
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();

        let after = repo.task("login").unwrap();
        assert_eq!(after.stage(), "implement");
        assert_eq!(after.front.rounds, rounds_before);
        assert_eq!(after.front.arrivals, arrivals_before);
        assert_eq!(after.front.steps, prompts_before);
        assert_eq!(after.front.arrived_from, arrived_from_before);
        assert_eq!(after.rounds_via("implement", crate::pipeline::PAUSED), 0);
        assert_eq!(after.rounds_via(crate::pipeline::PAUSED, "implement"), 0);

        let log = after.section("## Status Log").unwrap();
        assert!(log.contains("paused from the board"), "{log}");
        assert!(log.contains("put back from the board"), "{log}");
        assert!(!log.to_lowercase().contains("unblocked"), "{log}");

        let tasks = repo.tasks().unwrap();
        let graph = Graph::build(&tasks, &repo.archive_dir());
        let rows = build_rows(
            &repo,
            &tasks,
            &pipelines,
            &graph,
            &[],
            &Default::default(),
            None,
        )
        .unwrap();
        let row = rows.iter().find(|r| r.id == "login").unwrap();
        assert!(!row.next.contains("loop"), "{}", row.next);
    }

    /// `pause` on a row with nothing live parks it straight to `paused` with no
    /// panel at all — from `queued`, and from a real step sitting in the gap
    /// between two lanes. `queued` is the one case that leaves no
    /// `parked_from` at all: it is not a step any pipeline declares, so a
    /// breadcrumb naming it would never be spent.
    ///
    /// A third state used to be walked here: a row parked on a quota clock.
    /// The quota gate is gone, and with it `parked_until` and
    /// `parked_window`, so there is no such row left to park.
    #[test]
    fn picking_pause_with_nothing_live_parks_at_once_from_every_such_state() {
        let (repo, _root_guard) = fixture("pause-nothing-live");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "queued-task", &[], None, Some("queued-task"));
        add_to(&repo, "gap-task", &[], Some("implement"), Some("gap-task"));

        let mut board = Board::for_test();
        let cases = [("queued-task", None), ("gap-task", Some("implement"))];
        for (id, from) in cases {
            board.cursor = Some(id.to_string());
            pick(&mut board, &repo, &pipelines, RowAction::Pause);
            // No panel opened — the mode never left `Browsing`.
            assert!(matches!(board.mode, BoardMode::Browsing), "pausing {id}");
            let task = repo.task(id).unwrap();
            assert_eq!(task.stage(), crate::pipeline::PAUSED, "pausing {id}");
            assert_eq!(task.front.parked_from.as_deref(), from, "pausing {id}");
        }
    }

    /// The menu offers no `pause` on a `paused` row — already stopped and
    /// already waiting on a person, not a state to park over again.
    #[test]
    fn the_menu_offers_no_pause_on_a_paused_row() {
        let (repo, _root_guard) = fixture("pause-noop-states");
        let pipelines = Pipelines::builtin();
        add(&repo, "already-paused", &[], None);
        let mut paused = repo.task("already-paused").unwrap();
        paused.front.paused_at = Some("implement".into());
        paused.set_stage(crate::pipeline::PAUSED, None);
        paused.save().unwrap();

        let mut board = Board::for_test();
        let before = std::fs::read_to_string(repo.task("already-paused").unwrap().path).unwrap();
        board.cursor = Some("already-paused".to_string());
        let items = menu_items(&mut board, &repo, &pipelines);
        assert!(!items.contains(&RowAction::Pause), "{items:?}");
        let after = std::fs::read_to_string(repo.task("already-paused").unwrap().path).unwrap();
        assert_eq!(before, after);
    }

    /// An item picked after its row changed state does nothing, as its key
    /// did on such a row: `pause` listed on a queued row that someone
    /// paused while the menu was open opens no panel and leaves the task as
    /// it now is.
    #[test]
    fn an_item_its_row_no_longer_allows_does_nothing_when_picked() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("menu-gone-stale");
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], None);

        let mut board = Board::for_test();
        board.cursor = Some("login".to_string());
        board.on_key(&repo, &pipelines, Key::Char('o')).unwrap();
        board.on_key(&repo, &pipelines, Key::Down).unwrap();
        let BoardMode::Options(menu) = &board.mode else {
            panic!("`o` opened no menu");
        };
        assert_eq!(menu.items[menu.cursor], RowAction::Pause);

        let mut task = repo.task("login").unwrap();
        task.front.paused_at = Some("implement".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();
        let before = std::fs::read_to_string(&task.path).unwrap();

        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing));
        assert_eq!(std::fs::read_to_string(&task.path).unwrap(), before);
    }

    /// `pause` on a `blocked` row with nothing live parks it at once, no panel
    /// — the same road `queued` and a real step in the gap between two lanes
    /// already take: a `blocked` row is not a state `pause` skips any more,
    /// only `paused` is. `blocked_from` survives the park untouched, sitting
    /// beside the fresh `parked_from: blocked` it now carries too.
    #[test]
    fn picking_pause_on_a_blocked_row_with_nothing_live_parks_it_at_once() {
        let (repo, _root_guard) = fixture("pause-blocked-idle");
        let pipelines = Pipelines::builtin();
        add(&repo, "stuck", &[], Some(crate::pipeline::BLOCKED));
        let mut task = repo.task("stuck").unwrap();
        task.front.blocked_from = Some("implement".into());
        task.save().unwrap();

        let mut board = Board::for_test();
        board.cursor = Some("stuck".to_string());
        pick(&mut board, &repo, &pipelines, RowAction::Pause);

        assert!(matches!(board.mode, BoardMode::Browsing));
        let task = repo.task("stuck").unwrap();
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(
            task.front.parked_from.as_deref(),
            Some(crate::pipeline::BLOCKED)
        );
        assert_eq!(task.front.blocked_from.as_deref(), Some("implement"));
    }

    /// `pause` on a `blocked` row whose unblocker is mid-turn opens the same
    /// single-abort panel a live `implement` turn would, and `enter`
    /// interrupts that lane exactly as it would any other — the reach this
    /// task adds. `blocked_from` is left standing beside the `parked_from`
    /// the park writes, and `resume` afterwards carries the session back
    /// onto `blocked` rather than opening a fresh one.
    #[test]
    fn picking_pause_on_a_blocked_row_with_a_live_unblocker_interrupts_it_and_resumes_onto_blocked()
    {
        let (repo, _root_guard) = fixture("pause-blocked-live-lane");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "stuck", &[], Some(crate::pipeline::BLOCKED));
        let mut task = repo.task("stuck").unwrap();
        task.front.blocked_from = Some("implement".into());
        task.save().unwrap();

        let (mux, name) =
            live_headless_lane_at(&repo, "stuck", crate::pipeline::BLOCKED, "unblocker");

        let mut board = Board::for_test();
        board.cursor = Some("stuck".to_string());
        pick(&mut board, &repo, &pipelines, RowAction::Pause);
        let frame = strip(
            &board
                .frame(
                    &repo,
                    &pipelines,
                    Phase::Watching {
                        holder: None,
                        dispatching: false,
                    },
                )
                .unwrap(),
        );
        assert!(frame.contains("pause stuck"), "{frame}");
        assert_eq!(
            repo.task("stuck").unwrap().stage(),
            crate::pipeline::BLOCKED
        );

        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();

        assert!(
            mux.list_lanes().unwrap().iter().all(|l| l.name != name),
            "headless has no keyboard, so an interrupt ends the turn"
        );
        let task = repo.task("stuck").unwrap();
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert_eq!(
            task.front.parked_from.as_deref(),
            Some(crate::pipeline::BLOCKED)
        );
        assert_eq!(task.front.blocked_from.as_deref(), Some("implement"));

        crate::status::resume_task(&repo, &pipelines, "stuck").unwrap();
        let task = repo.task("stuck").unwrap();
        assert_eq!(task.stage(), crate::pipeline::BLOCKED);
        assert_eq!(task.front.resume.as_deref(), Some(crate::pipeline::BLOCKED));
        assert_eq!(task.front.blocked_from.as_deref(), Some("implement"));
    }

    /// `unqueue` on a queued row with nothing depending on it opens a panel
    /// naming the task and the pending path it would land at, and answering it
    /// moves the task there with every reserved key gone from its
    /// frontmatter — accepted unchanged by a fresh `queue add --from`.
    #[test]
    fn picking_unqueue_on_an_unstarted_task_moves_it_back_to_pending() {
        let (repo, _root_guard) = fixture("unqueue-cursor");
        let pipelines = Pipelines::builtin();
        add(&repo, "chain-refusals", &[], None);
        assert_eq!(repo.task("chain-refusals").unwrap().stage(), "queued");

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("chain-refusals"));
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
        let frame = strip(
            &board
                .frame(
                    &repo,
                    &pipelines,
                    Phase::Watching {
                        holder: None,
                        dispatching: false,
                    },
                )
                .unwrap(),
        );
        assert!(frame.contains("unqueue chain-refusals"), "{frame}");
        assert!(frame.contains("chain-refusals.md"), "{frame}");
        assert!(
            !frame.contains("> unqueue it"),
            "one answer, so no row: {frame}"
        );
        assert!(frame.contains("[enter] confirm   [esc] close"), "{frame}");
        // Still sitting in the queue — nothing moves until the panel is
        // answered.
        assert!(repo.task("chain-refusals").is_ok());

        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();

        assert!(!repo.queue_dir().join("chain-refusals.md").exists());
        let pending_doc = repo.pending_dir().join("chain-refusals.md");
        assert!(pending_doc.exists());
        let raw = std::fs::read_to_string(&pending_doc).unwrap();
        for reserved in crate::commands::RESERVED_KEYS {
            assert!(
                !raw.contains(&format!("{reserved}:")),
                "{reserved}: leaked into {raw}"
            );
        }

        // `spoolway task contract --from` — the acceptance criterion's own
        // words — runs the same validation `queue add --from` does and
        // writes nothing; it has to accept the task exactly as it is.
        let contract_args = crate::cli::TaskContractArgs {
            from: vec![pending_doc.display().to_string()],
            base: None,
        };
        crate::commands::task_contract(&repo, &pipelines, &contract_args, &repo.root).unwrap();

        // And the task a fresh `queue add --from` accepts unchanged,
        // exactly as it did the first time — so it can be queued again
        // without editing it by hand.
        let queue_args = crate::cli::QueueAddArgs {
            from: vec![pending_doc.display().to_string()],
            base: Some("group/demo".to_string()),
            dry_run: false,
            no_tracking: Vec::new(),
        };
        crate::commands::queue_add(&repo, &pipelines, &queue_args, &repo.root, false).unwrap();
        assert_eq!(repo.task("chain-refusals").unwrap().stage(), "queued");
    }

    /// `esc` on `unqueue`'s panel leaves the queue exactly as it was.
    #[test]
    fn pressing_esc_on_the_unqueue_panel_moves_nothing() {
        let (repo, _root_guard) = fixture("unqueue-esc");
        let pipelines = Pipelines::builtin();
        add(&repo, "solo", &[], None);

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Esc)
            .unwrap();

        assert_eq!(repo.task("solo").unwrap().stage(), "queued");
        assert!(!repo.pending_dir().join("solo.md").exists());
    }

    /// The menu offers no `unqueue` on a row standing on a step, however idle
    /// it looks between passes: its checkout is torn down only once the task
    /// has stopped on `paused`, `blocked` or `hook_failed`.
    #[test]
    fn the_menu_offers_no_unqueue_on_a_started_task() {
        let (repo, _root_guard) = fixture("unqueue-started");
        let pipelines = Pipelines::builtin();
        add(&repo, "under-way", &[], Some("implement"));

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        let items = menu_items(&mut board, &repo, &pipelines);
        assert!(!items.contains(&RowAction::Unqueue), "{items:?}");
        assert_eq!(repo.task("under-way").unwrap().stage(), "implement");
    }

    /// Task `id` parked on `paused` in a worktree of its own on `task/<id>`,
    /// as a lane that ran and was paused leaves it. Returns the worktree.
    fn paused_in_worktree(repo: &Repo, id: &str) -> PathBuf {
        let worktree = repo.worktree_root().join(format!("task-{id}"));
        let branch = format!("task/{id}");
        crate::repo::run(
            &repo.root,
            "git",
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                &worktree.display().to_string(),
            ],
        )
        .unwrap();
        let mut task = repo.task(id).unwrap();
        task.set_stage(crate::pipeline::PAUSED, None);
        task.front.parked_from = Some("implement".into());
        task.front.branch = Some(branch);
        task.front.worktree_path = Some(worktree.clone());
        task.save().unwrap();
        worktree
    }

    /// Whether `branch` is a local branch of `repo`.
    fn has_branch(repo: &Repo, branch: &str) -> bool {
        crate::repo::run(
            &repo.root,
            "git",
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_ok()
    }

    /// The menu lists `unqueue` on every stopped row — queued, paused,
    /// blocked and hook_failed — and on none that is running: a row on a
    /// step, a blocked row whose unblocker lane is at work, or a done row.
    /// Fails before the change, which listed it on the queued row alone.
    #[test]
    fn the_menu_offers_unqueue_on_every_stopped_row_and_no_running_one() {
        let (repo, _root_guard) = fixture("unqueue-stopped-rows");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add_to(&repo, "waiting", &[], None, Some("a"));
        add_to(
            &repo,
            "paused",
            &[],
            Some(crate::pipeline::PAUSED),
            Some("b"),
        );
        add_to(
            &repo,
            "blocked",
            &[],
            Some(crate::pipeline::BLOCKED),
            Some("c"),
        );
        add_to(
            &repo,
            "hooked",
            &[],
            Some(crate::pipeline::HOOK_FAILED),
            Some("d"),
        );
        add_to(&repo, "running", &[], Some("implement"), Some("e"));
        add_to(
            &repo,
            "staffed",
            &[],
            Some(crate::pipeline::BLOCKED),
            Some("f"),
        );
        add_to(
            &repo,
            "finished",
            &[],
            Some(crate::pipeline::DONE),
            Some("g"),
        );
        let (mux, _name) = live_headless_lane_at(&repo, "staffed", "blocked", "unblocker");

        for (id, listed) in [
            ("waiting", true),
            ("paused", true),
            ("blocked", true),
            ("hooked", true),
            ("running", false),
            ("staffed", false),
            ("finished", false),
        ] {
            let items = row_actions(&repo, &pipelines, id, &*mux).unwrap();
            assert_eq!(
                items.contains(&RowAction::Unqueue),
                listed,
                "{id}: {items:?}"
            );
        }
    }

    /// `unqueue` on a paused task with a worktree opens the panel that says
    /// its branch and worktree are deleted for good, in place of the line
    /// saying nothing has run, and lists every task after it in its group.
    /// `enter` removes the worktree, deletes the branch and carries all
    /// three to pending, with a dispatcher holding the run lock or with none.
    /// Fails before the change, whose menu offered no `unqueue` on the row.
    #[test]
    fn picking_unqueue_on_a_paused_task_tears_it_down_and_carries_its_chain() {
        for dispatching in [false, true] {
            let (repo, _root_guard) = fixture(&format!("unqueue-paused-{dispatching}"));
            crate::mux::force_headless_for_test();
            let pipelines = Pipelines::builtin();
            add(&repo, "sessions", &[], None);
            add(&repo, "profile", &["sessions"], None);
            add(&repo, "settings", &["profile"], None);
            let worktree = paused_in_worktree(&repo, "sessions");
            let _held =
                dispatching.then(|| crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap());

            let mut board = Board::for_test();
            board.cursor = Some("sessions".into());
            pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
            let BoardMode::ConfirmUnqueue(confirm) = &board.mode else {
                panic!("the unqueue panel did not open");
            };
            let text = unqueue_confirm_panel(confirm, None).join("\n");
            assert!(
                text.contains("sessions has a branch and a worktree."),
                "{text}"
            );
            assert!(
                text.contains("both are deleted and cannot be recovered."),
                "{text}"
            );
            assert!(text.contains("3 tasks go back to:"), "{text}");
            assert!(!text.contains("nothing has run"), "{text}");
            assert!(!text.contains("queue tab"), "{text}");

            board
                .on_key(&repo, &pipelines, crate::screen::Key::Enter)
                .unwrap();

            assert!(matches!(board.mode, BoardMode::Browsing), "{dispatching}");
            assert!(!worktree.exists(), "the worktree is removed");
            assert!(!has_branch(&repo, "task/sessions"), "the branch is deleted");
            for id in ["sessions", "profile", "settings"] {
                assert!(repo.task(id).is_err(), "{id} left the queue");
                assert!(repo.pending_dir().join(format!("{id}.md")).exists(), "{id}");
            }
        }
    }

    /// `enter` on an `unqueue` panel whose tasks changed since it opened does
    /// nothing and draws the panel again as it stands now, saying so: a new
    /// dependent joins the chain, and a resumed task, no longer stopped, is
    /// named as such. Only an `enter` on a panel that still holds unqueues.
    /// Fails before the change, which unqueued whatever its chain had named.
    #[test]
    fn enter_on_a_changed_unqueue_panel_redraws_it_instead_of_acting() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("unqueue-panel-changed");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "sessions", &[], None);
        let worktree = paused_in_worktree(&repo, "sessions");

        let mut board = Board::for_test();
        board.cursor = Some("sessions".into());
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
        add(&repo, "profile", &["sessions"], None);
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();

        let BoardMode::ConfirmUnqueue(confirm) = &board.mode else {
            panic!("the panel closed over a chain that changed");
        };
        assert_eq!(confirm.chain.len(), 2, "{confirm:?}");
        assert_eq!(confirm.error.as_deref(), Some(REDRAWN));
        assert!(worktree.exists() && repo.task("sessions").is_ok());

        let mut task = repo.task("sessions").unwrap();
        task.set_stage("implement", None);
        task.save().unwrap();
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        let BoardMode::ConfirmUnqueue(confirm) = &board.mode else {
            panic!("the panel closed over a task that is running again");
        };
        assert!(
            confirm
                .error
                .as_deref()
                .is_some_and(|e| e.contains("no longer stopped")),
            "{confirm:?}"
        );
        assert!(worktree.exists() && repo.task("sessions").is_ok());

        let mut task = repo.task("sessions").unwrap();
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();
        board.on_key(&repo, &pipelines, Key::Esc).unwrap();
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        assert!(matches!(board.mode, BoardMode::Browsing));
        assert!(!worktree.exists());
        assert!(repo.pending_dir().join("profile.md").exists());
    }

    /// The same redraw guards a task that never started: a dependent queued
    /// while its panel is open is drawn into it, not carried unseen.
    #[test]
    fn enter_on_a_changed_unqueue_panel_of_an_unstarted_task_redraws_it() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("unqueue-panel-changed-queued");
        let pipelines = Pipelines::builtin();
        add(&repo, "solo", &[], None);

        let mut board = Board::for_test();
        board.cursor = Some("solo".into());
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
        add(&repo, "after", &["solo"], None);
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();

        let BoardMode::ConfirmUnqueue(confirm) = &board.mode else {
            panic!("the panel closed over a chain that changed");
        };
        assert_eq!(confirm.chain.len(), 2, "{confirm:?}");
        assert!(repo.task("solo").is_ok() && repo.task("after").is_ok());
    }

    /// The lanes an `unqueue` panel is read against are listed only for a
    /// task that has started. A task that never started, or one the queue no
    /// longer has, gets none without the multiplexer being asked, so one that
    /// will not list keeps nothing unstarted from being unqueued. Fails on a
    /// board that lists the lanes before looking at the task, as
    /// `begin_unqueue` did, which then opened no panel at all.
    #[test]
    fn the_unqueue_lanes_are_listed_only_for_a_started_task() {
        let (repo, _root_guard) = fixture("unqueue-lanes-started-only");
        add_to(&repo, "waiting", &[], None, Some("a"));
        add_to(
            &repo,
            "paused",
            &[],
            Some(crate::pipeline::PAUSED),
            Some("b"),
        );
        let tasks = repo.tasks().unwrap();
        let refused = || -> Result<Vec<crate::mux::Lane>> {
            anyhow::bail!("herdr agent list: the server is not running")
        };

        assert!(
            unqueue_lanes(&tasks, "waiting", refused)
                .unwrap()
                .is_empty()
        );
        assert!(unqueue_lanes(&tasks, "gone", refused).unwrap().is_empty());
        assert!(unqueue_lanes(&tasks, "paused", refused).is_err());
    }

    /// `enter` on an unstarted task's panel keeps the panel open with a
    /// refusal when a newer draft of any task in it already sits in pending,
    /// the head or one after it. The refusal comes before anything moves, so
    /// a draft under the last task of the chain cannot leave the head in
    /// pending and a task after it queued on a dependency that is nowhere.
    /// Fails before the change, which moved the head first, then refused
    /// the dependent.
    #[test]
    fn enter_on_an_unstarted_unqueue_panel_refuses_before_moving_anything() {
        use crate::screen::Key;
        for stays in ["solo", "after"] {
            let (repo, _root_guard) = fixture(&format!("unqueue-unstarted-{stays}-stays"));
            let pipelines = Pipelines::builtin();
            add(&repo, "solo", &[], None);
            add(&repo, "after", &["solo"], None);

            let mut board = Board::for_test();
            board.cursor = Some("solo".into());
            pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
            std::fs::create_dir_all(repo.pending_dir()).unwrap();
            let draft = repo.pending_dir().join(format!("{stays}.md"));
            std::fs::write(&draft, "a newer draft\n").unwrap();
            board.on_key(&repo, &pipelines, Key::Enter).unwrap();

            let BoardMode::ConfirmUnqueue(confirm) = &board.mode else {
                panic!("{stays}: the panel closed over a task that stayed queued");
            };
            let refusal = format!(
                "did not unqueue `solo`: a newer draft of `{stays}` is already at {}",
                draft.display()
            );
            assert!(
                confirm
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains(&refusal)),
                "{stays}: {confirm:?}"
            );
            assert!(repo.task("solo").is_ok(), "solo is still queued");
            assert!(repo.task("after").is_ok(), "after is still queued");
            assert_eq!(std::fs::read_to_string(&draft).unwrap(), "a newer draft\n");
            for id in ["solo", "after"].into_iter().filter(|id| *id != stays) {
                assert!(
                    !repo.pending_dir().join(format!("{id}.md")).exists(),
                    "{stays}: {id} must not have moved"
                );
            }
        }
    }

    /// The line the command prints after the teardown says what was there to
    /// delete: a branch with its worktree, a branch alone, a worktree whose
    /// recorded branch is not a local one, and nothing when the worktree a
    /// person removed by hand was all there was. Fails when either of the two
    /// one-sided forms is swapped or dropped, and when a worktree that is no
    /// longer on disk is claimed deleted.
    #[test]
    fn the_deletion_line_names_only_what_there_is_to_delete() {
        let (repo, _root_guard) = fixture("unqueue-deletion-line");
        let there = repo.root.join("a-worktree");
        std::fs::create_dir_all(&there).unwrap();
        let gone = repo.root.join("removed-by-hand");

        // (id, has a local branch, recorded worktree, the line said)
        let cases = [
            (
                "both",
                true,
                Some(&there),
                Some("deleted branch task/both and its worktree".to_string()),
            ),
            (
                "branch-only",
                true,
                None,
                Some("deleted branch task/branch-only".to_string()),
            ),
            (
                "worktree-only",
                false,
                Some(&there),
                Some(format!("deleted worktree {}", there.display())),
            ),
            (
                "ghost-worktree",
                true,
                Some(&gone),
                Some("deleted branch task/ghost-worktree".to_string()),
            ),
            ("ghost-only", false, Some(&gone), None),
        ];
        for (id, local, worktree, line) in cases {
            add_to(&repo, id, &[], Some(crate::pipeline::PAUSED), Some(id));
            if local {
                crate::repo::run(&repo.root, "git", &["branch", &format!("task/{id}")]).unwrap();
            }
            let mut task = repo.task(id).unwrap();
            task.front.branch = Some(format!("task/{id}"));
            task.front.worktree_path = worktree.cloned();
            task.save().unwrap();
            let task = repo.task(id).unwrap();

            assert_eq!(unqueue_deletion_line(&repo, &task), line, "{id}");
            assert_eq!(
                matches!(unqueue_lead(&repo, &task), UnqueueLead::Deletes),
                line.is_some(),
                "{id}: the popup's lead reads the same facts"
            );
        }
    }

    /// `unqueue` on a task a still-queued task depends on opens a panel naming
    /// both, the dependent marked with what it depends on, and `enter`
    /// carries both back to pending, leaving neither in the queue.
    #[test]
    fn picking_unqueue_on_a_task_a_queued_dependent_names_carries_both() {
        let (repo, _root_guard) = fixture("unqueue-depended-on");
        let pipelines = Pipelines::builtin();
        add(&repo, "drop-walk", &[], None);
        add(&repo, "chain-refusals", &["drop-walk"], None);

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        // `drop-walk` is the dependency, so it sorts first, and the frame
        // above already landed the cursor on it.
        assert_eq!(board.cursor.as_deref(), Some("drop-walk"));
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);

        let frame = strip(
            &board
                .frame(
                    &repo,
                    &pipelines,
                    Phase::Watching {
                        holder: None,
                        dispatching: false,
                    },
                )
                .unwrap(),
        );
        assert!(frame.contains("unqueue drop-walk"), "{frame}");
        assert!(frame.contains("2 tasks go back to:"), "{frame}");
        assert!(frame.contains("drop-walk"), "{frame}");
        assert!(
            frame.contains("chain-refusals   (depends on drop-walk)"),
            "{frame}"
        );
        assert!(
            !frame.contains("> unqueue them"),
            "one answer, so no row: {frame}"
        );
        assert!(frame.contains("[enter] confirm   [esc] close"), "{frame}");
        // Still sitting in the queue — nothing moves until the panel is
        // answered.
        assert_eq!(repo.task("drop-walk").unwrap().stage(), "queued");
        assert_eq!(repo.task("chain-refusals").unwrap().stage(), "queued");

        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();

        assert!(repo.pending_dir().join("drop-walk.md").exists());
        assert!(repo.pending_dir().join("chain-refusals.md").exists());
        assert!(!repo.queue_dir().join("drop-walk.md").exists());
        assert!(!repo.queue_dir().join("chain-refusals.md").exists());
        // Both rows left the table together, so the cursor clears rather
        // than pointing at either one.
        assert_eq!(board.cursor, None);
    }

    /// `unqueue` walks a chain of more than one hop, carrying every unstarted
    /// task that reaches the cursor's own task through `depends_on` — not just
    /// its immediate dependent.
    #[test]
    fn picking_unqueue_carries_a_chain_two_hops_deep() {
        let (repo, _root_guard) = fixture("unqueue-chain-two-hops");
        let pipelines = Pipelines::builtin();
        add(&repo, "alpha", &[], None);
        add(&repo, "beta", &["alpha"], None);
        add(&repo, "gamma", &["beta"], None);
        add_to(&repo, "unrelated", &[], None, Some("unrelated"));

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("alpha"));
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);

        let frame = strip(
            &board
                .frame(
                    &repo,
                    &pipelines,
                    Phase::Watching {
                        holder: None,
                        dispatching: false,
                    },
                )
                .unwrap(),
        );
        assert!(frame.contains("unqueue alpha"), "{frame}");
        assert!(frame.contains("3 tasks go back to:"), "{frame}");
        assert!(frame.contains("beta    (depends on alpha)"), "{frame}");
        assert!(frame.contains("gamma   (depends on beta)"), "{frame}");

        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();

        assert!(repo.pending_dir().join("alpha.md").exists());
        assert!(repo.pending_dir().join("beta.md").exists());
        assert!(repo.pending_dir().join("gamma.md").exists());
        // `unrelated` names none of them in its own `depends_on`, so the
        // chain never reaches it — it stays queued and is where the cursor
        // lands once the three that did leave are gone.
        assert_eq!(repo.task("unrelated").unwrap().stage(), "queued");
        assert_eq!(board.cursor.as_deref(), Some("unrelated"));
    }

    /// `unqueue` moves the cursor to the row underneath the one it just removed
    /// — the same row `↓` would have reached — rather than leaving it naming a
    /// task the board no longer shows.
    #[test]
    fn picking_unqueue_moves_the_cursor_to_the_row_underneath() {
        let (repo, _root_guard) = fixture("unqueue-cursor-advances");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "chain-refusals", &[], None, Some("chain-refusals"));
        add_to(&repo, "month-instant", &[], None, Some("month-instant"));

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("chain-refusals"));
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();

        assert_eq!(board.cursor.as_deref(), Some("month-instant"));
        assert!(!repo.queue_dir().join("chain-refusals.md").exists());
    }

    /// An `unqueue` whose chain takes a collapsed group's first task leaves
    /// the cursor on that group's row, named by the task that is now its
    /// first, and `↓` walks on from there to the next row rather than back
    /// to the board's first: the stops are worked out again over the rows
    /// that stay, without waiting for the next reading.
    #[test]
    fn unqueueing_a_collapsed_groups_first_task_lands_on_its_row_as_a_stop() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("unqueue-collapsed-first");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "api", &[], None, Some("api"));
        add_to(&repo, "ui-shell", &["api"], None, Some("ui"));
        add_to(
            &repo,
            "ui-forms",
            &["ui-shell"],
            Some("implement"),
            Some("ui"),
        );
        add_to(&repo, "loose", &[], None, None);
        let watching = Phase::Watching {
            holder: None,
            dispatching: false,
        };

        let mut board = Board::for_test();
        board.frame(&repo, &pipelines, watching).unwrap();
        board.cursor = Some("ui-forms".to_string());
        board.on_key(&repo, &pipelines, Key::Left).unwrap();
        assert_eq!(board.cursor.as_deref(), Some("ui-shell"));

        board.cursor = Some("api".to_string());
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
        board.on_key(&repo, &pipelines, Key::Enter).unwrap();
        assert!(!repo.queue_dir().join("ui-shell.md").exists());
        assert_eq!(board.cursor.as_deref(), Some("ui-forms"));

        board.on_key(&repo, &pipelines, Key::Down).unwrap();
        assert_eq!(board.cursor.as_deref(), Some("loose"));
    }

    /// `unqueue` on the only row left clears the cursor rather than pointing it
    /// at the very task it just removed — `shift_cursor` wrapping to a single
    /// row's own position is the one case [`Board::on_key_unqueue_confirm`]
    /// has to catch itself.
    #[test]
    fn picking_unqueue_on_the_last_row_clears_the_cursor() {
        let (repo, _root_guard) = fixture("unqueue-cursor-clears");
        let pipelines = Pipelines::builtin();
        add(&repo, "solo", &[], None);

        let mut board = Board::for_test();
        // The cursor walks the last frame's own rows, so the board has to
        // have drawn one — the dispatch loop draws before it reads a key.
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        assert_eq!(board.cursor.as_deref(), Some("solo"));
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();

        assert_eq!(board.cursor, None);
        assert!(!repo.queue_dir().join("solo.md").exists());
    }

    /// `p`, `s`, `u` and `U` no longer act on the board: each one that
    /// used to pause, restart, unqueue or unqueue everything opens no panel
    /// and moves no task, on a running row and on a queued one alike. The
    /// options menu is the only way to them now.
    #[test]
    fn the_removed_row_keys_do_nothing_on_the_board() {
        use crate::screen::Key;
        let (repo, _root_guard) = fixture("removed-row-keys");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add_to(&repo, "month-instant", &[], None, Some("month-instant"));
        add(&repo, "login", &[], Some("implement"));
        let (mux, name) = live_headless_lane(&repo);
        let read = |id: &str| std::fs::read_to_string(repo.task(id).unwrap().path).unwrap();
        let before = [read("month-instant"), read("login")];

        let mut board = Board::for_test();
        for id in ["month-instant", "login"] {
            board.cursor = Some(id.to_string());
            for key in ['p', 's', 'u', 'U'] {
                board.on_key(&repo, &pipelines, Key::Char(key)).unwrap();
                assert!(matches!(board.mode, BoardMode::Browsing), "{key} on {id}");
            }
        }

        assert_eq!([read("month-instant"), read("login")], before);
        assert!(repo.queue_dir().join("month-instant.md").exists());
        assert!(!repo.pending_dir().join("month-instant.md").exists());
        assert!(mux.list_lanes().unwrap().iter().any(|l| l.name == name));
    }

    /// Unqueuing a row whose pending draft has been rewritten since it was
    /// queued leaves both files where they are, rather than dropping the
    /// stale queued copy on top of the newer draft. See review finding 49.
    #[test]
    fn unqueue_does_not_overwrite_a_newer_pending_draft() {
        let (repo, _root_guard) = fixture("unqueue-keeps-newer-draft");
        add(&repo, "solo", &[], None);

        let draft = repo.pending_dir().join("solo.md");
        std::fs::create_dir_all(draft.parent().unwrap()).unwrap();
        std::fs::write(
            &draft,
            "---\nid: solo\nstage: queued\ngroup: demo\n---\n## Goal\n\nthe newer draft\n",
        )
        .unwrap();

        unqueue_task(&repo, "solo").unwrap();

        assert!(
            repo.queue_dir().join("solo.md").exists(),
            "the queued copy is left in place"
        );
        assert!(
            std::fs::read_to_string(&draft)
                .unwrap()
                .contains("the newer draft"),
            "the pending draft is untouched"
        );
    }

    /// Queue a copy of `routine` numbered `id`, the way the routines tab
    /// does: an ordinary queued task whose frontmatter carries `routine:`.
    /// The routine's own file is written under `.spoolway/routines/` only
    /// when `file` is true.
    fn add_routine_copy(repo: &Repo, id: &str, routine: &str, file: bool) -> PathBuf {
        let path = repo
            .routines_dir()
            .join(routine)
            .join(format!("{routine}.md"));
        if file {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                format!("---\nid: {routine}\ngroup: {routine}\npipeline: default\n---\n## Goal\n\nDo it.\n"),
            )
            .unwrap();
        }
        add_to(repo, id, &[], None, Some(routine));
        let mut copy = repo.task(id).unwrap();
        copy.front.routine = Some(routine.into());
        copy.save().unwrap();
        path
    }

    /// Unqueuing a copy of a routine that still has its file deletes the
    /// copy. Writing it to pending would leave a duplicate of a routine that
    /// never left `.spoolway/routines/`, listed on the queue tab, and the
    /// routine file is left as it was.
    #[test]
    fn unqueuing_a_routine_copy_deletes_it_instead_of_drafting_it() {
        let (repo, _root_guard) = fixture("unqueue-routine-copy-deleted");
        let routine_file = add_routine_copy(&repo, "nightly-3", "nightly", true);
        let before = std::fs::read_to_string(&routine_file).unwrap();

        unqueue_task(&repo, "nightly-3").unwrap();

        assert!(
            !repo.queue_dir().join("nightly-3.md").exists(),
            "the copy's queue file is gone"
        );
        assert!(
            !repo.pending_dir().join("nightly-3.md").exists(),
            "nothing is written to pending for the copy"
        );
        assert_eq!(std::fs::read_to_string(&routine_file).unwrap(), before);
    }

    /// A copy whose routine file has been deleted or renamed since it was
    /// queued is the only copy of that task, so unqueuing it carries it to
    /// pending as a draft with its `routine:` dropped.
    #[test]
    fn unqueuing_a_routine_copy_whose_routine_is_gone_carries_it_to_pending() {
        let (repo, _root_guard) = fixture("unqueue-routine-copy-orphan");
        add_routine_copy(&repo, "gone-2", "gone", false);

        unqueue_task(&repo, "gone-2").unwrap();

        assert!(!repo.queue_dir().join("gone-2.md").exists());
        let draft = std::fs::read_to_string(repo.pending_dir().join("gone-2.md")).unwrap();
        assert!(!draft.contains("routine:"));
    }

    /// The rule is decided per task: unqueuing a batch that mixes an
    /// ordinary task with a routine copy drafts the ordinary one and deletes
    /// the copy.
    #[test]
    fn unqueuing_a_mixed_batch_drafts_ordinary_tasks_and_deletes_routine_copies() {
        let (repo, _root_guard) = fixture("unqueue-routine-copy-mixed");
        add(&repo, "solo", &[], None);
        add_routine_copy(&repo, "nightly-1", "nightly", true);

        unqueue_task(&repo, "solo").unwrap();
        unqueue_task(&repo, "nightly-1").unwrap();

        assert!(repo.pending_dir().join("solo.md").exists());
        assert!(!repo.queue_dir().join("nightly-1.md").exists());
        assert!(!repo.pending_dir().join("nightly-1.md").exists());
    }

    /// A routine copy that a drafted task depends on is carried to pending
    /// with it, not deleted: the draft keeps `depends_on:` naming the copy,
    /// and `queue add` refuses a task whose dependency is in neither the
    /// queue nor the archive. The copy under it in the chain is carried too,
    /// but a copy only other copies depend on is still deleted.
    #[test]
    fn unqueuing_a_chain_keeps_the_copies_a_drafted_task_depends_on() {
        let (repo, _root_guard) = fixture("unqueue-routine-copy-chain");
        add_routine_copy(&repo, "nightly-1", "nightly", true);
        // A group is one chain, so a second copy of a routine has to
        // depend on the first, the way a routine's own tasks do.
        let chained = |id: &str, after: &str, routine: &str| {
            add_to(&repo, id, &[after], None, Some(routine));
            let mut copy = repo.task(id).unwrap();
            copy.front.routine = Some(routine.into());
            copy.save().unwrap();
        };
        chained("nightly-2", "nightly-1", "nightly");
        add_to(&repo, "after", &["nightly-2"], None, Some("nightly"));
        add_routine_copy(&repo, "weekly-1", "weekly", true);
        chained("weekly-2", "weekly-1", "weekly");

        let ids = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let batch = ids(&["nightly-1", "nightly-2", "after", "weekly-1", "weekly-2"]);
        let drafted = drafted_in_batch(&repo, &batch).unwrap();
        for id in &batch {
            unqueue_in(&repo, id, &drafted).unwrap();
        }

        for kept in ["nightly-1", "nightly-2", "after"] {
            assert!(
                repo.pending_dir().join(format!("{kept}.md")).exists(),
                "{kept} goes to pending with the task that depends on it"
            );
        }
        for deleted in ["weekly-1", "weekly-2"] {
            assert!(!repo.queue_dir().join(format!("{deleted}.md")).exists());
            assert!(!repo.pending_dir().join(format!("{deleted}.md")).exists());
        }
    }

    /// The board's `unqueue` on a routine copy with an ordinary task behind
    /// it carries both to pending, so the pair queues again together.
    #[test]
    fn picking_unqueue_on_a_routine_copy_with_a_dependent_carries_both() {
        let (repo, _root_guard) = fixture("unqueue-routine-copy-dependent");
        let pipelines = Pipelines::builtin();
        add_routine_copy(&repo, "nightly-1", "nightly", true);
        add_to(&repo, "after", &["nightly-1"], None, Some("nightly"));

        let mut board = Board::for_test();
        board
            .frame(
                &repo,
                &pipelines,
                Phase::Watching {
                    holder: None,
                    dispatching: false,
                },
            )
            .unwrap();
        board.cursor = Some("nightly-1".into());
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Enter)
            .unwrap();

        assert!(repo.pending_dir().join("nightly-1.md").exists());
        assert!(repo.pending_dir().join("after.md").exists());
        assert!(!repo.queue_dir().join("nightly-1.md").exists());
    }

    /// The panel `unqueue` opens marks a copy as deleted exactly when the
    /// confirm would delete it, with its routine file relative to the
    /// checkout: not when the routine is gone, and not when a task carried to
    /// pending with it depends on it.
    #[test]
    fn the_unqueue_panel_marks_a_copy_deleted_only_when_the_confirm_deletes_it() {
        let opened = |repo: &Repo, id: &str| {
            let pipelines = Pipelines::builtin();
            let mut board = Board::for_test();
            board
                .frame(
                    repo,
                    &pipelines,
                    Phase::Watching {
                        holder: None,
                        dispatching: false,
                    },
                )
                .unwrap();
            board.cursor = Some(id.into());
            pick(&mut board, repo, &pipelines, RowAction::Unqueue);
            match board.mode {
                BoardMode::ConfirmUnqueue(confirm) => confirm
                    .chain
                    .into_iter()
                    .map(|e| (e.id, e.name, e.routine_file))
                    .collect::<Vec<_>>(),
                _ => panic!("the unqueue panel did not open"),
            }
        };

        let (repo, _root_guard) = fixture("unqueue-panel-routine-copy");
        add_routine_copy(&repo, "nightly-1", "nightly", true);
        assert_eq!(
            opened(&repo, "nightly-1"),
            [(
                "nightly-1".to_string(),
                "nightly".to_string(),
                Some(PathBuf::from(".spoolway/routines/nightly/nightly.md")),
            )]
        );

        let (repo, _root_guard) = fixture("unqueue-panel-routine-gone");
        add_routine_copy(&repo, "nightly-1", "nightly", false);
        assert_eq!(
            opened(&repo, "nightly-1"),
            [("nightly-1".to_string(), "nightly".to_string(), None)]
        );

        let (repo, _root_guard) = fixture("unqueue-panel-routine-kept");
        add_routine_copy(&repo, "nightly-1", "nightly", true);
        add_to(&repo, "after", &["nightly-1"], None, Some("nightly"));
        assert_eq!(
            opened(&repo, "nightly-1"),
            [
                ("nightly-1".to_string(), "nightly".to_string(), None),
                ("after".to_string(), "after".to_string(), None),
            ]
        );
    }

    /// Deleting a routine copy also stops and reclaims its hook runs, or the
    /// next queue of the routine would read the old exit code.
    #[test]
    fn deleting_a_routine_copy_forgets_the_hook_runs_of_the_old_run() {
        let (repo, _root_guard) = fixture("unqueue-routine-copy-tracking");
        add_routine_copy(&repo, "nightly-1", "nightly", true);
        std::fs::create_dir_all(repo.tracking_dir()).unwrap();
        let exit = repo.tracking_dir().join("nightly-1 · queued.exit");
        let other = repo.tracking_dir().join("nightly-2 · queued.exit");
        std::fs::write(&exit, "1\n").unwrap();
        std::fs::write(&other, "1\n").unwrap();

        unqueue_task(&repo, "nightly-1").unwrap();

        assert!(!repo.queue_dir().join("nightly-1.md").exists());
        assert!(!exit.exists(), "the old run's exit code must be gone");
        assert!(other.exists(), "another task's run must be left alone");
    }

    /// The `starts_from:` spoolway stamped at a cut does not travel back to
    /// pending, where it would outrank what the person edits there; the one a
    /// person set before any cut does.
    #[test]
    fn unqueue_drops_a_stamped_starts_from_but_keeps_one_set_before_the_cut() {
        let (repo, _root_guard) = fixture("unqueue-starts-from");
        add_to(&repo, "cut", &[], None, Some("cut"));
        let mut cut = repo.task("cut").unwrap();
        cut.front.starts_from = Some("task/old-run".into());
        cut.front.base_commit = Some("abc123".into());
        cut.save().unwrap();
        add_to(&repo, "uncut", &[], None, Some("uncut"));
        let mut uncut = repo.task("uncut").unwrap();
        uncut.front.starts_from = Some("main".into());
        uncut.save().unwrap();

        unqueue_task(&repo, "cut").unwrap();
        unqueue_task(&repo, "uncut").unwrap();

        let read = |id: &str| std::fs::read_to_string(repo.pending_dir().join(format!("{id}.md")));
        assert!(!read("cut").unwrap().contains("starts_from"));
        assert!(read("uncut").unwrap().contains("starts_from: main"));
    }

    /// A `starts_from:` a person wrote into the task they queued survives
    /// the cut and the unqueue, so the redo is cut from the branch they chose.
    /// A task queued with none, whose cut stamped one, comes back with none.
    #[test]
    fn unqueue_of_a_cut_task_keeps_the_starts_from_its_person_wrote() {
        let (repo, _root_guard) = fixture("unqueue-starts-from-given");
        crate::repo::run(&repo.root, "git", &["branch", "feature-x"]).unwrap();
        let path = repo.root.join(".given-doc.md");
        std::fs::write(
            &path,
            "---\nid: given\ntitle: given, done\ngroup: demo\npipeline: default\n\
             starts_from: feature-x\n---\n## Goal\n\nDo the thing.\n",
        )
        .unwrap();
        let args = crate::cli::QueueAddArgs {
            from: vec![path.display().to_string()],
            base: Some("group/demo".to_string()),
            dry_run: false,
            no_tracking: Vec::new(),
        };
        crate::commands::queue_add(&repo, &Pipelines::builtin(), &args, &repo.root, false).unwrap();
        add_to(&repo, "stamped", &[], None, Some("stamped"));
        // The cut: a run and a base commit, and `starts_from:` recorded as the
        // branch used. A person's own value is left as it was written.
        let mut given = repo.task("given").unwrap();
        given.front.run = Some("run-given".into());
        given.front.base_commit = Some("abc123".into());
        given.save().unwrap();
        let mut stamped = repo.task("stamped").unwrap();
        stamped.front.run = Some("run-stamped".into());
        stamped.front.base_commit = Some("abc123".into());
        stamped.front.starts_from = Some("group/demo".into());
        stamped.save().unwrap();

        unqueue_task(&repo, "given").unwrap();
        unqueue_task(&repo, "stamped").unwrap();

        let read = |id: &str| {
            std::fs::read_to_string(repo.pending_dir().join(format!("{id}.md"))).unwrap()
        };
        assert!(read("given").contains("starts_from: feature-x"));
        assert!(!read("stamped").contains("starts_from"));
    }

    /// A task unqueued while it sits at the pause its own `gate_at:` raised
    /// goes back to pending still carrying `gate_at:`, so the redo stops at
    /// the same step again. A task paused for any other reason, or never gated,
    /// gets no `gate_at:`.
    #[test]
    fn a_task_unqueued_at_its_gate_at_pause_keeps_its_gate_at() {
        let (repo, _root_guard) = fixture("unqueue-gate-at");
        for id in ["scheduled", "gated", "plain"] {
            add_to(&repo, id, &[], None, Some(id));
        }
        // The gate fired: `gate_at:` is cleared, the pause records stay.
        let mut scheduled = repo.task("scheduled").unwrap();
        scheduled.front.paused_at = Some("implement".into());
        scheduled.front.paused_by = Some("schedule".into());
        scheduled.set_stage(crate::pipeline::PAUSED, None);
        scheduled.save().unwrap();
        // Held by a step's own `gate:`, which is never stored in the task.
        let mut gated = repo.task("gated").unwrap();
        gated.front.paused_at = Some("implement".into());
        gated.front.paused_by = Some("gate".into());
        gated.set_stage(crate::pipeline::PAUSED, None);
        gated.save().unwrap();

        for id in ["scheduled", "gated", "plain"] {
            let task = repo.task(id).unwrap();
            assert!(carry_to_pending(&repo, &task).unwrap().is_some(), "{id}");
        }

        let read = |id: &str| {
            std::fs::read_to_string(repo.pending_dir().join(format!("{id}.md"))).unwrap()
        };
        assert!(read("scheduled").contains("gate_at: implement"));
        assert!(!read("gated").contains("gate_at:"));
        assert!(!read("plain").contains("gate_at:"));
    }

    /// The letter that opens the resume picker no longer answers it, and
    /// neither `o` nor the `u` that once opened it answers the unqueue
    /// panel, the same as any other unrecognised key — `enter` is the only
    /// key that does now, proven on each panel by the tests above this one.
    #[test]
    fn the_old_confirming_letter_no_longer_answers_any_panel() {
        let (repo, _root_guard) = fixture("panels-ignore-their-own-letter");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "gate-board", &[], None, Some("gate-board"));
        let mut gated = repo.task("gate-board").unwrap();
        gated.front.paused_at = Some("implement".into());
        gated.set_stage(crate::pipeline::PAUSED, None);
        gated.save().unwrap();
        add_to(&repo, "solo", &[], None, Some("solo"));

        let mut board = Board::for_test();

        board.cursor = Some("gate-board".to_string());
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('r'))
            .unwrap();
        board
            .on_key(&repo, &pipelines, crate::screen::Key::Char('r'))
            .unwrap();
        assert!(!matches!(board.mode, BoardMode::Browsing), "resume picker");
        assert_eq!(
            repo.task("gate-board").unwrap().stage(),
            crate::pipeline::PAUSED
        );

        board
            .on_key(&repo, &pipelines, crate::screen::Key::Esc)
            .unwrap();
        board.cursor = Some("solo".to_string());
        pick(&mut board, &repo, &pipelines, RowAction::Unqueue);
        for key in ['u', 'o'] {
            board
                .on_key(&repo, &pipelines, crate::screen::Key::Char(key))
                .unwrap();
            assert!(
                matches!(board.mode, BoardMode::ConfirmUnqueue(_)),
                "unqueue, {key}"
            );
        }
        assert!(repo.task("solo").is_ok());
    }

    /// Press each of `keys` on `board`, in order.
    fn press(board: &mut Board, repo: &Repo, pipelines: &Pipelines, keys: &[crate::screen::Key]) {
        for key in keys {
            board.on_key(repo, pipelines, *key).unwrap();
        }
    }

    /// The picker `board` has open, or a panic naming what it has instead.
    fn open_picker(board: &Board) -> &ResumePicker {
        match &board.mode {
            BoardMode::ResumePicker(picker) => picker,
            _ => panic!("no resume picker is open"),
        }
    }

    /// Put `id` on `paused`, held by a schedule that caught `outcome` at
    /// `step` — what `commands::report` leaves when a gate catches a report.
    fn caught_at_step(repo: &Repo, id: &str, step: &str, outcome: &str) {
        let mut task = repo.task(id).unwrap();
        task.front.last_report = Some(crate::task::LastReport {
            step: step.into(),
            outcome: outcome.into(),
            blocked: outcome == "block",
            ..crate::task::LastReport::neutral()
        });
        task.front.paused_at = Some(step.into());
        task.front.paused_by = Some("schedule".into());
        task.front.blocked_from = (outcome == "block").then(|| step.into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();
    }

    /// `r` on a gate opens the picker as drawn: the header names the stop,
    /// every step of the pipeline is listed in order with the stopped step,
    /// its pass and fail targets labelled, and the cursor on `(next)`.
    #[test]
    fn r_opens_a_picker_listing_every_step_with_the_next_one_preselected() {
        let (repo, _root_guard) = fixture("picker-opens");
        let pipelines = Pipelines::builtin();
        add(&repo, "ship-login", &[], None);
        caught_at_step(&repo, "ship-login", "review", "pass");

        let mut board = Board::for_test();
        board.cursor = Some("ship-login".to_string());
        press(
            &mut board,
            &repo,
            &pipelines,
            &[crate::screen::Key::Char('r')],
        );

        let panel = resume_picker_panel(open_picker(&board), None);
        assert_eq!(
            panel,
            vec![
                format!("{TOP_LEFT}─ resume ship-login ─────────────{TOP_RIGHT}").as_str(),
                "│                                 │",
                "│  paused at review — it passed   │",
                "│                                 │",
                "│    implement   on fail          │",
                "│    review      paused           │",
                "│  > document    on pass (next)   │",
                "│    handover                     │",
                "│                                 │",
                "│    done                         │",
                "│                                 │",
                "│  [enter] confirm   [esc] close  │",
                format!("{BOTTOM_LEFT}─────────────────────────────────{BOTTOM_RIGHT}").as_str(),
            ],
        );
        assert_eq!(
            repo.task("ship-login").unwrap().stage(),
            crate::pipeline::PAUSED,
            "opening the picker moves nothing"
        );

        // `esc` closes it and still moves nothing.
        press(&mut board, &repo, &pipelines, &[crate::screen::Key::Esc]);
        assert!(matches!(board.mode, BoardMode::Browsing));
        assert_eq!(
            repo.task("ship-login").unwrap().stage(),
            crate::pipeline::PAUSED
        );
    }

    /// `r` `enter` lands every kind of held row on its own `(next)` step —
    /// the one `resume_road` names: a gate on its `on_pass`, a `pause` park
    /// back on the step it left, a block on the step it blocked at, and a
    /// caught fail at an agent step on its `on_fail`, never its `on_pass`.
    #[test]
    fn r_enter_lands_each_kind_of_hold_on_its_next_step() {
        let (repo, _root_guard) = fixture("picker-next-roads");
        let pipelines = unstaffed_builtin();

        add_to(&repo, "gate", &[], None, Some("gate"));
        caught_at_step(&repo, "gate", "review", "pass");

        add_to(&repo, "park", &[], Some("review"), Some("park"));
        let mut task = repo.task("park").unwrap();
        park(&mut task, "paused from the board", false);
        task.save().unwrap();

        add_to(&repo, "wall", &[], None, Some("wall"));
        let mut task = repo.task("wall").unwrap();
        task.front.blocked_from = Some("review".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        add_to(&repo, "caught-fail", &[], None, Some("caught-fail"));
        caught_at_step(&repo, "caught-fail", "review", "fail");

        for (id, lands) in [
            ("gate", "document"),
            ("park", "review"),
            ("wall", "review"),
            ("caught-fail", "implement"),
        ] {
            let road = crate::commands::resume_road(&repo.task(id).unwrap(), &pipelines).unwrap();
            assert_eq!(road.destination(), lands, "{id}");

            let mut board = Board::for_test();
            board.cursor = Some(id.to_string());
            press(
                &mut board,
                &repo,
                &pipelines,
                &[crate::screen::Key::Char('r')],
            );
            let picker = open_picker(&board);
            let row = &picker.rows[picker.cursor];
            assert!(row.next, "{id}: the cursor starts on `(next)`");
            assert_eq!(row.step, lands, "{id}");

            press(&mut board, &repo, &pipelines, &[crate::screen::Key::Enter]);
            assert!(matches!(board.mode, BoardMode::Browsing), "{id}");
            assert_eq!(repo.task(id).unwrap().stage(), lands, "{id}");
        }
        // The park went back by `unpark`, not by a `--stage` onto the same
        // step: its own lane is marked to be continued.
        assert_eq!(
            repo.task("park").unwrap().front.resume.as_deref(),
            Some("review")
        );
    }

    /// A caught block resumes to `blocked`, which `--stage` does not accept:
    /// it is one pinned `blocked (next)` row under the steps, above the
    /// pinned `done` row, with the cursor on it, and `enter` there sends the
    /// task exactly where a plain resume does.
    #[test]
    fn a_caught_block_pins_one_blocked_next_row_under_the_steps() {
        let (repo, _root_guard) = fixture("picker-caught-block");
        let pipelines = Pipelines::builtin();
        add(&repo, "ship-login", &[], None);
        caught_at_step(&repo, "ship-login", "review", "block");

        let mut board = Board::for_test();
        board.cursor = Some("ship-login".to_string());
        press(
            &mut board,
            &repo,
            &pipelines,
            &[crate::screen::Key::Char('r')],
        );

        let picker = open_picker(&board);
        assert_eq!(picker.header, "paused at review — it blocked");
        let steps: Vec<&str> = picker.rows.iter().map(|r| r.step.as_str()).collect();
        assert_eq!(
            steps,
            [
                "implement",
                "review",
                "document",
                "handover",
                "blocked",
                "done"
            ]
        );
        assert_eq!(picker.listed, 4);
        assert_eq!(picker.rows[picker.cursor].step, "blocked");
        assert_eq!(picker.rows[picker.cursor].note, "(next)");
        assert_eq!(
            picker.rows.iter().filter(|r| r.next).count(),
            1,
            "only the pinned row is `(next)`"
        );

        press(&mut board, &repo, &pipelines, &[crate::screen::Key::Enter]);
        assert_eq!(
            repo.task("ship-login").unwrap().stage(),
            crate::pipeline::BLOCKED
        );
    }

    /// A blocked task's picker ends with a pinned `done` row, with no note,
    /// set apart by a blank line; the cursor starts on `(next)`, never on
    /// `done`. Moving down onto it and pressing `enter` closes the task.
    #[test]
    fn a_blocked_tasks_picker_ends_with_a_done_row_that_closes_it() {
        let (repo, _root_guard) = fixture("picker-close");
        crate::mux::force_headless_for_test();
        let pipelines = unstaffed_builtin();
        add(&repo, "b-noop", &[], None);
        let mut task = repo.task("b-noop").unwrap();
        task.set_stage("handover", None);
        task.front.blocked_from = Some("handover".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        let mut board = Board::for_test();
        board.cursor = Some("b-noop".to_string());
        press(
            &mut board,
            &repo,
            &pipelines,
            &[crate::screen::Key::Char('r')],
        );
        let panel = resume_picker_panel(open_picker(&board), None);
        assert_eq!(
            panel,
            vec![
                format!("{TOP_LEFT}─ resume b-noop ─────────────────{TOP_RIGHT}").as_str(),
                "│                                 │",
                "│  blocked at handover            │",
                "│                                 │",
                "│    implement                    │",
                "│    review                       │",
                "│    document                     │",
                "│  > handover    blocked (next)   │",
                "│                                 │",
                "│    done                         │",
                "│                                 │",
                "│  [enter] confirm   [esc] close  │",
                format!("{BOTTOM_LEFT}─────────────────────────────────{BOTTOM_RIGHT}").as_str(),
            ]
        );

        press(
            &mut board,
            &repo,
            &pipelines,
            &[crate::screen::Key::Down, crate::screen::Key::Enter],
        );
        assert!(matches!(board.mode, BoardMode::Browsing));
        let task = repo.task("b-noop").unwrap();
        assert_eq!(task.stage(), crate::pipeline::DONE);
        assert!(
            task.section("## Status Log").unwrap().contains(
                "resumed from `blocked` at `handover` with --stage done; skipped: handover"
            )
        );
    }

    /// A gate that caught a failed agent step preselects its `on_fail` step:
    /// `review` failed, so the cursor starts on `implement`, and `document`,
    /// its `on_pass`, is one key away.
    #[test]
    fn a_caught_fail_at_an_agent_step_preselects_its_on_fail_step() {
        let (repo, _root_guard) = fixture("picker-caught-fail");
        let pipelines = Pipelines::builtin();
        add(&repo, "g1", &[], None);
        caught_at_step(&repo, "g1", "review", "fail");

        let picker = resume_picker(&repo.task("g1").unwrap(), &pipelines, 0).unwrap();
        let panel = resume_picker_panel(&picker, None);
        assert_eq!(
            panel,
            vec![
                format!("{TOP_LEFT}─ resume g1 ─────────────────────{TOP_RIGHT}").as_str(),
                "│                                 │",
                "│  paused at review — it failed   │",
                "│                                 │",
                "│  > implement   on fail (next)   │",
                "│    review      paused           │",
                "│    document    on pass          │",
                "│    handover                     │",
                "│                                 │",
                "│    done                         │",
                "│                                 │",
                "│  [enter] confirm   [esc] close  │",
                format!("{BOTTOM_LEFT}─────────────────────────────────{BOTTOM_RIGHT}").as_str(),
            ]
        );
    }

    /// A stopped step the pipeline no longer defines has no road to
    /// preselect: no `(next)` row, the header names the missing step, and the
    /// cursor starts on the first step.
    #[test]
    fn a_stopped_step_the_pipeline_lacks_has_no_next_row() {
        let (repo, _root_guard) = fixture("picker-missing-step");
        let pipelines = Pipelines::builtin();
        add(&repo, "lost", &[], None);
        let mut task = repo.task("lost").unwrap();
        task.front.parked_from = Some("gone".into());
        task.set_stage(crate::pipeline::PAUSED, None);
        task.save().unwrap();

        let picker = resume_picker(&repo.task("lost").unwrap(), &pipelines, 0).unwrap();
        assert_eq!(
            picker.header,
            "paused at gone, a step pipeline `default` no longer has"
        );
        assert!(picker.rows.iter().all(|r| !r.next && r.note.is_empty()));
        assert_eq!(picker.cursor, 0);
        assert_eq!(picker.rows[0].step, "implement");
    }

    /// `enter` on a row that can no longer be resumed keeps the picker open
    /// with the refusal above the list, where the dispatch loop would
    /// otherwise have dropped it without a word.
    #[test]
    fn a_refused_pick_keeps_the_picker_open_and_prints_the_refusal() {
        let (repo, _root_guard) = fixture("picker-refused");
        let pipelines = Pipelines::builtin();
        add_to(&repo, "base", &[], None, Some("base"));
        add_to(&repo, "ship-login", &[], None, Some("ship-login"));
        caught_at_step(&repo, "ship-login", "review", "pass");

        let mut board = Board::for_test();
        board.cursor = Some("ship-login".to_string());
        press(
            &mut board,
            &repo,
            &pipelines,
            &[crate::screen::Key::Char('r'), crate::screen::Key::Down],
        );
        // A dependency added after the picker opened: the row stops offering
        // the resume key, and `enter` reads that fresh.
        let mut task = repo.task("ship-login").unwrap();
        task.front.depends_on = vec!["base".to_string()];
        task.save().unwrap();
        press(&mut board, &repo, &pipelines, &[crate::screen::Key::Enter]);

        let picker = open_picker(&board);
        assert_eq!(picker.rows[picker.cursor].step, "handover");
        let error = picker.error.as_deref().unwrap();
        assert!(error.contains("cannot be resumed right now"), "{error}");
        assert!(
            error.ends_with("still working. nothing was resumed."),
            "{error}"
        );
        let panel = resume_picker_panel(picker, None).join("\n");
        assert!(panel.contains("cannot be resumed right now"), "{panel}");
        assert_eq!(
            repo.task("ship-login").unwrap().stage(),
            crate::pipeline::PAUSED
        );
    }

    /// A reroute off a `pause` park goes by `--stage` onto the picked step, and
    /// leaves the lane the park left standing on the step it left. That lane
    /// is a finished one now: it keeps its pane until the task is done, and
    /// counts for nothing because the task is no longer on its step.
    #[test]
    fn a_reroute_off_a_park_keeps_the_parked_steps_lane() {
        let (repo, _root_guard) = fixture("picker-reroute-park");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        add(&repo, "login", &[], Some("implement"));
        let (mux, name) = settled_headless_lane(&repo);

        // `pause`'s own park. Under herdr, `pause` interrupts the turn and its
        // lane stays standing, settled, which is the lane this checks for.
        park_under_lock(&repo, "login", ParkedBy::Board).unwrap();
        let mut board = Board::for_test();
        board.cursor = Some("login".to_string());
        assert_eq!(
            repo.task("login").unwrap().front.parked_from.as_deref(),
            Some("implement")
        );
        assert!(mux.list_lanes().unwrap().iter().any(|l| l.name == name));

        press(
            &mut board,
            &repo,
            &pipelines,
            &[
                crate::screen::Key::Char('r'),
                crate::screen::Key::Down,
                crate::screen::Key::Enter,
            ],
        );

        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), "review");
        assert_eq!(task.front.parked_from, None);
        assert!(
            mux.list_lanes().unwrap().iter().any(|l| l.name == name),
            "the parked step's lane keeps its pane"
        );
    }

    /// A pipeline taller than the pane scrolls inside the picker: drawn in a
    /// 15-row pane, a 20-step list keeps the cursor's row and the key line,
    /// with `▲`/`▼` lines counting what it leaves out.
    #[test]
    fn a_long_pipeline_scrolls_inside_a_short_pane() {
        let (repo, _root_guard) = fixture("picker-scrolls");
        let mut yaml = String::from("steps:\n");
        for i in 1..=20 {
            let on_pass = match i {
                20 => "done".to_string(),
                _ => format!("s{:02}", i + 1),
            };
            yaml.push_str(&format!(
                "  - id: s{i:02}\n    agent: pi\n    model: m\n    on_pass: {on_pass}\n"
            ));
        }
        let pipeline = crate::pipeline::Pipeline::parse("long", &yaml).unwrap();
        let pipelines = Pipelines {
            pipelines: [("long".to_string(), pipeline)].into_iter().collect(),
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };
        add(&repo, "tall", &[], Some("s12"));
        let mut task = repo.task("tall").unwrap();
        task.front.pipeline = Some("long".to_string());
        park(&mut task, "paused from the board", false);
        task.save().unwrap();

        let picker = resume_picker(&repo.task("tall").unwrap(), &pipelines, 0).unwrap();
        assert_eq!(picker.rows[picker.cursor].step, "s12");
        let panel = resume_picker_panel(&picker, Some(15));

        assert!(panel.len() < 15, "{}", panel.join("\n"));
        let has = |text: &str| panel.iter().any(|line| line.contains(text));
        assert!(has("> s12"), "{}", panel.join("\n"));
        assert!(has("[enter] confirm   [esc] close"), "{}", panel.join("\n"));
        assert!(has("▲ ") && has("▼ "), "{}", panel.join("\n"));
        let shown = panel
            .iter()
            .filter(|line| line.contains("  s") || line.contains("> s"))
            .count();
        let count = |mark: &str| -> usize {
            let line = panel.iter().find(|line| line.contains(mark)).unwrap();
            line.split_whitespace().nth(2).unwrap().parse().unwrap()
        };
        assert_eq!(count("▲") + shown + count("▼"), 20, "{}", panel.join("\n"));
    }

    /// A picker left open while the task is resumed somewhere else refuses
    /// `enter` on any row, rather than rewinding the task or moving it under
    /// the lane now working it, and says why above the list.
    #[test]
    fn enter_on_a_picker_whose_task_moved_on_refuses() {
        let (repo, _root_guard) = fixture("picker-stale");
        let pipelines = unstaffed_builtin();
        add(&repo, "wall", &[], None);
        let mut task = repo.task("wall").unwrap();
        task.front.blocked_from = Some("review".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        task.save().unwrap();

        for keys in [
            vec![crate::screen::Key::Enter],
            vec![crate::screen::Key::Down, crate::screen::Key::Enter],
        ] {
            let mut board = Board::for_test();
            board.cursor = Some("wall".to_string());
            press(
                &mut board,
                &repo,
                &pipelines,
                &[crate::screen::Key::Char('r')],
            );
            // Resumed from a shell while the picker is open.
            resume_task(&repo, &pipelines, "wall").unwrap();
            let before = repo.task("wall").unwrap();
            assert_eq!(before.stage(), "review");

            press(&mut board, &repo, &pipelines, &keys);

            let picker = open_picker(&board);
            let error = picker.error.as_deref().unwrap();
            assert!(error.contains("has moved on to `review`"), "{error}");
            assert!(error.contains("nothing was resumed. press esc"), "{error}");
            let after = repo.task("wall").unwrap();
            assert_eq!(after.stage(), "review");
            assert_eq!(after.front.resume, before.front.resume);

            // Put it back on the block for the next round.
            let mut task = repo.task("wall").unwrap();
            task.front.blocked_from = Some("review".into());
            task.front.resume = None;
            task.set_stage(crate::pipeline::BLOCKED, None);
            task.save().unwrap();
        }
    }

    /// `pause` on a blocked row parks it with `parked_from: blocked`, which
    /// names no step: the picker reads the step it blocked at instead, says it
    /// is paused while blocked, and pins `blocked (next)` — the park's own road
    /// back, by `unpark`.
    #[test]
    fn a_park_on_a_blocked_row_resumes_back_onto_blocked() {
        let (repo, _root_guard) = fixture("picker-park-blocked");
        let pipelines = Pipelines::builtin();
        add(&repo, "wall", &[], None);
        let mut task = repo.task("wall").unwrap();
        task.front.blocked_from = Some("review".into());
        task.set_stage(crate::pipeline::BLOCKED, None);
        park(&mut task, "paused from the board", false);
        task.save().unwrap();
        assert_eq!(task.front.parked_from.as_deref(), Some("blocked"));

        let mut board = Board::for_test();
        board.cursor = Some("wall".to_string());
        press(
            &mut board,
            &repo,
            &pipelines,
            &[crate::screen::Key::Char('r')],
        );

        let picker = open_picker(&board);
        assert_eq!(picker.header, "paused while blocked at review");
        let review = picker.rows.iter().find(|r| r.step == "review").unwrap();
        assert_eq!(review.note, "paused");
        let row = &picker.rows[picker.cursor];
        assert_eq!(
            (row.step.as_str(), row.note.as_str()),
            ("blocked", "(next)")
        );
        assert_eq!(picker.cursor, picker.listed, "pinned under the steps");

        press(&mut board, &repo, &pipelines, &[crate::screen::Key::Enter]);
        let task = repo.task("wall").unwrap();
        assert_eq!(task.stage(), crate::pipeline::BLOCKED);
        assert_eq!(task.front.blocked_from.as_deref(), Some("review"));
    }

    /// A gate on the last step resumes to `done`, which `--stage` does not
    /// accept: one pinned `done (next)` row holds the cursor, so `r` `enter`
    /// still finishes the task as `r` alone did, rather than rerunning the
    /// pipeline from its first step.
    #[test]
    fn a_gate_whose_pass_finishes_pins_one_done_next_row() {
        let (repo, _root_guard) = fixture("picker-done-next");
        let pipelines = Pipelines::builtin();
        add(&repo, "ship-login", &[], None);
        caught_at_step(&repo, "ship-login", "handover", "pass");

        let mut board = Board::for_test();
        board.cursor = Some("ship-login".to_string());
        press(
            &mut board,
            &repo,
            &pipelines,
            &[crate::screen::Key::Char('r')],
        );

        let picker = open_picker(&board);
        let row = &picker.rows[picker.cursor];
        assert_eq!((row.step.as_str(), row.note.as_str()), ("done", "(next)"));
        assert_eq!(picker.cursor, picker.listed, "pinned under the steps");
        assert!(
            picker.rows[..picker.listed]
                .iter()
                .all(|r| r.step != "done"),
            "`done` is never a step to pick"
        );

        press(&mut board, &repo, &pipelines, &[crate::screen::Key::Enter]);
        assert_eq!(
            repo.task("ship-login").unwrap().stage(),
            crate::pipeline::DONE
        );
    }

    /// A long refusal in a short pane keeps its first line, cut with `…`,
    /// and the list folds to the cursor's row to make room: the panel still
    /// fits, with the cursor's row, the refusal and the key line drawn.
    #[test]
    fn a_long_refusal_never_pushes_the_key_line_off_a_short_pane() {
        let (repo, _root_guard) = fixture("picker-long-refusal");
        let pipelines = Pipelines::builtin();
        add(&repo, "ship-login", &[], None);
        caught_at_step(&repo, "ship-login", "review", "block");
        let mut picker = resume_picker(&repo.task("ship-login").unwrap(), &pipelines, 0).unwrap();
        picker.cursor = 1;
        picker.error = Some("one\ntwo\nthree\nfour\nfive".to_string());

        let panel = resume_picker_panel(&picker, Some(15));

        assert!(panel.len() <= 12, "{}", panel.join("\n"));
        let has = |text: &str| panel.iter().any(|line| line.contains(text));
        assert!(has("> review"), "{}", panel.join("\n"));
        assert!(has("[enter] confirm   [esc] close"), "{}", panel.join("\n"));
        assert!(has("one …"), "{}", panel.join("\n"));
        assert!(!has("two"), "{}", panel.join("\n"));
    }

    /// The refusal `enter` meets on a task that moved on is drawn in the
    /// 15-row pane the picker is held to, under the pinned `done` row alone
    /// and under a pinned `blocked` row as well.
    #[test]
    fn a_stale_refusal_is_drawn_in_a_fifteen_row_pane() {
        let (repo, _root_guard) = fixture("picker-stale-short");
        let pipelines = Pipelines::builtin();
        add(&repo, "ship-login", &[], None);
        for outcome in ["block", "pass"] {
            caught_at_step(&repo, "ship-login", "review", outcome);
            let mut board = Board::for_test();
            board.cursor = Some("ship-login".to_string());
            press(
                &mut board,
                &repo,
                &pipelines,
                &[crate::screen::Key::Char('r')],
            );
            resume_task(&repo, &pipelines, "ship-login").unwrap();
            press(&mut board, &repo, &pipelines, &[crate::screen::Key::Enter]);

            let picker = open_picker(&board);
            let pinned = picker.rows.len() - picker.listed;
            assert_eq!(pinned, if outcome == "block" { 2 } else { 1 });
            let panel = resume_picker_panel(picker, Some(15));
            let text = panel.join("\n");
            assert!(panel.len() <= 12, "{outcome}: {text}");
            assert!(text.contains("has moved on"), "{outcome}: {text}");
            assert!(
                text.contains("[enter] confirm   [esc] close"),
                "{outcome}: {text}"
            );
            assert!(text.contains("│  > "), "{outcome}: {text}");
        }
    }

    // ---- Steps a task walks past: never named on the board ----

    /// The three rules that hide `suite` from a task, each set up on task
    /// `t`: its own `skip:`, `suite` declared `last:` with a task in `t`'s
    /// group depending on it, and `suite` declared `first:` with `t`
    /// depending on a finished `base`.
    #[derive(Clone, Copy, Debug)]
    enum Rule {
        Skip,
        Last,
        First,
    }

    const RULES: [Rule; 3] = [Rule::Skip, Rule::Last, Rule::First];

    /// `test` passes to `suite`, which passes to `document`; both fail back
    /// to `fix`. `key` is spliced into `suite`, for the `last:` and `first:`
    /// rules.
    fn hides_suite(key: &str) -> Pipelines {
        let yaml = format!(
            "steps:\n  \
             - id: implement\n    agent: pi\n    on_pass: test\n  \
             - id: test\n    run: 'true'\n    on_pass: suite\n    on_fail: fix\n  \
             - id: fix\n    agent: pi\n    loop: 2\n    on_pass: test\n  \
             - id: suite\n    run: 'true'\n{key}    on_pass: document\n    on_fail: fix\n  \
             - id: document\n    agent: pi\n    on_pass: handover\n  \
             - id: handover\n    run: 'true'\n    on_pass: done\n  \
             - id: blocked\n    agent: pi\n    session: true\n"
        );
        let mut pipelines = Pipelines::builtin();
        pipelines.pipelines.insert(
            "default".into(),
            crate::pipeline::Pipeline::parse("default", &yaml).unwrap(),
        );
        pipelines
    }

    /// A queue in which `rule` hides `suite` from task `t`, standing on
    /// `stage`, and the pipelines that go with it.
    fn hidden_suite(
        name: &str,
        rule: Rule,
        stage: &str,
    ) -> (Repo, crate::scratch::ScratchRoot, Pipelines) {
        let (repo, root_guard) = fixture(name);
        let pipelines = match rule {
            Rule::Skip => hides_suite(""),
            Rule::Last => hides_suite("    last: true\n"),
            Rule::First => hides_suite("    first: true\n"),
        };
        match rule {
            Rule::Skip | Rule::Last => add(&repo, "t", &[], Some(stage)),
            // `t` names `base` once it is archived: queueing it before would
            // look for `base`'s branch to start from.
            Rule::First => {
                add(&repo, "base", &[], None);
                archive_on(&repo, "base", crate::pipeline::DONE);
                add(&repo, "t", &[], Some(stage));
            }
        }
        let mut task = repo.task("t").unwrap();
        match rule {
            Rule::Skip => task.front.skip = vec!["suite".into()],
            Rule::Last => add(&repo, "after", &["t"], None),
            Rule::First => task.front.depends_on = vec!["base".into()],
        }
        task.save().unwrap();
        (repo, root_guard, pipelines)
    }

    /// The `unqueue` panel names a `last:` step only for the task an unqueue
    /// leaves at the end of its group, and only once that task is past it:
    /// before `suite` it names nothing; past it, parked past it, on `done`
    /// or archived it names `suite`. Unqueuing the group's first task names
    /// nothing, and neither does leaving a task at the end that never
    /// started.
    /// Fails before the change, which had no such check.
    #[test]
    fn the_unqueue_panel_names_a_last_step_only_once_the_task_left_is_past_it() {
        // `t` is queued on `test`, where `after` can still be queued behind
        // it, and moved on from there.
        let queue = |name: &str, stage: &str, park: Option<&str>| {
            let (repo, root_guard, pipelines) = hidden_suite(name, Rule::Last, "test");
            let mut task = repo.task("t").unwrap();
            task.set_stage(stage, None);
            task.front.parked_from = park.map(str::to_string);
            task.save().unwrap();
            (repo, root_guard, pipelines)
        };
        let named = |stage: &str, park: Option<&str>| {
            let (repo, _root_guard, pipelines) =
                queue(&format!("skipped-last-{stage}-{park:?}"), stage, park);
            let tasks = repo.tasks().unwrap();
            skipped_last_steps(&repo, &pipelines, &tasks, &["after".to_string()])
        };
        let suite = vec![SkippedLast {
            task: "t".into(),
            steps: vec!["suite".into()],
        }];
        assert_eq!(named("test", None), [], "before suite");
        assert_eq!(named("document", None), suite, "past suite");
        assert_eq!(
            named(crate::pipeline::PAUSED, Some("handover")),
            suite,
            "parked past it"
        );
        assert_eq!(
            named(crate::pipeline::PAUSED, Some("test")),
            [],
            "parked before it"
        );
        assert_eq!(named(crate::pipeline::DONE, None), suite, "on done");

        let (repo, _root_guard, pipelines) = queue("skipped-last-archived", "test", None);
        archive_on(&repo, "t", crate::pipeline::DONE);
        let tasks = repo.tasks().unwrap();
        let ids = ["after".to_string()];
        assert_eq!(
            skipped_last_steps(&repo, &pipelines, &tasks, &ids),
            suite,
            "archived"
        );

        let (repo, _root_guard, pipelines) = queue("skipped-last-first", "document", None);
        let tasks = repo.tasks().unwrap();
        let ids = ["t".to_string(), "after".to_string()];
        assert_eq!(
            skipped_last_steps(&repo, &pipelines, &tasks, &ids),
            [],
            "the first task"
        );

        // `t` past `suite`, then `after`, then `later`: unqueuing `later`
        // leaves `after` at the end, and `after` has run nothing yet.
        let (repo, _root_guard, pipelines) = queue("skipped-last-middle", "document", None);
        add(&repo, "later", &["after"], None);
        let tasks = repo.tasks().unwrap();
        let ids = ["later".to_string()];
        assert_eq!(
            skipped_last_steps(&repo, &pipelines, &tasks, &ids),
            [],
            "the task left has not started"
        );
    }

    /// NEXT on a row working `test` names `document`, the first step past it
    /// that the task runs, whichever rule hides `suite`.
    #[test]
    fn next_names_the_first_step_the_task_runs() {
        for rule in RULES {
            let (repo, _root_guard, pipelines) =
                hidden_suite(&format!("next-past-{rule:?}"), rule, "test");
            let rows = rows(&repo, &pipelines).unwrap();
            let row = rows.iter().find(|r| r.id == "t").unwrap();
            assert_eq!(row.next, "→ document", "{rule:?}");
        }
    }

    /// The same pipelines name `suite` for a task none of the rules touch: the
    /// top of a chain still runs its `last:` step, and a chain's root its
    /// `first:` one.
    #[test]
    fn next_still_names_a_step_the_task_runs() {
        for key in ["", "    last: true\n", "    first: true\n"] {
            let (repo, _root_guard) = fixture("next-runs-suite");
            let pipelines = hides_suite(key);
            add(&repo, "t", &[], Some("test"));
            let rows = rows(&repo, &pipelines).unwrap();
            let row = rows.iter().find(|r| r.id == "t").unwrap();
            assert_eq!(row.next, "→ suite", "{key:?}");
        }
    }

    /// A paused row's NEXT names where its resume lands, past `suite`.
    #[test]
    fn a_paused_rows_next_names_where_its_resume_lands() {
        for rule in RULES {
            let (repo, _root_guard, pipelines) =
                hidden_suite(&format!("next-paused-past-{rule:?}"), rule, "test");
            caught_at_step(&repo, "t", "test", "pass");
            let rows = rows(&repo, &pipelines).unwrap();
            let row = rows.iter().find(|r| r.id == "t").unwrap();
            assert_eq!(row.next, "[r] → document", "{rule:?}");
        }
    }

    /// `r` on a task held after `test` passed leaves `suite` out, puts
    /// `on pass (next)` on `document`, and `enter` lands the task there.
    #[test]
    fn the_picker_leaves_out_a_step_the_task_walks_past() {
        for rule in RULES {
            let (repo, _root_guard, pipelines) =
                hidden_suite(&format!("picker-past-{rule:?}"), rule, "test");
            caught_at_step(&repo, "t", "test", "pass");

            let mut board = Board::for_test();
            board.cursor = Some("t".to_string());
            press(
                &mut board,
                &repo,
                &pipelines,
                &[crate::screen::Key::Char('r')],
            );

            let picker = open_picker(&board);
            let rows: Vec<(&str, &str)> = picker
                .rows
                .iter()
                .map(|r| (r.step.as_str(), r.note.as_str()))
                .collect();
            assert_eq!(
                rows,
                [
                    ("implement", ""),
                    ("test", "paused"),
                    ("fix", "on fail"),
                    ("document", "on pass (next)"),
                    ("handover", ""),
                    ("done", ""),
                ],
                "{rule:?}"
            );
            assert_eq!(picker.rows[picker.cursor].step, "document", "{rule:?}");

            press(&mut board, &repo, &pipelines, &[crate::screen::Key::Enter]);
            assert_eq!(repo.task("t").unwrap().stage(), "document", "{rule:?}");
        }
    }

    /// A task stopped on a step it walks past is really there, so that step
    /// stays listed, and `(next)` sits on where the resume lands past it.
    #[test]
    fn the_picker_keeps_a_hidden_step_the_task_stopped_at() {
        for rule in RULES {
            let (repo, _root_guard, pipelines) =
                hidden_suite(&format!("picker-stopped-{rule:?}"), rule, "suite");
            caught_at_step(&repo, "t", "suite", "pass");

            let task = repo.task("t").unwrap();
            let dependents = crate::dispatch::queue_dependents(&repo, &pipelines, &task).unwrap();
            let picker = resume_picker(&task, &pipelines, dependents).unwrap();
            let rows: Vec<(&str, &str)> = picker
                .rows
                .iter()
                .map(|r| (r.step.as_str(), r.note.as_str()))
                .collect();
            assert_eq!(
                rows,
                [
                    ("implement", ""),
                    ("test", ""),
                    ("fix", "on fail"),
                    ("suite", "paused"),
                    ("document", "on pass (next)"),
                    ("handover", ""),
                    ("done", ""),
                ],
                "{rule:?}"
            );
            let road = crate::commands::resume_road(&task, &pipelines).unwrap();
            let pipeline = pipelines.for_task(&task).unwrap();
            assert_eq!(
                road.landing(pipeline, &task, dependents),
                "document",
                "{rule:?}"
            );
        }
    }

    // ---- a full board scrolls its task table ----

    /// The plan's full board: nine groups and thirty-one tasks, in the order
    /// the board draws them.
    const FULL_BOARD: [(&str, &[&str]); 9] = [
        (
            "cart",
            &["cart-empty-state", "cart-totals", "cart-discounts"],
        ),
        (
            "checkout",
            &["checkout-charge", "checkout-receipt", "checkout-refund"],
        ),
        (
            "billing",
            &["invoice-pdf", "invoice-email", "refunds", "tax-rates"],
        ),
        (
            "search",
            &["index-build", "facet-ui", "search-ranking", "search-cache"],
        ),
        (
            "auth",
            &["auth-login", "auth-logout", "auth-reset", "auth-mfa"],
        ),
        (
            "admin",
            &["admin-users", "admin-roles", "admin-audit", "admin-flags"],
        ),
        (
            "profile",
            &["profile-edit", "profile-avatar", "profile-export"],
        ),
        ("reports", &["report-weekly", "report-csv", "report-charts"]),
        ("infra", &["infra-logs", "infra-alerts", "infra-backup"]),
    ];

    /// [`FULL_BOARD`] as a reading, with the footer the plan draws under it:
    /// two agent profiles' slots and two jobs, eight rows with the rule —
    /// eighteen fixed rows in all with the lockup and the key line.
    fn full_board() -> Snapshot {
        let rows = FULL_BOARD
            .iter()
            .flat_map(|(group, ids)| {
                ids.iter().map(move |id| Row {
                    group: Some(group.to_string()),
                    ..row(id)
                })
            })
            .collect();
        let soon = jiff::ZonedDateTime::now() + jiff::SignedDuration::from_hours(6);
        let job = |name: &str| crate::jobs::ActiveJob {
            name: name.to_string(),
            next: Some(soon.clone()),
        };
        Snapshot {
            rows,
            used: [("claude".to_string(), 1), ("pi".to_string(), 1)].into(),
            active_jobs: vec![job("nightly-audit"), job("weekly-deps")],
            ..Snapshot::empty()
        }
    }

    /// The full board painted stripped in a pane `height` rows tall, the
    /// cursor on `cursor`.
    fn full_frame(repo: &Repo, cursor: &str, height: usize) -> Vec<String> {
        let frame = paint_at(
            repo,
            &Pipelines::builtin(),
            false,
            true,
            &full_board(),
            Some(cursor),
            &BTreeSet::new(),
            true,
            None,
            None,
            Some(height),
        );
        strip(&frame).lines().map(str::to_string).collect()
    }

    /// The rows the table was given: every row from the column header down
    /// to the blank row over the task panel, or over the rule on a frame
    /// with no panel, neither included.
    fn table_rows(frame: &[String]) -> Vec<String> {
        let header = frame
            .iter()
            .position(|line| line.trim_start().starts_with("TASK"))
            .expect("a column header");
        let end = frame
            .iter()
            .position(|line| line.contains("╭─ details current selected task"))
            .or_else(|| frame.iter().position(|line| line.contains("────")))
            .expect("a rule");
        frame[header + 1..end - 1].to_vec()
    }

    /// What a table row reads as: its band, its task id with the cursor's
    /// mark, `total` for a group's total line, or the marker itself.
    fn read_row(line: &str) -> String {
        let trimmed = line.trim();
        match line.chars().nth(3) {
            _ if trimmed.is_empty() => String::new(),
            _ if trimmed.starts_with('▌')
                || trimmed.starts_with('↑')
                || trimmed.starts_with('↓') =>
            {
                trimmed.to_string()
            }
            Some(' ') => "total".to_string(),
            _ => line[1..]
                .split("   ")
                .next()
                .unwrap()
                .trim_end()
                .to_string(),
        }
    }

    /// A collapsed group out of view adds every one of its tasks to the
    /// marker, the same count it would add expanded, and one on screen adds
    /// none: the marker counts tasks, never the rows drawn for them.
    #[test]
    fn a_collapsed_group_out_of_view_counts_all_its_tasks() {
        let (repo, _root_guard) = fixture("board-full-collapsed-counts");
        let frame = |cursor: &str, collapsed: &[&str]| {
            let collapsed = collapsed.iter().map(|group| group.to_string()).collect();
            let frame = paint_at(
                &repo,
                &Pipelines::builtin(),
                false,
                true,
                &full_board(),
                Some(cursor),
                &collapsed,
                true,
                None,
                None,
                Some(32),
            );
            let lines: Vec<String> = strip(&frame).lines().map(str::to_string).collect();
            // A collapsed row reads as its mark and group, which
            // `read_row` has no case for.
            let row = |line: &String| match line.starts_with(['▸', '▹']) {
                true => line.split("  ").next().unwrap().to_string(),
                false => read_row(line),
            };
            table_rows(&lines).iter().map(row).collect::<Vec<_>>()
        };
        // Below the view, `reports` and `infra` still count all six of
        // their tasks: 31 on the board, 5 drawn, as with neither collapsed.
        assert_eq!(
            frame("cart-empty-state", &["reports", "infra"]),
            [
                "",
                "▌cart",
                "▸ cart-empty-state",
                "  cart-totals",
                "  cart-discounts",
                "total",
                "",
                "▌checkout",
                "  checkout-charge",
                "  checkout-receipt",
                "↓ 26 tasks below",
            ]
        );
        // On screen, `checkout`'s one row stands for its three tasks, so
        // none of them is counted below: 31 less cart's and checkout's 6.
        assert_eq!(
            frame("cart-empty-state", &["checkout"]),
            [
                "",
                "▌cart",
                "▸ cart-empty-state",
                "  cart-totals",
                "  cart-discounts",
                "total",
                "",
                "▹▌checkout",
                "",
                "▌billing",
                "↓ 25 tasks below",
            ]
        );
        // Above the view, `cart` and `checkout` still count all six.
        assert_eq!(
            frame("infra-backup", &["cart", "checkout"]).last().unwrap(),
            "↑ 26 tasks above"
        );
    }

    /// Six frames of the full board, on 32-row panes with the cursor at the
    /// top, the middle and the end and on a view that starts on a group's
    /// total line, and on a 24-row pane and an 18-row one: the table
    /// takes every row between the column header and the task panel, the
    /// marker is its last, and the footer and the key line stay on screen.
    /// The panel keeps its rows while the table can still show the cursor's
    /// row and the marker beside it, and goes whole on the 18-row pane,
    /// where the table takes its rows back. Fails before the change: the
    /// panel gave way to every table that did not fit whole, so the 32-row
    /// and 24-row panes drew none.
    #[test]
    fn a_full_board_scrolls_its_table_under_the_cursor() {
        let (repo, _root_guard) = fixture("board-full-scrolls");
        let cases: [(&str, usize, &[&str], bool); 6] = [
            (
                "cart-empty-state",
                32,
                &[
                    "",
                    "▌cart",
                    "▸ cart-empty-state",
                    "  cart-totals",
                    "  cart-discounts",
                    "total",
                    "",
                    "▌checkout",
                    "  checkout-charge",
                    "  checkout-receipt",
                    "↓ 26 tasks below",
                ],
                true,
            ),
            (
                "search-ranking",
                32,
                &[
                    "▌billing",
                    "  invoice-email",
                    "  refunds",
                    "  tax-rates",
                    "total",
                    "",
                    "▌search",
                    "  index-build",
                    "  facet-ui",
                    "▸ search-ranking",
                    "↑ 7 tasks above · ↓ 18 tasks below",
                ],
                true,
            ),
            (
                "infra-backup",
                32,
                &[
                    "▌reports",
                    "  report-csv",
                    "  report-charts",
                    "total",
                    "",
                    "▌infra",
                    "  infra-logs",
                    "  infra-alerts",
                    "▸ infra-backup",
                    "total",
                    "↑ 26 tasks above",
                ],
                true,
            ),
            // Three rows left beside the panel: the band, the cursor's row
            // and the marker.
            (
                "cart-empty-state",
                24,
                &["▌cart", "▸ cart-empty-state", "↓ 30 tasks below"],
                true,
            ),
            // Three rows in all, too few for the panel's six beside them,
            // so the panel goes and the table keeps all three.
            (
                "cart-empty-state",
                18,
                &["▌cart", "▸ cart-empty-state", "↓ 30 tasks below"],
                false,
            ),
            // The view starts on cart's total line, below cart's band, so
            // the band is pinned in the total line's place.
            (
                "invoice-pdf",
                32,
                &[
                    "▌cart",
                    "",
                    "▌checkout",
                    "  checkout-charge",
                    "  checkout-receipt",
                    "  checkout-refund",
                    "total",
                    "",
                    "▌billing",
                    "▸ invoice-pdf",
                    "↑ 3 tasks above · ↓ 24 tasks below",
                ],
                true,
            ),
        ];
        for (cursor, height, expected, panel) in cases {
            let frame = full_frame(&repo, cursor, height);
            let drawn: Vec<String> = table_rows(&frame).iter().map(|l| read_row(l)).collect();
            assert_eq!(
                drawn, expected,
                "cursor {cursor}, {height} rows: {frame:#?}"
            );
            assert_eq!(frame.len(), height - 1, "fills the pane: {frame:#?}");
            assert!(
                frame.last().unwrap().contains("[o] task options"),
                "the key line stays last: {frame:#?}"
            );
            assert!(
                frame.iter().any(|l| l.contains("slots"))
                    && frame.iter().any(|l| l.contains("nightly-audit")),
                "the slots and the jobs stay: {frame:#?}"
            );
            assert_eq!(
                frame
                    .iter()
                    .any(|l| l.contains(&format!("details current selected task · {cursor}"))),
                panel,
                "cursor {cursor}, {height} rows: {frame:#?}"
            );
            assert_eq!(
                frame.iter().any(|l| l.trim() == "╰─"),
                panel,
                "the panel is drawn whole or not at all: {frame:#?}"
            );
        }
    }

    /// With the details hidden, a full board draws no task panel, no slots
    /// row and no jobs row, keeps the rule under the table and names
    /// `[d] show details`, and the table takes every row the three left: the
    /// frame still fills the pane. Fails before the change: `paint_at` drew
    /// the panel and the footer whatever the board's choice.
    #[test]
    fn hidden_details_give_their_rows_to_the_table() {
        let (repo, _root_guard) = fixture("board-full-details-hidden");
        let height = 30;
        let frame = |details: bool| -> Vec<String> {
            let frame = paint_at(
                &repo,
                &Pipelines::builtin(),
                false,
                true,
                &full_board(),
                Some("cart-totals"),
                &BTreeSet::new(),
                details,
                None,
                None,
                Some(height),
            );
            strip(&frame).lines().map(str::to_string).collect()
        };
        let shown = frame(true);
        let hidden = frame(false);
        assert!(
            shown.last().unwrap().contains("[d] hide details"),
            "{shown:#?}"
        );
        assert!(
            hidden.last().unwrap().contains("[d] show details"),
            "{hidden:#?}"
        );

        // What the details take on the shown frame: the panel with the blank
        // row above it, and the rows between the rule and the blank row over
        // the key line.
        let top = shown
            .iter()
            .position(|l| l.contains("╭─ details current selected task"))
            .expect("a panel");
        let bottom = shown.iter().position(|l| l.trim() == "╰─").unwrap();
        let rule = shown.iter().position(|l| l.contains("────")).unwrap();
        let under = shown[rule + 1..]
            .iter()
            .take_while(|l| !l.trim().is_empty())
            .count();
        assert_eq!(under, 2, "the slots row and the jobs row: {shown:#?}");
        let taken = bottom - top + 1 + 1 + under;

        assert!(
            !hidden
                .iter()
                .any(|l| l.contains("details current selected task") || l.trim() == "╰─"),
            "{hidden:#?}"
        );
        assert!(
            !hidden
                .iter()
                .any(|l| l.contains("slots") || l.contains("nightly-audit")),
            "{hidden:#?}"
        );
        let rule = hidden.iter().position(|l| l.contains("────")).unwrap();
        assert_eq!(hidden[rule + 1].trim(), "", "{hidden:#?}");
        assert_eq!(hidden.len(), height - 1, "fills the pane: {hidden:#?}");
        assert_eq!(shown.len(), height - 1, "fills the pane: {shown:#?}");
        assert_eq!(
            table_rows(&hidden).len(),
            table_rows(&shown).len() + taken,
            "the table takes the rows: {shown:#?} {hidden:#?}"
        );
    }

    /// At every cursor position and height, the cursor's row is drawn, each
    /// task row drawn has its group's band above it in the view wherever the
    /// table has a row to spare for one, and the
    /// marker counts exactly the task rows that are not drawn — never a
    /// band, a total line or a blank row.
    #[test]
    fn every_task_on_a_full_board_is_reached_and_counted() {
        let (repo, _root_guard) = fixture("board-full-counts");
        let ids: Vec<(&str, &str)> = FULL_BOARD
            .iter()
            .flat_map(|(group, ids)| ids.iter().map(move |id| (*group, *id)))
            .collect();
        for height in [21, 22, 25, 28, 29, 30, 40] {
            for (k, (_, cursor)) in ids.iter().enumerate() {
                let rows = table_rows(&full_frame(&repo, cursor, height));
                let drawn: Vec<String> = rows.iter().map(|l| read_row(l)).collect();
                let at = |id: &str| {
                    drawn
                        .iter()
                        .position(|r| r.trim_start_matches(['▸', ' ']) == id)
                };
                assert!(
                    drawn.contains(&format!("▸ {cursor}")),
                    "{height} rows, cursor {k}: {drawn:#?}"
                );
                let shown: Vec<usize> =
                    (0..ids.len()).filter(|&i| at(ids[i].1).is_some()).collect();
                // A total line is never drawn without its group's band
                // over it either.
                assert!(
                    rows.len() <= 2 || drawn.first().is_none_or(|first| first != "total"),
                    "{height} rows, cursor {k}: the view opens on a bare total line: {drawn:#?}"
                );
                // A table of two rows holds the cursor's task and the
                // marker, with no row left to pin a band in.
                for &i in shown.iter().filter(|_| rows.len() > 2) {
                    let band = format!("▌{}", ids[i].0);
                    let band_at = drawn.iter().position(|r| *r == band);
                    assert!(
                        band_at.is_some_and(|b| b < at(ids[i].1).unwrap()),
                        "{height} rows, cursor {k}: {} drawn without its band: {drawn:#?}",
                        ids[i].1
                    );
                }
                let above = (0..ids.len()).filter(|&i| i < shown[0]).count();
                let below = (0..ids.len())
                    .filter(|&i| i > *shown.last().unwrap())
                    .count();
                assert_eq!(
                    shown.len(),
                    shown.last().unwrap() - shown[0] + 1,
                    "the drawn tasks run unbroken: {drawn:#?}"
                );
                let marker = crate::screen::pane::marker_row(above, below, "task", 200);
                match (above, below) {
                    (0, 0) => assert!(
                        !drawn.iter().any(|r| r.starts_with(['↑', '↓'])),
                        "no marker with nothing hidden: {drawn:#?}"
                    ),
                    _ => assert_eq!(
                        drawn.last().unwrap(),
                        &marker,
                        "{height} rows, cursor {k}: {drawn:#?}"
                    ),
                }
            }
        }
    }

    /// At the exact pane height where the task panel stops fitting beside
    /// the cursor's row and the marker, the panel goes whole and the table
    /// takes its six rows back, and one row taller it is drawn whole over
    /// a table of those two rows. Neither frame is taller than the pane, so
    /// the terminal never scrolls. Fails before the change: neither pane
    /// drew a panel, and the 23-row one gave the table eight rows.
    #[test]
    fn the_task_panel_goes_whole_where_the_cursor_and_marker_no_longer_fit() {
        let (repo, _root_guard) = fixture("board-full-panel-edge");
        // Fourteen fixed rows, the one `clamp_rows` holds back, and the
        // two-column panel's six leave two rows for the table at 23.
        let kept = full_frame(&repo, "search-ranking", 23);
        assert_eq!(kept.len(), 22, "{kept:#?}");
        assert_eq!(
            table_rows(&kept)
                .iter()
                .map(|l| read_row(l))
                .collect::<Vec<_>>(),
            ["▸ search-ranking", "↑ 12 tasks above · ↓ 18 tasks below"],
            "{kept:#?}"
        );
        let opening = kept
            .iter()
            .position(|l| l == " ╭─ details current selected task · search-ranking")
            .unwrap_or_else(|| panic!("{kept:#?}"));
        assert_eq!(kept[opening + 4], " ╰─", "{kept:#?}");

        let dropped = full_frame(&repo, "search-ranking", 22);
        assert_eq!(dropped.len(), 21, "{dropped:#?}");
        assert!(
            !dropped
                .iter()
                .any(|l| l.contains("details current selected task") || l.trim() == "╰─"),
            "{dropped:#?}"
        );
        let rows: Vec<String> = table_rows(&dropped).iter().map(|l| read_row(l)).collect();
        assert_eq!(rows.len(), 7, "{dropped:#?}");
        assert!(rows.contains(&"▸ search-ranking".to_string()), "{rows:#?}");
        assert!(rows.last().unwrap().starts_with('↑'), "{rows:#?}");
        assert!(
            dropped.last().unwrap().contains("[o] task options"),
            "{dropped:#?}"
        );
    }

    /// On a pane too narrow for two columns the one-column panel scrolls the
    /// table and goes whole the same way: at the shortest pane that draws
    /// it, all seven of its lines sit over a table of the cursor's row and
    /// the marker, and one row shorter no line of it is drawn. Neither frame
    /// is taller than the pane.
    #[test]
    fn the_one_column_panel_goes_whole_where_the_cursor_and_marker_no_longer_fit() {
        let (repo, _root_guard) = fixture("board-full-narrow-panel-edge");
        let _terminal = crate::screen::test_terminal((64, 40));
        let opening = " ╭─ details current selected task · search-ranking";
        let fits = (10..40)
            .find(|&h| {
                full_frame(&repo, "search-ranking", h)
                    .iter()
                    .any(|l| l == opening)
            })
            .expect("some pane is tall enough for the panel");

        let kept = full_frame(&repo, "search-ranking", fits);
        assert!(kept.len() < fits, "{kept:#?}");
        let at = kept.iter().position(|l| l == opening).unwrap();
        assert_eq!(kept[at + 1], " │  pipeline    —", "{kept:#?}");
        assert_eq!(kept[at + 6], " ╰─", "{kept:#?}");
        assert_eq!(
            table_rows(&kept)
                .iter()
                .map(|l| read_row(l))
                .collect::<Vec<_>>(),
            ["▸ search-ranking", "↑ 12 tasks above · ↓ 18 tasks below"],
            "{kept:#?}"
        );

        let dropped = full_frame(&repo, "search-ranking", fits - 1);
        assert!(dropped.len() < fits - 1, "{dropped:#?}");
        assert!(
            !dropped
                .iter()
                .any(|l| l.contains("details current selected task") || l.trim() == "╰─"),
            "{dropped:#?}"
        );
    }

    /// A pane no taller than the lockup, the footer and the key line leaves
    /// the table no rows at all, and the frame is still cut to the pane by
    /// `clamp_rows` rather than scrolling the terminal.
    #[test]
    fn a_pane_shorter_than_the_fixed_parts_gives_the_table_nothing() {
        let (repo, _root_guard) = fixture("board-full-short");
        // Fourteen fixed rows and the one `clamp_rows` holds back.
        for height in [15, 12, 3] {
            let frame = full_frame(&repo, "cart-empty-state", height);
            assert!(
                frame.len() < height,
                "{height} rows drew {} lines: {frame:#?}",
                frame.len()
            );
            assert!(
                !frame.iter().any(|l| l.contains("cart-") || l.contains('▌')),
                "no table row at {height} rows: {frame:#?}"
            );
        }
        let frame = full_frame(&repo, "cart-empty-state", 15);
        assert!(
            frame.last().unwrap().contains("[o] task options"),
            "{frame:#?}"
        );
    }

    /// The screen's own path through the greeting: a first call returns at
    /// once with no name while the read is still outstanding, and a later
    /// call returns the name once it has landed.
    #[test]
    fn the_greeting_name_does_not_wait_for_git() {
        let (repo, _root_guard) = fixture("board-name-nowait");
        let mut board = Board::for_test();
        let (answer, rx) = mpsc::channel();
        board.name_rx = Some(rx);
        assert_eq!(board.greeting_name_waiting(&repo, false), None);
        answer.send(Some("Ada".to_string())).unwrap();
        assert_eq!(
            board.greeting_name_waiting(&repo, false).as_deref(),
            Some("Ada")
        );
    }

    /// The git name is asked of git on a thread of its own, never on the one
    /// drawing the board.
    #[test]
    fn the_greeting_name_is_read_off_the_drawing_thread() {
        let (repo, _root_guard) = fixture("board-name-thread");
        let here = format!("{:?}", std::thread::current().id());
        let rx = ask_name(&repo, |_| {
            Some(format!("{:?}", std::thread::current().id()))
        });
        let there = rx.recv().unwrap().unwrap();
        assert_ne!(there, here);
    }

    /// The whole table fits, so nothing scrolls, no marker is drawn, and
    /// the task panel takes the rows the table leaves, between the table
    /// and the rule.
    #[test]
    fn a_board_that_fits_draws_no_marker_and_keeps_the_task_panel() {
        let (repo, _root_guard) = fixture("board-fits");
        let snapshot = Snapshot {
            rows: vec![row("alpha"), row("beta")],
            ..Snapshot::empty()
        };
        let frame = strip(&paint_at(
            &repo,
            &Pipelines::builtin(),
            false,
            true,
            &snapshot,
            Some("alpha"),
            &BTreeSet::new(),
            true,
            None,
            None,
            Some(30),
        ));
        assert!(frame.contains("alpha") && frame.contains("beta"), "{frame}");
        assert!(!frame.contains('↓') && !frame.contains('↑'), "{frame}");
        assert!(!frame.contains("RECENT"), "{frame}");
        let lines: Vec<&str> = frame.lines().collect();
        let opening = lines
            .iter()
            .position(|l| *l == " ╭─ details current selected task · alpha")
            .unwrap_or_else(|| panic!("{frame}"));
        let rule = lines
            .iter()
            .position(|l| l.contains("────"))
            .unwrap_or_else(|| panic!("{frame}"));
        assert_eq!(lines[opening - 1], "", "{frame}");
        assert_eq!(lines[opening + 4], " ╰─", "{frame}");
        assert!(opening + 4 < rule, "{frame}");
    }

    /// The label line of the task panel in a stripped `frame`, if it has one.
    fn panel_label(frame: &str) -> Option<String> {
        strip(frame)
            .lines()
            .find(|l| l.contains("details current selected task"))
            .map(|l| l.trim().to_string())
    }

    /// The task panel names the row the `▸` cursor is on, and a `↓` that
    /// moves the cursor moves the panel with it to the next row's task.
    #[test]
    fn the_task_panel_follows_the_cursor() {
        let (repo, _root_guard) = fixture("board-panel-follows");
        let pipelines = Pipelines::builtin();
        let _terminal = crate::screen::test_terminal((120, 40));
        let snapshot = Arc::new(Snapshot {
            rows: vec![row("alpha"), row("beta")],
            ..Snapshot::empty()
        });
        let mut board = Board::for_test();

        let first = board.paint_from(&repo, &pipelines, false, None, true, &snapshot);
        assert!(strip(&first).contains("▸ alpha"), "{first}");
        assert_eq!(
            panel_label(&first).as_deref(),
            Some("╭─ details current selected task · alpha")
        );

        board
            .on_key(&repo, &pipelines, crate::screen::Key::Down)
            .unwrap();
        let moved = board.paint_from(&repo, &pipelines, false, None, true, &snapshot);
        assert!(strip(&moved).contains("▸ beta"), "{moved}");
        assert_eq!(
            panel_label(&moved).as_deref(),
            Some("╭─ details current selected task · beta")
        );
    }

    /// A cursor on no row of the board — none at all, or one naming a task
    /// that has left it — has no task to describe, so no bracket is drawn.
    #[test]
    fn a_board_with_no_cursor_row_draws_no_task_panel() {
        let (repo, _root_guard) = fixture("board-panel-no-cursor");
        let snapshot = Snapshot {
            rows: vec![row("alpha"), row("beta")],
            ..Snapshot::empty()
        };
        for cursor in [None, Some("gone")] {
            let frame = paint_at(
                &repo,
                &Pipelines::builtin(),
                false,
                true,
                &snapshot,
                cursor,
                &BTreeSet::new(),
                true,
                None,
                None,
                Some(30),
            );
            assert_eq!(panel_label(&frame), None, "{cursor:?}: {frame}");
            assert!(!strip(&frame).contains("╰─"), "{cursor:?}: {frame}");
        }
    }

    /// A table that fits but leaves fewer rows than the panel needs gets no
    /// panel at all rather than one cut short: one row fewer than it takes,
    /// and no bracket line is drawn.
    #[test]
    fn a_task_panel_with_no_room_for_all_of_it_is_left_off_whole() {
        let (repo, _root_guard) = fixture("board-panel-no-room");
        let snapshot = Snapshot {
            rows: vec![row("alpha"), row("beta")],
            ..Snapshot::empty()
        };
        let at = |height: usize| {
            paint_at(
                &repo,
                &Pipelines::builtin(),
                false,
                true,
                &snapshot,
                Some("alpha"),
                &BTreeSet::new(),
                true,
                None,
                None,
                Some(height),
            )
        };
        // The shortest pane that draws the panel, found by walking down
        // from one tall enough, so the test does not hard-code the frame's
        // fixed rows.
        let fits = (10..40)
            .find(|&h| panel_label(&at(h)).is_some())
            .expect("some pane is tall enough for the panel");
        let short = strip(&at(fits - 1));
        assert!(!short.contains("details current selected task"), "{short}");
        assert!(!short.contains('╭') && !short.contains("╰─"), "{short}");
        assert!(short.contains("alpha") && short.contains("beta"), "{short}");
        assert!(!short.contains('↓'), "the table still fits whole: {short}");
    }

    /// The stops line counts only the lines that moved the task to `blocked`
    /// or `paused` — the arrow line and teardown's park — and not a reason
    /// that names either word, a note, or a park's advice under it.
    #[test]
    fn stops_count_only_the_moves_to_blocked_and_paused() {
        let task = crate::task::Task::parse(
            PathBuf::from("eval-keep-rows.md"),
            "---\nid: eval-keep-rows\nstage: review-code\n---\n\
             ## Status Log\n\
             - 2026-11-30 15:30 → `implement`\n\
             - 2026-11-30 15:39 → `review-spec`: was blocked by nothing, never paused\n\
             - 2026-11-30 15:40 `review-spec`: the lane says `blocked` twice: blocked\n\
             - 2026-11-30 15:51 → `blocked`: keeping the rows holds memory\n\
             - 2026-11-30 15:52 → `paused`\n\
             - 2026-11-30 15:53 a note on → `paused` mid-line\n\
             - 2026-11-30 16:10 eval-keep-rows: parked at `paused` — teardown held it\n\
             \x20 → `blocked`: advice that only quotes a move\n\
             - 2026-11-30 19:21 → `review-code`: unblocked by hand\n\
             \n## Handoff\n- → `blocked`\n",
        )
        .unwrap();
        assert_eq!(
            stops(&task),
            view::Stops {
                blocked: 1,
                paused: 2
            }
        );
    }

    /// The panel reads the running step from the pipelines the running
    /// dispatcher loaded, so a model a private override changed is the one it
    /// names — not the one the board's own copy of the files says — and the
    /// pipeline's version comes from the same copy.
    #[test]
    fn the_panel_names_the_model_the_running_dispatcher_loaded() {
        let (repo, _root_guard) = fixture("board-panel-overridden-model");
        let pipelines = Pipelines::builtin();
        let mut loaded = pipelines.clone();
        let default = loaded.pipelines.get_mut("default").unwrap();
        default.version = "1.3".into();
        let implement = default
            .steps
            .iter_mut()
            .find(|step| step.id == "implement")
            .unwrap();
        implement.model = Some("overridden-model".into());
        implement.effort = Some("low".into());
        add(&repo, "alpha", &[], Some("implement"));
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        crate::pipeline_snapshot::write(&repo, &loaded, &repo.config.unattended).unwrap();
        // A stage the reading has not seen before reads as a handoff that
        // just landed, which draws `Running` with no lane to fake.
        let mut memory = Memory::new();
        memory
            .stages
            .insert("alpha".into(), crate::pipeline::QUEUED.into());

        let snapshot = build(&repo, &pipelines, Some(std::process::id()), &mut memory).unwrap();

        let row = snapshot.rows.iter().find(|row| row.id == "alpha").unwrap();
        assert!(matches!(row.state, State::Running), "{}", row.state.word());
        let details = &snapshot.details["alpha"];
        assert_eq!(details.version.as_deref(), Some("1.3"));
        assert_eq!(
            details.step.as_ref().map(|step| &step.runs),
            Some(&view::Runs::Agent {
                model: Some("overridden-model".into()),
                effort: Some("low".into()),
            })
        );
    }

    /// A queued task and a finished one have no lane, so neither names a
    /// step. Each still names its pipeline — `1.0` for one that sets no
    /// version — and the finished one reads its stops and complexity off
    /// its archived file.
    #[test]
    fn a_task_with_no_lane_keeps_its_pipeline_stops_and_complexity() {
        let (repo, _root_guard) = fixture("board-panel-no-lane");
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("waiting.md"),
            "---\nid: waiting\nstage: queued\ngroup: g\npipeline: default\n---\n",
        )
        .unwrap();
        std::fs::write(
            repo.archive_dir().join("finished.md"),
            "---\nid: finished\nstage: done\ngroup: g\npipeline: default\ncomplexity: 38\n---\n\
             ## Status Log\n\
             - 2026-11-30 15:51 → `blocked`: held\n\
             - 2026-11-30 15:52 → `paused`\n\
             - 2026-11-30 19:21 → `blocked`\n",
        )
        .unwrap();
        let mut memory = Memory::new();

        let snapshot = build(&repo, &Pipelines::builtin(), None, &mut memory).unwrap();

        let waiting = &snapshot.details["waiting"];
        assert_eq!(
            (waiting.pipeline.as_str(), waiting.version.as_deref()),
            ("default", Some("1.0"))
        );
        assert_eq!(waiting.step, None);
        assert_eq!(waiting.stops, Some(view::Stops::default()));
        assert_eq!(waiting.complexity, None);
        let finished = &snapshot.details["finished"];
        assert_eq!(finished.version.as_deref(), Some("1.0"));
        assert_eq!(finished.step, None);
        assert_eq!(
            finished.stops,
            Some(view::Stops {
                blocked: 2,
                paused: 1
            })
        );
        assert_eq!(finished.complexity, Some(38));
        assert_eq!(memory.archived.len(), 1, "the archived file is kept");
    }

    /// A row the queue does not hold reads the archive only when it is a done
    /// row: an open hook's row gets no details, even where a file of its
    /// name sits in the archive. A done row whose archived file does not
    /// parse keeps its pipeline line, reads a dash for stops and complexity,
    /// and is not read again on the next reading.
    #[test]
    fn only_a_done_row_reads_the_archive_and_a_broken_file_is_read_once() {
        let (repo, _root_guard) = fixture("board-panel-archive-rows");
        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        let archived =
            |id: &str| format!("---\nid: {id}\nstage: done\ngroup: g\ncomplexity: 50\n---\n");
        std::fs::write(repo.archive_dir().join("opening.md"), archived("opening")).unwrap();
        std::fs::write(repo.archive_dir().join("broken.md"), "---\nid: [\n---\n").unwrap();
        let opening = Row {
            state: State::Queued,
            ..row("opening")
        };
        let broken = Row {
            state: State::Done,
            ..row("broken")
        };
        let rows = [opening, broken];
        let pipelines = Pipelines::builtin();
        let mut memory = Memory::new();
        let read = |memory: &mut Memory| {
            task_details(
                &repo,
                &pipelines,
                &pipelines,
                &[],
                &rows,
                &mut memory.archived,
            )
        };

        let first = read(&mut memory);
        assert!(!first.contains_key("opening"), "{first:?}");
        let details = &first["broken"];
        assert_eq!(details.pipeline, rows[1].pipeline);
        assert_eq!((details.stops, details.complexity), (None, None));

        // Mended on disk: a second reading of the same archiving does not
        // open it again.
        std::fs::write(repo.archive_dir().join("broken.md"), archived("broken")).unwrap();
        let second = read(&mut memory);
        assert_eq!(second["broken"].complexity, None);
    }

    /// The dispatch tab scrolls the same table inside its box: the marker
    /// and the cursor's row are drawn above the task panel, the panel above
    /// the bottom border, and the key line under it.
    #[test]
    fn the_dispatch_tab_scrolls_a_full_board_inside_its_box() {
        let (repo, _root_guard) = fixture("board-full-hosted");
        let _hosting = crate::screen::shell::Hosting::open(crate::screen::shell::Tab::Dispatch);
        // What `pane_height` leaves inside the box of a 29-row terminal: the
        // strip's three rows and the box's two borders come off first.
        let height = 24;
        let frame = full_frame(&repo, "search-ranking", height);
        assert_eq!(frame.len(), height + 1, "{frame:#?}");
        assert!(
            frame.last().unwrap().contains("[o] task options"),
            "{frame:#?}"
        );
        assert!(
            frame[frame.len() - 2].starts_with(BOTTOM_LEFT),
            "{frame:#?}"
        );
        let inside = |text: &str| frame.iter().any(|l| l.starts_with('│') && l.contains(text));
        assert!(inside("▸ search-ranking"), "{frame:#?}");
        assert!(inside("▌search"), "{frame:#?}");
        // One row more than the 24-row pane `spoolway dispatch` draws in:
        // the box has no top margin over the lockup.
        assert!(inside("↑ 11 tasks above · ↓ 18 tasks below"), "{frame:#?}");
        assert!(inside("nightly-audit"), "{frame:#?}");
        assert!(
            inside("╭─ details current selected task · search-ranking") && inside("╰─ "),
            "{frame:#?}"
        );
    }
}
