//! Bare `spoolway`: one screen holding five tabs — dispatch, queue, routines,
//! overrides and eval, in that order — with one terminal guard, one key
//! reader and one quit. A home-mode project has no overrides tab: its whole
//! setup lives privately in its workspace, so there is no checked-in file
//! for an override to stand in front of.
//!
//! A tab carries no logic of its own. Each one calls the code its CLI command
//! already draws with — `commands::queue_tab`, `commands::routines_tab`,
//! `eval::tab` and the board's own [`crate::status::Board`] — and this module
//! adds only the strip across the top and the keys that move between tabs.
//! The overrides tab has no CLI screen to borrow, and lives in
//! [`super::overrides`].
//! The one exception is the dispatch tab's `enter`, which starts a
//! `spoolway dispatch` child ([`super::dispatcher`]) behind the gates that
//! command asks, and stops it behind a popup asking whether running steps
//! finish or are interrupted — each drawn here as a popup over the board —
//! and, once it has started, a keyless popup over the dispatcher's own first
//! checks, which hands every key through to the board and the shell as if it
//! were not up. Its `u` is the other: it asks whichever dispatcher holds the
//! lock to reload — see [`crate::reload`] — under a keyless popup that waits
//! for the answer, says a good one for a second and closes itself, and holds
//! a refusal until `enter`.
//!
//! A tab's screen keeps its own loop. When it reads a tab's digit or `q`
//! with no popup or sub-mode of its own open — [`leave_on`] — it hands a
//! [`Leave`] back here and returns, and this loop opens the tab with that
//! number. That is what lets every key the tab's screen already reads,
//! inside its filters or its popups, keep its own meaning without this
//! module knowing what any of them are.
//!
//! Each tab hands back how it was left as well: its search, filters, sort,
//! cursor and section, kept here until the screen quits and handed to it on
//! the next visit, so it opens the way it was left. Only those values are
//! kept, but for the eval tab's. Every other tab reads its rows again on
//! every visit, and its readers live and end inside the visit. The eval tab
//! keeps its rows and a load still running too, and reads the ledger again
//! only on `r` or its filter panel — see [`crate::eval::Kept`].
//!
//! The screen opens with nothing to say about the project's setup. A note
//! printed ahead of it would be wiped by the first frame before anybody could
//! read it, so `main` silences every config, override and workspace note for
//! this process — see [`crate::overrides::quiet_notes`] — and they wait for
//! the dispatch tab's "before dispatching" popup and overrides gate instead.
//!
//! Which tab is open lives in a thread-local rather than being threaded
//! through every screen's own `render`: the strip, the rows it takes off
//! the height, and the margin `crate::screen::drawing_area` keeps around
//! every tab are read deep inside each screen's own layout code —
//! `commands::queue::layout`, `eval::frame_rows`, the board's own
//! `pane_height` — and a screen drawn with no shell around it, from its CLI
//! command or a unit test, must draw exactly what it drew before.
//! Thread-local rather than process-global, so a test that hosts a screen on
//! its own thread never leaks a strip into another test's frame running
//! beside it.

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::{Key, PollableRead, RawStdin, read_key};
use crate::pipeline::Pipelines;
use crate::repo::Repo;

/// One tab of the shell, in strip order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    Dispatch,
    Queue,
    Routines,
    Overrides,
    Eval,
}

/// Every tab, left to right — the order the strip draws and numbers them,
/// from `1`. Routines sit beside queue, the tab whose `o`, then `save as
/// routine`, saves them.
const TABS: [Tab; 5] = [
    Tab::Dispatch,
    Tab::Queue,
    Tab::Routines,
    Tab::Overrides,
    Tab::Eval,
];

/// [`TABS`] for a home-mode project, which has no overrides tab — see the
/// module doc. Eval is numbered `4` here, the place the strip draws it.
const HOME_TABS: [Tab; 4] = [Tab::Dispatch, Tab::Queue, Tab::Routines, Tab::Eval];

/// The tabs `repo`'s strip draws: every one in repo mode, and all but
/// overrides in home mode, where [`Repo::workspace_dir`] is `Some`.
fn tabs_for(repo: &Repo) -> &'static [Tab] {
    match repo.workspace_dir() {
        Some(_) => &HOME_TABS,
        None => &TABS,
    }
}

impl Tab {
    /// The tab's name on the strip, in capitals so the strip reads as the
    /// screen's navigation rather than as one more lowercase box title.
    fn label(self) -> &'static str {
        match self {
            Tab::Dispatch => "DISPATCH",
            Tab::Queue => "QUEUE",
            Tab::Routines => "ROUTINES",
            Tab::Overrides => "OVERRIDES",
            Tab::Eval => "EVAL",
        }
    }
}

/// Why a tab's screen handed control back to the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Leave {
    /// `q`, `ctrl-c`, or the input running out: the whole screen ends.
    Quit,
    /// Another tab's digit: open that tab.
    Open(Tab),
}

