//! spoolway — a local-first agent pipeline.
//!
//! The pipeline is a graph of steps (`.spoolway/pipeline.yml`), each handled by a
//! named agent profile (`.spoolway/config.toml`). `spoolway dispatch` walks that
//! graph deterministically and only spends an LLM call where a step actually
//! calls for one. Nothing in the control flow is decided by a model.

mod agent;
mod archive_index;
mod ask;
mod assets;
mod browser;
mod claim;
mod claude_trust;
mod cli;
mod clock;
mod collapsed_groups;
mod command_step;
mod commands;
mod compose;
mod confdoc;
mod config;
mod confkv;
mod cron;
mod cut;
mod dispatch;
mod editor;
mod eval;
mod fault;
mod file_stamp;
mod fmt;
mod gitignore;
mod graph;
mod headless;
mod install;
mod jobs;
mod known_copies;
mod lane_alias;
mod load_notes;
mod local;
mod lock;
mod memory;
mod models;
mod mux;
mod overrides;
mod pipeline;
mod pipeline_snapshot;
mod platform;
mod problem_log;
mod problem_open;
mod prompt;
mod publish;
mod release;
mod release_notes;
mod reload;
mod repo;
mod retain;
// The whole module is `#[cfg(test)]` inside — a walk over `commands::
// report::route`, not anything production code calls.
mod route_sim;
mod runfiles;
// Not test-only any more: `doctor`'s live pane check needs a scratch
// directory to open one in, same as a test fixture does — see
// `commands::doctor::live_pane`.
mod scratch;
mod screen;
mod skeleton;
mod spend;
mod status;
mod sync;
mod sync_plans;
mod task;
mod task_template;
mod teardown;
mod tips;
mod tool_versions;
mod tracking;
mod transcript_index;
mod update;
mod usage;
mod version;
mod watch;

use std::path::PathBuf;

use anyhow::Result;

use cli::{
    AgentCommand, Command, ConfigCommand, GroupCommand, HerdrCommand, HookCommand, IssueCommand,
    JobsCommand, ModelsCommand, OverrideCommand, PipelineCommand, PromptCommand, QueueCommand,
    TaskCommand, TemplateCommand,
};
use pipeline::Pipelines;
use repo::Repo;

fn main() {
    // First, before any thread exists: an arena already created stays.
    memory::cap_arenas();
    memory::fix_thresholds();
    if let Err(err) = run() {
        // A refusal the caller corrects by typing something else, not a
        // failure: exit 2, and no `spoolway:` prefix on the text.
        if let Some(refusal) = err.downcast_ref::<commands::UsageRefusal>() {
            eprintln!("error: {refusal}");
            std::process::exit(2);
        }
        // The refusal of a second checkout reads as an error with advice of
        // its own, like a usage refusal, but it is a failed publish all the
        // same: exit 1.
        if let Some(second) = err.downcast_ref::<publish::SecondCheckout>() {
            eprintln!("error: {second}");
            std::process::exit(1);
        }
        // `{err:#}` prints the whole anyhow context chain, which is where the
        // useful part of a failure usually lives.
        eprintln!("spoolway: {err:#}");
        std::process::exit(1);
    }
}

/// `dispatch`'s own exit codes, folded back into the uniform `Result<()>`
/// every other command returns.
///
/// `commands::dispatch` answers in a process exit code rather than `()`
/// because three of its endings are not errors at all — an empty queue, a
/// lock already held, a run that dispatched and stopped on its own — and a
/// caller restarting it in a loop has to be able to tell them apart. Settled
/// here, once, rather than in `run`'s own match: every other arm there
/// really is just success or failure, and folding this one command's numbers
/// in among them would make the ordinary arms look like they carried the
/// same distinction.
///
/// `Ok(0)` — a run that dispatched and stopped on its own, or any other
/// ordinary success this command has not given its own code — takes the
/// normal `Ok(())` path below and so exits 0 like every other command.
/// `Ok(n)` for any other `n` exits directly with that code. Every error
/// falls through to `run`'s usual `Err` handling above, which prints it and
/// exits 1.
fn exit_dispatch(result: Result<i32>) -> Result<()> {
    match result {
        Ok(0) => Ok(()),
        Ok(code) => std::process::exit(code),
        Err(err) => Err(err),
    }
}

