//! The command surface.
//!
//! Everything the pipeline does deterministically is reachable from here, so
//! that a skill or a role's prompt can say "run this command" instead of
//! describing the procedure in prose an LLM has to re-derive every time.

use std::convert::Infallible;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "spoolway",
    version,
    about = "Local-first agent pipeline: a background dispatcher over local worker lanes",
    long_about = None,
)]
pub struct Cli {
    /// Repo to operate on. Defaults to the current directory's project.
    #[arg(long, short = 'C', global = true, value_name = "DIR")]
    pub repo: Option<PathBuf>,

    /// Machine-readable output, where the command supports it.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

// One of these exists per process; the spread between variants is the args
// structs, and boxing them would buy nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Set up `.spoolway/` in a repo: config, the default pipeline, and prompts.
    Init(InitArgs),

    /// Install the newer binary, and nothing else.
    #[command(long_about = "Install the newer binary, and nothing else.\n\n\
        Checks npm, or Homebrew on a Homebrew install, for a newer release, and if there is \
        one and this install can take it, runs `npm install -g spoolway@<version> \
        --ignore-scripts` (or `brew upgrade marvingygas/tap/spoolway`) and hands over to the \
        new binary. Runs from any directory, project or not — installing a binary is a fact \
        about this machine's `PATH`, not about any project.\n\n\
        `spoolway sync` is what brings a project's own files forward — `config.toml`, every \
        tracked pipeline file, installed skills. See `spoolway sync --help`.")]
    Update(UpdateArgs),

    /// Take what a newer spoolway writes, without touching what you wrote.
    #[command(
        long_about = "Take what a newer spoolway writes, without touching what you wrote.\n\n\
        Three things are brought forward. `config.toml` keeps your values and has every \
        comment and the list of written-down settings around them rewritten. Each pipeline \
        file's fenced key reference — documentation of this binary's contract, not anything \
        you meant — is refreshed in place, with every other line copied through unread. The \
        old `.gitignore` block spoolway used to manage is removed. Skills for every provider \
        you have installed are refreshed too, in this project and in your user folder.\n\n\
        A skill, key reference or config reference table is rewritten only when it is a copy \
        some spoolway shipped. One that is not was written by a newer spoolway or edited by \
        hand, so it is refused and left alone; `--replace` takes this spoolway's copy over it \
        anyway.\n\n\
        Prompts, their assets, and task skeletons are not touched, ever. They are prose a \
        project owns outright, with nothing generated inside them; `spoolway pipeline check` \
        is what tells you when one names a command this binary no longer has, and `--replace` \
        is how to take a shipped one back on purpose.\n\n\
        `init` is still how a project starts. `spoolway update` is how the binary itself \
        keeps up; this is how its files do."
    )]
    Sync(SyncArgs),

    /// Read the release notes embedded in this binary.
    WhatsNew(WhatsNewArgs),

    /// Refresh the cached "latest published version" answer, and print nothing.
    ///
    /// Not a verb anybody types. `spoolway` spawns this, detached, when the
    /// cached answer has gone stale — which is what keeps the version check off
    /// the command path entirely. See [`crate::release`].
    #[command(name = crate::release::REFRESH_COMMAND, hide = true)]
    VersionCheck,

    /// Bare `spoolway` in a terminal: the one screen, with its dispatch,
    /// queue, routines, overrides and eval tabs — see
    /// [`crate::screen::shell`].
    ///
    /// Skipped by the parser, so nobody can type it: [`parse`] is the only
    /// thing that ever builds it, and only when no command was typed at all.
    #[command(skip)]
    Screen,

    /// Install pipeline skills and agent definitions for a coding agent.
    Install(InstallArgs),

    /// Run the pipeline: a loop that prints a line per pass until the queue empties.
    Dispatch(DispatchArgs),

    /// Read the model price table, or refresh it from litellm.
    #[command(
        long_about = "Every model an agent step of this project's pipelines names, resolved.\n\n\
            Resolution is this project's own `[models]` table first, by glob, then litellm's \
            refreshed and vendored tables by exact name, then nothing — a model in none is `unknown`, never \
            free. `spoolway doctor` reports the same gap; this is where to see it in full.\n\n\
            Nothing here estimates a price. Set a project override with:\n  \
            spoolway config set models.'<model-glob>'.input <usd per 1M>"
    )]
    Models {
        #[command(subcommand)]
        command: Option<ModelsCommand>,
    },

    /// Read the lane ledger: by group, task, pipeline, step or version.
    Eval(EvalArgs),

    /// Write this host's ledger as one CSV file, and its finished task files, into the shared folder.
    #[command(long_about = "Writes the whole ledger, one row per line, to \
            `<dir>/<person>/<hostname>-<id>/<repo>.csv` under `[shared] dir`, so a team can \
            read everyone's spend, pass rate and time in a spreadsheet without spoolway.\n\n\
            Every finished task file in the project's archive is copied as written into \
            `<dir>/<person>/<hostname>-<id>/<repo>/tasks/`, with the lane text and absolute \
            paths it holds. The first publish copies the whole archive, and a task the local \
            sweep deletes stays in the share. Each host writes paths of its own, so hosts can \
            publish into one folder without meeting. A project \
            with no `origin` remote is not published. With `[shared] dir` blank or `enabled = \
            false`, nothing is written.")]
    Publish,

    /// Report the outcome of a step. This is what prompts call when done.
    Report(ReportArgs),

    /// Hand a task's change over with git and `gh` — no model, no rebase.
    ///
    /// Run in a task's worktree, in order: commits what is uncommitted,
    /// squashes the branch to one commit, pushes with `--force-with-lease`,
    /// opens the pull request against the branch the worktree was cut from
    /// (or reuses the one already there), and registers the GitHub stack.
    /// Never merges anything — landing is a person's call.
    Stack(StackArgs),

    /// Carry a stopped task on, reading off `task.stage()` which kind of stop
    /// it is so you don't have to.
    ///
    /// A task on `blocked` resumes the step it stopped on. A task on `paused`
    /// finished a gated step and is waiting for you to let it past —
    /// this sends it where the held outcome points: the step's `on_pass` for
    /// a pass, its `on_fail` for a fail. `--stage`
    /// overrides that route by hand, and still works on a paused task:
    /// naming a step is you choosing where it goes, gate or no gate.
    Resume(ResumeArgs),

    /// Start the step a task is on over, with a conversation of its own.
    ///
    /// Ends every lane the task owns, running or stopped, and sends
    /// the task back to that same step. The step's conversation is discarded:
    /// the new lane is briefed from scratch, whatever `session:` the step
    /// declares, and is told the worktree is not clean. Nothing in the
    /// worktree is touched. Use it when a conversation cannot do the work.
    /// On a step that declares `session: true`, `resume` would walk back into
    /// it; on any other step `resume` also opens a fresh conversation.
    ///
    /// On a step that runs a command there is no conversation. A command
    /// still running is stopped, with everything it started, and the step
    /// runs again from the start.
    ///
    /// Accepts a task that is running, paused or blocked. A task that is
    /// still queued, finished or held by a hook is refused, with what to do
    /// instead.
    Restart(RestartArgs),

    /// Read what a lane has been doing, answer it, or open its session.
    ///
    /// Bare, or given only a lane name, this reads it — the model-free answer
    /// to "what is it up to", no inference, the way looking at a pane costs
    /// nothing. Under a multiplexer a lane's output is in its pane and this
    /// reads that; headless it is the lane's log, which outlives the lane so
    /// a finished task can still be looked into. Omit the lane too and it
    /// lists the lanes there are.
    ///
    /// `-m` answers a lane that ended its turn on a question for you. Under a
    /// multiplexer you would type into the lane's pane and never need this;
    /// headless there is no pane, so this is how the answer gets in — the
    /// lane's session is resumed with your words and it carries on from where
    /// it asked. Not what a gate uses: a gated lane asks nothing, it reports,
    /// and the approval you give afterwards is `spoolway resume`.
    ///
    /// `--attach` opens the lane's session in this terminal, ready to type
    /// into — the interactive counterpart of `-m`: instead of sending one
    /// line, the lane's own session is reopened here with its whole
    /// conversation. Under a multiplexer the lane's pane already holds the
    /// session, and this says where it is.
    Lane(LaneArgs),

    /// Work with the task queue. Bare `spoolway`'s queue tab is the screen;
    /// this prints its usage with no subcommand.
    #[command(subcommand)]
    Queue(QueueCommand),

    /// Print or validate the task contract.
    #[command(subcommand)]
    Task(TaskCommand),

    /// Read one issue out of this project's own tracker.
    #[command(subcommand)]
    Issue(IssueCommand),

    /// Inspect or validate the pipeline definitions.
    #[command(subcommand)]
    Pipeline(PipelineCommand),

    /// Ask what agent CLIs this spoolway can run, and check one against its row.
    #[command(subcommand)]
    Agent(AgentCommand),

    /// Write and check the prompts that steps run.
    #[command(subcommand)]
    Prompt(PromptCommand),

    /// Work with groups — the `group:` a task's frontmatter carries.
    #[command(subcommand)]
    Group(GroupCommand),

    /// Read cron jobs — routines the dispatcher runs on a schedule.
    /// Bare `spoolway`'s routines tab is the screen a person writes a job
    /// from; this prints its usage with no subcommand.
    #[command(subcommand)]
    Jobs(JobsCommand),

    /// Read or write single config values non-interactively.
    #[command(subcommand)]
    Config(ConfigCommand),

    /// Manage the patch layer `pipeline override`, `prompt override` and
    /// `config override` write into.
    #[command(subcommand)]
    Override(OverrideCommand),

    /// Print or validate the task, lane-prompt and PR shapes.
    #[command(subcommand)]
    Template(TemplateCommand),

    /// Print the environment an issue-tracking hook is handed.
    #[command(subcommand)]
    Hook(HookCommand),

    /// Check that everything the configured pipeline needs is actually present.
    Doctor(DoctorArgs),

    /// This plugin's own keybindings — written straight into herdr's
    /// `config.toml`, since herdr has no manifest key section to declare
    /// them in.
    #[command(subcommand)]
    Herdr(HerdrCommand),
}

/// `spoolway herdr bind`/`unbind`.
#[derive(Debug, Subcommand)]
pub enum HerdrCommand {
    /// Print the three `[[keys.command]]` blocks this writes, then write them
    /// once confirmed. A key already bound — to this or to anything else —
    /// is skipped, never overwritten.
    Bind(HerdrKeysArgs),

    /// The reverse of `bind`: remove only the blocks whose command names
    /// this plugin's binary, leaving every other block untouched.
    Unbind(HerdrKeysArgs),
}

#[derive(Debug, Args)]
pub struct HerdrKeysArgs {
    /// Answer the confirmation yes without asking — for a script, or a
    /// terminal nobody is at.
    #[arg(long)]
    pub yes: bool,
}

/// How much of the check-up to print.
#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// List every check that ran, not only the failures and the notes.
    #[arg(long, short)]
    pub verbose: bool,

    /// Skip opening a throwaway pane to prove a lane can really start.
    ///
    /// Every other check still runs. For a machine where that pane is slow
    /// or noisy to open — CI, say — but the rest of `doctor` is still worth
    /// running.
    #[arg(long)]
    pub no_live: bool,

    /// Open the throwaway pane even when this process is not inside the
    /// herdr session it would open it in.
    ///
    /// `doctor` otherwise skips the pane check there on its own: a herdr
    /// server answers from any shell, with or without `HERDR_*` set, so
    /// without this flag the only way to run the check at all is from
    /// inside the pane whose herdr it would open in. Conflicts with
    /// `--no-live`, which skips the same check the other way.
    #[arg(long, conflicts_with = "no_live")]
    pub live: bool,
}

/// Operations on the model price table.
#[derive(Debug, Subcommand)]
pub enum ModelsCommand {
    /// Fetch litellm's current prices and replace the refreshed table.
    Refresh(ModelsRefreshArgs),
}

/// Where `models refresh` writes the distilled table.
#[derive(Debug, Args)]
pub struct ModelsRefreshArgs {
    /// Replace this checkout's vendored table instead of the machine-wide one.
    #[arg(long)]
    pub vendor: bool,
}

/// The top-level help, grouped by who types the command and why.
///
/// clap has no per-subcommand heading — `Arg::help_heading` groups flags, and
/// `Command::subcommand_help_heading` renames the one "Commands:" title for the
/// whole list. So the grouping lives here as data, and [`command`] renders the
/// listing from it. A command missing from this table is a compile-time-green
/// but test-red mistake; see the tests at the bottom of this file.
pub const HELP_GROUPS: &[(&str, &[&str])] = &[
    (
        "Your work:",
        &[
            "queue", "group", "issue", "dispatch", "jobs", "eval", "publish",
        ],
    ),
    ("When something needs you:", &["lane", "resume", "restart"]),
    (
        "Shaping the project:",
        &[
            "pipeline", "prompt", "agent", "task", "config", "models", "override", "template",
            "hook",
        ],
    ),
    (
        "Setting up:",
        &[
            "init",
            "install",
            "update",
            "sync",
            "whats-new",
            "doctor",
            "herdr",
        ],
    ),
    ("Called by lanes, not by you:", &["report", "stack"]),
];