thread_local! {
    /// The tab the shell has open on this thread and the tabs its strip
    /// draws, or `None` wherever a screen is drawn on its own — see the
    /// module doc. The strip's tabs travel with the open one because the
    /// strip is drawn from deep inside each screen, which has no `Repo` to
    /// tell a home-mode project by.
    static HOSTED: Cell<Option<(Tab, &'static [Tab])>> = const { Cell::new(None) };

    /// The row naming the source folder the hosted project reads its setup
    /// from, while it reads one — see [`setup_row`]. Set and cleared with
    /// [`HOSTED`], for the same reason the strip's tabs travel with it.
    static SETUP_ROW: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Marks `tab` as the one open for as long as this lives, and clears it on
/// drop — so an early `?` out of a tab's screen can never leave a stale tab
/// behind for whatever draws next on this thread.
pub(crate) struct Hosting;

impl Hosting {
    /// `tab` open on a strip of every tab, the repo-mode strip — for a test
    /// that draws one screen under the strip with no project to read a mode
    /// from. [`host`] opens each tab on the strip its project draws.
    #[cfg(test)]
    pub(crate) fn open(tab: Tab) -> Hosting {
        Hosting::open_in(tab, &TABS, None)
    }

    /// `tab` open on a strip of `tabs` — see [`tabs_for`] — with `setup`,
    /// when the project reads a source, as the row under it.
    fn open_in(tab: Tab, tabs: &'static [Tab], setup: Option<String>) -> Hosting {
        HOSTED.with(|cell| cell.set(Some((tab, tabs))));
        SETUP_ROW.with(|cell| *cell.borrow_mut() = setup);
        Hosting
    }
}

impl Drop for Hosting {
    fn drop(&mut self) {
        HOSTED.with(|cell| cell.set(None));
        SETUP_ROW.with(|cell| *cell.borrow_mut() = None);
    }
}

/// The row naming the folder `repo` reads its setup from while a `source`
/// line stands in for the main checkout's own — `setup  ~/dev/app-adopt/
/// .spoolway` — so the person sees which setup a dispatcher started here
/// would read. `None` while the checkout reads its own setup, which leaves
/// the strip as it always was.
fn setup_row(repo: &Repo) -> Option<String> {
    let source = repo.source_in_use()?;
    Some(format!(
        "setup  {}",
        crate::repo::shorten_home(&crate::config::tracked_setup_dir_in(&source))
    ))
}

/// The tab open on this thread, if a shell is hosting one.
pub(crate) fn hosted() -> Option<Tab> {
    HOSTED.with(Cell::get).map(|(tab, _)| tab)
}

/// The rows the strip takes off the top of the terminal: one blank row above
/// it, the strip's own rows, the setup row while a source is in use and one
/// blank row under them, as the mockup draws — always [`strip`]'s own
/// length, since both count the strip's rows with [`strip_layout`] at the
/// same width. Zero with no shell around the screen, so a screen drawn by
/// its own CLI command keeps every row it had.
pub(crate) fn strip_rows() -> usize {
    match HOSTED.with(Cell::get) {
        Some((_, tabs)) => {
            let setup = SETUP_ROW.with(|cell| cell.borrow().is_some());
            strip_layout(tabs, strip_width()).1.len() + usize::from(setup) + 2
        }
        None => 0,
    }
}

/// What `key` means to the shell, read by a tab's screen only while nothing
/// of its own is open — a popup, a filter, a picker — or for a key the open
/// sub-mode reads nothing of its own on, so every key a sub-mode reads keeps
/// its meaning there. A popup that reads no key, such as the queue and
/// routines tabs' clean `queued` popup, leaves it read as if it were not
/// up. `None` with no shell around the screen at all — a
/// standalone `run_screen` driven directly by a test has no other tab to
/// go to, and `q` there keeps whatever meaning it already had.
///
/// A digit opens the tab the strip numbers with it, counting from `1`. A
/// digit past the strip's last tab, and `0`, are `None`: `5` on a home-mode
/// strip has no tab to open, and reading it as the last one would open a
/// tab the person did not ask for. The open tab's own digit is `None` too:
/// [`host`] builds a tab afresh each time it opens one, so reading it as a
/// switch would throw away the cursor, the focused pane and every filter
/// the person set on the tab they are already looking at.
pub(crate) fn leave_on(key: Key) -> Option<Leave> {
    let (open, tabs) = HOSTED.with(Cell::get)?;
    match key {
        Key::Char('q') => Some(Leave::Quit),
        Key::Char(digit) => {
            let at = digit.to_digit(10)?.checked_sub(1)?;
            let tab = tabs.get(at as usize).copied()?;
            (tab != open).then_some(Leave::Open(tab))
        }
        _ => None,
    }
}

/// The key line's own `q` pair, for a screen to append while it is hosted —
/// empty otherwise, since a screen drawn on its own does not read `q` as quit.
pub(crate) fn quit_hint() -> &'static [(&'static str, &'static str)] {
    match hosted() {
        Some(_) => &[("q", "quit")],
        None => &[],
    }
}

/// How wide the strip is drawn with no terminal to measure: the drawing
/// area of the 100-column terminal every mockup of this screen is drawn to.
const FALLBACK_WIDTH: usize = 100 - 2 * super::MARGIN;

/// The gap between two neighbouring labels on the strip while every label
/// fits on one row at this gap.
const LABEL_GAP: &str = "        ";

/// The gap between two neighbouring labels once one row at [`LABEL_GAP`] is
/// wider than the drawing area: on every row, so the strip never mixes the
/// two, and nothing between them, so it is always one of two widths.
const NARROW_GAP: &str = "    ";

/// The strip with one blank row above it and one under it, for a screen to
/// put above its own frame — or nothing at all with no shell hosting one. The
/// row above keeps the strip off the terminal's top edge, and the strip's
/// own rows sit together with no blank row between them. While the project
/// reads a source, the row naming it sits straight under the strip, centred
/// as the strip is, and dim, so it reads as a note on the screen rather than
/// as one more tab.
///
/// As many rows as [`strip_rows`] takes off every tab's height, since both
/// read the strip's rows from [`strip_layout`]: a line added or dropped here
/// without it pushes each tab's frame past the terminal's last row, or
/// leaves a row unused under it.
pub(crate) fn strip() -> Vec<String> {
    match HOSTED.with(Cell::get) {
        Some((open, tabs)) => {
            let width = strip_width();
            let mut rows = vec![String::new()];
            rows.extend(strip_lines(open, tabs, width));
            if let Some(setup) = SETUP_ROW.with(|cell| cell.borrow().clone()) {
                rows.push(centred_dim(&setup, width));
            }
            rows.push(String::new());
            rows
        }
        None => Vec::new(),
    }
}

/// The width the strip is laid out against: the drawing area's, or
/// [`FALLBACK_WIDTH`] with no terminal to measure. Read by [`strip`] and
/// [`strip_rows`] alike, so the two count rows at the same width.
fn strip_width() -> usize {
    super::drawing_area()
        .map(|(width, _)| width)
        .unwrap_or(FALLBACK_WIDTH)
}

/// Each tab's label: its digit in brackets, then its name — `[1] DISPATCH` —
/// the mark the key line gives a key, since the digit is the key that opens
/// it.
fn strip_labels(tabs: &[Tab]) -> Vec<String> {
    tabs.iter()
        .enumerate()
        .map(|(at, tab)| format!("[{}] {}", at + 1, tab.label()))
        .collect()
}

/// One row of the strip: the tabs on it as a range of indexes, and the
/// columns its labels and the gaps between them fill.
struct StripRow {
    tabs: Range<usize>,
    width: usize,
}

/// How `tabs` break into rows `width` columns wide: the gap between labels,
/// and each row's tabs, in tab order, with the columns that row fills. The
/// one place the strip's rows are decided and measured, read by
/// [`strip_lines`] to draw, centre and cut them and by [`strip_rows`] to take
/// them off every tab's height.
///
/// Every label on one row at [`LABEL_GAP`] when that fits, and otherwise
/// [`NARROW_GAP`] on every row. Past one row the labels split as evenly as
/// the row count allows, earlier rows taking the extra label, over the
/// fewest rows whose widest one fits. A label never breaks across two rows:
/// where even one label to a row is too wide, that is the layout, and the
/// label too wide for the area is cut by [`strip_lines`].
fn strip_layout(tabs: &[Tab], width: usize) -> (&'static str, Vec<StripRow>) {
    let widths: Vec<usize> = strip_labels(tabs)
        .iter()
        .map(|label| label.chars().count())
        .collect();
    let split = |count: usize, gap: &str| -> Vec<StripRow> {
        let (each, extra) = (tabs.len() / count, tabs.len() % count);
        let mut start = 0;
        (0..count)
            .map(|row| {
                let end = start + each + usize::from(row < extra);
                let row = StripRow {
                    tabs: start..end,
                    width: widths[start..end].iter().sum::<usize>()
                        + gap.len() * (end - start).saturating_sub(1),
                };
                start = end;
                row
            })
            .collect()
    };
    let fits = |rows: &Vec<StripRow>| rows.iter().all(|row| row.width <= width);
    let one_row = split(1, LABEL_GAP);
    if fits(&one_row) {
        return (LABEL_GAP, one_row);
    }
    let rows = (1..tabs.len())
        .map(|count| split(count, NARROW_GAP))
        .find(fits)
        .unwrap_or_else(|| split(tabs.len().max(1), NARROW_GAP));
    (NARROW_GAP, rows)
}

/// The strip's own rows, `width` columns wide, laid out by [`strip_layout`].
/// The open tab is drawn at normal brightness and every other label is
/// dimmed. Every row is bold, the weight the wordmark is drawn in, and reset
/// on the same row so the bold never runs into the row under it. Nothing is
/// coloured.
///
/// The widest row is centred and every other row starts in the same column
/// as it, so the labels line up on one left edge. A row wider than the area
/// — only ever one label too wide on a row of its own — starts in the
/// area's first column and is cut at its last, with a reset in place of the
/// one the cut took, as every other row on the screen is cut — see
/// [`crate::screen::pad_visible`]. Left to the terminal it would wrap onto
/// a row no tab took off its height.
///
/// A dimmed label ends on [`NORMAL_INTENSITY`] with the bold written again
/// straight after it. Most terminals clear bold along with dim, on a reset
/// and on `22` alike, so either one alone would leave every label after the
/// first dimmed one without the strip's bold.
///
/// `width` is the drawing area's, not the terminal's: the frame writer's
/// one-column indent moves each row in by the margin, which keeps the strip
/// centred on the terminal as the margin keeps every tab's frame. The codes
/// take no column, so they are left out of every width measured here.
fn strip_lines(open: Tab, tabs: &[Tab], width: usize) -> Vec<String> {
    use crate::status::{BOLD, DIM, RESET};

    let labels = strip_labels(tabs);
    let (gap, rows) = strip_layout(tabs, width);
    let widest = rows.iter().map(|row| row.width).max().unwrap_or(0);
    let start = width.saturating_sub(widest) / 2;
    rows.iter()
        .map(|row| {
            let drawn: Vec<String> = tabs[row.tabs.clone()]
                .iter()
                .zip(&labels[row.tabs.clone()])
                .map(|(tab, label)| match *tab == open {
                    true => label.clone(),
                    false => format!("{DIM}{label}{NORMAL_INTENSITY}{BOLD}"),
                })
                .collect();
            let line = format!("{BOLD}{}{}{RESET}", " ".repeat(start), drawn.join(gap));
            match start + row.width > width {
                true => super::pad_visible(&line, width),
                false => line,
            }
        })
        .collect()
}

/// `text` centred across `width` columns and drawn dim, cut to `width` when
/// it is wider, so a long folder name never runs past the margin.
fn centred_dim(text: &str, width: usize) -> String {
    use crate::status::{DIM, RESET};

    let shown: String = text.chars().take(width).collect();
    let start = width.saturating_sub(shown.chars().count()) / 2;
    format!("{}{DIM}{shown}{RESET}", " ".repeat(start))
}

/// SGR 22, which ends dim. It ends bold too, so the strip writes its bold
/// again straight after it — see [`strip_lines`].
const NORMAL_INTENSITY: &str = "\x1b[22m";

/// Open the screen: bare `spoolway` in a terminal.
///
/// One `spoolway` at a time per project: refuses with exactly `Dispatcher
/// already running` while [`crate::repo::Repo::screen_lock_file`] or
/// [`crate::repo::Repo::lock_file`] names a live process — a second screen
/// in this project, or a dispatcher already running from the CLI. The lock
/// this screen takes on the way in is what a second `spoolway` or
/// `spoolway dispatch` sees; it is released on drop, whenever and however
/// this returns, so it is gone the moment the screen quits.
///
/// Holds the one [`crate::platform::TermGuard`] every tab draws under and
/// installs the one `ctrl-c` handler ahead of it: a `ctrl-c` between the two
/// would otherwise kill the process with the terminal already raw and
/// nothing left to restore it. Opens on the dispatch tab.
///
/// A dispatcher the dispatch tab started stops when this returns, however it
/// returns — see [`super::dispatcher::Dispatcher`]'s own `Drop`.
pub(crate) fn run(repo: &Repo, pipelines: &Pipelines, cwd: &Path) -> Result<()> {
    // `false`: bare `spoolway` is never the `--from-screen` child, so both
    // locks are checked, the same as a typed `spoolway dispatch`. Shared
    // with `commands::dispatch` rather than written out a second time here,
    // so the one line either refusal prints — [`crate::commands::ALREADY_RUNNING`]
    // — cannot drift between the two.
    if crate::commands::already_running(repo, false)? {
        println!("{}", crate::commands::ALREADY_RUNNING);
        return Ok(());
    }
    let _lock = crate::lock::Lock::acquire(&repo.screen_lock_file(), false, None)?;

    crate::platform::stop::catch_interrupt();
    let _term = crate::platform::TermGuard::screen();
    let mut stdin = RawStdin;
    let mut stdout = std::io::stdout();
    host(repo, pipelines, cwd, &mut stdin, &mut stdout)
}

/// The tab loop, apart from the terminal it runs on so a test can drive it
/// over a scripted input.
fn host(
    repo: &Repo,
    pipelines: &Pipelines,
    cwd: &Path,
    input: &mut impl PollableRead,
    out: &mut (impl Write + Send),
) -> Result<()> {
    // Built once and kept across visits, so the board's cursor, and the
    // task panel that follows it, survive a trip to another tab and back —
    // and so does the dispatcher the tab started, which keeps running while
    // another tab is open. An inert guard: the terminal is already this screen's, taken
    // once above.
    let mut board = crate::status::Board::hosted();
    let mut dispatch = DispatchTab::default();
    // How each other tab was last left: its search, filters, sort, cursor
    // and section, kept until the screen quits so a visit opens the way the
    // last one ended. Only view values, but for eval's: each other tab still
    // reads its rows again on every visit, and starts and stops its own
    // readers inside the visit. Eval keeps its rows and a load in flight.
    let mut queue = crate::commands::QueueView::default();
    let mut routines = crate::commands::RoutinesView::default();
    let mut overrides = super::overrides::View::default();
    let mut eval = crate::eval::Kept::default();
    let mut tab = Tab::Dispatch;
    let tabs = tabs_for(repo);
    // Read once, when the screen opens, as `repo`'s config was: the row names
    // the setup this screen read. A `config source` run from another
    // terminal while it is open shows on the next start.
    let setup = setup_row(repo);
    // One writer for the whole hosted session, not one per tab, so the idle
    // skip it gives every screen (see `frame_writer`'s own doc) also covers
    // the moment of switching between them: whichever tab is about to
    // redraw calls `forget` below on every entry, so its own first frame is
    // never skipped as "already on screen" against whatever a different
    // tab, or a one-shot popup drawn outside this writer entirely, last
    // left there instead.
    let mut writer = crate::screen::frame_writer::FrameWriter::new();

    loop {
        let leave = {
            let _hosting = Hosting::open_in(tab, tabs, setup.clone());
            // The tab being left's last frame, for the loading spool to turn
            // over while the next one reads its rows, runs git or takes the
            // board's first reading before its first frame. Nothing on the
            // very first entry, when nothing is on screen yet.
            let left = writer.last().cloned();
            writer.forget();
            super::spool::until_drawn(left, &mut *out, input, |out, input| match tab {
                Tab::Dispatch => dispatch_tab(
                    repo,
                    pipelines,
                    cwd,
                    &mut board,
                    &mut dispatch,
                    &mut writer,
                    input,
                    out,
                ),
                Tab::Queue => crate::commands::queue_tab(
                    repo,
                    pipelines,
                    cwd,
                    &mut queue,
                    &mut writer,
                    input,
                    out,
                ),
                // Its routine folders are read again on every visit, so a
                // routine saved with save as routine on the queue tab is
                // already listed.
                Tab::Routines => crate::commands::routines_tab(
                    repo,
                    pipelines,
                    cwd,
                    &mut routines,
                    &mut writer,
                    input,
                    out,
                ),
                // Read again on every visit, so a key set from the CLI while
                // another tab was open is already listed with its value.
                Tab::Overrides => {
                    super::overrides::tab(repo, &mut overrides, &mut writer, input, out)
                }
                Tab::Eval => crate::eval::tab(repo, pipelines, &mut eval, &mut writer, input, out),
            })
            .inspect_err(|err| note_board_error(repo, tab, "the screen was closed by a tab", err))?
        };
        // A caught `ctrl-c` ends every tab's own wait with `None` — see
        // `wait_key` — which each reads as `Quit` already; checked here too
        // so a tab that answered with a switch in the same instant cannot
        // open another one.
        if crate::platform::stop::asked() {
            return Ok(());
        }
        match leave {
            Leave::Quit => return Ok(()),
            Leave::Open(next) => tab = next,
        }
    }
}

/// Writes `board.error` for `err`, which `tab` returned or dropped: `what`
/// says which. The board leaves its terminal before the error reaches stderr,
/// and a dropped one reaches nothing, so this line is where either is kept.
fn note_board_error(repo: &Repo, tab: Tab, what: &str, err: &anyhow::Error) {
    crate::problem_log::append(
        repo,
        &crate::problem_log::Problem::new(
            crate::problem_log::Kind::BoardError,
            format!("{what}: {err:#}"),
        )
        .field("tab", tab.label().to_lowercase()),
    );
}

/// `line` with every escape code taken out — the colour a tab's own
/// frame paints under the strip, the strip's own bold, and the frame
/// writer's own codes around it. A CSI code (`ESC [ ... letter`) ends on
/// any letter, not only `m`: the frame writer's `H`, `J` and `K` would
/// otherwise run the skip on into real text. `ESC7`/`ESC8` (DECSC/DECRC,
/// the frame writer's save and restore around each clear — see
/// [`super::frame_writer::CLEAR_TO_END`]) are not CSI at all: `7` and
/// `8` are not letters, so hunting for one the way a CSI code is skipped
/// would eat every character up to the next stray letter in the frame's
/// own text instead of stopping after the one byte the code actually
/// spends.
#[cfg(test)]
pub(crate) fn plain(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.next() {
                Some('[') => {
                    chars.by_ref().find(char::is_ascii_alphabetic);
                }
                _ => continue,
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The popups the dispatch tab opens that no key reaches on a scripted
/// terminal: the config reload's loaded one, the refused one with a reason
/// in it, and the starting one, for the test that checks TUI text for
/// capitals — see `crate::screen`'s own tests.
#[cfg(test)]
pub(crate) fn tui_screens() -> Vec<(String, Vec<String>)> {
    let reason = crate::reload::Reason {
        what: "wire is at a step the pipeline no longer defines".to_string(),
        fix: "put the step back, then press u again.".to_string(),
    };
    vec![
        (
            "loaded popup".to_string(),
            Popup::Loaded(Instant::now()).panel(),
        ),
        ("refused popup".to_string(), refused_panel(&[reason])),
        ("starting popup".to_string(), starting_panel()),
    ]
}

/// The keys that take the opening dispatch tab to the queue tab. The drivers
/// below type them ahead of a test's own keys, so every test that counts its
/// keys from the queue tab still starts there. Without them an `enter` would
/// start a child from `current_exe`, which under `cargo test` is the test
/// binary itself.
#[cfg(test)]
const TO_QUEUE: &str = "2";

/// The frames `host` draws over `input` typed at it, with the opening
/// dispatch frame dropped and [`TO_QUEUE`] typed first, so the first frame
/// returned is the queue tab, each frame with its colour codes taken out.
/// For a test that reads what a person would see on every tab, over
/// pipelines whose descriptions are plain stand-ins. The same
/// scripted-terminal drive the shell's own tests use.
#[cfg(test)]
pub(crate) fn drive_frames(repo: &Repo, input: &str) -> Vec<String> {
    drive_coloured_frames(repo, input)
        .iter()
        .map(|frame| plain(frame))
        .collect()
}

/// [`drive_frames`] with every frame's codes kept, for a test that has to
/// tell which tab the strip draws lit — see [`lit_tab`].
#[cfg(test)]
pub(crate) fn drive_coloured_frames(repo: &Repo, input: &str) -> Vec<String> {
    let mut frames = drive_coloured_from_start(repo, &format!("{TO_QUEUE}{input}"));
    let opening = plain(&frames.remove(0));
    assert!(
        opening.contains("dispatcher stopped"),
        "the frame dropped ahead of the queue tab is the dispatch tab's: {opening}"
    );
    frames
}

/// The label of the tab `line` draws lit, when `line` is one row of the
/// strip: the one label on it with no dim code in front of it — see
/// [`strip_lines`]. `None` for a strip row whose labels are all dimmed, since
/// the lit one is on another row, and for any line that is not a strip row,
/// so a test can hand it every row of a frame.
///
/// A strip row opens on the strip's bold, after the frame writer's indent
/// when the row came from a real frame, and holds nothing but labels, the
/// last of them perhaps cut at the area's edge, which is read as the tab
/// whose name it starts. `None` too for a row with no bold: that is a strip
/// row whose codes were already taken out, and every label in it would pass
/// for lit, so the first would name every frame it heads.
/// The same goes for a strip dimmed whole behind a popup — see
/// [`crate::screen::dim`] — which opens on its dim where [`strip_lines`]
/// opens on its bold.
#[cfg(test)]
pub(crate) fn lit_tab(line: &str) -> Option<&'static str> {
    let words: Vec<String> = plain(line).split_whitespace().map(str::to_string).collect();
    let labels_only = words.iter().enumerate().all(|(at, word)| match at % 2 {
        0 => word.starts_with('['),
        _ => word.chars().all(|c| c.is_ascii_uppercase()),
    });
    let bold = line
        .trim_start_matches(' ')
        .starts_with(crate::status::BOLD);
    if !bold || words.is_empty() || !labels_only {
        return None;
    }
    line.match_indices("] ").find_map(|(at, _)| {
        let open = line[..at].rfind('[')?;
        let name: String = line[at + 2..]
            .chars()
            .take_while(char::is_ascii_uppercase)
            .collect();
        let label = TABS
            .into_iter()
            .map(Tab::label)
            .find(|label| !name.is_empty() && label.starts_with(&name))?;
        (!line[..open].ends_with(crate::status::DIM)).then_some(label)
    })
}

/// The frames `host` draws over `input` typed at it from the tab it opens
/// on, each with its colour codes taken out. Any spool a slow tab switch
/// turned is left out, so the count is one frame per tab drawn however
/// slow the machine — see [`super::spool::testutil::tab_frames`].
#[cfg(test)]
fn drive_from_start(repo: &Repo, input: &str) -> Vec<String> {
    drive_coloured_from_start(repo, input)
        .iter()
        .map(|frame| plain(frame))
        .collect()
}

/// [`drive_from_start`] with every frame's codes kept.
#[cfg(test)]
fn drive_coloured_from_start(repo: &Repo, input: &str) -> Vec<String> {
    let mut input = std::io::Cursor::new(input.as_bytes().to_vec());
    let mut out = Vec::new();
    host(
        repo,
        &Pipelines::builtin_with_plain_descriptions(),
        &repo.root,
        &mut input,
        &mut out,
    )
    .unwrap();
    let drawn = String::from_utf8(out).unwrap();
    super::spool::testutil::tab_frames(&drawn)
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// What the dispatch tab keeps between visits beyond the board itself: the
/// dispatcher it started, if any, the popup it has open, and the reload `u`
/// asked for that has not been settled yet.
#[derive(Default)]
struct DispatchTab {
    child: Option<super::dispatcher::Dispatcher>,
    popup: Option<Popup>,
    asked: Option<Asked>,
}

/// A reload request `u` wrote: its id, and the dispatcher `holder` that held
/// the lock when it was written. Kept on the tab, because a popup that reads
/// keys can open while the request still waits — the exit popup of a child
/// that was not the dispatcher asked, or the start gates `enter` opens after
/// it — and the answer must still be shown, and `u` still refused, once that
/// popup has gone.
struct Asked {
    id: String,
    holder: u32,
}

/// A popup the dispatch tab draws over the board. Each one but `Starting`
/// reads every key until it is answered, the same as the board's own
/// confirm panels.
enum Popup {
    /// The overrides gate `enter` asks first, when there is a layer to name.
    Overrides(crate::commands::GatePopup),
    /// Doctor's cheap findings, asked after the overrides gate.
    Warnings(crate::commands::GatePopup),
    /// A notice that `enter` closes: why the dispatcher ended or never
    /// started, or what came of something asked of it, such as a refused
    /// reload.
    Ended(Vec<String>),
    /// The dispatcher just started and has not yet claimed anything: its own
    /// checks — herdr, git, the queue — run before its first pass, and the
    /// board has nothing to show for them. Takes no key and names none;
    /// [`DispatchTab::reap`] closes it once the first pass is over, or
    /// earlier at a claim. `since` is when the child was started, which is
    /// what a boot mark is timed against.
    Starting {
        panel: Vec<String>,
        since: std::time::SystemTime,
    },
    /// How to stop the running dispatcher — [`super::dispatcher::stop_panel`],
    /// its cursor on the answer this holds.
    Stop(usize),
    /// Whether to stop a dispatcher with no step running while `queued`
    /// tasks wait — [`super::dispatcher::stop_queued_panel`], naming how
    /// many, its cursor on the answer `cursor` holds.
    StopQueued { queued: usize, cursor: usize },
    /// The reload asked for was loaded. Shown from the instant it holds for
    /// [`LOADED_SHOWN`], then closed by [`DispatchTab::reap`]. Takes no key.
    Loaded(Instant),
}

impl Popup {
    /// The popup as drawn: built afresh for the ones that ask something,
    /// whose cursor moves between draws.
    fn panel(&self) -> Vec<String> {
        match self {
            Popup::Overrides(gate) | Popup::Warnings(gate) => gate.panel(),
            Popup::Stop(cursor) => super::dispatcher::stop_panel(*cursor),
            Popup::StopQueued { queued, cursor } => {
                super::dispatcher::stop_queued_panel(*queued, *cursor)
            }
            Popup::Ended(panel) | Popup::Starting { panel, .. } => panel.clone(),
            Popup::Loaded(_) => loaded_panel(),
        }
    }

    /// Whether this popup reads keys. `Starting` and `Loaded` do not: the
    /// board's keys, the tabs' digits and `q` all work under them, and each
    /// closes on its own.
    fn reads_keys(&self) -> bool {
        !matches!(self, Popup::Starting { .. } | Popup::Loaded(_))
    }

    /// When this popup closes itself on a clock rather than on something the
    /// tab reads: only `Loaded` does. The tab's wait ends then, so the popup
    /// goes on time instead of at the next idle tick.
    fn closes_at(&self) -> Option<Instant> {
        match self {
            Popup::Loaded(since) => Some(*since + LOADED_SHOWN),
            _ => None,
        }
    }
}

/// How long [`Popup::Loaded`] stays up: long enough to read two words, short
/// enough that a person who saw it need not close it.
const LOADED_SHOWN: Duration = Duration::from_secs(1);

/// How often [`DispatchTab::update`] looks for the answer while the spool
/// turns. The dispatcher answers a few tens of milliseconds after its pass
/// picks the request up, so the idle tick's one second would keep the spool up
/// far longer than the work it stands for.
const RELOAD_LOOK: Duration = Duration::from_millis(50);

/// The popup a loaded reload opens: a title and one line, in the same tight
/// box as [`starting_panel`], and no key line, since nothing answers it.
fn loaded_panel() -> Vec<String> {
    super::boxed("update config", &["successfully loaded".to_string()])
}

/// How wide every line inside [`refused_panel`] is padded: one column past
/// [`REFUSAL_WRAP`], so the longest wrapped line keeps a column clear on its
/// right, and the box is the same 63 columns inside whatever its reasons say.
const REFUSAL_WIDTH: usize = REFUSAL_WRAP + 1;

/// How wide [`refused_panel`] wraps a reason. Narrower than
/// [`super::NOTICE_WRAP`]: the reason met most, a stranded step, names a task,
/// its step and its pipeline in one sentence, and at this width it breaks
/// after the pipeline's name for an id of usual length, keeping `no longer
/// defines` together on the line under it.
const REFUSAL_WRAP: usize = 58;

/// The popup a refused reload opens: that nothing changed, then each reason
/// and its fix, every line the dispatcher sent, over `[enter] confirm`.
fn refused_panel(reasons: &[crate::reload::Reason]) -> Vec<String> {
    let mut body = vec![
        format!("{:<REFUSAL_WIDTH$}", ""),
        "nothing changed. the run is still on what it had.".to_string(),
    ];
    for reason in reasons {
        body.push(String::new());
        // A reason quoting a parse error runs over several lines; each
        // wraps on its own so the error keeps its own layout.
        for line in reason.what.lines() {
            body.extend(super::wrap(line, REFUSAL_WRAP));
        }
        body.push(String::new());
        body.extend(super::wrap(&fix_on_the_board(&reason.fix), REFUSAL_WRAP));
    }
    super::panel("reload refused", &body, &super::confirm())
}

/// `fix` as the board says it. The dispatcher writes one answer for every
/// asker, and ends each fix on `reload again.`, which in a terminal means
/// typing `spoolway dispatch reload`. Here the reload is the `u` key.
fn fix_on_the_board(fix: &str) -> String {
    match fix.strip_suffix("reload again.") {
        Some(head) => format!("{head}press u again."),
        None => fix.to_string(),
    }
}

/// What a reload request has come to, once it is no longer waiting.
enum Came {
    /// The dispatcher answered.
    Answer(crate::reload::Answer),
    /// An answer is there but cannot be read.
    Unreadable(anyhow::Error),
    /// The dispatcher let go of the lock without answering.
    Unanswered,
}

impl Came {
    /// The popup that says so.
    fn popup(self) -> Popup {
        match self {
            Came::Answer(answer) => answered(answer),
            // Only the dispatcher writes an answer, so it did take the
            // request: whether the reload loaded is what cannot be told. The
            // board's `config changed:` line goes once a reload loads, which
            // is what the advice leans on.
            Came::Unreadable(err) => update_notice(&format!(
                "{err:#}, so the board cannot tell whether the reload loaded. if the \
                 board still shows its config changed line, press u again."
            )),
            Came::Unanswered => update_notice(UNANSWERED),
        }
    }
}

/// What `asked` has come to, or `None` while it is still waiting.
fn came(repo: &Repo, asked: &Asked) -> Option<Came> {
    match crate::reload::answer(repo, &asked.id) {
        Ok(Some(answer)) => return Some(Came::Answer(answer)),
        Ok(None) => {}
        Err(err) => return Some(Came::Unreadable(err)),
    }
    match crate::lock::Lock::holder(&repo.lock_file()) {
        // A lock that cannot be read this instant is not taken for a
        // dispatcher that has gone: saying it stopped would be a guess. The
        // next tick looks again.
        Ok(Some(pid)) if pid == asked.holder => return None,
        Err(_) => return None,
        Ok(_) => {}
    }
    // The dispatcher may have answered between the look above and the lock
    // check, then stopped, so the answer is read once more.
    match crate::reload::answer(repo, &asked.id) {
        Ok(Some(answer)) => Some(Came::Answer(answer)),
        Ok(None) => Some(Came::Unanswered),
        Err(err) => Some(Came::Unreadable(err)),
    }
}

/// What the board says of a reload whose dispatcher let go of the lock
/// before it answered.
const UNANSWERED: &str = "the dispatcher stopped before answering, so nothing was \
                          reloaded. a new run loads every file as it is now.";

/// The popup for the dispatcher's `answer`.
fn answered(answer: crate::reload::Answer) -> Popup {
    match answer.outcome {
        crate::reload::Outcome::Loaded => Popup::Loaded(Instant::now()),
        crate::reload::Outcome::Refused(reasons) => Popup::Ended(refused_panel(&reasons)),
    }
}

/// A notice under the `update config` title, closed with `enter`: a request
/// that could not be asked, or an answer that never came or cannot be read.
fn update_notice(text: &str) -> Popup {
    Popup::Ended(super::notice(
        "update config",
        text,
        &super::confirm(),
        super::NOTICE_WRAP,
    ))
}

/// The popup [`Popup::Starting`] draws: a title and one line, and no key
/// line, since nothing answers it.
fn starting_panel() -> Vec<String> {
    super::boxed(
        "starting dispatcher",
        &["checking herdr, git, queue…".to_string()],
    )
}

/// Whether the dispatcher child `pid`, started at `since`, has finished
/// loading: a boot mark written since — see [`crate::claim`] — or its
/// `first-pass` file, which holds its pid and is written once its first pass
/// returns, whatever that pass did. The child's stdout goes nowhere, so its
/// files are all the tab has to go on. The pid and the file's date together
/// tell this child's file from one an earlier dispatcher left behind: nothing
/// deletes the file, and pids start over after a reboot, so the same pid
/// alone could belong to a run from before. Both files are written well
/// after `since`, past the child's own start checks, so a filesystem clock a
/// few milliseconds coarse cannot date either ahead of it.
fn first_pass_seen(repo: &Repo, since: std::time::SystemTime, pid: u32) -> bool {
    crate::claim::marked_since(repo, since)
        || std::fs::metadata(repo.first_pass_file())
            .and_then(|meta| meta.modified())
            .is_ok_and(|at| at >= since)
            && std::fs::read_to_string(repo.first_pass_file())
                .is_ok_and(|text| text.trim().parse::<u32>() == Ok(pid))
}

impl DispatchTab {
    /// Whether the key line offers to stop rather than start. A child
    /// already asked to stop still counts until it has exited: offering to
    /// start one then would be a promise `enter` cannot keep, since the
    /// lock is still its.
    fn dispatching(&self) -> bool {
        self.child.is_some()
    }

    /// Whether `enter`, handed to the tab, would start or stop its
    /// dispatcher — so the key line names it only then. A popup that reads
    /// keys takes `enter` itself, and over a child already asked to stop
    /// [`DispatchTab::enter`] does nothing.
    fn takes_enter(&self) -> bool {
        !self.popup.as_ref().is_some_and(Popup::reads_keys)
            && !self.child.as_ref().is_some_and(|child| child.stopping())
    }

    /// Forget a child that has exited, and open the popup saying why if it
    /// ended without being asked to — over `Starting`, if the child ended
    /// before its first pass. A child still running closes `Starting` once
    /// its first pass is over, or earlier at a claim.
    ///
    /// Settles `u`'s request first, child or none, since the dispatcher asked
    /// may have been started in a terminal — see [`DispatchTab::settle`] —
    /// and closes `Loaded` once its second is up. A child that ended in the
    /// same look then puts its own popup over that, saying too that the
    /// reload went unanswered when the child was the one asked.
    fn reap(&mut self, repo: &Repo) {
        self.settle(repo);
        if let Some(Popup::Loaded(since)) = &self.popup
            && since.elapsed() >= LOADED_SHOWN
        {
            self.popup = None;
        }
        let Some(child) = self.child.as_mut() else {
            return;
        };
        let pid = child.pid();
        if let Some(ended) = child.ended(&repo.lock_file()) {
            self.child = None;
            match ended {
                // The child is the dispatcher `u` asked whenever it holds
                // the lock, since no second dispatcher starts while it does.
                // Its exit popup then covers whatever `u` had up, so it says
                // the reload went unanswered too, unless an answer landed
                // before it went.
                Some(ended) => {
                    let unanswered =
                        self.asked
                            .take_if(|asked| asked.holder == pid)
                            .is_some_and(|asked| {
                                matches!(crate::reload::answer(repo, &asked.id), Ok(None))
                            });
                    self.popup = Some(Popup::Ended(match unanswered {
                        true => ended.panel_with(UNANSWERED),
                        false => ended.panel(),
                    }));
                }
                // Stopped by `enter` or the stop popup. Before its first
                // pass, nothing is starting any more. A reload it was asked
                // and never answered is said so now, not a tick later.
                None => {
                    if matches!(self.popup, Some(Popup::Starting { .. })) {
                        self.popup = None;
                    }
                    self.settle(repo);
                }
            }
            return;
        }
        if let Some(Popup::Starting { since, .. }) = &self.popup
            && first_pass_seen(repo, *since, child.pid())
        {
            self.popup = None;
        }
    }

    /// Show what `u`'s waiting request came to, and forget the request.
    ///
    /// A popup that reads keys is left to be answered first: it still has
    /// its question on screen, and the answer opens on the reap after it
    /// closes. While the request still waits, nothing is put up: the spool
    /// [`DispatchTab::update`] turns is what shows the wait.
    ///
    /// A request asked of the tab's own child is not settled here when the
    /// child lets go of the lock unanswered. `Lock`'s drop deletes the lock
    /// file before the process exits, so the child may still be running,
    /// about to print why it stopped; the reap that sees it exit says both
    /// in one popup, or the unanswered notice alone for a child that was
    /// asked to stop. Exiting is the last thing the child does, so the wait
    /// lasts only that moment longer.
    fn settle(&mut self, repo: &Repo) {
        let Some(asked) = &self.asked else {
            return;
        };
        if self.popup.as_ref().is_some_and(Popup::reads_keys) {
            return;
        }
        match came(repo, asked) {
            None => {}
            Some(Came::Unanswered)
                if self
                    .child
                    .as_ref()
                    .is_some_and(|child| child.pid() == asked.holder) => {}
            Some(came) => {
                self.asked = None;
                self.popup = Some(came.popup());
            }
        }
    }

    /// `enter` with no key-reading popup open: over a running child, ask how
    /// to stop it when a step is running, in place of the keyless `Starting`
    /// popup if that is still up. With no agent lane or command step running
    /// — [`crate::status::anything_running_for_stop`] — the popup's two
    /// answers would do the same thing, so it is not asked. Then a queue
    /// holding `queued` tasks asks once more whether to stop, naming how
    /// many, since a stop there is silent and they just wait; a queue that
    /// cannot be read asks the step popup, as a failed read always has. With
    /// an empty queue the child is stopped at once and nothing is asked.
    /// With no child, ask the start gates, each only when it has something
    /// to say, and start one. A child already asked to stop is left to
    /// finish going, and `enter` over it does nothing: there is nothing left
    /// to ask. Stopped before its first pass, the child is gone with nothing
    /// starting, and [`DispatchTab::reap`] clears any `Starting` popup once
    /// it has exited.
    fn enter(&mut self, repo: &Repo, pipelines: &Pipelines, cwd: &Path) {
        match self.child.as_ref() {
            Some(child) if child.stopping() => {}
            Some(_) if crate::status::anything_running_for_stop(repo, pipelines) => {
                self.popup = Some(Popup::Stop(0))
            }
            Some(_) => match crate::status::queued_for_stop(repo) {
                Some(0) => {
                    self.popup = None;
                    self.stop();
                }
                Some(queued) => self.popup = Some(Popup::StopQueued { queued, cursor: 0 }),
                None => self.popup = Some(Popup::Stop(0)),
            },
            None => self.overrides_then_start(repo, cwd),
        }
    }

    /// Stop the child, if one is still up — the stop popup's answer either
    /// way, the queued stop popup's first, and `enter`'s own when no step is
    /// running and nothing is queued. A child that exited while the popup
    /// was open has already been reaped, and its own popup replaced this
    /// one.
    fn stop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            child.stop(super::dispatcher::Asked::Enter);
        }
    }

    /// `u` with no key-reading popup open: ask whichever dispatcher holds the
    /// lock to reload, and wait for its answer. The key loop runs this under
    /// the loading spool, which is all that shows the wait.
    ///
    /// A press while a request from this tab is still waiting writes no
    /// second request and goes back to waiting on the first. With no
    /// dispatcher up, where the key line does not offer it, it does nothing:
    /// a request then would sit unread until the next run. The key loop asks this only
    /// while the frame on screen offers the pair at all — see
    /// `crate::status::Board::offers_update`.
    fn update(&mut self, repo: &Repo) {
        self.ask_reload(repo);
        self.wait_for_reload(repo, crate::platform::stop::asked);
    }

    /// Write the reload request [`DispatchTab::update`] waits on, or open
    /// the notice saying why none was written. A request written closes
    /// whatever keyless popup was up, `Starting` or an earlier `Loaded`, so
    /// any popup up once the wait ends is what the wait came to.
    fn ask_reload(&mut self, repo: &Repo) {
        if self.asked.is_some() {
            return;
        }
        let holder = match crate::lock::Lock::holder(&repo.lock_file()) {
            Ok(Some(holder)) => holder,
            Ok(None) => return,
            Err(err) => {
                self.popup = Some(update_notice(&format!(
                    "{err:#}, so no reload was asked for. press u again once the lock \
                     can be read."
                )));
                return;
            }
        };
        match crate::reload::request(repo) {
            Ok(id) => {
                self.asked = Some(Asked { id, holder });
                self.popup = None;
            }
            Err(err) => {
                self.popup = Some(update_notice(&format!(
                    "{err:#}, so no reload was asked for. make the project home writable, \
                     then press u again."
                )))
            }
        }
    }

    /// Reap every [`RELOAD_LOOK`] until the request is settled, so the
    /// answer opens as soon as it lands rather than on the next idle tick.
    ///
    /// Also stops once a popup that reads keys is up with the request still
    /// waiting — the exit popup of a child that was not the dispatcher
    /// asked — since [`DispatchTab::settle`] leaves the request alone until
    /// that popup is answered, and the spool would otherwise turn over a
    /// question nobody can see. And it stops once `stopped` says a `ctrl-c`
    /// was caught, so the key loop quits as it does from any other wait and
    /// the terminal is given back. Passed in so a test can stand in for a
    /// `ctrl-c` without setting the process-wide flag every other test
    /// reads.
    fn wait_for_reload(&mut self, repo: &Repo, stopped: impl Fn() -> bool) {
        loop {
            self.reap(repo);
            if self.asked.is_none()
                || self.popup.as_ref().is_some_and(Popup::reads_keys)
                || stopped()
            {
                return;
            }
            std::thread::sleep(RELOAD_LOOK);
        }
    }

    /// Start `Loaded`'s second from now. The answer is stamped when it lands,
    /// under the spool, and a spool that had shown stays up for its hold
    /// after that: timed from the landing, the popup would lose that much of
    /// its second.
    fn loaded_from_now(&mut self) {
        if let Some(Popup::Loaded(since)) = &mut self.popup {
            *since = Instant::now();
        }
    }

    fn overrides_then_start(&mut self, repo: &Repo, cwd: &Path) {
        match crate::commands::overrides_popup(repo) {
            Ok(Some(gate)) => self.popup = Some(Popup::Overrides(gate)),
            Ok(None) => self.warnings_then_start(repo, cwd),
            Err(err) => {
                self.popup = Some(Popup::Ended(super::dispatcher::popup(
                    false,
                    &format!("{err:#}"),
                )))
            }
        }
    }

    /// The warnings gate, then a start. The gate checks the pipelines as they
    /// are on disk now, not the copy the screen took at startup: that copy
    /// would pair a pipeline deleted since with the prompt files it no
    /// longer has, and report each of them missing. Pipelines that do not
    /// load stop here with the load error, the way a failed overrides check
    /// does, since the child started next would refuse them too. The load is
    /// quiet because an override it skips would be printed onto the screen
    /// itself, between two frames, and painted over.
    fn warnings_then_start(&mut self, repo: &Repo, cwd: &Path) {
        let pipelines = match Pipelines::load_quietly(&repo.root, &repo.config) {
            Ok(pipelines) => pipelines,
            Err(err) => {
                self.popup = Some(Popup::Ended(super::dispatcher::popup(
                    false,
                    &format!("{err:#}"),
                )));
                return;
            }
        };
        match crate::commands::warnings_popup(repo, &pipelines) {
            Some(gate) => self.popup = Some(Popup::Warnings(gate)),
            None => self.start(repo, cwd),
        }
    }

    fn start(&mut self, repo: &Repo, cwd: &Path) {
        let since = std::time::SystemTime::now();
        self.started(
            super::dispatcher::Dispatcher::start(cwd, crate::problem_log::path(repo)),
            since,
        );
    }

    /// What [`DispatchTab::start`] got back from starting the child at
    /// `since`: the child and `Starting` over the board — the popup is up on
    /// the very frame after the keypress, before the child has done
    /// anything — or the popup saying why it did not start. Apart from
    /// `start` so a test can hand it a stand-in child.
    fn started(
        &mut self,
        child: Result<super::dispatcher::Dispatcher>,
        since: std::time::SystemTime,
    ) {
        match child {
            Ok(child) => {
                self.child = Some(child);
                self.popup = Some(Popup::Starting {
                    panel: starting_panel(),
                    since,
                });
            }
            Err(err) => {
                self.popup = Some(Popup::Ended(super::dispatcher::popup(
                    false,
                    &format!("{err:#}"),
                )))
            }
        }
    }

    /// Whether [`DispatchTab::answer`] does work on `key`: `enter` on a
    /// gate or a stop popup, which goes on to the next gate, starts, stops
    /// or interrupts. `enter` on a notice only closes it.
    fn answer_works(&self, key: Key) -> bool {
        key == Key::Enter
            && matches!(
                self.popup,
                Some(
                    Popup::Overrides(_)
                        | Popup::Warnings(_)
                        | Popup::Stop(_)
                        | Popup::StopQueued { .. }
                )
            )
    }

    /// A key read while a popup is open. On a gate and on the stop popup
    /// the arrows move the cursor between its answers. `enter` on a gate's
    /// first answer goes on to the next gate, or starts; on its second it
    /// first hides the gate until what it names changes, then goes on the
    /// same way; `esc` backs out having started nothing. On the stop popup,
    /// `enter` on the first answer stops the child and leaves every running
    /// step to finish, on the second it interrupts them first, and `esc`
    /// leaves the dispatcher running. On the queued stop popup, `enter` on
    /// the first answer stops the child, and on the second, like `esc`, it
    /// leaves the dispatcher running. Every other key is ignored.
    fn answer(&mut self, repo: &Repo, pipelines: &Pipelines, cwd: &Path, key: Key) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        match (popup, key) {
            (Popup::Overrides(gate), Key::Enter) => {
                // Best-effort: an acknowledgement that could not be written
                // only means the gate asks again next time.
                if gate.hides() {
                    let _ = gate.hide(repo);
                }
                self.warnings_then_start(repo, cwd);
            }
            (Popup::Warnings(gate), Key::Enter) => {
                if gate.hides() {
                    let _ = gate.hide(repo);
                }
                self.start(repo, cwd);
            }
            // `let running steps finish`, the first of `STOP_ANSWERS`.
            (Popup::Stop(0), Key::Enter) => self.stop(),
            // `interrupt them now`. Stopped whatever came of the interrupt:
            // stopping is what the person asked for. A failure is said once
            // it is.
            (Popup::Stop(_), Key::Enter) => {
                let interrupted = crate::status::interrupt_for_stop(repo, pipelines);
                self.stop();
                if let Err(err) = interrupted {
                    self.popup = Some(Popup::Ended(super::notice(
                        "stop dispatching",
                        &format!("not every running step could be interrupted: {err:#}"),
                        &super::confirm(),
                        super::NOTICE_WRAP,
                    )));
                }
            }
            // `stop dispatching`, the first of `STOP_QUEUED_ANSWERS`.
            (Popup::StopQueued { cursor: 0, .. }, Key::Enter) => self.stop(),
            // `keep it running` closes the popup the way `esc` does.
            (
                Popup::Overrides(_)
                | Popup::Warnings(_)
                | Popup::Stop(_)
                | Popup::StopQueued { .. },
                Key::Esc,
            )
            | (Popup::StopQueued { .. } | Popup::Ended(_), Key::Enter) => {}
            (Popup::Overrides(mut gate), key) => {
                gate.move_cursor(key);
                self.popup = Some(Popup::Overrides(gate));
            }
            (Popup::Warnings(mut gate), key) => {
                gate.move_cursor(key);
                self.popup = Some(Popup::Warnings(gate));
            }
            (Popup::Stop(cursor), key) => {
                let answers = super::dispatcher::STOP_ANSWERS.len();
                self.popup = Some(Popup::Stop(super::move_cursor(cursor, answers, key)));
            }
            (Popup::StopQueued { queued, cursor }, key) => {
                let answers = super::dispatcher::STOP_QUEUED_ANSWERS.len();
                self.popup = Some(Popup::StopQueued {
                    queued,
                    cursor: super::move_cursor(cursor, answers, key),
                });
            }
            (popup, _) => self.popup = Some(popup),
        }
    }
}