fn run() -> Result<()> {
    let cli = cli::parse();

    // Bare `spoolway` and the dispatcher its dispatch tab starts print no
    // note at all: the screen's first frame would wipe one, and the child's
    // stderr is the popup that names why it stopped. Each note waits for the
    // "before dispatching" popup or the overrides gate instead — see
    // `overrides::QUIET_NOTES`. Set before the first config load. A fatal
    // error still prints, from `main`.
    if matches!(&cli.command, Command::Screen)
        || matches!(&cli.command, Command::Dispatch(args) if args.screen)
    {
        overrides::quiet_notes();
    }

    // Before anything else, and before a repo is looked for: this is the
    // detached child a stale cache spawned, not a command anybody ran. It has
    // no project, wants no notice of its own, and its whole job is one
    // lookup, npm's or brew's, written to a file.
    if matches!(cli.command, Command::VersionCheck) {
        release::refresh();
        return Ok(());
    }

    // Release history belongs to the installed binary, not to a checkout.
    // Keep it ahead of cwd resolution and project discovery so it works from
    // an empty directory just as `--version` does.
    if let Command::WhatsNew(args) = &cli.command {
        commands::refuse_json("whats-new", cli.json)?;
        print!("{}", release_notes::whats_new(args.since.as_deref())?);
        return Ok(());
    }

    // Every other command keeps state under `$HOME/.spoolway/`. Without a
    // home, that path silently became the temp folder, and a project's
    // state landed there; refusing here means nothing is read or written.
    if platform::home_dir().is_none() {
        anyhow::bail!(
            "HOME is not set (or is empty); spoolway keeps its state under ~/.spoolway. Set HOME to your home directory and run it again"
        );
    }

    let cwd = cli.repo.clone().unwrap_or(std::env::current_dir()?);

    // Bare `spoolway` in a main checkout with nothing to read, while another
    // worktree holds a `.spoolway/`: a picker of those worktrees opens first,
    // on its own, since discovery would refuse before any screen opened and
    // nothing the picker draws needs a project. The pick is written as the
    // `source` line, and the start then goes on exactly as any other: the
    // ordinary discovery below finds the line and reads that folder. `esc`
    // leaves with nothing written. With no folder to offer, `source_choice`
    // is `None` and discovery gives its usual refusal.
    if matches!(cli.command, Command::Screen)
        && let Some(choice) = repo::source_choice(&cwd)
    {
        let Some(folder) = screen::source_picker::pick(&choice.folders) else {
            return Ok(());
        };
        repo::record_picked_source(&choice.project, &folder)?;
    }

    match &cli.command {
        // `init` is the one command that runs before a project exists, so it
        // resolves its own root rather than discovering one.
        Command::Init(args) => {
            let root = init_root(&cwd)?;
            let at = init_setup_folder(&cwd, &root, args)?;
            commands::init_in(&root, &at, args)
        }

        // Installing a binary is a fact about this machine's `PATH`, not
        // about any project — so this runs before a project is even looked
        // for, the same as `WhatsNew` above. `spoolway sync`, further down,
        // is the file work `update` used to also do, and that still needs a
        // real checkout to land in.
        Command::Update(_) => update::run(&cwd),

        // A machine-wide fact — which key runs this plugin's panes, in
        // `~/.config/herdr/config.toml` — not a project one: like `update`,
        // this runs before a project is even looked for.
        Command::Herdr(HerdrCommand::Bind(args)) => commands::herdr_bind(args),
        Command::Herdr(HerdrCommand::Unbind(args)) => commands::herdr_unbind(args),

        // A user-level install is a fact about this person's home, not about
        // any project, so like `update` it runs before a project is looked
        // for — a person can take the skills without ever running `init`.
        Command::Install(args) if args.user => {
            crate::install::report(crate::install::install_user(args.provider, args.force)?);
            Ok(())
        }

        // The one command that has to survive a config it cannot read, because
        // it is the command you run to find out what is wrong with it. Every
        // other command below dies on the parse error; `doctor` reports it and
        // checks what it can without it.
        Command::Doctor(args) => {
            let (repo, config_error, home_error) = Repo::discover_lenient(&cwd)?;
            // Loaded here rather than with `?`: a pipeline file that does not
            // parse is exactly what `doctor` exists to name, so the load
            // failure is handed in as a finding, the same way `config_error`
            // is, rather than aborting the command on it.
            let pipelines = Pipelines::load(&repo.checkout, &repo.config);
            // `clap` already refuses `--no-live` together with `--live` (see
            // `DoctorArgs`), so exactly one of these can be true here.
            let live = if args.no_live {
                commands::LiveCheckMode::Skip
            } else if args.live {
                commands::LiveCheckMode::Forced
            } else {
                commands::LiveCheckMode::Default
            };
            // `config_error` is about `Repo::setup_source`'s file — the one
            // `discover_lenient` reads. `doctor` loads `repo.checkout`'s own
            // copy again for everything it checks, and folds this one in as
            // a finding of its own rather than a gate — see its own doc.
            commands::doctor(
                &repo,
                pipelines,
                config_error,
                home_error,
                args.verbose,
                cli.json,
                live,
            )
        }

        // Before a project is discovered, and deliberately: what spoolway can
        // run is a fact about the binary and this machine's PATH, not about
        // any project — and the kind somebody runs this to ask about is
        // precisely the one no profile names yet. So it answers the same
        // standing anywhere. `verify --live` is the one part that wants a
        // project, for a model to run its turn on, and reaches for one
        // leniently: a config that does not parse costs it the default, not
        // the command.
        Command::Agent(AgentCommand::List) => commands::agent_list(cli.json),
        Command::Agent(AgentCommand::Verify(args)) => {
            let project = Repo::discover_lenient(&cwd).ok().and_then(|(repo, _, _)| {
                let pipelines = Pipelines::load(&repo.checkout, &repo.config).ok()?;
                Some((repo, pipelines))
            });
            commands::agent_verify(
                args,
                project.as_ref().map(|(repo, pipelines)| (repo, pipelines)),
                cli.json,
            )
        }

        // The config commands, and the migration, before the pipelines are
        // loaded — because these are the commands you run when the pipelines
        // are what is wrong. A pipeline file that will not parse refuses the
        // whole set, and `config set` is how you fix whatever else is broken
        // in `config.toml`: needing a valid set in order to run it would be a
        // locked door with the key inside. Same reasoning as `doctor` reading
        // a broken config.
        //
        // Every read below is against `repo.checkout`, not `repo.root`: a
        // command answers about the file actually in front of it. `set` and
        // `override promote` write `repo.checkout` too, through
        // `Repo::source_write_root`: in a worktree on its own branch that
        // is the worktree's copy, which the dispatcher does not read until
        // the branch merges. A borrowed, lane or detached-HEAD worktree is
        // refused. In a main checkout whose setup is a `source` folder they
        // write that folder's files.
        // `sync`, further down, writes against `repo.checkout` as well — see
        // its own module doc — and refuses only in a worktree that reads the
        // main checkout's setup. `update` writes no project file at all any
        // more, and is handled above, before a project is even discovered.
        Command::Config(ConfigCommand::Contract) => {
            commands::refuse_json("config contract", cli.json)?;
            commands::config_contract(&Repo::discover(&cwd)?)
        }
        Command::Config(ConfigCommand::Show) => {
            commands::refuse_json("config show", cli.json)?;
            commands::config_show(&Repo::discover(&cwd)?)
        }
        Command::Config(ConfigCommand::List) => {
            commands::config_list(&Repo::discover(&cwd)?, cli.json)
        }
        // Lenient like `config edit`/`override`, but for a different reason:
        // a checkout nothing claims yet is exactly what `config path` is for
        // — the skill reads `mode: null` and the workspace list from it
        // before proposing `spoolway init --workspace <name>`. See
        // `commands::config_path_anywhere`.
        Command::Config(ConfigCommand::Path) => commands::config_path_anywhere(&cwd, cli.json),
        Command::Config(ConfigCommand::Get { key }) => {
            commands::refuse_json("config get", cli.json)?;
            commands::config_get(&Repo::discover(&cwd)?, key)
        }
        Command::Config(ConfigCommand::Set { key, value }) => {
            let repo = Repo::discover(&cwd)?;
            // A lane that changed into the main checkout is not in its
            // worktree, so the folder check inside the command lets it
            // through. The environment still says it is a lane.
            commands::refuse_from_lane(
                &repo,
                &commands::CONFIG_SET,
                std::env::var(commands::TASK_ENV).is_ok(),
                None,
            )?;
            commands::config_set(&repo, key, value)
        }
        // Before a project is discovered: the refusal for a source that is
        // gone or holds no `.spoolway/` names this command as the way out,
        // and `Repo::discover` would stop on that same source first.
        Command::Config(ConfigCommand::Source { folder, .. }) => {
            commands::refuse_json("config source", cli.json)?;
            commands::config_source(&cwd, folder.as_deref())
        }
        // Lenient on purpose: a config that no longer parses is exactly when
        // you want to open it.
        Command::Config(ConfigCommand::Edit) => {
            let (repo, _, _) = Repo::discover_lenient(&cwd)?;
            commands::config_edit(&repo.checkout)
        }
        // Lenient for the same reason `config edit` is: an overrides/
        // config.toml that no longer parses is exactly when you want it
        // open.
        Command::Config(ConfigCommand::Override { set: None }) => {
            commands::refuse_json("config override", cli.json)?;
            let (repo, _, home_error) = Repo::discover_lenient(&cwd)?;
            commands::config_override(&repo, home_error.as_ref())
        }
        // Strict, unlike the editor form: the value is checked against the
        // config in effect, so a config that does not load has nothing to
        // check it against.
        Command::Config(ConfigCommand::Override { set: Some(set) }) => {
            commands::refuse_json("config override", cli.json)?;
            let repo = Repo::discover(&cwd)?;
            // Same as `config set`: the person's private layer is written
            // from wherever the lane stands.
            commands::refuse_from_lane(
                &repo,
                &commands::CONFIG_OVERRIDE,
                std::env::var(commands::TASK_ENV).is_ok(),
                None,
            )?;
            commands::config_override_set(&repo, set)
        }
        command => {
            // `sync` and `override drop` are the commands below that have to
            // survive a config this binary cannot load, for the same reason
            // `doctor` and `config edit`/`config override` read leniently
            // above. `sync` must reach its own read of `config.toml`:
            // `Repo::discover` would otherwise refuse a file still naming a
            // key this binary retired hard enough that `Config::load`
            // rejects it outright, before `sync` ever got the chance to be
            // the one command that brings a file like that forward (see
            // `crate::sync::config`). A file this lenient `Repo` still cannot
            // even parse as TOML is a different case: `sync::config` fails
            // loudly on that one itself, naming the file, rather than
            // leaving it to look like nothing was wrong. `override drop`
            // exists to remove an `overrides/config.toml` that does not
            // parse, and `Repo::discover` would stop on that file first.
            //
            // `dispatch reload` reads leniently too. A person reloads after
            // an edit, and the edit may be the one `config.toml` fails to
            // parse on. The running dispatcher then gives its own refusal,
            // and with no dispatcher the command prints its two lines, where
            // `Repo::discover` would end both with a raw parse error. It
            // needs only the project home and its lock file.
            // Every other command reaching this arm, bar `report` and
            // `stack` below, still dies on a config it cannot read.
            let lenient = matches!(
                command,
                Command::Sync(_)
                    | Command::Override(OverrideCommand::Drop(_))
                    | Command::Dispatch(cli::DispatchArgs {
                        command: Some(cli::DispatchCommand::Reload),
                        ..
                    })
            );
            let repo = if lenient {
                let (repo, _, home_error) = Repo::discover_lenient(&cwd)?;
                // The lenient read is for a config, not a home: a copied
                // checkout (two carry one id) is refused by every other
                // command, and `sync` writes into the home it would
                // otherwise wrongly share with the original. `dispatch
                // reload` would write its request into that shared home.
                if let Some(err) = home_error {
                    return Err(err);
                }
                repo
            } else if matches!(command, Command::Report(_) | Command::Stack(_)) {
                // Both run inside a dispatched task, so a config being edited
                // under the run must not end them: see `discover_live`.
                Repo::discover_live(&cwd)?
            } else {
                Repo::discover(&cwd)?
            };

            // Before anything can take a lock, and apart from the sweep below:
            // the sweep is skipped for `sync` and runs late on bare
            // `spoolway`, and both clear stale locks the problem log should
            // hear about.
            problem_log::register_locks(&repo);

            // Byproducts older than `housekeeping.retention_days`, and archived
            // tasks older than `housekeeping.archive_retention_days` when that
            // is set, go, once per process — see `retain` for the fixed split
            // between those and the directories a task's own work lives in,
            // which this never touches, bar a plan page or a mockup folder
            // in `plans/` that the swept tasks named or linked, once no task
            // names or links it. Here rather than behind
            // `init`, `doctor` or the `[config]` commands above: those exist to work on a project
            // whose config or layout is in question, and a sweep run ahead
            // of them would be one more thing to rule out.
            //
            // Skipped for the same reason under `sync`, `override drop` and
            // `dispatch reload`:
            // `repo.config` came from `discover_lenient` above, which is
            // `Config::default()` — a made-up `retention_days` — whenever the
            // merged load fails, and those commands exist to work on exactly
            // that config. Sweeping against a fabricated setting before a
            // person's own project is even readable is the thing this comment
            // already rules out for every command above; reaching this arm
            // at all must not put it back.
            //
            // Bare `spoolway` is the one command that does not wait for it
            // here: its sweep runs on a thread, so a large backlog never
            // holds the first frame back. The thread is waited for when
            // this arm ends, on every way out of it bar a second `ctrl-c`,
            // which kills the process on purpose — see
            // `retain::Background`.
            let _sweep = retain::sweep_for_start(
                &repo,
                lenient,
                matches!(command, Command::Screen),
                retain::sweep_once,
            );

            // The graph that *routes* the queue is the project's, read from
            // `repo.setup_source()` — `repo.root`, and never the checkout's,
            // unless the main checkout has no setup and the command runs in
            // a worktree that carries the only one. A lane of such a project
            // reads the folder its dispatcher runs on, whatever its own
            // worktree carries. A lane reports from inside its own worktree,
            // and a worktree's committed pipelines are not
            // the graph the dispatcher and the queue agree on: letting a
            // report route off them lets two branches disagree about where a
            // task goes next, and loses any pipeline edit the project has not
            // committed yet. The control-plane readers below load the
            // checkout's own copy instead — that is what they are for.
            //
            // While a dispatcher runs, `report`, `resume`, `restart`, `queue
            // resume`, `queue route` and `queue add` route on the copy it
            // loaded instead of this, and `queue list` and the board's rows
            // do the same per task — see `routing_for_task` and
            // `crate::pipeline_snapshot`.
            //
            // Read here, but not *demanded* here: the failure is handed to
            // `routing` and lands at the call sites that actually route. Most
            // commands below never ask — `stack`, `sync`, `pipeline check`,
            // `queue show` — and a project pipeline file that no longer
            // parses must not be what stops them, for the same reason the
            // config commands above run ahead of this at all. Nothing is more
            // certain to break every one of those at once than a rename
            // landing in a worktree before the project has it.
            let graph = Pipelines::load(&repo.setup_source(), &repo.config);
            // Not for the lenient commands: their `repo.config` may be the
            // defaults made up for a file that would not load, which says
            // nothing about this project.
            if !lenient {
                load_notes::record(&repo, graph.as_ref().err());
            }

            match command {
                Command::Init(_)
                | Command::Agent(_)
                | Command::Config(_)
                | Command::Doctor(_)
                | Command::WhatsNew(_)
                | Command::VersionCheck
                | Command::Update(_)
                | Command::Herdr(_) => {
                    unreachable!("handled above")
                }

                Command::Models { command: None } => models::run(&repo, routing(&graph)?, cli.json),
                Command::Models {
                    command: Some(ModelsCommand::Refresh(args)),
                } => models::refresh(&repo, args),
                // `--discard` is the one thing `eval` does rather than
                // prints, so it is answered before the printing path and
                // never reaches `eval::run`. It needs the two things a
                // reader never does — the pipelines, to tell a live agent
                // lane from a running command step, and a multiplexer to
                // stop either with.
                Command::Eval(args) if args.discard.is_some() => {
                    eval::refuse_per_task_beside_discard(args)?;
                    let mux = mux::backend(&repo)?;
                    let trial = args.discard.clone().expect("checked by the guard");
                    teardown::discard_trial(
                        &repo,
                        routing(&graph)?,
                        mux.as_ref(),
                        &trial,
                        args.force,
                    )
                }
                Command::Eval(args) => eval::run(&repo, args, cli.json, graph.as_ref().ok()),
                Command::Publish => {
                    commands::refuse_json("publish", cli.json)?;
                    publish::run(&repo)
                }
                Command::Report(args) => {
                    // The one place the lane's own step is read. Everything
                    // below takes it as an argument.
                    let started_for = std::env::var(dispatch::ENV_STEP).ok();
                    let own = args.task.clone().or_else(|| {
                        std::env::var(commands::TASK_ENV)
                            .ok()
                            .filter(|id| !id.is_empty())
                    });
                    let routed = routing_for_task(&repo, &graph, own.as_deref())?;
                    commands::report(&repo, &routed, args, started_for.as_deref())
                }
                Command::Stack(args) => commands::stack(&repo, args),
                Command::Resume(args) => {
                    let from_step = std::env::var(dispatch::ENV_STEP).ok();
                    let routed = routing_for_task(&repo, &graph, Some(&args.task))?;
                    commands::resume(&repo, &routed, args, from_step.as_deref())
                }
                Command::Restart(args) => {
                    let from_step = std::env::var(dispatch::ENV_STEP).ok();
                    let routed = routing_for_task(&repo, &graph, Some(&args.task))?;
                    commands::restart(&repo, &routed, args, from_step.as_deref())
                }
                Command::Lane(args) => {
                    let mux = mux::backend(&repo)?;
                    let in_lane = std::env::var(commands::TASK_ENV).is_ok();
                    commands::lane_cmd(
                        &repo,
                        routing(&graph)?,
                        mux.as_ref(),
                        args,
                        in_lane,
                        cli.json,
                    )
                }
                // Bare `spoolway` in a terminal: the one screen, holding the
                // dispatch, queue, jobs and eval tabs. Off a terminal no
                // command at all never gets this far — `cli::parse` prints
                // the grouped help instead.
                // A `[p]` publish from the eval tab may still be running
                // once the screen closes. Ending the process under it would
                // leave no record and a half-written file in the team's
                // folder, so it is waited for here.
                Command::Screen => {
                    let ran = screen::shell::run(&repo, routing(&graph)?, &cwd);
                    crate::publish::wait_at_exit();
                    ran
                }
                Command::Queue(QueueCommand::List) => {
                    let files = routing_for_rows(&repo, &graph)?;
                    commands::queue_list(&repo, &files, cli.json)
                }
                Command::Queue(QueueCommand::Show { task }) => {
                    commands::refuse_json("queue show", cli.json)?;
                    commands::queue_show(&repo, task)
                }
                Command::Queue(QueueCommand::Route { task }) => {
                    // Routed as `spoolway resume` routes, so the destination
                    // it prints is the one a resume takes.
                    let routed = routing_for_task(&repo, &graph, Some(task))?;
                    commands::queue_route(&repo, &routed, task, cli.json)
                }
                Command::Queue(QueueCommand::Add(args)) => {
                    commands::refuse_json("queue add", cli.json)?;
                    let in_lane = std::env::var(commands::TASK_ENV).is_ok();
                    // A running dispatcher's own pipelines, not the files —
                    // see `routing_for_task`. Handed over unread, because
                    // which pipelines it needs is only known once `--from`
                    // is read, and `--from -` can be read only once.
                    match pipeline_snapshot::LoadedPipelines::live(&repo) {
                        Some(loaded) => commands::queue_add_on(&repo, &loaded, args, in_lane),
                        None => commands::queue_add(&repo, routing(&graph)?, args, &cwd, in_lane),
                    }
                }
                Command::Queue(QueueCommand::Pause(args)) => {
                    commands::queue_pause(&repo, routing(&graph)?, &args.task, args.force)
                }
                Command::Queue(QueueCommand::Resume { task }) => {
                    let routed = routing_for_task(&repo, &graph, Some(task))?;
                    commands::queue_resume(&repo, &routed, task)
                }
                Command::Queue(QueueCommand::Unqueue(args)) => {
                    commands::queue_unqueue(&repo, routing(&graph)?, args)
                }

                // `cwd`, for the bare contract's `base`: the branch the
                // checkout this ran in has out, a worktree's own included.
                Command::Task(TaskCommand::Contract(args)) => {
                    commands::task_contract(&repo, routing(&graph)?, args, &cwd)
                }
                Command::Task(TaskCommand::Edit(args)) => commands::task_edit(&repo, args),

                Command::Issue(IssueCommand::Show(args)) => {
                    commands::issue_show(&repo, &args.reference)
                }

                Command::Pipeline(PipelineCommand::Show) => {
                    let read = Pipelines::load(&repo.checkout, &repo.config)?;
                    commands::pipeline_show(&repo, &read, cli.json)
                }
                Command::Pipeline(PipelineCommand::Check) => {
                    commands::refuse_json("pipeline check", cli.json)?;
                    // Not `?`: `pipeline check` is the command that names a
                    // pipeline file that will not parse, so the load failure
                    // is handed in and reported rather than aborting it.
                    let read = Pipelines::load(&repo.checkout, &repo.config);
                    commands::pipeline_check(&repo, read)
                }
                Command::Pipeline(PipelineCommand::List) => {
                    let read = Pipelines::load(&repo.checkout, &repo.config)?;
                    commands::pipeline_list(&repo, &read, cli.json)
                }
                Command::Pipeline(PipelineCommand::Contract) => {
                    // Not plain `load`: this command prints the pipeline
                    // file format, which needs no pipeline of this
                    // project's own to exist — see `Pipelines::load_or_empty`.
                    let read = Pipelines::load_or_empty(&repo.checkout, &repo.config)?;
                    commands::pipeline_contract(&repo, &read)
                }
                Command::Pipeline(PipelineCommand::Override(args)) => {
                    commands::refuse_json("pipeline override", cli.json)?;
                    commands::pipeline_override(&repo, &args.name, &args.set)
                }
                Command::Pipeline(PipelineCommand::Copy(args)) => {
                    commands::pipeline_copy(&repo, &args.from, &args.to, cli.json)
                }
                Command::Pipeline(PipelineCommand::Rename(args)) => {
                    commands::pipeline_rename(&repo, &args.old, &args.new, cli.json)
                }
                Command::Pipeline(PipelineCommand::Promote(args)) => {
                    commands::pipeline_promote(&repo, &args.name, cli.json)
                }

                // Read out of the checkout, like `pipeline show` and the
                // other file readers below — not `routing(&graph)`. A pipeline
                // edit made in a worktree has not landed on the project root
                // yet, and `prompt contract` exists to preview exactly that
                // edit before it does.
                Command::Prompt(PromptCommand::Contract(args)) => {
                    commands::refuse_json("prompt contract", cli.json)?;
                    // Not plain `load`: a project with no pipelines yet
                    // gets a pointer to `pipeline contract` instead of a
                    // load failure — see `Pipelines::load_or_empty` and
                    // `prompt::contract`.
                    let read = Pipelines::load_or_empty(&repo.checkout, &repo.config)?;
                    prompt::contract(&repo, &read, args)
                }
                Command::Prompt(PromptCommand::List) => {
                    commands::refuse_json("prompt list", cli.json)?;
                    let read = Pipelines::load(&repo.checkout, &repo.config)?;
                    prompt::list(&repo, &read)
                }
                Command::Prompt(PromptCommand::Show { name }) => {
                    commands::refuse_json("prompt show", cli.json)?;
                    prompt::show(&repo, name)
                }
                Command::Prompt(PromptCommand::Override { name }) => {
                    commands::refuse_json("prompt override", cli.json)?;
                    commands::prompt_override(&repo, name)
                }
                Command::Prompt(PromptCommand::Copy(args)) => {
                    commands::prompt_copy(&repo, &args.from, &args.to, cli.json)
                }

                Command::Override(OverrideCommand::Contract) => {
                    commands::refuse_json("override contract", cli.json)?;
                    commands::override_contract()
                }
                Command::Override(OverrideCommand::List) => {
                    commands::override_list(&repo, cli.json)
                }
                Command::Override(OverrideCommand::Promote(args)) => {
                    commands::override_promote(&repo, &args.target)
                }
                Command::Override(OverrideCommand::Drop(args)) => {
                    // Same as `config set`: a lane in the main checkout
                    // passes the folder check inside the command.
                    commands::refuse_from_lane(
                        &repo,
                        &commands::OVERRIDE_DROP,
                        std::env::var(commands::TASK_ENV).is_ok(),
                        None,
                    )?;
                    commands::override_drop(&repo, args.target.as_deref(), args.key.as_deref())
                }

                Command::Template(TemplateCommand::Contract) => {
                    commands::refuse_json("template contract", cli.json)?;
                    commands::template_contract(&repo)
                }
                Command::Hook(HookCommand::Contract) => {
                    commands::refuse_json("hook contract", cli.json)?;
                    commands::hook_contract(&repo)
                }

                Command::Group(GroupCommand::List) => {
                    commands::refuse_json("group list", cli.json)?;
                    commands::group_list(&repo)
                }

                Command::Jobs(JobsCommand::Contract) => commands::jobs_contract(&repo, cli.json),
                Command::Jobs(JobsCommand::List) => commands::jobs_list(&repo, cli.json),
                // Refused while parsing, so it never gets this far — see
                // `JobsRunArgs`.
                Command::Jobs(JobsCommand::Run(_)) => {
                    unreachable!("`jobs run` is refused by its argument parser")
                }

                // Before `routing`: a reload is what a person reaches for after
                // an edit, and the edit may be the one the files' pipelines
                // fail to load on, or `config.toml` itself (see `lenient`
                // above). The dispatcher it asks does the loading.
                Command::Dispatch(cli::DispatchArgs {
                    command: Some(cli::DispatchCommand::Reload),
                    ..
                }) => {
                    commands::refuse_json("dispatch reload", cli.json)?;
                    exit_dispatch(commands::dispatch_reload(&repo))
                }
                Command::Dispatch(args) => match routing(&graph) {
                    Ok(pipelines) => exit_dispatch(commands::dispatch(&repo, pipelines, args)),
                    // Refused here, before `commands::dispatch` is reached, so
                    // the line it writes for every other refusal is written
                    // for this one too.
                    Err(err) => {
                        commands::log_refused(&repo, &err);
                        Err(err)
                    }
                },
                Command::Install(args) => {
                    // A home-mode project promises to write nothing into its
                    // checkout, and a project skill folder sits inside it, so
                    // its skills go to the user folder with or without `--user`.
                    let installed = if crate::repo::workspace_clone(&repo.root).is_some() {
                        crate::install::install_user(args.provider, args.force)?
                    } else {
                        // `repo.root` is the main checkout even from inside a
                        // linked worktree, so writing there would change the
                        // person's main checkout and leave the worktree the
                        // command ran in untouched. A linked worktree asks
                        // git for its own top level instead, which also
                        // covers one that borrows the main checkout's
                        // `.spoolway/`.
                        let root = if crate::repo::is_linked_worktree(&cwd) {
                            crate::repo::toplevel_raw(&cwd)?
                        } else {
                            repo.root.clone()
                        };
                        crate::install::install(&root, args.provider, args.force)?
                    };
                    crate::install::report(installed);
                    Ok(())
                }
                Command::Sync(args) => {
                    commands::refuse_json("sync", cli.json)?;
                    sync::run_asking(&repo, args, std::env::var_os(dispatch::ENV_STEP).is_some())
                }
            }
        }
    }
}