/// The help layout, with the grouped listing standing in for clap's own
/// "Commands:" block. `{after-help}` is where [`command`] puts that listing,
/// and it sits before the options the way clap's own listing does.
const HELP_TEMPLATE: &str = "\
{about-with-newline}
{usage-heading} {usage}{after-help}
Options:
{options}";

/// The parser, with the top level's command listing grouped by [`HELP_GROUPS`].
///
/// Every real subcommand is hidden from clap's own listing, and the listing is
/// written out group by group instead. Hiding changes nothing but this one
/// screen: each command still parses, and `spoolway <command> --help` is
/// untouched.
pub fn command() -> clap::Command {
    use clap::CommandFactory;

    let base = Cli::command();
    let listing = grouped_listing(&base);
    let names: Vec<String> = base
        .get_subcommands()
        .filter(|sc| !sc.is_hide_set())
        .map(|sc| sc.get_name().to_string())
        .collect();
    let mut cmd = base;
    for name in names {
        cmd = cmd.mut_subcommand(name, |sc| sc.hide(true));
    }
    cmd.help_template(HELP_TEMPLATE)
        .after_help(listing)
        // Hiding every subcommand also drops `<COMMAND>` from the generated
        // usage line, so it is written out here instead.
        .override_usage("spoolway [OPTIONS] <COMMAND>")
}

/// Parse the command line through [`command`], so the grouped help is what
/// `spoolway --help` prints.
///
/// No command at all, with stdout on a terminal, is [`Command::Screen`]. Off a
/// terminal — `spoolway | cat`, a script — it is exactly what it was before
/// the screen existed: clap's own refusal, which prints the grouped help and
/// exits 2.
pub fn parse() -> Cli {
    use clap::FromArgMatches;
    use std::io::IsTerminal;

    let base = command();
    if std::io::stdout().is_terminal()
        && let Some(cli) = bare(&base, std::env::args_os())
    {
        return cli;
    }
    let mut cmd = base.clone();
    let matches = match cmd.try_get_matches_from_mut(std::env::args_os()) {
        Ok(matches) => matches,
        Err(err) => with_renamed_flag(err, &mut cmd).exit(),
    };
    match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(err) => err.exit(),
    }
}

/// Flags that were renamed, as `(command, old, new)`. The old spelling is
/// gone, not an alias: a script passing it is refused, so it learns the new
/// name instead of running on a word the help no longer explains.
const RENAMED_FLAGS: &[(&str, &str, &str)] = &[("eval", "--per-run", "--per-task")];

/// `err` with the tip a renamed flag deserves. clap only suggests a flag
/// whose spelling is close to the one typed, and `--per-run` is too far from
/// `--per-task` for it, so the refusal would name no way forward. This adds
/// the tip and the usage line clap draws when it does find one itself.
/// Only an error from the command that had the flag gets the tip: `lane` or
/// the top level never had `--per-run`, so pointing either at `--per-task`
/// would name a flag it does not take. `cmd` must be the command `err` came
/// from, so the usage line names the binary the way the rest of the error
/// does.
fn with_renamed_flag(mut err: clap::Error, cmd: &mut clap::Command) -> clap::Error {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    use std::fmt::Write as _;

    if err.kind() != ErrorKind::UnknownArgument || err.get(ContextKind::SuggestedArg).is_some() {
        return err;
    }
    let Some(ContextValue::String(typed)) = err.get(ContextKind::InvalidArg) else {
        return err;
    };
    let Some(&(name, _, new)) = RENAMED_FLAGS.iter().find(|(_, old, _)| old == typed) else {
        return err;
    };
    cmd.build();
    let Some(bin) = cmd.find_subcommand(name).and_then(|sc| sc.get_bin_name()) else {
        return err;
    };
    // The error carries no field naming the subcommand it came from; the
    // usage line clap already drew is the one place that does, as
    // `Usage: <bin name> [OPTIONS]`. The space or end after the name keeps a
    // command whose name merely starts with this one from matching.
    let failed_in_named = match err.get(ContextKind::Usage) {
        Some(ContextValue::StyledStr(drawn)) => drawn
            .to_string()
            .strip_prefix("Usage: ")
            .and_then(|rest| rest.strip_prefix(bin))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' ')),
        _ => false,
    };
    if !failed_in_named {
        return err;
    }
    let styles = cmd.get_styles();
    let (title, literal) = (styles.get_usage(), styles.get_literal());
    let mut usage = clap::builder::StyledStr::new();
    let _ = write!(
        usage,
        "{title}Usage:{title:#} {literal}{bin}{literal:#} {literal}{new}{literal:#}"
    );
    err.insert(
        ContextKind::SuggestedArg,
        ContextValue::String(new.to_string()),
    );
    err.insert(ContextKind::Usage, ContextValue::StyledStr(usage));
    err
}

/// `argv` as [`Command::Screen`] when it names no command — only the globals
/// `--repo`/`-C` and `--json`, or nothing at all — and `None` for anything
/// else, including `--help` and `--version`, which the ordinary parse answers.
/// Parsed with the subcommand made optional rather than by reading `argv`
/// by hand, so `-C dir`, `--repo=dir` and every other spelling clap accepts
/// is accepted here too.
fn bare(base: &clap::Command, argv: impl IntoIterator<Item = std::ffi::OsString>) -> Option<Cli> {
    let matches = base
        .clone()
        .subcommand_required(false)
        // The derive sets this beside `subcommand_required` for a required
        // subcommand, and it alone would still turn an empty `argv` into the
        // help screen.
        .arg_required_else_help(false)
        .try_get_matches_from(argv)
        .ok()?;
    if matches.subcommand().is_some() {
        return None;
    }
    Some(Cli {
        repo: matches.get_one::<PathBuf>("repo").cloned(),
        json: matches.get_flag("json"),
        command: Command::Screen,
    })
}

/// The command listing, one block per group, names padded to one column.
fn grouped_listing(base: &clap::Command) -> String {
    let about = |name: &str| -> String {
        base.get_subcommands()
            .find(|sc| sc.get_name() == name)
            .and_then(|sc| sc.get_about())
            .map(|about| about.to_string())
            .unwrap_or_default()
    };

    let width = HELP_GROUPS
        .iter()
        .flat_map(|(_, names)| names.iter())
        .map(|name| name.len())
        .max()
        .unwrap_or(0);

    let mut out = String::new();
    for (heading, names) in HELP_GROUPS {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(heading);
        out.push('\n');
        for name in *names {
            let about = about(name);
            if about.is_empty() {
                out.push_str(&format!("  {name}\n"));
            } else {
                out.push_str(&format!("  {name:<width$}  {about}\n", width = width));
            }
        }
    }
    out
}

/// What one row of `spoolway eval`'s lanes table stands for. The columns
/// naming a row change with it, and `Task` alone adds `CTX PEAK` — every
/// other figure column is the same under every one, which is what lets two
/// `by`s be read side by side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum EvalBy {
    /// A task's `group:` — every run its tasks made.
    Group,
    /// One row per run of a task, named by its routine where it is a
    /// routine's copy, with its pipeline, version and start time.
    Task,
    /// One row per pipeline. What the screen opens on.
    Pipeline,
    /// One row per step, in its pipeline's own walk order.
    Step,
    /// One row per pipeline and `version:`, newest version first.
    Version,
}

impl EvalBy {
    /// Every `by`, in the order the screen's filter panel cycles them —
    /// `pipeline` first, since the screen opens on it: the row then starts
    /// at its left end, with only `→` left to move it.
    pub const ALL: [EvalBy; 5] = [
        EvalBy::Pipeline,
        EvalBy::Step,
        EvalBy::Version,
        EvalBy::Group,
        EvalBy::Task,
    ];

    /// The name a person types after `--by`, and the one the screen's
    /// title, its filter row and an export's file name all spell it with.
    pub fn label(self) -> &'static str {
        match self {
            EvalBy::Group => "group",
            EvalBy::Task => "task",
            EvalBy::Pipeline => "pipeline",
            EvalBy::Step => "step",
            EvalBy::Version => "version",
        }
    }
}

#[derive(Debug, Args)]
#[command(
    long_about = "What each pipeline costs to run, grouped one way at a time.\n\n\
        One row per pipeline by default. `--by` groups the same lanes by group, task, \
        pipeline, step or version instead; the columns naming a row change with it, and \
        --by task alone adds CTX PEAK. A \
        `total` line closes the table with what adds up: distinct TASKS, BLOCKS, TURNS, and the \
        sums of IN, OUT, CACHE R, CACHE W, their four USD columns, USD and TIME. Its TIME is lane time added up, not the \
        calendar time the lanes took. With --per-task the table ends on an `average` line \
        instead: each sum over the table's distinct TASKS, with USD left blank and USD/TASK \
        carrying the average. Read TASKS before believing a figure: a row that has only run a couple of times can \
        swing a long way on luck alone, and the column is there to say so.",
    after_long_help = "\x1b[1mExamples:\x1b[0m\n  \
        spoolway eval --by pipeline               every pipeline\n  \
        spoolway eval --by step --pipeline impl   one pipeline's steps, in walk order\n  \
        spoolway eval --by version                every pipeline version, newest first\n  \
        spoolway eval --by task --since 30d       one row per run of a task\n  \
        spoolway eval --by task --trial <id>      a trial's arms, compared\n\n  \
        spoolway eval --per-task                  each figure over its TASKS\n  \
        spoolway eval --csv > report.csv          the same rows, flat\n\n\
        \x1b[1mReading a row:\x1b[0m\n  \
        TASKS counts every task that touched the row. PASS is the share of lanes that \n  \
        reported pass, and BLOCKS is how many lanes ended blocked. TURNS counts the \n  \
        model's replies in the row's lanes, subagents' included. Each reply re-reads \n  \
        the conversation from the cache, so CACHE R grows with TURNS times context: \n  \
        read TURNS beside CTX AVG to tell which of the two drove it. CTX AVG is the \n  \
        mean of every lane's own peak context reading, each as a share of its model's \n  \
        window. Under --by task alone, CTX PEAK beside it is the highest share any one \n  \
        of the task's lanes reached, and COMPLEXITY is the task's own `complexity:`, \n  \
        the planner's experimental estimate from 1 to 100, or - where it set none. \n  \
        TURNS, IN, OUT, CACHE R, CACHE W, USD and TIME are each the row's total. With \n  \
        --per-task, TURNS/TASK, IN/TASK, OUT/TASK, CACHE R/TASK, CACHE W/TASK, \n  \
        USD/TASK and TIME/TASK are each that total over TASKS. IN USD, OUT USD, \n  \
        CACHE R USD and CACHE W USD price the column before each at today's price \n  \
        table, so together they can differ from USD, which was banked when the lane \n  \
        settled. With --per-task each is divided by TASKS like the rest.\n\n  \
        Every figure is a floor: an agent does not always write every request it makes \n  \
        to its transcript, and what it leaves out is missing here.\n\n\
        \x1b[1mThe last line:\x1b[0m\n  \
        The total line carries distinct TASKS, BLOCKS, TURNS and the sums of IN, \n  \
        OUT, CACHE R, CACHE W, their four USD columns, USD and TIME. Its TIME is \n  \
        lane time added up, not the calendar time the lanes took. With --per-task \n  \
        the line is average: each sum over the table's distinct TASKS, with USD \n  \
        blank and USD/TASK carrying the average. PASS, CTX AVG and CTX PEAK stay \n  \
        blank on either."
)]
pub struct EvalArgs {
    /// What one row stands for. The figure columns are the same under
    /// every one, but for the `CTX PEAK` that `task` alone draws.
    #[arg(long, value_enum, value_name = "BY", default_value_t = EvalBy::Pipeline)]
    pub by: EvalBy,

    /// One group's runs only — the tasks carrying this `group:`.
    #[arg(long = "group", value_name = "GROUP")]
    pub group: Option<String>,

    /// One task's runs only. A trial forks a whole group once per ticked
    /// pipeline, one arm per source task in each copy (`alpha-1`, `beta-1`,
    /// `alpha-2`, …), so this is not how to see a trial side by side — that
    /// is `--by task --trial <id>`.
    #[arg(long, value_name = "ID")]
    pub task: Option<String>,

    /// One pipeline's lanes only.
    #[arg(long, value_name = "NAME")]
    pub pipeline: Option<String>,