/// The dispatch tab: the board, drawn from the task files, the lane list and
/// the ledger exactly as `spoolway dispatch` draws it, with the board's own
/// keys. `enter` starts dispatching — a `spoolway dispatch` child, see
/// [`super::dispatcher`] — and `enter` again stops it, asking how first when
/// a step is running, and whether to when tasks are queued. `u` asks the
/// dispatcher holding the lock, whichever started it, to reload. The board is
/// drawn from what that child writes; this tab runs no pass itself. Redrawn
/// every [`crate::status::POLL`] while no key is typed, the same wait the
/// board keeps under a dispatcher, and that redraw is also where a child that
/// has exited is noticed.
///
/// `writer` pushes this past clippy's default argument count, but every
/// argument here is a distinct piece of the tab's own state — see
/// `status::mod`'s own `too_many_arguments` allow for the same reasoning.
#[allow(clippy::too_many_arguments)]
fn dispatch_tab(
    repo: &Repo,
    pipelines: &Pipelines,
    cwd: &Path,
    board: &mut crate::status::Board,
    tab: &mut DispatchTab,
    writer: &mut crate::screen::frame_writer::FrameWriter,
    input: &mut impl PollableRead,
    out: &mut (impl Write + Send),
) -> Result<Leave> {
    // The first frame each time the tab is entered draws the board's last
    // reading at once and asks the reader for a fresh one, which is drawn
    // when it lands. Only the board's very first entry reads before it
    // draws, since there is no last reading yet — see
    // `status::Board::hosted_frame`. Every frame after it, for a key or an
    // idle tick, is drawn from the board's last reading and only asks the
    // reader for another — see `status::Reader`.
    let mut entered = true;
    loop {
        tab.reap(repo);
        if entered {
            entered = false;
            draw_board(
                repo,
                pipelines,
                board,
                tab,
                crate::screen::pane_size(),
                writer,
                out,
            );
        } else {
            board.wake_reader();
            draw_board_from_memory(
                repo,
                pipelines,
                board,
                tab,
                crate::screen::pane_size(),
                writer,
                out,
            );
        }
        let ticked = std::cell::Cell::new(Instant::now());
        // When the open popup closes itself, if it does: the wait ends there
        // too, or a popup meant to show for a second would stay up until the
        // tick after.
        let closes = Cell::new(tab.popup.as_ref().and_then(Popup::closes_at));
        let landed = board.landed_signal();
        let Some(key) = wait_key_woken(
            input,
            landed.as_deref(),
            || {
                let tick = crate::status::POLL.saturating_sub(ticked.get().elapsed());
                match closes.get() {
                    Some(at) => tick.min(at.saturating_duration_since(Instant::now())),
                    None => tick,
                }
            },
            || {
                if ticked.get().elapsed() >= crate::status::POLL {
                    // The idle tick, once a [`crate::status::POLL`] as it
                    // always was: notice a dispatcher child that ended, ask
                    // for a reading, and redraw, so a resize alone still
                    // repaints.
                    ticked.set(Instant::now());
                    tab.reap(repo);
                    board.wake_reader();
                } else if closes.get().is_some_and(|at| Instant::now() >= at) {
                    tab.reap(repo);
                } else if !board.reading_landed() {
                    return;
                }
                // Read again after every reap, which may have closed the
                // popup or opened another: a deadline left behind would end
                // every wait at once from then on.
                closes.set(tab.popup.as_ref().and_then(Popup::closes_at));
                draw_board_from_memory(
                    repo,
                    pipelines,
                    board,
                    tab,
                    crate::screen::pane_size(),
                    writer,
                    out,
                )
            },
        ) else {
            return Ok(Leave::Quit);
        };
        // The board's own panel is drawn over the tab's popup — see
        // `Board::hosted_frame` — so it answers first. A child that exits
        // while a pause panel is open waits its turn rather than taking
        // keys meant for the panel on screen. A popup that reads no key —
        // `Starting` — leaves every key to the board and the shell below.
        if board.at_rest() && tab.popup.as_ref().is_some_and(Popup::reads_keys) {
            // `enter` on a gate runs the checks after it, or starts, and on
            // the stop popup it may interrupt every running step first, so
            // it goes under the loading spool. The arrows only move the
            // popup's cursor, and `esc` only closes it.
            match tab.answer_works(key) {
                true => super::spool::under_spool(writer, out, input, || {
                    tab.answer(repo, pipelines, cwd, key)
                }),
                false => tab.answer(repo, pipelines, cwd, key),
            }
            continue;
        }
        if board.at_rest() {
            if let Some(leave) = leave_on(key) {
                return Ok(leave);
            }
            // Under the loading spool: the start gates load the pipelines
            // and run doctor's checks, and a stop asks what is running. The
            // spool is down before the loop draws whatever popup this
            // opened, `Starting` among them.
            if key == Key::Enter {
                super::spool::under_spool(writer, out, input, || tab.enter(repo, pipelines, cwd));
                continue;
            }
            // Only while the frame on screen offers it: with nothing a
            // reload would load the pair is not drawn, and a press then
            // writes no request and opens no popup. Under the loading spool,
            // which turns until the dispatcher answers; whatever the answer
            // opens is drawn once the spool is down.
            if key == Key::Char('u') {
                if board.offers_update() {
                    super::spool::under_spool(writer, out, input, || tab.update(repo));
                    tab.loaded_from_now();
                }
                continue;
            }
        }
        // Best-effort, the same as the dispatch loop's own `on_key`: a key
        // that failed against a queue being rewritten under it is lost, not a
        // reason to close the screen. It is written to the problem log, so a
        // key that does nothing leaves a line saying why.
        if let Err(err) = board.on_key_under_spool(repo, pipelines, key, writer, out, input) {
            note_board_error(repo, Tab::Dispatch, "a key press failed", &err);
        }
    }
}

/// Wait for a key, calling `idle` on every [`crate::status::POLL`] slice with
/// nothing typed — the same shape as the queue screen's own `wait_for_key`,
/// and for the same reasons. `None` once the input runs out or a `ctrl-c` has
/// been caught.
///
/// Every tab waits through this or through a loop of the same shape, never a
/// bare [`read_key`]: [`crate::platform::stop::catch_interrupt`] installs its
/// handler with `SA_RESTART`, so a blocking read is never interrupted by a
/// `ctrl-c`. A tab blocked in one would swallow the first press, and the
/// second would kill the process with the terminal still raw — the default
/// action the handler hands back after one catch.
pub(crate) fn wait_key(input: &mut impl PollableRead, idle: impl FnMut()) -> Option<Key> {
    wait_key_woken(input, None, || crate::status::POLL, idle)
}

/// [`wait_key`], for a tab that also has a reading landing in the
/// background: it waits until a key is typed, `wake` is signalled, or `next`
/// says the tab's own tick is due, and calls `idle` after each of the last
/// two. Nothing runs in between, so an idle tab sleeps instead of looking
/// every few milliseconds for a reading that has not landed.
///
/// `next` is how long until the tab's own tick, so a signal that arrives
/// partway does not push the tick later. The tick stays the upper bound on
/// how long a landed reading can wait, should a signal be missed.
pub(crate) fn wait_key_woken(
    input: &mut impl PollableRead,
    wake: Option<&crate::screen::Wake>,
    mut next: impl FnMut() -> Duration,
    mut idle: impl FnMut(),
) -> Option<Key> {
    loop {
        if crate::platform::stop::asked() {
            return None;
        }
        if !cfg!(unix) || input.wait_pending(next(), wake) {
            return read_key(input);
        }
        idle();
    }
}

/// One board frame under the strip. A frame that fails to build — the queue
/// directory unreadable for an instant — leaves the last one on screen, the
/// same tolerance the dispatch loop's own `board.draw` gets.
///
/// `pane_size` is a parameter rather than read here off the real terminal —
/// see [`crate::screen::pane_size`] — so a test can hold the board's own
/// frame steady and vary only the pane size, to prove a resize alone still
/// forces the idle tab to repaint.
fn draw_board(
    repo: &Repo,
    pipelines: &Pipelines,
    board: &mut crate::status::Board,
    tab: &DispatchTab,
    pane_size: (usize, usize),
    writer: &mut crate::screen::frame_writer::FrameWriter,
    out: &mut impl Write,
) {
    if let Some(rows) = board_frame_rows(repo, pipelines, board, tab) {
        writer.write_frame(&rows, pane_size, out);
    }
}

/// The rows [`draw_board`] paints, split out so a test can play the very
/// same rows through today's frozen write and through
/// [`crate::screen::frame_writer`] and require the same picture. `None`
/// when the board's own frame fails to build — the queue directory
/// unreadable for an instant — leaving the last frame on screen, the same
/// tolerance the dispatch loop's own `board.draw` gets.
fn board_frame_rows(
    repo: &Repo,
    pipelines: &Pipelines,
    board: &mut crate::status::Board,
    tab: &DispatchTab,
) -> Option<Vec<String>> {
    let popup = tab.popup.as_ref().map(Popup::panel);
    let frame = board
        .hosted_frame(
            repo,
            pipelines,
            tab.dispatching(),
            popup.as_deref(),
            tab.takes_enter(),
        )
        .ok()?;
    let mut rows = strip_over(board, popup.as_deref());
    rows.extend(frame.lines().map(str::to_string));
    Some(rows)
}

/// [`strip`], drawn dim while a panel is open on the board below it — see
/// [`crate::status::Board::panel_over`], the same rule the board dims its
/// own rows by, and [`crate::screen::dim`].
fn strip_over(board: &crate::status::Board, popup: Option<&[String]>) -> Vec<String> {
    let mut rows = strip();
    if board.panel_over(popup).is_some() {
        crate::screen::dim(&mut rows);
    }
    rows
}

/// [`draw_board`], drawn from the board's last reading instead of waiting
/// for a new one — see [`crate::status::Board::hosted_frame_from_memory`].
/// What every key and idle tick on the dispatch tab draws, so none of them
/// starts a process or reads a task file on this thread.
fn draw_board_from_memory(
    repo: &Repo,
    pipelines: &Pipelines,
    board: &mut crate::status::Board,
    tab: &DispatchTab,
    pane_size: (usize, usize),
    writer: &mut crate::screen::frame_writer::FrameWriter,
    out: &mut impl Write,
) {
    let popup = tab.popup.as_ref().map(Popup::panel);
    let frame = board.hosted_frame_from_memory(
        repo,
        pipelines,
        tab.dispatching(),
        popup.as_deref(),
        tab.takes_enter(),
    );
    let mut rows = strip_over(board, popup.as_deref());
    rows.extend(frame.lines().map(str::to_string));
    writer.write_frame(&rows, pane_size, out);
}

/// A tab that has nothing to draw but a message — a ledger eval could not
/// read — held on screen under the strip until a key moves on. Every key but
/// a tab's digit and `q` is ignored: there is nothing else here to act on.
pub(crate) fn message_tab(
    message: &str,
    input: &mut impl PollableRead,
    out: &mut impl Write,
) -> Leave {
    // A writer of its own: this is a fresh visit to a screen that has
    // nothing but this one message to show, not a continuation of whatever
    // `eval`'s own writer last painted before handing off here.
    let mut writer = crate::screen::frame_writer::FrameWriter::new();
    message_frame(message, &mut writer, out);
    loop {
        let Some(key) = wait_key(input, || {}) else {
            return Leave::Quit;
        };
        if let Some(leave) = leave_on(key) {
            return leave;
        }
    }
}

/// [`message_tab`]'s one frame, on its own: eval draws it from inside a
/// `wait_key` idle callback, where a load that failed on its thread is
/// noticed, and that callback cannot also take the keys.
pub(crate) fn message_frame(
    message: &str,
    writer: &mut crate::screen::frame_writer::FrameWriter,
    out: &mut impl Write,
) {
    writer.write_frame(
        &message_frame_rows(message),
        crate::screen::pane_size(),
        out,
    );
}