/// The project's routing graph, for a command that actually routes.
///
/// The load itself runs for every command; only the commands below it that
/// name this pay for a project pipeline file that no longer parses. That
/// split is the whole point: `stack`, `sync`, `pipeline check` and
/// `queue show` do not route, and stopping them because some *other* file
/// under `.spoolway/pipelines/` is unreadable is how `pipeline check` — the
/// command you run to find out which file — came to be unrunnable exactly
/// when it was wanted.
///
/// A fresh [`anyhow::Error`] because the stored one cannot be moved out of a
/// borrow and is not [`Clone`]; `{err:#}` carries the whole context chain, so
/// the message a caller sees is the one [`Pipelines::load`] wrote.
fn routing(graph: &Result<Pipelines>) -> Result<&Pipelines> {
    graph.as_ref().map_err(|err| anyhow::anyhow!("{err:#}"))
}

/// The files' pipelines for a reader that routes many tasks, such as `queue
/// list`. While a dispatcher runs it routes every row on that dispatcher's
/// copy and reads the files for none, so a pipeline file somebody half-saved
/// mid-run must not refuse it: the files' failure is demanded only when no
/// dispatcher runs, as for [`routing`]. In its place the reader gets the
/// dispatcher's whole copy, a real graph to route on should that dispatcher
/// stop before the reader looks again.
fn routing_for_rows<'a>(
    repo: &Repo,
    graph: &'a Result<Pipelines>,
) -> Result<std::borrow::Cow<'a, Pipelines>> {
    match (graph, pipeline_snapshot::LoadedPipelines::live(repo)) {
        (Ok(files), _) => Ok(std::borrow::Cow::Borrowed(files)),
        (Err(_), Some(loaded)) => {
            // The clashed names too: left out, a task held by a name clash
            // would read "no pipeline `hotfix`" here instead of held.
            let mut names = loaded.names();
            names.extend(loaded.clash_names());
            match loaded.pipelines(&names) {
                Ok(copy) => Ok(std::borrow::Cow::Owned(copy)),
                Err(_) => routing(graph).map(std::borrow::Cow::Borrowed),
            }
        }
        (Err(_), None) => routing(graph).map(std::borrow::Cow::Borrowed),
    }
}