    /// One step's lanes only.
    #[arg(long, value_name = "STEP")]
    pub step: Option<String>,

    /// Lanes that ran under this pipeline `version:` only, in `x.y` form.
    #[arg(long = "pipeline-version", value_name = "X.Y")]
    pub pipeline_version: Option<String>,

    /// Start of the window: a duration ago (`24h`, `7d`), a local date, or a
    /// whole month (`2026-08`).
    #[arg(long, value_name = "WHEN")]
    pub since: Option<String>,

    /// End of the window, same forms. A date includes the whole of that day,
    /// a month the whole of that month.
    #[arg(long, value_name = "WHEN")]
    pub until: Option<String>,

    /// Every project spoolway knows about, not just this one.
    #[arg(long, conflicts_with = "project")]
    pub all: bool,

    /// One named project — its directory name, or its path.
    #[arg(long, value_name = "NAME")]
    pub project: Option<String>,

    /// One trial's arms only. With `--by task`, one row per arm and a delta
    /// line per arm against the first, on pass rate, cost and time — the
    /// comparison a trial exists to answer. Named by the trial id every arm
    /// banks, minted once when the queue screen's trial picker forks the arms;
    /// see `commands::queue::begin_trial`.
    #[arg(long, value_name = "ID")]
    pub trial: Option<String>,

    /// Throw a whole trial away now: every arm's task, worktree,
    /// local branch, pane, scratch directory, session and run files, whether
    /// or not the arms have finished. The trial's own answer survives — its
    /// usage rows stay in the ledger, and the source group it forked is
    /// never touched. The other way a trial is cleaned up is settlement,
    /// which happens by itself once every arm reaches `done`.
    ///
    /// Uncommitted work in an arm's worktree goes with it. An arm is a
    /// throwaway copy of a task that still exists, so there is nothing here
    /// a discard could be preserving.
    #[arg(long, value_name = "ID", conflicts_with_all = ["csv", "by"])]
    pub discard: Option<String>,

    /// `--discard` only: stop a live agent lane or a running command step
    /// and discard anyway, throwing away whatever turn it was mid-way
    /// through. Without it, a trial with work still in flight is refused
    /// rather than killed on a script's say-so — the same trade
    /// `spoolway queue pause --force` makes.
    #[arg(long, requires = "discard")]
    pub force: bool,

    /// The same rows this would print, as CSV.
    #[arg(long)]
    pub csv: bool,

    /// Print each turn, token, cost and time figure over the row's TASKS —
    /// TURNS/TASK, IN/TASK, USD/TASK, TIME/TASK and the rest — instead of the
    /// row's totals.
    /// `--csv` and `--json` follow it, carrying the per-task columns in place
    /// of the totals. Refused beside `--discard`, which prints no figures.
    #[arg(long)]
    pub per_task: bool,

    /// Sort the rows by one column: its name as `--csv` spells it in the
    /// header, then `:asc` or `:desc` — descending when left off. Every
    /// output keeps the order: the table, `--csv` and `--json`'s `rows`.
    #[arg(long, value_name = "COLUMN[:asc|:desc]", conflicts_with = "discard")]
    pub sort: Option<String>,
}

// `Default` is what a test scaffolds with, and it is the *non-interactive*
// answer to every question: no flag given, so each one falls through to the
// person who is not there and then to the default. That is the same shape a
// script gets, which is what makes a test written this way test the path a
// script takes.
//
// Note what that now means for `--yes`: a default `InitArgs` is a script that
// did *not* say yes, and with nobody at a terminal `init` writes nothing. A
// test that wants a scaffold on disk sets `yes: true`, exactly as the scripts
// that want one pass `--yes`.
#[derive(Debug, Args, Default)]
#[command(
    long_about = "Scaffold a project: config, pipelines, prompts, skeletons, ignore rules \
        — and the three answers that would otherwise be edited in afterwards.\n\n\
        The first question is where the setup lives, and `--setup` answers it. `repo`, the \
        default and the answer when there is nobody to ask, writes a tracked `.spoolway/` \
        into the checkout. `home` keeps the setup in a workspace under `~/.spoolway/` and \
        writes nothing into the checkout or its `.git`; skills go to the agent's user \
        folder. When workspaces already exist, `init` asks which one this checkout uses, and \
        `--workspace <name>` or `--workspace new` answers it. Joining one keeps its \
        `config/` as it is and skips the example and tracker questions. Joining takes over \
        the queue of a checkout of this repository whose folder is gone, when exactly one \
        such checkout is listed there. With nobody to ask and no `--workspace`, a new \
        workspace is started.\n\n\
        `--setup` takes `repo` or `home` only. At a terminal the menu has a third entry, \
        `workspace only`, for a checkout whose `.spoolway/` is already tracked: it stamps \
        the checkout and makes its local workspace, and writes no config and installs no \
        skills. It is reached from the menu alone. After that pick, `--provider`, \
        `--examples`, `--no-examples`, `--tracker`, `--project-key` and `--force` stop the \
        run with nothing written, naming each one given.\n\n\
        Run again in a home-mode checkout, `init` shows the same menu with its current \
        workspace first. Picking another workspace of the same repository, or a new one, \
        moves the checkout and its queue there. A move waits until no task holds a \
        worktree. A workspace the move leaves with no checkout is kept, and its folder \
        is named for you to remove.\n\n\
        Every run prints the project directory it resolved before it writes anything: a \
        path you do not recognise is the whole of the check. At a terminal it goes straight \
        on to its first menu, if any question is left to ask, and Ctrl-C there stops it \
        with nothing written; a run whose flags answer everything writes right after the \
        path. With no terminal it writes nothing unless `--yes` is given, so a script or CI runner that \
        means it passes `--yes`.\n\n\
        `--project-key` alone is asked at a terminal and skipped everywhere else, so a \
        script that runs `init` gets the defaults and no prompt; give it as a flag and it \
        is not asked either. `--tracker` differs: with no value it opens the tracker \
        picker whatever the project's age, and with a value it answers outright without \
        asking, also whatever the project's age — an established project's `config.toml` \
        is edited in place rather than rewritten. `--provider` is asked every time, fresh \
        project or not — installing skills is worth doing even for a project that has \
        everything else already.\n\n\
        `--provider` is the coding agent *you* plan in. A fresh project installs that \
        provider's skills, creates its one agent profile, and points every scaffolded lane \
        at it. Model and effort stay blank for each step because spoolway cannot choose \
        either for you. Add or change profiles with `spoolway config set`.\n\n\
        `--examples` and `--no-examples` answer \"Install the example setup?\", asked after \
        the agent question on a fresh project and yes when there is nobody to ask. Yes \
        writes the shipped pipelines, prompts, task templates and ticket templates. No \
        writes `config.toml` and empty `pipelines/`, `prompts/` and `templates/` folders, \
        for the spoolway-config skill to fill.\n\n\
        `--tracker` names the issue tracker `[issue_tracking]` points at — `github`, `jira` \
        or `none` — and `--project-key` is the project its tickets open into. Choosing a \
        tracker writes `hooks/` into the setup folder with every hook script in it, so switching \
        between trackers later is a `spoolway config set issue_tracking.hook` away. \
        Choosing `none` writes no `hooks/` folder at all."
)]
pub struct InitArgs {
    /// Let a run with no terminal write — for a script, or a CI runner.
    /// Without it, a run with nobody to answer writes nothing at all. A run
    /// at a terminal does not need it.
    #[arg(long)]
    pub yes: bool,

    /// Overwrite existing config, pipeline, and prompt files.
    #[arg(long)]
    pub force: bool,

    /// The coding agent you plan in, whose convention the skills are installed
    /// under. Asked at a terminal; with nobody to ask, an established
    /// project keeps its own configured provider and a fresh one gets
    /// `claude`, the menu's first entry.
    #[arg(long, value_enum)]
    pub provider: Option<PlanningAgent>,

    /// Which issue tracker `[issue_tracking]` names — `github`, `jira` or
    /// `none`. Given with no value, opens the tracker picker whatever the
    /// project's age; given a value, answers it outright without asking,
    /// also whatever the project's age; left out entirely, the question is
    /// asked only on a fresh project and skipped on one that already has a
    /// config. A plain string rather than `Tracker`, because `""` — what
    /// `default_missing_value` fills a valueless `--tracker` with — names
    /// none of that enum's three variants; `commands::init` parses the rest
    /// with the same case-insensitive rule clap's own `value_enum` would
    /// have used.
    #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "TRACKER")]
    pub tracker: Option<String>,

    /// The project the chosen tracker's tickets open into: `owner/repo` on
    /// github, a project key on jira. Ignored when `--tracker` answers
    /// `none` or is not given at all, and refused after a `workspace only`
    /// pick.
    #[arg(long, value_name = "KEY")]
    pub project_key: Option<String>,

    /// Answer `Install the example setup?` yes without asking: write the
    /// shipped pipelines, prompts, task templates and ticket templates.
    /// Yes is also the answer when there is nobody to ask.
    #[arg(long, conflicts_with = "no_examples")]
    pub examples: bool,

    /// Answer `Install the example setup?` no without asking: write
    /// `config.toml` and empty `pipelines/`, `prompts/` and `templates/`
    /// folders instead of the shipped examples.
    #[arg(long)]
    pub no_examples: bool,

    /// Answer `Where should this project's setup live?` without asking:
    /// `repo` for a tracked `.spoolway/` in this checkout, `home` for a
    /// workspace under `~/.spoolway/` that writes nothing into the checkout.
    /// `repo` is also the answer when there is nobody to ask. The menu has a
    /// third entry, `workspace only`, that no value of this flag selects.
    #[arg(long, value_enum)]
    pub setup: Option<Setup>,

    /// Answer the workspace menu without asking: the name of a workspace
    /// folder under `~/.spoolway/`, or `new` for a new workspace. Implies
    /// `--setup home`. A checkout in no workspace joins the one named; one
    /// already in a workspace moves to it. With nobody to ask and no flag, a
    /// new checkout starts a new workspace rather than joining one unasked,
    /// and a listed one stays where it is.
    #[arg(long, value_name = "NAME")]
    pub workspace: Option<String>,

    // Removed flags, kept hidden so a script still passing one is told what
    // to do instead. Left out, clap's nearest-spelling tip offers
    // `--tracker` for `--take-over`, which is no fix at all.
    #[arg(long, hide = true, num_args = 0..=1, default_missing_value = "", value_parser = Removed(
        "`--take-over` is gone. It already did nothing, so drop it from the command."
    ))]
    pub take_over: Option<Infallible>,

    #[arg(long, hide = true, num_args = 0..=1, default_missing_value = "", value_parser = Removed(
        "`--adopt` is gone. To re-attach a home-mode clone whose folder moved, run \
        `spoolway init --workspace <name>` from the checkout that replaces it; otherwise run \
        `spoolway init` and answer its questions."
    ))]
    pub adopt: Option<Infallible>,

    #[arg(long, hide = true, num_args = 0..=1, default_missing_value = "", value_parser = Removed(
        "`--new-id` is gone. To start a fresh home, delete `.git/spoolway-id` and the old \
        home's `~/.spoolway/<label>-<id>/project.toml`, then run `spoolway init` again. The old \
        home's tasks stay on disk."
    ))]
    pub new_id: Option<Infallible>,
}

/// The parser of a removed flag: refuses it whatever its value, with a
/// message naming what replaces it. An unknown-argument error, so the exit
/// code is the one clap gives any flag it does not know.
#[derive(Clone)]
struct Removed(&'static str);

impl clap::builder::TypedValueParser for Removed {
    type Value = Infallible;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        _: Option<&clap::Arg>,
        _: &std::ffi::OsStr,
    ) -> Result<Infallible, clap::Error> {
        Err(cmd
            .clone()
            .error(clap::error::ErrorKind::UnknownArgument, self.0))
    }
}

/// [`Removed`] for a removed subcommand's arguments: the same refusal, left
/// unformatted, so it prints as the one sentence alone. Formatted against the
/// subcommand, as `Removed` is, it gains a `Usage:` line naming a command
/// that no longer does anything.
#[derive(Clone)]
struct RemovedCommand(&'static str);

impl clap::builder::TypedValueParser for RemovedCommand {
    type Value = Infallible;

    fn parse_ref(
        &self,
        _: &clap::Command,
        _: Option<&clap::Arg>,
        _: &std::ffi::OsStr,
    ) -> Result<Infallible, clap::Error> {
        Err(clap::Error::raw(
            clap::error::ErrorKind::UnknownArgument,
            format!("{}\n", self.0),
        ))
    }
}

/// Where `spoolway init` puts a project's setup — the two answers to "Where
/// should this project's setup live?" that `--setup` can give. The menu's
/// third entry, workspace only, has no flag and so no variant here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Setup {
    /// `.spoolway/` in the checkout, tracked by git.
    Repo,
    /// A workspace under `~/.spoolway/`, with nothing written into the
    /// checkout or its `.git`.
    Home,
}