/// The rows [`message_frame`] paints, split out for the same reason as
/// [`board_frame_rows`]: a test needs them on their own to prove the shared
/// writer paints this frame exactly as today's frozen write did.
fn message_frame_rows(message: &str) -> Vec<String> {
    let mut rows = strip();
    rows.push(format!(" {message}"));
    rows.push(String::new());
    rows.extend(super::key_rows(&super::key_hint(&[("q", "quit")])));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::corner::{BOTTOM_LEFT, BOTTOM_RIGHT, TOP_LEFT, TOP_RIGHT};

    /// A live `dispatch.pid` — a dispatcher started from the CLI — refuses
    /// bare `spoolway` exactly as a second screen would. Against
    /// [`crate::commands::already_running`] itself, the one check `run`
    /// shares with `commands::dispatch` rather than a copy of its own — see
    /// that call site's own comment.
    #[test]
    fn a_live_dispatcher_lock_refuses_the_screen() {
        let (repo, _root_guard) =
            crate::status::testutil::fixture("shell-already-running-dispatch");
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), false, None).unwrap();
        assert!(crate::commands::already_running(&repo, false).unwrap());
    }

    /// A live `spoolway.pid` — another screen already open in this project
    /// — refuses too.
    #[test]
    fn a_live_screen_lock_refuses_a_second_screen() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-already-running-screen");
        let _lock = crate::lock::Lock::acquire(&repo.screen_lock_file(), false, None).unwrap();
        assert!(crate::commands::already_running(&repo, false).unwrap());
    }

    /// Neither lock naming a live process — the ordinary case — lets the
    /// screen open.
    #[test]
    fn no_live_lock_lets_the_screen_open() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-already-running-clear");
        assert!(!crate::commands::already_running(&repo, false).unwrap());
    }

    // The strip drawn to 106 columns, the drawing area of a 108-column
    // terminal: every tab after its digit, eight columns apart and centred,
    // with no arrow at either end. The codes take no column, so they are
    // taken out before the columns are read.
    #[test]
    fn the_strip_numbers_every_tab_where_the_mockup_draws_it() {
        for tab in TABS {
            assert_eq!(
                plain(&strip_line(tab, &TABS, 106)),
                "          [1] DISPATCH        [2] QUEUE        [3] ROUTINES        \
                 [4] OVERRIDES        [5] EVAL"
            );
        }
    }

    // A home-mode project's strip has no overrides tab, so eval is `4`.
    #[test]
    fn the_home_mode_strip_numbers_eval_four() {
        for tab in HOME_TABS {
            assert_eq!(
                plain(&strip_line(tab, &HOME_TABS, 106)),
                "                    [1] DISPATCH        [2] QUEUE        \
                 [3] ROUTINES        [4] EVAL"
            );
        }
    }

    // The open tab is the one label at normal brightness. Each dimmed label
    // ends on `22` and the bold again, never on a reset or a bare `22`,
    // which clear the bold of every label after it on most terminals.
    #[test]
    fn the_open_tab_is_lit_and_every_other_label_is_dim_and_still_bold() {
        let dim = |label: &str| format!("\x1b[2m{label}\x1b[22m\x1b[1m");
        let gap = LABEL_GAP;
        let line = strip_line(Tab::Queue, &TABS, 106);
        assert_eq!(
            line,
            format!(
                "\x1b[1m{}{}{gap}[2] QUEUE{gap}{}{gap}{}{gap}{}\x1b[0m",
                " ".repeat(10),
                dim("[1] DISPATCH"),
                dim("[3] ROUTINES"),
                dim("[4] OVERRIDES"),
                dim("[5] EVAL"),
            )
        );
        let line = strip_line(Tab::Eval, &HOME_TABS, 106);
        assert_eq!(
            line,
            format!(
                "\x1b[1m{}{}{gap}{}{gap}{}{gap}[4] EVAL\x1b[0m",
                " ".repeat(20),
                dim("[1] DISPATCH"),
                dim("[2] QUEUE"),
                dim("[3] ROUTINES"),
            )
        );
    }

    // The test helper that names a frame by its lit tab reads the codes, so
    // a strip they were taken out of, or one dimmed whole behind a popup,
    // names no tab rather than the first.
    #[test]
    fn lit_tab_names_the_lit_label_and_no_tab_on_a_plain_strip() {
        let line = strip_line(Tab::Overrides, &TABS, 106);
        assert_eq!(lit_tab(&line), Some("OVERRIDES"));
        assert_eq!(lit_tab(&plain(&line)), None);
        let mut dimmed = vec![line.clone()];
        crate::screen::dim(&mut dimmed);
        assert_eq!(lit_tab(&dimmed[0]), None);
        assert_eq!(lit_tab("│   dispatch   │"), None);
    }

    // The open tab is named from whichever strip row holds it: the second
    // row of a 58-column strip, and a lone label cut at a 10-column area's
    // edge. A frame whose strip lost its codes names no tab, and neither
    // does a frame with no blank row on top, which has no strip.
    #[test]
    fn a_test_names_the_open_tab_on_any_row_of_the_strip() {
        let frame = |open: Tab, width: usize| -> Vec<String> {
            let mut lines = vec![String::new()];
            lines.extend(strip_lines(open, &TABS, width));
            lines.push(String::new());
            lines.push(" ╭─ body ─╮".to_string());
            lines
        };
        let shown = |lines: &[String]| crate::screen::shown_screen(lines, "none");
        assert_eq!(shown(&frame(Tab::Eval, 58)), "eval tab");
        assert_eq!(shown(&frame(Tab::Overrides, 58)), "overrides tab");
        assert_eq!(shown(&frame(Tab::Dispatch, 58)), "dispatch tab");
        assert_eq!(shown(&frame(Tab::Overrides, 10)), "overrides tab");
        assert_eq!(shown(&frame(Tab::Eval, 10)), "eval tab");
        let plain_frame: Vec<String> = frame(Tab::Eval, 58).iter().map(|l| plain(l)).collect();
        assert_eq!(shown(&plain_frame), "none tab");
        assert_eq!(shown(&frame(Tab::Eval, 58)[1..]), "none tab");
    }

    // The same through real host frames, which the frame writer opens with
    // its one-column indent ahead of the strip's bold: at 60 columns the
    // overrides label sits on the strip's second row, and the walk still
    // names the tab it reached rather than its fallback. The eval tab is
    // left out: a load running past the spool's delay turns the spool over
    // it, which dims the strip whole — see [`crate::screen::dim`] — so the
    // frame that reaches it may light no tab. The test above reads the eval
    // label at the end of a second row.
    #[test]
    fn a_walk_names_the_tab_a_narrow_host_frame_shows() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-walk-narrow-strip");
        let _terminal = crate::screen::test_terminal((60, 30));
        let frames = drive_coloured_frames(&repo, "4");
        let tabs: Vec<String> = crate::screen::walk_screens("none", &frames)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(tabs, ["queue tab", "overrides tab"]);
    }

    /// The strip drawn as [`strip_lines`] draws it at a width wide enough
    /// for one row, for a test that reads that one row.
    fn strip_line(open: Tab, tabs: &[Tab], width: usize) -> String {
        let rows = strip_lines(open, tabs, width);
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows.into_iter().next().unwrap()
    }

    // An 86-column drawing area is the narrowest that holds every label on
    // one row at the eight-column gap, drawn as it is at 106. One column
    // less narrows the gap to four, never to anything between.
    #[test]
    fn the_gap_stays_eight_columns_while_one_row_still_fits_at_it() {
        assert_eq!(
            plain(&strip_line(Tab::Queue, &TABS, 86)),
            "[1] DISPATCH        [2] QUEUE        [3] ROUTINES        \
             [4] OVERRIDES        [5] EVAL"
        );
        assert_eq!(
            plain(&strip_line(Tab::Queue, &TABS, 85)),
            "       [1] DISPATCH    [2] QUEUE    [3] ROUTINES    \
             [4] OVERRIDES    [5] EVAL"
        );
    }

    // An 80-column terminal's 78-column area: one row at a four-column gap,
    // centred, where an eight-column gap once wrapped `[5] EVAL` in two.
    #[test]
    fn an_eighty_column_terminal_draws_one_row_at_a_four_column_gap() {
        assert_eq!(
            plain(&strip_line(Tab::Queue, &TABS, 78)),
            "    [1] DISPATCH    [2] QUEUE    [3] ROUTINES    \
             [4] OVERRIDES    [5] EVAL"
        );
    }

    // A 60-column terminal's 58-column area: three labels then two, the
    // widest row centred and the second starting in the same column.
    #[test]
    fn a_sixty_column_terminal_draws_three_labels_over_two() {
        let rows: Vec<String> = strip_lines(Tab::Queue, &TABS, 58)
            .iter()
            .map(|row| plain(row))
            .collect();
        assert_eq!(
            rows,
            [
                "        [1] DISPATCH    [2] QUEUE    [3] ROUTINES",
                "        [4] OVERRIDES    [5] EVAL",
            ]
        );
    }

    // The labels split as evenly as the fewest fitting rows allow, in tab
    // order, earlier rows taking the extra label: four home-mode tabs go two
    // and two, five repo-mode tabs two, two and one once two rows no longer
    // fit, and one label to a row once two side by side do not.
    #[test]
    fn the_labels_split_evenly_with_earlier_rows_taking_the_extra_one() {
        let rows = |tabs: &[Tab], width| -> Vec<String> {
            strip_lines(Tab::Queue, tabs, width)
                .iter()
                .map(|row| plain(row).trim_end().to_string())
                .collect()
        };
        assert_eq!(
            rows(&HOME_TABS, 52),
            ["[1] DISPATCH    [2] QUEUE", "[3] ROUTINES    [4] EVAL",]
                .map(|row| format!("{}{row}", " ".repeat(13)))
        );
        assert_eq!(
            rows(&TABS, 30),
            [
                "[1] DISPATCH    [2] QUEUE",
                "[3] ROUTINES    [4] OVERRIDES",
                "[5] EVAL",
            ]
        );
        assert_eq!(
            rows(&TABS, 20),
            [
                "[1] DISPATCH",
                "[2] QUEUE",
                "[3] ROUTINES",
                "[4] OVERRIDES",
                "[5] EVAL",
            ]
            .map(|row| format!("   {row}"))
        );
    }

    // A label wider than the area, on a row of its own, starts in the
    // area's first column and is cut at its last. Every row opens bold and
    // ends on a reset, so no dim or bold reaches the row under it — the cut
    // row too, whose own reset the cut took.
    #[test]
    fn a_label_wider_than_the_area_is_cut_and_every_row_closes_its_codes() {
        use crate::status::{BOLD, RESET};
        for open in [Tab::Overrides, Tab::Queue] {
            let rows = strip_lines(open, &TABS, 10);
            assert_eq!(
                rows.iter().map(|row| plain(row)).collect::<Vec<_>>(),
                [
                    "[1] DISPAT",
                    "[2] QUEUE",
                    "[3] ROUTIN",
                    "[4] OVERRI",
                    "[5] EVAL",
                ]
            );
            for row in &rows {
                assert!(row.starts_with(BOLD), "{row:?}");
                assert!(row.ends_with(RESET), "{row:?}");
            }
        }
        for row in strip_lines(Tab::Queue, &TABS, 58) {
            assert!(row.starts_with(BOLD), "{row:?}");
            assert!(row.ends_with(RESET), "{row:?}");
        }
    }

    // `strip_rows` counts what `strip` draws at every width the terminal
    // can take, in both modes: a blank row above, the strip's own rows and
    // a blank row under them, and never a blank row between its own rows.
    #[test]
    fn strip_rows_is_the_length_of_the_strip_at_every_width() {
        for tab in [Tab::Queue, Tab::Eval] {
            let _hosting = Hosting::open(tab);
            for width in 3..=120 {
                let _terminal = crate::screen::test_terminal((width, 30));
                let strip = strip();
                assert_eq!(strip_rows(), strip.len(), "{width} columns");
                assert_eq!(strip[0], "", "{width} columns");
                assert_eq!(strip[strip.len() - 1], "", "{width} columns");
                assert!(
                    strip[1..strip.len() - 1]
                        .iter()
                        .all(|row| !plain(row).trim().is_empty()),
                    "{width} columns: {strip:?}"
                );
            }
        }
        let _hosting = Hosting::open(Tab::Queue);
        let _terminal = crate::screen::test_terminal((60, 30));
        assert_eq!(strip_rows(), 4);
    }

    // Each digit opens the tab the strip numbers with it, and a digit with
    // no tab — `0`, `6`, and `5` on a home-mode strip — opens nothing. Nor
    // does the open tab's own digit, which would only build it afresh.
    #[test]
    fn each_digit_opens_the_tab_the_strip_numbers_with_it() {
        let hosting = Hosting::open(Tab::Queue);
        let opens = |digit| leave_on(Key::Char(digit));
        assert_eq!(opens('1'), Some(Leave::Open(Tab::Dispatch)));
        assert_eq!(opens('2'), None);
        assert_eq!(opens('3'), Some(Leave::Open(Tab::Routines)));
        assert_eq!(opens('4'), Some(Leave::Open(Tab::Overrides)));
        assert_eq!(opens('5'), Some(Leave::Open(Tab::Eval)));
        assert_eq!(opens('0'), None);
        assert_eq!(opens('6'), None);
        drop(hosting);
        let _hosting = Hosting::open(Tab::Dispatch);
        assert_eq!(opens('1'), None);
        assert_eq!(opens('2'), Some(Leave::Open(Tab::Queue)));
    }

    #[test]
    fn on_a_home_mode_strip_four_opens_eval_and_five_nothing() {
        let hosting = Hosting::open_in(Tab::Queue, &HOME_TABS, None);
        let opens = |digit| leave_on(Key::Char(digit));
        assert_eq!(opens('1'), Some(Leave::Open(Tab::Dispatch)));
        assert_eq!(opens('2'), None);
        assert_eq!(opens('3'), Some(Leave::Open(Tab::Routines)));
        assert_eq!(opens('4'), Some(Leave::Open(Tab::Eval)));
        assert_eq!(opens('5'), None);
        drop(hosting);
        let _hosting = Hosting::open_in(Tab::Eval, &HOME_TABS, None);
        assert_eq!(opens('2'), Some(Leave::Open(Tab::Queue)));
        assert_eq!(opens('4'), None);
    }

    // A project is in home mode when its home sits in a workspace's
    // `dispatchers` folder, and only then is overrides left off its strip.
    #[test]
    fn only_a_home_mode_project_leaves_overrides_off_its_strip() {
        let (mut repo, _root_guard) = crate::status::testutil::fixture("shell-tabs-for");
        assert_eq!(tabs_for(&repo), &TABS[..]);
        repo.home = repo.root.join("workspace/dispatchers/shop");
        assert_eq!(tabs_for(&repo), &HOME_TABS[..]);
    }

    // The whole walk on a home-mode project: the strip draws four tabs, `4`
    // opens eval, and `5` after it opens nothing.
    #[test]
    fn host_on_a_home_mode_project_draws_no_overrides_tab() {
        let (mut repo, _root_guard) = crate::status::testutil::fixture("shell-host-home-mode");
        repo.home = repo.root.join("workspace/dispatchers/shop");
        let frames = drive_host(&repo, "45");
        for frame in &frames {
            assert!(!frame.contains("OVERRIDES"), "{frame}");
        }
        let last = frames.last().unwrap();
        assert!(last.contains("[3] ROUTINES        [4] EVAL"), "{last}");
        assert!(
            last.contains(&format!("{TOP_LEFT}─ [eval]   directories   trials ")),
            "{last}"
        );
    }

    /// Drive [`host`] over `input`, handing back every frame it drew, colour
    /// codes taken out.
    ///
    /// No case here may press `enter` on the dispatch tab with no gate to
    /// ask: that starts a child from `current_exe`, which under `cargo test`
    /// is the test binary itself. The e2e suite `screen` covers the start.
    fn drive_host(repo: &Repo, input: &str) -> Vec<String> {
        drive_frames(repo, input)
    }

    // The e2e suite's own gesture, at unit level: the screen opens on the
    // dispatch tab under the strip, with no dispatcher behind it, offering
    // `enter` to start one. `2` reaches the queue tab, and neither arrow
    // leaves the opening tab. The queue is empty, so `enter` and `q` are the
    // only keys on the line.
    #[test]
    fn host_opens_on_the_dispatch_tab_and_two_reaches_the_queue() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-open");
        let frames = drive_from_start(&repo, "");
        let first = &frames[0];
        assert!(
            first.contains(
                "[1] DISPATCH        [2] QUEUE        [3] ROUTINES        \
                 [4] OVERRIDES        [5] EVAL"
            ),
            "{first}"
        );
        assert!(!first.contains('←') && !first.contains('→'), "{first}");
        assert!(first.contains("dispatcher stopped"), "{first}");
        assert!(
            !first.contains("─ dispatch"),
            "the box has no title: {first}"
        );
        // Either title the queue tab draws, whichever of its panes has focus.
        assert!(
            !["─ groups", "─ [groups]"].iter().any(|t| first.contains(t)),
            "{first}"
        );
        assert!(first.contains("nothing queued"), "{first}");
        assert!(
            first.contains("\n  [enter] start dispatching   [q] quit\n"),
            "{first}"
        );
        for arrows in ["\x1b[D", "\x1b[C", "\x1b[C\x1b[C"] {
            let frames = drive_from_start(&repo, arrows);
            let last = frames.last().unwrap();
            assert!(last.contains("dispatcher stopped"), "{arrows:?}: {last}");
        }
        let frames = drive_from_start(&repo, "2");
        let last = frames.last().unwrap();
        assert!(last.contains("─ [groups]"), "{last}");
    }

    /// A screen buffer that tells the sweep, on its first write, that a frame
    /// has been drawn.
    struct SignalOnWrite(Vec<u8>, Option<std::sync::mpsc::Sender<()>>);

    impl Write for SignalOnWrite {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if !buf.is_empty()
                && let Some(drawn) = self.1.take()
            {
                let _ = drawn.send(());
            }
            self.0.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    // The sweep a bare start runs in the background must not hold the first
    // frame back. This one blocks until the screen has written something and
    // reports whether it did. Run inline ahead of `host`, it gives up at its
    // ten-second deadline with no frame drawn, then `host` draws, and the
    // assertion fails.
    #[test]
    fn the_first_frame_is_drawn_while_the_sweep_is_still_running() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-sweep-order");
        let (drawn, frame_drawn) = std::sync::mpsc::channel();
        let (report, saw_frame) = std::sync::mpsc::channel();
        let _sweep = crate::retain::sweep_for_start(&repo, false, true, move |_| {
            let _ = report.send(frame_drawn.recv_timeout(Duration::from_secs(10)).is_ok());
        });
        let mut input = std::io::Cursor::new(Vec::new());
        let mut out = SignalOnWrite(Vec::new(), Some(drawn));
        host(
            &repo,
            &Pipelines::builtin_with_plain_descriptions(),
            &repo.root,
            &mut input,
            &mut out,
        )
        .unwrap();
        assert!(
            saw_frame.recv_timeout(Duration::from_secs(15)).unwrap(),
            "the sweep ran with no frame drawn yet"
        );
    }

    // A home-mode project draws four tabs and still opens on dispatch, the
    // first of them.
    #[test]
    fn host_on_a_home_mode_project_opens_on_dispatch() {
        let (mut repo, _root_guard) = crate::status::testutil::fixture("shell-host-home-open");
        repo.home = repo.root.join("workspace/dispatchers/shop");
        let frames = drive_from_start(&repo, "");
        let first = &frames[0];
        assert!(
            first.contains("[1] DISPATCH        [2] QUEUE        [3] ROUTINES        [4] EVAL"),
            "{first}"
        );
        assert!(first.contains("dispatcher stopped"), "{first}");
    }

    /// A script of keys that breaks the queue the first time the screen
    /// waits for one, so the first frame has drawn its rows and the key that
    /// follows meets a queue it cannot read.
    struct BreaksTheQueue {
        keys: std::io::Cursor<Vec<u8>>,
        queue: std::path::PathBuf,
        broken: std::cell::Cell<bool>,
    }

    impl std::io::Read for BreaksTheQueue {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.keys.read(buf)
        }
    }

    impl PollableRead for BreaksTheQueue {
        fn byte_pending(&self, timeout: Duration) -> bool {
            if !self.broken.replace(true) {
                // A file where the folder was: reading the queue now fails
                // with an error, not with an empty queue.
                std::fs::remove_dir_all(&self.queue).unwrap();
                std::fs::write(&self.queue, "not a folder").unwrap();
            }
            self.keys.byte_pending(timeout)
        }
    }

    /// The board drops an error its key handler returns, so a key that does
    /// nothing leaves no word on screen. It is written to the problem log as
    /// `board.error` instead, with the tab. Fails before the write: the
    /// error was dropped with `let _ =` and nothing was kept.
    #[test]
    fn a_key_the_board_could_not_handle_is_written_to_the_problem_log() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-key-error");
        crate::status::testutil::add(&repo, "t1", &[], Some("queued"));
        let mut input = BreaksTheQueue {
            keys: std::io::Cursor::new(b"o".to_vec()),
            queue: repo.queue_dir(),
            broken: std::cell::Cell::new(false),
        };
        let mut out = Vec::new();
        host(
            &repo,
            &Pipelines::builtin_with_plain_descriptions(),
            &repo.root,
            &mut input,
            &mut out,
        )
        .unwrap();

        let log = std::fs::read_to_string(crate::problem_log::path(&repo)).unwrap();
        let lines: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("  board.error  "))
            .collect();
        assert_eq!(lines.len(), 1, "{log}");
        assert!(lines[0].contains("tab=dispatch"), "{}", lines[0]);
        assert!(lines[0].contains("a key press failed"), "{}", lines[0]);
    }

    /// A tab that ends the screen with an error has that error written to the
    /// problem log as `board.error`, with the tab, because the board leaves
    /// its terminal before the error reaches stderr. Fails before the write:
    /// the error reached stderr only.
    #[test]
    fn a_tab_that_ends_the_screen_is_written_to_the_problem_log() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-tab-error");
        crate::status::testutil::add(&repo, "t1", &[], Some("queued"));
        let mut input = BreaksTheQueue {
            keys: std::io::Cursor::new(format!("{TO_QUEUE}j").into_bytes()),
            queue: repo.queue_dir(),
            broken: std::cell::Cell::new(false),
        };
        let mut out = Vec::new();
        let ended = host(
            &repo,
            &Pipelines::builtin_with_plain_descriptions(),
            &repo.root,
            &mut input,
            &mut out,
        );

        let log = std::fs::read_to_string(crate::problem_log::path(&repo)).unwrap_or_default();
        assert!(ended.is_err(), "the screen ended well: {log}");
        let lines: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("  board.error  "))
            .collect();
        assert_eq!(lines.len(), 1, "{log}");
        assert!(lines[0].contains("tab=queue"), "{}", lines[0]);
        assert!(
            lines[0].contains("the screen was closed by a tab"),
            "{}",
            lines[0]
        );
    }

    /// [`drive_host`] with the same queue-tab start, dropping the opening
    /// dispatch frame as [`drive_frames`] does. Keeps each frame's own bytes
    /// whole — colour codes, cursor moves and all — with its own start code
    /// put back on the front (`tab_frames` takes it off). A spool frame a
    /// slow switch turned is left out, as in [`drive_from_start`]; playing
    /// the rest into an emulator still paints what a terminal shows, since
    /// the next tab's first frame after a switch is always written whole.
    /// A frame's own bytes can never hold another frame's text — a fresh
    /// write replaces the whole picture — so a check for stale text has to
    /// read it off the *screen* an emulator paints these bytes onto instead,
    /// the same way a person watching a real terminal would see whatever a
    /// skipped write left behind.
    fn drive_host_raw_frames(repo: &Repo, input: &str) -> Vec<String> {
        let mut input = std::io::Cursor::new(format!("{TO_QUEUE}{input}").into_bytes());
        let mut out = Vec::new();
        host(
            repo,
            &Pipelines::builtin(),
            &repo.root,
            &mut input,
            &mut out,
        )
        .unwrap();
        let drawn = String::from_utf8(out).unwrap();
        let mut frames = crate::screen::spool::testutil::tab_frames(&drawn)
            .into_iter()
            .map(|body| format!("\x1b[?2026h\x1b[H{body}"))
            .collect::<Vec<_>>();
        assert!(
            frames[0].contains("dispatcher stopped"),
            "the frame dropped ahead of the queue tab is the dispatch tab's"
        );
        frames.split_off(1)
    }

    /// Round every tab both ways and require that, after each switch, no
    /// marker of the tab just left is still on the *screen* — not merely
    /// absent from the new frame's own bytes, which a fresh write never
    /// carries regardless. Every frame is played into one `vt100::Parser`
    /// kept across the whole walk, exactly as a real terminal accumulates
    /// what is actually written to it, and each check reads the emulator's
    /// own screen contents rather than the frame's raw bytes.
    ///
    /// This does not prove `host` needs its `forget` on tab entry: with one
    /// shared writer the last frame is always the previous tab's, whose
    /// strip marks a different tab, so no entry frame is ever skipped here
    /// and this test passes with that `forget` removed. The proof that
    /// `forget` is needed is `frame_writer::tab_switch_leaves_nothing_behind`.
    #[test]
    fn every_tab_forgets_the_last_one_going_round_and_back() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-tab-cycle");
        // Queue (where the driver starts) → Dispatch → Queue → Routines → Overrides → Eval →
        // Overrides → Routines → Queue → Dispatch → Queue: forward through
        // all five, then back through all five, both with a real switch
        // behind every digit.
        let frames = drive_host_raw_frames(&repo, "1234543212");
        const DISPATCH: &str = "dispatcher stopped";
        const QUEUE: &str = "─ [groups]";
        const ROUTINES: &str = "─ [routines] ─";
        // Its key line rather than its title: with no terminal to measure
        // the whole config list is drawn, and its top runs off the screen.
        // No other tab's key line names `[w] open workspace`.
        const OVERRIDES: &str = "[o] options   [w] open workspace   [q] quit";
        let eval: &str = &format!("{TOP_LEFT}─ [eval]   directories   trials ");
        let visited = [
            QUEUE, DISPATCH, QUEUE, ROUTINES, OVERRIDES, eval, OVERRIDES, ROUTINES, QUEUE,
            DISPATCH, QUEUE,
        ];
        assert_eq!(frames.len(), visited.len(), "{frames:?}");

        let (width, height) = crate::screen::pane_size();
        let mut parser = crate::screen::frame_writer::test_parser((width, height));
        for (i, marker) in visited.iter().enumerate() {
            parser.process(&crate::screen::frame_writer::as_terminal_would_receive(
                frames[i].as_bytes(),
            ));
            let screen = parser.screen().contents();
            assert!(
                screen.contains(marker),
                "frame {i} should show {marker:?} on the screen:\n{screen}"
            );
            if i > 0 && visited[i - 1] != *marker {
                assert!(
                    !screen.contains(visited[i - 1]),
                    "frame {i} still leaves the previous tab's {:?} on the screen:\n{screen}",
                    visited[i - 1]
                );
            }
        }
    }

    /// Every tab, drawn at a terminal size the test names, keeps the margin:
    /// nothing in column 0 or the terminal's last column on any row, and
    /// two blank rows under the key line. The board has a row, so its key
    /// line is the long one — wider than the area at 100 columns, like the
    /// queue's — and each must wrap inside the area with every extra row
    /// taken off the tab's body, or the frame runs past the bottom and the
    /// strip off the top.
    #[test]
    fn every_tab_keeps_a_column_each_side_and_two_blank_rows_under_its_keys() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-margin");
        crate::status::testutil::add(&repo, "wire", &[], None);
        let (width, height) = (100, 24);
        let _terminal = crate::screen::test_terminal((width, height));
        // Queue (where the driver starts) → Dispatch → Queue → Routines → Overrides → Eval.
        let frames = drive_host_raw_frames(&repo, "12345");
        let names = [
            "queue",
            "dispatch",
            "queue",
            "routines",
            "overrides",
            "eval",
        ];
        assert_eq!(frames.len(), names.len(), "{frames:?}");

        for (frame, name) in frames.iter().zip(names) {
            let mut parser = crate::screen::frame_writer::test_parser((width, height));
            parser.process(&crate::screen::frame_writer::as_terminal_would_receive(
                frame.as_bytes(),
            ));
            let screen = parser.screen();
            let shown = screen.contents();
            // The indent is a written space, which `vt100` counts as
            // contents, so a cell is filled only by something visible.
            let filled = |row: usize, col: usize| {
                screen
                    .cell(row as u16, col as u16)
                    .is_some_and(|cell| !cell.contents().trim().is_empty())
            };
            for row in 0..height {
                assert!(!filled(row, 0), "{name}: column 0 of row {row}:\n{shown}");
                assert!(
                    !filled(row, width - 1),
                    "{name}: the last column of row {row}:\n{shown}"
                );
            }
            let blank = |row: usize| (0..width).all(|col| !filled(row, col));
            assert!(
                blank(height - 1) && blank(height - 2),
                "{name}: the last two rows must be blank:\n{shown}"
            );
            assert!(
                screen
                    .contents_between(height as u16 - 3, 0, height as u16 - 3, width as u16)
                    .contains("[q] quit"),
                "{name}: the key line ends on the row above them:\n{shown}"
            );
            assert!(
                shown
                    .lines()
                    .nth(1)
                    .is_some_and(|line| line.contains("[1] DISPATCH")),
                "{name}: the strip is still on its own row:\n{shown}"
            );
        }
    }

    /// Every tab in a 71-column terminal, the widest where the strip takes
    /// two rows: both sit together under the blank top row with one blank
    /// row under them, and each tab takes the second off its body, so its
    /// key line still ends above the last two blank rows rather than one row
    /// lower. Not narrower: the eval tab's frame keeps a width of its own
    /// below which every row wraps, strip or no strip.
    #[test]
    fn every_tab_takes_a_two_row_strip_off_its_body() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-two-row-strip");
        crate::status::testutil::add(&repo, "wire", &[], None);
        let (width, height) = (71, 30);
        let _terminal = crate::screen::test_terminal((width, height));
        let frames = drive_host_raw_frames(&repo, "12345");
        assert_eq!(frames.len(), 6, "{frames:?}");

        for frame in &frames {
            let mut parser = crate::screen::frame_writer::test_parser((width, height));
            parser.process(&crate::screen::frame_writer::as_terminal_would_receive(
                frame.as_bytes(),
            ));
            let shown = parser.screen().contents();
            // `contents` leaves off the blank rows at the foot, so a row
            // past its last line reads as the blank row it is on screen.
            let rows: Vec<&str> = shown.split('\n').collect();
            let row = |at: usize| rows.get(at).map_or("", |row| row.trim_end());
            assert_eq!(row(0), "", "{shown}");
            assert_eq!(
                row(1),
                "               [1] DISPATCH    [2] QUEUE    [3] ROUTINES",
                "{shown}"
            );
            assert_eq!(
                row(2),
                "               [4] OVERRIDES    [5] EVAL",
                "{shown}"
            );
            assert_eq!(row(3), "", "{shown}");
            assert!(row(height - 3).contains("[q] quit"), "{shown}");
            assert_eq!(row(height - 2), "", "{shown}");
            assert_eq!(row(height - 1), "", "{shown}");
        }
    }

    /// Every tab of a project reading a `source` folder draws the row naming
    /// that folder straight under the strip, and takes it off its body: the
    /// key line still ends above the last two blank rows. [`strip_rows`]
    /// counts the row, so it is [`strip`]'s own length.
    #[test]
    fn every_tab_takes_the_setup_row_off_its_body_while_a_source_is_in_use() {
        let project = crate::repo::source_project("shell-host-setup-row");
        crate::platform::test_home::with_home(&project.home, || {
            let repo = Repo::discover(&project.work).unwrap();
            let setup = setup_row(&repo).expect("the project reads a source");
            assert_eq!(
                setup,
                format!(
                    "setup  {}",
                    crate::repo::shorten_home(
                        &project
                            .source
                            .canonicalize()
                            .unwrap()
                            .join(crate::config::STATE_DIR)
                    )
                )
            );
            {
                let _hosting = Hosting::open_in(Tab::Queue, &TABS, Some(setup.clone()));
                assert_eq!(strip_rows(), strip().len());
                assert_eq!(strip_rows(), 4);
            }
            let (width, height) = (100, 24);
            let _terminal = crate::screen::test_terminal((width, height));
            let frames = drive_host_raw_frames(&repo, "12345");
            assert_eq!(frames.len(), 6, "{frames:?}");
            for frame in &frames {
                let mut parser = crate::screen::frame_writer::test_parser((width, height));
                parser.process(&crate::screen::frame_writer::as_terminal_would_receive(
                    frame.as_bytes(),
                ));
                let shown = parser.screen().contents();
                let rows: Vec<&str> = shown.split('\n').collect();
                let row = |at: usize| rows.get(at).map_or("", |row| row.trim());
                assert!(row(1).starts_with("[1] DISPATCH"), "{shown}");
                assert_eq!(row(2), setup, "{shown}");
                assert_eq!(row(3), "", "{shown}");
                assert!(row(height - 3).contains("[q] quit"), "{shown}");
                assert_eq!(row(height - 2), "", "{shown}");
                assert_eq!(row(height - 1), "", "{shown}");
            }
        });
    }

    /// [`draw_board`] with a fresh board and dispatch tab over `repo`, and
    /// a fixed pane size so a test can hold it steady or change it on
    /// purpose rather than depending on whatever terminal `cargo test`
    /// happens to run under.
    fn draw_idle_board(
        repo: &Repo,
        pipelines: &Pipelines,
        board: &mut crate::status::Board,
        writer: &mut crate::screen::frame_writer::FrameWriter,
        pane_size: (usize, usize),
        out: &mut Vec<u8>,
    ) {
        draw_board(
            repo,
            pipelines,
            board,
            &DispatchTab::default(),
            pane_size,
            writer,
            out,
        );
    }

    /// The acceptance criterion this task exists for: the dispatch tab's
    /// own board frame, painted through the shared
    /// [`crate::screen::frame_writer`], must look exactly as it did through
    /// today's frozen erase-then-write — cell for cell, in text, colour and
    /// bold.
    #[test]
    fn dispatch_board_paints_as_before() {
        let (repo, _root_guard) =
            crate::status::testutil::fixture("dispatch-board-paints-as-before");
        crate::status::testutil::add(&repo, "wire", &[], None);
        let pipelines = Pipelines::builtin();
        let mut board = crate::status::Board::hosted();
        let frame = board_frame_rows(&repo, &pipelines, &mut board, &DispatchTab::default())
            .expect("the board's own frame must build");
        // Wide enough that no row here reaches the pane's own edge.
        let pane_size = (200, 60);

        let mut old = Vec::new();
        crate::screen::frame_writer::todays_write(&frame, &mut old);

        let mut new = Vec::new();
        crate::screen::frame_writer::FrameWriter::new().write_frame(&frame, pane_size, &mut new);

        crate::screen::frame_writer::assert_same_picture(&old, &new, pane_size);
    }

    /// Hosted, a popup over the dispatch tab leaves everything behind it dim
    /// — the strip, the board's box and its key line — and its own box in
    /// the colours `overlay` paints it: the board's own options menu and a
    /// popup the tab opens alike. Closed again, the next frame is the one
    /// drawn before it opened, in the board's own colours.
    #[test]
    fn a_popup_over_the_dispatch_tab_dims_everything_behind_it() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-dim-behind");
        crate::status::testutil::add(&repo, "wire", &[], None);
        let pipelines = Pipelines::builtin();
        let _hosting = Hosting::open(Tab::Dispatch);
        let mut board = crate::status::Board::hosted();
        let mut tab = DispatchTab::default();
        let rows = |board: &mut crate::status::Board, tab: &DispatchTab| {
            board_frame_rows(&repo, &pipelines, board, tab)
                .expect("the board's own frame must build")
        };
        let before = rows(&mut board, &tab);

        board.on_key(&repo, &pipelines, Key::Char('o')).unwrap();
        let menu = board.panel_over(None).expect("the options menu is open");
        crate::screen::assert_dimmed_behind(&rows(&mut board, &tab), &menu);
        board.on_key(&repo, &pipelines, Key::Esc).unwrap();
        assert!(board.at_rest());
        assert_eq!(rows(&mut board, &tab), before);

        tab.popup = Some(Popup::Ended(super::super::dispatcher::popup(
            true,
            "unattended.max_cost_usd reached",
        )));
        let panel = tab.popup.as_ref().unwrap().panel();
        crate::screen::assert_dimmed_behind(&rows(&mut board, &tab), &panel);
        tab.popup = None;
        assert_eq!(rows(&mut board, &tab), before);
    }

    /// The dispatch tab's key line names `enter` only while `enter` would
    /// reach [`DispatchTab::enter`]. A popup that reads keys — `Ended`
    /// idle, `Stop` over a running child — takes `enter` first, so the pair
    /// goes; a popup that closes on its own — `Loaded` idle, `Starting`
    /// over a running child — passes `enter` through, so the pair stays.
    /// Over a child already asked to stop, with no popup up, `enter` does
    /// nothing, so the pair goes there too. Before the key line asked, it
    /// named the pair under every popup and over a stopping child.
    #[test]
    fn the_dispatch_key_line_names_enter_only_where_it_reaches_the_tab() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-enter-hint-popups");
        crate::status::testutil::add(&repo, "wire", &[], None);
        let pipelines = Pipelines::builtin();
        let key_line = |tab: &DispatchTab| {
            let mut board = crate::status::Board::hosted();
            let rows = board_frame_rows(&repo, &pipelines, &mut board, tab)
                .expect("the board's own frame must build");
            crate::status::strip_ansi(rows.last().unwrap())
        };

        let mut idle = DispatchTab::default();
        assert!(key_line(&idle).contains("[enter] start dispatching"));
        idle.popup = Some(Popup::Loaded(Instant::now()));
        assert!(!idle.popup.as_ref().unwrap().reads_keys());
        let line = key_line(&idle);
        assert!(line.contains("[enter] start dispatching"), "{line}");
        idle.popup = Some(Popup::Ended(super::super::dispatcher::popup(
            true,
            "unattended.max_cost_usd reached",
        )));
        assert!(idle.popup.as_ref().unwrap().reads_keys());
        let line = key_line(&idle);
        assert!(!line.contains("[enter]"), "{line}");
        assert!(line.contains("[o] options"), "{line}");

        let mut running = running_tab();
        running.popup = Some(Popup::Starting {
            panel: starting_panel(),
            since: std::time::SystemTime::now(),
        });
        let line = key_line(&running);
        assert!(line.contains("[enter] stop dispatching"), "{line}");
        running.popup = Some(Popup::Stop(0));
        let line = key_line(&running);
        assert!(!line.contains("[enter]"), "{line}");

        running.popup = None;
        running.stop();
        assert!(stopping(&running) && running.dispatching());
        let line = key_line(&running);
        assert!(!line.contains("[enter]"), "{line}");
    }

    /// The same acceptance criterion for `message_frame`.
    #[test]
    fn message_frame_paints_as_before() {
        let frame = message_frame_rows("spoolway eval: no ledger");
        let pane_size = (200, 60);

        let mut old = Vec::new();
        crate::screen::frame_writer::todays_write(&frame, &mut old);

        let mut new = Vec::new();
        crate::screen::frame_writer::FrameWriter::new().write_frame(&frame, pane_size, &mut new);

        crate::screen::frame_writer::assert_same_picture(&old, &new, pane_size);
    }

    /// The acceptance criterion for the dispatch tab's own idle skip: two
    /// calls over a board nothing has touched write the same bytes once.
    #[test]
    fn an_idle_board_writes_nothing_on_a_second_draw() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-draw-board-idle");
        crate::status::testutil::add(&repo, "wire", &[], None);
        let pipelines = Pipelines::builtin();
        let mut board = crate::status::Board::hosted();
        let mut writer = crate::screen::frame_writer::FrameWriter::new();
        let mut out = Vec::new();
        draw_idle_board(
            &repo,
            &pipelines,
            &mut board,
            &mut writer,
            (100, 30),
            &mut out,
        );
        let after_first = out.len();
        assert!(after_first > 0, "the first draw must write the frame");
        draw_idle_board(
            &repo,
            &pipelines,
            &mut board,
            &mut writer,
            (100, 30),
            &mut out,
        );
        assert_eq!(
            out.len(),
            after_first,
            "an unchanged board must not write anything more"
        );
    }

    /// The other half of the same criterion: a task moving to a new stage
    /// changes the board's own frame, so the tab must repaint even though
    /// nothing asked it to and the pane never moved.
    #[test]
    fn a_moved_task_forces_the_idle_board_to_repaint() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-draw-board-task-moves");
        crate::status::testutil::add(&repo, "wire", &[], None);
        let pipelines = Pipelines::builtin();
        let mut board = crate::status::Board::hosted();
        let mut writer = crate::screen::frame_writer::FrameWriter::new();
        let mut out = Vec::new();
        draw_idle_board(
            &repo,
            &pipelines,
            &mut board,
            &mut writer,
            (100, 30),
            &mut out,
        );
        let after_first = out.len();

        let mut task = repo.task("wire").unwrap();
        task.set_stage("implement", None);
        task.save().unwrap();
        // Entering the tab draws the last reading without waiting for a
        // fresh one, so the move is on screen only once a reading after it
        // has landed — the reading the idle tab redraws for.
        board.wake_reader();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !board.reading_landed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            board.reading_landed(),
            "a reading after the move should land"
        );

        draw_idle_board(
            &repo,
            &pipelines,
            &mut board,
            &mut writer,
            (100, 30),
            &mut out,
        );
        assert!(
            out.len() > after_first,
            "a moved task must repaint the idle board"
        );
    }

    /// The pane-size half of the same criterion: an unchanged board still
    /// repaints once the terminal itself has resized, since a row's own
    /// clearing and the frame writer's skip both depend on the pane size it
    /// was drawn for.
    #[test]
    fn a_resize_forces_the_idle_board_to_repaint_even_with_the_same_content() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-draw-board-resize");
        crate::status::testutil::add(&repo, "wire", &[], None);
        let pipelines = Pipelines::builtin();
        let mut board = crate::status::Board::hosted();
        let mut writer = crate::screen::frame_writer::FrameWriter::new();
        let mut out = Vec::new();
        draw_idle_board(
            &repo,
            &pipelines,
            &mut board,
            &mut writer,
            (100, 30),
            &mut out,
        );
        let after_first = out.len();
        draw_idle_board(
            &repo,
            &pipelines,
            &mut board,
            &mut writer,
            (110, 30),
            &mut out,
        );
        assert!(
            out.len() > after_first,
            "a pane resize must repaint an unchanged board"
        );
    }

    // `3` from the queue tab opens routines, reading the routine folders on
    // that visit: a routine saved with save as routine a moment earlier on
    // the queue tab is already listed. `4` then opens overrides, which opens
    // on its config section.
    #[test]
    fn three_from_queue_opens_routines_with_a_routine_just_saved_then_four_overrides() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-routines");
        std::fs::write(
            repo.pending_dir().join("audit-deps.md"),
            "---\nid: audit-deps\ntitle: audit-deps\npipeline: default\ngroup: nightly\n---\nbody\n",
        )
        .unwrap();

        // `o` opens the group's options menu, `↓` `enter` picks save as
        // routine, whose panel is named after the group; `enter` saves it,
        // `enter` closes the notice, `3` opens routines.
        let frames = drive_host(&repo, "o\x1b[B\r\r\r3");
        let last = frames.last().unwrap();
        assert!(last.contains("─ [routines] ─"), "{last}");
        assert!(last.contains("> [ ] nightly"), "{last}");
        assert!(
            last.contains(" [space] select   [o] options   [q] quit"),
            "{last}"
        );

        let frames = drive_host(&repo, "34");
        let last = frames.last().unwrap();
        assert!(
            last.contains("─ [config]   pipeline   prompts   active (0) ─"),
            "{last}"
        );
    }

    // The open tab's own digit leaves it as it is: `→` moves overrides
    // off its first section, and `4` after it keeps that section in place
    // rather than opening the tab again on `config`.
    #[test]
    fn the_open_tabs_own_digit_keeps_the_tab_as_it_was() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-own-digit");
        let moved = drive_host(&repo, "4\x1b[C");
        let moved = moved.last().unwrap();
        assert!(
            moved.contains("─ config   [pipeline]   prompts   active (0) ─"),
            "{moved}"
        );
        let frames = drive_host(&repo, "4\x1b[C4");
        assert_eq!(frames.last().unwrap(), moved);
    }

    /// Two pending groups, `alpha` and `beta`, one task each.
    fn fixture_with_two_groups(name: &str) -> (Repo, crate::scratch::ScratchRoot) {
        let (repo, root_guard) = crate::status::testutil::fixture(name);
        for group in ["alpha", "beta"] {
            std::fs::write(
                repo.pending_dir().join(format!("{group}-1.md")),
                format!(
                    "---\nid: {group}-1\ntitle: {group}-1\npipeline: default\ngroup: {group}\n\
                     ---\nbody\n"
                ),
            )
            .unwrap();
        }
        (repo, root_guard)
    }

    // A search left on the queue tab is still there on the way back: the
    // list is as narrow as it was, and the search row says why.
    #[test]
    fn the_queue_tab_keeps_its_search_across_a_visit_to_another_tab() {
        let (repo, _root_guard) = fixture_with_two_groups("shell-keep-queue-search");
        let left = drive_host(&repo, "fbeta\r");
        let left = left.last().unwrap();
        assert!(left.contains("> [ ] beta"), "{left}");
        assert!(!left.contains("alpha"), "{left}");

        let frames = drive_host(&repo, "fbeta\r32");
        let back = frames.last().unwrap();
        assert!(back.contains("[2] QUEUE"), "{back}");
        assert!(back.contains("search: beta "), "{back}");
        assert!(back.contains("> [ ] beta"), "{back}");
        assert!(!back.contains("alpha"), "{back}");
    }

    // The queue tab's cursor and its focus are where they were left: on the
    // second group, in the tasks pane.
    #[test]
    fn the_queue_tab_keeps_its_cursor_and_focus_across_a_visit() {
        let (repo, _root_guard) = fixture_with_two_groups("shell-keep-queue-cursor");
        let left = drive_host(&repo, "\x1b[B\x1b[C");
        let left = left.last().unwrap().clone();
        let frames = drive_host(&repo, "\x1b[B\x1b[C52");
        assert_eq!(frames.last().unwrap(), &left);
    }

    // The routines tab's cursor is where it was left, on the second routine.
    #[test]
    fn the_routines_tab_keeps_its_cursor_across_a_visit() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-keep-routines");
        for name in ["daily", "nightly"] {
            let task = repo.routines_dir().join(name).join(format!("{name}.md"));
            std::fs::create_dir_all(task.parent().unwrap()).unwrap();
            std::fs::write(
                &task,
                format!("---\nid: {name}\ngroup: {name}\npipeline: default\n---\nbody\n"),
            )
            .unwrap();
        }
        let left = drive_host(&repo, "3\x1b[B");
        let left = left.last().unwrap().clone();
        assert!(left.contains("> [ ] nightly"), "{left}");
        let frames = drive_host(&repo, "3\x1b[B23");
        assert_eq!(frames.last().unwrap(), &left);
    }

    // The overrides tab opens on the section it was left on, with that
    // section's search still narrowing its list and drawn above it.
    #[test]
    fn the_overrides_tab_keeps_its_section_and_search_across_a_visit() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-keep-overrides");
        let left = drive_host(&repo, "4fdispatch\r");
        let left = left.last().unwrap();
        assert!(left.contains("search: dispatch "), "{left}");
        let frames = drive_host(&repo, "4fdispatch\r24");
        assert_eq!(frames.last().unwrap(), left);

        let left = drive_host(&repo, "4\x1b[C");
        let left = left.last().unwrap();
        let frames = drive_host(&repo, "4\x1b[C24");
        let back = frames.last().unwrap();
        assert!(
            back.contains("─ config   [pipeline]   prompts   active (0) ─"),
            "{back}"
        );
        assert_eq!(back, left);
    }

    #[test]
    fn q_ends_the_screen() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-q");
        let frames = drive_host(&repo, "q");
        assert_eq!(frames.len(), 1, "one frame, then q ended it: {frames:?}");
    }

    /// A project with an override layer nobody has acknowledged.
    fn fixture_with_layer(name: &str) -> (Repo, crate::scratch::ScratchRoot) {
        let (repo, root_guard) = crate::status::testutil::fixture(name);
        // The start gates load the pipelines from disk, and a layer patching
        // `default` needs a `default` there to patch.
        let dir = Pipelines::dir_in(&repo.root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("default.yml"),
            include_str!("../../assets/pipelines/default.yml"),
        )
        .unwrap();
        std::fs::create_dir_all(repo.overrides_dir().join("pipelines")).unwrap();
        std::fs::write(
            repo.overrides_dir().join("pipelines/default.yml"),
            "steps:\n  implement:\n    model: fake-opus\n",
        )
        .unwrap();
        (repo, root_guard)
    }

    // `enter` asks the overrides gate first, as a popup over the board, and
    // the popup reads every key: `2` does not leave the tab while it is up.
    #[test]
    fn enter_opens_the_overrides_popup_and_it_keeps_the_digits() {
        let (repo, _root_guard) = fixture_with_layer("shell-host-overrides");
        let frames = drive_host(&repo, "1\r2");
        let last = frames.last().unwrap();
        assert!(
            last.contains(&format!(
                "{TOP_LEFT}─ overrides are active for this project "
            )),
            "{last}"
        );
        assert!(last.contains("pipelines/default.yml"), "{last}");
        assert!(last.contains("> start dispatching"), "{last}");
        assert!(
            last.contains("  don't ask again until this changes"),
            "{last}"
        );
        assert!(last.contains("[enter] confirm   [esc] close"), "{last}");
        assert!(last.contains("dispatcher stopped"), "{last}");
        // Either title the queue tab draws, whichever of its panes has focus.
        assert!(
            !["─ groups", "─ [groups]"].iter().any(|t| last.contains(t)),
            "{last}"
        );
    }

    // `esc` backs out of the gate having started nothing: the board is back
    // at rest, still offering to start dispatching.
    #[test]
    fn esc_off_the_overrides_popup_starts_nothing() {
        let (repo, _root_guard) = fixture_with_layer("shell-host-overrides-esc");
        let frames = drive_host(&repo, "1\r\x1b");
        let last = frames.last().unwrap();
        assert!(!last.contains("overrides are active"), "{last}");
        assert!(last.contains("[enter] start dispatching"), "{last}");
        assert!(last.contains("dispatcher stopped"), "{last}");
        assert_eq!(crate::lock::Lock::holder(&repo.lock_file()).unwrap(), None);
    }

    // The overrides popup's second answer hides it and goes on to the
    // warnings gate, just as the first would — and the overrides gate does
    // not ask again. `x`, the letter that used to hide it, does nothing.
    // `unattended.enabled` guarantees the warnings gate has something to
    // say, so nothing here reaches a start.
    #[test]
    fn hiding_the_overrides_popup_asks_the_warnings_next() {
        let (mut repo, _root_guard) = fixture_with_layer("shell-host-overrides-x");
        repo.config.unattended.enabled = true;
        let pipelines = Pipelines::builtin();
        let mut tab = DispatchTab::default();
        tab.enter(&repo, &pipelines, &repo.root);
        assert!(matches!(tab.popup, Some(Popup::Overrides(_))));
        tab.answer(&repo, &pipelines, &repo.root, Key::Char('x'));
        assert!(matches!(tab.popup, Some(Popup::Overrides(_))));
        assert!(crate::commands::overrides_popup(&repo).unwrap().is_some());
        tab.answer(&repo, &pipelines, &repo.root, Key::Down);
        let panel = tab.popup.as_ref().unwrap().panel().join("\n");
        assert!(
            panel.contains("> don't ask again until this changes"),
            "{panel}"
        );
        tab.answer(&repo, &pipelines, &repo.root, Key::Enter);
        assert!(matches!(tab.popup, Some(Popup::Warnings(_))));
        assert!(tab.child.is_none());
        assert!(crate::commands::overrides_popup(&repo).unwrap().is_none());

        // `esc` off the warnings backs out with nothing started, and the
        // next `enter` skips the hidden overrides gate.
        tab.answer(&repo, &pipelines, &repo.root, Key::Esc);
        assert!(tab.popup.is_none());
        tab.enter(&repo, &pipelines, &repo.root);
        assert!(matches!(tab.popup, Some(Popup::Warnings(_))));
    }

    /// The warnings popup checks the pipelines as they are on disk when
    /// `enter` is pressed, not the copy the screen took at startup. A
    /// pipeline deleted since then, with its prompts, is not reported as
    /// having missing prompts.
    #[test]
    fn the_warnings_popup_names_no_prompt_of_a_pipeline_deleted_since_startup() {
        let (mut repo, _root_guard) = crate::status::testutil::fixture("shell-warnings-fresh");
        // Guarantees the warnings gate has something to say, so nothing here
        // reaches a start.
        repo.config.unattended.enabled = true;
        let startup = Pipelines::builtin();
        let gone = startup
            .pipelines
            .values()
            .flat_map(|p| &p.steps)
            .find(|s| s.kind() == crate::pipeline::StepKind::Agent)
            .expect("the built-in pipelines have an agent step")
            .prompt_name()
            .to_string();

        // On disk now: one pipeline whose prompt is present, and none of the
        // startup copy's.
        let dir = Pipelines::dir_in(&repo.root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("kept.yml"),
            "steps:\n  - id: build\n    agent: pi\n    prompt: kept-prompt\n    model: m\n    \
             on_pass: finish\n  - id: finish\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let prompt = crate::prompt::directory_form(&repo, "kept-prompt");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(&prompt, "do the work\n").unwrap();
        assert_ne!(gone, "kept-prompt");

        let mut tab = DispatchTab::default();
        tab.enter(&repo, &Pipelines::builtin(), &repo.root);
        let Some(Popup::Warnings(gate)) = &tab.popup else {
            panic!("the warnings popup should be up");
        };
        let text = gate.panel().join("\n");
        assert!(
            !text.contains(&format!("prompt `{gone}`")),
            "a prompt of a deleted pipeline was reported: {text}"
        );
        assert!(tab.child.is_none());
    }

    /// A pipeline added since startup, whose prompt file is missing, is
    /// reported, and hiding the popup keeps it hidden until that finding
    /// changes.
    #[test]
    fn the_warnings_popup_names_the_missing_prompt_of_a_pipeline_added_since_startup() {
        let (mut repo, _root_guard) = crate::status::testutil::fixture("shell-warnings-added");
        repo.config.unattended.enabled = true;
        let dir = Pipelines::dir_in(&repo.root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("added.yml"),
            "steps:\n  - id: build\n    agent: pi\n    prompt: added-prompt\n    model: m\n    \
             on_pass: finish\n  - id: finish\n    run: x\n    on_pass: done\n",
        )
        .unwrap();

        let mut tab = DispatchTab::default();
        tab.enter(&repo, &Pipelines::builtin(), &repo.root);
        let Some(Popup::Warnings(gate)) = &tab.popup else {
            panic!("the warnings popup should be up");
        };
        assert!(gate.panel().join("\n").contains("prompt `added-prompt`"));

        // Hiding writes the acknowledgement through the gate itself; it is
        // called directly because answering it would go on to start a child.
        let pipelines = Pipelines::load_quietly(&repo.root, &repo.config).unwrap();
        let Some(gate) = crate::commands::warnings_popup(&repo, &pipelines) else {
            panic!("the gate should still have something to say");
        };
        gate.hide(&repo).unwrap();
        assert!(crate::commands::warnings_popup(&repo, &pipelines).is_none());

        // Hidden findings stay hidden until they change: a second pipeline
        // with a missing prompt brings the popup back.
        std::fs::write(
            dir.join("another.yml"),
            "steps:\n  - id: build\n    agent: pi\n    prompt: another-prompt\n    model: m\n    \
             on_pass: finish\n  - id: finish\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines::load_quietly(&repo.root, &repo.config).unwrap();
        let again = crate::commands::warnings_popup(&repo, &pipelines)
            .expect("a changed finding is asked again");
        assert!(again.panel().join("\n").contains("prompt `another-prompt`"));
    }

    /// The hosted glob the pipelines' models resolve to, with no row for it,
    /// is one note under `settings`, wrapped at the popup's width. Hiding the
    /// popup hides it like any other note, and once the row has a value the
    /// note is gone. Fails before the note exists: the popup does not name
    /// the row.
    #[test]
    fn the_warnings_popup_names_the_hosted_glob_until_its_lifetime_is_set() {
        let (mut repo, _root_guard) = crate::status::testutil::fixture("shell-warnings-ttl");
        // An older file's blank row, as a load leaves it: dropped.
        repo.config.models.insert(
            "claude-*".into(),
            crate::usage::ModelPrice {
                prompt_cache_ttl_blank: true,
                ..Default::default()
            },
        );
        repo.config.migrate();
        assert!(repo.config.models.is_empty());
        let dir = Pipelines::dir_in(&repo.root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("hosted.yml"),
            "steps:\n  - id: build\n    agent: claude\n    model: claude-opus-5-5\n    \
             on_pass: review\n  - id: review\n    agent: claude\n    model: \
             claude-sonnet-5-5\n    on_pass: done\n",
        )
        .unwrap();

        let mut tab = DispatchTab::default();
        tab.enter(&repo, &Pipelines::builtin(), &repo.root);
        let Some(Popup::Warnings(gate)) = &tab.popup else {
            panic!("the warnings popup should be up");
        };
        let panel = gate.panel();
        // Each row inside the box's side borders and padding, so the indents
        // compared are the body's own. The padding is measured off the
        // `settings` heading, which the body draws at column zero.
        let bordered: Vec<&str> = panel
            .iter()
            .map(|l| l.trim_start_matches('│').trim_end_matches('│').trim_end())
            .collect();
        let pad = bordered
            .iter()
            .find(|l| l.trim_start() == "settings")
            .map(|l| l.len() - "settings".len())
            .unwrap_or_else(|| panic!("no settings heading: {panel:#?}"));
        let inner: Vec<&str> = bordered
            .iter()
            .map(|l| l.get(pad..).unwrap_or(""))
            .collect();
        let note = inner
            .iter()
            .position(|l| *l == "  models.'claude-*'.prompt_cache_ttl is not set; set it to your")
            .unwrap_or_else(|| panic!("the note is not drawn as one row: {panel:#?}"));
        assert_eq!(
            inner[note + 1],
            "    provider's cache TTL (highly recommended)",
            "{panel:#?}"
        );
        assert!(
            inner[..note].contains(&"settings"),
            "the note is not under settings: {panel:#?}"
        );
        assert_eq!(
            panel
                .iter()
                .filter(|l| l.contains("prompt_cache_ttl"))
                .count(),
            1,
            "one row, one note: {panel:#?}"
        );
        assert!(tab.child.is_none());

        let pipelines = Pipelines::load_quietly(&repo.root, &repo.config).unwrap();
        crate::commands::warnings_popup(&repo, &pipelines)
            .expect("the gate should still have something to say")
            .hide(&repo)
            .unwrap();
        assert!(crate::commands::warnings_popup(&repo, &pipelines).is_none());

        // Whether the row has a value is read off the findings the popup is
        // built from, not off the popup: it is hidden now, so it would answer
        // `None` for a note that stayed exactly as it was.
        let ttl_settings = |repo: &Repo| -> Vec<String> {
            crate::commands::cheap_findings(
                repo,
                &pipelines,
                &repo.config,
                repo.config.unattended.enabled,
            )
            .into_iter()
            .filter_map(|warning| match warning {
                crate::commands::Warning::Setting(text) if text.contains("prompt_cache_ttl") => {
                    Some(text)
                }
                _ => None,
            })
            .collect()
        };
        assert_eq!(ttl_settings(&repo).len(), 1, "{:#?}", ttl_settings(&repo));
        repo.config.models.insert(
            "claude-*".into(),
            crate::usage::ModelPrice {
                prompt_cache_ttl: Some(std::time::Duration::from_secs(3600)),
                ..Default::default()
            },
        );
        assert_eq!(ttl_settings(&repo), Vec::<String>::new());
    }

    /// Pipelines on disk that do not load stop the start with the load
    /// error shown, and nothing is started.
    #[test]
    fn enter_with_pipelines_that_do_not_load_shows_the_error_and_starts_nothing() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-warnings-broken");
        let dir = Pipelines::dir_in(&repo.root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("broken.yml"), "steps: [not, a, pipeline\n").unwrap();

        let mut tab = DispatchTab::default();
        tab.enter(&repo, &Pipelines::builtin(), &repo.root);
        let Some(Popup::Ended(panel)) = &tab.popup else {
            panic!("the load error should be up");
        };
        assert!(panel.join("\n").contains("broken.yml"), "{panel:?}");
        assert!(tab.child.is_none());
    }

    // A dispatcher that ended on its own leaves its reason up until `enter`
    // closes it, and with no child left `enter` is back to starting one.
    #[test]
    fn an_ended_popup_closes_on_enter() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-ended");
        let mut tab = DispatchTab {
            popup: Some(Popup::Ended(super::super::dispatcher::popup(
                true,
                "unattended.max_cost_usd reached",
            ))),
            ..Default::default()
        };
        let pipelines = Pipelines::builtin();
        tab.answer(&repo, &pipelines, &repo.root, Key::Char('x'));
        assert!(tab.popup.is_some(), "only enter closes it");
        tab.answer(&repo, &pipelines, &repo.root, Key::Enter);
        assert!(tab.popup.is_none());
        assert!(!tab.dispatching());
    }

    /// Which of the tab's popup answers go under the loading spool: `enter`
    /// on a gate, which runs the checks after it or starts, and on either
    /// stop popup, which stops or interrupts. Moving a popup's cursor,
    /// closing one, and `enter` on a notice, which only closes it, never do.
    ///
    /// Both gates are the real ones `enter` opens, as in
    /// `hiding_the_overrides_popup_asks_the_warnings_next`: the warnings
    /// gate runs doctor's checks, the slowest answer the tab has.
    #[test]
    fn only_enter_on_a_gate_or_a_stop_goes_under_the_spool() {
        let (mut repo, _root_guard) = fixture_with_layer("shell-answer-works");
        repo.config.unattended.enabled = true;
        let pipelines = Pipelines::builtin();
        let mut tab = DispatchTab::default();
        tab.enter(&repo, &pipelines, &repo.root);
        assert!(matches!(tab.popup, Some(Popup::Overrides(_))));
        assert!(tab.answer_works(Key::Enter));
        for key in [Key::Up, Key::Down, Key::Esc] {
            assert!(!tab.answer_works(key), "{key:?} on the overrides gate");
        }
        tab.answer(&repo, &pipelines, &repo.root, Key::Enter);
        assert!(matches!(tab.popup, Some(Popup::Warnings(_))));
        assert!(tab.answer_works(Key::Enter));
        for key in [Key::Up, Key::Down, Key::Esc] {
            assert!(!tab.answer_works(key), "{key:?} on the warnings gate");
        }
        assert!(tab.child.is_none());

        tab.popup = Some(Popup::Stop(1));
        assert!(tab.answer_works(Key::Enter));
        for key in [Key::Up, Key::Down, Key::Esc] {
            assert!(!tab.answer_works(key), "{key:?} on the stop popup");
        }
        tab.popup = Some(Popup::StopQueued {
            queued: 2,
            cursor: 0,
        });
        assert!(tab.answer_works(Key::Enter));
        tab.popup = Some(Popup::Ended(super::super::dispatcher::popup(
            true,
            "unattended.max_cost_usd reached",
        )));
        assert!(!tab.answer_works(Key::Enter));
    }

    /// How many reload requests wait in `repo`'s project home.
    fn requests(repo: &Repo) -> usize {
        std::fs::read_dir(crate::reload::requests_dir(repo))
            .unwrap()
            .count()
    }

    /// A project a reload can load: a `config.toml` and one pipeline file.
    fn servable(name: &str) -> (Repo, crate::scratch::ScratchRoot) {
        let (repo, root) = crate::commands::testutil::fixture(name);
        crate::config::Config::default().save(&repo.root).unwrap();
        let file = Pipelines::file_in(&repo.root, "feature");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            "steps:\n  - id: build\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        (repo, root)
    }

    /// Serve the reload waiting in `repo`, as the dispatcher holding its lock
    /// does at the top of a pass, and return what it answered.
    fn served(repo: &mut Repo) -> crate::reload::Outcome {
        let mut pipelines = Pipelines::load(&repo.root, &repo.config).unwrap();
        crate::reload::serve(repo, &mut pipelines)
            .expect("a request is waiting")
            .answer
            .outcome
    }

    /// Serve the first reload asked of `repo` from another thread, as a
    /// dispatcher a few tens of milliseconds into its pass would, and answer
    /// when it did.
    fn served_soon(repo: &Repo) -> std::thread::JoinHandle<Instant> {
        let mut repo = repo.clone();
        std::thread::spawn(move || {
            for _ in 0..500 {
                let mut pipelines = Pipelines::builtin();
                if crate::reload::serve(&mut repo, &mut pipelines).is_some() {
                    return Instant::now();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("no request was asked of the dispatcher")
        })
    }

    /// A stop for [`DispatchTab::wait_for_reload`] that comes `after` from
    /// now: the end of a wait that would otherwise never end, so a test of
    /// one fails rather than hangs.
    fn stops_after(after: Duration) -> impl Fn() -> bool {
        let at = Instant::now() + after;
        move || Instant::now() >= at
    }

    // `u` typed on the dispatch tab, with a dispatcher holding the lock and
    // a pipeline edited since it started, writes one reload request, waits
    // for the answer with no popup of its own up, and opens the answer's
    // popup once it lands. Fails before the change: `u` returned at once
    // under the `updating config…` popup, which was drawn, and the answer
    // waited for a reap.
    #[test]
    fn u_on_the_dispatch_tab_asks_for_one_reload_and_waits_for_it() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-update-asks");
        crate::config::Config::default().save(&repo.root).unwrap();
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), false, None).unwrap();
        crate::status::testutil::edit_a_pipeline_since_start(&repo);
        // The edit, made one the reload can load.
        std::fs::write(
            Pipelines::file_in(&repo.root, "t"),
            "steps:\n  - id: build\n    run: x\n    on_pass: done\n",
        )
        .unwrap();
        let pipelines = Pipelines::builtin();
        let mut board = crate::status::Board::for_test();
        let mut tab = DispatchTab::default();
        let mut writer = crate::screen::frame_writer::FrameWriter::new();
        let mut input = std::io::Cursor::new(b"u".to_vec());
        let mut out = Vec::new();
        let server = served_soon(&repo);
        dispatch_tab(
            &repo,
            &pipelines,
            &repo.root,
            &mut board,
            &mut tab,
            &mut writer,
            &mut input,
            &mut out,
        )
        .unwrap();
        server.join().unwrap();

        assert!(
            matches!(tab.popup, Some(Popup::Loaded(_))),
            "{:?}",
            tab.popup.as_ref().map(Popup::panel)
        );
        assert!(tab.asked.is_none());
        assert_eq!(requests(&repo), 0, "the one request was served");
        let drawn = crate::status::strip_ansi(&String::from_utf8_lossy(&out));
        assert!(!drawn.contains("updating config"), "{drawn}");
    }

    // The wait looks for the answer every `RELOAD_LOOK`, so `successfully
    // loaded` opens within that of the dispatcher's answer, and
    // `loaded_from_now` starts its second over once the spool is down. A
    // second ask while the request waits writes nothing. Fails before the
    // change: `update` returned at once with the request unanswered, and
    // the answer opened only at the next idle tick's reap.
    #[test]
    fn the_reload_wait_opens_the_answer_as_it_lands() {
        let (repo, _root_guard) = servable("shell-update-lands");
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), false, None).unwrap();
        let mut tab = DispatchTab::default();
        tab.ask_reload(&repo);
        tab.ask_reload(&repo);
        assert_eq!(requests(&repo), 1, "the second ask asked again");
        assert!(tab.popup.is_none(), "no popup shows the wait");
        let server = served_soon(&repo);
        tab.wait_for_reload(&repo, stops_after(Duration::from_secs(5)));
        let answered = server.join().unwrap();

        let Some(Popup::Loaded(since)) = tab.popup else {
            panic!(
                "the answer should be up: {:?}",
                tab.popup.as_ref().map(Popup::panel)
            );
        };
        // Half the idle tick, not `RELOAD_LOOK` itself: a loaded runner can
        // oversleep a 50 ms sleep several times over, and a timer as coarse
        // as Windows' 15.6 ms adds to it. That still tells the wait's own
        // looks from the once-a-`POLL` reap the answer used to wait for.
        let late = since.saturating_duration_since(answered);
        assert!(
            late < crate::status::POLL / 2,
            "opened {late:?} after the answer"
        );

        tab.popup = Some(Popup::Loaded(Instant::now() - LOADED_SHOWN / 2));
        let before = Instant::now();
        tab.loaded_from_now();
        let Some(Popup::Loaded(since)) = tab.popup else {
            panic!("still loaded");
        };
        assert!(since >= before, "its second starts over");
    }

    // A `ctrl-c` caught while the request waits ends the wait with the
    // request still asked, so the key loop can quit. So does a popup that
    // reads keys opening over it, which `settle` leaves to be answered
    // first. Fails before the change: no wait looked at either.
    #[test]
    fn the_reload_wait_ends_on_a_stop_or_a_question() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-update-wait-ends");
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), false, None).unwrap();
        let mut tab = DispatchTab::default();
        tab.ask_reload(&repo);
        tab.wait_for_reload(&repo, || true);
        assert!(tab.asked.is_some());
        assert!(tab.popup.is_none());

        tab.popup = Some(Popup::Ended(super::super::dispatcher::popup(
            true,
            "unattended.max_cost_usd reached",
        )));
        let start = Instant::now();
        tab.wait_for_reload(&repo, stops_after(Duration::from_secs(5)));
        assert!(start.elapsed() < Duration::from_secs(1), "it waited on");
        assert!(tab.asked.is_some());
    }

    // With a dispatcher holding the lock but nothing edited since it
    // started, the key line draws no `u` pair, and a `u` typed on the tab
    // writes no request and opens no popup. Fails before the change: a held
    // lock alone was enough for `u` to ask for a reload.
    #[test]
    fn u_on_the_dispatch_tab_with_nothing_to_reload_does_nothing() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-update-nothing");
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), false, None).unwrap();
        let pipelines = Pipelines::builtin();
        crate::pipeline_snapshot::write(&repo, &pipelines, &repo.config.unattended).unwrap();
        let mut board = crate::status::Board::for_test();
        let mut tab = DispatchTab::default();
        let mut writer = crate::screen::frame_writer::FrameWriter::new();
        let mut input = std::io::Cursor::new(b"u".to_vec());
        let mut out = Vec::new();
        dispatch_tab(
            &repo,
            &pipelines,
            &repo.root,
            &mut board,
            &mut tab,
            &mut writer,
            &mut input,
            &mut out,
        )
        .unwrap();

        assert!(tab.popup.is_none());
        assert_eq!(requests(&repo), 0);
        let drawn = crate::status::strip_ansi(&String::from_utf8_lossy(&out));
        assert!(drawn.contains("[enter] start dispatching"), "{drawn}");
        assert!(!drawn.contains("[u] update config"), "{drawn}");
    }

    // With no dispatcher holding the lock there is no run to reload: `u`
    // writes nothing and opens nothing.
    #[test]
    fn u_with_no_dispatcher_up_does_nothing() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-update-idle");
        let mut tab = DispatchTab::default();
        tab.update(&repo);
        assert!(tab.popup.is_none());
        assert_eq!(requests(&repo), 0);
    }

    // A good answer opens `successfully loaded`, drawn in the same tight box
    // as `starting dispatcher`, which reads no key and closes itself once
    // `LOADED_SHOWN` is up. Fails before the change: the box padded its line
    // and had a blank row above and below it.
    #[test]
    fn a_good_reload_shows_successfully_loaded_and_closes_itself() {
        let (mut repo, _root_guard) = servable("shell-update-loaded");
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), false, None).unwrap();
        let mut tab = DispatchTab::default();
        tab.ask_reload(&repo);
        assert_eq!(served(&mut repo), crate::reload::Outcome::Loaded);

        tab.reap(&repo);
        let Some(popup @ Popup::Loaded(since)) = &tab.popup else {
            panic!(
                "the answer should be up: {:?}",
                tab.popup.as_ref().map(Popup::panel)
            );
        };
        assert!(!popup.reads_keys());
        assert_eq!(popup.closes_at(), Some(*since + LOADED_SHOWN));
        assert_eq!(
            popup.panel(),
            [
                format!("{TOP_LEFT}─ update config ───────{TOP_RIGHT}").as_str(),
                "│  successfully loaded  │",
                format!("{BOTTOM_LEFT}───────────────────────{BOTTOM_RIGHT}").as_str(),
            ]
        );
        tab.reap(&repo);
        assert!(tab.popup.is_some(), "it stays up for its second");

        tab.popup = Some(Popup::Loaded(Instant::now() - LOADED_SHOWN));
        tab.reap(&repo);
        assert!(tab.popup.is_none());
    }

    // A refusal is drawn as the mockup draws it: that nothing changed, the
    // reason, and its fix ending on the key that tries again, over
    // `[enter] confirm`.
    #[test]
    fn a_refused_reload_is_drawn_with_its_reason_and_fix() {
        let panel = refused_panel(&[crate::reload::Reason {
            what: "fix-login: sitting on `review`, which pipeline `feature` no longer defines"
                .to_string(),
            fix: "put `review` back in feature.yml, or wait until fix-login has left it, then \
                  reload again."
                .to_string(),
        }]);
        let row = |text: &str| format!("│{:<63}│", format!("  {text}"));
        assert_eq!(
            panel,
            [
                format!("{TOP_LEFT}─ reload refused {}{TOP_RIGHT}", "─".repeat(46)),
                row(""),
                row("nothing changed. the run is still on what it had."),
                row(""),
                row("fix-login: sitting on `review`, which pipeline `feature`"),
                row("no longer defines"),
                row(""),
                row("put `review` back in feature.yml, or wait until fix-login"),
                row("has left it, then press u again."),
                row(""),
                row("[enter] confirm"),
                format!("{BOTTOM_LEFT}{}{BOTTOM_RIGHT}", "─".repeat(63)),
            ]
        );
    }

    // A refused answer opens the `reload refused` popup holding the whole
    // refusal, which reads keys and closes on `enter` alone.
    #[test]
    fn a_refused_reload_holds_its_popup_until_enter() {
        let (mut repo, _root_guard) = servable("shell-update-refused");
        std::fs::write(crate::config::Config::path_in(&repo.root), "[[[").unwrap();
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), false, None).unwrap();
        let mut tab = DispatchTab::default();
        tab.ask_reload(&repo);
        assert!(matches!(
            served(&mut repo),
            crate::reload::Outcome::Refused(_)
        ));

        tab.reap(&repo);
        let popup = tab.popup.as_ref().expect("the refusal is up");
        assert!(popup.reads_keys());
        let text = popup.panel().join("\n");
        assert!(text.contains("─ reload refused "), "{text}");
        assert!(text.contains("config.toml does not load"), "{text}");
        assert!(
            text.contains("fix config.toml, then press u again."),
            "{text}"
        );
        assert!(text.contains("[enter] confirm"), "{text}");

        let pipelines = Pipelines::builtin();
        tab.answer(&repo, &pipelines, &repo.root, Key::Char('u'));
        assert!(tab.popup.is_some(), "only enter closes it");
        tab.answer(&repo, &pipelines, &repo.root, Key::Enter);
        assert!(tab.popup.is_none());
    }

    // A dispatcher that lets go of the lock before answering does not keep
    // the wait going for good: it ends, a notice saying so opens, and
    // `enter` closes it. Fails before the change: nothing watched the lock.
    #[test]
    fn a_dispatcher_gone_before_answering_says_so() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-update-gone");
        let lock = crate::lock::Lock::acquire(&repo.lock_file(), false, None).unwrap();
        let mut tab = DispatchTab::default();
        tab.ask_reload(&repo);
        drop(lock);

        tab.wait_for_reload(&repo, stops_after(Duration::from_secs(5)));
        assert!(tab.asked.is_none());
        let popup = tab.popup.as_ref().expect("the notice is up");
        assert!(popup.reads_keys());
        let text = popup.panel().join("\n");
        assert!(text.contains("─ update config "), "{text}");
        assert!(
            text.contains("the dispatcher stopped before answering"),
            "{text}"
        );
        assert!(text.contains("[enter] confirm"), "{text}");
        tab.answer(&repo, &Pipelines::builtin(), &repo.root, Key::Enter);
        assert!(tab.popup.is_none());
    }

    // When the dispatcher asked is the tab's own child and it dies unasked
    // while the reload waits, its exit popup says too that the reload went
    // unanswered, the wait ends, and `enter` closes it. A real dispatcher
    // deletes its lock before it exits, so a reap can find the lock gone and
    // the child still running: here the stand-in, which never holds the
    // lock, waits for `go` so that reap happens first, then dies. Fails
    // before the change: that first reap put the `update config` notice up
    // and forgot the request, and the exit popup then went over it with the
    // exit status alone.
    #[test]
    fn the_tabs_own_dispatcher_dying_before_answering_says_so() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-update-child-gone");
        let go = repo.root.join("go");
        let child = stand_in(&format!(
            "while [ ! -e '{}' ]; do sleep 0.01; done; kill -9 $$",
            go.display()
        ));
        let holder = child.pid();
        let mut tab = DispatchTab {
            child: Some(child),
            popup: None,
            asked: Some(Asked {
                id: crate::reload::request(&repo).unwrap(),
                holder,
            }),
        };
        tab.reap(&repo);
        assert!(tab.child.is_some(), "the stand-in waits for `go`");
        assert!(
            tab.popup.is_none(),
            "{:?}",
            tab.popup.as_ref().map(Popup::panel)
        );
        assert!(tab.asked.is_some(), "the request still waits");

        std::fs::write(&go, "").unwrap();
        tab.wait_for_reload(&repo, stops_after(Duration::from_secs(5)));
        assert!(tab.child.is_none());
        let popup = tab.popup.as_ref().expect("the exit popup is up");
        assert!(popup.reads_keys());
        let text = popup.panel().join("\n");
        assert!(text.contains("SIGKILL"), "{text}");
        assert!(
            text.contains("the dispatcher stopped before answering"),
            "{text}"
        );
        assert!(text.contains("[enter] confirm"), "{text}");
        assert!(tab.asked.is_none());
        tab.answer(&repo, &Pipelines::builtin(), &repo.root, Key::Enter);
        assert!(tab.popup.is_none());
    }

    // A stop popup opened while a reload waits leaves the request waiting:
    // `u` asks nothing more, an answer that lands leaves the stop question
    // on screen, and once `esc` closes it the answer opens. Fails before
    // the change: the stop popup dropped the request, so its answer was
    // never shown and the second `u` wrote a second request.
    #[test]
    fn a_reload_waiting_under_the_stop_popup_is_answered_once_it_closes() {
        let (mut repo, _root_guard) = servable("shell-update-under-stop");
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), false, None).unwrap();
        let pipelines = Pipelines::builtin();
        let mut tab = DispatchTab::default();
        tab.ask_reload(&repo);
        // What `enter` does over a child with a step running.
        tab.popup = Some(Popup::Stop(0));

        tab.ask_reload(&repo);
        assert_eq!(requests(&repo), 1, "the second `u` asked again");
        assert_eq!(served(&mut repo), crate::reload::Outcome::Loaded);
        tab.reap(&repo);
        assert!(
            matches!(tab.popup, Some(Popup::Stop(0))),
            "{:?}",
            tab.popup.as_ref().map(Popup::panel)
        );

        tab.answer(&repo, &pipelines, &repo.root, Key::Esc);
        tab.reap(&repo);
        assert!(
            matches!(tab.popup, Some(Popup::Loaded(_))),
            "{:?}",
            tab.popup.as_ref().map(Popup::panel)
        );
        assert!(tab.asked.is_none());
    }

    // `enter` while a reload waits, with nothing running, stops the tab's
    // own child at once and opens nothing. Once the child has gone, the
    // request it never answered is said to be unanswered, and `u` can ask
    // again. Fails before the change: `enter` dropped the waiting popup, and
    // nothing was said of the request.
    #[cfg(unix)]
    #[test]
    fn stopping_the_tabs_own_dispatcher_with_a_reload_waiting_says_it_went_unanswered() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-update-stopped");
        crate::mux::force_headless_for_test();
        let pipelines = Pipelines::builtin();
        let mut tab = running_tab();
        let holder = tab.child.as_ref().unwrap().pid();
        tab.asked = Some(Asked {
            id: crate::reload::request(&repo).unwrap(),
            holder,
        });

        tab.enter(&repo, &pipelines, &repo.root);
        assert!(stopping(&tab));
        for _ in 0..500 {
            tab.reap(&repo);
            if tab.child.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let text = tab
            .popup
            .as_ref()
            .expect("the notice is up")
            .panel()
            .join("\n");
        assert!(text.contains("─ update config "), "{text}");
        assert!(
            text.contains("the dispatcher stopped before answering"),
            "{text}"
        );
        assert!(tab.asked.is_none());
    }

    // An answer that is there but cannot be read says the board cannot tell
    // whether the reload loaded, and what to do next: look for the board's
    // `config changed` line. Fails before the change: the advice pointed at
    // the footer's update line, which the board no longer draws.
    #[test]
    fn an_answer_that_cannot_be_read_says_what_to_do() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-update-unreadable");
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), false, None).unwrap();
        let mut tab = DispatchTab::default();
        tab.ask_reload(&repo);
        let id = &tab.asked.as_ref().expect("a request is waiting").id;
        let answers = repo.home().join("reload").join("answers");
        std::fs::create_dir_all(&answers).unwrap();
        std::fs::write(answers.join(format!("{id}.json")), "not json").unwrap();

        tab.reap(&repo);
        let popup = tab.popup.as_ref().expect("the notice is up");
        assert!(popup.reads_keys());
        // The notice wraps, so its rows are read as one line of words.
        let text = popup
            .panel()
            .iter()
            .map(|row| row.trim_matches('│').trim())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("cannot tell whether the reload"), "{text}");
        assert!(
            text.contains("if the board still shows its config changed line, press u again."),
            "{text}"
        );
        assert!(!text.contains("update line"), "{text}");
        assert!(tab.asked.is_none());
    }

    /// How long a stand-in first pass waits after the start before writing
    /// anything. A real one comes after the child's own start checks; one
    /// written the same instant can be dated a few milliseconds *before*
    /// `since`, by the kernel's coarse file clock, and would not count.
    const FIRST_PASS_GAP: std::time::Duration = std::time::Duration::from_millis(50);

    /// A shell command standing in for the tab's `spoolway dispatch` child.
    fn stand_in(script: &str) -> super::super::dispatcher::Dispatcher {
        super::super::dispatcher::Dispatcher::stand_in(script)
    }

    // A started child puts the keyless `starting dispatcher` popup up at
    // once, drawn as the mockup draws it, and it reads no key.
    #[test]
    fn a_start_opens_the_keyless_starting_popup() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-starting-opens");
        let mut tab = DispatchTab::default();
        tab.started(Ok(stand_in("exec sleep 30")), std::time::SystemTime::now());
        let popup = tab.popup.as_ref().expect("the popup is up");
        assert!(matches!(popup, Popup::Starting { .. }));
        assert!(!popup.reads_keys());
        assert_eq!(
            popup.panel(),
            [
                format!("{TOP_LEFT}─ starting dispatcher ─────────{TOP_RIGHT}").as_str(),
                "│  checking herdr, git, queue…  │",
                format!("{BOTTOM_LEFT}───────────────────────────────{BOTTOM_RIGHT}").as_str(),
            ]
        );
        // Nothing has claimed yet, so a redraw leaves it up.
        tab.reap(&repo);
        assert!(matches!(tab.popup, Some(Popup::Starting { .. })));
    }

    // The first pass claiming a slot closes the popup, and the child keeps
    // running under the board.
    #[test]
    fn the_starting_popup_closes_on_the_first_claim() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-starting-claim");
        let mut tab = DispatchTab::default();
        tab.started(Ok(stand_in("exec sleep 30")), std::time::SystemTime::now());
        std::thread::sleep(FIRST_PASS_GAP);
        let mut claims = crate::claim::Claims::new(&repo);
        claims.claim("wire", "implement");
        tab.reap(&repo);
        assert!(tab.popup.is_none());
        assert!(tab.dispatching());
    }

    // A boot mark from before the start does not close the popup, and
    // neither does a `lanes.json` written after it: the tab no longer reads
    // that file.
    #[test]
    fn the_starting_popup_ignores_an_old_mark_and_lanes_json() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-starting-empty");
        crate::task::write_atomic(&repo.claims_dir().join("gone"), "review").unwrap();
        std::thread::sleep(FIRST_PASS_GAP);
        let mut tab = DispatchTab::default();
        tab.started(Ok(stand_in("exec sleep 30")), std::time::SystemTime::now());
        std::thread::sleep(FIRST_PASS_GAP);
        crate::task::write_atomic(&repo.lanes_file(), "{}").unwrap();
        tab.reap(&repo);
        assert!(matches!(tab.popup, Some(Popup::Starting { .. })));
    }

    // A first pass that changes no lane record leaves `lanes.json` alone, so
    // the dispatcher says it is over with a `first-pass` file beside it that
    // holds its own pid. That closes the popup, whatever the pass did and
    // whatever `lanes.json` says. The stand-in waits before it stamps, as a
    // real pass comes after the child's start checks, so the stamp is dated
    // after `since`.
    #[test]
    fn the_starting_popup_closes_when_the_dispatcher_stamps_its_first_pass() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-starting-stamp");
        crate::task::write_atomic(&repo.lanes_file(), "{}").unwrap();
        std::thread::sleep(FIRST_PASS_GAP);
        let stamp = repo.first_pass_file();
        let mut tab = DispatchTab::default();
        tab.started(
            Ok(stand_in(&format!(
                "sleep 0.1; echo $$ > '{}.tmp' && mv '{}.tmp' '{}'; exec sleep 30",
                stamp.display(),
                stamp.display(),
                stamp.display()
            ))),
            std::time::SystemTime::now(),
        );
        for _ in 0..500 {
            if stamp.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(stamp.exists(), "the stand-in dispatcher stamped its pass");
        tab.reap(&repo);
        assert!(tab.popup.is_none());
        assert!(tab.dispatching());
    }

    // A `first-pass` file left by another dispatcher is not this child's
    // first pass, so the popup stays up over it.
    #[test]
    fn a_first_pass_stamp_holding_another_pid_leaves_the_starting_popup_up() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-starting-foreign");
        std::thread::sleep(FIRST_PASS_GAP);
        let mut tab = DispatchTab::default();
        tab.started(Ok(stand_in("exec sleep 30")), std::time::SystemTime::now());
        std::thread::sleep(FIRST_PASS_GAP);
        crate::task::write_atomic(&repo.first_pass_file(), "1").unwrap();
        tab.reap(&repo);
        assert!(matches!(tab.popup, Some(Popup::Starting { .. })));
    }

    // Pids start over after a reboot, so a `first-pass` file left by an
    // earlier run can hold this child's pid. Dated before the start, it does
    // not close the popup.
    #[test]
    fn a_first_pass_stamp_dated_before_the_start_leaves_the_starting_popup_up() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-starting-old-stamp");
        let stamp = repo.first_pass_file();
        let mut tab = DispatchTab::default();
        tab.started(
            Ok(stand_in(&format!(
                "echo $$ > '{}.tmp' && mv '{}.tmp' '{}'; exec sleep 30",
                stamp.display(),
                stamp.display(),
                stamp.display()
            ))),
            std::time::SystemTime::now() + std::time::Duration::from_secs(3600),
        );
        for _ in 0..500 {
            if stamp.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(stamp.exists(), "the stand-in dispatcher stamped its pass");
        tab.reap(&repo);
        assert!(matches!(tab.popup, Some(Popup::Starting { .. })));
    }

    // A child that ends before its first pass puts `Ended` in the popup's
    // place; one stopped by `enter` just takes the popup away.
    #[test]
    fn a_child_ending_first_replaces_the_starting_popup() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-starting-ended");
        crate::mux::force_headless_for_test();
        let mut tab = DispatchTab::default();
        tab.started(
            Ok(stand_in("echo refused >&2; exit 1")),
            std::time::SystemTime::now(),
        );
        for _ in 0..500 {
            tab.reap(&repo);
            if tab.child.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(matches!(tab.popup, Some(Popup::Ended(_))));

        let mut tab = DispatchTab::default();
        tab.started(Ok(stand_in("exec sleep 30")), std::time::SystemTime::now());
        let pipelines = Pipelines::builtin();
        tab.enter(&repo, &pipelines, &repo.root);
        assert!(
            tab.popup.is_none(),
            "nothing is running, so nothing is asked"
        );
        assert!(stopping(&tab));
        for _ in 0..500 {
            tab.reap(&repo);
            if tab.child.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(tab.child.is_none());
        assert!(tab.popup.is_none());
    }

    /// A dispatch tab with a stand-in child running, as `enter` would have
    /// left it — see [`super::super::dispatcher::Dispatcher::stand_in`].
    fn running_tab() -> DispatchTab {
        DispatchTab {
            child: Some(super::super::dispatcher::Dispatcher::stand_in(
                "exec sleep 30",
            )),
            ..Default::default()
        }
    }

    fn stopping(tab: &DispatchTab) -> bool {
        tab.child.as_ref().is_some_and(|child| child.stopping())
    }

    // `enter` over a running dispatcher with a command step running asks how
    // to stop it, and `esc` leaves it running.
    #[cfg(unix)]
    #[test]
    fn enter_over_a_running_dispatcher_asks_and_esc_leaves_it_running() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-stop-esc");
        crate::mux::force_headless_for_test();
        crate::status::testutil::add(&repo, "login", &[], Some("handover"));
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        runs.start(
            &key,
            "sleep 30",
            &repo.root,
            &std::collections::BTreeMap::new(),
        )
        .unwrap();
        let pipelines = Pipelines::builtin();
        let mut tab = running_tab();
        tab.enter(&repo, &pipelines, &repo.root);
        assert!(matches!(tab.popup, Some(Popup::Stop(_))));
        assert!(
            tab.popup.as_ref().unwrap().panel()[0]
                .starts_with(&format!("{TOP_LEFT}─ stop dispatching "))
        );
        assert!(!stopping(&tab), "nothing is stopped before it is answered");

        // A key the popup does not read leaves it up.
        tab.answer(&repo, &pipelines, &repo.root, Key::Char('q'));
        assert!(matches!(tab.popup, Some(Popup::Stop(_))));

        tab.answer(&repo, &pipelines, &repo.root, Key::Esc);
        assert!(tab.popup.is_none());
        assert!(!stopping(&tab));
        assert!(tab.dispatching());
        runs.stop(&key);
    }

    // With no agent lane or command step running and nothing queued, `enter`
    // stops the dispatcher at once and asks nothing. A task past `queued` that
    // is not running — here one parked on `paused` — does not count.
    #[cfg(unix)]
    #[test]
    fn enter_with_no_step_running_stops_at_once_and_opens_no_popup() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-stop-idle");
        crate::mux::force_headless_for_test();
        crate::status::testutil::add(&repo, "login", &[], Some(crate::pipeline::PAUSED));
        let pipelines = Pipelines::builtin();
        let mut tab = running_tab();
        tab.enter(&repo, &pipelines, &repo.root);
        assert!(
            tab.popup.is_none(),
            "{:?}",
            tab.popup.as_ref().map(Popup::panel)
        );
        assert!(stopping(&tab));
    }

    // With no step running but a task queued, `enter` asks before it stops,
    // naming the count, and `esc` leaves the dispatcher running.
    #[cfg(unix)]
    #[test]
    fn enter_with_a_task_queued_asks_and_esc_leaves_it_running() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-stop-queued-esc");
        crate::mux::force_headless_for_test();
        crate::status::testutil::add(&repo, "login", &[], None);
        let pipelines = Pipelines::builtin();
        let mut tab = running_tab();
        tab.enter(&repo, &pipelines, &repo.root);
        assert!(
            matches!(
                tab.popup,
                Some(Popup::StopQueued {
                    queued: 1,
                    cursor: 0
                })
            ),
            "{:?}",
            tab.popup.as_ref().map(Popup::panel)
        );
        let panel = tab.popup.as_ref().unwrap().panel().join("\n");
        assert!(
            panel.contains("1 task is queued and will not start."),
            "{panel}"
        );
        assert!(panel.contains("> stop dispatching"), "{panel}");
        assert!(!stopping(&tab), "nothing is stopped before it is answered");

        tab.answer(&repo, &pipelines, &repo.root, Key::Char('q'));
        assert!(matches!(tab.popup, Some(Popup::StopQueued { .. })));

        tab.answer(&repo, &pipelines, &repo.root, Key::Esc);
        assert!(tab.popup.is_none());
        assert!(!stopping(&tab));
        assert!(tab.dispatching());
        assert_eq!(repo.task("login").unwrap().stage(), "queued");
    }

    // The queued stop popup's first answer stops the dispatcher; its second,
    // `keep it running`, closes the popup and leaves it running.
    #[cfg(unix)]
    #[test]
    fn the_queued_stop_popup_stops_on_its_first_answer_and_keeps_on_its_second() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-stop-queued-answer");
        crate::mux::force_headless_for_test();
        crate::status::testutil::add(&repo, "login", &[], None);
        crate::status::testutil::add(&repo, "logout", &["login"], None);
        let pipelines = Pipelines::builtin();

        let mut tab = running_tab();
        tab.enter(&repo, &pipelines, &repo.root);
        let panel = tab.popup.as_ref().unwrap().panel().join("\n");
        assert!(
            panel.contains("2 tasks are queued and will not start."),
            "{panel}"
        );
        tab.answer(&repo, &pipelines, &repo.root, Key::Down);
        let panel = tab.popup.as_ref().unwrap().panel().join("\n");
        assert!(panel.contains("> keep it running"), "{panel}");
        tab.answer(&repo, &pipelines, &repo.root, Key::Enter);
        assert!(tab.popup.is_none());
        assert!(!stopping(&tab));
        assert!(tab.dispatching());

        tab.enter(&repo, &pipelines, &repo.root);
        tab.answer(&repo, &pipelines, &repo.root, Key::Enter);
        assert!(
            tab.popup.is_none(),
            "{:?}",
            tab.popup.as_ref().map(Popup::panel)
        );
        assert!(stopping(&tab));
        assert_eq!(repo.task("login").unwrap().stage(), "queued");
        assert_eq!(repo.task("logout").unwrap().stage(), "queued");
    }

    // When the queue cannot be read, nothing says no step is running, so
    // `enter` asks rather than stopping at once.
    #[cfg(unix)]
    #[test]
    fn enter_asks_when_what_is_running_cannot_be_read() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-stop-unread");
        crate::mux::force_headless_for_test();
        // A file where the queue directory belongs makes reading it fail.
        let queue = repo.queue_dir();
        std::fs::remove_dir_all(&queue).unwrap();
        std::fs::write(&queue, "").unwrap();
        assert!(repo.tasks().is_err());
        let mut tab = running_tab();
        tab.enter(&repo, &Pipelines::builtin(), &repo.root);
        assert!(matches!(tab.popup, Some(Popup::Stop(_))));
        assert!(!stopping(&tab));
    }

    // `enter` on the popup stops the child and touches no task; a second
    // `enter` while that stop is under way does nothing.
    #[cfg(unix)]
    #[test]
    fn enter_on_the_stop_popup_stops_the_child_and_changes_no_task() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-stop-enter");
        crate::status::testutil::add(&repo, "login", &[], Some("handover"));
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        runs.start(
            &key,
            "sleep 30",
            &repo.root,
            &std::collections::BTreeMap::new(),
        )
        .unwrap();
        let pipelines = Pipelines::builtin();
        let mut tab = running_tab();
        tab.enter(&repo, &pipelines, &repo.root);
        tab.answer(&repo, &pipelines, &repo.root, Key::Enter);
        assert!(tab.popup.is_none());
        assert!(stopping(&tab));
        assert_eq!(runs.state(&key), crate::command_step::RunState::Running);
        assert_eq!(repo.task("login").unwrap().stage(), "handover");

        tab.enter(&repo, &pipelines, &repo.root);
        assert!(tab.popup.is_none(), "a stop under way asks nothing again");
        runs.stop(&key);
    }

    // The stop popup's second answer interrupts what is running, parks it
    // with the stop's mark, then stops the child. `i`, the letter that used
    // to answer it, does nothing.
    #[cfg(unix)]
    #[test]
    fn interrupting_from_the_stop_popup_parks_and_stops() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-stop-i");
        crate::status::testutil::add(&repo, "login", &[], Some("handover"));
        let runs = crate::command_step::Runs::new(&repo.commands_dir());
        let key = crate::command_step::Runs::key("handover", "login");
        runs.start(
            &key,
            "sleep 30",
            &repo.root,
            &std::collections::BTreeMap::new(),
        )
        .unwrap();
        let pipelines = Pipelines::builtin();
        let mut tab = running_tab();
        tab.enter(&repo, &pipelines, &repo.root);
        tab.answer(&repo, &pipelines, &repo.root, Key::Char('i'));
        assert!(matches!(tab.popup, Some(Popup::Stop(0))));
        assert!(!stopping(&tab), "a letter answers nothing");
        tab.answer(&repo, &pipelines, &repo.root, Key::Down);
        let panel = tab.popup.as_ref().unwrap().panel().join("\n");
        assert!(panel.contains("> interrupt them now"), "{panel}");
        tab.answer(&repo, &pipelines, &repo.root, Key::Enter);
        assert!(
            tab.popup.is_none(),
            "{:?}",
            tab.popup.as_ref().map(Popup::panel)
        );
        assert!(stopping(&tab));
        assert_ne!(runs.state(&key), crate::command_step::RunState::Running);
        let task = repo.task("login").unwrap();
        assert_eq!(task.stage(), crate::pipeline::PAUSED);
        assert!(task.front.parked_by_stop);
        runs.stop(&key);
    }

    // While a board menu or confirm panel is open it reads every key: `2`
    // there is the menu's to ignore, not the shell's, so the screen stays on
    // the board rather than opening the queue tab.
    #[test]
    fn an_open_board_panel_keeps_the_digits_from_the_shell() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-panel");
        crate::status::testutil::add(&repo, "wire", &[], None);
        let frames = drive_host(&repo, "1o2");
        let last = frames.last().unwrap();
        assert!(last.contains("> open"), "the menu is still up: {last}");
        // Either title the queue tab draws, whichever of its panes has focus.
        assert!(
            !["─ groups", "─ [groups]"].iter().any(|t| last.contains(t)),
            "{last}"
        );
    }

    // Once the panel is answered — `unqueue` picked from the menu, then
    // `enter`, which carries the unqueue out — the board is at rest again
    // and `2` is the shell's: it reaches the queue tab.
    #[test]
    fn an_answered_board_panel_gives_the_digits_back() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-host-panel-answered");
        crate::status::testutil::add(&repo, "wire", &[], None);
        let frames = drive_host(&repo, "1o\x1b[B\x1b[B\r\r2");
        let last = frames.last().unwrap();
        assert!(last.contains("─ [groups]"), "{last}");
    }

    // A tab with only a message to show keeps it under the strip, ignores
    // every key but the shell's own, and leaves on a tab's digit.
    #[test]
    fn message_tab_holds_its_message_until_a_shell_key() {
        let _hosting = Hosting::open(Tab::Eval);
        let mut input = std::io::Cursor::new(b"xj\x1b[D\x1b[C1".to_vec());
        let mut out = Vec::new();
        let leave = message_tab("spoolway eval: no ledger", &mut input, &mut out);
        assert_eq!(leave, Leave::Open(Tab::Dispatch));
        let drawn = plain(&String::from_utf8(out).unwrap());
        assert!(drawn.contains("[1] DISPATCH        [2] QUEUE"), "{drawn}");
        assert!(drawn.contains("spoolway eval: no ledger"), "{drawn}");
    }

    #[test]
    fn with_no_shell_hosting_nothing_leaves_and_nothing_is_drawn() {
        assert_eq!(leave_on(Key::Char('1')), None);
        assert_eq!(leave_on(Key::Char('q')), None);
        assert!(strip().is_empty());
        assert_eq!(strip_rows(), 0);
        assert!(quit_hint().is_empty());
    }

    #[test]
    fn hosting_a_tab_makes_the_digits_and_q_leave_until_it_is_dropped() {
        {
            let _hosting = Hosting::open(Tab::Routines);
            assert_eq!(leave_on(Key::Char('1')), Some(Leave::Open(Tab::Dispatch)));
            assert_eq!(leave_on(Key::Char('q')), Some(Leave::Quit));
            assert_eq!(leave_on(Key::Left), None);
            assert_eq!(leave_on(Key::Right), None);
            assert_eq!(leave_on(Key::Tab), None);
            assert_eq!(strip_rows(), 3);
            let strip = strip();
            assert_eq!(strip.len(), 3);
            assert_eq!(strip[0], "");
            assert!(plain(&strip[1]).contains("[3] ROUTINES"), "{:?}", strip[1]);
            assert_eq!(strip[2], "");
        }
        assert_eq!(hosted(), None);
    }

    /// `board-reader-thread`'s "how to see it": a cursor move on the
    /// dispatch tab — `↓`, which never opens a panel — should draw the next
    /// frame from what `status::Reader` already has in memory, starting no
    /// process and reading no task file on the key's own thread to get it.
    ///
    /// Counted through [`crate::repo::runs_here_under`] and
    /// [`crate::status::queue_reads_here_under`], scoped to this test's own
    /// `repo` and to this test's own thread. The key still wakes the reader,
    /// whose reading may land at any moment during the test; that work is
    /// the reader thread's, which the key never waits for, so it is not
    /// counted against the key.
    #[test]
    fn a_cursor_key_on_the_dispatch_tab_draws_without_starting_a_process() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-cursor-key-no-process");
        crate::status::testutil::add(&repo, "demo", &[], None);
        let pipelines = Pipelines::builtin();

        let mut board = crate::status::Board::for_test();
        let tab = DispatchTab::default();
        let mut writer = crate::screen::frame_writer::FrameWriter::new();
        let mut out = Vec::new();

        draw_board(
            &repo,
            &pipelines,
            &mut board,
            &tab,
            crate::screen::pane_size(),
            &mut writer,
            &mut out,
        );
        let runs_after_first = crate::repo::runs_here_under(&repo.root);
        let reads_after_first = crate::status::queue_reads_here_under(&repo.queue_dir());
        assert!(
            runs_after_first >= 1,
            "the first frame should have started the backend at least once: {runs_after_first}"
        );
        assert!(
            reads_after_first >= 1,
            "the first frame should have read the queue at least once: {reads_after_first}"
        );

        board.on_key(&repo, &pipelines, Key::Down).unwrap();
        board.wake_reader();
        draw_board_from_memory(
            &repo,
            &pipelines,
            &mut board,
            &tab,
            crate::screen::pane_size(),
            &mut writer,
            &mut out,
        );

        assert_eq!(
            crate::repo::runs_here_under(&repo.root),
            runs_after_first,
            "a cursor key should draw the board from memory, but a process \
             was started for it"
        );
        assert_eq!(
            crate::status::queue_reads_here_under(&repo.queue_dir()),
            reads_after_first,
            "a cursor key should draw the board from memory, but a task \
             file was read for it"
        );
    }

    /// The same bug as
    /// [`a_cursor_key_on_the_dispatch_tab_draws_without_starting_a_process`],
    /// for a key read while one of the tab's own popups is open and reading
    /// keys — the dispatch tab's `Popup::Stop`, here, answered with a key
    /// ([`Key::Char('z')`]) that `DispatchTab::answer` does not recognise
    /// and so leaves the popup open exactly as it was.
    #[test]
    fn a_key_typed_inside_an_open_popup_draws_without_starting_a_process() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-popup-key-no-process");
        crate::status::testutil::add(&repo, "demo", &[], None);
        let pipelines = Pipelines::builtin();

        let mut board = crate::status::Board::for_test();
        let mut tab = DispatchTab {
            popup: Some(Popup::Stop(0)),
            ..Default::default()
        };
        let mut writer = crate::screen::frame_writer::FrameWriter::new();
        let mut out = Vec::new();

        draw_board(
            &repo,
            &pipelines,
            &mut board,
            &tab,
            crate::screen::pane_size(),
            &mut writer,
            &mut out,
        );
        let runs_after_first = crate::repo::runs_here_under(&repo.root);
        let reads_after_first = crate::status::queue_reads_here_under(&repo.queue_dir());
        assert!(
            runs_after_first >= 1,
            "the first frame should have started the backend at least once: {runs_after_first}"
        );
        assert!(
            reads_after_first >= 1,
            "the first frame should have read the queue at least once: {reads_after_first}"
        );
        assert!(
            tab.popup.is_some(),
            "the popup should still be open going into the key"
        );

        tab.answer(&repo, &pipelines, &repo.root, Key::Char('z'));
        assert!(
            tab.popup.is_some(),
            "`z` answers nothing on the stop popup and should leave it open"
        );
        board.wake_reader();
        draw_board_from_memory(
            &repo,
            &pipelines,
            &mut board,
            &tab,
            crate::screen::pane_size(),
            &mut writer,
            &mut out,
        );

        assert_eq!(
            crate::repo::runs_here_under(&repo.root),
            runs_after_first,
            "a key answered inside an open popup should draw the board from \
             memory, but a process was started for it"
        );
        assert_eq!(
            crate::status::queue_reads_here_under(&repo.queue_dir()),
            reads_after_first,
            "a key answered inside an open popup should draw the board from \
             memory, but a task file was read for it"
        );
    }

    /// Every key on the dispatch tab still asks for a fresh reading, as it
    /// did when it read on its own thread: three `↓` typed into the tab's
    /// own loop must leave the reader thread reading. Only the first frame
    /// reads on this thread.
    #[test]
    fn keys_on_the_dispatch_tab_wake_the_reader() {
        let (repo, _root_guard) = crate::status::testutil::fixture("shell-keys-wake-the-reader");
        crate::status::testutil::add(&repo, "demo", &[], None);
        let pipelines = Pipelines::builtin();

        let mut board = crate::status::Board::for_test();
        let mut tab = DispatchTab::default();
        let mut writer = crate::screen::frame_writer::FrameWriter::new();
        // Three `↓` and then nothing, which ends the tab the way input
        // running out always does.
        let mut input = std::io::Cursor::new(b"\x1b[B\x1b[B\x1b[B".to_vec());
        let mut out = Vec::new();

        let leave = dispatch_tab(
            &repo,
            &pipelines,
            &repo.root,
            &mut board,
            &mut tab,
            &mut writer,
            &mut input,
            &mut out,
        )
        .unwrap();
        assert!(matches!(leave, Leave::Quit));
        let here = crate::repo::runs_here_under(&repo.root);

        // The reader runs at its own pace; give it time to land.
        let deadline = Instant::now() + Duration::from_secs(10);
        while crate::repo::runs_under(&repo.root) == here && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            crate::repo::runs_under(&repo.root) > here,
            "the keys should have woken the reader into another reading"
        );
    }

    /// An input that reports no byte pending a fixed number of times, and
    /// records how long each wait was asked to last.
    struct Quiet {
        waits: std::cell::RefCell<Vec<Duration>>,
        quiet_for: usize,
        keys: std::io::Cursor<Vec<u8>>,
    }

    impl std::io::Read for Quiet {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.keys.read(buf)
        }
    }

    impl PollableRead for Quiet {
        fn byte_pending(&self, timeout: Duration) -> bool {
            let mut waits = self.waits.borrow_mut();
            waits.push(timeout);
            waits.len() > self.quiet_for
        }
    }

    /// An idle tab waits out the time to its own tick in one go and runs its
    /// idle step once per wait, so a quiet second is one wakeup rather than a
    /// run of short slices.
    #[test]
    fn wait_key_woken_sleeps_until_the_tick_not_in_short_slices() {
        let mut input = Quiet {
            waits: Default::default(),
            quiet_for: 2,
            keys: std::io::Cursor::new(b"q".to_vec()),
        };
        let mut idles = 0;
        let key = wait_key_woken(
            &mut input,
            None,
            || Duration::from_millis(900),
            || idles += 1,
        );

        assert_eq!(key, Some(Key::Char('q')));
        assert_eq!(idles, 2);
        assert_eq!(*input.waits.borrow(), vec![Duration::from_millis(900); 3]);
    }
}