/// The routing graph for a command that moves one task, or names where
/// resuming it goes: the running dispatcher's own copy of that task's
/// pipeline when a dispatcher is up, and [`routing`]'s files when none is —
/// see [`pipeline_snapshot::for_task`].
fn routing_for_task<'a>(
    repo: &Repo,
    graph: &'a Result<Pipelines>,
    task: Option<&str>,
) -> Result<std::borrow::Cow<'a, Pipelines>> {
    match pipeline_snapshot::for_task(repo, task) {
        Some(routed) => routed.map(std::borrow::Cow::Owned),
        None => routing(graph).map(std::borrow::Cow::Borrowed),
    }
}

/// The project `spoolway init` acts on: the main checkout if `cwd` is a
/// linked worktree of one, the git toplevel if there is one, otherwise here.
/// Where the setup files land is [`init_setup_folder`]'s to say, which is
/// this folder except while the main checkout has no setup.
///
/// A linked worktree's own `git rev-parse --show-toplevel` answers with the
/// worktree itself, which is never the project: a project of its own there
/// would be a second one, ignored, while the shared `.git` is stamped for the
/// main checkout. So a linked worktree asks `repo::main_checkout`, and every
/// other checkout, whatever the layout of its git directory, takes the
/// toplevel git reports for it. A worktree is only ever where the setup is
/// written, and [`init_setup_folder`] decides that.
///
/// A linked worktree of a `--separate-git-dir` clone that nothing has
/// stamped or listed is refused: git has no way to name the main checkout
/// (`git worktree list` gives the git directory in its place), and setting
/// up the worktree would register a path the main checkout and every other
/// worktree never find again.
///
/// A repo whose top has no setup yet and that carries a `.spoolway/` below
/// it is refused too, by `repo::refuse_nested_setup`.
fn init_root(cwd: &std::path::Path) -> Result<PathBuf> {
    let top = if repo::is_linked_worktree(cwd) {
        let Some(main) = repo::main_checkout(cwd) else {
            anyhow::bail!(
                "{} is a linked worktree, and spoolway cannot tell which checkout it was cut from, \
                 because its git directory sits outside that checkout\n  run `spoolway init` in \
                 the main checkout first, or pass `-C <main checkout>` — every worktree finds \
                 the project from there afterwards",
                cwd.display()
            );
        };
        main
    } else {
        // A main checkout is the top git reports for it, whatever layout its
        // git directory has. Asking `main_checkout` first sent `init` in a
        // `--separate-git-dir` checkout to whichever folder an earlier stamp
        // had recorded for the shared git directory — the original, when the
        // checkout was a copy of it — and wrote the setup there.
        match repo::toplevel_raw(cwd) {
            Ok(top) => top,
            // Not a repository: there is no top to be below, so `init` goes
            // on in the folder it was run in.
            Err(_) => return Ok(cwd.to_path_buf()),
        }
    };
    // One project per clone, at the top of the repo. A setup further down
    // would be a second project for the same clone, so `init` refuses to add
    // a first one beside it — from a linked worktree as much as from the
    // main checkout.
    repo::refuse_nested_setup(&top)?;
    Ok(top)
}