#[derive(Debug, Args)]
pub struct InstallArgs {
    /// Which coding agent to install pipeline skills for.
    #[arg(value_enum, default_value_t = Provider::Claude)]
    pub provider: Provider,

    /// Overwrite files that already exist.
    #[arg(long)]
    pub force: bool,

    /// Install into the agent's user folder — `~/.claude/skills/`,
    /// `~/.agents/skills/` or `~/.pi/agent/skills/` — which it loads in
    /// every project, instead of this project's own. Needs no project, and
    /// writes nothing into any checkout. A home-mode project installs there
    /// with or without it.
    #[arg(long)]
    pub user: bool,
}

/// A coding agent that can be the identity of a freshly scaffolded project.
///
/// Kept separate from [`Provider`] in name only: every variant [`Provider`]
/// has, this one has too, since `--provider`/the `init` menu and `install`
/// now offer the same three agents — `install` just also accepts a `--user`
/// flag that has no analogue at `init` time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum PlanningAgent {
    Claude,
    Codex,
    Pi,
}

impl PlanningAgent {
    pub fn provider(self) -> Provider {
        match self {
            Self::Claude => Provider::Claude,
            Self::Codex => Provider::Codex,
            Self::Pi => Provider::Pi,
        }
    }

    pub fn name(self) -> &'static str {
        self.provider().name()
    }
}

/// A coding agent a person plans in, named by where it looks for skills.
///
/// Not the same list as `agent::ADAPTERS`, and deliberately: that one is what
/// spoolway can *launch*, this one is what a person can plan in. A kind can
/// join either without joining the other.
///
/// Every variant here is one directory per skill holding a `SKILL.md`, because
/// all three converged on the Agent Skills spec — so the only thing a variant
/// carries is a root. See [`crate::install`] for where each one was read off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Provider {
    /// One directory per skill under `.claude/skills/`, each holding a SKILL.md.
    Claude,
    /// The same, under `.agents/skills/`.
    Codex,
    /// The same, under `.pi/skills/` — loaded once the project is trusted.
    Pi,
}

/// Which issue tracker `[issue_tracking]` names, and which hook script pair
/// `spoolway init` points it at.
///
/// The menu `commands::init::Answers::tracker` builds off this copies the
/// shape [`Provider`]'s own menu already uses: one entry per variant, each
/// carrying a derived note — here, whether the tool the tracker's script
/// calls is on `PATH`. `None` sorts last on purpose: it is the default for a
/// script with nobody to ask, so a scripted `init` gets the same "no issue
/// tracking" behaviour a project had before this existed, not a hook nobody
/// asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Tracker {
    /// `.spoolway/hooks/github.sh`, calling `gh`.
    Github,
    /// `.spoolway/hooks/jira.sh`, calling `acli`.
    Jira,
    /// No hook is named, and `init` writes no `.spoolway/hooks/` folder —
    /// see `commands::init`.
    None,
}

impl Tracker {
    pub fn name(self) -> &'static str {
        match self {
            Tracker::Github => "github",
            Tracker::Jira => "jira",
            Tracker::None => "none",
        }
    }

    /// The command-line tool this tracker's script calls, so `init`'s menu
    /// can say whether it is on `PATH` — `None` for `none`, which calls
    /// nothing.
    pub fn binary(self) -> Option<&'static str> {
        match self {
            Tracker::Github => Some("gh"),
            Tracker::Jira => Some("acli"),
            Tracker::None => None,
        }
    }

    /// The `[issue_tracking].hook` value this answer writes: a bare filename
    /// inside `.spoolway/hooks/`. Blank for `none`, which is what turns
    /// issue tracking off.
    pub fn hook_name(self) -> String {
        match self {
            Tracker::Github => "github.sh".to_string(),
            Tracker::Jira => "jira.sh".to_string(),
            Tracker::None => String::new(),
        }
    }
}

#[derive(Debug, Args, Default)]
#[command(
    long_about = "Run the pipeline, and show what it is doing.\n\n\
        A resident run holds the terminal it was started in: each pass starts and tears down \
        what the queue calls for, and prints a line per pass to say what it did. `ctrl-c` stops \
        the run. Bare `spoolway`'s dispatch tab draws the live board instead — this is the \
        plain print-per-pass command scripts, CI and the e2e suite drive.\n\n\
        `spoolway dispatch reload` does not start a run: it asks the one already running to load \
        the pipelines and config again, and prints the answer.",
    args_conflicts_with_subcommands = true
)]
pub struct DispatchArgs {
    #[command(subcommand)]
    pub command: Option<DispatchCommand>,

    /// Stop for nobody: a block starts a lane on `blocked` instead of parking
    /// the task in front of a person. Every pipeline stages `blocked` —
    /// `Pipelines::assemble` materialises one from `[unattended]`'s `blocked_*`
    /// keys onto any pipeline that does not declare its own — so this always has
    /// a step to route to. The lane is staffed by `unattended.blocked_agent` and
    /// its four companion keys (or by the five keys a declared `blocked` step
    /// overrides), `loop` applies to it as usual, and nothing bounds how many
    /// times it round-trips. Where its own report lands follows the verb it
    /// reports, the same as attended: a `--pass` carries an *agent* step one
    /// step past where the block was hit, on the unblocker's word that the
    /// work is done; a command step always runs again, since the unblocker's
    /// word is not a `git push` or a pull request. Anything else it
    /// reports — `--pause`, `--fail` or `--block` — parks the task in front
    /// of a person the same as it would attended, since nobody here can
    /// stand in for one twice. A step's `gate:` is not one of the things this
    /// lifts — a gate is a person's decision by design, so a gated pass still
    /// parks on `paused` and still waits for `spoolway resume`.
    ///
    /// Overrides `unattended.enabled` for this run only, which is the shape
    /// the setting wants — the overnight run and the one you sit with are the
    /// same project on the same afternoon. `--attended` is the other direction,
    /// for a project that leaves the config on. Both hold until the next
    /// `spoolway dispatch reload`, which sets the mode back to what
    /// `unattended.enabled` says.
    ///
    /// With neither `unattended.max_output_tokens` nor `unattended.max_cost_usd`
    /// set this run has no ceiling of any kind: no block can park a task, so
    /// nothing but you, a gate, or an empty queue with no job waiting on it
    /// ends it.
    #[arg(long, overrides_with = "attended")]
    pub unattended: bool,

    /// Park blocked tasks in front of a person for this run, whatever
    /// `unattended.enabled` says, until the next `spoolway dispatch reload`.
    #[arg(long, overrides_with = "unattended")]
    pub attended: bool,

    /// Started by bare `spoolway`'s dispatch tab — never typed. The screen
    /// has already answered the overrides and warnings gates as popups of
    /// its own, so this run asks neither again. It also owns no terminal:
    /// it draws no board, prints nothing per pass, and stays up on an empty
    /// queue until the screen stops it, since the screen, not an empty
    /// queue, decides when dispatching ends. Why it ends on its own — a
    /// refusal, a spend ceiling — goes to stderr for the screen to show.
    #[arg(long = "from-screen", hide = true)]
    pub screen: bool,
}

#[derive(Debug, Subcommand)]
pub enum DispatchCommand {
    /// Ask the running dispatcher to load every pipeline and `config.toml`
    /// again, wait for its answer and print it.
    ///
    /// Exits 0 on `successfully loaded`. A refusal prints the whole reason and
    /// exits 1, and the run stays exactly as it was. With no dispatcher running
    /// it writes no request and exits 1.
    Reload,
}

impl DispatchArgs {
    /// Whether this run stops for a person: the flags first, the config when
    /// neither was given.
    ///
    /// `overrides_with` on the pair means the last flag typed wins rather than
    /// clap refusing the combination, so `--unattended --attended` is the
    /// attended run somebody most recently asked for.
    pub fn unattended(&self, config: &crate::config::Config) -> bool {
        match (self.unattended, self.attended) {
            (true, _) => true,
            (_, true) => false,
            _ => config.unattended.enabled,
        }
    }
}

#[derive(Debug, Args)]
pub struct StackArgs {
    /// Task id. Defaults to `$SPOOLWAY_TASK`, which a command step's worktree
    /// has set.
    pub task: Option<String>,
}

#[derive(Debug, Args)]
pub struct ReportArgs {
    /// Task id. Defaults to `$SPOOLWAY_TASK`, which every lane has set.
    pub task: Option<String>,

    /// The step succeeded; advance along `on_pass`.
    #[arg(long, group = "outcome")]
    pub pass: bool,

    /// Where a `--pass` from `blocked` lands, in place of the step its own
    /// `on_pass` would carry it to. Only means anything on `blocked`;
    /// refused by name on every other step, the same as `--pause`. Bounded
    /// by the steps this task has actually run — named from `steps:`, the
    /// launch record — so a task can only be sent back onto ground it has
    /// already covered, never routed somewhere a lane never touched it. The
    /// one exception is the step the task is blocked at, which may be named
    /// even if its launch never succeeded.
    #[arg(long, value_name = "STEP")]
    pub stage: Option<String>,

    /// The step failed; route along `on_fail`.
    #[arg(long, group = "outcome")]
    pub fail: bool,

    /// Something outside this step's control is in the way; escalate.
    #[arg(long, group = "outcome")]
    pub block: bool,

    /// Nothing short of a person can clear this. Only means anything on
    /// `blocked`; refused on every other step. Parks the task on `paused`,
    /// waiting for `spoolway resume` — which hands it back to the step it
    /// blocked on, not to the destination a pass would have reached.
    #[arg(long, group = "outcome")]
    pub pause: bool,

    /// One line on what happened, recorded in the task's status log.
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub message: Option<String>,

    /// One thing the next step should know, that does not belong in `-m`.
    /// Repeat for each. Written into the task file's `## Handoff` as
    /// `` - `<step>` — <text> `` in the same save that routes the task —
    /// alongside `--pass`, `--fail` or `--block`, and whatever the outcome.
    /// A blank one is left out. A report a gate holds needs at least one:
    /// they are printed under the held line for the person who answers the
    /// gate.
    #[arg(long, value_name = "TEXT")]
    pub handoff: Vec<String>,
}

#[derive(Debug, Args)]
pub struct LaneArgs {
    /// The lane, named `<task> · <step>`. Omit to list the lanes there are.
    pub lane: Option<String>,

    /// How many lines from the end.
    #[arg(long, short = 'n', default_value_t = 100, conflicts_with_all = ["message", "attach"])]
    pub lines: usize,

    /// Answer a lane that ended its turn on a question.
    #[arg(
        long,
        short = 'm',
        value_name = "WORDS",
        conflicts_with = "attach",
        requires = "lane"
    )]
    pub message: Option<String>,

    /// Open its session in this terminal, ready to type into.
    #[arg(long, conflicts_with = "message", requires = "lane")]
    pub attach: bool,
}

#[derive(Debug, Args)]
pub struct ResumeArgs {
    /// Task id to resume.
    pub task: String,

    /// Step to resume at, overriding the route. On a blocked task this
    /// replaces the step it stopped on; on a paused task it reroutes past the
    /// gate entirely, to a step of your choosing. `done` closes a blocked or
    /// paused task instead, skipping every step it has left.
    #[arg(long, value_name = "STEP")]
    pub stage: Option<String>,

    /// Note recorded in the task's status log.
    #[arg(long, short = 'm')]
    pub message: Option<String>,

    /// Carry a task stopped on `hook_failed` past the issue-tracking hook that
    /// failed, without running it. At `done` the task is archived. At `queued`
    /// or `started` it goes on to its first step. Later hooks still run.
    #[arg(long, conflicts_with = "stage")]
    pub skip_hook: bool,
}

#[derive(Debug, Args)]
pub struct RestartArgs {
    /// Task id whose current step to start over.
    pub task: String,

    /// Restart only if the task is on this step, and otherwise restart
    /// nothing. Guards a late restart against a task that has already moved
    /// on to the next step.
    #[arg(long, value_name = "STEP")]
    pub step: Option<String>,

    /// Note recorded in the task's status log.
    #[arg(long, short = 'm')]
    pub message: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum QueueCommand {
    /// Whether a dispatcher is running, and where every task is sitting.
    List,

    /// Print one task file.
    Show { task: String },

    /// One task's own pipeline in step order — what each step does and
    /// where it routes — with the step the task is on marked, and where
    /// resuming it on the board sends it now. Read-only, so a lane may run
    /// it too. `--json` prints the same facts as one object.
    Route { task: String },

    /// Queue whole tasks — the only way a task enters the queue.
    Add(QueueAddArgs),

    /// Interrupt any live agent lane the task owns, then park it on `paused`
    /// — the same thing `pause` in the board's options menu does for every
    /// state but one: a running command step, which the board asks a person
    /// about with its own confirm panel.
    ///
    /// A running command step is refused rather than acted on, unless
    /// `--force` says to kill it — a script has nobody there to answer that
    /// panel, so this refuses instead of opening one.
    Pause(QueuePauseArgs),

    /// What the board's `r` key does to one row, from a script: send it past
    /// a gate it finished, or back onto the step a park or a block pulled it
    /// off of — `spoolway resume <id>` with no other flags, except that a row
    /// standing on a step with nothing running behind it is restarted too,
    /// which `spoolway resume` refuses.
    Resume { task: String },

    /// What `unqueue` in the board's options menu does to a row, from a
    /// script, with no prompt: take any stopped task, and every task after it
    /// in its group, back to the pending directory, stripped of every
    /// reserved key, so `queue add --from` takes it again unchanged.
    ///
    /// A task that has started has its worktree and its local `task/<id>`
    /// branch deleted whatever they hold, with no commit first, all or
    /// nothing. The command says what it deleted, names any `last:` step the
    /// task left at the end of the group walked past, and prints one line per
    /// task it moved. A running task is refused, naming the pause command to
    /// run first.
    ///
    /// A copy of a routine whose file is still under `.spoolway/routines/` is
    /// deleted instead of carried to pending: the routine is there to queue
    /// again.
    Unqueue(QueueUnqueueArgs),
}

#[derive(Debug, Args)]
pub struct QueueUnqueueArgs {
    /// Task id to unqueue.
    pub task: String,
}

#[derive(Debug, Args)]
pub struct QueuePauseArgs {
    /// Task id to pause.
    pub task: String,

    /// Stop a running command step and pause anyway, throwing away its work
    /// in progress — the same trade the board's pause panel makes on its
    /// `pause now` answer. Without it, a task running one is refused rather
    /// than killed on a script's say-so.
    #[arg(long)]
    pub force: bool,
}

/// What `queue add --no-tracking` stores for the flag with no group. A NUL
/// byte cannot appear in a command-line argument, so it can never be a group
/// name or an empty one a person typed.
pub const NO_TRACKING_BARE: &str = "\0";

#[derive(Debug, Args)]
pub struct QueueAddArgs {
    /// A task to queue: a file, a directory of `*.md` files (read in
    /// filename order), or `-` for a `---`-separated stream on standard
    /// input. Repeatable — every task named across every `--from` is
    /// validated together and written all or none, so one naming a sibling
    /// queued in the same breath is satisfied with nothing sorted first.
    ///
    /// Each task is `---\n<frontmatter>\n---\n<body>`, the same shape a
    /// queued task is kept in. `id`, `depends_on`, `group`,
    /// `source`, `plan`, `pipeline`, `gate_at`, `base` and `starts_from`
    /// are a task's to set; `stage`, `run`, `attempts` and `base_commit`
    /// are spoolway's alone, and a task setting one is refused by name. A task's own `base:` wins over `--base`; a
    /// task that sets neither is refused by name, naming the task,
    /// rather than based on whichever branch this checkout happens to have
    /// out. One that sets a base must name a branch this repository has
    /// locally. Any other key survives untouched, for a project's own
    /// metadata.
    ///
    /// Omitted entirely, nothing is queued: the pipeline's skeleton task
    /// is printed instead, for a person to save, fill in, and hand back
    /// through this same flag.
    #[arg(long = "from", value_name = "PATH")]
    pub from: Vec<String>,

    /// The base every task in this submission is cut from and merges
    /// back into, unless a task names its own `base:` — which always
    /// wins. Required, here or in each task, since neither is invented
    /// from the branch this checkout happens to have out any more.
    #[arg(long, value_name = "BRANCH")]
    pub base: Option<String>,

    /// Validate and say what would happen, writing nothing: the project root
    /// and home directory resolved, the base branch, and every task that
    /// would be queued. No task file is written, no ticket is opened.
    #[arg(long, requires = "from")]
    pub dry_run: bool,

    /// Queue a group with `tracking: off` and call no `open` hook for it:
    /// the command-line form of ticking the group on the queue screen's
    /// issue question. Repeatable, once per group. With no group, it covers
    /// every group in the batch. A group no task in the batch belongs to is
    /// refused, with nothing queued. Accepted with no hook configured too,
    /// where it only writes `tracking: off`.
    ///
    /// The value is optional, so the next word is a group only when it is
    /// not itself a flag: `--no-tracking --from tasks/` is the bare flag.
    /// An empty group name, as in `--no-tracking ""`, is refused rather than
    /// read as the bare flag.
    // The bare flag is stored as `NO_TRACKING_BARE`, which no argument a
    // shell can pass equals, so an empty value (say from an unset shell
    // variable) stays distinct from no value.
    #[arg(long, value_name = "GROUP", num_args = 0..=1, default_missing_value = NO_TRACKING_BARE)]
    pub no_tracking: Vec<String>,
}

/// Print or validate the task contract — the same shape
/// [`PromptCommand::Contract`] takes for a prompt.
#[derive(Debug, Subcommand)]
pub enum TaskCommand {
    /// Print or validate the task contract itself.
    ///
    /// Bare, prints the whole contract as JSON — this project's default
    /// pipeline, every key a task may set, every key it may not, one
    /// sentence per settable key on how to fill it, each pipeline's longest
    /// agent step, the step ids `gate_at` accepts and the body skeleton a
    /// task on it is written from, and the rules that only hold across a set —
    /// so a producer that has never seen the planning skills can write
    /// queueable tasks from it alone. `--from` checks a task against
    /// that same contract and writes nothing, whichever way it comes out:
    /// this is `queue add --from`'s own validation, run with nothing saved
    /// at the end of it.
    Contract(TaskContractArgs),

    /// Rewrite one section of a stopped task, under its task
    /// lock.
    ///
    /// Refused when the task is neither `paused` nor `blocked` — a task
    /// still moving is a lane's own to write, through `spoolway report`, not
    /// a person's or a pane's to rewrite out from under it. The named
    /// section must already exist in the body; this replaces its content
    /// whole, the same way a person editing the file by hand would, it does
    /// not append to it the way `## Status Log` and `## Handoff` are
    /// appended to elsewhere.
    Edit(TaskEditArgs),
}

#[derive(Debug, Args)]
pub struct TaskContractArgs {
    /// A task to check, in any of the shapes `queue add --from` reads: a
    /// file, a directory of `*.md` tasks, or `-` for a `---`-separated
    /// stream on standard input. Repeatable, checked together as one set —
    /// the same batch `queue add --from` would validate before writing.
    ///
    /// Omitted entirely, nothing is checked: the whole contract is printed
    /// as JSON instead.
    #[arg(long = "from", value_name = "PATH")]
    pub from: Vec<String>,

    /// The base to check a task against when it sets none of its own —
    /// see `queue add --base`. A task that sets neither this nor its
    /// own `base:` is refused, exactly as `queue add --from` would refuse
    /// it.
    #[arg(long, value_name = "BRANCH")]
    pub base: Option<String>,
}

#[derive(Debug, Args)]
pub struct TaskEditArgs {
    /// The stopped task to rewrite.
    pub task: String,

    /// The `##` heading to rewrite, named without its `##` — `Mockup`, not
    /// `## Mockup`.
    #[arg(long)]
    pub section: String,

    /// The section's new content: a file path, or `-` for standard input.
    #[arg(long = "from", value_name = "PATH")]
    pub from: String,
}

/// Read one issue out of this project's own tracker.
#[derive(Debug, Subcommand)]
pub enum IssueCommand {
    /// Read one issue through the `[issue_tracking]` hook's `fetch` event,
    /// and print it as JSON — `ref`, `url`, `title`, `state`, `labels`,
    /// `body` and `comments`. Writes nothing; the same synchronous run
    /// `queue add` gives the hook's own `open` event, blocking until the
    /// hook is done rather than leaving anything to a later pass.
    ///
    /// Refused, by name, when no hook is configured at all, or when the
    /// configured hook's own script has no `fetch` branch — `spoolway
    /// doctor` reports the second of those too, for every install whose
    /// hook predates this event.
    Show(IssueShowArgs),
}

#[derive(Debug, Args)]
pub struct IssueShowArgs {
    /// The issue's own reference, in whatever shape the tracker and its
    /// hook script expect — a bare number on GitHub, a key like `PROJ-123`
    /// on Jira. Never parsed by spoolway itself; handed to the hook exactly
    /// as typed, as `SPOOLWAY_REF`.
    pub reference: String,
}

#[derive(Debug, Subcommand)]
pub enum GroupCommand {
    /// List groups with tasks still open, then plans with no tasks, one line each.
    ///
    /// The one-line-per-group format is depended on and is not to be reflowed:
    /// it is how a person sees what a group has left before landing its stack.
    /// There is no `--json`: one grep-able line is the format.
    ///
    /// A task that reaches `done` is archived, so a group whose tasks have all
    /// finished has no line here. `group:` on a queued task is read verbatim,
    /// never path-parsed — a bare word and a path are different groups even
    /// when they share a file stem.
    ///
    /// Plan pages that no task with a `group:` names yet are listed too, after
    /// the groups, newest first. Their line reads `<name>  0 open — plan <path>`, so a
    /// script that counts groups can tell a plan from a group by `0 open — plan`.
    List,
}

#[derive(Debug, Subcommand)]
pub enum JobsCommand {
    /// Print the job format: both store paths, every `[jobs.<name>]` key
    /// with its default, the cron grammar, and the one-name-in-both-stores
    /// refusal — printed rather than guessed at from `docs/jobs.md`.
    /// `--json` prints the same facts as one object.
    Contract,

    /// List every job across both stores: name, scope, schedule, pipeline,
    /// when it fires next and when it last fired. `--json` prints the same
    /// rows for a script.
    List,

    // A removed command, kept hidden so a script still calling it is told
    // where running a routine now went. Left out, clap answers a bare
    // "unrecognized subcommand", which names no way forward.
    // `help_template` is the refusal too, so `jobs help run` and `help jobs
    // run`, which clap answers before any value is parsed, print it rather
    // than a usage for a command that no longer does anything.
    #[command(hide = true, disable_help_flag = true, help_template = JOBS_RUN_GONE)]
    Run(JobsRunArgs),
}

/// What `spoolway jobs run` answers, however it is called.
const JOBS_RUN_GONE: &str = "`spoolway jobs run` is gone. A job only fires on its schedule; to \
    queue its routine now, open bare `spoolway`'s routines tab, tick the routine and press enter.";

// `jobs run`'s arguments, whatever they are, all refused. [`RemovedCommand`]
// is a value parser, so it only runs on a value: `default_value` hands it
// one when nothing follows `run`, and `allow_hyphen_values` with the help
// flag switched off hands it `--help` too. A `//` comment, not `///`: a doc
// comment here becomes the command's about.
#[derive(Debug, Args)]
pub struct JobsRunArgs {
    #[arg(hide = true, num_args = 0.., default_value = "", allow_hyphen_values = true,
        value_parser = RemovedCommand(JOBS_RUN_GONE))]
    pub removed: Vec<Infallible>,
}

#[derive(Debug, Subcommand)]
pub enum PipelineCommand {
    /// Print the pipeline as a readable flow.
    Show,

    /// Validate the pipeline definition and its agent references.
    Check,

    /// Print the pipeline format: every key, every rule, and a blank to copy.
    ///
    /// Every key a pipeline and a step may carry, one sentence each on how to
    /// fill it, the rules refused at load, this project's own agent profiles
    /// and prompts, and an annotated blank pipeline — copy it to
    /// `.spoolway/pipelines/<name>.yml`, delete what the flow has no use for,
    /// and run `spoolway pipeline check`.
    Contract,

    /// Print every pipeline's name, one per line, marking the default.
    ///
    /// For a skill that only needs a name to pass through — never a step, an
    /// agent or a prompt — so it can ask a person which pipeline runs a task
    /// without reading a single `.spoolway/pipelines/*.yml` itself.
    List,

    /// Fork one step's key into the patch layer, without touching the
    /// tracked file or committing anything.
    ///
    /// Refused by name, and nothing written, when the step does not exist on
    /// this pipeline or the merge would refuse the key — `spoolway override
    /// list` to see what is layered, `override promote` to keep it, `override
    /// drop` to clear it.
    Override(PipelineOverrideArgs),

    /// Copy a pipeline, task skeleton included, into the private layer —
    /// `local/pipelines/<to>.yml` and `local/templates/tasks/<to>.md`,
    /// beside the tracked ones rather than in place of them. In home mode,
    /// where the whole setup is already private, this writes straight into
    /// the workspace's own `config/` instead.
    ///
    /// `<from>` may already be tracked or private; `<to>` is refused, and
    /// nothing written, when it names a pipeline that already exists either
    /// way.
    Copy(PipelineCopyArgs),