/// The folder `spoolway init` writes the setup into, for the project whose
/// main checkout is `project`, as [`init_root`] resolved it.
///
/// That is `project` itself, except for one case: `init` run in a linked
/// worktree while the main checkout has no setup of its own. Then the setup
/// is written into that worktree, so a person can commit it on the feature
/// branch that adds it, and `init` records the worktree as the project's
/// `source` until the branch is merged. Once the main checkout has a
/// `.spoolway/` or is a home-mode clone, `init` acts on it, as it did before.
/// `--setup home` and `--workspace` ask for a setup that belongs to no branch,
/// so they act on the main checkout too.
///
/// Called after [`init_root`], which has already refused a worktree whose main
/// checkout cannot be named, so that refusal stays ahead of this branch.
fn init_setup_folder(
    cwd: &std::path::Path,
    project: &std::path::Path,
    args: &cli::InitArgs,
) -> Result<PathBuf> {
    let home_setup = args.setup == Some(cli::Setup::Home) || args.workspace.is_some();
    // A main checkout listed as a workspace clone is a project with a setup
    // already chosen, even when its `config/` is missing or the workspace file
    // will not read. Asked the strict way, so that case still reaches the
    // refusal `init` makes for it on the main checkout, with nothing written.
    if home_setup
        || !repo::is_linked_worktree(cwd)
        || repo::workspace_clone_checked(project)?.is_some()
        || config::own_setup_dir_in(project).is_dir()
    {
        return Ok(project.to_path_buf());
    }
    let top = repo::toplevel_raw(cwd)?;
    // The same rule `init_root` applies to the top it resolves: a second
    // setup further down would be a second project for the same clone.
    repo::refuse_nested_setup(&top)?;
    Ok(top)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::PathExt;

    /// While a dispatcher runs, a task routes on that dispatcher's copy of
    /// its own pipeline, and only that one — so pipeline files that no
    /// longer load fail nothing. With none running, the files speak, broken
    /// or not.
    #[test]
    fn a_task_routes_on_the_running_dispatchers_copy_of_its_own_pipeline() {
        let (repo, _root) = crate::commands::testutil::fixture("routing-for-task");
        crate::commands::testutil::add(&repo, "t1", &[]);
        let broken: Result<Pipelines> = Err(anyhow::anyhow!("t.yml does not parse"));

        let err = routing_for_task(&repo, &broken, Some("t1")).unwrap_err();
        assert!(err.to_string().contains("t.yml does not parse"), "{err:#}");

        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        pipeline_snapshot::write(&repo, &Pipelines::builtin(), &repo.config.unattended).unwrap();
        let routed = routing_for_task(&repo, &broken, Some("t1")).unwrap();
        assert_eq!(routed.names(), vec!["default"]);

        // A task that cannot be read gets nothing to route on, and the
        // command's own read of it says why.
        let routed = routing_for_task(&repo, &broken, Some("missing")).unwrap();
        assert!(routed.names().is_empty());
        let routed = routing_for_task(&repo, &broken, Some("../escape")).unwrap();
        assert!(routed.names().is_empty());
    }

    /// While a dispatcher runs and the files will not load, a row reads the
    /// dispatcher's copy, and a task held by a name clash is still held
    /// there, not "no pipeline". Fails before the change: the copy was built
    /// from the loaded names alone, which leave a clashed name out.
    #[test]
    fn rows_fall_back_to_the_dispatchers_copy_with_its_name_clashes() {
        let (repo, _root) = crate::commands::testutil::fixture("routing-for-rows-clash");
        let mut held = Pipelines::builtin();
        held.clashes.insert(
            "hotfix".to_string(),
            pipeline::Clash {
                tracked: "/r/.spoolway/pipelines/hotfix.yml".into(),
                private: "/h/local/pipelines/hotfix.yml".into(),
            },
        );
        let broken: Result<Pipelines> = Err(anyhow::anyhow!("t.yml does not parse"));
        let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        pipeline_snapshot::write(&repo, &held, &repo.config.unattended).unwrap();

        let routed = routing_for_rows(&repo, &broken).unwrap();

        assert!(routed.clashes.contains_key("hotfix"));
        assert!(routed.pipelines.contains_key("default"));
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap_or_else(|e| panic!("git {args:?} in {dir:?}: {e}"));
        assert!(status.success(), "git {args:?} in {dir:?} failed");
    }

    /// `init_root` picks the folder `spoolway init` writes into. A linked
    /// worktree's own `git rev-parse --show-toplevel` answers with the
    /// worktree itself, not the main checkout it was cut from — so running
    /// `init` from inside one must still resolve to the main checkout,
    /// never the worktree, or it sets up a second, ignored project there.
    #[test]
    fn init_root_from_a_linked_worktree_resolves_to_the_main_checkout() {
        let base = crate::scratch::root("init-root-worktree");
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("work");
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        std::fs::write(work.join("f.txt"), "x").unwrap();
        git(&work, &["add", "f.txt"]);
        git(&work, &["commit", "-q", "-m", "x"]);

        let wt = base.join("task-wt");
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

        let root = init_root(&wt).unwrap();
        assert_eq!(
            root.canonical().unwrap(),
            work.canonical().unwrap(),
            "`spoolway init` run from a linked worktree must act on the \
             main checkout {work:?}, not the worktree {wt:?} it was \
             resolved from — got {root:?}"
        );
    }

    /// `repo::main_checkout` answers `None`, not a wrong guess, for a fresh
    /// `--separate-git-dir` clone nothing has stamped yet — see that
    /// function's own doc. `init_root` has to fall through to `toplevel_raw`
    /// for that case, which answers the checkout itself correctly, or the
    /// very first `spoolway init` in such a clone would write into — and
    /// stamp — the wrong folder entirely, with no way to ever reach the
    /// real one afterwards.
    #[test]
    fn init_root_falls_through_to_toplevel_for_an_unstamped_separate_git_dir_clone() {
        let base = crate::scratch::root("init-root-separate-git-dir");
        let _ = std::fs::remove_dir_all(&base);
        let git_dir = base.join("elsewhere").join("git");
        std::fs::create_dir_all(git_dir.parent().unwrap()).unwrap();
        let work = base.join("work");
        git(
            &base,
            &[
                "init",
                "-q",
                "-b",
                "main",
                &format!("--separate-git-dir={}", git_dir.display()),
                work.to_str().unwrap(),
            ],
        );
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);

        let root = init_root(&work).unwrap();
        assert_eq!(
            root.canonical().unwrap(),
            work.canonical().unwrap(),
            "the very first `spoolway init` in a fresh --separate-git-dir \
             clone must still target the checkout itself, not the git \
             directory's own parent — got {root:?}"
        );
    }

    /// From a linked worktree of a `--separate-git-dir` clone that nothing
    /// has stamped or listed, neither `main_checkout` nor git can name the
    /// main checkout, and `toplevel_raw` answers the worktree itself.
    /// `init_root` must refuse rather than hand that worktree to `init`,
    /// which registered it as a project no other checkout could find.
    #[test]
    fn init_root_refuses_a_linked_worktree_whose_main_checkout_cannot_be_found() {
        let base = crate::scratch::root("init-root-separate-git-dir-worktree");
        let _ = std::fs::remove_dir_all(&base);
        let git_dir = base.join("repos").join("foo.git");
        std::fs::create_dir_all(git_dir.parent().unwrap()).unwrap();
        let work = base.join("work");
        git(
            &base,
            &[
                "init",
                "-q",
                "-b",
                "main",
                &format!("--separate-git-dir={}", git_dir.display()),
                work.to_str().unwrap(),
            ],
        );
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        std::fs::write(work.join("f.txt"), "x").unwrap();
        git(&work, &["add", "f.txt"]);
        git(&work, &["commit", "-q", "-m", "x"]);
        let wt = base.join("task-wt");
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

        let err = crate::platform::test_home::with_home(&base.join("home"), || init_root(&wt))
            .expect_err("the worktree must not be taken for the project");
        let said = format!("{err:#}");
        assert!(
            said.contains("linked worktree") && said.contains("main checkout"),
            "the refusal says to run init in the main checkout: {said}"
        );
    }

    /// A copy of a `--separate-git-dir` checkout shares the original's git
    /// directory, so the path an earlier `init` recorded there names the
    /// original. `init` in the copy must still write into the copy.
    #[test]
    fn init_root_in_a_copied_separate_git_dir_checkout_is_the_copy() {
        let base = crate::scratch::root("init-root-separate-git-dir-copy");
        let _ = std::fs::remove_dir_all(&base);
        let git_dir = base.join("repos").join("foo.git");
        std::fs::create_dir_all(git_dir.parent().unwrap()).unwrap();
        let work = base.join("work");
        git(
            &base,
            &[
                "init",
                "-q",
                "-b",
                "main",
                &format!("--separate-git-dir={}", git_dir.display()),
                work.to_str().unwrap(),
            ],
        );
        std::fs::write(
            git_dir.join("spoolway-root"),
            work.canonical().unwrap().display().to_string(),
        )
        .unwrap();
        let copy = base.join("copy");
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(
            copy.join(".git"),
            std::fs::read_to_string(work.join(".git")).unwrap(),
        )
        .unwrap();

        let root = init_root(&copy).unwrap();
        assert_eq!(root.canonical().unwrap(), copy.canonical().unwrap());
    }

    /// One project per clone: a repo with a `.spoolway/` below its top is
    /// refused before `init` writes a second one beside it.
    #[test]
    fn init_root_refuses_a_repo_with_a_setup_below_its_top() {
        let base = crate::scratch::root("init-root-nested-setup");
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("work");
        std::fs::create_dir_all(work.join("vendor").join(".spoolway")).unwrap();
        std::fs::write(work.join("vendor/.spoolway/config.toml"), "").unwrap();
        git(&work, &["init", "-q", "-b", "main"]);

        let err = init_root(&work).expect_err("a nested setup is not a place to add a second one");
        assert!(
            format!("{err:#}").contains("vendor/.spoolway is not at the top of the repo"),
            "{err:#}"
        );
    }

    /// The refusal holds from a linked worktree too, and a top that already
    /// has its setup is not refused for a `.spoolway/` kept below it, such as
    /// a fixture.
    #[test]
    fn init_root_refuses_nested_setups_from_a_worktree_but_not_beside_a_top_one() {
        let base = crate::scratch::root("init-root-nested-worktree");
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("work");
        std::fs::create_dir_all(work.join("vendor").join(".spoolway")).unwrap();
        std::fs::write(work.join("vendor/.spoolway/config.toml"), "").unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-q", "-m", "x"]);
        let wt = base.join("wt");
        git(
            &work,
            &["worktree", "add", "-q", "-b", "b", wt.to_str().unwrap()],
        );

        let err = init_root(&wt).expect_err("a worktree is no way around the refusal");
        assert!(
            format!("{err:#}").contains("vendor/.spoolway is not at the top of the repo"),
            "{err:#}"
        );

        std::fs::create_dir_all(work.join(".spoolway")).unwrap();
        init_root(&work).expect("a top that has its setup may run init again");
    }

    /// A linked worktree and the main checkout it was cut from, in a scratch
    /// folder of their own.
    /// The scratch root is handed back too, and removes the folders when it
    /// drops.
    fn main_and_worktree(
        name: &str,
    ) -> (
        crate::scratch::ScratchRoot,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let base = crate::scratch::root(name);
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("work");
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "x"]);
        let wt = base.join("wt");
        git(
            &work,
            &["worktree", "add", "-q", "-b", "b", wt.to_str().unwrap()],
        );
        (base, work, wt)
    }

    /// While the main checkout has no setup, `init` in a linked worktree
    /// writes that worktree. Fails before the change: there was no such
    /// choice, and `init` always wrote the main checkout.
    #[test]
    fn init_writes_a_worktree_while_the_main_checkout_has_no_setup() {
        let (_base, work, wt) = main_and_worktree("init-folder-worktree");
        let args = cli::InitArgs::default();
        assert_eq!(init_setup_folder(&wt, &work, &args).unwrap(), wt);
        assert_eq!(init_setup_folder(&work, &work, &args).unwrap(), work);
    }

    /// A main checkout listed as a workspace clone is acted on, not its
    /// worktree, whether or not its `config/` is still there. Fails before the
    /// change: the lenient read of the clone let the worktree branch write
    /// first, and refuse only afterwards.
    #[test]
    fn init_acts_on_a_main_checkout_listed_in_a_workspace() {
        let (_base, work, wt) = main_and_worktree("init-folder-listed");
        let home = _base.join("home");
        crate::platform::test_home::with_home(&home, || {
            let clone = repo::create_workspace(&work).unwrap();
            let args = cli::InitArgs::default();
            assert_eq!(init_setup_folder(&wt, &work, &args).unwrap(), work);
            std::fs::remove_dir_all(clone.config_dir()).unwrap();
            assert_eq!(init_setup_folder(&wt, &work, &args).unwrap(), work);
        });
    }

    /// Once the main checkout has a `.spoolway/`, or a home-mode setup was
    /// asked for, `init` in a worktree acts on the main checkout as before.
    #[test]
    fn init_acts_on_the_main_checkout_once_it_has_a_setup_or_home_is_asked() {
        let (_base, work, wt) = main_and_worktree("init-folder-main");
        let home = cli::InitArgs {
            setup: Some(cli::Setup::Home),
            ..cli::InitArgs::default()
        };
        assert_eq!(init_setup_folder(&wt, &work, &home).unwrap(), work);
        let named = cli::InitArgs {
            workspace: Some("w".into()),
            ..cli::InitArgs::default()
        };
        assert_eq!(init_setup_folder(&wt, &work, &named).unwrap(), work);

        std::fs::create_dir_all(work.join(".spoolway")).unwrap();
        let args = cli::InitArgs::default();
        assert_eq!(init_setup_folder(&wt, &work, &args).unwrap(), work);
    }
}