    /// Move a private pipeline — the private prompts it names and its
    /// private skeleton included — into `.spoolway/`, then delete the
    /// private files. The reverse of `pipeline copy`.
    ///
    /// Run in a worktree on its own branch, it writes that worktree's
    /// `.spoolway/`, to be committed on its branch; the main checkout runs
    /// without the pipeline until the branch merges. A worktree that
    /// borrows the main checkout's setup, that is a dispatcher lane's, or
    /// that is on a detached HEAD is refused. So is any clash with a file
    /// tracked in the worktree or the main checkout, and so is home mode,
    /// where the setup is already private and there is nothing to promote
    /// into.
    Promote(PipelinePromoteArgs),

    /// Rename a private pipeline and move what names it onto the new name —
    /// how a name clash with a tracked pipeline is settled.
    ///
    /// Renames `local/pipelines/<old>.yml`, and its private skeleton with it
    /// when it has one. Every queued task, drafted task and user job naming
    /// `<old>` is rewritten to name `<new>`, so each keeps the steps it was
    /// queued with. A job in the tracked `.spoolway/jobs.toml` is named and
    /// left alone. Refused when `<new>` already names a pipeline, tracked or
    /// private, when `<old>` is not private, in a lane, while a task on
    /// `<old>` is on a step, and while a task file that will not parse may
    /// name `<old>`.
    Rename(PipelineRenameArgs),
}

#[derive(Debug, Args)]
pub struct PipelineOverrideArgs {
    /// The pipeline to patch.
    pub name: String,

    /// `<step>.<key>=<value>`, e.g. `implement.model=claude-opus-5`.
    #[arg(long = "set", value_name = "STEP.KEY=VALUE")]
    pub set: String,
}

#[derive(Debug, Args)]
pub struct PipelineCopyArgs {
    /// The pipeline to copy from — tracked or already private.
    pub from: String,

    /// The new pipeline's name. Refused if it already exists, tracked or
    /// private.
    pub to: String,
}

#[derive(Debug, Args)]
pub struct PipelineRenameArgs {
    /// The private pipeline to rename.
    pub old: String,

    /// Its new name. Refused if it already names a pipeline, tracked or
    /// private.
    pub new: String,
}

#[derive(Debug, Args)]
pub struct PipelinePromoteArgs {
    /// The private pipeline to promote.
    pub name: String,
}

/// What spoolway can run, and whether it really can.
///
/// A separate noun from `doctor` on purpose. `doctor` asks "is this project
/// healthy?" and is scoped to the profiles this project configures; this asks
/// "could this project run X?", over every row in the adapter table — and the
/// kind you want to ask about is precisely the one no profile names yet.
#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    /// Every kind spoolway knows: launch state, accounting state, binary.
    List,

    /// Check one kind against its row, clause by clause.
    Verify(AgentVerifyArgs),
}

#[derive(Debug, Args)]
#[command(
    long_about = "Check one agent kind against the contract its row declares.\n\n\
        Every clause is reported separately — the binary, the launch row, how its args \
        render, how a second turn resumes, its accounting row or the absence of one, and \
        the directory its transcripts land in. The exit code follows the launch half \
        alone: a kind that runs unmetered is reported, at length, and still exits 0, \
        because an unmetered kind is a legal state rather than a fault.\n\n\
        Without `--live` nothing is started and nothing is spent, so this is safe against \
        a kind you have never authenticated.",
    after_long_help = "\x1b[1mExamples:\x1b[0m\n  \
        spoolway agent verify claude          every clause decidable off disk\n  \
        spoolway agent verify codex           including the ones it fails\n  \
        spoolway agent verify pi --live --model qwen3-coder\n                        \
                      a real turn, then a resumed one, and the readings off the transcript"
)]
pub struct AgentVerifyArgs {
    /// The kind to check, as a profile's `kind` would name it.
    pub kind: String,

    /// Run one real turn, then a resumed one, and report the transcript
    /// readings — tokens, last-turn size, mtime, running totals, and whether
    /// the second turn continued the first one's session — or name the
    /// reading that failed.
    ///
    /// This is the only half of the contract a file on disk cannot settle: a
    /// kind can have a perfect launch row and write a transcript in a shape
    /// spoolway's parser no longer recognises, and a resume spelling settled
    /// against last month's binary can stop meaning "continue" with nothing
    /// going red. Nothing short of the turns says so. It spends whatever two
    /// turns of the model you name cost.
    #[arg(long)]
    pub live: bool,

    /// The model that turn runs. Defaults to one this project's pipelines
    /// already name for this kind, since spoolway names no model of its own.
    #[arg(long)]
    pub model: Option<String>,
}

/// Writing a prompt, and reading one back. Checking a prompt against the
/// step that will run it is `spoolway pipeline check`'s, not a subcommand
/// here — a prompt naming a command this binary lacks is exactly the kind
/// of thing that stops a pipeline being valid.
///
/// `contract` is the one that matters: a prompt is written against what a lane
/// is handed and what it may reach for, and that lives in the code rather than
/// in any task. Printing it from the binary is the only version of it that
/// cannot be out of date.
#[derive(Debug, Subcommand)]
pub enum PromptCommand {
    /// Print the contract a prompt is written against, rendered from this
    /// project's own pipeline and the code that starts a lane.
    Contract(PromptContractArgs),

    /// List every prompt this project has, and which steps run it — or
    /// that nothing does.
    List,

    /// Print one prompt file.
    Show { name: String },

    /// Copy the tracked prompt into the patch layer, so editing starts from
    /// it instead of from a blank file — the whole file is what an override
    /// replaces, there being no key in prose for a patch to aim at.
    Override {
        /// The prompt to fork.
        name: String,
    },

    /// Copy a prompt into the private layer — `local/prompts/<to>/PROMPT.md`,
    /// beside the tracked ones rather than in place of them. In home mode,
    /// where the whole setup is already private, this writes straight into
    /// the workspace's own `config/prompts/<to>/` instead.
    ///
    /// `<from>` may already be tracked or private; `<to>` is refused, and
    /// nothing written, when it names a prompt that already exists either
    /// way. See `pipeline promote`, which moves a private prompt a private
    /// pipeline names into `.spoolway/` too.
    Copy(PromptCopyArgs),
}

#[derive(Debug, Args)]
pub struct PromptCopyArgs {
    /// The prompt to copy from — tracked or already private.
    pub from: String,

    /// The new prompt's name. Refused if it already exists, tracked or
    /// private.
    pub to: String,
}

/// Printing the shapes that are prose, not a pipeline: a task's own body, a
/// lane's eight typed messages, and the pull request body.
#[derive(Debug, Subcommand)]
pub enum TemplateCommand {
    /// Print the task, lane-prompt and PR shapes: where each project file
    /// lives, what a project may leave out, and every placeholder
    /// substituted into it.
    Contract,
}

/// Printing the environment an issue-tracking hook is handed.
#[derive(Debug, Subcommand)]
pub enum HookCommand {
    /// Print every event a hook script runs on and the environment each one
    /// carries, rendered from the same tables `crate::tracking` builds to
    /// launch it.
    Contract,
}

/// `spoolway update` itself asks nothing beyond the command name: it runs the
/// same way everywhere it is typed, project or not.
#[derive(Debug, Args)]
pub struct UpdateArgs {}

#[derive(Debug, Args)]
#[command(after_long_help = "\x1b[1mExamples:\x1b[0m\n  \
        spoolway sync --dry-run     what it would change, and nothing else\n  \
        spoolway sync               list it, then take it on enter\n\n\
        At a terminal it lists what it would write and waits: enter takes it, esc writes \
        nothing. With no terminal or inside a lane it takes it without asking.\n\n\
        Everything spoolway writes is tracked in git, so `git diff` is the review.")]
pub struct SyncArgs {
    /// Print what would change and write nothing.
    #[arg(long)]
    pub dry_run: bool,

    /// Replace this whole file with the one spoolway ships. Your version is
    /// saved beside it as a `.bak` first (`.bak.1`, `.bak.2`… if one is there
    /// already), so nothing you wrote is lost, only
    /// displaced. Repeat for each. The way back for a file so far from the
    /// shape we know that no region can be found in it, and for one `sync`
    /// refused as not a copy this spoolway knows. Takes a project or `~`
    /// user-level skill, a pipeline file (only its key block is swapped) and
    /// `config.toml` (rewritten as `sync` does, keeping your values).
    ///
    /// Paths are named one at a time on purpose: losing a file you asked for is
    /// a decision, losing eleven you forgot about is an accident.
    #[arg(long = "replace", value_name = "PATH")]
    pub replace: Vec<String>,
}

#[derive(Debug, Args)]
pub struct WhatsNewArgs {
    /// Print every embedded release after this version, oldest first.
    #[arg(long, value_name = "VERSION")]
    pub since: Option<String>,
}

#[derive(Debug, Args)]
pub struct PromptContractArgs {
    /// Step to render the contract for. Defaults to --pipeline's first agent
    /// step, since that is the one most prompts are written for.
    #[arg(long)]
    pub step: Option<String>,

    /// Pipeline the step belongs to. Required unless --task names a real
    /// queued task to read it off instead — there is no project default to
    /// fall back to.
    #[arg(long)]
    pub pipeline: Option<String>,

    /// Render both halves against a real queued task instead of a sample
    /// one — which is also how to see what a lane that misbehaved was handed.
    #[arg(long)]
    pub task: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print the config format: every setting, its values and one
    /// sentence — rendered from the same register `config.toml`'s own
    /// header table writes, so a setting is documented once.
    Contract,

    /// Print the whole config.
    Show,

    /// List every scalar setting as `key = value`, one per line — every key
    /// `get`/`set` resolve to a value today, with the value each holds. A
    /// `[models]` glob nobody has named yet is settable but not listed.
    List,

    /// Print where the setup folder, the private `local/` folder (repo mode
    /// only) and the override folder each live for this project.
    Path,

    /// Read one value, e.g. `agents.pi.kind`.
    Get { key: String },

    /// Write one value, e.g. `models.claude-opus-5.input 5.0`.
    Set { key: String, value: String },

    /// Read the setup from another folder while this checkout has no
    /// `.spoolway/` of its own, or stop doing so with `--clear`.
    ///
    /// The folder is the checkout or worktree that holds the `.spoolway/`,
    /// as `~/dev/app-adopt`. It is stored as an absolute path. Once this
    /// checkout has its own `.spoolway/`, the line is deleted on its own.
    Source {
        /// The folder that holds the `.spoolway/` to read.
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        folder: Option<PathBuf>,

        /// Remove the source, so the project reads this checkout's own setup
        /// again.
        #[arg(long)]
        clear: bool,
    },

    /// Open the config file in `$VISUAL`, else `$EDITOR`, else `vim`, and
    /// re-validate it on save.
    ///
    /// The file is the interface — its comments carry every explanation — so
    /// editing it directly is the supported way to change several things at
    /// once. This merely saves finding the path and tells you immediately if
    /// what you wrote no longer parses.
    Edit,

    /// Open or create `overrides/config.toml`, the patch layer's own copy —
    /// never the tracked file `config edit` opens. With `--set`, write one
    /// key into it instead of opening an editor.
    Override {
        /// `<key>=<value>`, e.g. `dispatch.lane_quiet=5m`. Checked the way
        /// `config set` checks it, then written into the layer without
        /// opening an editor.
        #[arg(long = "set", value_name = "KEY=VALUE")]
        set: Option<String>,
    },
}

/// Manage the patch layer under `~/.spoolway/<project>/overrides/` — created
/// by `pipeline override`, `prompt override` and `config override`, one
/// entry per pipeline, prompt or config patched, and read alongside the
/// tracked files: config at every dispatcher pass, prompts at lane start,
/// pipeline patches by `pipeline show` at once but by a running dispatcher
/// only after a restart. Nothing here touches the checkout, so `git status`
/// never moves.
#[derive(Debug, Subcommand)]
pub enum OverrideCommand {
    /// Print the merge rule, what a patch may carry, and the four `override`
    /// commands.
    Contract,

    /// One line per overridden artifact: its kind and the keys it carries.
    List,

    /// Write a patched artifact's values into the tracked file — an
    /// ordinary diff, ready to review and commit. The entry stays in the
    /// layer until `override drop` removes it.
    Promote(OverrideTargetArgs),

    /// Remove one entry from the layer, one key of an entry when a key is
    /// given, or the whole layer when no target is named.
    Drop(OverrideDropArgs),
}

#[derive(Debug, Args)]
pub struct OverrideTargetArgs {
    /// A pipeline name, or the target as `override list` prints it:
    /// `pipelines/<name>.yml`, `prompts/<name>`, or `config.toml`.
    pub target: String,
}

#[derive(Debug, Args)]
pub struct OverrideDropArgs {
    /// Same forms as `override promote`'s target. Omit to clear everything.
    pub target: Option<String>,

    /// One key to remove from the target's patch, as `override list` prints
    /// it: `<step>.<key>`, `description`, `task_template` or `add_dirs` for a
    /// pipeline, a dotted key for `config.toml`.
    /// Refused on a prompt, whose override has no keys.
    #[arg(requires = "target")]
    pub key: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_args(argv: &[&str]) -> EvalArgs {
        let mut full = vec!["spoolway", "eval"];
        full.extend_from_slice(argv);
        match Cli::try_parse_from(full).unwrap().command {
            Command::Eval(args) => args,
            other => panic!("expected Command::Eval, got {other:?}"),
        }
    }

    /// `eval --by` takes only the five lane keys, and clap is what refuses
    /// anything else, listing the keys it does take.
    #[test]
    fn eval_by_takes_the_five_lane_keys_and_refuses_anything_else() {
        assert_eq!(eval_args(&[]).by, EvalBy::Pipeline, "opens by pipeline");
        assert_eq!(eval_args(&["--by", "group"]).by, EvalBy::Group);
        assert_eq!(eval_args(&["--by", "task"]).by, EvalBy::Task);
        assert_eq!(eval_args(&["--by", "step"]).by, EvalBy::Step);
        assert_eq!(eval_args(&["--by", "version"]).by, EvalBy::Version);
        let err = Cli::try_parse_from(["spoolway", "eval", "--by", "model"])
            .expect_err("`eval --by model` is not one of the five lane keys");
        let rendered = err.to_string();
        assert!(
            rendered.contains("[possible values: group, task, pipeline, step, version]"),
            "{rendered}"
        );
    }

    /// No command at all — only the globals, or nothing — is the screen;
    /// anything clap would answer on its own, `--help` and `--version`
    /// included, is not, and neither is any real command.
    #[test]
    fn bare_is_the_screen_only_with_no_command_typed() {
        let bare_from = |argv: &[&str]| {
            let argv = std::iter::once("spoolway").chain(argv.iter().copied());
            bare(&command(), argv.map(std::ffi::OsString::from))
        };

        let cli = bare_from(&[]).expect("nothing typed is the screen");
        assert!(matches!(cli.command, Command::Screen));
        let cli = bare_from(&["-C", "/tmp/proj", "--json"]).expect("globals only");
        assert_eq!(cli.repo, Some(PathBuf::from("/tmp/proj")));
        assert!(cli.json);

        assert!(bare_from(&["queue"]).is_none());
        assert!(bare_from(&["--help"]).is_none());
        assert!(bare_from(&["--version"]).is_none());
        assert!(bare_from(&["no-such-command"]).is_none());
    }

    /// Only bare `spoolway` is a screen. `queue` and `jobs` typed alone are
    /// refused with their usage, `dispatch --plain` is a flag that no longer
    /// exists, and `eval` alone is the printing command, not a screen.
    #[test]
    fn the_old_screen_commands_are_plain() {
        for verb in ["queue", "jobs"] {
            let err = Cli::try_parse_from(["spoolway", verb])
                .expect_err("a bare queue or jobs names no subcommand");
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand,
                "`spoolway {verb}` prints its usage"
            );
            assert!(bare(&command(), ["spoolway", verb].map(Into::into)).is_none());
        }

        let err = Cli::try_parse_from(["spoolway", "dispatch", "--plain"])
            .expect_err("`--plain` is gone");
        assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
        assert!(matches!(
            Cli::try_parse_from(["spoolway", "dispatch"])
                .unwrap()
                .command,
            Command::Dispatch(_)
        ));

        assert!(matches!(
            Cli::try_parse_from(["spoolway", "eval"]).unwrap().command,
            Command::Eval(_)
        ));
        assert!(bare(&command(), ["spoolway", "eval"].map(Into::into)).is_none());
    }

    /// `--runs` is gone: `--by task` is the one-row-per-run table now, and
    /// `--group`, `--task` and `--trial` narrow any `by` without it.
    #[test]
    fn runs_is_gone_and_its_narrowing_flags_stand_alone() {
        assert!(Cli::try_parse_from(["spoolway", "eval", "--runs"]).is_err());
        let args = eval_args(&[
            "--group",
            "audits",
            "--task",
            "solo-1",
            "--trial",
            "t1",
            "--pipeline-version",
            "1.1",
        ]);
        assert_eq!(args.group.as_deref(), Some("audits"));
        assert_eq!(args.task.as_deref(), Some("solo-1"));
        assert_eq!(args.trial.as_deref(), Some("t1"));
        assert_eq!(args.pipeline_version.as_deref(), Some("1.1"));
    }

    /// `--per-run` is gone, and its refusal names `--per-task`, the flag
    /// that replaced it, although clap finds the two too far apart to
    /// suggest one for the other by itself. Any other unknown flag, and
    /// `--per-run` passed to a command that never had it, is left as clap
    /// words it.
    #[test]
    fn per_run_is_refused_naming_per_task() {
        let refused = |argv: &[&str]| {
            let mut cmd = command();
            let err = cmd.try_get_matches_from_mut(argv).unwrap_err();
            let err = with_renamed_flag(err, &mut cmd);
            assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
            err.to_string()
        };
        let text = refused(&["spoolway", "eval", "--per-run"]);
        assert!(
            text.contains("tip: a similar argument exists: '--per-task'"),
            "{text}"
        );
        assert!(text.contains("Usage: spoolway eval --per-task"), "{text}");

        let text = refused(&["spoolway", "eval", "--zzzz"]);
        assert!(!text.contains("tip:"), "{text}");
        assert!(text.contains("Usage: spoolway eval [OPTIONS]"), "{text}");

        let text = refused(&["spoolway", "lane", "--per-run"]);
        assert!(!text.contains("--per-task"), "{text}");
        assert!(text.contains("Usage: spoolway lane"), "{text}");

        let text = refused(&["spoolway", "--per-run"]);
        assert!(!text.contains("--per-task"), "{text}");

        assert!(eval_args(&["--per-task"]).per_task);
    }

    fn try_lane_args(argv: &[&str]) -> Result<LaneArgs, clap::Error> {
        let mut full = vec!["spoolway", "lane"];
        full.extend_from_slice(argv);
        match Cli::try_parse_from(full)?.command {
            Command::Lane(args) => Ok(args),
            other => panic!("expected Command::Lane, got {other:?}"),
        }
    }

    fn lane_args(argv: &[&str]) -> LaneArgs {
        try_lane_args(argv).unwrap()
    }

    #[test]
    fn a_bare_lane_parses_with_no_lane_name() {
        let args = lane_args(&[]);
        assert_eq!(args.lane, None);
        assert_eq!(args.lines, 100);
        assert_eq!(args.message, None);
        assert!(!args.attach);
    }

    #[test]
    fn a_lane_alone_reads_it() {
        let args = lane_args(&["login · deploy"]);
        assert_eq!(args.lane.as_deref(), Some("login · deploy"));
        assert_eq!(args.message, None);
        assert!(!args.attach);
    }

    /// `-m` together with `--attach` asks for two different things from one
    /// turn, so clap refuses the combination before either body ever runs.
    #[test]
    fn message_and_attach_are_refused_together() {
        assert!(try_lane_args(&["login · deploy", "-m", "yes", "--attach"]).is_err());
    }

    #[test]
    fn lines_and_message_are_refused_together() {
        assert!(try_lane_args(&["login · deploy", "-n", "5", "-m", "yes"]).is_err());
    }

    #[test]
    fn lines_and_attach_are_refused_together() {
        assert!(try_lane_args(&["login · deploy", "-n", "5", "--attach"]).is_err());
    }

    /// `-m` and `--attach` both name a lane to act on; bare `spoolway lane -m
    /// ...` has nothing to answer, so clap refuses it rather than falling
    /// through to a body that would have to invent the same check.
    #[test]
    fn message_requires_a_lane() {
        assert!(try_lane_args(&["-m", "yes"]).is_err());
    }

    #[test]
    fn attach_requires_a_lane() {
        assert!(try_lane_args(&["--attach"]).is_err());
    }

    /// `queue add --no-tracking` repeats once per group, and with no group it
    /// is the bare flag: the next word being another flag is not read as a
    /// group named `--from`.
    #[test]
    fn queue_add_no_tracking_parses_named_and_bare() {
        fn parse(argv: &[&str]) -> Vec<String> {
            let mut full = vec!["spoolway", "queue", "add"];
            full.extend_from_slice(argv);
            match Cli::try_parse_from(full).unwrap().command {
                Command::Queue(QueueCommand::Add(args)) => args.no_tracking,
                other => panic!("not queue add: {other:?}"),
            }
        }
        assert!(parse(&["--from", "t/"]).is_empty());
        assert_eq!(
            parse(&["--from", "t/", "--no-tracking", "a", "--no-tracking", "b"]),
            ["a", "b"]
        );
        assert_eq!(
            parse(&["--no-tracking", "--from", "t/"]),
            [NO_TRACKING_BARE]
        );
        assert_eq!(
            parse(&["--from", "t/", "--no-tracking"]),
            [NO_TRACKING_BARE]
        );
        // An empty value is a value, not the bare flag.
        assert_eq!(parse(&["--no-tracking", "", "--from", "t/"]), [""]);
        assert_eq!(parse(&["--no-tracking=", "--from", "t/"]), [""]);
    }

    /// `eval --month` was a deprecated alias for the removed `spend --month`
    /// table. There is no alias left: clap refuses the flag outright.
    #[test]
    fn eval_month_is_gone() {
        assert!(Cli::try_parse_from(["spoolway", "eval", "--month", "2026-08"]).is_err());
    }

    /// `spoolway init` is the only way left to place, move or re-attach a
    /// home-mode checkout: `--adopt`, `--new-id` and `--take-over` are
    /// refused by the argument parser as unknown, and `spoolway workspace`
    /// is an unknown command.
    #[test]
    fn the_removed_placement_flags_and_command_are_unknown() {
        assert!(Cli::try_parse_from(["spoolway", "init", "--adopt", "api-8w4r2c"]).is_err());
        assert!(Cli::try_parse_from(["spoolway", "init", "--new-id"]).is_err());
        assert!(Cli::try_parse_from(["spoolway", "init", "--take-over"]).is_err());
        assert!(Cli::try_parse_from(["spoolway", "workspace", "move", "other"]).is_err());
    }

    /// Each removed `init` flag says what replaces it, in any spelling a
    /// script may still pass, rather than leaving clap to suggest the
    /// nearest flag it knows — `--tracker`, for `--take-over`. None of them
    /// shows in `--help`.
    #[test]
    fn the_removed_init_flags_name_what_replaces_them() {
        for (argv, says) in [
            (&["--take-over"][..], "drop it"),
            (&["--take-over", "--yes"][..], "drop it"),
            (
                &["--adopt", "api-8w4r2c"][..],
                "spoolway init --workspace <name>",
            ),
            (&["--adopt=ws/api"][..], "spoolway init --workspace <name>"),
            (&["--adopt"][..], "spoolway init --workspace <name>"),
            (&["--new-id"][..], "delete `.git/spoolway-id`"),
            (
                &["--new-id"][..],
                "`~/.spoolway/<label>-<id>/project.toml`, then",
            ),
        ] {
            let mut full = vec!["spoolway", "init"];
            full.extend_from_slice(argv);
            let err = Cli::try_parse_from(&full).expect_err("a removed flag is refused");
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{argv:?}"
            );
            let text = err.to_string();
            assert!(
                text.contains(says),
                "{argv:?} should say {says:?}, said:\n{text}"
            );
            assert!(!text.contains("tip:"), "{argv:?} offers a tip:\n{text}");
        }

        use clap::CommandFactory;
        let help = Cli::command()
            .find_subcommand_mut("init")
            .expect("init exists")
            .render_long_help()
            .to_string();
        for flag in ["--take-over", "--adopt", "--new-id"] {
            assert!(!help.contains(flag), "`init --help` shows {flag}");
        }
    }

    /// `jobs run` is refused with where running a routine now went, in any
    /// shape a script may still call it — no name, a name, extra words, a
    /// flag — and `jobs --help` no longer lists it.
    #[test]
    fn jobs_run_is_refused_with_the_routines_tab() {
        for argv in [
            &[][..],
            &["nightly-audit"][..],
            &["nightly-audit", "extra"][..],
            &["--help"][..],
            &["--json", "nightly-audit"][..],
        ] {
            let mut full = vec!["spoolway", "jobs", "run"];
            full.extend_from_slice(argv);
            let err = Cli::try_parse_from(&full).expect_err("`jobs run` is refused");
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{argv:?}"
            );
            let text = err.to_string();
            for says in [
                "`spoolway jobs run` is gone",
                "A job only fires on its schedule",
                "routines tab",
            ] {
                assert!(
                    text.contains(says),
                    "{argv:?} should say {says:?}, said:\n{text}"
                );
            }
            assert!(!text.contains("Usage:"), "{argv:?} prints a usage:\n{text}");
        }

        // clap's help subcommand answers before any value is parsed, so it
        // prints the refusal as the help itself.
        for argv in [&["jobs", "help", "run"][..], &["help", "jobs", "run"][..]] {
            let mut full = vec!["spoolway"];
            full.extend_from_slice(argv);
            let err = Cli::try_parse_from(&full).expect_err("help prints and exits");
            let text = err.to_string();
            assert_eq!(text.trim_end(), JOBS_RUN_GONE, "{argv:?}");
        }

        use clap::CommandFactory;
        let help = Cli::command()
            .find_subcommand_mut("jobs")
            .expect("jobs exists")
            .render_long_help()
            .to_string();
        let listed: Vec<&str> = help
            .lines()
            .filter_map(|line| line.strip_prefix("  ")?.split_whitespace().next())
            .collect();
        assert!(listed.contains(&"contract"), "{help}");
        assert!(listed.contains(&"list"), "{help}");
        assert!(!listed.contains(&"run"), "`jobs --help` lists run:\n{help}");
    }

    #[test]
    fn every_visible_command_has_a_help_heading() {
        use clap::CommandFactory;

        let placed: Vec<&str> = HELP_GROUPS
            .iter()
            .flat_map(|(_, names)| names.iter().copied())
            .collect();

        for sc in Cli::command().get_subcommands() {
            if sc.is_hide_set() {
                continue;
            }
            assert!(
                placed.contains(&sc.get_name()),
                "`{}` has no heading in HELP_GROUPS, so `spoolway --help` would not list it",
                sc.get_name()
            );
        }
    }

    #[test]
    fn every_heading_names_only_real_commands_once() {
        use clap::CommandFactory;
        use std::collections::HashSet;

        let cmd = Cli::command();
        let mut seen: HashSet<&str> = HashSet::new();
        for (heading, names) in HELP_GROUPS {
            for name in *names {
                assert!(
                    cmd.get_subcommands().any(|sc| sc.get_name() == *name),
                    "`{name}` under `{heading}` is not a command"
                );
                assert!(seen.insert(name), "`{name}` is under more than one heading");
            }
        }
    }

    #[test]
    fn the_top_level_help_prints_the_five_headings_in_order() {
        assert_eq!(HELP_GROUPS.len(), 5);
        let help = command().render_help().to_string();
        assert!(!help.contains("Working with someone else:"));
        let mut rest = help.as_str();
        for (heading, _) in HELP_GROUPS {
            let at = rest
                .find(heading)
                .unwrap_or_else(|| panic!("`{heading}` is missing from the top-level help"));
            rest = &rest[at + heading.len()..];
        }
    }

    #[test]
    fn removed_collaboration_verbs_are_unknown_commands() {
        for verb in ["adopt", "handover", "spend"] {
            let error = command()
                .try_get_matches_from(["spoolway", verb])
                .expect_err("a removed command must not parse");
            assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
        }
    }

    #[test]
    fn pipeline_override_reads_the_name_and_the_set_flag() {
        match Cli::try_parse_from([
            "spoolway",
            "pipeline",
            "override",
            "impl",
            "--set",
            "implement.model=claude-opus-5",
        ])
        .unwrap()
        .command
        {
            Command::Pipeline(PipelineCommand::Override(args)) => {
                assert_eq!(args.name, "impl");
                assert_eq!(args.set, "implement.model=claude-opus-5");
            }
            other => panic!("expected Command::Pipeline(Override), got {other:?}"),
        }
    }

    #[test]
    fn pipeline_override_requires_the_set_flag() {
        assert!(Cli::try_parse_from(["spoolway", "pipeline", "override", "impl"]).is_err());
    }

    #[test]
    fn prompt_override_reads_the_name() {
        match Cli::try_parse_from(["spoolway", "prompt", "override", "reviewer"])
            .unwrap()
            .command
        {
            Command::Prompt(PromptCommand::Override { name }) => assert_eq!(name, "reviewer"),
            other => panic!("expected Command::Prompt(Override), got {other:?}"),
        }
    }

    #[test]
    fn pipeline_copy_reads_from_and_to() {
        match Cli::try_parse_from(["spoolway", "pipeline", "copy", "impl", "impl-strict"])
            .unwrap()
            .command
        {
            Command::Pipeline(PipelineCommand::Copy(args)) => {
                assert_eq!(args.from, "impl");
                assert_eq!(args.to, "impl-strict");
            }
            other => panic!("expected Command::Pipeline(Copy), got {other:?}"),
        }
    }

    #[test]
    fn pipeline_promote_reads_the_name() {
        match Cli::try_parse_from(["spoolway", "pipeline", "promote", "impl-strict"])
            .unwrap()
            .command
        {
            Command::Pipeline(PipelineCommand::Promote(args)) => {
                assert_eq!(args.name, "impl-strict")
            }
            other => panic!("expected Command::Pipeline(Promote), got {other:?}"),
        }
    }

    #[test]
    fn prompt_copy_reads_from_and_to() {
        match Cli::try_parse_from(["spoolway", "prompt", "copy", "reviewer", "reviewer-strict"])
            .unwrap()
            .command
        {
            Command::Prompt(PromptCommand::Copy(args)) => {
                assert_eq!(args.from, "reviewer");
                assert_eq!(args.to, "reviewer-strict");
            }
            other => panic!("expected Command::Prompt(Copy), got {other:?}"),
        }
    }

    #[test]
    fn config_override_takes_no_arguments() {
        assert!(matches!(
            Cli::try_parse_from(["spoolway", "config", "override"])
                .unwrap()
                .command,
            Command::Config(ConfigCommand::Override { set: None })
        ));
    }

    #[test]
    fn config_source_takes_a_folder_or_clear_and_not_both() {
        let parse = |args: &[&str]| {
            let mut full = vec!["spoolway", "config", "source"];
            full.extend_from_slice(args);
            Cli::try_parse_from(full)
        };
        match parse(&["../adopt"]).unwrap().command {
            Command::Config(ConfigCommand::Source { folder, clear }) => {
                assert_eq!(folder, Some(PathBuf::from("../adopt")));
                assert!(!clear);
            }
            other => panic!("{other:?}"),
        }
        match parse(&["--clear"]).unwrap().command {
            Command::Config(ConfigCommand::Source { folder, clear }) => {
                assert_eq!(folder, None);
                assert!(clear);
            }
            other => panic!("{other:?}"),
        }
        assert!(parse(&[]).is_err(), "a bare `config source` names nothing");
        assert!(parse(&["../adopt", "--clear"]).is_err());
    }

    #[test]
    fn config_override_reads_the_set_flag() {
        match Cli::try_parse_from([
            "spoolway",
            "config",
            "override",
            "--set",
            "dispatch.lane_quiet=5m",
        ])
        .unwrap()
        .command
        {
            Command::Config(ConfigCommand::Override { set }) => {
                assert_eq!(set.as_deref(), Some("dispatch.lane_quiet=5m"));
            }
            other => panic!("expected Command::Config(Override), got {other:?}"),
        }
    }

    #[test]
    fn override_drop_reads_a_target_and_a_key_and_refuses_a_key_alone() {
        match Cli::try_parse_from(["spoolway", "override", "drop", "impl", "implement.model"])
            .unwrap()
            .command
        {
            Command::Override(OverrideCommand::Drop(args)) => {
                assert_eq!(args.target.as_deref(), Some("impl"));
                assert_eq!(args.key.as_deref(), Some("implement.model"));
            }
            other => panic!("expected Command::Override(Drop), got {other:?}"),
        }
    }

    #[test]
    fn override_list_promote_and_drop_parse() {
        assert!(matches!(
            Cli::try_parse_from(["spoolway", "override", "list"])
                .unwrap()
                .command,
            Command::Override(OverrideCommand::List)
        ));

        match Cli::try_parse_from(["spoolway", "override", "promote", "impl"])
            .unwrap()
            .command
        {
            Command::Override(OverrideCommand::Promote(args)) => {
                assert_eq!(args.target, "impl");
            }
            other => panic!("expected Command::Override(Promote), got {other:?}"),
        }

        match Cli::try_parse_from(["spoolway", "override", "drop"])
            .unwrap()
            .command
        {
            Command::Override(OverrideCommand::Drop(args)) => {
                assert_eq!((args.target, args.key), (None, None))
            }
            other => panic!("expected Command::Override(Drop), got {other:?}"),
        }
        match Cli::try_parse_from(["spoolway", "override", "drop", "config.toml"])
            .unwrap()
            .command
        {
            Command::Override(OverrideCommand::Drop(args)) => {
                assert_eq!(args.target.as_deref(), Some("config.toml"));
            }
            other => panic!("expected Command::Override(Drop), got {other:?}"),
        }
    }

    #[test]
    fn a_group_lists_its_commands_in_the_order_written() {
        let help = command().render_help().to_string();
        let block = help
            .split("Your work:")
            .nth(1)
            .and_then(|rest| rest.split("\n\n").next())
            .expect("the first group is in the help");
        let names: Vec<&str> = block
            .lines()
            .filter(|line| line.starts_with("  "))
            .filter_map(|line| line.split_whitespace().next())
            .collect();
        assert_eq!(
            names,
            vec![
                "queue", "group", "issue", "dispatch", "jobs", "eval", "publish"
            ]
        );
    }

    /// What `spoolway <name> --help` prints, rendered from the built `Command`
    /// rather than re-stated here.
    fn subcommand_long_help(name: &str) -> String {
        use clap::CommandFactory;
        Cli::command()
            .find_subcommand_mut(name)
            .unwrap_or_else(|| panic!("no `{name}` subcommand"))
            .render_long_help()
            .to_string()
    }

    /// `--unattended` help describes the assembled-`blocked` behaviour, not the
    /// "pipeline that does not stage `blocked`" a real binary never has any
    /// more — `Pipelines::assemble` materialises one onto every pipeline
    /// (finding 23).
    #[test]
    fn unattended_help_matches_assembled_blocked() {
        let help = subcommand_long_help("dispatch");
        assert!(
            !help.contains("does not stage `blocked`"),
            "stale two-branch description is back: {help}"
        );
        assert!(
            help.contains("one step past where the block was hit"),
            "{help}"
        );
        assert!(help.contains("materialises"), "{help}");
    }

    /// `update --help` describes what `src/update.rs` does now that it is
    /// only the binary installer: no file work of any kind, and no dead
    /// `--dry-run`/`--replace` flags that moved to `sync`.
    #[test]
    fn update_help_matches_what_update_does() {
        let help = subcommand_long_help("update");
        assert!(!help.contains("force-contract"), "{help}");
        assert!(!help.contains("--dry-run"), "{help}");
        assert!(!help.contains("--replace"), "{help}");
        assert!(!help.contains("key reference"), "{help}");
        assert!(help.contains("spoolway sync"), "{help}");
    }

    /// `sync --help` describes what `src/sync.rs` does — config values kept,
    /// pipeline key reference refreshed, `.gitignore` block removed, prompts and
    /// skeletons untouched — and no longer promises a task-skeleton block or the
    /// dead `--force-contract` flag (finding 24).
    #[test]
    fn sync_help_matches_what_sync_does() {
        let help = subcommand_long_help("sync");
        assert!(!help.contains("force-contract"), "{help}");
        assert!(
            !help.contains("Task skeletons and page templates carry"),
            "{help}"
        );
        assert!(help.contains("key reference"), "{help}");
    }

    /// `--setup` takes `repo` and `home` and nothing else. The setup menu's
    /// third entry, workspace only, is reached from the menu alone, so clap
    /// refuses every spelling of it here.
    #[test]
    fn init_setup_takes_only_repo_and_home() {
        for (value, want) in [("repo", Setup::Repo), ("home", Setup::Home)] {
            match Cli::try_parse_from(["spoolway", "init", "--setup", value])
                .unwrap()
                .command
            {
                Command::Init(args) => assert_eq!(args.setup, Some(want)),
                other => panic!("expected Command::Init, got {other:?}"),
            }
        }
        for value in [
            "workspace-only",
            "workspace_only",
            "workspace only",
            "workspace",
        ] {
            assert!(
                Cli::try_parse_from(["spoolway", "init", "--setup", value]).is_err(),
                "--setup {value} must be refused"
            );
        }
    }
}
