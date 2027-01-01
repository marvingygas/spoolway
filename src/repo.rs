//! Locating the repo spoolway is operating on, and the thin git wrapper every
//! other module goes through.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::platform::PathExt;
use crate::task::{self, Task};

/// A repo with spoolway state in it: the root directory, its loaded config,
/// and the project's own home directory.
#[derive(Debug, Clone)]
pub struct Repo {
    pub root: PathBuf,
    /// The checkout `root` was discovered from — the linked worktree itself
    /// when a command runs in one that carries its own `.spoolway/`, `root`
    /// again in the main checkout and in a worktree that carries none (see
    /// [`Repo::borrowed`]). `root` still names the one project every command's
    /// queue, lane state and lock agree on; `checkout` is where the tracked
    /// control plane — pipelines, prompts, task skeletons — is actually read
    /// from, so a person's worktree validates its own branch's files rather
    /// than the main checkout's. See [`Repo::prompts_dir`] and friends.
    ///
    /// A lane is the exception while the project's main checkout has no
    /// setup of its own: its `checkout` is the folder its dispatcher reads,
    /// whatever its own branch carries. That is `root`, which answers with
    /// a `source` folder when there is one, or the linked worktree the
    /// dispatcher found the setup in. Where the main checkout has a setup, a
    /// lane's `checkout` is its own worktree when that carries one, as for a
    /// person.
    pub checkout: PathBuf,
    /// Whether `checkout` is a folder the command borrows instead of the
    /// setup of the worktree it ran in. That is the main checkout, when the
    /// linked worktree carries no `.spoolway/` of its own, and for a lane of a
    /// project whose main checkout has no setup, the folder its dispatcher
    /// reads, even when the lane's own worktree carries one. The setup is then
    /// read as it is there, and there is no setup of this worktree's for a
    /// command to write — see [`Repo::checkout_note`] and `sync::run`.
    pub borrowed: bool,
    /// Whether the command started in a worktree under
    /// [`Repo::worktree_root`], which is a dispatcher lane's. Where
    /// `checkout` is `root` and says nothing about the lane, this is the
    /// only record of where the command ran: in home mode, and in a lane
    /// whose branch has no `.spoolway/` and so [`borrowed`](Repo::borrowed)
    /// the main checkout's. It is read from the starting
    /// directory and never from `SPOOLWAY_WORKTREE`, which a person's shell
    /// can carry by accident. See [`Repo::in_lane_worktree`].
    pub started_in_lane: bool,
    /// Whether the caller says the command runs in a lane's own environment,
    /// which is `SPOOLWAY_TASK` being set. A lane that changed into the main
    /// checkout is outside every lane worktree, so `started_in_lane` cannot
    /// see it. This is the caller's word and never read here: `main.rs` sets
    /// it through [`Repo::with_lane_env`], and it stays `false` in the
    /// library, so a test that runs inside a real lane is unaffected. Only
    /// the refusals of a lane's writes read it: [`Repo::refuse_in_lane`],
    /// [`Repo::tracked_write_root`] and [`Repo::source_write_root`], which
    /// skips the source for it. [`Repo::in_lane_worktree`] and
    /// [`Repo::writable_source`] do not, because they also decide where a
    /// write lands, as `sync`'s does.
    pub lane_env: bool,
    pub config: Config,
    /// `~/.spoolway/<label>-<id>/` — where every runtime file this project's
    /// spoolway writes actually lives, `<label>` and `<id>` being
    /// [`crate::mux::project_home`]'s own answer for `root`. See
    /// [`Repo::home`] for why this is a field rather than a method computed
    /// from `root` on every call: a test fixture sets it to a scratch
    /// directory directly, so nothing under test ever depends on the real
    /// `$HOME`.
    pub home: PathBuf,
}

/// The ids of the `.md` files in a queue directory — [`Repo::queued_ids`]
/// for any clone's queue.
fn queued_ids_under(queue: &Path) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    let Ok(entries) = std::fs::read_dir(queue) else {
        return ids;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("md")
            && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
        {
            ids.insert(stem.to_string());
        }
    }
    ids
}

/// How long [`Repo::remote_branch_answer`] waits for `origin` to answer.
///
/// The dispatcher asks inside its pass, where nothing else runs while it
/// waits. An ssh transport stuck on a prompt, or only slow, would otherwise
/// hold every other task back. The ask is then given up on and answers
/// `None`, the same as an `origin` that is offline: it could not be asked.
/// Each caller decides what that means; the running pass holds the task and
/// says so, and the dispatcher's start-up check lets it through. Ten seconds
/// matches [`crate::mux`]'s bound on the fetch of the same remote.
const REMOTE_ASK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// What [`Repo::parent_work`] found out about a cut task's first dependency.
#[derive(Debug, PartialEq, Eq)]
pub enum ParentWork {
    /// Nothing is missing, or nothing can be: run on.
    Fine,
    /// The dependency's branch tip `tip` is inside the task, which the caller
    /// records in [`crate::task::Frontmatter::parent_work_tip`]: handover
    /// squashes the branch later, and ancestry no longer shows it.
    Inside { tip: String },
    /// The dependency's commits, on `branch`, are not in `task_branch`, and
    /// the dependency opened no pull request to carry them to the base.
    Missing {
        dependency: String,
        branch: String,
        task_branch: String,
    },
    /// `gh` could not say whether the dependency has a pull request.
    Unknown,
}

/// Where a tracked write lands, as [`Repo::tracked_write_root`] decides it.
#[derive(Debug)]
pub struct TrackedWrite<'a> {
    /// The folder whose tracked files the command writes: a checkout, or the
    /// project's `source` folder, which `source` below says.
    pub root: std::borrow::Cow<'a, Path>,
    /// The branch `root` is on when it is a worktree's own copy, `None` in
    /// the main checkout, where the write is the copy the dispatcher reads.
    pub branch: Option<String>,
    /// Whether `root` is the folder the project's setup is read from while its
    /// main checkout has none. It need not sit on a branch, so it is named by
    /// its folder.
    pub source: bool,
}

impl TrackedWrite<'_> {
    /// The line printed after a write that landed in a worktree's own copy or
    /// in the source folder, or `None` in the main checkout, where there is
    /// nothing to add.
    pub fn note(&self) -> Option<String> {
        if self.source {
            return Some(format!(
                "  spoolway uses {} as its setup",
                shorten_home(&self.root)
            ));
        }
        self.branch
            .as_ref()
            .map(|branch| format!("  the main checkout keeps its own copy until {branch} merges"))
    }
}

/// The `file=` of a `config.broken` line for `config.toml`, which is read with
/// the override layer merged onto it. A pipeline that does not parse is the
/// other file, written by `main`.
pub const CONFIG_BROKEN_FILE: &str = "config.toml";

impl Repo {
    /// Find the project a command is operating on.
    ///
    /// A task worktree is a checkout of the same repo and carries `.spoolway/`
    /// with it — config, the pipeline and prompts are all tracked. So walking
    /// up for a `.spoolway` directory finds the *worktree*, whose `queue/` is
    /// empty because task files are deliberately untracked. A lane calling
    /// `spoolway report` from there would never find its own task.
    ///
    /// Ask git instead: from a linked worktree, the common git dir points at
    /// the main checkout, which is the project.
    pub fn discover(start: &Path) -> Result<Repo> {
        let start = start
            .canonical()
            .with_context(|| format!("resolving {}", start.display()))?;
        let main = main_checkout(&start);
        let root = Repo::root(&start, main.as_deref())?;
        // Settled ahead of `bind`, which would otherwise mint a stamp and a
        // home for a project that has nothing to read.
        let lane_home = crate::mux::project_home(&root)
            .ok()
            .filter(|home| started_in_lane(&start, home));
        let (checkout, borrowed) = follow_dispatcher(
            checkout_for(&start, &root, main.as_deref()),
            &root,
            lane_home.as_deref(),
        );
        let source = setup_source(&root, &checkout);
        // The folder that supplies the setup carries no `.spoolway/` only
        // when a lane found its project's main checkout on a branch without
        // it (see `root`), and its dispatcher has recorded no setup folder for
        // it to follow. Everything this command would read from there is the
        // built-in defaults, which is not the config the run is on, so it
        // stops and says where the directory went. `report` and `stack` take
        // the dispatcher's record instead — see `discover_live`.
        if !crate::config::setup_dir_in(&source).is_dir() {
            return Err(Config::missing_error(&source));
        }
        // Checked here, once, rather than in every accessor that creates a
        // directory under a home on demand: `bind` is what decides which
        // `~/.spoolway/<name>/` this checkout is allowed to write into,
        // proceeding, recording a move, or refusing outright — see `bind`'s
        // own doc for the seven states this settles between. `doctor` takes
        // the same fact as a finding through `discover_lenient`'s
        // `bind_lenient`, and a test fixture that sets `home` by hand never
        // comes through here.
        //
        // Ahead of the config, which reads the overrides layer out of this
        // same home: a first command on a fresh clone has no home until
        // `bind` makes one.
        let home = bind(&root)?;
        clear_source_once_merged(&root, &home);
        let started_in_lane = started_in_lane(&start, &home);
        let config = match Config::load(&source) {
            Ok(config) => config,
            Err(err) => {
                // The home is known without the file that failed: `bind`
                // settled it from the project's stamp above, so the line can
                // be written where this project's own log lives. The `Repo`
                // stands on the defaults only to name that log.
                let stand_in = Repo {
                    borrowed,
                    started_in_lane,
                    lane_env: false,
                    root,
                    checkout,
                    config: Config::default(),
                    home,
                };
                crate::problem_open::raise(
                    &stand_in,
                    &crate::problem_log::Problem::new(
                        crate::problem_log::Kind::ConfigBroken,
                        format!("{err:#}"),
                    )
                    .field("file", CONFIG_BROKEN_FILE),
                );
                return Err(err);
            }
        };
        let repo = Repo {
            borrowed,
            started_in_lane,
            lane_env: false,
            root,
            checkout,
            config,
            home,
        };
        // A config that loads closes what the last command that could not
        // load it opened.
        crate::problem_open::clear(
            &repo,
            crate::problem_log::Kind::ConfigBroken,
            &[("file".to_string(), CONFIG_BROKEN_FILE.to_string())],
        );
        Ok(repo)
    }

    /// [`Repo::discover`] for a command that runs inside a dispatched task
    /// — a lane's `report`, a `spoolway stack` step — and so may start while
    /// `config.toml` or the override layer is mid-edit.
    ///
    /// A config that does not parse, or a `config.toml` that is gone, would
    /// otherwise end the command before it did anything, and the task would
    /// be parked as having produced no output. While a dispatcher is running
    /// and has recorded a config that loaded cleanly (see
    /// [`crate::pipeline_snapshot::record_config`]) the command runs on that
    /// one and says on stderr which file it could not read. Without one, the
    /// error stands: it names the file, and the command runs again once the
    /// file is fixed. The record is written on the first pass whose reload
    /// succeeds, so a lane launched before that — by a dispatcher started
    /// over a broken or missing `config.toml` — has none.
    ///
    /// A missing file with no record is the defaults only where no
    /// dispatcher holds the lock and the checkout still has its
    /// `.spoolway/`, as it is for every other command: a project no
    /// dispatcher has run in has no config to fall back on. Under a live
    /// dispatcher it is the missing-file error, because the defaults would
    /// drop the caps that run holds. A record that cannot be decoded is an
    /// error, never "no record".
    pub fn discover_live(start: &Path) -> Result<Repo> {
        let (mut repo, config_error, home_error) = Repo::discover_lenient(start)?;
        if let Some(err) = home_error {
            return Err(err);
        }
        let source = repo.setup_source();
        let missing = config_error.is_none() && !Config::path_in(&source).exists();
        let problem = match config_error {
            Some(err) => err,
            None if missing => Config::missing_error(&source),
            None => return Ok(repo),
        };
        match crate::pipeline_snapshot::recorded_config(&repo) {
            Ok(Some(config)) => {
                eprintln!(
                    "note: running on the last good config, because it cannot be read now: \
                     {problem:#}"
                );
                repo.config = config;
                Ok(repo)
            }
            Ok(None)
                if missing
                    && crate::config::setup_dir_in(&source).is_dir()
                    && crate::lock::Lock::holder(&repo.lock_file())?.is_none() =>
            {
                Ok(repo)
            }
            Ok(None) => Err(problem),
            Err(record) => bail!("{problem:#}; and {record:#}"),
        }
    }

    /// The project, plus the reason its config could not be read, if it could
    /// not be read.
    ///
    /// `doctor` is the reason this exists — most commands are right to die on
    /// a config they cannot parse (all but `report` and `stack`, which fall
    /// back on the dispatcher's last good one: see [`Repo::discover_live`]),
    /// but `doctor` is the command you
    /// reach for *because* the config is wrong, so it takes the parse error
    /// as a finding rather than a reason not to start — but `main` reaches
    /// for it from several other places too, wherever opening a broken file
    /// is the point (`config edit`, `config override`) or a best-effort
    /// answer beats a hard failure (`agent verify`, the update-check
    /// notice). The defaults `Repo.config` gets in place of a config that
    /// would not parse are not reported on by any of them: they exist so
    /// there is a `Repo` to hang whatever each caller can still do without
    /// one.
    ///
    /// The stamped home is read the same tolerant way, for the same reason
    /// — a permissions problem or a corrupt repository resolving it must
    /// not stop discovery either — through
    /// [`crate::mux::project_home_lenient`]. The two errors are not
    /// independent in one direction: `Config::load` reads the overrides
    /// layer out of the home that just failed to resolve, and can fail for
    /// the same reason, so a broken home is read here with
    /// `Config::load_tracked` instead,
    /// keeping `config_error` a fact about the tracked file alone rather
    /// than a second name for the same failure. A broken config with a
    /// perfectly good home is the ordinary, independent case this still
    /// covers.
    pub fn discover_lenient(
        start: &Path,
    ) -> Result<(Repo, Option<anyhow::Error>, Option<anyhow::Error>)> {
        Repo::discover_lenient_as(start, Bind::Settle)
    }

    pub(crate) fn discover_lenient_as(
        start: &Path,
        mode: Bind,
    ) -> Result<(Repo, Option<anyhow::Error>, Option<anyhow::Error>)> {
        let start = start
            .canonical()
            .with_context(|| format!("resolving {}", start.display()))?;
        let main = main_checkout(&start);
        let root = Repo::root(&start, main.as_deref())?;
        let (home, home_error) = bind_lenient(&root, mode);
        if home_error.is_none() {
            clear_source_once_merged(&root, &home);
        }
        let started_in_lane = started_in_lane(&start, &home);
        let (checkout, borrowed) = follow_dispatcher(
            checkout_for(&start, &root, main.as_deref()),
            &root,
            started_in_lane.then_some(home.as_path()),
        );
        let source = setup_source(&root, &checkout);
        // `Config::load` reads the overrides layer out of the home that
        // `home_error` above just failed to settle, so calling it the
        // ordinary way here could fail again for the identical reason and
        // report one real problem (a broken home) as two (a broken home
        // *and* a broken config).
        // Read the tracked file alone when that has already happened; only
        // when the home resolved is a config failure worth telling apart
        // from it at all.
        let loaded = if home_error.is_some() {
            Config::load_tracked(&source)
        } else {
            Config::load(&source)
        };
        match loaded {
            Ok(config) => Ok((
                Repo {
                    borrowed,
                    started_in_lane,
                    lane_env: false,
                    root,
                    checkout,
                    config,
                    home,
                },
                None,
                home_error,
            )),
            Err(err) => Ok((
                Repo {
                    borrowed,
                    started_in_lane,
                    lane_env: false,
                    root,
                    checkout,
                    config: Config::default(),
                    home,
                },
                Some(err),
                home_error,
            )),
        }
    }

    /// The project directory `start` belongs to, before anything is read out of
    /// it. `start` is already canonicalized, and `main` is `main_checkout`'s
    /// own answer for it — both callers resolve each once and share them with
    /// [`checkout_of`], so this makes no `git rev-parse` call that a caller
    /// has not already paid for.
    ///
    /// The root is the top of the repo: one project per clone. The main
    /// checkout's setup wins when it has one, or the folder its `source` line
    /// names stands in for it, so a linked worktree on a branch with none
    /// reads it. A `.spoolway/` found anywhere else below
    /// the top is refused by name rather than taken as a second root.
    fn root(start: &Path, main: Option<&Path>) -> Result<PathBuf> {
        if let Some(main) = main.filter(|dir| crate::config::setup_dir_in(dir).is_dir()) {
            return Ok(main.to_path_buf());
        }

        // A lane of a dispatcher that found the project's only setup somewhere
        // else: in a linked worktree, as adoption has it, while the lane's own
        // worktree is cut from a base that carries none. The main checkout is
        // the project, and `follow_dispatcher` points the lane at that setup.
        if let Some(main) = main
            && lane_of_dispatcher(start, main)
        {
            return Ok(main.to_path_buf());
        }

        // The main checkout sits on a branch with no `.spoolway/`, no
        // workspace lists it, and `start` is in a linked worktree that carries
        // its own. The walk below would take that copy as a second root, and
        // `bind` would then record the worktree as the project, or refuse a
        // later command in the main checkout for sharing its id, advising a
        // `spoolway init` that detaches the project. The project is still the
        // main checkout, registered or not. What it reads is `setup_source`'s
        // to say: this worktree's setup for a person's command. A lane never
        // reaches this branch with a readable record, because the branch
        // above answered it; one with no record stops in `discover` on the
        // missing directory, and `discover_live` reads the dispatcher's
        // config record instead. The worktree's own top is what is compared,
        // not `start`: a subdirectory of the bare main checkout, or a
        // worktree on a branch without `.spoolway/`, gets the refusal below.
        // A worktree nested inside the main checkout is left to the walk as
        // well: `checkout_of` takes everything under the main checkout for
        // the main checkout itself, so a command writing to `checkout` would
        // put a stray `.spoolway/` there.
        let top = git_toplevel(start).ok();
        if let (Some(main), Some(top)) = (main, top.as_deref())
            && !top.starts_with(main)
            && crate::config::tracked_setup_dir_in(top).is_dir()
        {
            return Ok(main.to_path_buf());
        }

        // The walk stops at the checkout's own top. Left unbounded, it
        // climbed out of the repository and on up to `$HOME`, where the
        // global `~/.spoolway/` — every project's state, not a project's
        // control plane — read as a `.spoolway` directory of its own, and a
        // `queue add` run on a branch without `.spoolway/` silently queued
        // into `~/.spoolway/<user>/`. Outside any repository there is no top
        // to stop at, and the two identity checks below are what stand
        // between the walk and that same directory.
        let state_root = global_state_root();
        let found = start
            .ancestors()
            .take_while(|dir| top.as_deref().is_none_or(|top| dir.starts_with(top)))
            .filter(|dir| *dir != state_root && crate::config::setup_dir_in(dir) != state_root)
            .find(|dir| crate::config::setup_dir_in(dir).is_dir());
        if let Some(dir) = found {
            // One project per clone, at the top of the repo. A setup found
            // further down would be a second root for the same clone, with
            // its own queue and an id stamped over the first one's.
            if let Some(top) = top.as_deref().filter(|top| dir != *top) {
                bail!("{}", not_at_the_top(dir, top));
            }
            return Ok(dir.to_path_buf());
        }

        // No `.spoolway/` anywhere in the checkout. That used to fall back to
        // the toplevel with a default config, which is how a checkout on the
        // wrong branch became a project with no files in it. Two answers now,
        // both errors: a checkout that *is* a registered project has its
        // `.spoolway/` on some other branch, and is told so by name; anything
        // else was never initialised.
        if let Some(top) = top.as_deref() {
            let project = main.unwrap_or(top);
            // Best-effort: this only sharpens the error below into a more
            // specific one, so a resolution failure here just falls through
            // to the generic bail rather than replacing it with a different
            // error about a question nobody asked.
            let binding = crate::mux::project_home(project)
                .ok()
                .and_then(|home| read_binding(&home).ok().flatten());
            let pointer = binding.as_ref().map(|binding| &binding.root);
            if let Some(pointer) = pointer
                && (pointer == project || pointer == top)
            {
                // The line was written by hand, so a folder that has since
                // moved or lost its `.spoolway/` is named here rather than
                // met with the generic advice about another branch.
                if let Some(source) = binding.as_ref().and_then(|binding| binding.source.as_ref()) {
                    if !source.is_absolute() {
                        bail!(
                            "the source {} is not an absolute path\n  write the full path of \
                             the folder, as /home/you/dev/app-adopt, in `source` in {}",
                            source.display(),
                            crate::mux::project_home(project)
                                .map(|home| home.join(BINDING_FILE).display().to_string())
                                .unwrap_or_else(|_| BINDING_FILE.to_string()),
                        );
                    }
                    bail!(
                        "the source {} holds no .spoolway/\n  point it at a folder that does: \
                         spoolway config source <folder>\n  or clear it: spoolway config source \
                         --clear",
                        shorten_home(source),
                    );
                }
                bail!(
                    "{} is a spoolway project, but `.spoolway/` is not on branch `{}` — check \
                     out a branch that carries it, run `spoolway init` here, or read it from \
                     another folder: spoolway config source <folder>",
                    top.display(),
                    branch_or_detached(top),
                );
            }
        }
        // Nothing here names *this* checkout by any workspace that could be
        // read — but before falling through to the generic "no spoolway
        // project found", ask once more, fallibly: a broken workspace file
        // is exactly how that generic message gets reached for a checkout
        // that *is* listed, just in a `project.toml` nobody could read. That
        // deserves its own error naming the file, not the same "run
        // `spoolway init`" that would convert this very clone to repo mode.
        //
        // A match here, rather than an error, means the opposite kind of
        // gap: `start` is listed, its workspace's `project.toml` reads
        // fine, but `setup_dir_in` above still found no directory — the
        // workspace's own `config/` is missing. Naming that folder here,
        // rather than falling through, is what stops `spoolway init` from
        // reading this the same as a checkout nobody has ever set up and
        // writing a fresh default config into a workspace other clones
        // still share.
        if let Some(clone) = workspace_clone_checked(start)? {
            bail!(
                "{} is listed as a clone of {}, but {} does not exist\n  restore it by hand, or \
                 remove this checkout's entry from {} by hand to leave the workspace",
                start.display(),
                clone.workspace.display(),
                clone.config_dir().display(),
                clone.workspace.join(BINDING_FILE).display(),
            );
        }

        // Nothing here names *this* checkout — but a workspace elsewhere on
        // this machine may still be naming one that moved or was deleted
        // without being re-attached. Each workspace `start` would actually
        // take such an entry's queue over in — see `stale_workspace_clones`
        // for the exact rule — gets its own `init --workspace` line; see
        // the `home-mode-discovery` task's non-goal on not going further
        // than reporting one.
        let stale = stale_workspace_clones(start);
        if stale.is_empty() {
            bail!(
                "no spoolway project found at or above {} (run `spoolway init` there first)",
                start.display()
            )
        }
        bail!(
            "no spoolway project found at or above {}\n  run `spoolway init` there first — or, \
             if this is a clone that moved, re-attach it:\n{}",
            start.display(),
            stale
                .iter()
                .map(|line| format!("  {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    /// Whether `err` is one of [`Repo::root`]'s "nothing claims this
    /// checkout" refusals — the two bails just above that share the "no
    /// spoolway project found" sentence, plus [`workspace_clone_checked`]'s
    /// own bail, which reaches here through `workspace_clone_checked(start)?`
    /// in `Repo::root` when no readable workspace lists `start` and a broken
    /// workspace file elsewhere on the machine leaves undecided whether it
    /// would have. That third case is swallowed because the answer is
    /// unknown, not because it is known to be "no": the broken file might
    /// be exactly the one naming this checkout. What `config path` owes a
    /// person then is the list with that file in it, carrying its own
    /// `error` field, so they can see which workspace to repair.
    ///
    /// Every other error `Repo::discover` can return (a `.spoolway/` on
    /// another branch, a listed clone whose own folder is gone, two
    /// workspaces both claiming this root, …) is a case where something
    /// readable does name this checkout, and each needs a person's action
    /// `config path` has no business papering over — which is why only
    /// these three are swallowed here.
    ///
    /// `commands::config_path_anywhere` is the one caller that treats this
    /// as an answer — `mode: null` plus the workspace list — rather than a
    /// hard failure.
    pub(crate) fn is_unclaimed(err: &anyhow::Error) -> bool {
        let message = err.to_string();
        message.starts_with("no spoolway project found at or above")
            || message.starts_with("this checkout is in no workspace spoolway can read, and ")
    }

    /// Does this repo have a remote to push to and fetch from at all?
    pub fn has_remote(&self) -> bool {
        self.git(&["remote"])
            .map(|out| !out.trim().is_empty())
            .unwrap_or(false)
    }

    /// Whether `origin` has `branch`, asked of the remote directly rather
    /// than of this checkout's own remote-tracking refs — a branch nobody
    /// here has ever fetched still answers `git ls-remote` honestly, which
    /// is the whole point of accepting a base only `origin` has ever seen.
    ///
    /// Git's own credential prompt is turned off: a private remote this
    /// process has no terminal to answer for must fail outright rather than
    /// hang a queue submission or a dispatcher start on a password nobody
    /// is there to type. Prompts the environment variable does not reach, such
    /// as an ssh passphrase, are met by [`REMOTE_ASK_TIMEOUT`].
    ///
    /// The failure is kept apart from the answer: `Some` when `origin` really
    /// answered, `None` when it could not be asked — offline, a refused
    /// credential, a timeout. A caller that acts on "it does not exist"
    /// (pausing a task for a person) must not act on that. A repository with
    /// no `origin` answers `Some(false)`: there is nothing to ask.
    pub fn remote_branch_answer(&self, branch: &str) -> Option<bool> {
        if !self.has_remote() {
            return Some(false);
        }
        // The full ref, never the bare name: `ls-remote` reads a pattern as
        // a glob matched against the tail of a ref, starting at a `/`
        // boundary, so a bare `gh-412-checkout` would answer `true` for a
        // real `refs/heads/task/gh-412-checkout` it never named at all
        // (review finding 1).
        let full_ref = format!("refs/heads/{branch}");
        match crate::mux::git_within(
            &self.root,
            &["ls-remote", "--heads", "origin", &full_ref],
            REMOTE_ASK_TIMEOUT,
            true,
        ) {
            crate::mux::GitWithin::Finished {
                success: true,
                stdout,
                ..
            } => Some(!stdout.is_empty()),
            _ => None,
        }
    }

    /// Every branch `origin` has, from one `git ls-remote` that names no
    /// pattern: a submission asks this once and reads each of its branches
    /// from the answer, rather than putting a question per branch. `None`
    /// when `origin` could not be asked, as for [`Repo::remote_branch_answer`],
    /// which this shares the credential prompt and the limit with. A
    /// repository with no `origin` answers an empty set, without running git.
    ///
    /// Each listed ref is stripped of exactly `refs/heads/`, so a caller
    /// looking a branch up in the set matches the whole name and never the
    /// tail of another.
    pub fn remote_heads_answer(&self) -> Option<std::collections::BTreeSet<String>> {
        if !self.has_remote() {
            return Some(std::collections::BTreeSet::new());
        }
        match crate::mux::git_within(
            &self.root,
            &["ls-remote", "--heads", "origin"],
            REMOTE_ASK_TIMEOUT,
            true,
        ) {
            crate::mux::GitWithin::Finished {
                success: true,
                stdout,
                ..
            } => Some(
                String::from_utf8_lossy(&stdout)
                    .lines()
                    .filter_map(|line| line.split_whitespace().nth(1))
                    .filter_map(|name| name.strip_prefix("refs/heads/"))
                    .map(str::to_string)
                    .collect(),
            ),
            _ => None,
        }
    }

    /// The checkout that has `branch` out, if any.
    ///
    /// The main checkout is one entry among the worktrees here, so a plan
    /// branch is found the same way whether it is the branch the dispatcher was
    /// started on or one of several beside it.
    pub fn worktree_for(&self, branch: &str) -> Result<Option<PathBuf>> {
        let listing = self.git(&["worktree", "list", "--porcelain"])?;
        let wanted = format!("refs/heads/{branch}");

        let mut path: Option<PathBuf> = None;
        for line in listing.lines() {
            if let Some(rest) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(rest));
            } else if let Some(reference) = line.strip_prefix("branch ")
                && reference.trim() == wanted
            {
                return Ok(path);
            }
        }
        Ok(None)
    }

    /// Every task checkout git lists under [`Repo::worktree_root`] that no
    /// queued task owns, as its path and the branch it has out.
    ///
    /// Deleting a running task's queue file takes the task off the board but
    /// leaves its worktree and branch behind, and nothing else reports it.
    /// A checkout counts as owned when a parsed queued task records its path,
    /// or names its branch. A queue file that will not parse still belongs to
    /// a live task, so any branch `queue add` could have given its file-name
    /// id owns the checkout too. Only branches under `task/` are looked at,
    /// so the scratch checkouts `pipeline contract` cuts under the same root
    /// are not taken for leftovers.
    pub fn orphaned_task_checkouts(&self, tasks: &[Task]) -> Result<Vec<(PathBuf, String)>> {
        let listing = self.git(&["worktree", "list", "--porcelain"])?;
        let root = self.worktree_root();
        let unparsed: Vec<String> = self
            .queued_ids()
            .into_iter()
            .filter(|id| !tasks.iter().any(|task| task.id() == id))
            .collect();
        let owned = |path: &Path, branch: &str| {
            tasks.iter().any(|task| {
                task.front.worktree_path.as_deref().map(Path::new) == Some(path)
                    || task
                        .front
                        .branch
                        .as_deref()
                        .unwrap_or(&task::default_branch(task.id()))
                        == branch
            }) || unparsed
                .iter()
                .any(|id| task::branch_belongs_to(branch, id))
        };
        let mut found = Vec::new();
        let mut path: Option<PathBuf> = None;
        for line in listing.lines() {
            if let Some(rest) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(rest));
            } else if let Some(reference) = line.strip_prefix("branch refs/heads/")
                && let Some(checkout) = path.take()
            {
                let branch = reference.trim();
                if branch.starts_with("task/")
                    && crate::platform::is_within(&checkout, &root)
                    && !owned(&checkout, branch)
                {
                    found.push((checkout, branch.to_string()));
                }
            }
        }
        Ok(found)
    }

    /// Whether git still holds `checkout` under its `initializing` lock.
    ///
    /// `git worktree add` locks the entry it is making with that reason and
    /// drops the lock only after the files are checked out, so the lock
    /// surviving is the one sign that the cut was killed before it finished.
    /// A checkout that is merely dirty, or whose lane has not started, never
    /// carries it.
    ///
    /// Git writes the reason in the language it is run in, so the word is only
    /// ever the English one because [`crate::mux::cut_worktree`] runs its
    /// `git worktree add` with `LC_ALL=C`. A lock a person set on purpose
    /// gives another reason and is never taken for an unfinished cut.
    pub fn worktree_initializing(&self, checkout: &Path) -> Result<bool> {
        let listing = self.git(&["worktree", "list", "--porcelain"])?;
        let mut in_checkout = false;
        for line in listing.lines() {
            if let Some(rest) = line.strip_prefix("worktree ") {
                in_checkout = Path::new(rest) == checkout;
            } else if in_checkout && line.trim() == "locked initializing" {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `~/.spoolway/<label>-<id>/` — every runtime file this project's
    /// spoolway writes: the queue, the archive, pending tasks, scratch
    /// worktrees, composed prompts, the headless backend's records, command-step logs,
    /// `lanes.json`, `usage.jsonl`, `dispatch.pid`, the two scratch queue
    /// indexes, and the `removing/` markers that tell cleanup a checkout's
    /// removal was begun.
    ///
    /// Created silently the moment anything is asked to resolve under it —
    /// a fresh clone nobody has bound to a home yet gets one, empty, rather
    /// than failing or printing a note nobody asked for: an empty queue is
    /// the honest answer for a machine that has run nothing yet. A home
    /// deleted by hand out from under an *already bound* checkout is a
    /// different case, caught earlier — `bind`, called from
    /// [`Repo::discover`] before a `Repo` exists to call this on, refuses a
    /// valid stamp with no home behind it rather than quietly recreating
    /// one for a checkout something else may still be recording.
    ///
    /// Deliberately outside the checkout. `queue/` and `archive/` are this
    /// machine's in-flight work, not the project's tracked control plane —
    /// `config.toml`, `pipelines/`, `prompts/`, `templates/tasks/`, all still
    /// under [`crate::config::STATE_DIR`] in the checkout — and a clone or a
    /// tarball of the repo was never meant to carry a queue with it.
    pub fn home(&self) -> &Path {
        let _ = std::fs::create_dir_all(&self.home);
        &self.home
    }

    /// Where this project's dispatched checkouts are cut: `worktrees/` under
    /// [`Repo::home`], for both backends and every layout. Read off the home
    /// this `Repo` already settled on, so it is never worked out a second time
    /// from the checkout's path.
    pub fn worktree_root(&self) -> PathBuf {
        self.home.join(crate::mux::WORKTREES_DIR)
    }

    /// A subdirectory of [`Repo::home`], created silently if it is missing.
    fn home_subdir(&self, name: &str) -> PathBuf {
        let dir = self.home().join(name);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    pub fn queue_dir(&self) -> PathBuf {
        self.home_subdir(crate::config::QUEUE_DIR)
    }

    pub fn archive_dir(&self) -> PathBuf {
        self.home_subdir(crate::config::ARCHIVE_DIR)
    }

    /// The workspace folder this project's home sits in, in home mode only.
    ///
    /// A home-mode `home` is `<workspace>/dispatchers/<name>/` (see
    /// [`WorkspaceClone::home_dir`]), so the workspace is read off the path
    /// this `Repo` already holds rather than asked of the registry again.
    /// That keeps the plans folder cheap enough for the queue screen to
    /// resolve every second, and lets a test fixture stand in for a clone by
    /// setting `home`. A repo-mode home is `~/.spoolway/<label>-<id>/`, which
    /// never sits in a `dispatchers` folder.
    pub(crate) fn workspace_dir(&self) -> Option<PathBuf> {
        let dispatchers = self.home.parent()?;
        if dispatchers.file_name()? != "dispatchers" {
            return None;
        }
        dispatchers.parent().map(Path::to_path_buf)
    }

    /// The dispatcher folder of every other clone in this project's
    /// workspace, as its `project.toml` lists them, and none in repo mode.
    ///
    /// The plans folder is the workspace's, so whether a page still waits for
    /// tasks depends on every clone's pending, queue and archive folders, not
    /// only this one's. A `project.toml` that is missing answers no other
    /// clone, since this checkout found its workspace through that file and a
    /// workspace without it lists nobody. One that will not read or parse, or
    /// that names a dispatcher that is not one plain name, is an error:
    /// answering no clones then would show a page as having no tasks while
    /// another clone's tasks still link to it.
    pub(crate) fn other_clone_homes(&self) -> Result<Vec<PathBuf>> {
        let Some(workspace) = self.workspace_dir() else {
            return Ok(Vec::new());
        };
        let record = workspace.join(BINDING_FILE);
        let raw = match std::fs::read_to_string(&record) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "reading {}, the workspace's list of clones",
                        record.display()
                    )
                });
            }
        };
        let toml: WorkspaceToml = toml::from_str(&raw).with_context(|| {
            format!(
                "parsing {}, the workspace's list of clones",
                record.display()
            )
        })?;
        // A dispatcher is joined straight onto the workspace folder, so one
        // that is not a plain name would have this read, and an archive index
        // rebuild write, outside the workspace.
        if let Some(bad) = bad_dispatcher(&toml) {
            return Err(bad_dispatcher_error(&record, bad));
        }
        let mut homes: Vec<PathBuf> = toml
            .clones
            .into_iter()
            .map(|clone| {
                WorkspaceClone {
                    workspace: workspace.clone(),
                    dispatcher: clone.dispatcher,
                }
                .home_dir()
            })
            .filter(|home| *home != self.home)
            .collect();
        homes.sort();
        homes.dedup();
        Ok(homes)
    }

    /// The folder `plans/` and `plans-since` sit in: the workspace in home
    /// mode, so every clone lists the same pages under one cutoff, and
    /// [`Repo::home`] in repo mode.
    fn plans_root(&self) -> PathBuf {
        self.workspace_dir()
            .unwrap_or_else(|| self.home().to_path_buf())
    }

    /// Where plan pages are written: `plans/` in the workspace in home mode,
    /// under [`Repo::home`] in repo mode, created silently like its siblings.
    /// Only `.html` files directly inside it are plans; the folders in it
    /// hold mockups copied for tasks.
    pub fn plans_dir(&self) -> PathBuf {
        let dir = self.plans_root().join(crate::config::PLANS_DIR);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// The file holding when plan listing began, beside [`Repo::plans_dir`]:
    /// one per workspace in home mode, one per project in repo mode. Every
    /// reader of the stamp asks here, so none can keep reading the old
    /// place.
    pub(crate) fn plans_since_file(&self) -> PathBuf {
        self.plans_root().join(crate::config::PLANS_SINCE)
    }

    /// Where a producer leaves tasks for the queue screen to list:
    /// one flat directory of `.md` files, no subdirectories and no index.
    ///
    /// Created silently like every other sibling, so a project that has
    /// planned nothing still has a real, empty directory to read rather than
    /// a missing-path error on the first draw. Tasks live here only until
    /// they are queued — the screen deletes a group's files by the same act
    /// that writes its task files — so an empty directory is the ordinary
    /// resting state, not a sign anything is wrong.
    pub fn pending_dir(&self) -> PathBuf {
        self.home_subdir(crate::config::PENDING_DIR)
    }

    /// Where the short-lived worktrees a rebase needs are cut, one per task.
    pub fn scratch_dir(&self) -> PathBuf {
        self.home_subdir(crate::config::SCRATCH_DIR)
    }

    /// One composed system prompt per lane, named `<task> · <step>.md` —
    /// alongside, whenever a herdr pane needed one, the `<task> · <step>.env`
    /// that pane sourced its environment from rather than had it typed in;
    /// see [`crate::mux::Herdr::start_lane`].
    pub fn system_prompts_dir(&self) -> PathBuf {
        self.home_subdir(crate::dispatch::SYSTEM_PROMPTS_DIR)
    }

    /// The headless backend's own bookkeeping: lane records, logs and pids.
    pub fn headless_dir(&self) -> PathBuf {
        self.home_subdir(crate::headless::LANE_DIR)
    }

    /// The file whose modification time is when the last dispatch pass ran —
    /// see [`crate::command_step::Runs::begin_pass`]. Kept in the project home
    /// itself, not in [`Repo::commands_dir`], which the dispatcher watches.
    pub fn last_pass_record(&self) -> PathBuf {
        self.home().join("last-pass")
    }

    /// What a `commands:` pipeline step leaves behind: each run's log, pid and
    /// exit code.
    pub fn commands_dir(&self) -> PathBuf {
        self.home_subdir(crate::command_step::RUN_DIR)
    }

    /// What the `[issue_tracking]` hook leaves behind: each event's own log,
    /// pid and exit code, one set per task per event — see [`crate::tracking`].
    pub fn tracking_dir(&self) -> PathBuf {
        self.home_subdir(crate::tracking::TRACKING_DIR)
    }

    /// What a worktree cut leaves behind while it runs beside the dispatcher's
    /// pass: its log, pid and exit code, one set per task — see
    /// [`crate::cut`].
    pub fn cuts_dir(&self) -> PathBuf {
        self.home_subdir(crate::cut::CUTS_DIR)
    }

    /// Every directory under the home that [`crate::retain`]'s sweep may
    /// delete an old entry from under `housekeeping.retention_days`. The
    /// kept logs of failed command steps are swept too but sit outside the
    /// home, beside the problem log, so they are not listed here — see
    /// [`crate::problem_log::kept_dir`]. [`Repo::archive_dir`] is
    /// deliberately not here: finished tasks age under their own key,
    /// `housekeeping.archive_retention_days`, which defaults to keeping them.
    /// The one place that split is written down as code — see
    /// [`crate::retain`]'s own doc for why `queue_dir`, `pending_dir`,
    /// `Repo::worktree_root` and `plans/` are never in this list.
    ///
    /// [`Repo::system_prompts_dir`] is here and [`Repo::prompts_dir`] is
    /// deliberately not. They read alike and mean opposite things: the first
    /// is one composed prompt per lane, machine state under [`Repo::home`],
    /// rewritten before every launch. The second is `.spoolway/prompts/` in
    /// the checkout — the project's tracked prompt templates, which
    /// [`crate::version`] fingerprints as part of how work is done. Sweeping
    /// that one deletes checked-in files off an ordinary long-lived working
    /// tree, because a file git has not rewritten in a month is a month old.
    pub fn byproduct_dirs(&self) -> Vec<PathBuf> {
        vec![
            self.system_prompts_dir(),
            self.commands_dir(),
            self.tracking_dir(),
            self.cuts_dir(),
            self.headless_dir(),
            self.scratch_dir(),
        ]
    }

    /// `.spoolway/` under `checkout` — the branch actually running, not
    /// necessarily `root`'s. The one accessor every tracked-setup path below
    /// is built from; [`crate::config::setup_dir_in`] is its free-function
    /// twin for a caller (`Config::load`, `Pipelines::load`, …) that only has
    /// a bare checkout path and not yet a `Repo` to ask.
    pub fn setup_dir(&self) -> PathBuf {
        crate::config::setup_dir_in(&self.checkout)
    }

    /// The folder whose setup supplies `config.toml` and the pipelines: the
    /// one place that decides it, so every reader agrees. See
    /// [`setup_source`].
    pub fn setup_source(&self) -> PathBuf {
        setup_source(&self.root, &self.checkout)
    }

    /// [`crate::config::under_setup`], against this `Repo`'s own
    /// [`Repo::setup_dir`] — `commands::init` reaches for the free function
    /// directly instead, against the `setup_dir_in(root)` it already
    /// resolved, since it has no whole `Repo` yet to ask.
    pub(crate) fn under_setup(&self, full: &str) -> PathBuf {
        crate::config::under_setup(&self.setup_dir(), full)
    }

    /// The tracked control plane's own directories, read from `checkout` —
    /// the branch actually running, not necessarily `root`'s.
    pub fn prompts_dir(&self) -> PathBuf {
        self.under_setup(crate::config::PROMPTS_DIR)
    }

    /// The optional patch layer's own directory — see [`crate::overrides`].
    ///
    /// Under [`Repo::home`], never `checkout`: the merge it feeds has to
    /// answer the same way whichever worktree it runs from, and `home` is
    /// already keyed on the main checkout's basename regardless. Not a
    /// `home_subdir` — it is never auto-created the way `queue_dir` and
    /// `pending_dir` are, since a project that has overridden nothing has no
    /// `overrides/` at all, which is how "off" is spelled. An empty one reads
    /// the same: the overrides tab's `w` creates it empty to open it, and
    /// otherwise only a command that writes an override creates it.
    pub fn overrides_dir(&self) -> PathBuf {
        self.home.join(crate::config::OVERRIDES_DIR)
    }

    /// The file [`crate::lock::EditLock`] is taken on. Under [`Repo::home`]
    /// so every worktree of one project contends for the same file, and not
    /// inside `overrides/`, whose absence, or emptiness, is how "no
    /// overrides" is spelled.
    pub fn edit_lock_path(&self) -> PathBuf {
        crate::lock::EditLock::path_in(&self.home)
    }

    /// The private layer's own directory — see [`crate::local`]. Under
    /// [`Repo::home`], the same as [`Repo::overrides_dir`] and for the same
    /// reason, and read only in repo mode: [`crate::local::is_repo_mode`] is
    /// every caller's to check first, since `home` still resolves to a real
    /// directory in home mode and this alone would not say so.
    pub fn local_dir(&self) -> PathBuf {
        self.home.join(crate::local::LOCAL_DIR)
    }

    /// Where a project keeps tasks it wants to re-run — see
    /// [`crate::config::ROUTINES_DIR`] for why nothing auto-creates this the
    /// way [`Repo::pending_dir`] creates itself: an ordinary project that has
    /// saved no routine has no directory here at all, and the routines tab
    /// says so by naming this path rather than opening an empty one.
    pub fn routines_dir(&self) -> PathBuf {
        self.under_setup(crate::config::ROUTINES_DIR)
    }

    pub fn task_templates_dir(&self) -> PathBuf {
        self.under_setup(crate::config::TASK_TEMPLATES_DIR)
    }

    /// The project-scoped cron-job store, tracked in the checkout — read from
    /// `checkout` like every other tracked file above, so a lane sees its own
    /// branch's jobs, except in a project whose main checkout has no setup,
    /// where it sees its dispatcher's. See [`crate::jobs`].
    pub fn jobs_file(&self) -> PathBuf {
        self.under_setup(crate::config::JOBS_FILE)
    }

    /// Every task's lane state, across every dispatcher this machine has run
    /// for this project.
    pub fn lanes_file(&self) -> PathBuf {
        self.home().join(crate::dispatch::LANES_FILE)
    }

    /// The conditions the problem log has opened and not yet closed. See
    /// [`crate::problem_open`].
    pub fn problems_open_file(&self) -> PathBuf {
        self.home().join("problems-open.json")
    }

    /// Written once per dispatcher run, right after its first pass returns,
    /// and holding the dispatcher's pid. The dispatch tab learns the first
    /// pass is over from it, because the child's stdout goes nowhere and
    /// `lanes.json` is left alone by a pass that changes no lane record. The
    /// pid lets the tab ignore a file an earlier dispatcher left behind.
    pub fn first_pass_file(&self) -> PathBuf {
        self.home().join(crate::dispatch::FIRST_PASS_FILE)
    }

    /// One mark per task a dispatcher is booting a lane or starting a command
    /// step for right now — see [`crate::claim`]. Not a `home_subdir`:
    /// nothing needs it to exist until a mark is written, and writing one
    /// creates it.
    pub fn claims_dir(&self) -> PathBuf {
        self.home().join(crate::claim::CLAIMS_DIR)
    }

    /// The usage ledger every lane's turn appends a line to.
    pub fn usage_file(&self) -> PathBuf {
        self.home().join(crate::usage::LEDGER_FILE)
    }

    /// The user-scoped cron-job store, in this machine's per-project home and
    /// never tracked — the default place a job is written. See [`crate::jobs`].
    pub fn user_jobs_file(&self) -> PathBuf {
        self.home().join(crate::config::JOBS_STORE)
    }

    /// When each job last fired, in machine home: every user job's record,
    /// and a project job's outside a home-mode workspace. A fired minute is a
    /// fact about this machine, not about the project. A project job in a
    /// workspace keeps its record in [`Repo::project_jobs_state_file`]
    /// instead. See [`crate::jobs`].
    pub fn jobs_state_file(&self) -> PathBuf {
        self.home().join(crate::jobs::STATE_FILE)
    }

    /// When each project job last fired. In a home-mode workspace this is
    /// one file beside the workspace's `config/`, because the job store it
    /// answers for is shared by every clone: a record per clone made each
    /// clone's dispatcher fire the same job. Anywhere else it is
    /// [`Repo::jobs_state_file`], the one machine-home file. See
    /// [`crate::jobs`].
    pub fn project_jobs_state_file(&self) -> PathBuf {
        match workspace_clone(&self.root) {
            Some(clone) => clone.workspace.join(crate::jobs::STATE_FILE),
            None => self.jobs_state_file(),
        }
    }

    /// The dispatcher folder name this checkout is registered under in its
    /// home-mode workspace, which is how a shared record names the clone
    /// holding a job's copy. `None` outside a workspace.
    pub fn workspace_dispatcher(&self) -> Option<String> {
        workspace_clone(&self.root).map(|clone| clone.dispatcher)
    }

    /// Every clone's `jobs.state.json` in this checkout's home-mode
    /// workspace, this one's included, as `(dispatcher, path)`. Empty outside
    /// a workspace.
    pub fn sibling_jobs_state_files(&self) -> Vec<(String, PathBuf)> {
        let Some(clone) = workspace_clone(&self.root) else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(clone.workspace.join("dispatchers")) else {
            return Vec::new();
        };
        let mut found: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_str()?.to_string();
                let path = entry.path().join(crate::jobs::STATE_FILE);
                path.is_file().then_some((name, path))
            })
            .collect();
        found.sort();
        found
    }

    /// The ids queued in another clone of this home-mode workspace, or
    /// `None` when `dispatcher` names no clone here. Read-only: a job's
    /// copy queued in a sibling clone is still queued for the job's next
    /// window, whichever clone's dispatcher reaches it.
    pub fn queued_ids_in_clone(
        &self,
        dispatcher: &str,
    ) -> Option<std::collections::BTreeSet<String>> {
        let clone = workspace_clone(&self.root)?;
        let queue = clone
            .workspace
            .join("dispatchers")
            .join(dispatcher)
            .join(crate::config::QUEUE_DIR);
        queue.is_dir().then(|| queued_ids_under(&queue))
    }

    /// The advisory lock over the usage ledger's read-diff-append — see
    /// [`crate::lock::LedgerLock`]. Held only around banking, so two
    /// `spoolway` commands catching the same interactive session up cannot
    /// both diff against the same banked total and append the same delta.
    pub fn ledger_lock_file(&self) -> PathBuf {
        self.home()
            .join(format!("{}.lock", crate::usage::LEDGER_FILE))
    }

    /// The advisory lock over every writer of `archive/index.jsonl` — see
    /// [`crate::lock::ArchiveIndexLock`]. Beside the archive rather than in
    /// it, because a file created inside `archive/` would move the folder's
    /// modification time that the index is compared against.
    pub fn archive_index_lock_file(&self) -> PathBuf {
        crate::archive_index::lock_file_for(&self.archive_dir())
    }

    /// The running dispatcher's own lock, if there is one.
    pub fn lock_file(&self) -> PathBuf {
        self.home().join(crate::lock::LOCK_FILE)
    }

    /// The advisory lock over one task file's read-modify-write, shared by
    /// the dispatcher and that task's own `spoolway report` — see
    /// [`crate::lock::TaskLock`]. The caller is responsible for `id` being a
    /// safe single path segment: the dispatcher only ever passes an id that
    /// has already been through `check_task_id`, and `spoolway report --task`
    /// joins the same unvalidated id here that `Repo::task` already joins.
    pub fn task_lock_file(&self, id: &str) -> PathBuf {
        self.home().join("task-locks").join(format!("{id}.lock"))
    }

    /// The advisory lock held while a group's shape is checked and its new
    /// tasks saved, so two `queue add` calls into one group cannot both see
    /// it without a root — see `save_new_tasks` in `commands::queue`. It lives
    /// beside the task locks but in its own folder, so a group named like a
    /// task id never shares a lock with that task. Any character that is not
    /// safe in a file name becomes `_`, so two names (`a.b` and `a_b`, or
    /// two spellings on a disk that ignores case) can land on one file. Their
    /// adds then take turns, which is harmless, but a caller locking both in
    /// one call must take the path once.
    pub fn group_lock_file(&self, group: &str) -> PathBuf {
        let safe: String = group
            .chars()
            .map(
                |c| match c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    true => c,
                    false => '_',
                },
            )
            .collect();
        self.home().join("group-locks").join(format!("{safe}.lock"))
    }

    /// The advisory lock held while a routine is checked for a live copy and
    /// its next copy saved, so two submissions of one routine cannot both
    /// find the queue clear — see `claim_routines` in `commands::queue`.
    /// Kept apart from [`Repo::task_lock_file`]: a routine's name may also be
    /// a live task's id, whose own lock the dispatcher takes on every pass.
    /// The caller checks that `name` is a safe single path segment.
    pub fn routine_lock_file(&self, name: &str) -> PathBuf {
        self.home()
            .join("routine-locks")
            .join(format!("{name}.lock"))
    }

    /// Bare `spoolway`'s own lock: written when the screen opens, and
    /// removed when it quits — see [`crate::lock::SCREEN_LOCK_FILE`]. A
    /// second `spoolway` or `spoolway dispatch` in the same project refuses
    /// while this, or [`Repo::lock_file`], names a live process.
    pub fn screen_lock_file(&self) -> PathBuf {
        self.home().join(crate::lock::SCREEN_LOCK_FILE)
    }

    /// Every active task, in id order.
    ///
    /// A `*.md` in the queue that will not parse is skipped rather than
    /// failing the whole read — see [`task::load_dir`]. Callers that want to
    /// name the bad file reach for [`Repo::tasks_and_problems`] instead.
    pub fn tasks(&self) -> Result<Vec<Task>> {
        Ok(self.tasks_and_problems()?.0)
    }

    /// Every active task in id order, together with the queue files that
    /// would not parse — for the readers that name the bad file where a
    /// person will see it rather than leaving it only in the log: the
    /// dispatcher pass and its empty-queue checks, and `spoolway queue list`.
    /// The board reads the queue through `status::cached_queue` instead, a
    /// per-file cache over the same [`task::load_dir`] that skips reparsing a
    /// file whose bytes have not moved since the last frame.
    ///
    /// A queue task whose id the archive already holds is skipped and named
    /// too — see [`task::skip_archived_ids`].
    pub fn tasks_and_problems(&self) -> Result<(Vec<Task>, Vec<task::LoadProblem>)> {
        let (tasks, mut problems) = task::load_dir(&self.queue_dir())?;
        let tasks = task::skip_archived_ids(tasks, &mut problems, &self.archive_dir());
        Ok((tasks, problems))
    }

    /// The id of every task file currently in `queue/`, read from the file
    /// names alone rather than by parsing each one.
    ///
    /// Two callers want exactly this, cheaply and without a parse skipping a
    /// task whose file happens not to load: [`crate::retain`]'s sweep, so it
    /// never ages out the scratch, headless, command and hook run state of a
    /// task still in flight — `paused` and `blocked` are stages a task can sit
    /// on for longer than `housekeeping.retention_days` — and
    /// [`crate::tracking::failures`], so `spoolway doctor` stops naming a hook
    /// failure once its task is archived.
    pub fn queued_ids(&self) -> std::collections::BTreeSet<String> {
        queued_ids_under(&self.queue_dir())
    }

    /// Find a task by id in the queue, then in the archive.
    pub fn task(&self, id: &str) -> Result<Task> {
        let queue = self.queue_dir();
        let archive = self.archive_dir();
        task::find(&[&queue, &archive], id)
    }

    /// The branch a dependency's work lives on, read from that task's own
    /// `branch:` field rather than rebuilt from its id. `queue add` may stamp
    /// `task/<slug>-<dep_id>` when `issue_tracking.key_in_names` is enabled,
    /// so rebuilding `task/<dep_id>` can name a ref that does not exist — a
    /// failure that surfaces at the dependent's worktree cut rather than here,
    /// where the name was chosen.
    ///
    /// A dependency whose task file is there but cannot be loaded is an
    /// error that names the dependency, not a `task/<dep_id>` guess handed
    /// on to a cut that then fails over a ref nobody can place. A file that
    /// is *gone* is different: the branch may well still be there, and it is
    /// asked for by its default name before this gives up — see the body.
    ///
    /// A dependency closed with nothing to hand over hands where it stood on
    /// instead — see [`Repo::closed_dependency_base`]. One whose pull request
    /// merged hands on the branch that pull request merged into. When `gh`
    /// cannot answer, the dependency's own branch is kept.
    pub fn dependency_branch(&self, dep_id: &str) -> Result<String> {
        if let Some(base) = self.closed_dependency_base(dep_id) {
            return Ok(base);
        }
        self.branch_handed_on(dep_id)
    }

    /// The branch `dep_id` hands on when it was not closed with nothing to
    /// hand over: where its pull request merged, else its own branch.
    ///
    /// A merged pull request's branch is usually deleted on the remote, yet
    /// its remote-tracking ref lingers and would pass for a branch to cut
    /// from; the work is where the pull request landed.
    fn branch_handed_on(&self, dep_id: &str) -> Result<String> {
        match self.merged_dependency_landing(dep_id) {
            Some(landed) => Ok(landed),
            None => self.dependency_own_branch(dep_id),
        }
    }

    /// The branch the merged pull request of the archived, finished
    /// dependency `dep_id` landed in, when GitHub says so. `None` for a
    /// dependency in the queue, one whose pull request is open or unknown,
    /// and one `gh` could not be asked about.
    pub fn merged_dependency_landing(&self, dep_id: &str) -> Option<String> {
        let own = self.dependency_own_branch(dep_id).ok()?;
        let dep = self.archived_done(dep_id)?;
        self.merged_landing(&gh_program(), &own, dep.front.base.as_deref())
    }

    /// The branch `dep_id`'s own work lives on, whether or not it was ever
    /// pushed. [`Repo::dependency_branch`] without the carve-out for a
    /// dependency closed with nothing to hand over; see its docs for the
    /// failures.
    pub fn dependency_own_branch(&self, dep_id: &str) -> Result<String> {
        let file = format!("{dep_id}.md");
        let on_disk = [self.queue_dir(), self.archive_dir()]
            .iter()
            .any(|dir| dir.join(&file).exists());
        if !on_disk {
            // `retain` sweeps the archive purely by age, with no regard for a
            // queued dependent still naming the swept task — so a dependent
            // parked for longer than `retention.days` comes back to find its
            // dependency's file gone while the branch it has to be cut from
            // is still there. The file only said which branch that was. A
            // prefixed `task/<slug>-<id>` cannot be rebuilt without it, but
            // the default can, so that one is asked for, and this refuses
            // only when it does not exist either (lifecycle review finding 5).
            let branch = task::default_branch(dep_id);
            let full = format!("refs/heads/{branch}");
            if self
                .git(&["rev-parse", "--verify", "--quiet", &full])
                .is_ok()
            {
                return Ok(branch);
            }
            bail!(
                "the branch of dependency `{dep_id}` could not be resolved: its task file is \
                 in neither this project's queue nor its archive, and no `{branch}` branch \
                 exists. add its task file back to the queue or archive before running a \
                 task that depends on it."
            );
        }
        // The wrapped error from [`Repo::task`] already says how the file
        // fails to parse; this only adds why it matters and what to do.
        let dep = self.task(dep_id).with_context(|| {
            format!(
                "the branch of dependency `{dep_id}` could not be resolved. repair its task \
                 file before running a task that depends on it."
            )
        })?;
        Ok(dep
            .front
            .branch
            .clone()
            .unwrap_or_else(|| task::default_branch(dep_id)))
    }

    /// The branch to cut from in place of `dep_id`'s own, when `dep_id` was
    /// closed with nothing to hand over: where that task itself stood. `None`
    /// for every other dependency, a parent with commits included.
    ///
    /// `resume --stage done` closes a task that has nothing to hand over, and
    /// its dependents go on. No pull request will ever open from its branch,
    /// which may never have been pushed, so a dependent that kept it as a
    /// base would be cut from a branch nobody can fetch or, under `stack`,
    /// fail its handover on every resume.
    ///
    /// Where the closed task stood is its own first dependency's branch,
    /// resolved by this same rule, else its `starts_from` (a person set it on
    /// a task with no dependency), else its `base`. The dependency comes
    /// first because `starts_from` names the branch a pull request opens
    /// against, which in a chain is the chain's base and not where the work
    /// stood: in `a -> b -> c` where `b` closes empty, `c` has to keep `a`'s
    /// commits.
    ///
    /// "Closed with nothing to hand over" means the task is in the archive at
    /// `done` and either its recorded patch is empty or it never set up a
    /// checkout (no `run:`), so there was nothing to open a pull request with.
    /// The second covers a task closed by hand before it was ever cut: it
    /// leaves no patch, and its `task/<id>` branch was stamped at queueing but
    /// never made. A task still in the queue is not handed over *yet*,
    /// so it never counts. A task with commits never counts, however it was
    /// closed and whether or not it opened a pull request: a task that walked
    /// past its pipeline's `last:` step because a same-group dependent runs
    /// it ends at `done` with commits and no pull request, and its dependent
    /// carries those commits into the chain's one pull request.
    ///
    /// Read from the archive file, so a file `retain` swept hands on nothing.
    /// That sweep spares a file a task in `queue/` depends on, so it can only
    /// reach a dependent that was not queued at the time.
    pub fn closed_dependency_base(&self, dep_id: &str) -> Option<String> {
        self.closed_dependency_base_at(dep_id, 0)
    }

    /// The archived task `dep_id` when it is at `done`; `None` for one still
    /// in the queue or one `retain` swept.
    fn archived_done(&self, dep_id: &str) -> Option<Task> {
        let file = format!("{dep_id}.md");
        if self.queue_dir().join(&file).exists() || !self.archive_dir().join(&file).exists() {
            return None;
        }
        let dep = self.task(dep_id).ok()?;
        (dep.front.stage == crate::pipeline::DONE).then_some(dep)
    }

    /// [`Repo::closed_dependency_base`] at recursion `depth`. The depth stops
    /// a cycle among hand-edited archived `depends_on` lists from recursing
    /// for ever; past 16 the dependency counts as not closed.
    fn closed_dependency_base_at(&self, dep_id: &str, depth: usize) -> Option<String> {
        if depth > 16 {
            return None;
        }
        let dep = self.archived_done(dep_id)?;
        if !nothing_to_hand_over(&dep) {
            return None;
        }
        if let Some(first) = dep.front.depends_on.first() {
            return match self.closed_dependency_base_at(first, depth + 1) {
                Some(base) => Some(base),
                None => self.branch_handed_on(first).ok(),
            };
        }
        dep.front.starts_from.clone().or(dep.front.base.clone())
    }

    /// The branch a dependent of `dep_id` records as its `starts_from`, which
    /// is what its pull request opens against. The cut is separate: see
    /// [`Repo::dependency_branch`].
    ///
    /// Normally `dep_id`'s own branch, since a stacked pull request opens
    /// against its dependency's pull request. Two cases open against the
    /// dependency's own `starts_from` instead (else its first dependency's
    /// start, else its `base`), because no pull request will ever exist for
    /// its branch: a dependency closed with nothing to hand over, and a
    /// dependency with commits whose branch GitHub knows no pull request for.
    /// The second is a task that walked past `last:`; its work reaches the
    /// base through the dependent's pull request, cut from its branch. When
    /// `gh` cannot answer, the dependency's branch is kept, as it was before
    /// the rule existed.
    ///
    /// A third case is a dependency whose pull request merged: its work is in
    /// the branch the pull request merged into (followed on through that
    /// branch's own merged pull request), so that branch is recorded, and the
    /// dependency's own branch, which a merge usually deletes, is not.
    pub fn dependency_start(&self, dep_id: &str) -> Result<String> {
        self.dependency_start_asking(dep_id, &gh_program(), true, 0)
    }

    /// [`Repo::dependency_start`] asking `gh` for its pull requests, so a test
    /// can stand a script in for it without touching the environment, at
    /// recursion `depth` (past 16 a cycle among hand-edited `depends_on` lists
    /// ends and the dependency's own branch is kept). With `follow_merged`
    /// false a merged pull request is treated as any other that exists, which
    /// is how the rule read before merges were followed.
    fn dependency_start_asking(
        &self,
        dep_id: &str,
        gh: &str,
        follow_merged: bool,
        depth: usize,
    ) -> Result<String> {
        let own = self.dependency_own_branch(dep_id)?;
        if depth > 16 {
            return Ok(own);
        }
        let Some(dep) = self.archived_done(dep_id) else {
            return Ok(own);
        };
        if !nothing_to_hand_over(&dep) {
            if follow_merged
                && let Some(landed) = self.merged_landing(gh, &own, dep.front.base.as_deref())
            {
                return Ok(landed);
            }
            if self.has_pull_request(gh, &own) != Some(false) {
                return Ok(own);
            }
        }
        if let Some(from) = dep.front.starts_from.clone() {
            // A dependent cut while its own dependency's pull request was
            // still coming records that dependency's branch here, which may
            // since have merged or closed without a pull request: ask about
            // it again rather than hand its stale name on.
            if let Some(first) = dep.front.depends_on.first()
                && self.dependency_own_branch(first).ok().as_deref() == Some(from.as_str())
            {
                return self.dependency_start_asking(first, gh, follow_merged, depth + 1);
            }
            return Ok(from);
        }
        match dep.front.depends_on.first() {
            Some(first) => self.dependency_start_asking(first, gh, follow_merged, depth + 1),
            None => Ok(dep.front.base.clone().unwrap_or(own)),
        }
    }

    /// Where a task already cut from `from` is pointed instead, when `from`
    /// is the branch of its first dependency and that dependency is one whose
    /// pull request opens elsewhere — see [`Repo::dependency_start`]. `None`
    /// for any other `from`: a person who pointed `starts_from` somewhere else
    /// keeps their choice.
    ///
    /// The one rule behind both places that move an already-cut dependent: the
    /// dispatcher, before a step starts, and `spoolway stack` at handover.
    /// The dispatcher also follows a dependency whose pull request merged to
    /// the branch it merged into; `spoolway stack` does not (`follow_merged`
    /// false), because its handover already says where a landed dependency's
    /// pull request opens.
    pub fn retarget_cut_start(
        &self,
        task: &Task,
        from: &str,
        follow_merged: bool,
    ) -> Option<String> {
        let dep = task.front.depends_on.first()?;
        let start = self
            .dependency_start_asking(dep, &gh_program(), follow_merged, 0)
            .ok()?;
        (start != from && self.dependency_own_branch(dep).ok().as_deref() == Some(from))
            .then_some(start)
    }

    /// Whether a task already cut is missing the commits of its first
    /// dependency, which opened no pull request and so has no other road to
    /// the base than this task's own.
    ///
    /// A dependent queued before a parent's commits were handed on is cut
    /// from the base, and the fix to the cut cannot add them afterwards.
    /// [`ParentWork::Missing`] only when every one of these holds: the
    /// dependency is archived at `done` with commits to hand over, its
    /// branch exists, that branch's tip is not inside the task's branch or
    /// the commit it was cut from, no earlier pass recorded that tip as
    /// inside ([`ParentWork::Inside`]), and GitHub knows no pull request for
    /// it. A parent whose pull request is
    /// open is stacked, and a stacked dependent legitimately lags behind it.
    ///
    /// The cheap local facts are read first and `gh` last, so a healthy
    /// chain never asks it. [`ParentWork::Unknown`] when `gh` could not
    /// answer: running on could drop the work and blocking could stall a
    /// healthy task, so the caller holds the task and asks again next pass.
    /// A project with no `origin` has no forge to ask and no pull request to
    /// miss, so it is never checked.
    pub fn parent_work(&self, task: &Task) -> ParentWork {
        self.parent_work_asking(task, &gh_program())
    }

    /// [`Repo::parent_work`] asking `gh` for its pull requests, so a test can
    /// stand a script in for it.
    fn parent_work_asking(&self, task: &Task, gh: &str) -> ParentWork {
        let Some(dep_id) = task.front.depends_on.first() else {
            return ParentWork::Fine;
        };
        let Some(dep) = self.archived_done(dep_id) else {
            return ParentWork::Fine;
        };
        let Ok(own) = self.dependency_own_branch(dep_id) else {
            return ParentWork::Fine;
        };
        let task_branch = task
            .front
            .branch
            .clone()
            .unwrap_or_else(|| task::default_branch(task.id()));
        let exists = |branch: &str| {
            self.git(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ])
            .is_ok()
        };
        // An uncut task has no branch yet, and its cut starts from the
        // parent's branch; only a branch that exists can lack commits.
        if nothing_to_hand_over(&dep) || !exists(&own) || !exists(&task_branch) {
            return ParentWork::Fine;
        }
        let Ok(tip) = self.git(&["rev-parse", &format!("refs/heads/{own}")]) else {
            return ParentWork::Fine;
        };
        let tip = tip.trim().to_string();
        if task.front.parent_work_tip.as_deref() == Some(tip.as_str()) {
            return ParentWork::Fine;
        }
        // Both refs exist, so a failure here is the answer "not an ancestor".
        // The commit the task was cut from counts as well as its branch, for
        // a task squashed before this ever looked.
        let inside = |tip: &str| {
            self.git(&["merge-base", "--is-ancestor", &own, tip])
                .is_ok()
        };
        if inside(&task_branch) || task.front.base_commit.as_deref().is_some_and(inside) {
            return ParentWork::Inside { tip };
        }
        if self.git(&["remote", "get-url", "origin"]).is_err() {
            return ParentWork::Fine;
        }
        match self.has_pull_request(gh, &own) {
            Some(false) => ParentWork::Missing {
                dependency: dep_id.clone(),
                branch: own,
                task_branch,
            },
            Some(true) => ParentWork::Fine,
            None => ParentWork::Unknown,
        }
    }

    /// Whether GitHub knows a pull request, in any state, with `branch` for
    /// its head. `None` when `gh` could not be asked, or when the project has
    /// no `origin` for it to ask about.
    ///
    /// A `true` is kept for the life of the process, since a pull request,
    /// once opened, stays in the list. [`Repo::parent_work_asking`] holds a
    /// task whenever this cannot be answered, so an outage must not turn a
    /// known `true` into a stall after a minute.
    pub(crate) fn has_pull_request(&self, gh: &str, branch: &str) -> Option<bool> {
        self.pull_request_facts(gh, branch, true)
            .map(|facts| facts.any)
    }

    /// The branch the merged pull request of `branch` landed in, when one
    /// merged and none is open. `None` for every other answer, one `gh` could
    /// not give included, so a caller that cannot tell keeps the branch.
    ///
    /// A stacked pull request lands in its parent's branch, and that branch's
    /// own pull request may have merged since, deleting it in turn. So the
    /// landing branch is followed through its own merged pull request, to
    /// the branch where the chain finally landed. The walk stops at `base`
    /// when the caller knows it, since nothing merges "into" it further, and
    /// at 16 steps, so a cycle in hand-edited state cannot loop.
    ///
    /// Every branch asked about is first checked by
    /// [`Repo::forget_answer_for_deleted_branch`]: a merge deletes the head
    /// branch, so a kept "not merged" answer for a branch `origin` no longer
    /// has is out of date, whichever hop of the walk it is, and whether the
    /// caller is a retarget or a first cut.
    fn merged_landing(&self, gh: &str, branch: &str, base: Option<&str>) -> Option<String> {
        self.forget_answer_for_deleted_branch(gh, branch);
        let mut landed = self.pull_request_facts(gh, branch, false)?.merged_into?;
        for _ in 0..16 {
            if base == Some(landed.as_str()) {
                break;
            }
            self.forget_answer_for_deleted_branch(gh, &landed);
            match self
                .pull_request_facts(gh, &landed, false)
                .and_then(|facts| facts.merged_into)
            {
                Some(next) if next != landed => landed = next,
                _ => break,
            }
        }
        Some(landed)
    }

    /// The key [`Repo::pull_request_facts`] keeps its answer for `branch` under.
    fn asked_key(&self, gh: &str, branch: &str) -> String {
        format!("{gh}\0{}\0{branch}", self.root.display())
    }

    /// Drops the kept answer for `branch` when it says no pull request of it
    /// merged and `origin` no longer has the branch, so the next ask goes to
    /// `gh`.
    ///
    /// GitHub deletes a pull request's head branch when it merges. An answer
    /// kept from before the merge still says "open" for up to a minute, and
    /// a dependent cut from that branch would be left on a branch that is
    /// gone. `origin` is asked only while such an answer would still be
    /// served: an older one is asked about again anyway, so the question
    /// could change nothing. A branch `origin` was seen to have, or could
    /// not be asked about, is not asked about again for [`ORIGIN_RECHECK`],
    /// since one step launch reaches this three times and each would be a
    /// round trip, up to [`REMOTE_ASK_TIMEOUT`] long when `origin` hangs.
    /// Only `origin` answering that the branch is gone drops the answer.
    fn forget_answer_for_deleted_branch(&self, gh: &str, branch: &str) {
        use std::time::Instant;
        let key = self.asked_key(gh, branch);
        let serving = asked_pull_requests().lock().ok().is_some_and(|asked| {
            asked.get(&key).is_some_and(|(answer, at)| {
                at.elapsed() < PULL_REQUEST_KEPT_FOR
                    && answer.as_ref().is_some_and(|f| f.merged_into.is_none())
            })
        });
        if !serving {
            return;
        }
        let recent = origin_recently_asked();
        if let Ok(recent) = recent.lock()
            && recent
                .get(&key)
                .is_some_and(|at| at.elapsed() < ORIGIN_RECHECK)
        {
            return;
        }
        match self.remote_branch_answer(branch) {
            Some(false) => {
                if let Ok(mut asked) = asked_pull_requests().lock() {
                    asked.remove(&key);
                }
            }
            Some(true) | None => {
                if let Ok(mut recent) = recent.lock() {
                    recent.insert(key, Instant::now());
                }
            }
        }
    }

    /// What GitHub knows of the pull requests with `branch` for their head.
    /// `None` when `gh` could not be asked, or when the project has no
    /// `origin` for it to ask about.
    ///
    /// A merged pull request stays merged, so that answer is kept for the
    /// life of the process. So is any listed pull request when `any_is_final`
    /// is set, for a caller that only asks whether one exists. Anything else
    /// is only right until a person opens or merges one, and a dispatcher can
    /// run for weeks, so it and a failed ask are kept for a minute, or until
    /// [`Repo::forget_answer_for_deleted_branch`] finds the branch of an
    /// unmerged answer gone from `origin`: the board asks on every redraw, and
    /// this bounds that to one ask a minute per branch.
    fn pull_request_facts(
        &self,
        gh: &str,
        branch: &str,
        any_is_final: bool,
    ) -> Option<PullRequestFacts> {
        use std::time::Instant;
        let key = self.asked_key(gh, branch);
        let asked = asked_pull_requests();
        if let Some((answer, at)) = asked.lock().ok()?.get(&key)
            && (answer
                .as_ref()
                .is_some_and(|f| f.merged_into.is_some() || (any_is_final && f.any))
                || at.elapsed() < PULL_REQUEST_KEPT_FOR)
        {
            return answer.clone();
        }
        // No forge to ask: `gh` would fail in such a repository anyway, or,
        // given a stub, answer for a project that has no pull requests at all.
        let answer = self
            .git(&["remote", "get-url", "origin"])
            .ok()
            .and_then(|_| head_pull_requests(gh, &self.root, branch).ok().flatten())
            .and_then(|out| serde_json::from_slice::<Vec<serde_json::Value>>(&out).ok())
            .map(|list| PullRequestFacts::from_list(&list));
        if let Ok(mut asked) = asked.lock() {
            asked.insert(key, (answer.clone(), Instant::now()));
        }
        answer
    }

    /// The branch this checkout is on.
    pub fn branch(&self) -> Result<String> {
        branch_at(&self.root)
    }

    /// Whether the command ran in a linked worktree, whether that worktree
    /// carries its own `.spoolway/` (`checkout` differs from `root`) or
    /// borrows the main checkout's. [`Repo::tracked_write_root`] decides
    /// from it where a tracked write may go.
    pub fn in_linked_worktree(&self) -> bool {
        self.checkout != self.root || self.borrowed
    }

    /// The `source` folder this checkout's setup is read from, when it has no
    /// `.spoolway/` of its own and a source line names a folder that holds
    /// one. A write would land in that folder. `config set`, `override
    /// promote` and `sync` write it ([`Repo::source_write_root`],
    /// [`Repo::on_source`]); every other command that writes tracked setup
    /// files refuses while this answers, as it did before the source was read
    /// at all.
    pub(crate) fn source_in_use(&self) -> Option<PathBuf> {
        source_in_use_at(&self.checkout)
    }

    /// Where a command that writes tracked setup files (`config.toml`, a
    /// pipeline, a prompt) writes them, or the refusal naming where to run it
    /// instead. `reads` finishes "the dispatcher reads the project's …" in
    /// that refusal, and `typed` is the command as the person typed it, so
    /// the `-C` line can be pasted as it stands. A lane's refusal prints no
    /// `-C` line; it tells the lane to put the setting in its report.
    ///
    /// The main checkout writes itself, unless its setup is read from a
    /// `source` folder: that write would land in the folder, so it is
    /// refused. A worktree on its own branch with its own `.spoolway/`
    /// (`checkout` differs from `root`, not [`borrowed`](Repo::borrowed))
    /// writes its own copy, so the change can be committed on that branch and
    /// opened as a pull request. The dispatcher keeps reading `root` until the
    /// branch merges.
    ///
    /// Three worktrees refuse. One on a detached HEAD has no branch for the
    /// change to ride on. A borrowed one has no `.spoolway/` on its
    /// branch, and one lone file there would leave half a setup. A worktree
    /// under [`Repo::worktree_root`] is a dispatcher lane's, and a task must
    /// not move a person's private files out of their home.
    ///
    /// A worktree that refuses names the folder to run the command in on its
    /// `-C` line: the main checkout, or its `source` folder while it has one.
    ///
    /// A lane is refused from its folder or from [`Repo::lane_env`], and the
    /// refusal is written to the problem log under `command`'s name.
    ///
    /// `command` is the entry in [`crate::commands::LANE_REFUSALS`] for the
    /// command asking, for the same reason as in [`Repo::refuse_in_lane`].
    pub fn tracked_write_root(
        &self,
        command: &crate::commands::LaneRefusal,
        reads: &str,
        typed: &str,
    ) -> Result<TrackedWrite<'_>> {
        // A lane in home mode has `checkout == root`, so it is not a linked
        // worktree by that test. It still has to reach the refusal below.
        if !self.in_linked_worktree() && !self.in_lane_worktree() && !self.lane_env {
            if let Some(source) = self.source_in_use() {
                bail!("{}", source_write_refusal(&self.checkout, &source));
            }
            return Ok(TrackedWrite {
                root: std::borrow::Cow::Borrowed(&self.checkout),
                branch: None,
                source: false,
            });
        }
        if self.in_lane_worktree() || self.lane_env {
            crate::commands::note_lane_refused(
                self,
                &command.spoken(),
                &format!("the dispatcher reads the project's {reads}, not this worktree's"),
                None,
                None,
            );
            // No `-C` line here: a lane that read one might run it and write
            // the main checkout's setup while its task is still running.
            bail!(
                "the dispatcher reads the project's {reads}, not this worktree's.\n  \
                 a lane does not change the project's setup. write the\n  \
                 setting you wanted into your report, and a person\n  \
                 will make the change."
            );
        }
        // While the main checkout's setup is a `source` folder, a command run
        // in the main checkout may be refused (`pipeline promote` is). The
        // folder the worktree reads is the source, which has a setup to
        // write, so the line points there.
        let source = source_in_use_at(&self.root);
        let folder = source.as_deref().unwrap_or(&self.root);
        let dash_c = format!("spoolway -C {} {typed}", folder.display());
        if self.borrowed {
            bail!(
                "this worktree's branch has no .spoolway/ of its own, so there is no setup \
                 here to write.\n  {dash_c}"
            );
        }
        // Resolved here, before anything is written, and handed back for
        // the note printed after the write: asked after it, a detached HEAD
        // or a failing git would end the command with the file written and no
        // note saying which branch it landed on.
        let branch = current_branch_at(&self.checkout).with_context(|| {
            format!("cannot tell which branch {} is on", self.checkout.display())
        })?;
        let Some(branch) = branch else {
            bail!(
                "this worktree is on a detached HEAD, so a change written here would have \
                 no branch to be committed on. check a branch out here to write its setup, \
                 or write {}:\n  {dash_c}",
                match source {
                    Some(_) => "the source folder's",
                    None => "the main checkout's",
                }
            );
        };
        Ok(TrackedWrite {
            root: std::borrow::Cow::Borrowed(&self.checkout),
            branch: Some(branch),
            source: false,
        })
    }

    /// [`Repo::tracked_write_root`] for the commands that follow a `source`
    /// folder: `config set` and `override promote`. In the main checkout
    /// whose setup is read from one, the write lands in that folder, which is
    /// the file the dispatcher reads, and the note after it names the folder.
    /// Everything else is `tracked_write_root`'s, so a command that does not
    /// call this one still refuses there.
    ///
    /// A source that is not a checkout or worktree of this repository is
    /// refused, see [`Repo::writable_source`].
    pub fn source_write_root(
        &self,
        command: &crate::commands::LaneRefusal,
        reads: &str,
        typed: &str,
    ) -> Result<TrackedWrite<'_>> {
        // A lane's environment skips the source and goes straight to the
        // refusal below. `writable_source` itself stays the folder's answer,
        // because `on_source` asks it too, and `sync` must follow the source.
        if !self.lane_env
            && let Some(source) = self.writable_source()?
        {
            return Ok(TrackedWrite {
                root: std::borrow::Cow::Owned(source),
                branch: None,
                source: true,
            });
        }
        self.tracked_write_root(command, reads, typed)
    }

    /// This `Repo` as it stands in the `source` folder its setup is read
    /// from, for a command that writes the setup's files through
    /// `repo.checkout`, as `sync` does. `None` anywhere that
    /// [`Repo::source_write_root`] would not write the source: a linked
    /// worktree, a lane, or a checkout with a setup of its own. A source of
    /// another repository is refused, see [`Repo::writable_source`].
    pub(crate) fn on_source(&self) -> Result<Option<Repo>> {
        Ok(self.writable_source()?.map(|source| Repo {
            checkout: source,
            ..self.clone()
        }))
    }

    /// The `source` folder a write from this checkout lands in, or `None`
    /// where no write follows a source: a linked worktree, a lane, or a
    /// checkout with a setup of its own.
    ///
    /// `spoolway config source` only stores a folder of this repository,
    /// because overrides, the edit lock and every note are keyed off the git
    /// repository of the folder a write lands in. A `source` line written by
    /// hand is still read, but a write into a folder of another repository
    /// would put this project's setup under that project's overrides and
    /// shadow notes, so it is refused here instead.
    fn writable_source(&self) -> Result<Option<PathBuf>> {
        if self.in_linked_worktree() || self.in_lane_worktree() {
            return Ok(None);
        }
        let Some(source) = self.source_in_use() else {
            return Ok(None);
        };
        let common = common_git_dir(&self.checkout)?;
        if common.is_none() || common_git_dir(&source)? != common {
            bail!(
                "the source {} is not a checkout or worktree of {}, so a setup written there \
                 would belong to another project\n  run `spoolway config source <folder>` with a \
                 worktree of this repository, or `spoolway config source --clear` to read no \
                 source",
                shorten_home(&source),
                shorten_home(&self.checkout)
            );
        }
        Ok(Some(source))
    }

    /// Refuses, in a dispatcher lane's worktree or where [`Repo::lane_env`]
    /// is set, a command that writes the project's setup outside [`tracked_write_root`](Repo::tracked_write_root)'s
    /// reach: the overrides layer, or the files `pipeline copy` and `prompt
    /// copy` create. `owner` names what the command would have written, as
    /// the first line of the refusal reads it.
    ///
    /// The overrides layer lives in the project home, outside git, so a
    /// lane's write there reaches the person's own setup and nothing can
    /// restore it. The copy commands write `local/` in repo mode, which is
    /// private too, and the workspace's setup folders in home mode. Like
    /// the tracked refusal, this one prints no `-C` line.
    ///
    /// `command` is the entry in [`crate::commands::LANE_REFUSALS`] for the
    /// command being refused. Every caller names its entry, so the test in
    /// `src/commands/refusal.rs` finds an entry no refusal reads, and the
    /// refusal is written to the problem log under the command's name.
    pub fn refuse_in_lane(
        &self,
        command: &crate::commands::LaneRefusal,
        owner: &str,
    ) -> Result<()> {
        if self.in_lane_worktree() || self.lane_env {
            crate::commands::note_lane_refused(
                self,
                &command.spoken(),
                &format!("{owner} belongs to the project, not this worktree"),
                None,
                None,
            );
            bail!(
                "{owner} belongs to the project, not this worktree.\n  \
                 a lane does not change the project's setup. write the\n  \
                 change you wanted into your report, and a person\n  \
                 will make the change."
            );
        }
        Ok(())
    }

    /// This repo, with [`Repo::lane_env`] set to the caller's answer.
    pub fn with_lane_env(mut self, lane_env: bool) -> Self {
        self.lane_env = lane_env;
        self
    }

    /// Whether the command runs in a dispatcher lane's worktree: `checkout`
    /// sits under [`Repo::worktree_root`], or, where `checkout` is `root` and
    /// says nothing about the lane (home mode, or a lane whose branch has no
    /// `.spoolway/` and borrows the main checkout's), the command started
    /// under it.
    pub fn in_lane_worktree(&self) -> bool {
        self.started_in_lane || self.checkout_in_lane_dir()
    }

    /// Whether `checkout` itself sits under [`Repo::worktree_root`], which is
    /// only so for a lane that carries its own branch's setup while the main
    /// checkout has one too. Where it has none, a lane's `checkout` is the
    /// dispatcher's folder, which is outside that folder, so this is false. A
    /// caller that reasons about that branch's files, as `pipeline check`
    /// does, asks this rather than [`Repo::in_lane_worktree`]: a home-mode
    /// lane reads the workspace's setup, the same files the dispatcher reads.
    pub fn checkout_in_lane_dir(&self) -> bool {
        crate::platform::is_within(&self.checkout, &self.worktree_root())
    }

    /// The `checkout:` fact a command that reads the tracked control plane
    /// prints above its own output — `None` when `checkout` and `root` name
    /// the same directory, which is the common case: almost every command
    /// runs in the main checkout, where saying so would only be noise.
    ///
    /// The exception is a [`borrowed`](Repo::borrowed) checkout: it is the
    /// main checkout, but the command ran in a linked worktree, and the
    /// line is what tells a reader whose setup they are looking at.
    ///
    /// While the checkout's setup is read from a `source` folder, the line
    /// names that folder and no branch: it is the folder whose files the
    /// command reads, and it need not sit on a branch.
    ///
    /// Built once, here, so the line and its `--json` twin
    /// ([`CheckoutNote`]) always agree — both are read off the same
    /// [`branch_at`] call rather than each call site asking git again.
    pub fn checkout_note(&self) -> Result<Option<CheckoutNote>> {
        if let Some(source) = self.source_in_use() {
            return Ok(Some(CheckoutNote {
                path: source,
                branch: None,
            }));
        }
        if !self.in_linked_worktree() {
            return Ok(None);
        }
        Ok(Some(CheckoutNote {
            path: self.checkout.clone(),
            branch: Some(branch_at(&self.checkout)?),
        }))
    }

    /// Run a git command in the repo root, returning stdout on success.
    pub fn git(&self, args: &[&str]) -> Result<String> {
        run(&self.root, "git", args)
    }
}

/// The fact [`Repo::checkout_note`] found: the checkout's own absolute path
/// and the branch it has out, or a `source` folder's path alone.
///
/// The one struct feeding both forms a reader of a command's output can ask
/// for — the `checkout:` line drawn in the mockup, and the `--json` twin
/// that carries the same two facts as fields instead of prose. See
/// [`CheckoutNote::print`].
#[derive(Debug, Clone, Serialize)]
pub struct CheckoutNote {
    pub path: PathBuf,
    /// `None` for a `source` folder, which is named by its path alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

impl CheckoutNote {
    /// Print the note in whichever form the command was asked to answer in.
    ///
    /// Plain: `checkout: <path, shortened to ~> (<branch>)`, matching the
    /// mockup exactly. `--json`: the same two facts as one line of JSON,
    /// with the path left absolute — a script reading it has no `$HOME` to
    /// resolve `~` against, and no reason to be handed one that does.
    ///
    /// The JSON form goes to stderr. A command's stdout under `--json` must
    /// be one value a script can parse, and a note printed ahead of it on
    /// stdout made two.
    pub fn print(&self, json: bool) -> Result<()> {
        if json {
            eprintln!("{}", serde_json::to_string(self)?);
        } else {
            match &self.branch {
                Some(branch) => println!("checkout: {} ({branch})", shorten_home(&self.path)),
                None => println!("checkout: {}", shorten_home(&self.path)),
            }
        }
        Ok(())
    }
}

/// `path`, with a leading run matching the home directory rewritten to `~` —
/// the short form the `checkout:` line prints, and the one `init` and `sync`
/// name a home-mode workspace's files and user-level skills by. Left absolute when `path` does
/// not sit under home, or when home cannot be resolved at all.
pub(crate) fn shorten_home(path: &Path) -> String {
    let Some(home) = crate::platform::home_dir() else {
        return path.display().to_string();
    };
    match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// The main checkout of the repo containing `dir`.
///
/// In a linked worktree, `--git-common-dir` resolves to the main checkout's
/// `.git`. Its parent *usually* is that checkout — true whenever `.git`
/// sits directly inside it, the ordinary layout — but not always: see
/// [`recorded_or_parent`] for the `--separate-git-dir`/submodule case this
/// verifies first rather than assumes. In the main checkout the two git
/// dirs are the same and this returns it unchanged.
///
/// `pub(crate)` rather than private: `crate::commands::dispatch::check_backend_checkout`
/// calls this a second time, on [`Repo::checkout`] as well as [`Repo::root`],
/// to name the main checkout in its own refusal when herdr cannot take the
/// dispatch checkout as `--cwd` — a checkout that is itself a linked worktree
/// (`.git` a file, not a directory), which herdr refuses with
/// `linked_worktree_source`. `Repo::root` usually already names the main
/// checkout, but a project whose `.spoolway/` sits inside a linked worktree
/// finds that worktree first, through [`Repo::root`]'s own ancestor search —
/// which is the other of `check_backend_checkout`'s two calls.
pub(crate) fn main_checkout(dir: &Path) -> Option<PathBuf> {
    // Pre-existing behaviour, unchanged by the `Result` `common_git_dir` now
    // carries: every caller of `main_checkout` already treats any failure to
    // resolve as "not a linked worktree of anything", so a real error here
    // collapses to `None` exactly as it always did. `recorded_or_parent`
    // answering `None` is folded into that same case rather than guessed
    // past with a wrong path — see its own doc for why a guess here would be
    // worse than admitting there is no answer yet.
    common_git_dir(dir)
        .ok()
        .flatten()
        .and_then(|common| recorded_or_parent(&common))
}

/// The checkout a common git directory belongs to: whatever [`stamped_id`]
/// recorded there when it differs from the common directory's parent and
/// still resolves to this git directory, else the parent, verified, else the
/// workspace clone entry sharing this common directory (see
/// [`listed_checkout_of`]). `None` when none of the three holds — a fresh
/// `--separate-git-dir` clone or submodule nothing has stamped or listed yet.
///
/// The recorded path comes first because a git directory named `.git`
/// (`gitdirs/foo/.git`) makes git read its parent as a checkout of the same
/// repository, so the parent verifies for the wrong folder. When the record
/// equals the parent, the ordinary layout, nothing extra is asked of git.
///
/// The parent is right for the ordinary layout, where `.git` sits directly
/// inside the checkout — but *verified*, not assumed, by asking what
/// `common_git_dir` answers for the parent in turn: a renamed or copied
/// checkout must resolve fresh off wherever it is now (the id and label
/// stay frozen at their first stamp, but a *location* has to track the
/// truth or a copy carrying a stale recorded path would read as the
/// original it was copied from) rather than trusting whatever `stamped_id`
/// wrote the last time this checkout's common directory was reachable from
/// its own parent.
///
/// The parent is wrong, and the recorded path is the only answer there is,
/// for a `--separate-git-dir` clone or a submodule: there the common
/// directory can sit anywhere at all, and git itself tracks no path back
/// from it to the checkout, so the parent is not even a git repository —
/// `common_git_dir` on it answers `None`, or `Some` of some unrelated
/// repository's own common directory, never this one's.
///
/// Returning the *unverified* parent as a last resort used to be this
/// function's own fallback — wrong for exactly the case it exists to fix:
/// the very first `spoolway init` in a fresh `--separate-git-dir` clone,
/// before anything is recorded, would resolve to the git directory's own
/// parent (wherever `--separate-git-dir` happened to point) rather than the
/// checkout, stamping the wrong folder and refusing to ever stamp the real
/// one. `None` here instead lets every caller fall back to whatever it
/// already does when a checkout carries no linked-worktree relationship at
/// all — `main_checkout`'s own callers, and [`crate::main::init_root`],
/// already treat that case correctly.
fn recorded_or_parent(common: &Path) -> Option<PathBuf> {
    // A `--separate-git-dir` checkout whose git directory is itself named
    // `.git` (`gitdirs/foo/.git`) makes git see `gitdirs/foo` as a checkout
    // of this same repository, so the parent check below passes for the
    // wrong folder. A recorded path that differs from the parent and still
    // resolves to this git directory is the real checkout, and wins. When it
    // equals the parent, the ordinary layout, nothing extra is asked of git.
    let recorded = read_recorded_root(common);
    //
    // A linked worktree resolves to this git directory too, and is never the
    // checkout: an older release stamped the worktree it ran in while the main
    // checkout had no setup. Taking it here would keep the project in that
    // worktree for good, so it is passed over and the parent answers.
    if let Some(recorded) = recorded.as_ref().filter(|recorded| {
        Some(recorded.as_path()) != common.parent()
            && common_git_dir(recorded).ok().flatten().as_deref() == Some(common)
            && !is_linked_worktree(recorded)
    }) {
        return Some(recorded.clone());
    }
    if let Some(parent) = common.parent()
        && common_git_dir(parent).ok().flatten().as_deref() == Some(common)
    {
        return Some(parent.to_path_buf());
    }
    recorded.or_else(|| listed_checkout_of(common))
}

/// The checkout a workspace's `project.toml` lists whose common git
/// directory is `common` — how a home-mode `--separate-git-dir` clone's
/// linked worktrees find their main checkout. Home mode stamps nothing into
/// a clone, so [`read_recorded_root`] has nothing to read there, and
/// matching the worktree's own path against the clone entries can never
/// hit: the entry names the main checkout. Seen 2026-10-01: `spoolway init
/// --setup home` in such a clone worked from the checkout, and every lane
/// worktree cut from it got "no spoolway project found".
///
/// Only reached once the parent check and the recorded path have both
/// failed, so the one `git rev-parse` per listed clone is paid by that rare
/// layout alone. Best-effort like [`workspace_clone`]: a broken workspace
/// file reads as "not listed", and [`Repo::root`]'s own last-resort
/// `workspace_clone_checked` is what reports it.
fn listed_checkout_of(common: &Path) -> Option<PathBuf> {
    all_workspaces()
        .0
        .into_iter()
        .flat_map(|(_, toml)| toml.clones)
        .map(|clone| clone.root)
        .find(|root| common_git_dir(root).ok().flatten().as_deref() == Some(common))
}

/// Whether `dir` is inside a linked worktree rather than a main checkout:
/// git's own `--git-dir` for it differs from its `--git-common-dir`. False
/// for anything git cannot answer about — a non-git folder is no linked
/// worktree of anything.
///
/// Asked of git rather than read off [`main_checkout`], because this is for
/// the one case `main_checkout` answers `None` for a real repository: a
/// worktree of a `--separate-git-dir` clone nothing has stamped or listed,
/// where `crate::main::init_root` must refuse rather than set the worktree
/// up as a project of its own.
pub(crate) fn is_linked_worktree(dir: &Path) -> bool {
    let ask = |flag: &str| {
        run(dir, "git", &["rev-parse", "--path-format=absolute", flag])
            .ok()
            .and_then(|out| git_path(&out).canonical().ok())
    };
    match (ask("--git-dir"), ask("--git-common-dir")) {
        (Some(own), Some(common)) => own != common,
        _ => false,
    }
}

/// What [`stamped_id`] last recorded as `common`'s checkout — `None` when
/// nothing has stamped it yet, or the recorded path no longer exists (a
/// stale record is no better an answer than the parent trick already
/// falls back to).
fn read_recorded_root(common: &Path) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(common.join(ROOT_FILE)).ok()?;
    let path = git_path(&raw);
    path.is_dir().then_some(path)
}

/// The common git directory itself behind `dir` — `Ok(None)` for a bare
/// repo, or for a directory with no git repository behind it at all.
///
/// Pulled out of [`main_checkout`] because [`stamped_id`] needs the directory
/// itself, not its parent: the stamp file lives inside it, in the one place
/// shared by every branch, subdirectory and linked worktree of the clone —
/// see the task context this implements, `binding-stamp`.
///
/// `Ok(None)` only for the three facts that really mean "there is nothing to
/// stamp here": `dir` does not exist at all, git says it is not inside a
/// repository, or it is a bare one with no checkout to speak of. Anything
/// else that goes wrong — `git` missing from `PATH`, a permissions problem,
/// canonicalizing failing — is `Err`, never folded into that same `None`:
/// [`crate::commands::init::init_in`] reads `None` as "this is not a checkout"
/// (see [`no_checkout_error`]), which would be a lie about a real repository
/// that merely could not be resolved this time.
fn common_git_dir(dir: &Path) -> Result<Option<PathBuf>> {
    // Checked before ever shelling out: a directory that does not exist at
    // all fails `Command::output`'s own `current_dir` at the OS level, whose
    // error carries no git wording for the "not a git repository" match
    // below to find — and plenty of tests exercise pure path arithmetic
    // (`worktree_root`, `project_label`) against a path that was never
    // created on disk, which must read as "no repository", not as a failure.
    if !dir.exists() {
        return Ok(None);
    }
    let common = match run(
        dir,
        "git",
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ) {
        Ok(out) => out,
        Err(err) => {
            // git's own wording for "there is nothing here at all" —
            // matched as text because `run` hands back a failure as a
            // formatted message, not a structured reason. Anything git
            // fails with that does not say this is a real error instead.
            if format!("{err:#}").contains("not a git repository") {
                return Ok(None);
            }
            return Err(err);
        }
    };
    let common = git_path(&common);
    // A bare repo has no checkout to speak of — a real fact about it, not a
    // failure to resolve one. Asked of git directly, not guessed from the
    // common directory's name: a `--separate-git-dir` clone can name its
    // git directory anything at all (`repos/foo.git`, a bare `elsewhere`,
    // …), and a name-based guess read every one of those as "not a git
    // repository" — refusing a real repository for a "has no git
    // repository behind it" reason that was simply false.
    // The first `run` above already proved `git` runs and `dir` is inside a
    // repository, so a failure here is a real one — the same `Err`, never
    // `None`, every other unexpected failure in this function already is.
    let is_bare = run(dir, "git", &["rev-parse", "--is-bare-repository"])?.trim() == "true";
    if is_bare {
        return Ok(None);
    }
    // Canonicalized so it compares against the `start` every caller has
    // already canonicalized — a symlinked checkout otherwise compares
    // unequal to itself.
    let canonical = common
        .canonical()
        .with_context(|| format!("resolving the git directory for {}", dir.display()))?;
    Ok(Some(canonical))
}

/// `dir`'s first commit, recorded on a [`CloneEntry`] as a repository
/// fingerprint when it is written — `None` when `dir` carries no commits
/// yet, is not a git checkout at all, `git` could not be asked, or `dir` is
/// a shallow clone.
///
/// A shallow clone's own "first commit" is really just its fetch boundary,
/// not the repository's actual root: `git clone --depth 1` of this very
/// checkout reports a different value here than this checkout itself does,
/// even though it is the same repository. Recording that boundary would
/// poison the entry for every later takeover; comparing against it (see
/// [`commit_exists`]) would refuse the very re-clone that made it. Checked
/// first, before `rev-list` ever runs, so neither ever happens.
pub(crate) fn root_commit(dir: &Path) -> Option<String> {
    if run(dir, "git", &["rev-parse", "--is-shallow-repository"])
        .is_ok_and(|out| out.trim() == "true")
    {
        return None;
    }
    run(dir, "git", &["rev-list", "--max-parents=0", "HEAD"])
        .ok()
        .and_then(|out| out.lines().next().map(str::to_string))
}

/// `dir`'s `origin` remote URL, trimmed — `None` with no `origin` remote, no
/// git repository at all, or `git` could not be asked.
fn origin_url(dir: &Path) -> Option<String> {
    let url = run(dir, "git", &["remote", "get-url", "origin"]).ok()?;
    let url = url.trim();
    (!url.is_empty()).then(|| url.to_string())
}

/// Whether `dir`'s repository actually holds `commit` — what
/// [`join_workspace`]'s different-repository refusal checks a checkout
/// taking a gone entry's dispatcher over against, rather than comparing
/// two [`root_commit`] values for equality.
///
/// Equality would be wrong on its own: a repository with more than one root
/// commit (history merged in from elsewhere) can print a different first
/// line from `rev-list` depending on which branch `HEAD` happens to be on,
/// so the *same* checkout can disagree with its own earlier fingerprint.
/// Asking whether the recorded commit is simply present answers the
/// question a takeover actually needs — is this really the repository the
/// entry was set up for — without caring which commit `rev-list` would
/// have picked first.
fn commit_exists(dir: &Path, commit: &str) -> bool {
    run(
        dir,
        "git",
        &["cat-file", "-e", &format!("{commit}^{{commit}}")],
    )
    .is_ok()
}

/// The file names a project's identity is stamped under, inside its common
/// git directory — see [`stamped_id`] and [`project_identity`].
const ID_FILE: &str = "spoolway-id";
const LABEL_FILE: &str = "spoolway-label";
/// Where [`stamped_id`] records the checkout it was called on, inside the
/// same common git directory — the one thing neither `.git`'s own layout nor
/// any `git rev-parse` flag answers for a `--separate-git-dir` clone or a
/// submodule, where the common directory need not sit inside the checkout
/// at all, so its parent is not reliably the checkout. See [`main_checkout`].
const ROOT_FILE: &str = "spoolway-root";

/// How many characters a stamped id is drawn to. Six lowercase-alphanumeric
/// characters is short enough to read comfortably in a directory name
/// (`api-k7f2q9`) while 36^6 (~2.2 billion) keeps two projects landing on the
/// same one a non-event.
const ID_LEN: usize = 6;

const ID_ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// Stamp `dir`'s common git directory with an id and a label, minting
/// whichever of the two is not already there — the one place either is ever
/// written. Read back unchanged on a repeat call, so running `spoolway init`
/// again is idempotent.
///
/// `Ok(None)` only when `dir` has no git repository behind it at all: that
/// is the one case [`crate::commands::init::init_in`] turns into a refusal,
/// since no home can be named for it. Two callers reach
/// this now — `init` itself, and [`bind_unstamped`], which mints the same
/// way when a command finds a checkout that carries no stamp and nothing
/// else records it (acceptance criterion 7 of the `binding-record` task).
/// Every other reader of a project's identity goes through
/// [`project_identity`], which only ever reads what this has already
/// written, and mints nothing: a plain `git clone` carries no
/// `.git/spoolway-id` of its own (it is not a tracked file), so a second
/// clone stays unresolvable — refused by [`bind`] naming both files — until
/// something actually mints it a stamp of its own.
///
/// The `bool` is whether *this call* is the one that minted the id — read
/// straight off [`read_or_mint`]'s own atomic result, not a separate
/// existence check made before or after it that a second racing process
/// could invalidate. `commands::init::init_in` uses it to decide whether the
/// mockup's "stamped" line has anything to say: a repeat `init` reads the
/// same id back and says nothing.
pub fn stamped_id(dir: &Path) -> Result<Option<(String, bool)>> {
    let Some(common) = common_git_dir(dir)? else {
        return Ok(None);
    };
    // `dir` *is* the checkout being stamped — every caller passes the
    // directory `spoolway init` (or `bind_unstamped`) is actually running
    // on. Deriving it instead from `common`'s parent used to be how this
    // read back a different directory entirely for a `--separate-git-dir`
    // clone or a submodule, where the common git directory need not sit
    // inside the checkout at all.
    let checkout = dir
        .canonical()
        .with_context(|| format!("resolving {}", dir.display()))?;
    // Written before the id, so a reader that sees the id always sees the
    // label with it. The other order leaves a gap between the two file
    // writes in which a racing command reads an id with no label and
    // refuses a clone that is about to be complete.
    //
    // `stamped_id` is the one call that is allowed to write at all, so this
    // is also where the label this project's home will carry forever gets
    // fixed.
    //
    // `sanitize_label` rather than the raw basename: a Unix checkout can be
    // named anything but `/` and NUL, and a name `is_valid_label` refuses
    // (a raw `\`, say) must not be committed unchanged — `read_or_mint`
    // would write it, `project_identity` would then refuse to read it back,
    // and every caller would read the clone as having no usable label despite
    // a file calling itself the stamp sitting right there in `.git`.
    read_or_mint(&common.join(LABEL_FILE), is_valid_label, || {
        sanitize_label(&crate::mux::project_label(&checkout))
    })?;
    let (id, minted) = read_or_mint(&common.join(ID_FILE), is_valid_id, generate_id)?;
    // Recorded fresh on every call, unlike the id and label above: this is
    // a locator, not an identity, and it is the only way a later call made
    // from a linked worktree — whose own `--git-common-dir` points at this
    // same file — can find the checkout again when `common`'s parent does
    // not name it. See [`main_checkout`].
    crate::task::write_atomic(&common.join(ROOT_FILE), checkout.display().to_string())?;
    Ok(Some((id, minted)))
}

/// Where [`stamped_id`] reads and writes `dir`'s id — `.git/spoolway-id` in
/// the ordinary case. `Ok(None)` under the same condition [`stamped_id`]
/// answers `Ok(None)`.
///
/// `pub(crate)` for `commands::init::init_in`'s own report of what it stamped —
/// nothing else needs the path itself rather than just the id.
pub(crate) fn id_file_path(dir: &Path) -> Result<Option<PathBuf>> {
    Ok(common_git_dir(dir)?.map(|common| common.join(ID_FILE)))
}

/// What a checkout's own `.git` says about the clone's identity, as far as
/// [`crate::mux::project_home`] can use it. The checkout's path is not part
/// of the answer: a home is named for the label and the id alone, so a
/// moved superproject, whose recorded root no longer exists, still has one.
pub(crate) enum Identity {
    /// `dir` has no git repository behind it at all.
    NoRepository,
    /// A repository, but no usable `spoolway-id` in it.
    Unstamped,
    /// A usable id, but no usable `spoolway-label` beside it.
    Unlabelled { id: String },
    /// The label frozen the moment the clone was first stamped, and its id.
    Stamped { label: String, id: String },
}

/// Read what `dir`'s common git directory says about the clone's identity.
///
/// Read-only, unlike [`stamped_id`]: it never creates a stamp merely by being
/// asked about one, so `Repo::root`'s "is this checkout registered under a
/// different name" nicety, `usage::registry` and every other plain lookup
/// mint nothing — running any of them against an unrelated git repository
/// never silently writes into its `.git`. `Repo::discover` is the one
/// deliberate exception: it goes through [`bind`] instead, which mints a
/// stamp on purpose for a checkout carrying no id and nothing recording it
/// (acceptance criterion 7 of `binding-record`) — a choice `bind` makes
/// explicitly, never a side effect of calling this.
///
/// Answers `Unlabelled` rather than `Unstamped` when only the label is
/// missing or unusable, because the id still names the clone's own home —
/// [`recovered_label`] finds the folder name again from that home's record.
pub(crate) fn project_identity(dir: &Path) -> Result<Identity> {
    let Some(common) = common_git_dir(dir)? else {
        return Ok(Identity::NoRepository);
    };
    let Some(id) = peek(&common.join(ID_FILE), is_valid_id)? else {
        return Ok(Identity::Unstamped);
    };
    Ok(match peek(&common.join(LABEL_FILE), is_valid_label)? {
        Some(label) => Identity::Stamped { label, id },
        None => Identity::Unlabelled { id },
    })
}

/// The label the home holding `id` is named with, read off the one folder
/// under `~/.spoolway/` whose own `project.toml` records this same id and
/// whose name is `<label>-<id>`. How a clone whose `.git/spoolway-label` is
/// gone finds its home again.
///
/// Only a record that names this id counts: a folder name alone is not
/// trusted, because another project's home can be named anything. Two such
/// folders answer `None` rather than a guess at which one is this clone's.
pub(crate) fn recovered_label(id: &str) -> Option<String> {
    let suffix = format!("-{id}");
    let mut found = std::fs::read_dir(crate::mux::state_root())
        .ok()?
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter(|entry| {
            read_binding(&entry.path())
                .ok()
                .flatten()
                .is_some_and(|binding| binding.id == id)
        })
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let label = name.strip_suffix(&suffix)?.to_string();
            is_valid_label(&label).then_some(label)
        });
    let label = found.next()?;
    found.next().is_none().then_some(label)
}

/// The file a project's home holds recording which checkout it belongs to,
/// and which id that checkout was carrying the last time the two were
/// checked against each other — see [`bind`].
pub(crate) const BINDING_FILE: &str = "project.toml";

/// What a home's `project.toml` says: the id its checkout was stamped with,
/// and the checkout itself. The two files that must agree — the checkout's
/// own `.git/spoolway-id` and this — are read and reconciled together only
/// by [`bind`], which is also what writes this file. The other writes are
/// [`change_source`], which sets or clears the `source` line, and
/// [`clear_source_once_merged`], which deletes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Binding {
    id: String,
    root: PathBuf,
    /// The checkout's first commit when this was written — what lets a later
    /// run tell a re-clone of the same repository from a different one that
    /// landed on the same path. Absent in a record an older binary wrote, and
    /// when the checkout had no commit yet; neither is a reason to refuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_commit: Option<String>,
    /// A folder holding the `.spoolway/` this project reads while its main
    /// checkout has none, written by `spoolway config source`.
    /// [`write_binding`] rewrites the whole file from this struct, so a
    /// record that dropped the field here would lose the line the next time
    /// a moved checkout is recorded. An older binary does not know the key:
    /// it ignores it on reading, and a rewrite by it drops the line, which
    /// only sends the project back to refusing until the line is written
    /// again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<PathBuf>,
}

/// [`Repo::source_in_use`] for any checkout: the `source` folder `checkout`
/// reads its setup from, when it has no setup of its own.
pub(crate) fn source_in_use_at(checkout: &Path) -> Option<PathBuf> {
    if crate::config::own_setup_dir_in(checkout).is_dir() {
        return None;
    }
    source_of(checkout).filter(|_| crate::config::setup_dir_in(checkout).is_dir())
}

/// The refusal for a write that would land in `source`, the folder
/// `checkout`'s setup is read from while it has no `.spoolway/` of its own.
pub(crate) fn source_write_refusal(checkout: &Path, source: &Path) -> String {
    format!(
        "{} has no .spoolway/ of its own, and its setup is read from the source {}, so a change \
         written there would land in that folder.\n  check out the branch that carries \
         .spoolway/ in it to write its setup, or run `spoolway init` in it to give it one",
        checkout.display(),
        shorten_home(source),
    )
}

/// The folder `checkout`'s project names as the place its setup is read from,
/// if its `project.toml` has a `source` line. Nothing is checked about the
/// folder: [`crate::config::setup_dir_in`] decides whether it holds a
/// `.spoolway/`, and [`Repo::root`] refuses when it does not.
///
/// Only an absolute path counts. A relative one would resolve against the
/// working directory of whatever command asked, so it would name different
/// folders from the top of the checkout and from a subdirectory, and a
/// leading `~` is not expanded. [`Repo::root`] refuses such a line by name.
///
/// A workspace clone never has one, because its home's `project.toml` is the
/// workspace's own record and has no such line. A checkout that has no
/// readable home yet answers `None`, the same as one with no line: this is
/// asked from inside the setup lookup, where an error has nowhere to go.
pub(crate) fn source_of(checkout: &Path) -> Option<PathBuf> {
    if workspace_clone(checkout).is_some() {
        return None;
    }
    // `setup_dir_in` asks this on every call for a checkout with no setup, and
    // finding the home costs a git process. A main checkout whose own `.git`
    // holds no stamp has no home, so it has no `source` line either, and
    // that answer needs no process.
    let dot_git = checkout.join(".git");
    if dot_git.is_dir() && !dot_git.join(ID_FILE).exists() {
        return None;
    }
    let home = crate::mux::project_home(checkout).ok()?;
    read_binding(&home)
        .ok()
        .flatten()?
        .source
        .filter(|source| source.is_absolute())
}

/// Delete the `source` line once the main checkout `root` holds a
/// `.spoolway/` of its own, and say so once on stderr. A source only bridges
/// the time before the branch that carries the setup merges; left in place,
/// it would come back into use the day the main checkout sits on a branch
/// without one.
///
/// The check is [`crate::config::tracked_setup_dir_in`]'s, the one `init` and
/// `bind` ask: a source or a workspace's `config/` is never mistaken for the
/// checkout's own setup. Best-effort by design, since the command already
/// found its setup: a record that cannot be read or written is left for the
/// next command to try again.
fn clear_source_once_merged(root: &Path, home: &Path) {
    if !crate::config::tracked_setup_dir_in(root).is_dir() {
        return;
    }
    let Ok(Some(mut binding)) = read_binding(home) else {
        return;
    };
    let Some(source) = binding.source.take() else {
        return;
    };
    if write_binding(home, &binding).is_ok() {
        crate::overrides::print_note(&format!(
            "  note  {} has its own .spoolway/ now; cleared the source {}",
            shorten_home(root),
            shorten_home(&source),
        ));
    }
}

/// What [`change_source`] did to the `source` line.
#[derive(Debug, PartialEq)]
pub(crate) enum SourceChange {
    /// The line now names this folder, absolute and canonical.
    Set(PathBuf),
    /// The line named this folder and is gone.
    Cleared(PathBuf),
    /// There was no line to clear.
    NothingSet,
}

/// Set, change or (with `None`) clear the `source` line in the project
/// `start` belongs to: `spoolway config source`.
///
/// The project is found from `start` without reading its setup, which is what
/// lets this run when the refusal for a missing or broken source sends a
/// person to it: [`Repo::discover`] would refuse before the command ran. A
/// folder is stored as its canonical absolute path, since a relative one would
/// name a different place from every other directory, and a folder that holds
/// no `.spoolway/`, that is not a checkout or worktree of the same
/// repository, or that is a lane's worktree, is refused rather than stored
/// for the next command to refuse on. The read and the write of
/// `project.toml` are made under the edit lock, so two parallel `config
/// source` runs do not write over each other's line. `config set` never
/// writes `project.toml`; it takes the same lock for its own file, which a
/// source folder of this repository shares.
///
/// `_command` is the entry in [`crate::commands::LANE_REFUSALS`] for the
/// command asking, for the same reason as in [`Repo::refuse_in_lane`].
///
/// `in_lane` is the caller's word that the command runs in a lane's
/// environment, read from `SPOOLWAY_TASK` at the CLI boundary. A lane that
/// changed into the main checkout is outside every lane worktree, which is all
/// the folder check sees. Either refuses with [`SourceRefusedInLane`].
pub(crate) fn change_source(
    start: &Path,
    folder: Option<&Path>,
    _command: &crate::commands::LaneRefusal,
    in_lane: bool,
) -> Result<SourceChange> {
    // A relative folder is read from where the command ran, as the person
    // typed it; `start` is that directory.
    let folder = folder.map(|folder| start.join(folder));
    let start = start
        .canonical()
        .with_context(|| format!("resolving {}", start.display()))?;
    let project = match main_checkout(&start) {
        Some(main) => main,
        None => git_toplevel(&start).with_context(|| {
            format!(
                "{} is not in a git repository, so it has no project whose source can be \
                 changed\n  run `spoolway config source` from inside the project's main checkout",
                start.display()
            )
        })?,
    };
    if workspace_clone(&project).is_some() {
        bail!(
            "{} is a clone in a workspace, which keeps its setup in the workspace's own config/ \
             and reads no source\n  to read a setup from a folder instead, remove this \
             checkout's entry from the workspace's project.toml and run `spoolway init` in it",
            project.display()
        );
    }
    let home = bind_as(&project, Bind::Peek)?;
    if in_lane || started_in_lane(&start, &home) {
        return Err(SourceRefusedInLane.into());
    }
    let _lock = crate::lock::EditLock::acquire(&crate::lock::EditLock::path_in(&home))?;
    let mut binding = read_binding(&home)?.with_context(|| {
        format!(
            "{} has no project record to hold a source\n  run `spoolway init` there first",
            project.display()
        )
    })?;
    let Some(folder) = folder else {
        return Ok(match binding.source.take() {
            Some(old) => {
                write_binding(&home, &binding)?;
                SourceChange::Cleared(old)
            }
            None => SourceChange::NothingSet,
        });
    };
    if crate::config::tracked_setup_dir_in(&project).is_dir() {
        bail!(
            "{} has its own .spoolway/, so it reads no source\n  a source only stands in for a \
             setup the main checkout does not have",
            project.display()
        );
    }
    let given = folder;
    let folder = given.canonical().with_context(|| {
        format!(
            "the folder {} does not exist\n  give the path of a checkout or worktree that holds \
             a .spoolway/",
            given.display()
        )
    })?;
    if !crate::config::tracked_setup_dir_in(&folder).is_dir() {
        bail!(
            "{} holds no .spoolway/\n  give the folder of a checkout or worktree that has one, \
             or run `spoolway init` in it first",
            shorten_home(&folder)
        );
    }
    // A lane's worktree is this repository's and carries a `.spoolway/`, so
    // every check above passes for it. Handover deletes it with its task, and
    // a source naming it would leave the project refusing every command on a
    // folder that is gone.
    if started_in_lane(&folder, &home) {
        bail!(
            "{} is a worktree spoolway made for a task, and it is deleted when that task is \
             handed over, so it cannot be the source\n  give the folder of a worktree of your \
             own that holds a .spoolway/; `git worktree list` shows them",
            shorten_home(&folder)
        );
    }
    // Overrides, the lock and every note are keyed off the git repository of
    // the folder a write lands in. A folder of another repository, or none,
    // would write this project's setup under another project's state.
    let common = common_git_dir(&project)?;
    if common.is_none() || common_git_dir(&folder)? != common {
        bail!(
            "{} is not a checkout or worktree of {}, so a setup written there would belong to \
             another project\n  give the folder of a worktree of this repository; `git \
             worktree list` shows them, and `git worktree add` makes one",
            shorten_home(&folder),
            shorten_home(&project)
        );
    }
    binding.source = Some(folder.clone());
    write_binding(&home, &binding)?;
    Ok(SourceChange::Set(folder))
}

/// The folders bare `spoolway` offers to read its setup from, when it starts
/// in a main checkout that has nothing to read.
pub(crate) struct SourceChoice {
    /// The main checkout, the project the picked folder becomes the source
    /// of.
    pub(crate) project: PathBuf,
    /// Every other worktree of the repository that holds a `.spoolway/`,
    /// lanes' worktrees left out, in the order `git worktree list` gives
    /// them.
    pub(crate) folders: Vec<PathBuf>,
}

/// What bare `spoolway` started in `start` may pick a source from, or `None`
/// when it should discover the project as every other command does.
///
/// `Some` only when `start` is in the main checkout itself, that checkout
/// has no `.spoolway/`, no workspace lists it, its project record has no
/// `source` line, and at least one other worktree that is not a lane's holds
/// a `.spoolway/`.
/// Anything else is `None`, so discovery gives the answer it gives today:
/// a worktree reads its own setup or refuses, a broken source or workspace
/// file is named by its own refusal, and with no folder to list the
/// not-on-branch refusal shows instead.
///
/// Reads only. Nothing is stamped or written, so a picker left with `esc`
/// leaves the repository exactly as it found it.
pub(crate) fn source_choice(start: &Path) -> Option<SourceChoice> {
    let start = start.canonical().ok()?;
    let project = main_checkout(&start)?;
    // In a linked worktree, `--show-toplevel` is that worktree, not the main
    // checkout, and the worktree's own lookup in `Repo::root` applies.
    if git_toplevel(&start).ok()? != project {
        return None;
    }
    if crate::config::tracked_setup_dir_in(&project).is_dir() {
        return None;
    }
    // An unreadable workspace file is an error here, and `Repo::root` names
    // it in a refusal of its own, so it is left to discovery as well.
    if !matches!(workspace_clone_checked(&project), Ok(None)) {
        return None;
    }
    // A record holding any `source` line, absolute or not, is discovery's:
    // it reads that folder, or refuses naming it. A record that will not
    // parse is refused there too. No home or no record means no line.
    let home = crate::mux::project_home(&project).ok();
    if let Some(home) = &home {
        match read_binding(home) {
            Ok(Some(binding)) if binding.source.is_some() => return None,
            Err(_) => return None,
            Ok(_) => {}
        }
    }
    let listing = run(&project, "git", &["worktree", "list", "--porcelain"]).ok()?;
    let folders: Vec<PathBuf> = listing
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(git_path)
        // A lane's worktree is left out: it carries a `.spoolway/` from its
        // base, but handover deletes it with its task, and a source naming it
        // would then leave every command here refusing a folder that is gone.
        // `change_source` refuses one for the same reason. With no home there
        // are no lanes.
        .filter(|folder| {
            folder.canonical().ok().as_deref() != Some(project.as_path())
                && crate::config::tracked_setup_dir_in(folder).is_dir()
                && !home
                    .as_deref()
                    .is_some_and(|home| started_in_lane(folder, home))
        })
        .collect();
    (!folders.is_empty()).then_some(SourceChoice { project, folders })
}

/// Record `folder`, picked in bare `spoolway`, as the `source` of the main
/// checkout `project`.
///
/// A main checkout nobody ran a command in has no stamp and no project
/// record yet, and [`change_source`] needs a record to hold the line. So the
/// project is bound first, the same [`bind`] any command run in that
/// worktree would already have made for it.
pub(crate) fn record_picked_source(project: &Path, folder: &Path) -> Result<()> {
    bind(project)?;
    change_source(
        project,
        Some(folder),
        &crate::commands::refusal::CONFIG_SOURCE,
        false,
    )?;
    Ok(())
}

/// The binding recorded at `home`, if there is one readable. `Ok(None)` only
/// for "nothing written there yet" (a missing file); a file that exists but
/// will not parse is a real error, never silently treated the same as no
/// record at all — that distinction is exactly what tells acceptance
/// criterion 4 (no record) apart from a corrupted one, which this project
/// leaves for a person to look at rather than guessing past.
fn read_binding(home: &Path) -> Result<Option<Binding>> {
    let path = home.join(BINDING_FILE);
    match std::fs::read_to_string(&path) {
        Ok(raw) => {
            let binding: Binding =
                toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
            Ok(Some(binding))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// The id and root `home`'s own `project.toml` records, for a caller
/// outside this module that wants to say more than just "this home
/// exists". Two callers: `doctor`'s own binding check, and
/// `usage::registry::list`, which trusts this over its own last-registered
/// guess whenever a home has a real record — see that module's doc for
/// why. `None` collapses two different facts for both of them: no record
/// at all, and one that exists but will not parse. Neither caller treats
/// that as an error worth surfacing on its own — `doctor` reads its own
/// `home_error` for the distinction instead, and `registry::list` simply
/// falls back to its last-registered root — so a corrupt `project.toml`
/// reads the same as an absent one here rather than failing either
/// caller's own read. This is only ever asked about a home `bind` has
/// already settled on, or one `registry` once registered a root under.
pub(crate) fn binding_at(home: &Path) -> Option<(String, PathBuf)> {
    read_binding(home).ok().flatten().map(|b| (b.id, b.root))
}

/// Write `binding` to `home`'s `project.toml`, whole — the atomic write
/// `spoolway init`'s old pointer file already used, reused here since this
/// replaces it. The one place either a fresh binding or a moved one
/// (acceptance criteria 2 and 7) is written.
fn write_binding(home: &Path, binding: &Binding) -> Result<()> {
    std::fs::create_dir_all(home).with_context(|| format!("creating {}", home.display()))?;
    let body = format!(
        "# Which checkout this directory holds the state of, and the id its\n\
         # `.git` is stamped with. Checked against each other on every\n\
         # command — see the `binding-record` task. Updated on its own to\n\
         # record a checkout that moved (the one it named is gone, or no\n\
         # longer carries this id), and to set, change or delete `source`\n\
         # below. `spoolway config source <folder>` writes it. `source` names\n\
         # a folder whose .spoolway/ is read while the main checkout has\n\
         # none; deleted on its own once it has one.\n{}",
        toml::to_string_pretty(binding).context("serialising project.toml")?
    );
    crate::task::write_atomic(&home.join(BINDING_FILE), body)
}

/// How a checkout's own stamp read, for [`bind`] to react to each
/// differently. [`peek`] alone collapses "missing" and "wrong format" into
/// one `None`, which is right for [`project_identity`]'s read-only answer
/// but wrong here: a wrong-format stamp is a fact worth its own refusal
/// (acceptance criterion 5), not read the same as nothing stamped at all.
enum Stamp {
    None,
    Invalid(String),
    Valid(String),
}

/// Read `root`'s own stamp file directly, telling the three [`Stamp`]
/// outcomes apart rather than collapsing two of them into `None` the way
/// [`peek`] does.
fn read_stamp(root: &Path) -> Result<Stamp> {
    let Some(common) = common_git_dir(root)? else {
        return Ok(Stamp::None);
    };
    match std::fs::read_to_string(common.join(ID_FILE)) {
        Ok(raw) => {
            let trimmed = raw.trim().to_string();
            if is_valid_id(&trimmed) {
                Ok(Stamp::Valid(trimmed))
            } else {
                Ok(Stamp::Invalid(trimmed))
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Stamp::None),
        Err(err) => Err(err).with_context(|| format!("reading {}", common.join(ID_FILE).display())),
    }
}

/// Check `root`'s own stamp against its home's record of it, settling
/// whatever can be settled on its own and refusing what cannot — the seven
/// states the `binding-record` task defines, and the one place a repo-mode
/// home's `project.toml` is ever written. Called from [`Repo::discover`] on
/// every command, not only `init`.
///
/// `root` is already canonicalized, as every caller's is.
///
/// Checked first, ahead of the stamp entirely: a workspace's own
/// `project.toml` is home mode's whole binding, so a checkout it lists is
/// never read from or written to through its `.git` at all — not even the
/// read `read_stamp` below would otherwise do. Only two things follow from
/// that check: the dispatcher folder a workspace already names, or a
/// refusal when the checkout also carries a tracked `.spoolway/` — a claim
/// on the same checkout the stamp-based flow below has no way to arbitrate,
/// so this settles it before that flow ever starts.
///
/// [`workspace_clone_lenient`], not [`workspace_clone_checked`]: this is
/// the one check [`Repo::discover`] runs for *every* ordinary command, so a
/// workspace file broken by a typo on the other side of the machine must
/// never stop it — [`Repo::root`]'s own last-resort scan already refused on
/// `root`'s behalf if that broken file was the one explanation left for not
/// finding it. What this still must not do is resolve `root` itself being
/// listed more than once to whichever entry `read_dir` happened to return
/// first, with nobody told — [`workspace_clone_lenient`] keeps that bail.
/// Every broken file it reports back is noted, once, before this falls
/// through to treating `root` as unlisted.
///
/// Besides the seven states, a stamp whose label file is gone is written back
/// ([`heal_label`]) from the one home whose own record holds the id, and a
/// moved checkout's `spoolway-root` is rewritten with its record. Every one of
/// these writes — and the mint of a checkout with no stamp at all — is
/// skipped by [`Bind::Peek`], see [`bind_as`].
pub(crate) fn bind(root: &Path) -> Result<PathBuf> {
    bind_as(root, Bind::Settle)
}

/// Whether a [`bind`] may write: settle a moved checkout's record, rebuild a
/// lost label, or mint a stamp and a home for a checkout with neither.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bind {
    /// What every command that needs a home does: write what the state calls
    /// for, then answer with the home.
    Settle,
    /// Only reads, and reports what `Settle` would have written as the
    /// refusal it leaves in its place. For a lookup that must leave `.git`
    /// and `~/.spoolway` exactly as it found them.
    Peek,
}

fn bind_as(root: &Path, mode: Bind) -> Result<PathBuf> {
    let (clone, broken, skipped) = workspace_clone_lenient(root)?;
    for record_path in &skipped {
        let line = format!(
            "  note  {} names a dispatcher that is not one plain name; skipped",
            record_path.display(),
        );
        crate::overrides::print_note(&line);
    }
    for record_path in &broken {
        // A command can discover its project, and so run `bind`, more than
        // once, so printing unconditionally here could say the same broken
        // file twice. `print_note` is the same process-wide dedup
        // `overrides::print_ignored_notices` already uses for the identical
        // reason, and the same switch that keeps bare `spoolway` quiet.
        // Stderr, not stdout: this is a notice about the machine, not part
        // of a command's own output — `--json` output must still be the one
        // thing on stdout.
        let line = format!(
            "  note  {} does not read as a workspace; skipped",
            record_path.display(),
        );
        crate::overrides::print_note(&line);
    }
    if let Some(clone) = clone {
        let tracked = crate::config::tracked_setup_dir_in(root);
        if tracked.is_dir() {
            bail!(
                "{} has a `.spoolway/` folder and is also listed as a clone in {}\n  \
                 choose one by hand: delete the clone entry from the workspace's project.toml, \
                 or remove `.spoolway/` from the checkout",
                tracked.display(),
                clone.workspace.join(BINDING_FILE).display(),
            );
        }
        return Ok(clone.home_dir());
    }
    match read_stamp(root)? {
        Stamp::Invalid(raw) => {
            // `read_stamp` already found the file, so the common git
            // directory — and therefore this path — resolves; the `expect`
            // only documents that, it never actually has to recover from
            // anything.
            let stamp_path = id_file_path(root)?.expect("a stamp was just read from this path");
            // The second file a malformed id cannot be used to build: an
            // invalid id is exactly what must never reach a path joined
            // onto `state_root()`, so this looks the other way round
            // instead — by `root`, not by `raw` — the same scan
            // [`home_recording`] does for criterion 6. When nothing under
            // `~/.spoolway/` records this checkout by path either, there is
            // no second file to name, and none is invented.
            // Whether deleting the stamp alone is enough to let a plain
            // `spoolway init` mint a fresh one: it is, only when nothing
            // under `~/.spoolway/` records this exact path already. When
            // something does, `bind_unstamped`'s own criterion 6 would
            // refuse that rerun — "has no id, but {record} already records
            // this checkout" — rather than mint, since a bare stamp delete
            // leaves that record pointing at an id nothing on disk carries
            // any more. The remedy has to delete that record too, named
            // here so it does not take a second refusal to learn that.
            let (record_line, second_file) = match home_recording(root) {
                Some(home) => {
                    let record_path = home.join(BINDING_FILE);
                    (
                        record_path.display().to_string(),
                        Some(record_path.display().to_string()),
                    )
                }
                None => (
                    format!(
                        "nothing under {} records this checkout",
                        crate::mux::state_root().display()
                    ),
                    None,
                ),
            };
            let remedy = match &second_file {
                Some(record_path) => format!(
                    "delete {} and {record_path}, then run `spoolway init` again to mint a \
                     fresh one",
                    stamp_path.display(),
                ),
                None => format!(
                    "delete {} and run `spoolway init` again to mint a fresh one",
                    stamp_path.display(),
                ),
            };
            bail!(
                "{} does not hold a usable id: {raw:?} is not six lowercase letters and \
                 digits\n  {}\n  fix it by hand, or {remedy}",
                stamp_path.display(),
                record_line,
            );
        }
        Stamp::Valid(id) => bind_stamped(root, &id, mode),
        Stamp::None => bind_unstamped(root, mode),
    }
}

/// [`bind`], tolerant of its own failure — the one caller allowed to be:
/// [`Repo::discover_lenient`], for the same reason
/// [`crate::mux::project_home_lenient`] exists. Falls back to that same
/// placeholder for `home` on failure, paired with the real error — never
/// silently, the way an ordinary caller of [`bind`] would be.
fn bind_lenient(root: &Path, mode: Bind) -> (PathBuf, Option<anyhow::Error>) {
    match bind_as(root, mode) {
        Ok(home) => (home, None),
        Err(err) => {
            let (home, _) = crate::mux::project_home_lenient(root);
            (home, Some(err))
        }
    }
}

/// `bind`'s branch for a checkout carrying a valid stamp — acceptance
/// criteria 1 through 4 of `binding-record`.
fn bind_stamped(root: &Path, id: &str, mode: Bind) -> Result<PathBuf> {
    if mode == Bind::Settle {
        heal_label(root, id)?;
    }
    let home = crate::mux::project_home(root)?;
    let record_path = home.join(BINDING_FILE);
    // Already known to exist and parse: `read_stamp` just read it.
    let stamp_path = id_file_path(root)?.expect("a valid stamp was just read");

    let binding = match read_binding_after_a_racing_mint(root, &home, mode) {
        Ok(Some(binding)) => binding,
        Ok(None) => {
            // Criterion 4: a valid stamp, but no home records it at all —
            // either the directory itself is gone, or it exists but nobody
            // has ever bound a checkout to it.
            bail!(
                "no home holds the id {id}\n  {}  {id}\n  nothing under {} records it\n  \
                 if a home under {} already holds this project's state under a different \
                 name, edit that home's own project.toml by hand to name this root\n  \
                 otherwise delete {} and run `spoolway init` again to mint a fresh id and a \
                 fresh home",
                stamp_path.display(),
                record_path.display(),
                crate::mux::state_root().display(),
                stamp_path.display(),
            );
        }
        Err(err) => return Err(err),
    };

    if binding.root == root && binding.id == id {
        // Criterion 1: both files already agree. Nothing to do.
        return Ok(home);
    }

    if binding.root == root {
        // The record names this exact checkout, but a different id than
        // the stamp does — the stamp was edited by hand after the record
        // was written, or vice versa. Neither file is more likely right
        // than the other, so this refuses rather than silently trusting
        // one over the other.
        //
        // Deleting the stamp alone and rerunning is not the fix: `home` was
        // computed from `id`, this record's own `root` is already `root`,
        // so `bind_unstamped`'s own `home_recording` scan would find this
        // very `record_path` again and refuse with criterion 6 instead of
        // minting — the remedy has to delete both files.
        bail!(
            "{} and {} disagree about this checkout's id: the stamp says {id}, the record \
             says {}\n  fix one by hand to match the other, or delete both {} and {} and run \
             `spoolway init` again to mint a fresh id both files will agree on",
            stamp_path.display(),
            record_path.display(),
            binding.id,
            stamp_path.display(),
            record_path.display(),
        );
    }

    // The record names a different checkout entirely. Whether that
    // checkout is still the rightful owner turns on whether it still
    // exists *and* still carries this same id — both have to hold for the
    // two to genuinely be in conflict (criterion 3); either one failing
    // means the record is simply stale (criterion 2), and this checkout
    // may take it over rather than being refused over a claim nothing can
    // still make. A real failure reading the other checkout's own stamp —
    // a permissions problem, a corrupt repository — is neither of those:
    // it is refused outright rather than read as "no longer carries the
    // id" and silently taken as licence to transfer the binding.
    let other_stamp = if binding.root.exists() {
        Some(read_stamp(&binding.root))
    } else {
        None
    };
    match other_stamp {
        // A record naming a linked worktree of this same clone is an older
        // binary's doing: it took a worktree for the project when the main
        // checkout had no setup. The main checkout is the project, so this
        // one takes the record over, as it does a stale one.
        Some(Ok(Stamp::Valid(other)))
            if other == id
                && !(is_linked_worktree(&binding.root)
                    && main_checkout(&binding.root).as_deref() == Some(root)) =>
        {
            bail!(
                "two checkouts carry the id {id}\n  {}  recorded in {}, and still carries it\n  \
                 {}  this one, stamped at {}\n  delete {} and run `spoolway init` again to \
                 re-stamp this one with a fresh id",
                binding.root.display(),
                record_path.display(),
                root.display(),
                stamp_path.display(),
                stamp_path.display(),
            )
        }
        Some(Err(err)) => {
            return Err(err).with_context(|| {
                format!(
                    "could not tell whether {} still carries the id {id} recorded in {} — \
                     refusing rather than guessing which checkout this binding belongs to. \
                     fix whatever stopped that checkout's own stamp from being read (often a \
                     permissions problem) and run this again, or delete {} and run `spoolway \
                     init` again in {} to stop depending on the answer at all.",
                    binding.root.display(),
                    record_path.display(),
                    stamp_path.display(),
                    root.display(),
                )
            });
        }
        // The checkout on record is gone, or its own stamp read fine but
        // no longer names this id — either way nothing there can still be
        // telling the truth, so criterion 2 follows below.
        _ => {}
    }

    if mode == Bind::Peek {
        return Ok(home);
    }
    write_binding(
        &home,
        &Binding {
            id: id.to_string(),
            root: root.to_path_buf(),
            root_commit: root_commit(root),
            source: binding.source.clone(),
        },
    )?;
    // The same move left `spoolway-root` naming a folder that is gone, which
    // is what a linked worktree reads to find this checkout. Rewritten with
    // the record so the two cannot disagree about where the clone is.
    if let Some(common) = common_git_dir(root)? {
        crate::task::write_atomic(&common.join(ROOT_FILE), root.display().to_string())?;
    }
    println!(
        "spoolway: {} now records {} (was {})",
        record_path.display(),
        root.display(),
        binding.root.display(),
    );
    if let Some(note) = repair_task_worktrees(root, &home) {
        // Stderr, so the first `--json` command after a move keeps stdout to
        // its own output.
        eprintln!("{note}");
    }
    Ok(home)
}

/// Point git at the task worktrees of a checkout that has just been rebound
/// after a move.
///
/// Each worktree's `.git` file names `<old path>/.git/worktrees/<name>`, and
/// the worktrees live in the project home, so the move leaves them pointing
/// at a folder that is gone. Every git command inside one then fails with
/// "not a git repository", the next step cannot start, and cleanup reads the
/// failure as unrecorded work. Only the folders spoolway cut under
/// `worktrees/` are named, so a person's own linked worktrees are left alone.
///
/// Best-effort in outcome, not in visibility: a rebind that worked must not
/// become an error over housekeeping a person can rerun, but the failure is
/// reported, as the returned line, with the command to run by hand.
fn repair_task_worktrees(root: &Path, home: &Path) -> Option<String> {
    let entries = std::fs::read_dir(home.join(crate::mux::WORKTREES_DIR)).ok()?;
    let mut paths: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.join(".git").exists())
        .map(|path| path.display().to_string())
        .collect();
    if paths.is_empty() {
        return None;
    }
    paths.sort();
    let mut args: Vec<&str> = vec!["worktree", "repair"];
    args.extend(paths.iter().map(String::as_str));
    let err = run(root, "git", &args).err()?;
    let quoted: Vec<String> = paths.iter().map(|p| crate::platform::quote(p)).collect();
    Some(format!(
        "spoolway: task worktrees may still point at the old checkout: {err:#}\n  run \
         this by hand in {}:\n    git worktree repair {}",
        root.display(),
        quoted.join(" "),
    ))
}

/// The advisory lock held while a clone's stamp and its home's record are
/// written, and while a reader that found the one without the other waits to
/// see whether a writer is between them. It sits in the common git directory,
/// beside the stamp it protects, because the home it would otherwise sit in
/// may not exist yet.
fn mint_lock_path(common: &Path) -> PathBuf {
    common.join(format!("{ID_FILE}.lock"))
}

/// [`read_binding`] for a home that [`bind_stamped`] found a stamp for.
///
/// A missing record is not yet an error: a first command that raced this one
/// may have written the stamp and not the record. Reading the stamp is not
/// atomic with it, so a miss waits on [`mint_lock_path`] — which the writer
/// holds across both files — and reads again, instead of reporting "no home
/// holds the id" about a home that is a few milliseconds from existing. A
/// `Peek` takes no lock, because taking one would write into `.git`.
fn read_binding_after_a_racing_mint(
    root: &Path,
    home: &Path,
    mode: Bind,
) -> Result<Option<Binding>> {
    let first = read_binding(home)?;
    if first.is_some() || mode == Bind::Peek {
        return Ok(first);
    }
    let Some(common) = common_git_dir(root)? else {
        return Ok(None);
    };
    let _lock = crate::lock::WorkspaceLock::acquire(&mint_lock_path(&common))?;
    read_binding(home)
}

/// Write back a lost `.git/spoolway-label`, from the one home whose own
/// `project.toml` records this clone's id. Does nothing when the label is
/// there, and when no such home exists — the refusal [`crate::mux::project_home`]
/// then gives names what is missing.
fn heal_label(root: &Path, id: &str) -> Result<()> {
    if !matches!(project_identity(root)?, Identity::Unlabelled { .. }) {
        return Ok(());
    }
    let (Some(label), Some(common)) = (recovered_label(id), common_git_dir(root)?) else {
        return Ok(());
    };
    crate::task::write_atomic(&common.join(LABEL_FILE), label)
}

/// The home under `~/.spoolway/` whose `project.toml` already names `root`
/// as its checkout, if any. The one way an unstamped checkout can be told
/// apart from one nothing has ever recorded at all (criteria 6 and 7):
/// without a stamp there is no id to look a home up by directly, so this
/// scans every home's own record for one instead.
fn home_recording(root: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(crate::mux::state_root()).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if let Ok(Some(binding)) = read_binding(&path)
            && binding.root == root
        {
            return Some(path);
        }
    }
    None
}

/// Every folder under `~/.spoolway/` whose `project.toml` can be read as a
/// project home, with the checkout paths it records: one for a repo-mode
/// home, one per `[[clones]]` entry for a home-mode workspace.
///
/// Folders that are not homes (`logs/`, `worktrees/`, `.dispatcher/`) have no
/// `project.toml` and are left out. So is a folder whose `project.toml` will
/// not parse as either shape, and a workspace with no clones: neither names a
/// checkout, so nothing can be said about whether it is gone. Sorted by path
/// so a report built from this reads the same on every run.
pub(crate) fn recorded_checkouts() -> Vec<(PathBuf, Vec<PathBuf>)> {
    let Ok(entries) = std::fs::read_dir(crate::mux::state_root()) else {
        return Vec::new();
    };
    let mut homes: Vec<(PathBuf, Vec<PathBuf>)> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter_map(|path| {
            let raw = std::fs::read_to_string(path.join(BINDING_FILE)).ok()?;
            let roots = if let Ok(binding) = toml::from_str::<Binding>(&raw) {
                vec![binding.root]
            } else {
                let workspace = toml::from_str::<WorkspaceToml>(&raw).ok()?;
                workspace.clones.into_iter().map(|c| c.root).collect()
            };
            (!roots.is_empty()).then_some((path, roots))
        })
        .collect();
    homes.sort();
    homes
}

/// A home-mode workspace's own `project.toml`: the clones that share its
/// `config/`, each found by its path rather than a stamp — see the
/// `home-mode-discovery` task and the plan's `#d-path-binding` drawing.
/// Written by a home-mode `spoolway init`, which creates one with
/// [`create_workspace`] or adds a clone to one with [`join_workspace`], and
/// rewritten in place by a join that takes over a gone checkout's entry,
/// which changes only that clone entry's own `root`. A move ([`move_clone`],
/// reached from `spoolway init`'s own menu through [`move_checkout`]) is the
/// one thing that takes an entry out, and puts it into another workspace.
///
/// Its `clones` field is what tells this shape apart from an ordinary
/// [`Binding`], which this same [`BINDING_FILE`] name holds for a repo-mode
/// home: a `Binding` has a single `root` and no `clones`, so trying to parse
/// one as a `WorkspaceToml` fails on the missing field, and vice versa —
/// `~/.spoolway/` can hold a mix of both kinds of home without either ever
/// being misread as the other. `id` is carried along on both reads and
/// writes even though nothing here ever consults it — the workspace's own
/// id, recorded for a person reading the file by eye (see `#d-path-binding`)
/// — so a takeover's own rewrite never silently drops it.
#[derive(Debug, Clone, Deserialize, Serialize)]
struct WorkspaceToml {
    id: String,
    clones: Vec<CloneEntry>,
}

/// One clone inside a [`WorkspaceToml`]: the checkout's own absolute path,
/// and the name of the `dispatchers/` subdirectory holding its queue,
/// archive and worktrees.
#[derive(Debug, Clone, Deserialize, Serialize)]
struct CloneEntry {
    root: PathBuf,
    dispatcher: String,
    /// `root`'s own [`root_commit`] as of the last time this entry was
    /// written — `None` for an entry a version before this field existed
    /// wrote, for a `root` with no commits yet, or for a shallow clone (see
    /// [`root_commit`]'s own doc comment). The one piece of this entry
    /// [`join_workspace`]'s takeover checks a gone entry against through
    /// [`commit_exists`] rather than only rewrites: `root` itself can be
    /// compared for existence and liveness, but once it is gone there is
    /// nothing left on disk to tell an unrelated repository taking over
    /// this dispatcher by mistake apart from the real clone moved — this is
    /// that fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_commit: Option<String>,
}

/// The workspace and dispatcher folder a checkout is registered under, if
/// any — home mode's whole discovery. `root` is matched exactly, so a
/// caller holding a worktree path rather than the checkout it belongs to
/// must resolve it to the main checkout first (`Repo::discover` does, by
/// aliasing `checkout` onto `root` the moment this answers `Some` — see its
/// own comment).
#[derive(Debug)]
pub(crate) struct WorkspaceClone {
    pub(crate) workspace: PathBuf,
    pub(crate) dispatcher: String,
}

impl WorkspaceClone {
    /// The workspace's `config/` — home mode's whole tracked setup, what
    /// [`crate::config::setup_dir_in`] answers for every checkout this
    /// names. The one place `workspace.join("config")` is built, so every
    /// caller reads it rather than rejoining it by hand.
    pub(crate) fn config_dir(&self) -> PathBuf {
        self.workspace.join("config")
    }

    /// `dispatchers/<dispatcher>/` — home mode's whole runtime state, what
    /// [`crate::mux::project_home`]/[`Repo::home`] answer for every checkout
    /// this names. The one place `workspace.join("dispatchers").join(…)` is
    /// built, so every caller reads it rather than rejoining it by hand.
    pub(crate) fn home_dir(&self) -> PathBuf {
        self.workspace.join("dispatchers").join(&self.dispatcher)
    }
}

/// [`all_workspaces`]'s own return shape, named only so clippy's
/// `type_complexity` lint stops flagging the function signature.
type Workspaces = (Vec<(PathBuf, WorkspaceToml)>, Vec<PathBuf>);

/// Every workspace's own `project.toml` under `~/.spoolway/`, read once and
/// shared by [`workspace_clone_lenient`] and [`stale_workspace_clones`]
/// rather than each scanning the directory on its own.
///
/// `~/.spoolway/` holds more than workspaces: a 0.6.0 repo-mode home (an
/// ordinary [`Binding`] — `id` and `root`, no `clones`), a legacy home with
/// no `project.toml` at all, and plain folders like `logs/` or
/// `.dispatcher/` that are no home at all. Those are told apart from a
/// workspace by shape, not merely by failing to parse: a folder is a
/// workspace if its `project.toml` carries a `clones` key, or if it sits
/// beside a `config/` or `dispatchers/` folder — what [`create_workspace`]
/// and [`join_workspace`] always write alongside one. Anything else is
/// skipped silently, exactly as before.
///
/// A folder that *does* look like a workspace, but whose `project.toml`
/// cannot be read or parsed, is reported back as `broken` rather than
/// stopping the scan — the `broken-workspace-skipped` task's whole point:
/// this used to `bail!` outright on the first such file, and [`bind`] asks
/// this before it even checks whether the checkout in hand is listed
/// anywhere, so one typo in one workspace's `project.toml` stopped every
/// command on the machine, repo-mode projects included, with an error
/// naming a file that had nothing to do with them. A caller that finds no
/// match for the checkout it cares about decides for itself whether a
/// broken file nearby is reason enough to refuse; one that finds its match
/// anyway, or was never looking for one in the first place, is never
/// stopped by it.
///
/// A `dispatcher` field that is not one plain name is not `broken`: the file
/// parsed, so it stays in the list, and [`workspace_clone_lenient`] refuses
/// exactly the checkouts that file lists. Refusing here instead stopped every
/// command on the machine, `init` in a brand-new repository included.
fn all_workspaces() -> Workspaces {
    let Ok(entries) = std::fs::read_dir(crate::mux::state_root()) else {
        return (Vec::new(), Vec::new());
    };
    let mut found = Vec::new();
    let mut broken = Vec::new();
    for path in entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
    {
        let record_path = path.join(BINDING_FILE);
        let looks_like_workspace =
            path.join("config").is_dir() || path.join("dispatchers").is_dir();
        let raw = match std::fs::read_to_string(&record_path) {
            Ok(raw) => raw,
            Err(_) if looks_like_workspace => {
                broken.push(record_path);
                continue;
            }
            Err(_) => continue,
        };
        let has_clones_key = toml::from_str::<toml::Value>(&raw)
            .ok()
            .and_then(|value| value.get("clones").cloned())
            .is_some();
        match toml::from_str::<WorkspaceToml>(&raw) {
            Ok(workspace) => {
                // A `dispatcher` field is joined straight onto the
                // workspace folder by `WorkspaceClone::home_dir` — never
                // checked when `spoolway init` writes it, because
                // every writer already mints or validates it, but nothing
                // has ever stopped a hand edit from putting a path
                // separator or a `..` there instead. Checked where a
                // checkout is bound, by `workspace_clone_lenient`, and
                // before `join_workspace` and `move_clone` write into a
                // file, through `refuse_bad_dispatcher`.
                found.push((path, workspace));
            }
            Err(_) if looks_like_workspace || has_clones_key => broken.push(record_path),
            Err(_) => continue,
        }
    }
    (found, broken)
}

/// The first entry of `workspace` whose `dispatcher` is not one plain name.
fn bad_dispatcher(workspace: &WorkspaceToml) -> Option<&CloneEntry> {
    workspace
        .clones
        .iter()
        .find(|clone| !crate::tracking::is_bare_filename(&clone.dispatcher))
}

/// The refusal for a workspace file whose entry names a `dispatcher` that is
/// not one plain name. A dispatcher is joined straight onto the workspace
/// folder, so nothing in such a file can be trusted: its own checkouts are
/// refused with this, and nothing may be joined or moved into it.
fn bad_dispatcher_error(record_path: &Path, bad: &CloneEntry) -> anyhow::Error {
    anyhow::anyhow!(
        "{} names dispatcher {:?} for {} — a dispatcher must be one plain name, with no path \
         separator and no `..`, since it is joined straight onto the workspace's own \
         folder\n  fix it by hand, keeping whichever of `dispatchers/*` actually holds that \
         clone's queue and worktrees",
        record_path.display(),
        bad.dispatcher,
        bad.root.display(),
    )
}

/// [`WorkspaceClone`] for `root`, if some *readable* workspace's
/// `project.toml` lists it, paired with the record path of every workspace
/// file [`all_workspaces`] could not read or parse — never a hard failure
/// on its own, since a checkout settled some other way (its own tracked
/// `.spoolway/`, or a match found here regardless) has no reason to care
/// that an unrelated workspace file is broken. The third element lists the
/// readable files skipped for a `dispatcher` that is not one plain name; a
/// file that lists `root` itself is refused instead, naming the value and the
/// entry.
///
/// Still a hard failure when `root` itself is listed more than once among the
/// readable workspaces — in one workspace's `clones`, or across several — or
/// when its entry names a dispatcher folder that another entry of the same
/// file names too. The first case is collected across every match rather than
/// stopping at the first, exactly because the bug it guards against is
/// picking one of several entries at random: `read_dir`'s order is
/// unspecified, so a silent `find_map` would bind to whichever the filesystem
/// happened to return first, differently from one run to the next.
///
/// [`bind`] and `doctor`'s own `registration_check` are the two callers
/// that need exactly this: a match if there is one, the broken list to note
/// and move past, and still a hard refusal on a genuine duplicate. Neither
/// is answering the one question [`workspace_clone_checked`] exists for —
/// whether `root` itself might be the checkout a broken file would have
/// named — because both already know better by the time they ask:
/// [`Repo::root`] settled that question before either of them runs.
pub(crate) fn workspace_clone_lenient(
    root: &Path,
) -> Result<(Option<WorkspaceClone>, Vec<PathBuf>, Vec<PathBuf>)> {
    let (workspaces, broken) = all_workspaces();
    let mut skipped = Vec::new();
    let mut matches: Vec<(PathBuf, WorkspaceClone)> = Vec::new();
    for (workspace, toml) in &workspaces {
        // A dispatcher that is not one plain name is joined straight onto
        // the workspace folder, so nothing in the file can be trusted. Its
        // own checkouts are refused, naming the entry. Every other
        // checkout skips the file and only notes it, so one hand edit does
        // not stop the machine.
        if let Some(bad) = bad_dispatcher(toml) {
            if toml.clones.iter().any(|clone| clone.root == root) {
                return Err(bad_dispatcher_error(&workspace.join(BINDING_FILE), bad));
            }
            skipped.push(workspace.join(BINDING_FILE));
            continue;
        }
        for clone in &toml.clones {
            if clone.root == root {
                // Two entries naming one dispatcher folder would share its
                // queue, archive and worktrees. Nothing writes that, but a
                // hand edit can, and `doctor` could not tell. Only the
                // checkouts of the file that holds it are refused.
                if let Some(other) = toml
                    .clones
                    .iter()
                    .find(|other| other.root != clone.root && other.dispatcher == clone.dispatcher)
                {
                    bail!(
                        "{} lists dispatcher {} for both {} and {}\n  every entry needs a \
                         folder of its own — change one by hand, keeping whichever \
                         `dispatchers/*` folder holds that checkout's queue and worktrees",
                        workspace.join(BINDING_FILE).display(),
                        clone.dispatcher,
                        clone.root.display(),
                        other.root.display(),
                    );
                }
                matches.push((
                    workspace.join(BINDING_FILE),
                    WorkspaceClone {
                        workspace: workspace.clone(),
                        dispatcher: clone.dispatcher.clone(),
                    },
                ));
            }
        }
    }
    if matches.len() > 1 {
        bail!(
            "{} is listed more than once:\n{}\n  only one entry may name a checkout — remove \
             every other one by hand, keeping whichever dispatcher folder is still in use",
            root.display(),
            matches
                .iter()
                .map(|(file, clone)| format!(
                    "  {} — dispatcher {}",
                    file.display(),
                    clone.dispatcher
                ))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    Ok((
        matches.into_iter().next().map(|(_, clone)| clone),
        broken,
        skipped,
    ))
}

/// [`workspace_clone_lenient`], refusing outright when `root` matches no
/// readable workspace *and* some workspace file nearby could not be read —
/// `root` might be exactly the checkout that file would have named, so
/// answering "not listed" here would be a guess, not a fact. Used where
/// that guess is exactly the bug being fixed: [`Repo::root`]'s own
/// last-resort scan, before it falls through to "no spoolway project found
/// … run `spoolway init`", and `init`'s own `Placement::choose`, before it
/// falls through to converting the clone it could not read about to repo
/// mode instead.
pub(crate) fn workspace_clone_checked(root: &Path) -> Result<Option<WorkspaceClone>> {
    let (found, broken, _) = workspace_clone_lenient(root)?;
    if found.is_none()
        && let Some(first) = broken.first()
    {
        bail!(
            "this checkout is in no workspace spoolway can read, and {} does not parse, so \
             spoolway cannot tell whether it lists this checkout\n  repair that file by hand, or \
             move the whole workspace folder {} out of {} if it is not needed — moving the \
             file alone leaves the folder reading as a workspace — then run this again",
            first.display(),
            first
                .parent()
                .map(shorten_home)
                .unwrap_or_else(|| first.display().to_string()),
            shorten_home(&crate::mux::state_root()),
        );
    }
    Ok(found)
}

/// [`workspace_clone_checked`], with a broken or duplicate workspace entry
/// elsewhere on the machine treated the same as not finding `root` at all —
/// the one call every setup and home accessor goes through to notice home
/// mode at all: [`crate::config::setup_dir_in`] for the tracked setup, and
/// [`crate::mux::project_home`] for the dispatcher folder, both of which run
/// on every command and have no way to surface an error about a workspace
/// that is not even the one in play. Neither has to: [`Repo::root`]'s own
/// last-resort scan, ahead of either on every ordinary command through
/// [`Repo::discover`], already refused on `root`'s behalf if a broken file
/// was the one explanation left for not finding it — by the time this runs,
/// a broken file nearby is never a reason to doubt the answer.
pub(crate) fn workspace_clone(root: &Path) -> Option<WorkspaceClone> {
    workspace_clone_checked(root).unwrap_or(None)
}

/// Every checkout `workspace`'s own `project.toml` lists, other than
/// `except` — the clones that share its `config/`, so `init --force` can
/// name them before rewriting a file every one of them reads. Best-effort
/// like [`workspace_clone`]: a workspace file that cannot be read or parsed
/// answers no siblings rather than turning a warning into a reason `init`
/// itself fails.
pub(crate) fn sibling_clones(workspace: &Path, except: &Path) -> Vec<PathBuf> {
    let record_path = workspace.join(BINDING_FILE);
    let Ok(raw) = std::fs::read_to_string(&record_path) else {
        return Vec::new();
    };
    let Ok(toml) = toml::from_str::<WorkspaceToml>(&raw) else {
        return Vec::new();
    };
    toml.clones
        .into_iter()
        .map(|clone| clone.root)
        .filter(|clone_root| clone_root != except)
        .collect()
}

/// A `spoolway init --workspace <name>` line for every workspace that
/// [`start`] would actually take a gone entry's queue over in — the hint
/// [`Repo::root`]'s own "no spoolway project found" appends when it has
/// one, for a checkout that moved or was deleted without being re-attached.
/// Mirrors [`join_workspace`]'s own takeover rule exactly, rather than
/// listing every gone entry on the machine regardless of whether running
/// the line would actually take it over: a workspace prints a line only
/// when exactly one of its entries is both gone and a match for `start`'s
/// own root commit, through [`commit_exists`] — the same test
/// [`join_workspace`] runs. A workspace with a gone entry from an unrelated
/// repository, with two or more gone entries of this one, or whose entry
/// recorded no root commit at all, prints nothing: naming the command
/// there would promise a takeover `join_workspace` would not actually make,
/// joining `start` as a new clone instead with its old queue left behind.
/// This is the only place any such entry is reported; nothing here removes
/// one.
///
/// `start` carrying no root commit of its own — no commits yet, or a
/// shallow clone — can never match anything, the same rule
/// [`join_workspace`] applies, so this returns no lines at all rather than
/// asking `all_workspaces` for nothing.
///
/// The `<name>` argument is shell-quoted — a workspace folder a person
/// named by hand can carry a space or another character a shell would
/// otherwise split on — and each line names the matched entry's own old
/// `root`, so a person staring at several stale lines at once can tell
/// which checkout each one is actually offering to take over.
///
/// Best-effort like [`workspace_clone`]: by the time this runs,
/// [`Repo::root`] has already let a broken workspace file's own error
/// through if there was one to report, so a failure here is some other
/// workspace's, worth degrading to "no hint" rather than replacing the
/// not-found error this only ever appends to.
fn stale_workspace_clones(start: &Path) -> Vec<String> {
    let Some(mine) = root_commit(start) else {
        return Vec::new();
    };
    all_workspaces()
        .0
        .into_iter()
        .filter_map(|(workspace, toml)| {
            let name = workspace
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| workspace.display().to_string());
            let mut matching = toml.clones.into_iter().filter(|clone| {
                !clone.root.exists()
                    && clone
                        .root_commit
                        .as_deref()
                        .is_some_and(|commit| commit == mine || commit_exists(start, commit))
            });
            match (matching.next(), matching.next()) {
                (Some(entry), None) => Some(format!(
                    "spoolway init --workspace {} — was {}",
                    crate::platform::quote(&name),
                    entry.root.display(),
                )),
                _ => None,
            }
        })
        .collect()
}

/// `bind`'s branch for a checkout carrying no stamp at all — acceptance
/// criteria 6 and 7 of `binding-record`.
fn bind_unstamped(root: &Path, mode: Bind) -> Result<PathBuf> {
    if let Some(home) = home_recording(root) {
        // The stamp was read as missing a moment ago. A command that raced
        // this one may have completed its whole mint since — stamp and record
        // both — and a record that names this checkout beside a stamp that
        // now exists is no criterion 6, it is the settled state. Read again
        // before refusing.
        if !matches!(read_stamp(root)?, Stamp::None) {
            return bind_as(root, mode);
        }
        // Criterion 6: some home already names this exact checkout, but the
        // checkout itself carries no id to confirm it with — the stamp was
        // deleted or never made it into this clone. Refused rather than
        // silently re-stamped: writing a fresh id here would leave that
        // home's record pointing at an id nothing on disk carries any more.
        //
        // The advice depends on what this clone is. A path that was deleted
        // and cloned again may hold the same repository or a different one,
        // and restoring the old id attaches this checkout to the old queue
        // either way. So the home's recorded root commit is checked first:
        // restoring is offered only when this clone has it, and when the
        // record has none — an older binary wrote it — the safe route comes
        // first and restoring is named as the one to take only when the person
        // knows it is the same repository.
        let record = home.join(BINDING_FILE);
        let stamp = common_git_dir(root)?
            .map(|dir| dir.join(ID_FILE).display().to_string())
            .unwrap_or_else(|| root.display().to_string());
        let recorded = read_binding(&home)
            .ok()
            .flatten()
            .and_then(|binding| binding.root_commit);
        // A clone with no root commit of its own — shallow, or no commits yet —
        // cannot be told apart from the repository the home was made for, the
        // same rule `join_workspace` applies, so it reads as "cannot tell"
        // rather than as a different repository.
        let same_repository = recorded.as_deref().and_then(|commit| {
            if root_commit(root).is_some_and(|mine| mine == commit) || commit_exists(root, commit) {
                Some(true)
            } else {
                root_commit(root).map(|_| false)
            }
        });
        let fresh = format!(
            "delete the project.toml entry and run `spoolway init` again to mint this \
             checkout a fresh id — the old queue stays in {}",
            home.display()
        );
        let advice = match same_repository {
            Some(true) => format!(
                "this clone holds the repository that home was made for, so restore the \
                 stamp from the id in that file by hand, or {fresh}"
            ),
            Some(false) => format!(
                "this clone is a different repository from the one that home was made for, \
                 so do not restore its stamp — that would attach the old queue to it. \
                 instead {fresh}"
            ),
            None => format!(
                "that home recorded no first commit, so this cannot tell whether this clone \
                 is the repository it was made for. {fresh}; restore the stamp from the id in \
                 that file by hand only if you know it is the same repository"
            ),
        };
        bail!(
            "{stamp} has no id, but {} already records this checkout\n  {advice}",
            record.display(),
        );
    }

    // Criterion 7: nothing records this checkout anywhere, and it carries
    // no stamp of its own — there is nothing to guess, so it binds itself,
    // the same mint `spoolway init` has always done, just no longer gated
    // on someone having run `init` first. Not for a `Peek`, which has only
    // the refusal `project_home` gives a checkout with no id.
    if mode == Bind::Peek {
        return crate::mux::project_home(root);
    }
    let Some(common) = common_git_dir(root)? else {
        return Err(no_checkout_error(root));
    };
    {
        // The stamp and the record are written under one lock, and the stamp
        // is read again once it is held. Without it, about one in five
        // parallel first commands on a fresh clone read the stamp the
        // first had just written, found no record beside it and failed with
        // "no home holds the id". With it, a command that loses the race
        // settles against what the winner wrote, whether it loses before
        // this point, at the check above, or here.
        let _lock = crate::lock::WorkspaceLock::acquire(&mint_lock_path(&common))?;
        if matches!(read_stamp(root)?, Stamp::None) {
            let Some((id, _minted)) = stamped_id(root)? else {
                return Err(no_checkout_error(root));
            };
            let home = crate::mux::project_home(root)?;
            write_binding(
                &home,
                &Binding {
                    id,
                    root: root.to_path_buf(),
                    root_commit: root_commit(root),
                    source: None,
                },
            )?;
            return Ok(home);
        }
    }
    // A command that raced this one stamped the clone first, so there is
    // nothing left to mint: settle against what it wrote.
    bind_as(root, mode)
}

/// Whether a worktree cut under `home` is genuinely in use right now — the
/// general signal [`move_clone`] refuses on, covering every
/// backend a lane can run under rather than one. A headless lane is not
/// the only way a worktree ends up live: the default herdr backend keeps a
/// pane's own shell running in one, and a `commands:` pipeline step spawns
/// a process there too, and neither writes the pid-per-lane record
/// [`crate::headless::lane_working_under`] alone reads. [`process_cwd_under`]
/// is the one check that answers for all three at once, on every platform —
/// any process with its own current directory somewhere under
/// `home/worktrees` is a live worktree by definition, whoever started it —
/// with the headless check kept alongside it regardless, since a lane
/// record answers even for a backend this build has no other way to ask
/// about.
///
/// Scoped to `home/worktrees` specifically, not `home` as a whole: a shell
/// merely `cd`'d into `queue/`, `archive/` or the home's own root is not a
/// worktree at all, and refusing a safe migration over it would be exactly
/// the over-broad refusal acceptance criterion 2 does not ask for.
fn any_worktree_in_use(home: &Path) -> bool {
    let worktrees = home.join("worktrees");
    process_cwd_under(&worktrees)
        || crate::headless::lane_working_under(&home.join(crate::headless::LANE_DIR), &worktrees)
}

/// Whether any currently running process has its own working directory
/// somewhere under `dir` — checked through `/proc`, which is what makes
/// this backend-agnostic: a process's cwd is set once, by whatever started
/// it, and the kernel keeps `/proc/<pid>/cwd` resolved to wherever that
/// directory is *now*, even after something else renamed it out from under
/// the process — exactly what [`move_clone`]'s own move does to a worktree
/// a lane is sitting in. `is_running` is checked too, not just that the
/// symlink resolves: `/proc/<pid>` briefly outlives a process that has
/// already exited on some kernels, and a directory this reads as "in use"
/// must mean a process that still is.
#[cfg(target_os = "linux")]
fn process_cwd_under(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if let Ok(cwd) = std::fs::read_link(entry.path().join("cwd"))
            && cwd.starts_with(dir)
            && crate::lock::is_running(pid)
        {
            return true;
        }
    }
    false
}

/// The same question as the Linux arm above, answered through `sysinfo`
/// instead of `/proc`: macOS has no file for this to read directly — it
/// takes a libproc call instead — and `sysinfo` already carries that behind
/// one call, refreshed for cwd alone rather than every metric it can report.
/// A process caught mid-exit is not a concern here
/// the way it is for the Linux `is_running` check: `sysinfo` only lists
/// processes it could actually query just now, so a stale entry for one
/// already gone does not linger the way a `/proc/<pid>` directory briefly
/// can.
#[cfg(not(target_os = "linux"))]
fn process_cwd_under(dir: &Path) -> bool {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    // 0.40 made `System::new` fallible. A host where it cannot initialise
    // answers like one where no process matches, rather than panicking.
    let Ok(mut system) = System::new() else {
        return false;
    };
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
    );
    system
        .processes()
        .values()
        .any(|process| process.cwd().is_some_and(|cwd| cwd.starts_with(dir)))
}

/// Overwrite `root`'s own stamp with `id`, whatever it already held —
/// [`read_or_mint`]'s idempotent read is exactly what this must not get,
/// bypassing it to set up the two-checkouts-sharing-an-id fixtures
/// [`bind`]'s own tests need, which no ordinary path ever writes on
/// purpose any more.
///
/// A label is minted the same way [`stamped_id`] would for a checkout
/// stamped for the very first time, when `root` does not already carry
/// one — needed for [`crate::mux::project_home`] to key off afterwards.
#[cfg(test)]
fn stamp_over(root: &Path, id: &str) -> Result<()> {
    let common = common_git_dir(root)?.with_context(|| {
        format!(
            "{} has no git repository behind it — spoolway keys a project's home off an id \
             stamped into its own `.git`.",
            root.display()
        )
    })?;
    crate::task::write_atomic(&common.join(ID_FILE), id)?;
    if peek(&common.join(LABEL_FILE), is_valid_label)?.is_none() {
        crate::task::write_atomic(
            &common.join(LABEL_FILE),
            sanitize_label(&crate::mux::project_label(root)),
        )?;
    }
    Ok(())
}

/// The advisory lock [`crate::lock::WorkspaceLock`] takes over `workspace`'s
/// `project.toml` read-modify-write — see that type's doc. Named off
/// `BINDING_FILE` itself and left inside `workspace`, not a folder of its
/// own, so it adds nothing for [`all_workspaces`] or any other walk of
/// `~/.spoolway/` to trip over.
fn workspace_lock_path(workspace: &Path) -> PathBuf {
    workspace.join(format!("{BINDING_FILE}.lock"))
}

/// Write `workspace`'s `project.toml` whole, in the same explained-header
/// style [`write_binding`] uses for a repo-mode home's own record. The one
/// place a workspace's own file is ever written by this binary: by `init`,
/// through [`create_workspace`], [`join_workspace`] and [`move_checkout`],
/// and by [`move_clone`]. Only a move takes an entry out; a stale one
/// nothing has taken over stays.
fn write_workspace(workspace: &Path, toml_value: &WorkspaceToml) -> Result<()> {
    let body = format!(
        "# The clones that read this workspace's config/, each found by its path.\n\
         # Nothing is stamped into any clone. `spoolway init` adds a clone here,\n\
         # and takes a gone clone's entry over when its root commit matches.\n\
         # root_commit is that clone's first commit, checked against a\n\
         # checkout taking a gone entry over so it refuses an unrelated\n\
         # repository — delete the line to skip that check for one entry.\n{}",
        toml::to_string_pretty(toml_value).context("serialising project.toml")?
    );
    let path = workspace.join(BINDING_FILE);
    crate::task::write_atomic(&path, body).with_context(|| format!("writing {}", path.display()))
}

/// One workspace as `init`'s workspace menu lists it: its folder name under
/// `~/.spoolway/`, the repository its clones belong to, and every root commit
/// its clone entries record.
pub(crate) struct WorkspaceSummary {
    pub(crate) name: String,
    /// The repository this workspace's clones belong to, as the menu row
    /// shows it for a workspace of another repository: the first listed
    /// clone's `origin` URL, or its path shortened under `$HOME` when it has
    /// none. `None` when the workspace lists no clones at all.
    pub(crate) repo_display: Option<String>,
    /// Every distinct root commit across the workspace's clone entries:
    /// each entry's recorded `root_commit`, or, for an entry written before
    /// that field existed, the commit read off its folder while it still
    /// exists. Every clone counts, not only the first: the first entry is
    /// often a checkout long since deleted, and a workspace whose first
    /// entry recorded nothing used to read as another repository even with
    /// a clone of this one listed right after it.
    root_commits: Vec<String>,
}

impl WorkspaceSummary {
    /// Whether this workspace holds a clone of the repository `root` is
    /// a checkout of, `mine` being `root`'s own [`root_commit`]. Same
    /// repository means the same root commit, nothing weaker: an `origin`
    /// URL is spelled differently over SSH and HTTPS and is missing on a
    /// local clone, so it was dropped as a signal. A recorded commit is also
    /// accepted when `root` merely holds it, through [`commit_exists`],
    /// because a repository with several root commits names whichever one
    /// its current branch reaches first. A checkout with no root commit — no
    /// commits yet, or a shallow clone — matches nothing.
    pub(crate) fn holds_repository_of(&self, root: &Path, mine: Option<&str>) -> bool {
        let Some(mine) = mine else { return false };
        self.root_commits
            .iter()
            .any(|commit| commit == mine || commit_exists(root, commit))
    }

    /// Whether `root` may move into this workspace: one holding its own
    /// repository, never another's. A checkout with no root commit has
    /// nothing to compare, so it may move only into a workspace that has no
    /// root commit recorded either — anything else could be an unrelated
    /// repository, and a move carries the checkout's queue with it.
    pub(crate) fn may_move_into(&self, root: &Path, mine: Option<&str>) -> bool {
        match mine {
            Some(_) => self.holds_repository_of(root, mine),
            None => self.root_commits.is_empty(),
        }
    }

    /// Whether `root` may join this workspace. Only a checkout that can be
    /// shown to belong to another repository is refused: a workspace
    /// recording no root commit is open to everyone, so one whose last
    /// checkout left (folder and setup kept) takes a checkout of its own
    /// repository back, and a checkout with no root commit of its own — no
    /// commits yet, or a shallow clone — has nothing to compare, so it is
    /// not guessed to be a stranger. [`Self::may_move_into`] is stricter
    /// because a move carries a queue along.
    pub(crate) fn may_join(&self, root: &Path, mine: Option<&str>) -> bool {
        self.root_commits.is_empty() || mine.is_none() || self.holds_repository_of(root, mine)
    }
}

/// Every workspace under `~/.spoolway/`, sorted by name so the menu reads
/// the same on every run — [`all_workspaces`] follows `read_dir`'s order,
/// which is whatever the filesystem happens to hand back.
///
/// Lists only workspaces whose `project.toml` parsed, so one that cannot be
/// read is absent from the menu rather than an error in it.
pub(crate) fn workspaces() -> Vec<WorkspaceSummary> {
    let mut found: Vec<WorkspaceSummary> = all_workspaces()
        .0
        .into_iter()
        .filter_map(|(path, toml)| {
            let name = path.file_name()?.to_string_lossy().into_owned();
            let repo_display = toml
                .clones
                .first()
                .map(|clone| match origin_url(&clone.root) {
                    Some(url) => url,
                    None => shorten_home(&clone.root),
                });
            let mut root_commits: Vec<String> = Vec::new();
            for clone in &toml.clones {
                let commit = clone.root_commit.clone().or_else(|| {
                    clone
                        .root
                        .exists()
                        .then(|| root_commit(&clone.root))
                        .flatten()
                });
                if let Some(commit) = commit
                    && !root_commits.contains(&commit)
                {
                    root_commits.push(commit);
                }
            }
            Some(WorkspaceSummary {
                name,
                repo_display,
                root_commits,
            })
        })
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// One workspace as `config path --json`'s own `workspaces` list carries it
/// — see the `config-path-places` task. Unlike [`WorkspaceSummary`], which
/// is `init`'s menu and only ever shows a workspace whose `project.toml`
/// parsed, this is the skill's whole map of `~/.spoolway/`, so a workspace
/// whose file could not be read still gets a row, with `error` naming why
/// rather than the row — or the rest of the command — disappearing.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct WorkspacePlace {
    pub(crate) name: String,
    pub(crate) config: PathBuf,
    pub(crate) clones: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
}

/// Every workspace under `~/.spoolway/`, readable or not, sorted by name —
/// [`workspaces`]'s own `project.toml`-must-parse twin for `config path`.
/// A workspace whose file parsed gets an ordinary row even when a
/// `dispatcher` in it is not one plain name; that is refused where its
/// checkouts are bound, not here.
pub(crate) fn workspace_places() -> Vec<WorkspacePlace> {
    let (found, broken) = all_workspaces();
    let mut places: Vec<WorkspacePlace> = found
        .into_iter()
        .filter_map(|(path, toml)| {
            let name = path.file_name()?.to_string_lossy().into_owned();
            Some(WorkspacePlace {
                config: path.join("config"),
                clones: toml.clones.len(),
                name,
                error: None,
            })
        })
        .collect();
    for record_path in broken {
        let Some(dir) = record_path.parent() else {
            continue;
        };
        let Some(name) = dir.file_name() else {
            continue;
        };
        places.push(WorkspacePlace {
            name: name.to_string_lossy().into_owned(),
            config: dir.join("config"),
            clones: 0,
            error: Some(format!(
                "{} does not read as a workspace's project.toml",
                record_path.display()
            )),
        });
    }
    places.sort_by(|a, b| a.name.cmp(&b.name));
    places
}

/// Start a new workspace for `root`: `~/.spoolway/<label>-<id>/` holding an
/// empty `config/`, `dispatchers/<name>/` for this clone, and a
/// `project.toml` listing it. `<label>` is `root`'s basename and `<id>` a
/// fresh one, the same shape a repo-mode home takes, so the two kinds of
/// folder sit side by side under `~/.spoolway/` without either needing a
/// prefix to tell them apart.
///
/// Nothing is written into `root` or its `.git`: the workspace's own
/// `project.toml` is the whole of the binding.
pub(crate) fn create_workspace(root: &Path) -> Result<WorkspaceClone> {
    require_utf8_root(root)?;
    require_git_repository(root)?;
    let (workspace, id, label) = new_workspace_folder(root)?;
    let clone = WorkspaceClone {
        workspace: workspace.clone(),
        dispatcher: label,
    };
    let home = clone.home_dir();
    std::fs::create_dir_all(&home).with_context(|| format!("creating {}", home.display()))?;
    // Written last, so a workspace is only ever found — by `all_workspaces`,
    // which reads nothing but this file — once its folders are all there.
    write_workspace(
        &workspace,
        &WorkspaceToml {
            id,
            clones: vec![CloneEntry {
                root: root.to_path_buf(),
                dispatcher: clone.dispatcher.clone(),
                root_commit: root_commit(root),
            }],
        },
    )?;
    Ok(clone)
}

/// A fresh `~/.spoolway/<label>-<id>/` with an empty `config/` and
/// `dispatchers/`, and no `project.toml` yet — the part of
/// [`create_workspace`] that [`move_checkout`] shares when a checkout moves
/// into a new workspace. Answers the folder, its id and `root`'s label.
fn new_workspace_folder(root: &Path) -> Result<(PathBuf, String, String)> {
    let state = crate::mux::state_root();
    std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    let label = sanitize_label(&crate::mux::project_label(root));
    // `create_dir`, not `create_dir_all`: it fails when the folder is
    // already there, so a fresh id that happens to name an existing folder —
    // or a second `init` racing this one to the same name — draws again
    // rather than both writing into one folder.
    let (workspace, id) = loop {
        let id = generate_id();
        let candidate = state.join(format!("{label}-{id}"));
        match std::fs::create_dir(&candidate) {
            Ok(()) => break (candidate, id),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err).with_context(|| format!("creating {}", candidate.display()));
            }
        }
    };
    for dir in [workspace.join("config"), workspace.join("dispatchers")] {
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    Ok((workspace, id, label))
}

/// Add `root` to the workspace named `name` under `~/.spoolway/`, with a
/// dispatcher folder of its own, and leave its `config/` exactly as it is —
/// every clone of a workspace reads the one setup.
///
/// The dispatcher folder takes `root`'s basename, with `-2`, `-3` and so on
/// added while that name is taken — by another clone entry, or by a folder
/// already under `dispatchers/` that a clone entry no longer names, whose
/// queue and worktrees must not be picked up by a clone they never belonged
/// to. A checkout the workspace already lists keeps its own entry.
///
/// One case takes over an entry instead of adding one: exactly one entry of
/// this repository, by root commit, whose folder no longer exists. Its
/// `root` is rewritten to this checkout, and this checkout carries on with
/// its queue, archive and worktrees — see the comment where it happens. The
/// second half of the answer is the `root` of the entry taken over, `None`
/// for any other join, so the caller can say which one happened.
pub(crate) fn join_workspace(root: &Path, name: &str) -> Result<(WorkspaceClone, Option<PathBuf>)> {
    require_utf8_root(root)?;
    require_git_repository(root)?;
    if !crate::tracking::is_bare_filename(name) {
        bail!("`{name}` is not a workspace name — it cannot carry a path separator or a `..`");
    }
    let workspace = crate::mux::state_root().join(name);
    let record_path = workspace.join(BINDING_FILE);
    // Checked before `WorkspaceLock::acquire`, which does not create the
    // lock file's parent — `workspace` itself — and so needs it there
    // already. Checking here also turns a typo'd `--workspace` name into a
    // plain "no workspace named …" rather than a failed lock write.
    if !record_path.is_file() {
        bail!(
            "no workspace named {name} exists under {}",
            crate::mux::state_root().display()
        );
    }
    // Held across the whole read-modify-write below, so a second join
    // racing this one on the same workspace waits rather than reading the
    // same `parsed.clones` this call is about to write back on top of —
    // see `WorkspaceLock`'s own doc for the lost-entry bug this closes.
    let _lock = crate::lock::WorkspaceLock::acquire(&workspace_lock_path(&workspace))?;
    let raw = std::fs::read_to_string(&record_path).with_context(|| {
        format!(
            "no workspace named {name} exists under {}",
            crate::mux::state_root().display()
        )
    })?;
    let mut parsed: WorkspaceToml = toml::from_str(&raw).with_context(|| {
        format!(
            "{} does not read as a workspace's project.toml",
            record_path.display()
        )
    })?;
    // Before anything is written, and before an entry is handed back: this
    // checkout would otherwise be listed in a file that then refuses every
    // command in it.
    if let Some(bad) = bad_dispatcher(&parsed) {
        return Err(bad_dispatcher_error(&record_path, bad));
    }
    if let Some(existing) = parsed.clones.iter().find(|clone| clone.root == root) {
        return Ok((
            WorkspaceClone {
                workspace,
                dispatcher: existing.dispatcher.clone(),
            },
            None,
        ));
    }
    // A workspace of another repository is refused the way a move into it is
    // (`check_move`): the join would hand this checkout a queue folder beside
    // that repository's and let it read that repository's setup. One that
    // lists nobody has no repository to compare against, so it stays open.
    if let Some(target) = workspaces().into_iter().find(|w| w.name == name)
        && !target.may_join(root, root_commit(root).as_deref())
    {
        bail!(
            "workspace {name} holds another repository, so this checkout cannot join it.\n  \
             pick a workspace of this repository, or start a new one with `--workspace new`."
        );
    }
    // `create_workspace` writes `config/` before `project.toml`, so a
    // workspace without one has lost it since — deleted by hand, or left by
    // an older failed run. Joining it would hand this clone a dispatcher
    // folder that reads no setup at all.
    let config = workspace.join("config");
    if !config.is_dir() {
        bail!(
            "workspace {name} has no setup: {} is missing — restore it, or start a new \
             workspace with `spoolway init --workspace new`",
            config.display()
        );
    }
    // A checkout of this repository whose folder is gone left its queue
    // behind under its own dispatcher folder. Exactly one such entry is
    // taken over without asking: this checkout is that clone moved or
    // re-cloned, and its tasks carry on. None means an ordinary join, and
    // two or more means there is no telling which one this checkout
    // replaces, so it joins as new rather than guessing. The root commit is
    // what makes it the same repository; a checkout with none — no commits
    // yet, or a shallow clone — never takes over, and neither does an entry
    // that recorded none.
    let mine = root_commit(root);
    if let Some(mine) = &mine {
        let mut gone = parsed.clones.iter_mut().filter(|clone| {
            !clone.root.exists()
                && clone
                    .root_commit
                    .as_deref()
                    .is_some_and(|commit| commit == mine || commit_exists(root, commit))
        });
        if let (Some(entry), None) = (gone.next(), gone.next()) {
            let old_root = std::mem::replace(&mut entry.root, root.to_path_buf());
            entry.root_commit = Some(mine.clone());
            let clone = WorkspaceClone {
                workspace: workspace.clone(),
                dispatcher: entry.dispatcher.clone(),
            };
            write_workspace(&workspace, &parsed)?;
            return Ok((clone, Some(old_root)));
        }
    }
    let base = sanitize_label(&crate::mux::project_label(root));
    let taken = |candidate: &str| {
        parsed
            .clones
            .iter()
            .any(|clone| clone.dispatcher == candidate)
            || (WorkspaceClone {
                workspace: workspace.clone(),
                dispatcher: candidate.to_string(),
            })
            .home_dir()
            .exists()
    };
    let dispatcher = std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base}-{n}")))
        .find(|candidate| !taken(candidate))
        .expect("an unbounded run of names always has a free one");
    let clone = WorkspaceClone {
        workspace: workspace.clone(),
        dispatcher: dispatcher.clone(),
    };
    let home = clone.home_dir();
    std::fs::create_dir_all(&home).with_context(|| format!("creating {}", home.display()))?;
    parsed.clones.push(CloneEntry {
        root: root.to_path_buf(),
        dispatcher,
        root_commit: mine,
    });
    // A failure here has already created `home` above — remove it rather
    // than leave a dispatcher folder no entry in `project.toml` ever claims,
    // which would otherwise just draw `<dispatcher>-2` on the retry.
    if let Err(err) = write_workspace(&workspace, &parsed) {
        let _ = std::fs::remove_dir_all(&home);
        return Err(err);
    }
    Ok((clone, None))
}

/// The ids of every task queued in `clone`'s dispatcher folder that holds a
/// worktree, sorted — what refuses a move through `spoolway init`.
///
/// A task holding a worktree records its path in `worktree_path`, and that
/// path sits under the dispatcher folder a move renames. Left as it is, the
/// task would run as borrowed from a path that no longer exists, and its
/// worktree and branch would be left behind; rewritten, it would still point
/// git at a worktree the dispatcher did not cut there. So the move waits
/// until the task is finished or unqueued instead. A queue file that does not
/// parse counts when its text carries a `worktree_path:` line, since a
/// refusal is cheaper than a stranded worktree.
pub(crate) fn tasks_holding_worktrees(clone: &WorkspaceClone) -> Result<Vec<String>> {
    let (tasks, problems) =
        crate::task::load_dir(&clone.home_dir().join(crate::config::QUEUE_DIR))?;
    let mut held: Vec<String> = tasks
        .iter()
        .filter(|task| task.front.worktree_path.is_some())
        .map(|task| task.id().to_string())
        .collect();
    for problem in problems {
        let raw = std::fs::read_to_string(&problem.path).unwrap_or_default();
        if raw.lines().any(|line| line.starts_with("worktree_path:"))
            && let Some(stem) = problem.path.file_stem()
        {
            held.push(stem.to_string_lossy().into_owned());
        }
    }
    held.sort();
    Ok(held)
}

/// What [`move_checkout`] did: where the checkout is listed now, and the
/// folder of the workspace the move left listing no checkout, if it did. That
/// folder is kept.
pub(crate) struct Moved {
    pub(crate) clone: WorkspaceClone,
    pub(crate) emptied: Option<PathBuf>,
}

/// Move `root` from the workspace that lists it into the workspace named
/// `to`, or into a new workspace when `to` is `None` — what picking another
/// workspace in `spoolway init`'s menu does.
///
/// Refused, with nothing written, in three cases. A task in this checkout's
/// queue holds a worktree (see [`tasks_holding_worktrees`]), and the refusal
/// names each one. `to` holds another repository (see
/// [`WorkspaceSummary::may_move_into`]), and nothing forces that. `to` has
/// lost its `config/`, which a moved checkout would then read no setup from.
///
/// The dispatcher folder keeps its name at `to` when it is free there, and
/// otherwise takes the first free `-2`, `-3` and so on: with no task holding
/// a worktree, nothing records the folder's path, so renaming it is safe.
/// The live-work checks and the folder rename are [`move_clone`]'s.
///
/// The workspace the move leaves with no clone listed is kept, and answered
/// in [`Moved::emptied`]. It may still hold queues, archives and the only
/// copy of a setup, so removing it is left to the person.
pub(crate) fn move_checkout(root: &Path, to: Option<&str>) -> Result<Moved> {
    let from = check_move(root, to)?;
    let (to_name, fresh) = match to {
        Some(to) => (to.to_string(), None),
        None => {
            let (workspace, id, _label) = new_workspace_folder(root)?;
            write_workspace(
                &workspace,
                &WorkspaceToml {
                    id,
                    clones: Vec::new(),
                },
            )?;
            let name = workspace
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            (name, Some(workspace))
        }
    };

    let to_workspace = crate::mux::state_root().join(&to_name);
    let listed: Vec<String> = std::fs::read_to_string(to_workspace.join(BINDING_FILE))
        .ok()
        .and_then(|raw| toml::from_str::<WorkspaceToml>(&raw).ok())
        .map(|toml| {
            toml.clones
                .into_iter()
                .map(|clone| clone.dispatcher)
                .collect()
        })
        .unwrap_or_default();
    let free = |candidate: &str| {
        !listed.iter().any(|name| name == candidate)
            && !to_workspace.join("dispatchers").join(candidate).exists()
    };
    let base = from.dispatcher.clone();
    let dispatcher = std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base}-{n}")))
        .find(|candidate| free(candidate))
        .expect("an unbounded run of names always has a free one");

    let clone = match move_clone(root, &to_name, Some(&dispatcher)) {
        Ok(clone) => clone,
        Err(err) => {
            // A new workspace made only to receive this checkout is taken
            // back out, so a refused move leaves no empty workspace behind.
            if let Some(workspace) = fresh {
                let _ = std::fs::remove_dir_all(workspace);
            }
            return Err(err);
        }
    };
    let emptied = left_empty(&from.workspace)?;
    Ok(Moved { clone, emptied })
}

/// Every refusal [`move_checkout`] makes before it writes anything, and the
/// workspace `root` moves out of. `spoolway init` calls this right after its
/// menu, before asking anything else, so a refused move costs nothing; the
/// move calls it again, since time has passed in between.
pub(crate) fn check_move(root: &Path, to: Option<&str>) -> Result<WorkspaceClone> {
    require_utf8_root(root)?;
    let from = workspace_clone_checked(root)?.ok_or_else(|| {
        anyhow::anyhow!(
            "{} is not in any workspace, so there is nothing to move",
            root.display()
        )
    })?;
    let held = tasks_holding_worktrees(&from)?;
    if !held.is_empty() {
        let (verb, noun, them) = if held.len() == 1 {
            ("holds", "a worktree", "it")
        } else {
            ("hold", "worktrees", "them")
        };
        bail!(
            "{} {verb} {noun} in this checkout.\n  finish or unqueue {them}, then run `spoolway \
             init` again.",
            and_list(&held),
        );
    }
    let Some(to) = to else { return Ok(from) };
    let Some(target) = workspaces().into_iter().find(|w| w.name == to) else {
        bail!(
            "no workspace named {to} exists under {}.\n  run `spoolway init` and pick one from \
             the menu.",
            shorten_home(&crate::mux::state_root())
        );
    };
    if !target.may_move_into(root, root_commit(root).as_deref()) {
        bail!(
            "workspace {to} holds another repository, so this checkout cannot move there.\n  \
             run `spoolway init` and pick a workspace of this repository, or create a new one."
        );
    }
    let record = crate::mux::state_root().join(to).join(BINDING_FILE);
    if let Some(parsed) = std::fs::read_to_string(&record)
        .ok()
        .and_then(|raw| toml::from_str::<WorkspaceToml>(&raw).ok())
        && let Some(bad) = bad_dispatcher(&parsed)
    {
        return Err(bad_dispatcher_error(&record, bad));
    }
    let config = crate::mux::state_root().join(to).join("config");
    if !config.is_dir() {
        bail!(
            "workspace {to} has no setup: {} is missing.\n  restore it, or run `spoolway init` \
             and pick another workspace.",
            config.display()
        );
    }
    Ok(from)
}

/// `items` as a sentence names them: `a`, `a and b`, `a, b and c`.
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Answer `workspace`'s folder when its `project.toml` lists no clone, and
/// delete nothing. The folder can hold more than the list says: the queue,
/// archive and worktrees of an entry someone removed by hand (spoolway's own
/// errors tell people to), and a customised `config/` that is the only copy
/// of a home-mode setup. Whether any of it is still needed is the person's
/// call, so the caller names the folder and says to remove it by hand. The
/// clone list is read under the workspace's own lock, so a join that landed
/// first keeps the workspace out of the answer.
fn left_empty(workspace: &Path) -> Result<Option<PathBuf>> {
    let _lock = crate::lock::WorkspaceLock::acquire(&workspace_lock_path(workspace))?;
    let record = workspace.join(BINDING_FILE);
    let raw = std::fs::read_to_string(&record)
        .with_context(|| format!("reading {}", record.display()))?;
    let parsed: WorkspaceToml = toml::from_str(&raw).with_context(|| {
        format!(
            "{} does not read as a workspace's project.toml",
            record.display()
        )
    })?;
    Ok(parsed.clones.is_empty().then(|| workspace.to_path_buf()))
}

/// Every workspace under `~/.spoolway/` that lists no checkout, for `doctor`
/// to name: spoolway never removes one, so these are what a person is left
/// to clean up by hand.
pub(crate) fn workspaces_listing_no_checkout() -> Vec<PathBuf> {
    let mut empty: Vec<PathBuf> = all_workspaces()
        .0
        .into_iter()
        .filter(|(_, toml)| toml.clones.is_empty())
        .map(|(path, _)| path)
        .collect();
    empty.sort();
    empty
}

/// Move `root`'s home-mode registration from the workspace it is listed in
/// now to `to`, carrying its dispatcher folder — queue, archive and
/// worktrees — along rather than leaving it behind. Reached from
/// `spoolway init`'s own menu, through [`move_checkout`].
///
/// The folder keeps its current name at `to` unless that name is already
/// taken there, in which case this refuses rather than silently drawing
/// `-2` the way [`join_workspace`] does for a fresh clone: a move carries
/// live work across workspaces, and renaming its folder out from under it
/// without being asked is exactly the kind of silent choice this exists to
/// avoid making for somebody. `dispatcher` names the folder explicitly
/// instead, and is required once the plain name collides.
///
/// Refuses, leaving both workspaces untouched, while
/// [`crate::lock::Lock::holder`] reports a live dispatcher over the clone's
/// current folder, or while [`any_worktree_in_use`] finds a live process
/// still working in one of its worktrees — moving the folder out from under
/// either pulls the ground out from under real, live work. An idle worktree
/// — one nothing is currently working in — moves along with the rest of the
/// folder and is repaired in place afterwards with `git worktree repair`, so
/// the main checkout's own `.git/worktrees` agrees with where it actually
/// ended up.
///
/// `to` is resolved the same way [`join_workspace`] resolves a workspace
/// name: a `project.toml` that does not parse as a [`WorkspaceToml`] — a
/// 0.6.0 repo-mode home among them, which has no `clones` key at all — is
/// refused rather than accepted as a destination.
pub(crate) fn move_clone(
    root: &Path,
    to: &str,
    dispatcher: Option<&str>,
) -> Result<WorkspaceClone> {
    require_utf8_root(root)?;
    if !crate::tracking::is_bare_filename(to) {
        bail!("`{to}` is not a workspace name — it cannot carry a path separator or a `..`");
    }
    if let Some(name) = dispatcher
        && !crate::tracking::is_bare_filename(name)
    {
        bail!("`{name}` is not a dispatcher name — it cannot carry a path separator or a `..`");
    }
    let from = workspace_clone_checked(root)?.ok_or_else(|| {
        anyhow::anyhow!(
            "{} is not listed in any workspace — there is nothing to move. run `spoolway init \
             --setup home` first.",
            root.display()
        )
    })?;
    let from_name = from
        .workspace
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if from_name == to {
        bail!("{} already uses workspace {to}", root.display());
    }
    let to_workspace = crate::mux::state_root().join(to);
    let to_record = to_workspace.join(BINDING_FILE);
    if !to_record.is_file() {
        bail!(
            "no workspace named {to} exists under {}\n  check `ls {}` for the name actually \
             there, or start a fresh workspace first with `spoolway init --setup home \
             --workspace new` from a checkout",
            crate::mux::state_root().display(),
            crate::mux::state_root().display(),
        );
    }

    // Checked before either lock is taken: a dispatcher running, or a live
    // process still working in one of the clone's own worktrees, means real
    // work is live there right now, and moving the folder out from under it
    // would pull the ground out from under it. An idle
    // worktree — nothing currently working in it — is not refused here: it
    // moves along with the rest of the folder below, and is repaired in
    // place afterwards.
    let from_home = from.home_dir();
    if let Some(pid) = crate::lock::Lock::holder(&from_home.join(crate::lock::LOCK_FILE))? {
        bail!(
            "{} cannot move while a dispatcher is running over it\n  dispatcher running   pid \
             {pid}\n  the clone stays in workspace {from_name}\n  run this again once the \
             dispatch finishes",
            root.display(),
        );
    }
    if any_worktree_in_use(&from_home) {
        bail!(
            "{} cannot move while a live process is working in one of its worktrees\n  the \
             clone stays in workspace {from_name}\n  run this again once that work has \
             finished",
            root.display(),
        );
    }

    // Both workspaces' `project.toml` are read, modified and written back as
    // one operation, so a join or another move racing this one on either
    // workspace must wait rather than read a `clones` list this call is
    // about to overwrite — the same race [`join_workspace`]'s own lock
    // closes, taken here over both files at once. Locked in a fixed order —
    // by path, lowest first — regardless of which is "from" and which is
    // "to", so a move racing its own reverse can never each hold one lock
    // and wait on the other.
    let (first, second) = if from.workspace < to_workspace {
        (&from.workspace, &to_workspace)
    } else {
        (&to_workspace, &from.workspace)
    };
    let _lock_first = crate::lock::WorkspaceLock::acquire(&workspace_lock_path(first))?;
    let _lock_second = crate::lock::WorkspaceLock::acquire(&workspace_lock_path(second))?;

    let from_record = from.workspace.join(BINDING_FILE);
    let from_raw = std::fs::read_to_string(&from_record).with_context(|| {
        format!(
            "no workspace named {from_name} exists under {}",
            crate::mux::state_root().display()
        )
    })?;
    let mut from_parsed: WorkspaceToml = toml::from_str(&from_raw).with_context(|| {
        format!(
            "{} does not read as a workspace's project.toml",
            from_record.display()
        )
    })?;
    let to_raw = std::fs::read_to_string(&to_record).with_context(|| {
        format!(
            "no workspace named {to} exists under {}",
            crate::mux::state_root().display()
        )
    })?;
    let mut to_parsed: WorkspaceToml = toml::from_str(&to_raw).with_context(|| {
        format!(
            "{to} is not a workspace spoolway can move a clone into — {} does not read as a \
             workspace's project.toml (a repo-mode home's own project.toml, for instance, has \
             no `clones` list)\n  only a workspace `spoolway init --setup home` has listed can \
             be a destination — check `ls {}` for the names actually there",
            to_record.display(),
            crate::mux::state_root().display(),
        )
    })?;

    if let Some(bad) = bad_dispatcher(&to_parsed) {
        return Err(bad_dispatcher_error(&to_record, bad));
    }

    let name = dispatcher.unwrap_or(&from.dispatcher);
    let taken = to_parsed
        .clones
        .iter()
        .any(|clone| clone.dispatcher == name)
        || (WorkspaceClone {
            workspace: to_workspace.clone(),
            dispatcher: name.to_string(),
        })
        .home_dir()
        .exists();
    if taken {
        bail!(
            "workspace {to} already has a dispatcher folder named {name} — pass --dispatcher \
             <name> to move this clone's folder in under a different name",
        );
    }

    let Some(index) = from_parsed
        .clones
        .iter()
        .position(|clone| clone.root == root)
    else {
        bail!(
            "{} is not listed in workspace {from_name} any more — another command must have \
             changed it; run `spoolway init --setup home` again to see where it stands now",
            root.display(),
        );
    };
    let mut entry = from_parsed.clones.remove(index);
    entry.dispatcher = name.to_string();

    let to_home = (WorkspaceClone {
        workspace: to_workspace.clone(),
        dispatcher: name.to_string(),
    })
    .home_dir();
    std::fs::create_dir_all(
        to_home
            .parent()
            .expect("dispatchers/ is always home_dir's parent"),
    )
    .with_context(|| format!("creating {}", to_home.display()))?;

    // Every worktree cut under the clone's own dispatcher folder, by its
    // current absolute path — read before the rename below, since
    // once `from_home` is renamed away, nothing can list what
    // used to be under it any more. With `dispatch.worktree_root` retired,
    // `worktrees/` under the clone's own folder is the only place a worktree
    // is ever cut — see `Repo::worktree_root` — so every one of them
    // moves with it. An idle worktree is not refused above — only a live
    // process working in one is — so there can be real ones here to carry
    // across and repair.
    let moved_worktrees: Vec<PathBuf> = std::fs::read_dir(from_home.join("worktrees"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();

    std::fs::rename(&from_home, &to_home)
        .with_context(|| format!("moving {} to {}", from_home.display(), to_home.display()))?;

    to_parsed.clones.push(entry);
    // Written destination first: once this succeeds, the clone is listed —
    // and its folder sits — at `to`, so writing the source second and
    // failing leaves it listed twice rather than not at all, a state
    // `workspace_clone_checked`'s own strict scan catches and reports rather
    // than silently resolving either way.
    if let Err(err) = write_workspace(&to_workspace, &to_parsed) {
        let _ = std::fs::rename(&to_home, &from_home);
        return Err(err);
    }
    write_workspace(&from.workspace, &from_parsed)?;
    // The rename above took the old folder away, and with it the home the
    // usage registry recorded for this checkout. Left behind, that entry
    // would sit beside the one the next command registers, and `eval
    // --project` would find two projects with one root.
    crate::usage::registry::forget_home(&from_home);

    // `repair`, unlike an ordinary `git` command, only fixes a worktree
    // whose new location it is actually told — run with no arguments from
    // `root` it repairs nothing a stale path cannot already resolve on its
    // own. Each moved worktree's own new absolute path, under `to_home`
    // rather than `from_home`, is what tells it: left unrepaired, the main
    // checkout's `.git/worktrees` still points at the path this rename just
    // carried away, and the next thing to touch that worktree — the
    // dispatcher cutting a fresh one for the same branch, most sharply —
    // finds git still convinced the branch is checked out somewhere that no
    // longer exists.
    if !moved_worktrees.is_empty() {
        let new_paths: Vec<String> = moved_worktrees
            .iter()
            .filter_map(|old| old.strip_prefix(&from_home).ok())
            .map(|rel| to_home.join(rel).display().to_string())
            .collect();
        let mut args: Vec<&str> = vec!["worktree", "repair"];
        args.extend(new_paths.iter().map(String::as_str));
        // Best-effort in outcome, not in visibility: a move that otherwise
        // succeeded must not fail over housekeeping a person can always
        // rerun by hand, but a failure here is a real thing to know about,
        // not a reason to pretend the worktrees are fine.
        if let Err(err) = run(root, "git", &args) {
            let quoted_paths: Vec<String> = new_paths
                .iter()
                .map(|path| crate::platform::quote(path))
                .collect();
            println!(
                "  worktree repair failed: {err:#}\n  run this by hand in {}:\n    git \
                 worktree repair {}",
                root.display(),
                quoted_paths.join(" "),
            );
        }
    }

    Ok(WorkspaceClone {
        workspace: to_workspace,
        dispatcher: name.to_string(),
    })
}

/// Read the value at `path` if it is there and valid — never minting,
/// unlike [`read_or_mint`]. `Ok(None)` for "nothing usable there", whether
/// that is because the file is missing or because its content fails
/// `valid`; only a real I/O error (not found is not one) is `Err`.
fn peek(path: &Path, valid: impl Fn(&str) -> bool) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            let trimmed = raw.trim();
            Ok(valid(trimmed).then(|| trimmed.to_string()))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// Whether `candidate` is a usable id: exactly [`ID_LEN`] lowercase
/// letters-and-digits — what every read of a checkout's own
/// `.git/spoolway-id` checks it against ([`stamped_id`]'s own mint-or-read,
/// [`project_identity`]'s lenient peek, and [`read_stamp`]'s own three-way
/// read), to tell a stamp some other id-minting run actually wrote apart
/// from one hand-edited or truncated into something
/// [`crate::mux::project_home`] could never safely build a path out of.
/// Not `pub(crate)`: every caller is inside this module.
fn is_valid_id(candidate: &str) -> bool {
    candidate.len() == ID_LEN
        && candidate
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Refuse a clone `root` that is not valid UTF-8, rather than let it reach
/// [`write_workspace`] at all. A `Path` on this platform can hold any byte
/// but `/` and NUL, but [`CloneEntry::root`] is a TOML string, so a path
/// outside that alphabet has no lossless way to be written back out —
/// writing it anyway with `from_utf8_lossy` would record a path that
/// differs from the real one at the very byte that made it invalid, so
/// [`workspace_clone`]'s exact-match lookup can never find that checkout
/// again. Called once by every writer of a `clones` entry —
/// [`create_workspace`], [`join_workspace`] and the checkout's own move —
/// rather than relying on `toml`'s own serialization failure to catch it,
/// which would name the error, not the path. `init` calls it first of all as
/// well, because a repo-mode binding records the same path as plain text, and
/// without that the run got as far as resolving the git directory through a
/// lossy copy of the path and failing with "No such file or directory".
pub(crate) fn require_utf8_root(root: &Path) -> Result<()> {
    if root.to_str().is_none() {
        bail!(
            "{} is not valid UTF-8 — a project's path is written into project.toml as \
             plain text, so a path with bytes that are not valid UTF-8 cannot be recorded \
             losslessly and would stop matching this checkout on every later command\n  rename \
             the checkout, or the directory it sits in, to a UTF-8-safe path first",
            root.display(),
        );
    }
    Ok(())
}

/// Refuse a `root` with no checkout behind it, in every mode: with no
/// git repository behind it, `common_git_dir` never resolves, and the
/// ancestor walk in [`Repo::root`] that `.spoolway/`'s discovery relies on to
/// stop somewhere has no git toplevel to bound it at either — a non-git
/// folder accepted into a workspace here would read "no spoolway project
/// found" from any subdirectory walked past the folder itself, exactly the
/// unbounded walk that check exists to prevent. Called by every write that
/// lists a checkout in a workspace — [`create_workspace`], [`join_workspace`]
/// and the checkout's own move — and by `init` itself before it does
/// anything, so a refusal leaves `.git` unstamped.
pub(crate) fn require_git_repository(root: &Path) -> Result<()> {
    if common_git_dir(root)?.is_none() {
        return Err(no_checkout_error(root));
    }
    Ok(())
}

/// The refusal for a `root` that [`common_git_dir`] found no checkout behind,
/// naming which of its two causes it is: a bare repository, which is a git
/// repository with no working tree and so nothing to stamp or list, or
/// nothing under git at all. `git init` is the fix for the second and would
/// do nothing for the first.
pub(crate) fn no_checkout_error(root: &Path) -> anyhow::Error {
    let bare = run(root, "git", &["rev-parse", "--is-bare-repository"])
        .is_ok_and(|out| out.trim() == "true");
    if bare {
        anyhow::anyhow!(
            "{} is a bare git repository — it has no working tree, so there is no checkout \
             here to set up\n  run `git worktree add <path>` or `git clone` it to a normal \
             checkout, and run `spoolway init` there",
            root.display()
        )
    } else {
        anyhow::anyhow!(
            "{} is not a git repository — spoolway keys a project's home off its git \
             repository, so it needs one\n  run `git init` here first, then `spoolway init` \
             again",
            root.display()
        )
    }
}

/// A label safe to `join` onto `state_root()` unchanged: one normal path
/// component, never a separator or `.`/`..` — the same rule
/// `crate::tracking::is_bare_filename` enforces on a hook name for the same
/// reason. A corrupted `spoolway-label`
/// holding something like `/tmp/victim` or `../../victim` must not be able
/// to walk `project_home`'s answer outside `~/.spoolway/` at all.
fn is_valid_label(candidate: &str) -> bool {
    crate::tracking::is_bare_filename(candidate)
}

/// Longest label this ever mints. A label becomes the front of a directory
/// name, `<label>-<id>`, and a filesystem refuses a name past 255 bytes; a
/// 252-character checkout name once failed `init` that way after the stamp
/// was already half written, and every later run failed the same way.
const MAX_LABEL_CHARS: usize = 64;

/// Longest label this ever mints, in bytes. The 255-byte limit counts bytes,
/// not characters, so 64 four-byte characters would still overflow. 248 leaves
/// room for `-` and the 6-character id.
const MAX_LABEL_BYTES: usize = 248;

/// Turn a checkout basename into a label [`is_valid_label`] accepts.
/// A name that already qualifies passes through unchanged unless it is blank
/// or over the length caps below, so this is a no-op for almost every caller.
///
/// A Unix basename can hold any byte but `/` and NUL, which is a wider
/// alphabet than a path component this project ever joins onto
/// `state_root()` unchecked is willing to trust — see [`is_valid_label`].
/// The two characters that actually turn up in practice, `/` and `\`, are
/// folded to `-`; anything still refused after that (a bare `.`/`..`, or an
/// empty string) falls back to a fixed name rather than being minted at
/// all, so [`read_or_mint`] is never handed a value its own `valid` rule
/// would refuse the moment it was written.
///
/// A name that is only whitespace falls back too. Left as it was, it was
/// trimmed to nothing when read back, and the project lost its id and landed
/// in a home shared with every other project named the same. A longer name
/// is cut to [`MAX_LABEL_CHARS`] characters and [`MAX_LABEL_BYTES`] bytes.
/// This only ever mints: a label already stamped into `.git` is read, never
/// run through here again.
fn sanitize_label(raw: &str) -> String {
    let folded: String = raw
        .chars()
        .map(|c| if c == '/' || c == '\\' { '-' } else { c })
        .collect();
    let mut cut = String::new();
    for c in folded.chars().take(MAX_LABEL_CHARS) {
        if cut.len() + c.len_utf8() > MAX_LABEL_BYTES {
            break;
        }
        cut.push(c);
    }
    if !cut.trim().is_empty() && is_valid_label(&cut) {
        cut
    } else {
        "project".to_string()
    }
}

/// A fresh id, drawn from [`crate::usage::fill_random`] rather than a bare
/// counter. Two processes racing to stamp one project for the first time at
/// once really does happen — see [`read_or_mint`] and
/// `concurrent_first_resolvers_agree_on_one_id` — but randomness is not
/// what settles that race; the atomic establishment in [`read_or_mint`] is.
/// What randomness buys instead: a predictable id would let one project's
/// `~/.spoolway/<label>-<id>/` be guessed from its label alone, which is one
/// presumption fewer to make about who else can read that directory.
fn generate_id() -> String {
    let mut bytes = [0u8; 4];
    crate::usage::fill_random(&mut bytes);
    let mut n = u32::from_le_bytes(bytes);
    let mut out = [0u8; ID_LEN];
    for slot in out.iter_mut().rev() {
        *slot = ID_ALPHABET[(n % 36) as usize];
        n /= 36;
    }
    // Every byte in `out` came from `ID_ALPHABET`, which is ASCII.
    String::from_utf8(out.to_vec()).expect("ID_ALPHABET is ASCII")
}

/// Read the value persisted at `path`, or atomically establish `mint()`'s
/// answer there if nothing usable is there yet.
///
/// Two processes resolving one project's identity for the first time at
/// once must agree on one answer, and a write interrupted partway (a crash,
/// a killed process) must never leave a partial file a later caller reads
/// back as though it were real. Both are the same fix: the mint is written
/// whole to a throwaway sibling file first, then [`std::fs::hard_link`]ed
/// onto `path`. A hard link either lands as the complete file it pointed at
/// or does not land at all, and fails with `AlreadyExists` rather than
/// clobbering a winner that landed first — so whichever caller's link
/// succeeds is the one true winner, and every other caller reads that
/// winner's answer back rather than minting a competing one of its own.
///
/// The `bool` says whether *this* call is the one that minted it (`true`) or
/// read back a value already there, from an earlier call in this process or
/// another one (`false`) — read straight off which branch below actually
/// ran, never inferred from a separate existence check with a race of its
/// own.
fn read_or_mint(
    path: &Path,
    valid: impl Fn(&str) -> bool,
    mint: impl FnOnce() -> String,
) -> Result<(String, bool)> {
    if let Ok(existing) = std::fs::read_to_string(path) {
        let trimmed = existing.trim();
        if valid(trimmed) {
            return Ok((trimmed.to_string(), false));
        }
    }
    let minted = mint();
    // `mint()` is trusted for the id (`generate_id` is valid by
    // construction) but not in general — a caller's own mint closure is
    // exactly what a label sanitizer like `sanitize_label` exists to keep
    // honest, and this is the backstop if one ever is not: writing a value
    // `valid` would refuse is worse than refusing to write at all, because
    // every later reader (`project_identity`, which only peeks) would fail
    // the same check and silently fall back as though nothing were stamped,
    // despite a file sitting right there claiming to be the stamp.
    if !valid(&minted) {
        bail!(
            "refusing to write {}: the value this would mint, {minted:?}, is not valid by its \
             own rule",
            path.display()
        );
    }
    // Unique to this call, not just to the value being minted: two threads
    // of one process racing to mint the *same* deterministic label (as two
    // callers stamping one project concurrently do) would otherwise both
    // compute the identical temp name from pid + content and stomp on each
    // other's half-written file before either reaches the hard link below.
    let mut nonce = [0u8; 8];
    crate::usage::fill_random(&mut nonce);
    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        u64::from_le_bytes(nonce)
    ));
    std::fs::write(&tmp, &minted).with_context(|| format!("writing {}", tmp.display()))?;
    let linked = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok((minted, true)),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            let trimmed = existing.trim();
            if valid(trimmed) {
                Ok((trimmed.to_string(), false))
            } else {
                bail!(
                    "{} exists but does not hold a usable value: {trimmed:?}",
                    path.display()
                );
            }
        }
        Err(err) => Err(err).with_context(|| format!("linking {} into place", path.display())),
    }
}

/// The git directory a lane needs write access to for `git add`/`git commit`
/// to work in the checkout at `worktree`.
///
/// `--git-common-dir`, not the plainer `--git-dir`: in a linked worktree
/// `--git-dir` names that worktree's own `<repo>/.git/worktrees/<name>`, but
/// new blob/tree/commit objects and the branch ref itself are read and
/// written in the *common* dir, `<repo>/.git` — proven against a real
/// checkout by making each half read-only in turn: `chmod a-w
/// <repo>/.git/objects` fails `git add` there with `insufficient permission
/// for adding an object to repository database`, and `chmod a-w
/// <repo>/.git/refs` fails the following `git commit` with `cannot lock ref
/// 'HEAD'`. A grant of `--git-dir` alone would leave both writes refused.
/// `--git-common-dir` answers the directory that holds both. It does not
/// cover the worktree's own index: codex's sandbox keeps
/// `<repo>/.git/worktrees/<name>` read-only although it nests inside this
/// directory, so a lane is granted [`worktree_git_dir`] as well.
///
/// For a borrowed checkout — one a lane's workspace was pointed at rather
/// than one `cut_worktree` made — `worktree` is the main checkout or a
/// linked worktree cut by something else, and either way `--git-common-dir`
/// still answers that repo's one shared `.git`, never a `worktrees/<name>`
/// path assembled for a name that may not exist.
pub fn git_dir(worktree: &Path) -> Result<PathBuf> {
    let out = run(
        worktree,
        "git",
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .with_context(|| format!("resolving the git directory for {}", worktree.display()))?;
    Ok(git_path(&out))
}

/// The git directory `worktree` itself owns: `<repo>/.git/worktrees/<name>`
/// for a linked worktree, where its `index` and `index.lock` live, and the
/// repo's own `.git` for a main checkout or a borrowed one.
///
/// [`git_dir`] cannot answer this. codex's `workspace-write` sandbox made
/// `<repo>/.git/worktrees/<name>` read-only even with the shared `.git` it
/// nests inside granted, so `git add` failed creating `index.lock` there. A
/// lane is granted this directory as well. Outside a linked worktree it is
/// the same path as [`git_dir`]'s, so the grant repeats one directory rather
/// than naming an empty or missing one.
pub fn worktree_git_dir(worktree: &Path) -> Result<PathBuf> {
    let out = run(
        worktree,
        "git",
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    )
    .with_context(|| {
        format!(
            "resolving the worktree's own git directory for {}",
            worktree.display()
        )
    })?;
    Ok(git_path(&out))
}

/// The checkout `start` itself sits in, and whether it is borrowed — the
/// linked worktree when `start` is inside one that carries its own
/// `.spoolway/`, `root` otherwise.
///
/// `start` is inside a linked worktree exactly when it is not inside `main`
/// (`main_checkout`'s answer for it): a linked worktree is a sibling of the
/// main checkout on disk, never a descendant of it, so `start` failing to
/// sit under `main` is what tells the two apart, no second `git rev-parse`
/// needed. In that case the worktree's own top is the nearest ancestor of
/// `start` carrying a `.git` — a file there, pointing back at the main
/// checkout's git dir, where the main checkout's own `.git` is a directory.
///
/// A worktree on a branch with no `.spoolway/` has no setup of its own to
/// read, and `root` has one. The answer is then `root` with `true`, so
/// every command reads the main checkout's setup and says so, rather than
/// finding nothing where the worktree's setup would be.
///
/// Every other case is the main checkout itself, so `root` already names it.
fn checkout_of(start: &Path, root: &Path, main: Option<&Path>) -> (PathBuf, bool) {
    match main {
        Some(main) if !start.starts_with(main) => {
            let worktree = start.ancestors().find(|dir| dir.join(".git").exists());
            match worktree {
                Some(dir) if crate::config::tracked_setup_dir_in(dir).is_dir() => {
                    (dir.to_path_buf(), false)
                }
                Some(_) => (root.to_path_buf(), true),
                None => (root.to_path_buf(), false),
            }
        }
        _ => (root.to_path_buf(), false),
    }
}

/// [`checkout_of`], aliased onto `root` in home mode.
///
/// A branch-local `.spoolway/` is the whole reason [`checkout_of`] answers a
/// linked worktree's own path rather than `root`'s — a lane reads the
/// tracked setup its own branch actually carries, unless the main checkout
/// has none, when [`follow_dispatcher`] points it at the dispatcher's. A
/// workspace's `config/`
/// has no such thing: it is never tracked, never on any branch, and shared
/// identically by every clone and every worktree of this one, so there is
/// nothing branch-local left to read `checkout` for. Aliasing it here,
/// rather than teaching every `repo.checkout`-based accessor to make this
/// same check on every call, is what lets a lane's own worktree resolve the
/// workspace's prompts and pipelines exactly as `root` does — see
/// [`workspace_clone`]'s own doc for why `root`, not `start` or the
/// worktree path `checkout_of` might otherwise answer, is what a clone
/// entry's own `root` is matched against.
///
/// `pub(crate)` so the OVERRIDES tab's promote decides a checkout's write
/// as a command run in that checkout would.
pub(crate) fn checkout_for(start: &Path, root: &Path, main: Option<&Path>) -> (PathBuf, bool) {
    if workspace_clone(root).is_some() {
        return (root.to_path_buf(), false);
    }
    checkout_of(start, root, main)
}

/// The folder that supplies `config.toml` and the pipelines: `root`, except
/// where `checkout`, a linked worktree, holds the only setup there is. That
/// is a command run in a worktree that carries its own `.spoolway/` while
/// `root`, the main checkout, has none and no workspace lists it. Reading
/// that setup whole keeps the config, the pipelines, the prompts, the hooks
/// and the jobs from three different places.
///
/// A lane is no exception: its `checkout` is already the folder its
/// dispatcher reads ([`follow_dispatcher`]), `root` unless the dispatcher
/// found the setup in a linked worktree, and then that worktree. Every project
/// whose main checkout has a setup keeps reading `root`, for the dispatcher
/// and a lane alike: neither may follow a branch, or two branches would
/// disagree about where a task goes next.
///
/// A main checkout's `source` folder is not a setup of its own here
/// ([`crate::config::own_setup_dir_in`]): a worktree that carries one still
/// wins over it, and every other command reads `root`, whose
/// [`crate::config::setup_dir_in`] answers with the source.
pub(crate) fn setup_source(root: &Path, checkout: &Path) -> PathBuf {
    if checkout == root
        || crate::config::own_setup_dir_in(root).is_dir()
        || !crate::config::tracked_setup_dir_in(checkout).is_dir()
    {
        return root.to_path_buf();
    }
    checkout.to_path_buf()
}

/// The folder the dispatcher of project home `home` reads its setup from,
/// when it is one a lane can read: it still holds a `.spoolway/`.
fn dispatcher_folder(home: &Path) -> Option<PathBuf> {
    crate::pipeline_snapshot::live_setup_folder(home)
        .filter(|folder| crate::config::tracked_setup_dir_in(folder).is_dir())
}

/// Whether `start` is in a lane of the dispatcher running in `main`'s project,
/// and that dispatcher reads a setup this command can find.
///
/// Answered from where the command started, as [`Repo::in_lane_worktree`] is,
/// so a person's own linked worktree is never a lane: it sits outside the
/// project home's worktree folder, and reads its own setup.
fn lane_of_dispatcher(start: &Path, main: &Path) -> bool {
    crate::mux::project_home(main)
        .ok()
        .filter(|home| started_in_lane(start, home))
        .is_some_and(|home| dispatcher_folder(&home).is_some())
}

/// A lane's `checkout`, when its project's main checkout has no setup of its
/// own: the folder its dispatcher reads, and borrowed. `lane_home` is the
/// project home when the command started in a lane, `None` for any other.
///
/// Without it a lane read whichever `.spoolway/` its own worktree carried,
/// and a worktree cut from a base without one had nothing to read. Both
/// differ from the setup the dispatcher runs on while the project's setup is
/// a `source` folder, or the only copy sits in the worktree the dispatcher
/// was started in. A lane whose dispatcher has recorded nothing readable
/// borrows `root`, which answers with the `source` folder when there is one.
/// A project whose main checkout has a setup is left exactly as it was.
fn follow_dispatcher(
    checkout: (PathBuf, bool),
    root: &Path,
    lane_home: Option<&Path>,
) -> (PathBuf, bool) {
    let Some(home) = lane_home else {
        return checkout;
    };
    if crate::config::own_setup_dir_in(root).is_dir() {
        return checkout;
    }
    (
        dispatcher_folder(home).unwrap_or_else(|| root.to_path_buf()),
        true,
    )
}

/// Refuse `spoolway init` started in a lane's worktree of the project whose
/// main checkout is `project`: it would write the project's setup into the
/// lane's worktree and record that worktree as the project's `source`, which
/// is gone once the lane ends.
///
/// A project with no home yet has no lane, so a project that cannot be read
/// without writing is let through, and `init` goes on to the checks of its
/// own.
///
/// Narrow on purpose: `init` in a lane of a project whose main checkout has a
/// setup still acts on the main checkout, as it always did, so there is no
/// entry in [`crate::commands::LANE_REFUSALS`] for the command as a whole.
pub(crate) fn refuse_init_in_lane(start: &Path, project: &Path) -> Result<()> {
    let in_lane = bind_as(project, Bind::Peek).is_ok_and(|home| started_in_lane(start, &home));
    if in_lane {
        bail!(
            "the setup `spoolway init` writes is the project's, not this worktree's.\n  a lane \
             does not change the project's setup. write the change you wanted into your \
             report, and a person will make the change."
        );
    }
    Ok(())
}

/// What [`change_source`] refuses a lane with. A type of its own, so the
/// command can tell this refusal from any other and write it to the problem
/// log, which needs a `Repo` that `change_source` does not have.
#[derive(Debug)]
pub(crate) struct SourceRefusedInLane;

impl SourceRefusedInLane {
    /// Why it is refused, as the problem log's line names it.
    pub(crate) const WHY: &'static str = "the source is the project's setup, not this worktree's";
}

impl std::fmt::Display for SourceRefusedInLane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}.\n  a lane does not change the project's setup. write the change you wanted \
             into your report, and a person will make the change.",
            Self::WHY
        )
    }
}

impl std::error::Error for SourceRefusedInLane {}

/// Whether `start` sits under the worktree folder of the project home `home`.
fn started_in_lane(start: &Path, home: &Path) -> bool {
    crate::platform::is_within(start, &home.join(crate::mux::WORKTREES_DIR))
}

/// `gh`'s program name. Overridable so a local end-to-end suite — which has
/// no forge to talk to — can point this at a stub and still drive everything
/// around it for real.
pub(crate) fn gh_program() -> String {
    std::env::var("SPOOLWAY_GH").unwrap_or_else(|_| "gh".to_string())
}

/// Whether an archived `done` task left nothing a pull request could carry:
/// its recorded patch has no files, or it never set up a checkout, which
/// leaves no patch at all (`teardown` measures only a task with a
/// `base_commit` and a worktree).
fn nothing_to_hand_over(task: &Task) -> bool {
    task.front
        .patch
        .as_ref()
        .is_some_and(|patch| patch.files == 0)
        || task.front.run.is_none()
}

/// What the pull requests listed for one head branch add up to.
#[derive(Clone, Debug)]
struct PullRequestFacts {
    /// Whether any pull request, in any state, was listed.
    any: bool,
    /// The base of the merged pull request, when one merged and none is still
    /// open. An open one wins: the branch is being stacked on, not landed.
    merged_into: Option<String>,
}

/// The answers [`Repo::pull_request_facts`] keeps, by [`Repo::asked_key`],
/// with the moment each was given.
type Asked = std::collections::HashMap<String, (Option<PullRequestFacts>, std::time::Instant)>;

/// How long [`Repo::pull_request_facts`] serves an answer that is not final.
const PULL_REQUEST_KEPT_FOR: std::time::Duration = std::time::Duration::from_secs(60);

/// How long [`Repo::forget_answer_for_deleted_branch`] trusts having seen a
/// branch on `origin`, or having failed to ask. It is short: a merge can
/// delete the branch any moment, and only the three asks of one step launch,
/// a moment apart, are to share one round trip.
const ORIGIN_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// When `origin` was last asked about each branch of [`Repo::asked_key`] and
/// either had it or did not answer. A branch it answered is gone is not kept:
/// its answer is dropped instead.
fn origin_recently_asked()
-> &'static std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>> {
    static RECENT: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    > = std::sync::OnceLock::new();
    RECENT.get_or_init(Default::default)
}

fn asked_pull_requests() -> &'static std::sync::Mutex<Asked> {
    static ASKED: std::sync::OnceLock<std::sync::Mutex<Asked>> = std::sync::OnceLock::new();
    ASKED.get_or_init(Default::default)
}

impl PullRequestFacts {
    fn from_list(list: &[serde_json::Value]) -> Self {
        let state = |pr: &serde_json::Value| pr["state"].as_str().map(str::to_ascii_uppercase);
        let open = list.iter().any(|pr| state(pr).as_deref() == Some("OPEN"));
        let merged_into = list
            .iter()
            .filter(|pr| state(pr).as_deref() == Some("MERGED"))
            .find_map(|pr| pr["baseRefName"].as_str().map(str::to_string))
            .filter(|_| !open);
        Self {
            any: !list.is_empty(),
            merged_into,
        }
    }
}

/// What `gh pr list --head <branch> --state all` printed, as JSON bytes with
/// `number`, `state` and `baseRefName` for each pull request, whatever
/// state it is in. Asked by name rather than by ref, since a deleted branch
/// still names the pull request GitHub opened for it.
///
/// `Ok(None)` when `gh` ran and refused, `Err` when it could not be run at
/// all. The one lookup behind `spoolway stack`'s question of what became of a
/// branch and [`Repo::dependency_start`]'s of whether it ever had a pull
/// request.
pub(crate) fn head_pull_requests(gh: &str, dir: &Path, branch: &str) -> Result<Option<Vec<u8>>> {
    let list = Command::new(gh)
        .args([
            "pr",
            "list",
            "--head",
            branch,
            "--state",
            "all",
            "--json",
            "number,state,baseRefName",
        ])
        .current_dir(dir)
        .output()
        .with_context(|| format!("running `{gh} pr list --head {branch}`"))?;
    Ok(list.status.success().then_some(list.stdout))
}

/// The branch checked out in `dir`.
///
/// This is asked of a worktree, not only of the main checkout: a task is based
/// on the branch of the checkout it was queued in, which is how several plans
/// stay independent while sharing one queue and one dispatcher.
///
/// `branch --show-current` rather than `rev-parse --abbrev-ref HEAD`: it
/// answers correctly on a repo with no commits yet, and returns empty on a
/// detached HEAD instead of the literal string "HEAD".
pub fn branch_at(dir: &Path) -> Result<String> {
    current_branch_at(dir)?.with_context(|| {
        format!(
            "{} is not on a branch (detached HEAD). work is based on the branch of the \
             checkout it is queued in, so check one out first.",
            dir.display()
        )
    })
}

/// The branch `dir` has out, `None` on a detached HEAD, and an error when git
/// cannot say. A caller that treats a detached HEAD as its own case reads
/// this, so a git that failed to run is not reported as one.
pub(crate) fn current_branch_at(dir: &Path) -> Result<Option<String>> {
    let branch = run(dir, "git", &["branch", "--show-current"])?;
    let branch = branch.trim();
    Ok((!branch.is_empty()).then(|| branch.to_string()))
}

/// `~/.spoolway/` in the spelling `Repo::root`'s canonicalized `start`
/// compares against — resolved when it exists, as given when it does not,
/// since then no ancestor can equal it either way.
fn global_state_root() -> PathBuf {
    let dir = crate::mux::state_root();
    dir.canonical().unwrap_or(dir)
}

/// The branch `dir` has out, for an error message only: `branch_at` refuses
/// a detached HEAD with advice of its own, and the message this feeds wants
/// to name what is checked out rather than stop on it.
pub(crate) fn branch_or_detached(dir: &Path) -> String {
    match run(dir, "git", &["branch", "--show-current"]) {
        Ok(branch) if !branch.trim().is_empty() => branch.trim().to_string(),
        _ => "(detached HEAD)".to_string(),
    }
}

/// Whether `dir` has a local branch called `name`.
fn has_local_branch(dir: &Path, name: &str) -> bool {
    run(
        dir,
        "git",
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{name}"),
        ],
    )
    .is_ok()
}

/// `dir`'s default branch, without switching it off whatever is checked out:
/// `origin`'s own recorded `HEAD` when there is one — set by an ordinary
/// `git clone`, and by nothing this binary writes — then the branch
/// `init.defaultBranch` names, if it exists locally, then whichever of
/// `main`/`master` does. `None` when none of the three answers, which
/// [`default_branch_tracking_spoolway`] then covers by looking at every local
/// branch instead.
fn default_branch(dir: &Path) -> Option<String> {
    if let Ok(out) = run(
        dir,
        "git",
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    ) && let Some(branch) = out.trim().strip_prefix("origin/")
    {
        return Some(branch.to_string());
    }
    let configured = run(dir, "git", &["config", "--get", "init.defaultBranch"])
        .ok()
        .map(|out| out.trim().to_string())
        .filter(|name| !name.is_empty() && has_local_branch(dir, name));
    configured.or_else(|| {
        ["main", "master"]
            .into_iter()
            .find(|candidate| has_local_branch(dir, candidate))
            .map(str::to_string)
    })
}

/// Whether `branch`'s own tree holds a `.spoolway/` — asked with
/// `git cat-file`, so a checkout sitting on another branch never has to
/// switch onto it to find out.
fn branch_tracks_spoolway(dir: &Path, branch: &str) -> bool {
    run(
        dir,
        "git",
        &[
            "cat-file",
            "-e",
            &format!("{branch}:{}", crate::config::STATE_DIR),
        ],
    )
    .is_ok()
}

/// The branch that makes a home-mode setup in `dir` wrong, if any: the
/// default branch when it tracks `.spoolway/`, found by
/// [`default_branch`]. When no default branch can be named at all — a repo
/// whose trunk is called something else and has no `origin/HEAD` — the
/// first local branch that tracks `.spoolway/` instead, since refusing on a
/// branch that might not be the default is better than accepting a setup
/// that breaks the moment the real one is checked out.
/// `require_git_repository` has already refused anything with no git
/// repository behind it by the time [`Placement::choose_any`] calls this, so
/// `dir` always resolves a toplevel here.
///
/// Acceptance criterion: a repo-mode project's `.spoolway/` only has to be
/// *tracked* on the default branch to make a home-mode setup here wrong,
/// not checked out on it right now — a checkout on an orphan or feature
/// branch, with no `.spoolway/` of its own, used to pass the ordinary
/// [`crate::config::tracked_setup_dir_in`] check and accept `--setup home`,
/// breaking every command the moment the default branch came back.
///
/// Answers the branch and whether it is the default: `false` means no
/// default could be named and this is the first local branch found tracking
/// `.spoolway/`, which may be a stale branch rather than the project's trunk.
pub(crate) fn default_branch_tracking_spoolway(dir: &Path) -> Option<(String, bool)> {
    if let Some(branch) = default_branch(dir) {
        return branch_tracks_spoolway(dir, &branch).then_some((branch, true));
    }
    run(
        dir,
        "git",
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )
    .ok()?
    .lines()
    .map(str::trim)
    .find(|branch| !branch.is_empty() && branch_tracks_spoolway(dir, branch))
    .map(|branch| (branch.to_string(), false))
}

/// The ids of the tasks still queued in the repo-mode home `root` was stamped
/// into, sorted — what a switch to home mode would leave behind, because the
/// workspace it creates starts an empty queue of its own.
///
/// Only a checkout carrying its own stamp has such a home. One without a
/// stamp would resolve to a home named after its basename, which may belong
/// to another repository altogether, so it answers nothing. A queue file that
/// does not parse counts under its file name: a refusal over a task that
/// might be one is cheaper than leaving it behind unseen.
pub(crate) fn repo_mode_queued_tasks(root: &Path) -> Result<Vec<String>> {
    let (label, id) = match project_identity(root)? {
        Identity::Stamped { label, id } => (label, id),
        Identity::Unlabelled { id } => match recovered_label(&id) {
            Some(label) => (label, id),
            None => return Ok(Vec::new()),
        },
        Identity::NoRepository | Identity::Unstamped => return Ok(Vec::new()),
    };
    let queue = crate::mux::home_of(&label, &id).join(crate::config::QUEUE_DIR);
    let (tasks, problems) = crate::task::load_dir(&queue)?;
    let mut ids: Vec<String> = tasks.iter().map(|task| task.id().to_string()).collect();
    ids.extend(
        problems
            .iter()
            .filter_map(|problem| problem.path.file_stem())
            .map(|stem| stem.to_string_lossy().into_owned()),
    );
    ids.sort();
    Ok(ids)
}

/// A path git printed on a line of its own, minus the line ending and nothing
/// else. `trim()` also took a trailing space that belongs to the folder's
/// name, so a repo at `/work/app ` was read as `/work/app` — a different
/// folder, or none — and the clone's id was stamped into the wrong place.
fn git_path(out: &str) -> PathBuf {
    let line = out.strip_suffix('\n').unwrap_or(out);
    PathBuf::from(line.strip_suffix('\r').unwrap_or(line))
}

/// The refusal for a `.spoolway/` that sits below the top of the repo: it
/// names that folder and where the setup belongs. Spoolway moves and deletes
/// nothing of the person's, so both ways out are theirs to take.
fn not_at_the_top(nested: &Path, top: &Path) -> String {
    format!(
        "{} is not at the top of the repo.\n  A project's setup lives at {} — move it there, \
         or remove it.",
        crate::config::tracked_setup_dir_in(nested).display(),
        crate::config::tracked_setup_dir_in(top).display(),
    )
}

/// Refuse a repo whose top is `top` when it holds no setup of its own and a
/// `.spoolway/` sits below it, so `init` never sets up a second project
/// beside one it would later report as a second checkout of the same clone.
///
/// A top that already has its setup is left alone, in the checkout or in the
/// workspace that lists it ([`crate::config::setup_dir_in`]): [`Repo::root`]
/// lets it win over anything nested, so re-running `init` there is safe, and
/// a repo that tracks a `.spoolway/` in a test fixture would otherwise never
/// be able to. A home-mode clone writes nothing into the checkout, so the
/// advice to move a setup to the top would be wrong for it.
///
/// Asked of git rather than walked on disk: the tracked files and the
/// untracked ones that are not ignored are the folders a person would
/// commit, and a dependency folder or build output holding a `.spoolway`
/// of its own is not theirs. Answers the first such folder in git's order.
/// A `git` failure is an error, not an empty answer: a corrupt index would
/// otherwise read as "nothing nested" and `init` would write regardless.
pub fn refuse_nested_setup(top: &Path) -> Result<()> {
    // The top's own setup, not a `source` folder: `init` writes into the top,
    // so a source standing in for a setup the top lacks is no reason to let a
    // second one be set up beside a nested one.
    if crate::config::own_setup_dir_in(top).is_dir() {
        return Ok(());
    }
    let listing = run(
        top,
        "git",
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            ":(glob)**/.spoolway/**",
        ],
    )
    .with_context(|| format!("looking for a `.spoolway/` below {}", top.display()))?;
    let state_dir = crate::config::STATE_DIR;
    for file in listing.split('\0') {
        let path = Path::new(file);
        let Some(at) = path
            .components()
            .position(|part| part.as_os_str() == state_dir)
        else {
            continue;
        };
        if at > 0 {
            let nested = top.join(path.components().take(at).collect::<PathBuf>());
            // Spoolway's own state directory is not a project's setup, even
            // when `$HOME` sits inside the repo — the same exclusion
            // [`Repo::root`]'s walk makes.
            if nested.join(state_dir) == global_state_root() {
                continue;
            }
            bail!("{}", not_at_the_top(&nested, top));
        }
    }
    Ok(())
}

pub(crate) fn git_toplevel(dir: &Path) -> Result<PathBuf> {
    let out = run(dir, "git", &["rev-parse", "--show-toplevel"])?;
    // The same spelling rule as `main_checkout`: git's answer, in the form
    // `canonicalize` would give, so paths derived from either compare equal.
    let top = git_path(&out);
    top.canonical()
        .with_context(|| format!("resolving {}", top.display()))
}

/// The git toplevel of `cwd`, exactly as git spells it, byte for byte.
/// [`run`] reads stdout with `from_utf8_lossy`, which would turn a checkout
/// path holding invalid UTF-8 into a different, valid one before
/// [`require_utf8_root`] could see it — so `init` stored the lossy spelling
/// instead of refusing. Uncanonicalized, as `init` has always taken it.
pub fn toplevel_raw(cwd: &Path) -> Result<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .output()
        .context("running `git rev-parse --show-toplevel`")?;
    if !output.status.success() {
        bail!(
            "`git rev-parse --show-toplevel` failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let mut bytes = output.stdout;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        Ok(PathBuf::from(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

/// Run a command in `cwd` and return its stdout, or an error carrying stderr.
///
/// Every herdr call the multiplexer backend makes through `Herdr::call`, and
/// most of its git calls, run through here, so a test can count them — see
/// [`PROCESS_RUNS`]. A bounded call that stands in for one of them, such as
/// [`run_git_hooked`] or the board's time-limited `agent list`, counts itself.
/// Other processes, such as a lane's agent started by `herdr agent start` or a
/// `kill`, are started elsewhere and are not counted.
pub fn run(cwd: &Path, program: &str, args: &[&str]) -> Result<String> {
    run_with_env(cwd, program, args, &[])
}

/// [`run`] with `envs` set on the command, for the one caller whose output is
/// read back later by a program of ours and so must not depend on the
/// person's locale.
pub fn run_with_env(
    cwd: &Path,
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Result<String> {
    #[cfg(test)]
    note_process_run(cwd);
    let output = Command::new(program)
        .args(args)
        .envs(envs.iter().copied())
        .current_dir(cwd)
        .output()
        .with_context(|| format!("running `{program} {}`", args.join(" ")))?;

    if !output.status.success() {
        bail!(
            "`{program} {}` failed ({}): {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// How long one of spoolway's own git calls may run while it executes a git
/// hook of the person's repo, such as a husky `post-checkout`. Generous,
/// because a hook may do real work — an `npm ci` is the usual one — but not
/// unbounded: a hook that never exits would hold the call, and whatever
/// waits on it, for ever. A worktree cut runs beside the dispatcher's pass
/// and is stopped at this limit by [`crate::cut`]; `spoolway report` runs its
/// own calls under it from the lane's process.
pub const GIT_HOOK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The error [`run_git_hooked`] fails with when git was still running at the
/// limit and was stopped. Its own type so a caller that has left something
/// half done, as a worktree cut does, can tell a stop from an ordinary
/// failure and clean up after it.
#[derive(Debug)]
pub struct GitTimedOut(pub String);

impl std::fmt::Display for GitTimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GitTimedOut {}

/// [`run_with_env`] for a git call that runs the person's git hooks, stopped
/// after [`GIT_HOOK_TIMEOUT`]. `hooks` names the hooks the call can run, for
/// the error to say so when the hook that hung cannot be seen.
pub fn run_git_hooked(
    cwd: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    hooks: &[&str],
) -> Result<String> {
    run_git_hooked_within(cwd, args, envs, hooks, GIT_HOOK_TIMEOUT)
}

/// [`run_git_hooked`] with the bound passed in, so a test can prove the kill
/// without waiting out the real one. The bound itself is
/// [`crate::mux::git_bounded`]'s: git runs in a group of its own so the stop
/// reaches the hook and what the hook started, not just git.
pub(crate) fn run_git_hooked_within(
    cwd: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    hooks: &[&str],
    limit: std::time::Duration,
) -> Result<String> {
    #[cfg(test)]
    note_process_run(cwd);
    let shown = format!("git {}", args.join(" "));
    // Looked at when the deadline passes and before git is signalled: the
    // hook is gone afterwards.
    let seen = std::cell::RefCell::new(None);
    let outcome = crate::mux::git_bounded(
        cwd,
        args,
        envs,
        limit,
        &crate::mux::GitCapture {
            stdout: true,
            stderr: true,
            at_deadline: &|pid| *seen.borrow_mut() = running_hook_name(cwd, pid, hooks),
        },
    );
    match outcome {
        crate::mux::GitWithin::NotRun => bail!("running `{shown}`: git could not be started"),
        crate::mux::GitWithin::TimedOut => Err(GitTimedOut(hook_stopped_message(
            &shown,
            limit,
            seen.into_inner(),
            hooks,
        ))
        .into()),
        crate::mux::GitWithin::Finished {
            success,
            stdout,
            stderr,
            status,
        } => {
            if !success {
                bail!(
                    "`{shown}` failed ({status}): {}",
                    String::from_utf8_lossy(&stderr).trim()
                );
            }
            Ok(String::from_utf8_lossy(&stdout).into_owned())
        }
    }
}

/// What a git call stopped at its limit tells the person: which hook was
/// still running when it could be seen (`seen`), else the hooks the call can
/// run. Shared by the synchronous call above and by [`crate::cut`], which
/// stops its detached `git worktree add` at the same limit.
pub(crate) fn hook_stopped_message(
    shown: &str,
    limit: std::time::Duration,
    seen: Option<String>,
    hooks: &[&str],
) -> String {
    let after = crate::tracking::minutes(limit);
    match seen {
        Some(hook) => format!(
            "`{shown}` was stopped after {after} because its `{hook}` git hook was \
             still running. spoolway does not skip a repository's git hooks: make that \
             hook exit, then run this again."
        ),
        None => format!(
            "`{shown}` was still running after {after} and was stopped. it runs these \
             git hooks: {}; one of them may be stuck, or git may be waiting on \
             something else, such as a signing prompt or a lock. find what is hung, then \
             run this again.",
            hooks
                .iter()
                .map(|h| format!("`{h}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The git hook running under the process group `group` leads, found by
/// looking for a process whose command line names a file of one of `hooks`
/// inside the directory git reads hooks from. `None` when no such process is
/// seen: the hook runs under a wrapper that hides its name, the call was
/// stuck on something that is not a hook, or this platform has no `/proc`.
///
/// The directory comes from `git rev-parse --git-path hooks`, which follows
/// `core.hooksPath`. Husky 9 sets that to `.husky/_` and runs the stub there
/// first, so matching a directory literally called `hooks` would never name
/// it.
pub(crate) fn running_hook_name(cwd: &Path, group: u32, hooks: &[&str]) -> Option<String> {
    let dir = Command::new("git")
        .args(["rev-parse", "--git-path", "hooks"])
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())?;
    let dir = cwd.join(dir);
    let same_dir = |a: &Path, b: &Path| {
        a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
    };
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        // Fields after the parenthesised name: state, ppid, pgrp.
        let Some(pgrp) = stat
            .rsplit_once(')')
            .and_then(|(_, after)| after.split_whitespace().nth(2)?.parse::<u32>().ok())
        else {
            continue;
        };
        if pgrp != group {
            continue;
        }
        let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let process_cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).unwrap_or_default();
        for arg in cmdline.split(|b| *b == 0) {
            let Ok(arg) = std::str::from_utf8(arg) else {
                continue;
            };
            let path = process_cwd.join(arg);
            let (Some(name), Some(parent)) =
                (path.file_name().and_then(|n| n.to_str()), path.parent())
            else {
                continue;
            };
            if hooks.contains(&name) && same_dir(parent, &dir) {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// Every process [`run`] has started so far in this process, as the `cwd`
/// it ran in and the thread that started it — test-only. Scoped by `cwd` so
/// a test under its own scratch directory counts only its own processes,
/// where a stand-in on the process-global `PATH` raced every other test
/// running beside it. Scoped by thread so a test can tell the processes its
/// own thread paid for from the ones the board's reader thread started.
#[cfg(test)]
static PROCESS_RUNS: std::sync::Mutex<Vec<(PathBuf, std::thread::ThreadId)>> =
    std::sync::Mutex::new(Vec::new());

/// Counts one process started outside [`run`] but standing in for one of its
/// calls, such as the board's bounded `herdr agent list`.
#[cfg(test)]
pub(crate) fn note_process_run(cwd: &Path) {
    if let Ok(mut runs) = PROCESS_RUNS.lock() {
        runs.push((cwd.to_path_buf(), std::thread::current().id()));
    }
}

/// How many processes [`run`] has started with `cwd` under `dir` so far, on
/// any thread — see [`PROCESS_RUNS`].
#[cfg(test)]
pub(crate) fn runs_under(dir: &Path) -> usize {
    PROCESS_RUNS
        .lock()
        .map(|runs| runs.iter().filter(|(cwd, _)| cwd.starts_with(dir)).count())
        .unwrap_or(0)
}

/// [`runs_under`], counting only the processes the calling thread started.
#[cfg(test)]
pub(crate) fn runs_here_under(dir: &Path) -> usize {
    let here = std::thread::current().id();
    PROCESS_RUNS
        .lock()
        .map(|runs| {
            runs.iter()
                .filter(|(cwd, thread)| *thread == here && cwd.starts_with(dir))
                .count()
        })
        .unwrap_or(0)
}

/// The source-project fixture, for tests of the writers outside this file
/// that must stay out of a source folder.
#[cfg(test)]
pub(crate) use tests::source_project;

#[cfg(test)]
mod tests {
    use super::*;

    /// The byte range of `fn <marker>(`'s own body in `text` — from its
    /// opening `{` to the matching closing `}`, found by counting braces
    /// rather than indentation, so it survives a reformat. `None` when no
    /// function by that name is found at all, which the caller treats as
    /// "nothing to exempt" rather than a silent no-op.
    fn fn_body_range(text: &str, marker: &str) -> Option<std::ops::Range<usize>> {
        let start = text.find(marker)?;
        let open = text[start..].find('{')? + start;
        let mut depth = 0usize;
        for (offset, ch) in text[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(open..open + offset + 1);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The rule the `setup-dir-accessor` task exists to enforce: nothing
    /// outside [`crate::config::setup_dir_in`], [`crate::config::under_setup`],
    /// [`Repo::setup_dir`], [`Repo::under_setup`] and
    /// [`crate::config::tracked_setup_dir_in`] — the five functions this
    /// folder is ever reached through — joins [`crate::config::STATE_DIR`],
    /// one of `crate::config`'s other setup-path constants, or a literal
    /// `.spoolway/…` path straight onto a checkout or root. The fifth is
    /// `home-mode-discovery`'s own addition: the one place `bind` asks
    /// whether a checkout's tracked `.spoolway/` is real, rather than where
    /// its setup should be read from, which is the question every other
    /// caller — including `setup_dir_in` itself — asks instead. A
    /// behavioural test only covers the callers it happens to drive; this
    /// reads the source instead, the same way
    /// `commands::tests::nothing_builds_a_prompt_path_except_the_one_function_that_should`
    /// already does for prompt paths, so a new offender fails here on the
    /// next `cargo test` rather than being noticed only once the setup
    /// folder actually needs to move.
    ///
    /// Tests are exempt — a fixture planting a `.spoolway/` directory to
    /// simulate a project is not a reader reaching for the real one — and so
    /// is prose: a comment or a message's own text saying `.spoolway/hooks`
    /// is not a join. Both are approximated the same blunt way: a comment
    /// line is dropped before the search, and everything from a file's own
    /// top-level `mod tests {` onward is dropped with it, since that is
    /// where every fixture in this codebase lives. The five functions
    /// themselves are excised by [`fn_body_range`] rather than by skipping
    /// their whole file, so a sixth join written anywhere else in
    /// `config.rs` or `repo.rs` still fails this.
    #[test]
    fn nothing_joins_state_dir_except_the_one_accessor() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();

        let mut pending = vec![src];
        let mut sources = Vec::new();
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).expect("reading src/") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                    sources.push(path);
                }
            }
        }

        // The setup-path constants `crate::config` exports, joined onto a
        // checkout only by [`crate::config::under_setup`]/
        // [`Repo::under_setup`] — see their own docs.
        const CONSTANTS: &[&str] = &[
            "STATE_DIR",
            "PROMPTS_DIR",
            "TASK_TEMPLATES_DIR",
            "ROUTINES_DIR",
            "JOBS_FILE",
        ];

        for path in sources {
            let name = path.file_name().unwrap().to_string_lossy().to_string();

            // `mux.rs` and `models.rs` join a `.spoolway/…` literal onto a
            // different directory entirely: `crate::mux::home()`, the
            // machine's own `~/.spoolway/` (project homes, the vendored
            // model-price cache) rather
            // than a checkout's tracked control plane — see
            // [`crate::mux::state_root`]. Out of scope for this rule, which
            // is only about the checkout-relative folder `Repo::setup_dir`
            // names; changing where runtime state lives is this task's own
            // non-goal. Nothing else is exempt by filename: `config.rs` and
            // `repo.rs` are scanned like any other file, with only the five
            // accessor bodies themselves cut out below.
            if matches!(name.as_str(), "mux.rs" | "models.rs") {
                continue;
            }

            let mut text = std::fs::read_to_string(&path).expect("reading a source file");

            // Everything from a top-level `mod tests {` on is a fixture,
            // not a reader — see the doc above.
            if let Some(at) = text.find("\nmod tests {") {
                text.truncate(at);
            }

            // Cut the accessor's own body out before scanning, rather than
            // skipping the whole file that defines it — see the doc above.
            // `config.rs`'s free `under_setup`/`setup_dir_in`/
            // `tracked_setup_dir_in` and `repo.rs`'s methods of the first
            // two names are unambiguous within a single file's text, so the
            // same five markers find the right one in whichever file
            // actually defines it.
            for marker in [
                "fn setup_dir_in(",
                "fn under_setup(",
                "fn setup_dir(",
                "fn tracked_setup_dir_in(",
            ] {
                if let Some(range) = fn_body_range(&text, marker) {
                    text.replace_range(range, "");
                }
            }
            let body = text;

            // Line by line would miss the shape rustfmt actually produces,
            // where `.join(` lands on its own line — so this searches the
            // text with whitespace removed, and recovers the line number
            // from the offset afterwards, exactly as the prompt-path test
            // does.
            let mut flat = String::with_capacity(body.len());
            let mut lines = Vec::with_capacity(body.len());
            for (number, line) in body.lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                for character in line.chars().filter(|c| !c.is_whitespace()) {
                    flat.push(character);
                    lines.push(number + 1);
                }
            }

            for constant in CONSTANTS {
                for needle in [
                    format!(".join({constant})"),
                    format!(".join(crate::config::{constant})"),
                ] {
                    for (at, _) in flat.match_indices(&needle) {
                        offenders.push(format!("{name}:{}", lines[at]));
                    }
                }
            }
            // A literal `.spoolway/…` handed straight to `.join(`, rather
            // than through the constants above — the same offence spelled
            // without the constant's name. The trailing slash matters: a
            // name that merely starts with `.spoolway` (`update.rs`'s own
            // `.spoolway-update-no-project.lock`, named beside a checkout,
            // never inside one) is a different file, not this directory.
            for (at, _) in flat.match_indices(".join(\".spoolway/") {
                offenders.push(format!("{name}:{}", lines[at]));
            }
        }

        assert!(
            offenders.is_empty(),
            "join a setup-path constant (or a `.spoolway/` literal) onto a checkout or root \
             only through `crate::config::setup_dir_in`/`under_setup` (or \
             `Repo::setup_dir`/`under_setup`):\n  {}",
            offenders.join("\n  ")
        );
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        run(dir, "git", args).unwrap_or_else(|e| panic!("git {args:?} in {dir:?}: {e:#}"))
    }

    /// One separator, for the assertions that read a path back out of git's
    /// own output.
    ///
    /// git prints a Windows path its own way — `C:/Users/runneradmin/…` —
    /// while `Path::display` spells the same directory with backslashes, so
    /// a substring test between the two compares the separator rather than
    /// the directory and misses every time. Only the `git worktree list`
    /// assertions need this: everywhere else the text under test is a
    /// spoolway message built with `display()` on both sides.
    fn slashed(text: impl AsRef<str>) -> String {
        text.as_ref().replace('\\', "/")
    }

    /// A scratch `$HOME`, canonicalized the way `Repo::root` canonicalizes
    /// the path it walks up from, so a `.spoolway` planted under it compares
    /// equal to what discovery sees.
    fn scratch_home(name: &str) -> (PathBuf, crate::scratch::ScratchRoot) {
        let home = crate::scratch::root(&format!("repo-test-home-{name}"));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let canonical = home.canonical().unwrap();
        (canonical, home)
    }

    /// `Repo::discover`, under a scratch home of its own — never the real
    /// `~/.spoolway/`. Binding is automatic now (`Repo::discover` calls
    /// `bind` itself, criterion 7: nothing recorded, no stamp, binds on its
    /// own), so there is nothing left to claim first. The home's guard comes
    /// back with the `Repo`: its home lives inside that directory, and a test
    /// writing under `repo.home` after the guard dropped here would recreate
    /// it with nothing left to remove it.
    fn discover_registered(work: &Path) -> Result<(Repo, crate::scratch::ScratchRoot)> {
        discover_registered_as(work, work)
    }

    /// The same, started from `start` — a linked worktree of `_project`, in
    /// the tests that need one. `_project` is unused now that binding is
    /// automatic; kept as a parameter so every call site naming the project
    /// a worktree belongs to still reads that way.
    fn discover_registered_as(
        _project: &Path,
        start: &Path,
    ) -> Result<(Repo, crate::scratch::ScratchRoot)> {
        let (home, home_guard) = scratch_home("registered");
        let repo = crate::platform::test_home::with_home(&home, || Repo::discover(start))?;
        Ok((repo, home_guard))
    }

    /// The dispatcher pass, `queue list` and `doctor` all read the queue
    /// through here. A copy whose id the archive holds must come back as a
    /// duplicate problem and no task, or `dd1` would run a second time once
    /// the first run archives.
    #[test]
    fn tasks_and_problems_skips_a_queue_file_whose_id_is_archived() {
        let base = crate::scratch::root("repo-archived-id-skipped");
        let _ = std::fs::remove_dir_all(&base);
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config: Config::default(),
            home: base.join(".home"),
        };
        let doc = "---\nid: dd1\nstage: queued\n---\n## Goal\nok\n";
        std::fs::write(repo.queue_dir().join("dd1 - Copy.md"), doc).unwrap();
        std::fs::write(repo.archive_dir().join("dd1.md"), doc).unwrap();

        let (tasks, problems) = repo.tasks_and_problems().unwrap();

        assert!(tasks.is_empty());
        assert_eq!(problems.len(), 1);
        assert!(problems[0].duplicate);
        assert!(problems[0].path.ends_with("dd1 - Copy.md"));
        assert!(repo.tasks().unwrap().is_empty());
        std::fs::remove_dir_all(&base).ok();
    }

    /// A bare "origin", a checkout wired to it, and spoolway state in the
    /// checkout. Real git throughout: these are the behaviours that only break
    /// against the real thing.
    fn fixture(name: &str) -> (PathBuf, PathBuf, crate::scratch::ScratchRoot) {
        let base = crate::scratch::root(&format!("repo-test-{name}"));
        let _ = std::fs::remove_dir_all(&base);
        let origin = base.join("origin.git");
        let work = base.join("work");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::create_dir_all(&work).unwrap();

        git(&origin, &["init", "-q", "--bare", "-b", "main"]);
        git(&work, &["init", "-q", "-b", "plan/x"]);
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );

        // The tracked control plane, as a real project has: this is precisely
        // what makes a task worktree carry a `.spoolway` directory of its
        // own. The queue and archive are not part of it any more — see
        // `Repo::home` — so there is nothing runtime to seed here.
        let state = work.join(crate::config::STATE_DIR);
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("config.toml"), "").unwrap();
        std::fs::write(work.join("README"), "hello\n").unwrap();
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-q", "-m", "root"]);

        (origin, work, base)
    }

    /// The retention sweep is allowed to delete anything on this list, so
    /// the checkout's tracked prompt templates must never appear on it. They
    /// did once, when `prompts/` still named the composed-prompt directory,
    /// and the sweep deleted checked-in files.
    #[test]
    fn the_tracked_prompt_templates_are_not_a_byproduct_directory() {
        let (_origin, work, _base_guard) = fixture("byproducts");
        let (repo, _home) = discover_registered(&work).unwrap();
        let dirs = repo.byproduct_dirs();

        assert!(
            !dirs.contains(&repo.prompts_dir()),
            "the checkout's tracked .spoolway/prompts/ is swept: {dirs:?}"
        );
        assert!(
            !dirs.contains(&repo.overrides_dir()),
            "the patch layer is swept, and a patch older than retention.days \
             would silently change how work runs: {dirs:?}"
        );
        assert!(
            dirs.contains(&repo.system_prompts_dir()),
            "the composed system prompts are never swept: {dirs:?}"
        );
        for dir in &dirs {
            assert!(
                dir.starts_with(repo.home()),
                "a swept directory outside the state home: {dir:?}"
            );
        }
    }

    #[test]
    fn discover_from_a_linked_worktree_finds_the_project_not_the_worktree() {
        let (_origin, work, _base_guard) = fixture("worktree");
        let wt = work.parent().unwrap().join("task-wt");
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

        // The worktree carries a tracked .spoolway/, which is exactly the trap:
        // walking up for it would stop here and find an empty queue.
        assert!(wt.join(crate::config::STATE_DIR).is_dir());

        let (repo, _home) = discover_registered_as(&work, &wt).unwrap();
        assert_eq!(
            repo.root.canonical().unwrap(),
            work.canonical().unwrap(),
            "a lane running in its worktree must resolve to the project"
        );
        assert_eq!(
            repo.checkout.canonical().unwrap(),
            wt.canonical().unwrap(),
            "but the tracked control plane is read from the worktree's own \
             checkout, not the main one's"
        );

        git(
            &work,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
    }

    /// A project stamped by a spoolway built before `spoolway-root` existed
    /// carries only the id and label files in its common git directory —
    /// `main_checkout`'s verified parent trick has to be what resolves it,
    /// never a recorded path that was never written. Both the main checkout
    /// and a linked worktree of it must still bind to the one home already
    /// on record, and a repeat `init` must never mint a second one.
    #[test]
    fn a_project_stamped_before_spoolway_root_existed_still_binds_from_every_checkout() {
        let (_origin, work, _base_guard) = fixture("pre-root-file-stamp");
        let common = work.join(".git");
        let (home, _home_guard) = scratch_home("pre-root-file-stamp");

        let home_dir = crate::platform::test_home::with_home(&home, || {
            // Set up for real first, exactly as a 0.6.0 binary would, then
            // take away only what 0.6.0 never wrote — the recorded path a
            // newer binary's `stamped_id` adds alongside the id and label.
            let home_dir = Repo::discover(&work).unwrap().home;
            std::fs::remove_file(common.join(ROOT_FILE)).unwrap();
            home_dir
        });

        let wt = work.parent().unwrap().join("pre-root-wt");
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

        crate::platform::test_home::with_home(&home, || {
            let home_from_main = Repo::discover(&work).unwrap().home;
            let home_from_worktree = Repo::discover(&wt).unwrap().home;
            assert_eq!(
                home_from_main, home_dir,
                "the main checkout must still bind to the home already on record"
            );
            assert_eq!(
                home_from_worktree, home_dir,
                "a linked worktree of a pre-upgrade stamp must bind to the same home, \
                 not mint a second one"
            );

            // A repeat `init` must read the same stamp back, not mint a
            // second id alongside it.
            let (id_again, minted_again) = stamped_id(&work).unwrap().unwrap();
            assert!(
                !minted_again,
                "a pre-upgrade stamp must be read, not re-minted"
            );
            assert_eq!(
                std::fs::read_to_string(common.join(ID_FILE))
                    .unwrap()
                    .trim(),
                id_again
            );
        });

        git(
            &work,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
    }

    /// A linked worktree's own git dir, `.git/worktrees/<name>`, holds
    /// `index.lock` — but not the objects a `git add` writes or the branch
    /// ref a `git commit` moves, which live in the main checkout's shared
    /// `.git` instead. So the grant that covers those two writes is the
    /// *main* checkout's `.git`, whether it is asked of the linked worktree
    /// or of the main checkout itself — the two resolve to the one path a
    /// real commit made from inside the linked worktree actually writes
    /// into, existing and identical either way, never a `worktrees/<name>`
    /// path that holds only half of what a commit needs. A codex lane is
    /// granted the worktree's own directory as well (`worktree_git_dir`).
    #[test]
    fn git_dir_resolves_a_linked_worktree_to_the_shared_main_git_dir() {
        let (_origin, work, _base_guard) = fixture("git-dir");
        let wt = work.parent().unwrap().join("task-wt");
        git(
            &work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/git-dir",
                wt.to_str().unwrap(),
            ],
        );

        let main_dir = git_dir(&work).unwrap();
        let linked_dir = git_dir(&wt).unwrap();

        assert!(main_dir.is_dir(), "{main_dir:?} must exist");
        // Both sides canonicalized: git answers with the fully resolved path,
        // where `work` came from the scratch root as the platform hands it
        // over. On Windows that is the 8.3 short form — `RUNNER~1` against
        // git's `runneradmin` — and the two name one directory but compare
        // unequal.
        assert_eq!(
            main_dir.canonical().unwrap(),
            work.join(".git").canonical().unwrap()
        );
        assert_eq!(
            linked_dir, main_dir,
            "a linked worktree's git dir is the *common* dir it shares with \
             the main checkout, not its own worktrees/<name> subdirectory — \
             that is where a commit made from inside it actually writes"
        );

        // Proof, not assertion by construction: a real commit from inside the
        // linked worktree must land its object and its ref move under the
        // resolved `main_dir` — the exact grant a lane is given.
        std::fs::write(wt.join("f.txt"), "content").unwrap();
        git(&wt, &["add", "f.txt"]);
        git(&wt, &["commit", "-q", "-m", "from the linked worktree"]);
        let head_after = git(&wt, &["rev-parse", "HEAD"]);
        assert!(
            main_dir
                .join("objects")
                .join(&head_after.trim()[..2])
                .join(&head_after.trim()[2..])
                .is_file(),
            "the commit's object must land under the resolved git dir, not \
             the linked worktree's own subdirectory"
        );

        git(
            &work,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
    }

    /// A `--separate-git-dir` clone's common git directory can sit anywhere
    /// at all, so `main_checkout`'s old parent-of-common-dir trick named the
    /// wrong directory for every linked worktree of one. `spoolway init`
    /// records the real checkout once, via `stamped_id`, and this is that
    /// record surviving a lookup made from a linked worktree whose own
    /// `--git-common-dir` points at the very same file.
    #[test]
    fn main_checkout_resolves_a_separate_git_dirs_linked_worktree() {
        let base = crate::scratch::root("repo-test-separate-git-dir");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // Named `git` on purpose, not `foo.git`: the parent `elsewhere` is
        // then plainly no checkout. A conventionally named one is covered by
        // `common_git_dir_tells_bare_from_a_separate_git_dir_by_asking_git_not_the_name`.
        let git_dir = base.join("elsewhere").join("git");
        std::fs::create_dir_all(git_dir.parent().unwrap()).unwrap();
        let work = base.join("work");
        run(
            &base,
            "git",
            &[
                "init",
                "-q",
                "-b",
                "main",
                &format!("--separate-git-dir={}", git_dir.display()),
                work.to_str().unwrap(),
            ],
        )
        .unwrap();
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        std::fs::write(work.join("f.txt"), "x").unwrap();
        git(&work, &["add", "f.txt"]);
        git(&work, &["commit", "-q", "-m", "x"]);

        // Before `spoolway init` has ever run here, there is nothing
        // recorded yet, and the parent trick does not verify (the common
        // directory's parent is not itself a git repository) — so this must
        // answer `None`, not a wrong guess. Guessing the unverified parent
        // here used to be `main_checkout`'s own fallback, and it broke the
        // very first `spoolway init` in a fresh clone like this one: `None`
        // is what lets `init_root` fall through to `toplevel_raw` instead,
        // which answers `work` correctly — see
        // `init_root_falls_through_to_toplevel_for_an_unstamped_separate_git_dir_clone`
        // below for that end-to-end path.
        assert!(
            main_checkout(&work).is_none(),
            "sanity check: an unstamped --separate-git-dir checkout must \
             resolve to nothing yet, not a wrong guess"
        );

        stamped_id(&work).unwrap(); // stands in for `spoolway init`

        assert_eq!(
            main_checkout(&work).unwrap().canonical().unwrap(),
            work.canonical().unwrap(),
            "the main checkout must resolve to itself once stamped"
        );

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

        assert_eq!(
            main_checkout(&wt).unwrap().canonical().unwrap(),
            work.canonical().unwrap(),
            "a linked worktree of a --separate-git-dir clone must resolve \
             to the main checkout, not wherever its common git directory \
             happens to live"
        );
    }

    /// `common_git_dir` used to guess "bare repository" from the common
    /// directory's own name — anything not literally `.git` or `git` — which
    /// read a real, non-bare `--separate-git-dir` clone named the ordinary
    /// way (`repos/foo.git`, a bare `elsewhere`) as having no git repository
    /// at all. Asked of git directly instead, `--is-bare-repository`, so
    /// both a conventionally-named separate git directory and a real bare
    /// repository are told apart correctly regardless of what either is
    /// called.
    #[test]
    fn common_git_dir_tells_bare_from_a_separate_git_dir_by_asking_git_not_the_name() {
        let base = crate::scratch::root("repo-test-common-git-dir-naming");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("repos")).unwrap();

        // Named the way a person actually would: `foo.git`, not `git`.
        let git_dir = base.join("repos").join("foo.git");
        let work = base.join("work");
        run(
            &base,
            "git",
            &[
                "init",
                "-q",
                "-b",
                "main",
                &format!("--separate-git-dir={}", git_dir.display()),
                work.to_str().unwrap(),
            ],
        )
        .unwrap();
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        assert!(
            common_git_dir(&work).unwrap().is_some(),
            "a real, non-bare --separate-git-dir clone must resolve even \
             when its git directory is not named `.git` or `git`"
        );

        // A real bare repository, also named `foo.git` — the exact name
        // that used to be mistaken for a real, resolvable git directory.
        let bare = base.join("repos").join("bare-example.git");
        run(
            &base,
            "git",
            &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
        )
        .unwrap();
        assert!(
            common_git_dir(&bare).unwrap().is_none(),
            "a real bare repository must still answer `None`, whatever it is named"
        );
    }

    /// The one fact every `checkout:` line and its `--json` twin read off of:
    /// a worktree's own absolute path and the branch it has out — not the
    /// project's.
    #[test]
    fn checkout_note_names_the_worktree_and_its_branch() {
        let (_origin, work, _base_guard) = fixture("checkout-note");
        let wt = work.parent().unwrap().join("note-wt");
        git(
            &work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/note",
                wt.to_str().unwrap(),
            ],
        );

        let (repo, _home) = discover_registered_as(&work, &wt).unwrap();
        let note = repo
            .checkout_note()
            .unwrap()
            .expect("checkout and root differ, so there is a note");
        assert_eq!(note.path.canonical().unwrap(), wt.canonical().unwrap());
        assert_eq!(note.branch.as_deref(), Some("task/note"));

        git(
            &work,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
    }

    /// The main checkout is the common case, and printing anything there
    /// would be noise — so there is no note to print at all.
    #[test]
    fn checkout_note_is_none_in_the_main_checkout() {
        let (_origin, work, _base_guard) = fixture("checkout-note-main");
        let (repo, _home) = discover_registered(&work).unwrap();
        assert!(repo.checkout_note().unwrap().is_none());
    }

    #[test]
    fn discover_from_the_project_itself_is_unchanged() {
        let (_origin, work, _base_guard) = fixture("plain");
        let (repo, _home) = discover_registered(&work).unwrap();
        assert_eq!(
            repo.checkout.canonical().unwrap(),
            repo.root.canonical().unwrap(),
            "in the main checkout, checkout and root are the same directory"
        );
        assert_eq!(repo.root.canonical().unwrap(), work.canonical().unwrap());
    }

    /// What lets `doctor` run on the project someone is trying to fix.
    #[test]
    fn a_config_that_does_not_parse_stops_discovery_only_for_the_strict_path() {
        let (_origin, work, _base_guard) = fixture("unparsable");
        std::fs::write(
            work.join(crate::config::STATE_DIR).join("config.toml"),
            "this is not = = toml\n",
        )
        .unwrap();

        let (home, _home_guard) = scratch_home("unparsable");
        let (strict, lenient) = crate::platform::test_home::with_home(&home, || {
            (Repo::discover(&work), Repo::discover_lenient(&work))
        });
        assert!(strict.is_err(), "every other command dies");

        let (repo, err, home_error) = lenient.unwrap();
        assert!(home_error.is_none(), "the home itself resolved fine here");
        assert_eq!(repo.root.canonical().unwrap(), work.canonical().unwrap());
        let err = err.expect("the parse error is handed back, not swallowed");
        assert!(
            format!("{err:#}").contains("config.toml"),
            "the error names the file to fix: {err:#}"
        );
    }

    /// What lets `override drop` remove an `overrides/config.toml` that does
    /// not parse: the strict path stops on that file, the lenient one hands
    /// back a usable `Repo` whose `overrides_dir` holds it, and the error
    /// names the layer rather than the tracked file.
    #[test]
    fn an_override_layer_that_does_not_parse_stops_discovery_only_for_the_strict_path() {
        let (_origin, work, _base_guard) = fixture("unparsable-layer");
        let (home, _home_guard) = scratch_home("unparsable-layer");
        let (strict, lenient) = crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work).unwrap();
            let layer = crate::overrides::config_patch_path(&repo.overrides_dir());
            std::fs::create_dir_all(layer.parent().unwrap()).unwrap();
            std::fs::write(&layer, "[dispatch\nlane_quiet = \"7m\"\n").unwrap();
            (Repo::discover(&work), Repo::discover_lenient(&work))
        });
        assert!(strict.is_err(), "every other command dies");

        let (repo, err, home_error) = lenient.unwrap();
        assert!(home_error.is_none(), "the home itself resolved fine here");
        let err = format!("{:#}", err.expect("the parse error is handed back"));
        let layer = crate::overrides::config_patch_path(&repo.overrides_dir());
        assert!(
            err.contains(&layer.display().to_string()),
            "the error names the layer to drop: {err}"
        );
    }

    /// A real failure resolving a project's stamped home — a permissions
    /// problem reading `spoolway-id`, standing in for one — must not take
    /// `discover_lenient` down with it: `doctor` is the one command whose
    /// entire point is to run when something about the project is broken,
    /// and it cannot report a finding about a `Repo` it was never handed.
    #[test]
    fn a_home_resolution_failure_does_not_stop_lenient_discovery() {
        use std::os::unix::fs::PermissionsExt;
        let (_origin, work, _base_guard) = fixture("home-resolution-failure");
        stamped_id(&work).unwrap();
        let id_file = work.join(".git").join("spoolway-id");
        let mut perms = std::fs::metadata(&id_file).unwrap().permissions();
        perms.set_mode(0o000);
        std::fs::set_permissions(&id_file, perms.clone()).unwrap();

        let lenient = Repo::discover_lenient(&work);

        // Restore before asserting, so a failed assertion does not leave a
        // file this test's own cleanup cannot remove.
        perms.set_mode(0o644);
        std::fs::set_permissions(&id_file, perms).unwrap();

        let (_repo, config_error, home_error) =
            lenient.expect("a home resolution failure is a finding, not a fatal error");
        let home_error = home_error.expect("the real read failure is handed back, not swallowed");
        assert!(
            format!("{home_error:#}").contains("spoolway-id"),
            "the error names the file that could not be read: {home_error:#}"
        );
        // `Config::load` would fail for the exact same reason — it resolves
        // the overrides layer through the same call — so reading it the
        // ordinary way here would report one real problem as two. The
        // tracked file itself is fine, so `config_error` must say so.
        assert!(
            config_error.is_none(),
            "a broken home must not cascade into a false config failure: {config_error:?}"
        );
    }

    /// Two plans in flight at once: each has a branch and a worktree of its
    /// own, and one dispatcher serves both. So a branch being looked up is
    /// usually not the one the dispatcher's own checkout is on.
    #[test]
    fn a_branch_checked_out_in_another_worktree_is_found_there() {
        let (_origin, work, _base_guard) = fixture("worktree-lookup");
        let (repo, _home) = discover_registered(&work).unwrap();

        let plan_y = work.parent().unwrap().join("plan-y");
        git(
            &work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "plan/y",
                plan_y.to_str().unwrap(),
            ],
        );
        assert_eq!(
            repo.worktree_for("plan/y")
                .unwrap()
                .unwrap()
                .canonical()
                .unwrap(),
            plan_y.canonical().unwrap(),
        );
        assert!(
            repo.worktree_for("plan/nobody-has-this").unwrap().is_none(),
            "a branch nobody has out has no worktree"
        );

        git(
            &work,
            &["worktree", "remove", "--force", plan_y.to_str().unwrap()],
        );
    }

    /// A task closed with an empty patch, or one never cut, has nothing to
    /// open a pull request with, so a dependent is given the base that task
    /// was queued against without asking GitHub. A task still queued is not
    /// handed over yet, and a missing one has no base to hand on.
    #[test]
    fn only_a_dependency_that_left_nothing_to_hand_over_hands_its_base_on() {
        let (_origin, work, _base_guard) = fixture("closed-dependency-base");
        let (repo, _home) = discover_registered(&work).unwrap();
        let write = |dir: &Path, id: &str, stage: &str, patch: &str| {
            let doc = format!(
                "---\nid: {id}\nstage: {stage}\nbranch: task/{id}\nbase: main\n{patch}---\n## Goal\nok\n"
            );
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(format!("{id}.md")), doc).unwrap();
        };
        let empty = "patch:\n  files: 0\n  insertions: 0\n  deletions: 0\n";
        write(&repo.archive_dir(), "noop", "done", empty);
        write(&repo.queue_dir(), "waiting", "implement", empty);
        // Closed by hand before it was ever cut: no run, no patch, and a
        // `task/never-cut` branch that was stamped but never made.
        write(&repo.archive_dir(), "never-cut", "done", "");

        assert_eq!(
            repo.closed_dependency_base("never-cut").as_deref(),
            Some("main")
        );
        assert_eq!(repo.dependency_branch("never-cut").unwrap(), "main");
        assert_eq!(repo.closed_dependency_base("noop").as_deref(), Some("main"));
        assert_eq!(repo.dependency_branch("noop").unwrap(), "main");
        assert_eq!(repo.dependency_own_branch("noop").unwrap(), "task/noop");
        for keeps in ["waiting", "nobody"] {
            assert_eq!(repo.closed_dependency_base(keeps), None, "{keeps}");
        }
    }

    /// Writes an archived `done` task with `files` changed files into `repo`.
    #[cfg(unix)]
    fn archive_done(repo: &Repo, id: &str, files: u32, extra: &str) {
        let doc = format!(
            "---\nid: {id}\nstage: done\nbranch: task/{id}\nbase: main\nrun: run-{id}\n{extra}\
             patch:\n  files: {files}\n  insertions: 0\n  deletions: 0\n---\n## Goal\nok\n"
        );
        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        std::fs::write(repo.archive_dir().join(format!("{id}.md")), doc).unwrap();
    }

    /// Stands an executable `gh` script with `body` in `dir`.
    #[cfg(unix)]
    fn stub_gh(dir: &Path, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(format!("gh-{name}"));
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    /// A dependency with commits is never closed, whatever GitHub knows about
    /// its branch. What its dependent records as `starts_from` is the
    /// dependency's own start when GitHub knows no pull request for it, and
    /// its branch when one exists in any state or `gh` cannot answer.
    #[cfg(unix)]
    #[test]
    fn a_dependency_with_commits_is_cut_from_and_records_its_start_only_without_a_pull_request() {
        let (_origin, work, _base_guard) = fixture("closed-dependency-gh");
        let (repo, _home) = discover_registered(&work).unwrap();
        for id in ["unfiled", "filed", "unsure"] {
            archive_done(&repo, id, 2, "starts_from: release\n");
        }
        let none = stub_gh(&work, "none", "echo '[]'");
        let some = stub_gh(&work, "some", "echo '[{\"number\": 7}]'");
        let broken = stub_gh(&work, "broken", "exit 1");

        // Whatever `gh` says, as the old rule asked it for these.
        {
            let _gh = crate::platform::GhOverride::new(&none);
            for id in ["unfiled", "filed", "unsure"] {
                assert_eq!(repo.closed_dependency_base(id), None, "{id} has commits");
                assert_eq!(repo.dependency_branch(id).unwrap(), format!("task/{id}"));
            }
        }
        let start = |id: &str, gh: &str| repo.dependency_start_asking(id, gh, true, 0).unwrap();
        assert_eq!(start("unfiled", &none), "release");
        assert_eq!(start("filed", &some), "task/filed", "a pull request");
        assert_eq!(start("unsure", &broken), "task/unsure", "gh could not say");
    }

    /// A dependent of a task whose pull request has merged is cut from, and
    /// records as its `starts_from`, the branch that pull request merged
    /// into: `main` after a squash merge, or the parent's own branch after a
    /// stacked pull request merged into it. A dependent of a task whose pull
    /// request is still open is cut from that task's branch.
    #[cfg(unix)]
    #[test]
    fn a_dependent_of_a_merged_parent_is_cut_from_where_the_parent_landed() {
        let (_origin, work, _base_guard) = fixture("merged-parent-landing");
        let (repo, _home) = discover_registered(&work).unwrap();
        for id in ["into-main", "into-parent", "still-open"] {
            archive_done(&repo, id, 2, "starts_from: main\n");
        }
        let gh = stub_gh(
            &work,
            "merged-and-open",
            "case \"$4\" in\n\
             task/into-main) echo '[{\"number\":1,\"state\":\"MERGED\",\"baseRefName\":\"main\"}]';;\n\
             task/into-parent) echo '[{\"number\":2,\"state\":\"MERGED\",\"baseRefName\":\"task/release\"}]';;\n\
             *) echo '[{\"number\":3,\"state\":\"OPEN\",\"baseRefName\":\"main\"}]';;\n\
             esac",
        );
        let _gh = crate::platform::GhOverride::new(&gh);

        for (id, landed) in [("into-main", "main"), ("into-parent", "task/release")] {
            assert_eq!(repo.dependency_start(id).unwrap(), landed, "{id}: records");
            assert_eq!(
                repo.dependency_branch(id).unwrap(),
                landed,
                "{id}: is cut from"
            );
        }
        assert_eq!(
            repo.dependency_start("still-open").unwrap(),
            "task/still-open"
        );
        assert_eq!(
            repo.dependency_branch("still-open").unwrap(),
            "task/still-open"
        );

        // A dependent already cut from the merged parent's branch is moved
        // by the dispatcher, and left to `spoolway stack` as it was.
        let cut = Task::parse(
            PathBuf::from("cut.md"),
            "---\nid: cut\nstage: handover\ndepends_on: [into-main]\n\
             starts_from: task/into-main\n---\n## Goal\nok\n",
        )
        .unwrap();
        assert_eq!(
            repo.retarget_cut_start(&cut, "task/into-main", true)
                .as_deref(),
            Some("main")
        );
        assert_eq!(repo.retarget_cut_start(&cut, "task/into-main", false), None);
    }

    /// A stacked pull request that merged into its parent's branch has not
    /// landed yet when that parent's own pull request merged afterwards and
    /// its branch went: the work is where the parent landed. A task closed
    /// with nothing to hand over hands on the same, whether it was cut while
    /// its own dependency's pull request was still open or not.
    #[cfg(unix)]
    #[test]
    fn a_merged_chain_is_followed_to_where_it_finally_landed() {
        let (_origin, work, _base_guard) = fixture("merged-chain-landing");
        let (repo, _home) = discover_registered(&work).unwrap();
        archive_done(&repo, "a", 2, "starts_from: main\n");
        archive_done(&repo, "b", 2, "depends_on: [a]\nstarts_from: task/a\n");
        archive_done(&repo, "empty", 0, "depends_on: [a]\nstarts_from: task/a\n");
        let gh = stub_gh(
            &work,
            "merged-chain",
            "case \"$4\" in\n\
             task/a) echo '[{\"number\":1,\"state\":\"MERGED\",\"baseRefName\":\"main\"}]';;\n\
             task/b) echo '[{\"number\":2,\"state\":\"MERGED\",\"baseRefName\":\"task/a\"}]';;\n\
             *) echo '[]';;\n\
             esac",
        );
        let _gh = crate::platform::GhOverride::new(&gh);

        assert_eq!(repo.dependency_branch("b").unwrap(), "main", "b's work");
        assert_eq!(repo.dependency_start("b").unwrap(), "main");
        assert_eq!(repo.dependency_branch("empty").unwrap(), "main", "empty");
        assert_eq!(repo.dependency_start("empty").unwrap(), "main");
    }

    /// A dependent already cut from its parent's branch is moved to where the
    /// parent's pull request merged as soon as that branch is gone from
    /// `origin`, even when GitHub was asked about the parent a moment before,
    /// while its pull request was still open. GitHub deletes the head branch
    /// on merge, so a dependent left on it would open its pull request
    /// against a branch that no longer exists.
    #[cfg(unix)]
    #[test]
    fn a_dependent_is_moved_off_a_parent_branch_deleted_right_after_its_merge() {
        let (origin, work, _base_guard) = fixture("merged-parent-quick-merge");
        let (repo, _home) = discover_registered(&work).unwrap();
        archive_done(&repo, "a", 2, "starts_from: main\n");
        git(&work, &["branch", "task/a"]);
        git(&work, &["push", "-q", "origin", "task/a"]);
        let merged = work.join("a-merged");
        let gh = stub_gh(
            &work,
            "quick-merge",
            &format!(
                "if [ -e '{}' ]; then\n\
                 echo '[{{\"number\":1,\"state\":\"MERGED\",\"baseRefName\":\"main\"}}]'\n\
                 else\n\
                 echo '[{{\"number\":1,\"state\":\"OPEN\",\"baseRefName\":\"main\"}}]'\n\
                 fi",
                merged.display()
            ),
        );
        let _gh = crate::platform::GhOverride::new(&gh);
        let cut = Task::parse(
            PathBuf::from("cut.md"),
            "---\nid: cut\nstage: handover\ndepends_on: [a]\n\
             starts_from: task/a\n---\n## Goal\nok\n",
        )
        .unwrap();

        // While the pull request is open and the branch exists, the dependent
        // stays where it is.
        assert_eq!(repo.retarget_cut_start(&cut, "task/a", true), None);

        // The pull request merges and GitHub deletes its head branch.
        std::fs::write(&merged, "").unwrap();
        git(&origin, &["branch", "-q", "-D", "task/a"]);
        git(&work, &["branch", "-q", "-D", "task/a"]);

        assert_eq!(
            repo.retarget_cut_start(&cut, "task/a", true).as_deref(),
            Some("main")
        );
    }

    /// The walk along a chain of merged pull requests drops a kept "open"
    /// answer for every branch it meets that `origin` no longer has, not only
    /// for the first. `a` merged into `task/p`, and `p` merged into `main`
    /// with its head branch deleted, after an ask that found `p` open: the
    /// landing is `main`, not the deleted `task/p`.
    #[cfg(unix)]
    #[test]
    fn a_landing_walk_passes_a_deleted_branch_kept_as_open() {
        let (origin, work, _base_guard) = fixture("merged-parent-walk");
        let (repo, _home) = discover_registered(&work).unwrap();
        git(&work, &["branch", "task/p"]);
        git(&work, &["push", "-q", "origin", "task/p"]);
        let merged = work.join("p-merged");
        let gh = stub_gh(
            &work,
            "walk",
            &format!(
                "case \"$4\" in\n\
                 task/a) echo '[{{\"number\":1,\"state\":\"MERGED\",\"baseRefName\":\"task/p\"}}]';;\n\
                 *) if [ -e '{}' ]; then\n\
                 echo '[{{\"number\":2,\"state\":\"MERGED\",\"baseRefName\":\"main\"}}]'\n\
                 else\n\
                 echo '[{{\"number\":2,\"state\":\"OPEN\",\"baseRefName\":\"main\"}}]'\n\
                 fi;;\n\
                 esac",
                merged.display()
            ),
        );

        assert_eq!(
            repo.merged_landing(&gh, "task/a", None).as_deref(),
            Some("task/p")
        );

        std::fs::write(&merged, "").unwrap();
        git(&origin, &["branch", "-q", "-D", "task/p"]);

        assert_eq!(
            repo.merged_landing(&gh, "task/a", None).as_deref(),
            Some("main")
        );
    }

    /// A kept "open" answer is not asked again while the parent's branch is
    /// still on `origin`, however often the retarget is asked: the check for a
    /// deleted branch must cost a `git ls-remote`, never a `gh` call.
    #[cfg(unix)]
    #[test]
    fn a_kept_open_answer_is_kept_while_the_parent_branch_is_on_origin() {
        let (_origin, work, _base_guard) = fixture("merged-parent-kept");
        let (repo, _home) = discover_registered(&work).unwrap();
        archive_done(&repo, "a", 2, "starts_from: main\n");
        git(&work, &["branch", "task/a"]);
        git(&work, &["push", "-q", "origin", "task/a"]);
        let asked = work.join("gh-asked");
        let gh = stub_gh(
            &work,
            "counting",
            &format!(
                "echo asked >> '{}'\n\
                 echo '[{{\"number\":1,\"state\":\"OPEN\",\"baseRefName\":\"main\"}}]'",
                asked.display()
            ),
        );
        let _gh = crate::platform::GhOverride::new(&gh);
        let cut = Task::parse(
            PathBuf::from("cut.md"),
            "---\nid: cut\nstage: handover\ndepends_on: [a]\n\
             starts_from: task/a\n---\n## Goal\nok\n",
        )
        .unwrap();

        for _ in 0..5 {
            assert_eq!(repo.retarget_cut_start(&cut, "task/a", true), None);
        }

        assert_eq!(std::fs::read_to_string(&asked).unwrap().lines().count(), 1);
    }

    /// In a chain `a -> b -> c` where `b` closes with nothing to hand over,
    /// `c` is cut from where `b` stood, which is `a`'s branch: `a`'s work is
    /// not on `main` yet. It records the chain's base, which is where `a`
    /// started. A dependent already cut from `b`'s dead branch is retargeted
    /// the same way, and one a person pointed elsewhere is not.
    #[cfg(unix)]
    #[test]
    fn a_closed_dependency_in_a_chain_hands_on_where_it_stood() {
        let (_origin, work, _base_guard) = fixture("closed-dependency-chain");
        let (repo, _home) = discover_registered(&work).unwrap();
        archive_done(&repo, "a", 2, "starts_from: main\n");
        archive_done(&repo, "b", 0, "depends_on: [a]\nstarts_from: main\n");
        archive_done(&repo, "b-uncut", 0, "depends_on: [a]\n");
        let none = stub_gh(&work, "none", "echo '[]'");
        // `closed_dependency_base` and the retargets below ask the `gh` the
        // environment names. Held, so a test that stands its own stub in for
        // it cannot answer for this one.
        let _gh = crate::platform::GhOverride::new(&none);

        assert_eq!(repo.closed_dependency_base("a"), None);
        for id in ["b", "b-uncut"] {
            assert_eq!(
                repo.closed_dependency_base(id).as_deref(),
                Some("task/a"),
                "{id}: c is cut from a's branch, not from b's recorded start"
            );
        }
        assert_eq!(repo.dependency_branch("b").unwrap(), "task/a");
        assert_eq!(
            repo.dependency_start_asking("b", &none, true, 0).unwrap(),
            "main"
        );

        let mut c = Task::parse(
            PathBuf::from("c.md"),
            "---\nid: c\nstage: handover\ndepends_on: [b]\nstarts_from: task/b\n---\n## Goal\nok\n",
        )
        .unwrap();
        // `b` has an empty patch, so no pull request is asked about.
        let retargeted = repo.retarget_cut_start(&c, "task/b", true);
        let elsewhere = repo.retarget_cut_start(&c, "somewhere-else", true);
        c.front.depends_on.clear();
        let none_dep = repo.retarget_cut_start(&c, "task/b", true);

        assert_eq!(retargeted.as_deref(), Some("main"));
        assert_eq!(elsewhere, None);
        assert_eq!(none_dep, None);
    }

    /// In a chain `a -> b -> c` where `a` and `b` walked past the `last:` step,
    /// each with commits and no pull request, a dependent is cut from its
    /// parent's own branch, so the chain's one pull request carries every
    /// task's commits, and records the parent's `starts_from`, so that pull
    /// request opens against the chain's base. A parent that has commits is
    /// never handed on as its own base, whatever GitHub knows about its branch.
    #[cfg(unix)]
    #[test]
    fn a_dependent_is_cut_from_its_parents_branch_when_the_parent_opened_no_pull_request() {
        let (_origin, work, _base_guard) = fixture("dependent-cut-from-parent");
        let (repo, _home) = discover_registered(&work).unwrap();
        archive_done(&repo, "a", 2, "starts_from: main\n");
        archive_done(&repo, "b", 2, "depends_on: [a]\nstarts_from: main\n");
        let none = stub_gh(&work, "no-pull-requests", "echo '[]'");

        // The stub is what makes this fail on the old rule, which asked `gh`
        // and, hearing of no pull request, handed the base on instead.
        let (from_a, from_b) = {
            let _gh = crate::platform::GhOverride::new(&none);
            (repo.dependency_branch("a"), repo.dependency_branch("b"))
        };

        assert_eq!(from_a.unwrap(), "task/a", "b is cut from a's branch");
        assert_eq!(from_b.unwrap(), "task/b", "c is cut from b's branch");
        for id in ["a", "b"] {
            assert_eq!(
                repo.dependency_start_asking(id, &none, true, 0).unwrap(),
                "main",
                "{id}'s dependent still opens against the chain's base"
            );
        }
    }

    /// A task cut without the commits of its first dependency is missing
    /// them only when that dependency opened no pull request. A healthy
    /// chain, a parent whose pull request is open, a parent with an empty
    /// patch and an uncut task are fine, `gh` failing is not an answer, and
    /// the check passes once the dependency's branch is merged in.
    #[cfg(unix)]
    #[test]
    fn a_cut_task_missing_the_commits_of_a_parent_with_no_pull_request_is_found() {
        let (_origin, work, _base_guard) = fixture("parent-work-missing");
        let (repo, _home) = discover_registered(&work).unwrap();
        for id in ["a", "empty"] {
            git(&work, &["branch", &format!("task/{id}")]);
        }
        git(&work, &["switch", "-q", "task/a"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "a's work"]);
        git(&work, &["switch", "-q", "plan/x"]);
        git(&work, &["branch", "task/b"]);
        git(&work, &["branch", "task/healthy", "task/a"]);
        archive_done(&repo, "a", 2, "");
        archive_done(&repo, "empty", 0, "");
        let child = |id: &str, dep: &str| {
            Task::parse(
                PathBuf::from(format!("{id}.md")),
                &format!(
                    "---\nid: {id}\nstage: implement\nbranch: task/{id}\nbase: main\n\
                     depends_on: [{dep}]\n---\n## Goal\nok\n"
                ),
            )
            .unwrap()
        };
        let none = stub_gh(&work, "none", "echo '[]'");
        let some = stub_gh(&work, "some", "echo '[{\"number\": 7}]'");
        let broken = stub_gh(&work, "broken", "exit 1");

        // Local facts alone settle these, so `broken` is never consulted.
        assert_eq!(
            repo.parent_work_asking(&child("healthy", "a"), &broken),
            ParentWork::Inside {
                tip: git(&work, &["rev-parse", "task/a"]).trim().to_string()
            },
            "the parent's tip is inside the task's branch"
        );
        let b = child("b", "empty");
        assert_eq!(
            repo.parent_work_asking(&b, &none),
            ParentWork::Fine,
            "an empty patch has nothing to hand over"
        );
        assert_eq!(
            repo.parent_work_asking(&child("uncut", "a"), &none),
            ParentWork::Fine,
            "an uncut task has no branch to lack anything"
        );
        let b = child("b", "a");
        assert_eq!(
            repo.parent_work_asking(&b, &some),
            ParentWork::Fine,
            "a parent with a pull request is stacked"
        );
        assert_eq!(
            repo.parent_work_asking(&b, &broken),
            ParentWork::Unknown,
            "gh could not say, so the task is held"
        );
        assert_eq!(
            repo.parent_work_asking(&b, &none),
            ParentWork::Missing {
                dependency: "a".into(),
                branch: "task/a".into(),
                task_branch: "task/b".into(),
            }
        );

        // The branch squashed onto the base at handover no longer holds the
        // parent's tip, but the commit the task was cut from does.
        let cut_from = git(&work, &["rev-parse", "task/a"]).trim().to_string();
        let mut squashed = child("squashed", "a");
        git(&work, &["branch", "task/squashed", "plan/x"]);
        assert_eq!(
            repo.parent_work_asking(&squashed, &none),
            ParentWork::Missing {
                dependency: "a".into(),
                branch: "task/a".into(),
                task_branch: "task/squashed".into(),
            },
            "cut from the base, it has no record of the parent's tip"
        );
        squashed.front.base_commit = Some(cut_from);
        assert_eq!(
            repo.parent_work_asking(&squashed, &none),
            ParentWork::Inside {
                tip: git(&work, &["rev-parse", "task/a"]).trim().to_string()
            },
            "cut from the parent, whatever handover did to the branch"
        );

        // A person merges the branch and resumes: nothing is missing, and
        // `gh` is not asked again.
        git(&work, &["switch", "-q", "task/b"]);
        git(&work, &["merge", "-q", "--no-edit", "task/a"]);
        let tip = git(&work, &["rev-parse", "task/a"]).trim().to_string();
        assert_eq!(
            repo.parent_work_asking(&b, &broken),
            ParentWork::Inside { tip: tip.clone() },
            "merged in"
        );

        // Handover squashes the branch onto its base, as `spoolway stack`
        // does: the work stays in the tree and the tip leaves the history.
        let tree = git(&work, &["rev-parse", "task/b^{tree}"])
            .trim()
            .to_string();
        let base = git(&work, &["rev-parse", "plan/x"]).trim().to_string();
        let squashed = git(&work, &["commit-tree", &tree, "-p", &base, "-m", "squash"]);
        git(&work, &["switch", "-q", "plan/x"]);
        git(&work, &["branch", "-f", "task/b", squashed.trim()]);
        let mut b = b;
        assert_eq!(
            repo.parent_work_asking(&b, &none),
            ParentWork::Missing {
                dependency: "a".into(),
                branch: "task/a".into(),
                task_branch: "task/b".into(),
            },
            "ancestry alone no longer shows the work"
        );
        b.front.parent_work_tip = Some(tip);
        assert_eq!(
            repo.parent_work_asking(&b, &none),
            ParentWork::Fine,
            "the recorded tip settles it"
        );
    }

    /// A project with no `origin` has no forge to ask, so a dependency with
    /// commits keeps its branch as the dependent's start, whatever a `gh` that
    /// prints an empty list says.
    #[cfg(unix)]
    #[test]
    fn a_project_with_no_origin_keeps_a_dependency_with_commits_as_the_start() {
        let base = crate::scratch::root("repo-closed-dependency-no-origin");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        crate::scratch::git_init(&base, &["-b", "main"]);
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config: Config::default(),
            home: base.join(".home"),
        };
        archive_done(&repo, "a", 2, "starts_from: main\n");
        let gh = stub_gh(&base, "empty", "echo '[]'");

        assert_eq!(
            repo.dependency_start_asking("a", &gh, true, 0).unwrap(),
            "task/a"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// `retain` sweeps the archive by age with no regard for a queued
    /// dependent still naming the swept task, so a dependent parked for
    /// longer than `retention.days` comes back to find its dependency's file
    /// gone while the branch it has to be cut from is still there. The
    /// branch is what the cut needs; the file only said which one — and with
    /// neither there, the error names both (lifecycle review finding 5).
    #[test]
    fn a_dependency_whose_file_aged_out_of_the_archive_still_resolves_to_its_branch() {
        let (_origin, work, _base_guard) = fixture("dependency-branch-fallback");
        git(&work, &["branch", "task/aged"]);
        let (repo, _home) = discover_registered(&work).unwrap();
        assert!(
            !repo.queue_dir().join("aged.md").exists()
                && !repo.archive_dir().join("aged.md").exists(),
            "the task file is what this test does without"
        );

        assert_eq!(
            repo.dependency_branch("aged").unwrap(),
            "task/aged",
            "the branch is there, so it is what the cut gets"
        );

        let err = repo.dependency_branch("gone").unwrap_err().to_string();
        assert!(
            err.contains("`gone`") && err.contains("`task/gone`"),
            "neither the file nor the branch exists, and the error says which \
             of each it looked for: {err}"
        );
    }

    #[test]
    fn a_repo_with_no_remote_reports_so() {
        let base = crate::scratch::root("repo-test-noremote");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join(crate::config::STATE_DIR)).unwrap();
        git(&base, &["init", "-q", "-b", "work"]);

        let (repo, _home) = discover_registered(&base).unwrap();
        assert!(
            !repo.has_remote(),
            "local-only repos must not attempt a push"
        );
    }

    /// A branch nobody here has ever fetched still answers `git ls-remote`
    /// honestly — the check a base only `origin` has depends on to be
    /// accepted at all, and a name neither place has answers `false`
    /// exactly the same way.
    #[test]
    fn remote_branch_answer_asks_origin_directly_rather_than_a_local_fetch() {
        let (origin, work, _base_guard) = fixture("remote-branch-exists");
        git(&work, &["push", "-q", "origin", "plan/x:main"]);
        git(&origin, &["branch", "task/remote-only", "main"]);
        let (repo, _home) = discover_registered(&work).unwrap();

        assert!(
            repo.remote_branch_answer("task/remote-only") == Some(true),
            "origin has the branch, even though this checkout never fetched it"
        );
        assert!(
            repo.remote_branch_answer("task/nowhere") == Some(false),
            "neither place has this one"
        );
    }

    /// `git ls-remote` reads a bare pattern as a glob matched against the
    /// *tail* of a ref, starting at a `/` boundary — so a name that is a
    /// real branch's own tail, `gh-412-checkout` against a real
    /// `task/gh-412-checkout`, must not read as a match. Passed a full
    /// `refs/heads/<branch>` pattern instead, which only ever matches the
    /// exact ref (review finding 1).
    #[test]
    fn remote_branch_answer_does_not_match_a_real_branchs_own_suffix() {
        let (origin, work, _base_guard) = fixture("remote-branch-suffix");
        git(&work, &["push", "-q", "origin", "plan/x:main"]);
        git(&origin, &["branch", "task/gh-412-checkout", "main"]);
        let (repo, _home) = discover_registered(&work).unwrap();

        assert!(
            repo.remote_branch_answer("gh-412-checkout") == Some(false),
            "`gh-412-checkout` is a suffix of the real branch, not the branch itself"
        );
        assert_eq!(
            repo.remote_branch_answer("task/gh-412-checkout"),
            Some(true)
        );
    }

    /// One `git ls-remote` lists every branch `origin` has, each under its
    /// whole name: a branch that is only the tail of a real one is not in it.
    #[test]
    fn remote_heads_answer_lists_every_branch_by_its_whole_name() {
        let (origin, work, _base_guard) = fixture("remote-heads-set");
        git(&work, &["push", "-q", "origin", "plan/x:main"]);
        git(&origin, &["branch", "task/gh-412-checkout", "main"]);
        git(&origin, &["branch", "task/other", "main"]);
        let (repo, _home) = discover_registered(&work).unwrap();

        let heads = repo.remote_heads_answer().unwrap();

        assert_eq!(
            heads.into_iter().collect::<Vec<_>>(),
            ["main", "task/gh-412-checkout", "task/other"]
        );
    }

    /// An `origin` whose transport never answers — an ssh command named by
    /// `core.sshCommand` that sits for half a minute — is given up on, and
    /// the ask reports that it could not be asked rather than waiting the
    /// transport out. Without the bound the dispatcher's pass would stand
    /// still behind one task's slow remote.
    #[test]
    fn remote_branch_answer_gives_up_on_a_transport_that_never_answers() {
        use std::os::unix::fs::PermissionsExt;

        // `GIT_SSH_COMMAND` and `GIT_SSH` outrank `core.sshCommand`, so with
        // either set the fake transport never runs. They cannot be removed
        // here, since the environment is shared with every concurrent test.
        for var in ["GIT_SSH_COMMAND", "GIT_SSH"] {
            if std::env::var_os(var).is_some() {
                eprintln!("skipped: {var} is set and outranks the core.sshCommand under test");
                return;
            }
        }
        let (_origin, work, _base_guard) = fixture("remote-branch-hung");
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
        git(
            &work,
            &[
                "remote",
                "set-url",
                "origin",
                "ssh://spoolway-test.invalid/x.git",
            ],
        );
        git(
            &work,
            &["config", "core.sshCommand", script.to_str().unwrap()],
        );
        let (repo, _home) = discover_registered(&work).unwrap();

        assert_eq!(repo.remote_branch_answer("task/remote-only"), None);

        assert!(
            started.exists(),
            "the ask went through the person's own core.sshCommand"
        );
        assert!(
            !finished.exists(),
            "the ask returned while the transport was still running, not after it"
        );
    }

    /// A workspace holds this checkout's repository when any of its clone
    /// entries shares this checkout's root commit — not only the first. A
    /// `git clone` of a local checkout agrees on the root commit even though
    /// its `origin` is that checkout's path. An unrelated repository agrees
    /// on nothing, and a checkout with no commits matches no workspace and
    /// may move only into one that records no root commit either.
    #[test]
    fn a_workspace_holds_this_repository_when_any_clone_shares_its_root_commit() {
        let (home, _home_guard) = scratch_home("holds-repository");
        let parent = crate::scratch::root("holds-repository");
        let commit = |dir: &Path, message: &str| {
            run(
                dir,
                "git",
                &["commit", "--allow-empty", "-q", "-m", message],
            )
            .unwrap();
        };
        let first = parent.join("api");
        let unrelated = parent.join("other");
        let third = parent.join("third");
        let empty = parent.join("empty");
        for dir in [&first, &unrelated, &third, &empty] {
            std::fs::create_dir_all(dir).unwrap();
            crate::scratch::git_init(dir, &["-b", "main"]);
        }
        commit(&first, "root");
        commit(&unrelated, "another root");
        commit(&third, "a third root");
        let local = parent.join("api-review");
        run(
            &parent,
            "git",
            &[
                "clone",
                "-q",
                first.to_str().unwrap(),
                local.to_str().unwrap(),
            ],
        )
        .unwrap();

        crate::platform::test_home::with_home(&home, || {
            // The unrelated repository is the workspace's first entry, and
            // the clone of `first` only its second.
            let created = create_workspace(&unrelated).unwrap();
            let name = created
                .workspace
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            // Listed straight into the file: `join_workspace` refuses to
            // put a clone of one repository into another's workspace, and
            // this needs exactly that mix.
            let record = created.workspace.join(BINDING_FILE);
            let mut parsed: WorkspaceToml =
                toml::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
            parsed.clones.push(CloneEntry {
                root: local.clone(),
                dispatcher: "api-review".into(),
                root_commit: root_commit(&local),
            });
            write_workspace(&created.workspace, &parsed).unwrap();
            let summary = workspaces()
                .into_iter()
                .find(|workspace| workspace.name == name)
                .unwrap();

            let mine = root_commit(&first);
            assert!(
                summary.holds_repository_of(&first, mine.as_deref()),
                "the second entry's root commit counts"
            );
            assert!(summary.may_move_into(&first, mine.as_deref()));

            create_workspace(&third).unwrap();
            let only_unrelated = workspaces()
                .into_iter()
                .find(|workspace| workspace.name != name)
                .unwrap();
            assert!(
                !only_unrelated.holds_repository_of(&first, mine.as_deref()),
                "a workspace of another repository is not this one"
            );
            assert!(!only_unrelated.may_move_into(&first, mine.as_deref()));

            assert_eq!(root_commit(&empty), None);
            assert!(!summary.holds_repository_of(&empty, None));
            assert!(
                !summary.may_move_into(&empty, None),
                "a checkout with no root commit cannot move into a workspace that records one"
            );
        });
        let _ = std::fs::remove_dir_all(&parent);
    }

    /// The mockup's own example: a path under home prints as `~/…`, and one
    /// outside it prints unchanged.
    #[test]
    fn shorten_home_rewrites_only_a_path_actually_under_it() {
        let home = crate::scratch::root("repo-test-shorten-home");
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();

        crate::platform::test_home::with_home(&home, || {
            assert_eq!(
                shorten_home(&home.join("worktrees/spoolway/feature")),
                "~/worktrees/spoolway/feature"
            );
            assert_eq!(shorten_home(&home), "~");
            assert_eq!(
                shorten_home(Path::new("/elsewhere/project")),
                "/elsewhere/project"
            );
        });
    }

    /// `byproduct_dirs` is `retain`'s sweep's whole map of what it may
    /// delete under the home — see its own doc. A composed system prompt is a byproduct;
    /// the project's own tracked prompt templates under `checkout` are not,
    /// and must never be swept.
    #[test]
    fn byproduct_dirs_names_the_composed_prompt_dir_not_the_tracked_templates() {
        let base = crate::scratch::root("repo-test-byproduct-dirs");
        let _ = std::fs::remove_dir_all(&base);
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            checkout: base.to_path_buf(),
            root: base.to_path_buf(),
            config: crate::config::Config::default(),
            home: base.join(".home"),
        };

        let dirs = repo.byproduct_dirs();
        assert!(
            dirs.contains(&repo.system_prompts_dir()),
            "the sweep must reach composed system prompts"
        );
        assert!(
            !dirs.contains(&repo.prompts_dir()),
            "the sweep must never reach the checkout's own tracked prompt templates"
        );
        assert!(
            !dirs.contains(&repo.overrides_dir()),
            "the sweep must never reach the patch layer"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// The bug as reported: on a branch without `.spoolway/`, the ancestor
    /// walk climbed out of the checkout, found the global `~/.spoolway/`
    /// under `$HOME`, and called `$HOME` the project — so `queue add` wrote
    /// into `~/.spoolway/<user>/`. The global state root is never a
    /// project's `.spoolway`, and `~/.spoolway` itself is never a project.
    #[test]
    fn the_global_state_root_is_never_taken_for_a_project() {
        let (home, _home_guard) = scratch_home("global-state-root");
        let state_root = home.join(crate::config::STATE_DIR);
        // `~/.spoolway/.spoolway/` too, so the walk is tested against both
        // readings: `$HOME` as a root, and `~/.spoolway` as one.
        let inside = state_root.join(crate::config::STATE_DIR).join("deep");
        std::fs::create_dir_all(&inside).unwrap();

        // `Repo::root` rather than `Repo::discover`, because the walk is what
        // the bug was about and the walk is all this can assert everywhere.
        // On Windows the scratch root sits inside the real user profile, so an
        // ancestor above the scratch `$HOME` may carry a `.spoolway` of its
        // own and finding it is not this walk misbehaving.
        let found = crate::platform::test_home::with_home(&home, || Repo::root(&inside, None));
        match &found {
            // Nothing above carries a `.spoolway`: the walk fell all the way
            // through, which is the answer wherever the scratch tree is not
            // nested inside another project.
            Err(err) => {
                let said = format!("{err:#}");
                assert!(
                    said.contains("no spoolway project found"),
                    "the walk must fall through to the not-found error: {said}"
                );
            }
            // It stopped somewhere above. That is allowed — but never at
            // `$HOME` and never at `~/.spoolway`, which is the whole bug.
            Ok(root) => {
                assert_ne!(root, &home, "$HOME is never a project");
                assert_ne!(root, &state_root, "~/.spoolway is never a project");
            }
        }
        assert!(
            !state_root.join(home.file_name().unwrap()).exists(),
            "nothing may be created under the state root for a misread project"
        );
    }

    /// A checkout on a branch without `.spoolway/` must not find one above
    /// the repository — the walk is bounded at git's toplevel — and must not
    /// quietly fall back to the toplevel with a default config either, which
    /// is the other half of how a stray project came to exist.
    #[test]
    fn the_ancestor_walk_stops_at_the_git_toplevel() {
        let base = crate::scratch::root("repo-test-walk-bound");
        let _ = std::fs::remove_dir_all(&base);
        // A `.spoolway/` above the repository, where the old walk found it.
        std::fs::create_dir_all(base.join(crate::config::STATE_DIR)).unwrap();
        let work = base.join("work");
        let sub = work.join("src");
        std::fs::create_dir_all(&sub).unwrap();
        git(&work, &["init", "-q", "-b", "bare"]);

        let (home, _home_guard) = scratch_home("walk-bound");
        let err = crate::platform::test_home::with_home(&home, || Repo::discover(&sub))
            .expect_err("a repository with no .spoolway/ is not a project");
        let said = format!("{err:#}");
        assert!(
            said.contains("no spoolway project found") && said.contains("spoolway init"),
            "{said}"
        );
        assert!(
            !home.join(crate::config::STATE_DIR).exists(),
            "no state directory may be created for a repository that is not a project"
        );
    }

    /// A `.spoolway/` below the top of the repo is not a project of its own:
    /// the walk up from inside it used to take it for the root, a second one
    /// for the same clone. It is refused by name, with the place the setup
    /// belongs, and nothing is created for it.
    #[test]
    fn a_setup_below_the_top_of_the_repo_is_refused_by_name() {
        let base = crate::scratch::root("repo-test-nested-setup");
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("work");
        let nested = work.join("vendor").join(crate::config::STATE_DIR);
        std::fs::create_dir_all(nested.join("deeper")).unwrap();
        std::fs::write(nested.join("config.toml"), "").unwrap();
        git(&work, &["init", "-q", "-b", "main"]);

        let (home, _home_guard) = scratch_home("nested-setup");
        let inside = work.join("vendor").join("src");
        std::fs::create_dir_all(&inside).unwrap();
        let err = crate::platform::test_home::with_home(&home, || Repo::discover(&inside))
            .expect_err("a setup below the top of the repo is not a root");
        let said = format!("{err:#}");
        let top = work.canonical().unwrap();
        assert!(
            said.contains(&format!("{}", top.join("vendor/.spoolway").display()))
                && said.contains("is not at the top of the repo")
                && said.contains(&format!("{}", top.join(".spoolway").display())),
            "{said}"
        );
        assert!(
            !home.join(crate::config::STATE_DIR).exists(),
            "no state directory may be created for the refused setup"
        );

        // `init` asks for the same fact before it writes, from the top.
        let said = format!("{:#}", refuse_nested_setup(&top).unwrap_err());
        assert!(
            said.contains("vendor/.spoolway is not at the top"),
            "{said}"
        );
        // A top-level setup alone is the ordinary project.
        let plain = base.join("plain");
        std::fs::create_dir_all(plain.join(crate::config::STATE_DIR)).unwrap();
        std::fs::write(plain.join(crate::config::STATE_DIR).join("config.toml"), "").unwrap();
        git(&plain, &["init", "-q", "-b", "main"]);
        refuse_nested_setup(&plain.canonical().unwrap()).unwrap();
    }

    /// A linked worktree on a branch that carries no `.spoolway/` reads the
    /// main checkout's setup. The `checkout:` line names the main checkout,
    /// because that is whose setup was read, and `borrowed` is what `sync`
    /// refuses on.
    #[test]
    fn a_worktree_with_no_setup_reads_the_main_checkouts_and_says_so() {
        let (_origin, work, _base_guard) = fixture("borrowed");
        let wt = work.parent().unwrap().join("bare-wt");
        git(
            &work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/bare",
                wt.to_str().unwrap(),
            ],
        );
        git(&wt, &["rm", "-q", "-r", crate::config::STATE_DIR]);
        git(&wt, &["commit", "-q", "-m", "drop the setup"]);

        let (repo, _home) = discover_registered_as(&work, &wt).unwrap();
        assert!(repo.borrowed);
        assert_eq!(repo.root.canonical().unwrap(), work.canonical().unwrap());
        assert_eq!(repo.checkout, repo.root);
        let note = repo
            .checkout_note()
            .unwrap()
            .expect("the main checkout's setup was read, and the line says so");
        assert_eq!(note.path.canonical().unwrap(), work.canonical().unwrap());
        assert_eq!(note.branch.as_deref(), Some("plan/x"));

        git(
            &work,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
    }

    /// A `--separate-git-dir` whose directory is itself named `.git` makes
    /// git read the folder above it as a checkout too. Both the main checkout
    /// and its linked worktrees must still resolve to the checkout `init`
    /// recorded.
    #[test]
    fn a_separate_git_dir_named_dot_git_still_resolves_to_the_checkout() {
        let base = crate::scratch::root("repo-test-separate-dot-git");
        let _ = std::fs::remove_dir_all(&base);
        let git_dir = base.join("gitdirs").join("foo").join(".git");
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
        let wt = base.join("wt");
        git(
            &work,
            &["worktree", "add", "-q", "-b", "b", wt.to_str().unwrap()],
        );
        stamped_id(&work.canonical().unwrap()).unwrap(); // stands in for `spoolway init`

        for from in [&work, &wt] {
            assert_eq!(
                main_checkout(from).unwrap().canonical().unwrap(),
                work.canonical().unwrap(),
                "from {from:?}"
            );
        }
    }

    /// A home-mode clone keeps its setup in a workspace, so a `.spoolway/`
    /// tracked below its top is not a reason to refuse `init` again.
    #[test]
    fn a_listed_clone_may_keep_a_setup_below_its_top() {
        let base = crate::scratch::root("repo-test-nested-home-mode");
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("work");
        std::fs::create_dir_all(work.join("fixtures").join(crate::config::STATE_DIR)).unwrap();
        std::fs::write(work.join("fixtures/.spoolway/config.toml"), "").unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        let top = work.canonical().unwrap();
        let fake_home = base.join("realhome");

        crate::platform::test_home::with_home(&fake_home, || {
            refuse_nested_setup(&top).expect_err("no setup of its own yet");
            let clone = create_workspace(&top).unwrap();
            std::fs::create_dir_all(clone.config_dir()).unwrap();
            refuse_nested_setup(&top).expect("the workspace's setup is the top's");
        });
    }

    /// A folder name ending in a space is part of the name. Trimming git's
    /// answer took it off, so the repo was read as a folder that does not
    /// exist.
    #[test]
    fn a_trailing_space_in_the_repo_path_is_kept() {
        assert_eq!(git_path("/work/app \n"), PathBuf::from("/work/app "));
        assert_eq!(git_path("/work/app \r\n"), PathBuf::from("/work/app "));
        assert_eq!(git_path("/work/app"), PathBuf::from("/work/app"));

        let base = crate::scratch::root("repo-test-trailing-space");
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("app ");
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        assert_eq!(toplevel_raw(&work).unwrap(), work.canonical().unwrap());
        assert_eq!(git_toplevel(&work).unwrap(), work.canonical().unwrap());
        assert_eq!(
            common_git_dir(&work).unwrap().unwrap(),
            work.join(".git").canonical().unwrap()
        );
    }

    /// A project nobody has ever bound is not refused any more — the
    /// registration guard `claim`/`registered` used to insist on is gone,
    /// and this is acceptance criterion 7 of `binding-record`: nothing
    /// records this checkout anywhere, it carries no stamp, so it binds
    /// itself and proceeds.
    #[test]
    fn discovery_binds_a_project_nobody_has_bound_before() {
        let (_origin, work, _base_guard) = fixture("unbound");
        let (home, _home_guard) = scratch_home("unbound");

        let repo = crate::platform::test_home::with_home(&home, || Repo::discover(&work))
            .expect("a project with no home yet binds itself and proceeds");
        assert_eq!(repo.root.canonical().unwrap(), work.canonical().unwrap());
        assert!(
            repo.home.join(crate::repo::BINDING_FILE).is_file(),
            "the fresh binding is on disk"
        );
        assert!(
            std::fs::read_to_string(work.join(".git").join("spoolway-id")).is_ok(),
            "the checkout was stamped as part of binding itself"
        );
    }

    /// A plain git checkout, no `.spoolway/` and no commit needed — `bind`
    /// only ever reads and writes its own stamp and its home's record, so
    /// the lighter fixture the seven-state tests below share is enough.
    fn bind_fixture(name: &str) -> crate::scratch::ScratchRoot {
        let root = crate::scratch::root(&format!("bind-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "plan/demo"]);
        root
    }

    /// Criterion 1: a valid stamp whose home already records this exact
    /// checkout proceeds, unchanged — the second of two calls changes
    /// nothing on disk.
    #[test]
    fn bind_criterion_1_an_already_correct_binding_proceeds_unchanged() {
        let work = bind_fixture("criterion-1");
        let (home, _home_guard) = scratch_home("criterion-1");
        crate::platform::test_home::with_home(&home, || {
            let first = bind(&work).unwrap();
            let record_before = std::fs::read_to_string(first.join(BINDING_FILE)).unwrap();
            let second = bind(&work).unwrap();
            assert_eq!(first, second);
            assert_eq!(
                std::fs::read_to_string(second.join(BINDING_FILE)).unwrap(),
                record_before,
                "an already-correct binding must not be rewritten"
            );
        });
    }

    /// Criterion 1's other half: the record naming this exact checkout is
    /// not enough on its own — the id it recorded has to agree with the
    /// stamp too, or a hand-edited stamp (or a hand-edited record) would
    /// proceed silently on a disagreement between the two files that must
    /// agree, exactly the failure the Goal names by name.
    #[test]
    fn bind_criterion_1_a_matching_root_but_a_disagreeing_id_refuses() {
        let work = bind_fixture("criterion-1b");
        let (home, _home_guard) = scratch_home("criterion-1b");
        let err = crate::platform::test_home::with_home(&home, || {
            let bound_home = bind(&work).unwrap();
            // The home's own directory name (and so the checkout's real
            // stamp) never changes here — only the `id` field inside
            // `project.toml`, hand-edited to something else. That is the
            // one way `binding.root == root` and `binding.id != id` can
            // happen at all: a home's directory is always named after the
            // id any *freshly written* record there carries, so only a
            // record tampered with after the fact can disagree with it.
            write_binding(
                &bound_home,
                &Binding {
                    id: "zzzzzz".to_string(),
                    root: work.canonical().unwrap(),
                    root_commit: None,
                    source: None,
                },
            )
            .unwrap();
            bind(&work)
        })
        .expect_err("a root match with a disagreeing id must not proceed silently");
        let said = format!("{err:#}");
        assert!(said.contains("disagree about this checkout's id"), "{said}");
        assert!(said.contains(".git"), "names the stamp file: {said}");
        assert!(
            said.contains("project.toml"),
            "names the record file: {said}"
        );
        assert!(said.contains("delete"), "{said}");
    }

    /// Criterion 2: a home recording a checkout that is gone updates the
    /// record to this one instead of refusing over a claim nothing can
    /// still make.
    #[test]
    fn bind_criterion_2_a_home_recording_a_gone_checkout_moves_to_this_one() {
        let base = crate::scratch::root("bind-criterion-2");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let before = base.join("before");
        std::fs::create_dir_all(&before).unwrap();
        crate::scratch::git_init(&before, &["-b", "plan/demo"]);
        let (home, _home_guard) = scratch_home("criterion-2");

        crate::platform::test_home::with_home(&home, || {
            let bound_home = bind(&before).unwrap();
            let after = base.join("after");
            std::fs::rename(&before, &after).unwrap();

            let resolved = bind(&after).unwrap();
            assert_eq!(resolved, bound_home, "the same home, now updated");
            let binding: Binding =
                toml::from_str(&std::fs::read_to_string(bound_home.join(BINDING_FILE)).unwrap())
                    .unwrap();
            assert_eq!(binding.root, after.canonical().unwrap());
        });
    }

    /// Criterion 2, the other of its two causes: a home recording a
    /// checkout that still physically exists, but whose own stamp has
    /// since changed to something else — re-stamped by hand — moves to
    /// this one exactly as a gone checkout does. Not reachable through
    /// `rename` the way the first cause is, so this writes the disagreeing
    /// files directly.
    #[test]
    fn bind_criterion_2_the_other_cause_a_checkout_that_no_longer_carries_the_id_moves_to_this_one()
    {
        let base = crate::scratch::root("bind-criterion-2b");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let (home, _home_guard) = scratch_home("criterion-2b");

        // The checkout the home's record still names — real, and still
        // where it was, but carrying a different id now.
        let old_checkout = base.join("old-checkout");
        std::fs::create_dir_all(&old_checkout).unwrap();
        crate::scratch::git_init(&old_checkout, &["-b", "plan/demo"]);

        // The checkout actually carrying the id the home is keyed on.
        let new_checkout = base.join("new-checkout");
        std::fs::create_dir_all(&new_checkout).unwrap();
        crate::scratch::git_init(&new_checkout, &["-b", "plan/demo"]);

        crate::platform::test_home::with_home(&home, || {
            stamp_over(&old_checkout, "aaaaaa").unwrap();
            stamp_over(&new_checkout, "bbbbbb").unwrap();
            let home_dir = crate::mux::project_home(&new_checkout).unwrap();
            write_binding(
                &home_dir,
                &Binding {
                    id: "bbbbbb".to_string(),
                    root: old_checkout.canonical().unwrap(),
                    root_commit: None,
                    source: None,
                },
            )
            .unwrap();

            let resolved = bind(&new_checkout).unwrap();
            assert_eq!(resolved, home_dir);
            let binding: Binding =
                toml::from_str(&std::fs::read_to_string(home_dir.join(BINDING_FILE)).unwrap())
                    .unwrap();
            assert_eq!(binding.root, new_checkout.canonical().unwrap());
            assert_eq!(binding.id, "bbbbbb");
        });
    }

    /// Criterion 3: a home recording a checkout that still exists and
    /// still carries the same id refuses — two real checkouts sharing one
    /// id is a conflict `bind` cannot settle on its own.
    #[test]
    fn bind_criterion_3_two_checkouts_sharing_one_id_refuses() {
        let base = crate::scratch::root("bind-criterion-3");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let original = base.join("original");
        std::fs::create_dir_all(&original).unwrap();
        crate::scratch::git_init(&original, &["-b", "plan/demo"]);
        let (home, _home_guard) = scratch_home("criterion-3");

        let err = crate::platform::test_home::with_home(&home, || {
            bind(&original).unwrap();
            // A `cp -r` carries `.git` with it, so the copy stamps the same
            // id — the exact scenario the task's own mockup draws.
            let copy = base.join("copy");
            copy_dir(&original, &copy);
            bind(&copy)
        })
        .expect_err("two real checkouts must not both bind to the one home");
        let said = format!("{err:#}");
        assert!(said.contains("two checkouts carry the id"), "{said}");
        assert!(said.contains("delete"), "{said}");
    }

    /// A real failure reading the recorded checkout's own stamp — a
    /// permissions problem here, a corrupt repository in general — must
    /// refuse rather than being read the same as "no longer carries the
    /// id" and silently taken as licence to transfer the binding: neither
    /// proceeding nor guessing is allowed, only recording a move whose
    /// cause is actually known (see the task's non-goals).
    #[test]
    fn bind_an_indeterminate_read_of_the_other_checkout_refuses_rather_than_guessing() {
        use std::os::unix::fs::PermissionsExt;

        let base = crate::scratch::root("bind-indeterminate");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let original = base.join("original");
        std::fs::create_dir_all(&original).unwrap();
        crate::scratch::git_init(&original, &["-b", "plan/demo"]);
        let (home, _home_guard) = scratch_home("indeterminate");

        let bound_home = crate::platform::test_home::with_home(&home, || {
            let bound_home = bind(&original).unwrap();
            let copy = base.join("copy");
            copy_dir(&original, &copy);

            // `original`'s own stamp becomes unreadable, not merely absent
            // — a real I/O failure, distinct from every other cause `bind`
            // already tells apart.
            let stamp = original.join(".git").join("spoolway-id");
            let mut perms = std::fs::metadata(&stamp).unwrap().permissions();
            perms.set_mode(0o000);
            std::fs::set_permissions(&stamp, perms).unwrap();

            let err = bind(&copy).expect_err("an unreadable stamp must not be read as stale");
            let said = format!("{err:#}");
            assert!(said.contains("could not tell whether"), "{said}");
            assert!(said.contains(&original.display().to_string()), "{said}");

            // Restored before the rest of cleanup, so a failed assertion
            // above still leaves this directory removable.
            let mut perms = std::fs::metadata(&stamp).unwrap().permissions();
            perms.set_mode(0o644);
            std::fs::set_permissions(&stamp, perms).unwrap();

            bound_home
        });

        // Untouched: the refusal must not have transferred the binding.
        let binding: Binding =
            toml::from_str(&std::fs::read_to_string(bound_home.join(BINDING_FILE)).unwrap())
                .unwrap();
        assert_eq!(binding.root, original.canonical().unwrap());
    }

    /// Criterion 4: a valid stamp, but no home recording it at all — the
    /// home was deleted, or nothing ever bound this checkout to it — must
    /// refuse, naming both files and how to resolve it by hand.
    #[test]
    fn bind_criterion_4_a_valid_stamp_with_no_home_refuses() {
        let work = bind_fixture("criterion-4");
        let (home, _home_guard) = scratch_home("criterion-4");
        let err = crate::platform::test_home::with_home(&home, || {
            // Stamped directly, bypassing `bind` — so a stamp exists but no
            // `project.toml` was ever written for it.
            stamped_id(&work).unwrap();
            bind(&work)
        })
        .expect_err("a stamped checkout with no home behind it must refuse");
        let said = format!("{err:#}");
        assert!(said.contains("no home holds the id"), "{said}");
        assert!(said.contains(".git"), "names the stamp file: {said}");
        assert!(
            said.contains("project.toml"),
            "names the record file: {said}"
        );
        assert!(said.contains("edit that home's own project.toml"), "{said}");
        assert!(said.contains("delete"), "{said}");
    }

    /// Criterion 5: a stamp that is not six lowercase base36 characters
    /// refuses, naming the format rather than treating it as unstamped.
    #[test]
    fn bind_criterion_5_a_malformed_stamp_refuses_naming_the_format() {
        let work = bind_fixture("criterion-5");
        let (home, _home_guard) = scratch_home("criterion-5");
        let git_dir = work.join(".git");
        std::fs::write(git_dir.join("spoolway-id"), "NOT-VALID!!\n").unwrap();

        let err = crate::platform::test_home::with_home(&home, || bind(&work))
            .expect_err("a malformed stamp must be refused, not read as unstamped");
        let said = format!("{err:#}");
        assert!(
            said.contains("not six lowercase letters and digits"),
            "{said}"
        );
        assert!(said.contains("delete"), "{said}");
    }

    /// Criterion 6: no stamp, but some home already records this exact
    /// checkout — the stamp was deleted or never made it into this clone —
    /// refuses rather than silently minting a fresh id that home's record
    /// would then disagree with.
    #[test]
    fn bind_criterion_6_no_stamp_where_a_home_already_records_this_path_refuses() {
        let work = bind_fixture("criterion-6");
        let (home, _home_guard) = scratch_home("criterion-6");
        let err = crate::platform::test_home::with_home(&home, || {
            bind(&work).unwrap();
            std::fs::remove_file(work.join(".git").join("spoolway-id")).unwrap();
            bind(&work)
        })
        .expect_err("a home already records this checkout by path");
        let said = format!("{err:#}");
        assert!(said.contains("no id"), "{said}");
        assert!(
            said.contains("project.toml"),
            "names the record file: {said}"
        );
        assert!(said.contains("restore the stamp"), "{said}");
    }

    /// The re-clone case of criterion 6: the path was deleted and cloned
    /// again, so the stamp is gone but the home still records the path. The
    /// advice depends on the home's recorded first commit — restoring the
    /// stamp attaches the old queue, so it is offered only to a clone of the
    /// repository the home was made for.
    #[test]
    fn bind_criterion_6_checks_the_root_commit_before_advising_a_restore() {
        let commit = |dir: &Path, msg: &str| {
            run(dir, "git", &["commit", "--allow-empty", "-q", "-m", msg]).unwrap();
        };
        let (home, _home_guard) = scratch_home("criterion-6-root-commit");
        let work = bind_fixture("criterion-6-root-commit");
        commit(&work, "first");
        let said = crate::platform::test_home::with_home(&home, || {
            bind(&work).unwrap();
            std::fs::remove_file(work.join(".git").join("spoolway-id")).unwrap();
            format!("{:#}", bind(&work).unwrap_err())
        });
        assert!(
            said.contains("restore the stamp"),
            "same repository: {said}"
        );
        assert!(!said.contains("do not restore"), "same repository: {said}");

        // The path is deleted and a different repository lands on it.
        std::fs::remove_dir_all(&work).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        crate::scratch::git_init(&work, &["-b", "plan/demo"]);
        commit(&work, "unrelated");
        let said = crate::platform::test_home::with_home(&home, || {
            format!("{:#}", bind(&work).unwrap_err())
        });
        assert!(said.contains("do not restore"), "other repository: {said}");
        assert!(
            !said.contains("restore the stamp from the id"),
            "other repository: {said}"
        );
    }

    /// Criterion 7: no stamp, and nothing records this checkout anywhere —
    /// there is nothing to guess, so it binds itself and proceeds. Already
    /// exercised through `Repo::discover` by
    /// `discovery_binds_a_project_nobody_has_bound_before`; this is the
    /// same fact at `bind`'s own level.
    #[test]
    fn bind_criterion_7_nothing_recorded_anywhere_binds_itself() {
        let work = bind_fixture("criterion-7");
        let (home, _home_guard) = scratch_home("criterion-7");
        let bound = crate::platform::test_home::with_home(&home, || bind(&work))
            .expect("nothing recorded anywhere binds itself and proceeds");
        assert!(bound.join(BINDING_FILE).is_file());
        assert!(work.join(".git").join("spoolway-id").is_file());
    }

    /// A clone with no id has no repo-mode home, so a switch to home mode has
    /// no queue to strand: the lookup answers an empty list, not a folder
    /// named after the checkout.
    #[test]
    fn a_checkout_with_no_id_has_no_queued_tasks_to_strand() {
        let work = bind_fixture("queued-no-id");
        let (home, _home_guard) = scratch_home("queued-no-id");
        crate::platform::test_home::with_home(&home, || {
            assert!(repo_mode_queued_tasks(&work).unwrap().is_empty());
            assert!(!crate::mux::state_root().exists());
        });
    }

    /// A read-only bind on a clone nothing has stamped refuses and writes
    /// nothing, in `.git` or under `~/.spoolway`.
    #[test]
    fn a_read_only_bind_on_a_fresh_clone_writes_nothing() {
        let work = bind_fixture("peek-fresh");
        std::fs::create_dir_all(work.join(crate::config::STATE_DIR)).unwrap();
        let (home, _home_guard) = scratch_home("peek-fresh");
        crate::platform::test_home::with_home(&home, || {
            let err = bind_as(&work, Bind::Peek).unwrap_err().to_string();
            assert!(err.contains("no spoolway id"), "{err}");
            assert!(err.contains("`spoolway init`"), "{err}");
            assert!(!crate::mux::state_root().exists());
        });
        let stamped: Vec<_> = std::fs::read_dir(work.join(".git"))
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("spoolway-"))
            .collect();
        assert!(stamped.is_empty(), "{stamped:?}");
    }

    /// The same read-only bind on a moved checkout answers with the home the
    /// record names and leaves the record, and the stale root beside it,
    /// alone. Only a command that needs the home settles the move.
    #[test]
    fn a_read_only_bind_on_a_moved_checkout_finds_the_home_and_rewrites_nothing() {
        let work = bind_fixture("peek-moved");
        let (home, _home_guard) = scratch_home("peek-moved");
        crate::platform::test_home::with_home(&home, || {
            let bound = bind(&work).unwrap();
            let moved = work.with_file_name(format!(
                "{}-moved",
                work.file_name().unwrap().to_string_lossy()
            ));
            std::fs::rename(&*work, &moved).unwrap();
            let moved = moved.canonical().unwrap();
            let record_before = std::fs::read_to_string(bound.join(BINDING_FILE)).unwrap();

            assert_eq!(bind_as(&moved, Bind::Peek).unwrap(), bound);
            assert_eq!(
                std::fs::read_to_string(bound.join(BINDING_FILE)).unwrap(),
                record_before
            );
            std::fs::rename(&moved, &*work).unwrap();
        });
    }

    /// A moved checkout finds its own home — whose queue is in it — and the
    /// record is rewritten to name where it is now, together with the
    /// `spoolway-root` a linked worktree reads, when the id still matches. The
    /// fallback this replaces looked for the basename's folder, which holds
    /// no id and no queue.
    #[test]
    fn a_moved_checkout_finds_its_home_and_the_record_follows_it() {
        let work = bind_fixture("moved");
        let (home, _home_guard) = scratch_home("moved");
        crate::platform::test_home::with_home(&home, || {
            let bound = bind(&work).unwrap();
            std::fs::create_dir_all(bound.join("queue")).unwrap();
            std::fs::write(bound.join("queue").join("t.md"), "---\nid: t\n---\n").unwrap();
            let moved = work.with_file_name(format!(
                "{}-moved",
                work.file_name().unwrap().to_string_lossy()
            ));
            std::fs::rename(&*work, &moved).unwrap();
            let moved = moved.canonical().unwrap();

            let found = bind(&moved).unwrap();
            assert_eq!(found, bound, "the moved clone keeps the home it had");
            assert!(found.join("queue").join("t.md").is_file());
            let record = read_binding(&found).unwrap().unwrap();
            assert_eq!(record.root, moved);
            assert_eq!(
                std::fs::read_to_string(moved.join(".git").join(ROOT_FILE)).unwrap(),
                moved.display().to_string()
            );
            std::fs::rename(&moved, &*work).unwrap();
        });
    }

    /// When `git worktree repair` cannot run, the returned line says so and
    /// names the command to run by hand, with the worktree's path.
    #[test]
    fn a_failed_worktree_repair_names_the_command_to_run_by_hand() {
        let (home, _guard) = scratch_home("repair-fails");
        let worktree = home.join(crate::mux::WORKTREES_DIR).join("task-a2");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: /gone/.git/worktrees/a2\n").unwrap();
        let not_a_checkout = home.join("missing-checkout");

        let note = repair_task_worktrees(&not_a_checkout, &home).expect("a failure is reported");

        assert!(
            note.contains("git worktree repair") && note.contains("task-a2"),
            "the line names the command and the worktree; got: {note}"
        );
    }

    /// A task worktree lives in the project home, which does not move with
    /// the checkout. Rebinding a moved checkout leaves git working inside
    /// every such worktree, so a task parked in one resumes without a manual
    /// `git worktree repair`.
    #[test]
    fn rebinding_a_moved_checkout_leaves_git_working_in_its_task_worktrees() {
        let work = bind_fixture("moved-worktrees");
        let (home, _home_guard) = scratch_home("moved-worktrees");
        crate::platform::test_home::with_home(&home, || {
            std::fs::write(work.join("seed"), "seed\n").unwrap();
            run(&work, "git", &["add", "seed"]).unwrap();
            run(&work, "git", &["commit", "-qm", "seed"]).unwrap();
            let bound = bind(&work).unwrap();
            let worktree = bound.join(crate::mux::WORKTREES_DIR).join("task-a2");
            std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
            run(
                &work,
                "git",
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/a2",
                    &worktree.display().to_string(),
                ],
            )
            .unwrap();

            let moved = work.with_file_name(format!(
                "{}-moved",
                work.file_name().unwrap().to_string_lossy()
            ));
            std::fs::rename(&*work, &moved).unwrap();
            let moved = moved.canonical().unwrap();

            bind(&moved).unwrap();
            let status = run(&worktree, "git", &["status", "--porcelain"]);
            let listed = run(&moved, "git", &["worktree", "list"]).unwrap();
            std::fs::rename(&moved, &*work).unwrap();

            assert!(
                status.is_ok(),
                "git works in the task worktree after the rebind; got {status:?}"
            );
            assert!(
                slashed(&listed).contains(&slashed(worktree.display().to_string())),
                "the moved checkout still lists its task worktree; got:\n{listed}"
            );
        });
    }

    /// A missing `.git/spoolway-label` is written back from the home whose
    /// own record holds this clone's id, so the next command finds the same
    /// home with nothing recovered by hand.
    #[test]
    fn a_missing_label_is_rebuilt_from_the_home_recording_the_id() {
        let work = bind_fixture("label-rebuild");
        let (home, _home_guard) = scratch_home("label-rebuild");
        crate::platform::test_home::with_home(&home, || {
            let bound = bind(&work).unwrap();
            let label_path = work.join(".git").join(LABEL_FILE);
            let label = std::fs::read_to_string(&label_path).unwrap();
            std::fs::remove_file(&label_path).unwrap();

            assert_eq!(bind(&work).unwrap(), bound);
            assert_eq!(std::fs::read_to_string(&label_path).unwrap(), label);
        });
    }

    /// A missing label with no home recording the id is not guessed at from
    /// the checkout's name: the bind refuses, and names the label file.
    #[test]
    fn a_missing_label_with_no_home_recording_the_id_refuses() {
        let work = bind_fixture("label-nowhere");
        let (home, _home_guard) = scratch_home("label-nowhere");
        crate::platform::test_home::with_home(&home, || {
            let bound = bind(&work).unwrap();
            std::fs::remove_file(work.join(".git").join(LABEL_FILE)).unwrap();
            std::fs::remove_dir_all(&bound).unwrap();

            let err = bind(&work).unwrap_err().to_string();
            assert!(err.contains("spoolway-label"), "{err}");
            assert!(
                !work.join(".git").join(LABEL_FILE).exists(),
                "nothing was invented"
            );
        });
    }

    /// `stamped_id` writes the label before the id, so a reader that sees the
    /// id never finds the label missing. Checked by making the label write
    /// fail: the id must not exist afterwards. Written the other way round,
    /// the id would already be down when the label failed.
    #[test]
    fn stamped_id_writes_the_label_before_the_id() {
        let work = bind_fixture("label-first");
        let common = common_git_dir(&work).unwrap().unwrap();
        std::fs::create_dir(common.join(LABEL_FILE)).unwrap();

        assert!(stamped_id(&work).is_err());
        assert!(
            !common.join(ID_FILE).exists(),
            "the id was written before the label"
        );
    }

    /// A reader that finds no stamp while a minter holds the mint lock waits
    /// for the minter and returns its home, instead of minting a second
    /// stamp or refusing the clone. The minter is played by the test thread,
    /// which holds the lock across its writes. The write order inside
    /// `stamped_id` is covered by `stamped_id_writes_the_label_before_the_id`.
    #[test]
    fn a_reader_with_no_stamp_waits_for_a_minter_holding_the_lock() {
        let work = bind_fixture("half-mint");
        let (home, _home_guard) = scratch_home("half-mint");
        crate::platform::test_home::with_home(&home, || {
            let common = common_git_dir(&work).unwrap().unwrap();
            let lock = crate::lock::WorkspaceLock::acquire(&mint_lock_path(&common)).unwrap();
            // The label is down and nothing else is, as in the middle of a
            // mint: `stamped_id` writes it before the id, so no reader sees
            // an id without one.
            let label = sanitize_label(&crate::mux::project_label(&work));
            std::fs::write(common.join(LABEL_FILE), &label).unwrap();

            let result = std::thread::scope(|scope| {
                let reader =
                    scope.spawn(|| crate::platform::test_home::with_home(&home, || bind(&work)));
                std::thread::sleep(std::time::Duration::from_millis(300));
                std::fs::write(common.join(ID_FILE), "abc123").unwrap();
                write_binding(
                    &crate::mux::home_of(&label, "abc123"),
                    &Binding {
                        id: "abc123".to_string(),
                        root: work.canonical().unwrap(),
                        root_commit: None,
                        source: None,
                    },
                )
                .unwrap();
                drop(lock);
                reader.join().unwrap()
            });
            let bound = result.expect("the reader waits for the mint instead of refusing");
            assert!(bound.ends_with(format!("{label}-abc123")));
        });
    }

    /// Several first commands on a fresh clone, started together, all land on
    /// one home. Each used to be able to read the stamp another had just
    /// written and fail with "no home holds the id" before that one had
    /// written the record; the stamp and the record are written under one
    /// lock now, and a reader that finds the first without the second waits
    /// for it.
    #[test]
    fn parallel_first_commands_on_a_fresh_clone_agree_on_one_home() {
        let work = bind_fixture("parallel-first");
        let (home, _home_guard) = scratch_home("parallel-first");
        let barrier = std::sync::Barrier::new(8);
        let homes: Vec<Result<PathBuf>> = std::thread::scope(|scope| {
            (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        crate::platform::test_home::with_home(&home, || {
                            barrier.wait();
                            bind(&work)
                        })
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect()
        });
        let homes: Vec<PathBuf> = homes
            .into_iter()
            .map(|home| home.expect("no first command may fail"))
            .collect();
        assert!(homes.windows(2).all(|pair| pair[0] == pair[1]), "{homes:?}");
        assert!(homes[0].join(BINDING_FILE).is_file());
    }

    /// `all_workspaces` bails outright on the first workspace `project.toml`
    /// it cannot parse, and `bind` asks it before checking whether `root` is
    /// even listed anywhere — so one unrelated workspace file broken by a
    /// typo stops every checkout on the machine from binding, this one
    /// included, though nothing about it names the broken workspace at all.
    /// Wanted instead: a checkout nothing points to binds itself exactly as
    /// criterion 7 does, and the broken file becomes one note elsewhere, not
    /// a hard stop here.
    #[test]
    fn bind_skips_an_unreadable_workspace_file_for_a_checkout_it_does_not_list() {
        let work = bind_fixture("skips-unreadable");
        let (home, _home_guard) = scratch_home("skips-unreadable");
        let broken = home.join(".spoolway").join("a-1x");
        std::fs::create_dir_all(broken.join("config")).unwrap();
        std::fs::write(broken.join(BINDING_FILE), "clones = [\n").unwrap();

        let bound = crate::platform::test_home::with_home(&home, || bind(&work));
        assert!(
            bound.is_ok(),
            "a checkout listed nowhere must not be stopped by an unrelated \
             workspace's unreadable project.toml: {:?}",
            bound.err()
        );
    }

    /// The other half of the same fix: a checkout that really is in no
    /// *readable* workspace must still refuse while any workspace file is
    /// unreadable, rather than quietly binding itself the way criterion 7
    /// does — the broken file might be exactly the one that would have
    /// named it, so answering "nothing lists this" here would be a guess.
    /// `Repo::root`'s own last-resort scan is what must say so, never the
    /// generic "no spoolway project found … run `spoolway init`", which
    /// would convert a checkout that might be a listed clone to repo mode.
    #[test]
    fn root_refuses_a_checkout_found_in_no_readable_workspace_while_one_is_unreadable() {
        let work = bind_fixture("root-refuses-unreadable");
        let (home, _home_guard) = scratch_home("root-refuses-unreadable");
        let broken = home.join(".spoolway").join("a-1x");
        std::fs::create_dir_all(broken.join("config")).unwrap();
        std::fs::write(broken.join(BINDING_FILE), "clones = [\n").unwrap();

        let err = crate::platform::test_home::with_home(&home, || Repo::discover(&work))
            .expect_err("a checkout that might be listed in the broken file must refuse");
        let err = format!("{err:#}");
        assert!(
            err.contains(&broken.join(BINDING_FILE).display().to_string()),
            "names the unreadable file: {err}"
        );
        assert!(
            !err.contains("no spoolway project found"),
            "must not fall through to the generic not-found message, which tells the person to \
             run `spoolway init` and so converts this checkout to repo mode: {err}",
        );
    }

    /// A clone a readable workspace still lists, but whose shared `config/`
    /// has been lost, must refuse naming the missing folder — not the
    /// generic "no spoolway project found", which `spoolway init --yes`
    /// would answer by writing a fresh default config into the very folder
    /// every other clone of that workspace already shares.
    #[test]
    fn root_refuses_a_listed_clone_whose_workspace_has_no_config() {
        let work = bind_fixture("listed-no-config");
        let canon = work.canonical().unwrap();
        let (home, _home_guard) = workspace_fixture("listed-no-config", &canon, "api");
        std::fs::remove_dir_all(
            home.join(".spoolway")
                .join("listed-no-config-ws")
                .join("config"),
        )
        .unwrap();

        let err = crate::platform::test_home::with_home(&home, || Repo::discover(&work))
            .expect_err("a listed clone with no shared config/ must refuse");
        let err = format!("{err:#}");
        let missing = home
            .join(".spoolway")
            .join("listed-no-config-ws")
            .join("config");
        assert!(
            err.contains(&missing.display().to_string()),
            "names the missing config/ folder: {err}"
        );
        assert!(
            !err.contains("no spoolway project found"),
            "must not read as an unconfigured checkout: {err}",
        );
    }

    /// [`process_cwd_under`]'s own primitive, against a real child process
    /// with a real cwd — not a fake one recorded in a headless lane's own
    /// JSON, and not this test process's own cwd (elsewhere, not under
    /// `dir`), so a false positive here would mean the `/proc` scan itself
    /// is reading the wrong thing rather than the fixture accidentally
    /// matching.
    #[cfg(target_os = "linux")]
    #[test]
    fn process_cwd_under_finds_a_real_process_whose_cwd_is_inside_it() {
        let dir = crate::scratch::root("process-cwd-under");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let elsewhere = crate::scratch::root("process-cwd-under-elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();

        assert!(!process_cwd_under(&dir), "nothing is running there yet");

        let mut child = std::process::Command::new("sleep")
            .arg("20")
            .current_dir(&dir)
            .spawn()
            .expect("`sleep` is on PATH in this environment");

        assert!(
            process_cwd_under(&dir),
            "a real, live process's cwd is inside `dir`"
        );
        assert!(
            !process_cwd_under(&elsewhere),
            "the same process's cwd is not inside an unrelated directory"
        );

        child.kill().unwrap();
        let _ = child.wait();
        assert!(
            !process_cwd_under(&dir),
            "a killed process no longer counts, whatever `/proc` briefly still shows"
        );
    }

    /// A plain recursive copy, `cp -r`'s own behaviour: every file under
    /// `from`, `.git` included, landing at the same relative path under
    /// `to`. Used only to build the "two checkouts, one id" fixture
    /// criterion 3 needs — a real `cp -r`, not a fresh `git clone`, is what
    /// carries the untracked `.git/spoolway-id` file along with it.
    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap().flatten() {
            let dest = to.join(entry.file_name());
            let file_type = entry.file_type().unwrap();
            if file_type.is_dir() {
                copy_dir(&entry.path(), &dest);
            } else {
                std::fs::copy(entry.path(), &dest).unwrap();
            }
        }
    }

    /// `.spoolway/` is tracked, so a checkout is a project on one branch
    /// and not on another. A bound project on a branch that lacks it
    /// is told exactly that, by branch name, rather than the generic
    /// not-found error a never-initialised directory gets.
    #[test]
    fn a_bound_project_on_a_branch_without_its_state_dir_is_told_so() {
        let (_origin, work, _base_guard) = fixture("branch-without-state");
        let (home, _home_guard) = scratch_home("branch-without-state");
        let err = crate::platform::test_home::with_home(&home, || {
            Repo::discover(&work).expect("binds on the branch that still carries .spoolway/");
            git(&work, &["checkout", "-q", "-b", "bare"]);
            git(&work, &["rm", "-q", "-r", crate::config::STATE_DIR]);
            git(&work, &["commit", "-q", "-m", "drop the control plane"]);
            Repo::discover(&work)
        })
        .expect_err("no .spoolway/ on this branch");
        let said = format!("{err:#}");
        assert!(
            said.contains("is a spoolway project, but `.spoolway/` is not on branch `bare`"),
            "{said}"
        );
        assert!(
            said.contains("check out a branch that carries it"),
            "the error says what to do: {said}"
        );
        assert!(
            said.contains("or read it from another folder: spoolway config source <folder>"),
            "the error names the source command: {said}"
        );
    }

    /// Add a linked worktree at `lane` on `task/x`, then drop `.spoolway/`
    /// from the main checkout's branch: the state a lane meets when the
    /// person switched the main checkout to a branch from before `init`.
    fn leave_main_on_a_bare_branch(work: &Path, lane: &Path) {
        let _ = std::fs::remove_dir_all(lane);
        git(
            work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/x",
                lane.to_str().unwrap(),
            ],
        );
        git(work, &["checkout", "-q", "-b", "bare"]);
        git(work, &["rm", "-q", "-r", crate::config::STATE_DIR]);
        git(work, &["commit", "-q", "-m", "drop the control plane"]);
    }

    /// A dispatcher's lock over `repo`'s home, with `claude` capped at
    /// `concurrency` in the config it recorded.
    fn dispatcher_recording(repo: &Repo, concurrency: usize) -> crate::lock::Lock {
        let lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
        let mut config = Config::default();
        config.agents.get_mut("claude").unwrap().concurrency = concurrency;
        crate::pipeline_snapshot::record_config(repo, &config).unwrap();
        lock
    }

    /// A lane's worktree still carries `.spoolway/` while the main checkout
    /// sits on a branch without it. The project is the main checkout, so the
    /// lane resolves to it rather than to its own worktree, which `bind`
    /// would refuse for sharing the main checkout's id — and a command that
    /// would read the config there is told where `.spoolway/` went instead
    /// of running on the defaults.
    #[test]
    fn a_lane_resolves_to_the_main_checkout_while_it_is_on_a_bare_branch() {
        let (_origin, work, _base_guard) = fixture("lane-while-main-is-bare");
        let (home, _home_guard) = scratch_home("lane-while-main-is-bare");
        let (root, strict) = crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work).expect("binds on the branch that carries .spoolway/");
            // Under the home's worktree folder, where a dispatcher cuts its
            // lanes: a worktree elsewhere is a person's own, which reads its
            // own setup instead.
            let lane = repo.worktree_root().join("x");
            leave_main_on_a_bare_branch(&work, &lane);
            let (repo, _, home_error) = Repo::discover_lenient(&lane).unwrap();
            assert!(
                home_error.is_none(),
                "a lane must not be told to delete the id stamp: {home_error:?}"
            );
            (repo.root, Repo::discover(&lane))
        });
        assert_eq!(root, work.canonical().unwrap());
        let said = format!(
            "{:#}",
            strict.expect_err("defaults are not the run's config")
        );
        assert!(
            said.contains("`.spoolway/` is not on branch `bare`"),
            "{said}"
        );
        assert!(!said.contains("spoolway-id"), "{said}");
    }

    /// A subdirectory of the bare main checkout, and a worktree cut from that
    /// bare branch, so with no `.spoolway/` of its own, are not lanes of the kind the
    /// branch above is for: both get the refusal that names the branch.
    #[test]
    fn only_a_worktree_with_its_own_setup_borrows_a_bare_main_checkout() {
        let (_origin, work, _base_guard) = fixture("bare-main-guard");
        let (home, _home_guard) = scratch_home("bare-main-guard");
        let lane = crate::scratch::root("repo-test-bare-main-guard-lane");
        let other = crate::scratch::root("repo-test-bare-main-guard-other");
        let _ = std::fs::remove_dir_all(&other);
        let (sub, bare_worktree) = crate::platform::test_home::with_home(&home, || {
            Repo::discover(&work).expect("binds on the branch that carries .spoolway/");
            leave_main_on_a_bare_branch(&work, &lane);
            std::fs::create_dir_all(work.join("src")).unwrap();
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/y",
                    other.to_str().unwrap(),
                ],
            );
            (Repo::discover(&work.join("src")), Repo::discover(&other))
        });
        for result in [sub, bare_worktree] {
            let said = format!(
                "{:#}",
                result.expect_err("no .spoolway/ under this checkout")
            );
            assert!(said.contains("is a spoolway project, but"), "{said}");
            assert!(said.contains("is not on branch"), "{said}");
        }
    }

    /// A worktree nested inside the bare main checkout is not borrowed
    /// either: `checkout_of` would name the main checkout as its checkout,
    /// and `sync` or `config edit` would write a `.spoolway/` there.
    #[test]
    fn a_worktree_nested_in_a_bare_main_checkout_is_not_taken_for_the_main_checkout() {
        let (_origin, work, _base_guard) = fixture("nested-in-bare-main");
        let (home, _home_guard) = scratch_home("nested-in-bare-main");
        let lane = crate::scratch::root("repo-test-nested-in-bare-main-lane");
        let nested = work.join("wt").join("lane");
        let root = crate::platform::test_home::with_home(&home, || {
            Repo::discover(&work).expect("binds on the branch that carries .spoolway/");
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/n",
                    nested.to_str().unwrap(),
                ],
            );
            leave_main_on_a_bare_branch(&work, &lane);
            Repo::discover_lenient(&nested).map(|(repo, _, _)| repo.root)
        });
        assert_ne!(
            root.ok(),
            Some(work.canonical().unwrap()),
            "the nested worktree resolved to the bare main checkout"
        );
    }

    /// A person's own linked worktree that carries the only `.spoolway/`
    /// supplies the setup while the main checkout is on a bare branch, and
    /// the project stays the main checkout, with its home bound there. The
    /// worktree is outside the home's worktree folder, so it is no lane.
    #[test]
    fn a_worktree_with_the_only_setup_is_read_whole_and_the_project_stays_main() {
        let (_origin, work, _base_guard) = fixture("only-setup-worktree");
        let (home, _home_guard) = scratch_home("only-setup-worktree");
        let wt = crate::scratch::root("repo-test-only-setup-worktree-wt");
        let (repo, bound) = crate::platform::test_home::with_home(&home, || {
            Repo::discover(&work).expect("binds on the branch that carries .spoolway/");
            leave_main_on_a_bare_branch(&work, &wt);
            let repo = Repo::discover(&wt).expect("the worktree's own setup is read");
            let bound = read_binding(&repo.home).unwrap().unwrap();
            (repo, bound)
        });
        let main = work.canonical().unwrap();
        assert_eq!(repo.root, main);
        assert_eq!(repo.checkout, wt.canonical().unwrap());
        assert_eq!(repo.setup_source(), repo.checkout);
        assert!(!repo.in_lane_worktree());
        assert_eq!(bound.root, main);
    }

    /// A home that an older binary left recording a linked worktree as the
    /// project is rewritten to the main checkout, rather than refused for two
    /// checkouts sharing the id.
    #[test]
    fn a_home_recording_a_worktree_of_the_same_clone_moves_to_the_main_checkout() {
        let (_origin, work, _base_guard) = fixture("record-names-worktree");
        let (home, _home_guard) = scratch_home("record-names-worktree");
        let wt = crate::scratch::root("repo-test-record-names-worktree-wt");
        let bound = crate::platform::test_home::with_home(&home, || {
            let main_home = bind(&work).unwrap();
            let _ = std::fs::remove_dir_all(&wt);
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/w",
                    wt.to_str().unwrap(),
                ],
            );
            let wt = wt.canonical().unwrap();
            let mut binding = read_binding(&main_home).unwrap().unwrap();
            binding.root = wt.clone();
            write_binding(&main_home, &binding).unwrap();
            bind(&work).expect("the main checkout takes the record back");
            read_binding(&main_home).unwrap().unwrap().root
        });
        assert_eq!(bound, work.canonical().unwrap());
    }

    /// An older release, run in a linked worktree while the main checkout had
    /// no setup, also stamped `.git/spoolway-root` with that worktree. The
    /// main checkout is still found as the project, the record moves back to
    /// it, and the stamp names it afterwards.
    #[test]
    fn a_stamp_naming_a_worktree_of_the_same_clone_moves_back_to_the_main_checkout() {
        let (_origin, work, _base_guard) = fixture("stamp-names-worktree");
        let (home, _home_guard) = scratch_home("stamp-names-worktree");
        let wt = crate::scratch::root("repo-test-stamp-names-worktree-wt");
        let (repo, stamp) = crate::platform::test_home::with_home(&home, || {
            let main_home = bind(&work).unwrap();
            let _ = std::fs::remove_dir_all(&wt);
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/w",
                    wt.to_str().unwrap(),
                ],
            );
            let wt = wt.canonical().unwrap();
            let mut binding = read_binding(&main_home).unwrap().unwrap();
            binding.root = wt.clone();
            write_binding(&main_home, &binding).unwrap();
            let common = common_git_dir(&work).unwrap().unwrap();
            std::fs::write(common.join(ROOT_FILE), wt.display().to_string()).unwrap();
            let repo = Repo::discover(&wt).expect("the main checkout is the project");
            let stamp = std::fs::read_to_string(common.join(ROOT_FILE)).unwrap();
            (repo, stamp)
        });
        let main = work.canonical().unwrap();
        assert_eq!(repo.root, main);
        assert_eq!(read_binding(&repo.home).unwrap().unwrap().root, main);
        assert_eq!(stamp.trim(), main.display().to_string());
    }

    /// `setup_source` names `root` unless a worktree with its own setup is
    /// the only one: a main checkout with a setup and a worktree without one
    /// both keep reading `root`.
    #[test]
    fn setup_source_is_root_unless_a_worktree_holds_the_only_setup() {
        let base = crate::scratch::root("repo-test-setup-source");
        let _ = std::fs::remove_dir_all(&base);
        let (root, wt) = (base.join("main"), base.join("wt"));
        std::fs::create_dir_all(wt.join(crate::config::STATE_DIR)).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(setup_source(&root, &wt), wt);
        assert_eq!(setup_source(&root, &root), root, "no worktree");
        let bare = base.join("bare");
        std::fs::create_dir_all(&bare).unwrap();
        assert_eq!(setup_source(&root, &bare), root, "no setup there");
        std::fs::create_dir_all(root.join(crate::config::STATE_DIR)).unwrap();
        assert_eq!(setup_source(&root, &wt), root, "main has one");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A project whose main checkout is on a bare branch while a dispatcher
    /// runs in `own`, a person's linked worktree that carries the only setup,
    /// with a lane worktree cut from the bare branch and a second worktree of
    /// the person's, `person`, cut from it too. The dispatcher holds the lock
    /// and has written its snapshot, as it does on start.
    struct AdoptionRun {
        work: PathBuf,
        own: PathBuf,
        lane: PathBuf,
        person: PathBuf,
        home: PathBuf,
        _dispatcher: crate::lock::Lock,
        _guards: (crate::scratch::ScratchRoot, crate::scratch::ScratchRoot),
    }

    fn adoption_run(name: &str) -> AdoptionRun {
        let (_origin, work, base_guard) = fixture(name);
        let (home, home_guard) = scratch_home(name);
        let base = work.parent().unwrap().to_path_buf();
        let (own, person) = (base.join("own-wt"), base.join("person-wt"));
        let (lane, dispatcher) = crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work).unwrap();
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/own",
                    own.to_str().unwrap(),
                ],
            );
            std::fs::write(
                own.join(crate::config::STATE_DIR).join("config.toml"),
                "[unattended]\nblocked_agent = \"from-the-worktree\"\n",
            )
            .unwrap();
            git(&work, &["checkout", "-q", "-b", "bare"]);
            git(&work, &["rm", "-q", "-r", crate::config::STATE_DIR]);
            git(&work, &["commit", "-q", "-m", "drop the control plane"]);
            let lane = repo.worktree_root().join("x");
            for (branch, dir) in [("task/x", &lane), ("task/person", &person)] {
                git(
                    &work,
                    &[
                        "worktree",
                        "add",
                        "-q",
                        "-b",
                        branch,
                        dir.to_str().unwrap(),
                        "bare",
                    ],
                );
            }
            let runner = Repo::discover(&own).unwrap();
            let lock = crate::lock::Lock::acquire(&runner.lock_file(), None).unwrap();
            crate::pipeline_snapshot::write(
                &runner,
                &crate::pipeline::Pipelines::builtin(),
                &runner.config.unattended,
            )
            .unwrap();
            (lane, lock)
        });
        AdoptionRun {
            work,
            own,
            lane,
            person,
            home,
            _dispatcher: dispatcher,
            _guards: (base_guard, home_guard),
        }
    }

    /// A lane cut from a base with no `.spoolway/`, under a dispatcher that
    /// found the only setup in a linked worktree, reads that worktree's setup.
    /// Fails without `follow_dispatcher`: the lane resolves to no project and
    /// every command ends on the not-on-branch refusal.
    #[test]
    fn a_lane_reads_the_setup_its_dispatcher_found_in_a_worktree() {
        let run = adoption_run("lane-follows-worktree");
        crate::platform::test_home::with_home(&run.home, || {
            let repo = Repo::discover(&run.lane).expect("the lane finds its project");
            assert_eq!(repo.root, run.work.canonical().unwrap());
            assert_eq!(repo.checkout, run.own.canonical().unwrap());
            assert!(repo.borrowed);
            assert!(repo.in_lane_worktree());
            assert_eq!(repo.setup_source(), repo.checkout);
            assert_eq!(repo.config.unattended.blocked_agent, "from-the-worktree");
            let live = Repo::discover_live(&run.lane).expect("report and stack read it too");
            assert_eq!(live.checkout, repo.checkout);
        });
    }

    /// A person's own linked worktree is not a lane: it sits outside the
    /// project home's worktree folder, so it reads its own setup, or is told
    /// it has none, however live the dispatcher's record is.
    /// Fails if a worktree cut from a base without `.spoolway/` is taken for
    /// a lane: it would resolve and read the dispatcher's setup.
    #[test]
    fn a_persons_own_worktree_is_not_a_lane() {
        let run = adoption_run("person-is-not-a-lane");
        crate::platform::test_home::with_home(&run.home, || {
            let said = format!("{:#}", Repo::discover(&run.person).err().unwrap());
            assert!(said.contains("is not on branch"), "{said}");
            assert!(
                Repo::discover(&run.lane).is_ok(),
                "the lane beside it reads"
            );
        });
    }

    /// A lane whose branch edits `.spoolway/` still reads the setup its
    /// dispatcher runs on while the project's setup is a `source` folder, not
    /// the copy in its own worktree.
    /// Fails without `follow_dispatcher`: the lane's `checkout` is its own
    /// worktree, so `config get`, which loads from `checkout`, prints the
    /// lane's own value.
    #[test]
    fn a_lane_that_edits_its_setup_reads_the_source_its_dispatcher_runs_on() {
        let project = source_project("lane-edits-setup");
        crate::platform::test_home::with_home(&project.home, || {
            let runner = Repo::discover(&project.work).unwrap();
            let lock = crate::lock::Lock::acquire(&runner.lock_file(), None).unwrap();
            crate::pipeline_snapshot::write(
                &runner,
                &crate::pipeline::Pipelines::builtin(),
                &runner.config.unattended,
            )
            .unwrap();
            let lane = runner.worktree_root().join("edit");
            git(
                &project.work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/edit",
                    lane.to_str().unwrap(),
                    "HEAD~1",
                ],
            );
            std::fs::write(
                lane.join(crate::config::STATE_DIR).join("config.toml"),
                "[unattended]\nblocked_agent = \"from-the-lane\"\n",
            )
            .unwrap();
            let read = Repo::discover(&lane).unwrap();
            assert_ne!(read.config.unattended.blocked_agent, "from-the-lane");
            let printed = Config::load(&read.checkout).unwrap();
            assert_ne!(printed.unattended.blocked_agent, "from-the-lane");
            assert_eq!(read.checkout, project.work.canonical().unwrap());
            assert_eq!(
                read.setup_dir(),
                project.source.join(crate::config::STATE_DIR)
            );
            drop(lock);
        });
    }

    /// The three states a hand-written `source` line meets: it is read while
    /// the main checkout has no setup, refused by name when its folder holds
    /// none, and deleted with one note once the main checkout has a setup
    /// again. A worktree with no setup of its own reads it too.
    #[test]
    fn a_source_line_is_read_refused_and_cleared() {
        let (_origin, work, _base_guard) = fixture("source-line");
        let (home, _home_guard) = scratch_home("source-line");
        let source = work.parent().unwrap().join("adopt");
        std::fs::create_dir_all(source.join(crate::config::STATE_DIR)).unwrap();
        std::fs::write(
            source.join(crate::config::STATE_DIR).join("config.toml"),
            "[unattended]\nblocked_agent = \"from-the-source\"\n",
        )
        .unwrap();
        crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work).unwrap();
            git(&work, &["checkout", "-q", "-b", "bare"]);
            git(&work, &["rm", "-q", "-r", crate::config::STATE_DIR]);
            git(&work, &["commit", "-q", "-m", "drop the control plane"]);
            let plain = work.parent().unwrap().join("plain-wt");
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/plain",
                    plain.to_str().unwrap(),
                ],
            );
            let mut binding = read_binding(&repo.home).unwrap().unwrap();
            let refused = format!("{:#}", Repo::discover(&work).err().unwrap());
            assert!(refused.contains("is not on branch"), "{refused}");

            binding.source = Some(source.clone());
            write_binding(&repo.home, &binding).unwrap();
            for start in [&work, &plain] {
                let read = Repo::discover(start).unwrap();
                assert_eq!(
                    read.config.unattended.blocked_agent,
                    "from-the-source",
                    "{}",
                    start.display()
                );
                assert_eq!(read.setup_dir(), source.join(crate::config::STATE_DIR));
            }

            let gone = work.parent().unwrap().join("gone");
            binding.source = Some(gone.clone());
            write_binding(&repo.home, &binding).unwrap();
            let said = format!("{:#}", Repo::discover(&work).err().unwrap());
            assert!(
                said.contains(&format!(
                    "the source {} holds no .spoolway/",
                    gone.display()
                )),
                "{said}"
            );
            assert!(said.contains("spoolway config source --clear"), "{said}");

            binding.source = Some(source.clone());
            write_binding(&repo.home, &binding).unwrap();
            git(&work, &["checkout", "-q", "plan/x"]);
            Repo::discover(&work).unwrap();
            assert_eq!(read_binding(&repo.home).unwrap().unwrap().source, None);
        });
    }

    /// A change to the tracked setup is refused in a main checkout whose
    /// setup is read from a `source` folder, and nothing lands in that folder.
    #[test]
    fn a_tracked_write_is_refused_while_the_setup_comes_from_a_source() {
        let (_origin, work, _base_guard) = fixture("source-write");
        let (home, _home_guard) = scratch_home("source-write");
        let source = work.parent().unwrap().join("adopt");
        std::fs::create_dir_all(source.join(crate::config::STATE_DIR)).unwrap();
        let config = source.join(crate::config::STATE_DIR).join("config.toml");
        std::fs::write(&config, "# the source's own\n").unwrap();
        crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work).unwrap();
            git(&work, &["checkout", "-q", "-b", "bare"]);
            git(&work, &["rm", "-q", "-r", crate::config::STATE_DIR]);
            git(&work, &["commit", "-q", "-m", "drop the control plane"]);
            let mut binding = read_binding(&repo.home).unwrap().unwrap();
            binding.source = Some(source.clone());
            write_binding(&repo.home, &binding).unwrap();

            let repo = Repo::discover(&work).unwrap();
            let refused = repo.tracked_write_root(
                &crate::commands::refusal::CONFIG_SET,
                "config",
                "config set k v",
            );
            let said = format!("{:#}", refused.unwrap_err());
            assert!(said.contains("would land in that folder"), "{said}");
            assert!(said.contains("spoolway init"), "{said}");
        });
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "# the source's own\n"
        );
    }

    /// A project whose main checkout sits on a bare branch and reads its
    /// setup from `source`, a worktree of the same repository holding an
    /// emptied `.spoolway/`, so with no `config.toml`. `plain` is a worktree
    /// cut from the bare branch, so it has no setup of its own, and
    /// `detached` one cut from the branch that carries the setup and left on
    /// a detached HEAD, so it has its own.
    pub(crate) struct SourceProject {
        pub(crate) work: PathBuf,
        pub(crate) source: PathBuf,
        pub(crate) plain: PathBuf,
        pub(crate) detached: PathBuf,
        pub(crate) home: PathBuf,
        _guards: (crate::scratch::ScratchRoot, crate::scratch::ScratchRoot),
    }

    pub(crate) fn source_project(name: &str) -> SourceProject {
        let (_origin, work, base_guard) = fixture(name);
        let (home, home_guard) = scratch_home(name);
        let base = work.parent().unwrap().to_path_buf();
        let source = base.join("adopt");
        let (plain, detached) = (base.join("plain-wt"), base.join("detached-wt"));
        crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work).unwrap();
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "--detach",
                    detached.to_str().unwrap(),
                ],
            );
            // A source is a worktree of this repository, as `config source`
            // requires, cut while the branch still carries a setup and then
            // emptied.
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "--detach",
                    source.to_str().unwrap(),
                ],
            );
            let source_setup = source.join(crate::config::STATE_DIR);
            std::fs::remove_dir_all(&source_setup).unwrap();
            std::fs::create_dir_all(&source_setup).unwrap();
            git(&work, &["checkout", "-q", "-b", "bare"]);
            git(&work, &["rm", "-q", "-r", crate::config::STATE_DIR]);
            git(&work, &["commit", "-q", "-m", "drop the control plane"]);
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/plain",
                    plain.to_str().unwrap(),
                ],
            );
            let mut binding = read_binding(&repo.home).unwrap().unwrap();
            binding.source = Some(source.clone());
            write_binding(&repo.home, &binding).unwrap();
        });
        SourceProject {
            work,
            source,
            plain,
            detached,
            home,
            _guards: (base_guard, home_guard),
        }
    }

    /// A project-scope job would land in `<source>/.spoolway/jobs.toml`.
    #[test]
    fn a_project_job_is_refused_while_the_setup_comes_from_a_source() {
        let project = source_project("source-job");
        crate::platform::test_home::with_home(&project.home, || {
            let repo = Repo::discover(&project.work).unwrap();
            let spec = crate::jobs::JobSpec::neutral();
            let refused = crate::jobs::write(&repo, crate::jobs::Scope::Project, "nightly", &spec);
            assert!(format!("{:#}", refused.unwrap_err()).contains("would land in that folder"));
            let refused = crate::jobs::delete_in(&repo, crate::jobs::Scope::Project, "nightly");
            assert!(refused.is_err());
        });
        assert!(
            !project
                .source
                .join(crate::config::STATE_DIR)
                .join("jobs.toml")
                .exists()
        );
    }

    /// A worktree with no setup of its own reads the source, so its `-C` line
    /// names that folder, where the command is let through.
    #[test]
    fn a_borrowed_worktree_refusal_names_the_source_in_its_dash_c_line() {
        let project = source_project("source-borrowed");
        crate::platform::test_home::with_home(&project.home, || {
            let repo = Repo::discover(&project.plain).unwrap();
            let refused = repo.tracked_write_root(
                &crate::commands::refusal::CONFIG_SET,
                "config",
                "config set k v",
            );
            let said = format!("{:#}", refused.unwrap_err());
            let line = format!("spoolway -C {} config set k v", project.source.display());
            assert!(said.contains("no .spoolway/ of its own"), "{said}");
            assert!(said.ends_with(&line), "{said}");
        });
    }

    /// A detached worktree with its own setup is told to check a branch out,
    /// or to write the source folder's setup, naming that folder in the `-C`
    /// line.
    #[test]
    fn a_detached_worktree_refusal_names_the_source_in_its_dash_c_line() {
        let project = source_project("source-detached");
        crate::platform::test_home::with_home(&project.home, || {
            let repo = Repo::discover(&project.detached).unwrap();
            assert_eq!(repo.source_in_use(), None, "it has a setup of its own");
            assert!(
                source_in_use_at(&repo.root).is_some(),
                "its project reads a source"
            );
            let refused = repo.tracked_write_root(
                &crate::commands::refusal::CONFIG_SET,
                "config",
                "config set k v",
            );
            let said = format!("{:#}", refused.unwrap_err());
            let line = format!("spoolway -C {} config set k v", project.source.display());
            assert!(said.contains("or write the source folder's:"), "{said}");
            assert!(said.ends_with(&line), "{said}");
        });
    }

    /// In the main checkout, `config set` and `override promote` write the
    /// source folder, with a note naming it, while a command that does not
    /// follow the source is refused as before.
    #[test]
    fn the_main_checkout_writes_the_source_for_the_commands_that_follow_it() {
        let project = source_project("source-write");
        crate::platform::test_home::with_home(&project.home, || {
            let repo = Repo::discover(&project.work).unwrap();
            let write = repo
                .source_write_root(
                    &crate::commands::refusal::CONFIG_SET,
                    "config",
                    "config set k v",
                )
                .unwrap();
            assert_eq!(write.root.as_ref(), repo.source_in_use().unwrap());
            let note = write.note().unwrap();
            assert!(note.starts_with("  spoolway uses "), "{note}");
            assert!(note.ends_with(" as its setup"), "{note}");
            assert!(!note.contains("merges"), "{note}");
            let refused = repo.tracked_write_root(
                &crate::commands::refusal::PIPELINE_PROMOTE,
                "pipelines",
                "pipeline promote x",
            );
            let said = format!("{:#}", refused.unwrap_err());
            assert!(said.contains("would land in that folder"), "{said}");
        });
    }

    /// A lane's environment in the main checkout is refused a source write,
    /// and is not handed the source folder. `sync` asks `on_source` for that
    /// folder, so it still follows the source for the same caller.
    #[test]
    fn a_lane_environment_is_refused_the_source_write_but_sync_still_follows_it() {
        let project = source_project("source-lane-env");
        crate::platform::test_home::with_home(&project.home, || {
            let repo = Repo::discover(&project.work).unwrap().with_lane_env(true);
            let Err(refused) = repo.source_write_root(
                &crate::commands::refusal::CONFIG_SET,
                "config",
                "config set k v",
            ) else {
                panic!("a lane's environment must not write the source");
            };
            let said = format!("{refused:#}");
            assert!(said.contains("into your report"), "{said}");
            let on_source = repo.on_source().unwrap().expect("sync follows the source");
            assert_eq!(on_source.checkout, repo.source_in_use().unwrap());
        });
    }

    /// A `source` line written by hand can name a folder outside this
    /// repository. A write there would be keyed off another project's
    /// overrides, so `config set`, `override promote` and `sync` refuse it,
    /// and the refusal names the two commands that repair the line.
    #[test]
    fn a_source_of_another_repository_is_not_written() {
        let project = source_project("source-stranger");
        crate::platform::test_home::with_home(&project.home, || {
            let stranger = project.work.parent().unwrap().join("stranger");
            std::fs::create_dir_all(stranger.join(crate::config::STATE_DIR)).unwrap();
            let repo = Repo::discover(&project.work).unwrap();
            let mut binding = read_binding(&repo.home).unwrap().unwrap();
            binding.source = Some(stranger.clone());
            write_binding(&repo.home, &binding).unwrap();

            let repo = Repo::discover(&project.work).unwrap();
            assert_eq!(repo.source_in_use(), Some(stranger));
            let refused = repo.source_write_root(
                &crate::commands::refusal::CONFIG_SET,
                "config",
                "config set k v",
            );
            let said = format!("{:#}", refused.err().unwrap());
            assert!(said.contains("is not a checkout or worktree of"), "{said}");
            assert!(said.contains("spoolway config source <folder>"), "{said}");
            assert!(said.contains("spoolway config source --clear"), "{said}");
            let said = format!("{:#}", repo.on_source().err().unwrap());
            assert!(said.contains("is not a checkout or worktree of"), "{said}");
        });
    }

    /// The `checkout:` line names the source folder alone, as text and as
    /// JSON, since the folder need not sit on a branch.
    #[test]
    fn the_checkout_note_names_the_source_folder_and_no_branch() {
        let project = source_project("source-note");
        crate::platform::test_home::with_home(&project.home, || {
            let repo = Repo::discover(&project.work).unwrap();
            let note = repo.checkout_note().unwrap().unwrap();
            assert_eq!(Some(note.path.as_path()), repo.source_in_use().as_deref());
            assert_eq!(note.branch, None);
            assert!(!serde_json::to_string(&note).unwrap().contains("branch"));
        });
    }

    /// `config source` stores the canonical absolute path, a relative folder
    /// included, and `--clear` removes the line it wrote.
    #[test]
    fn change_source_sets_a_canonical_path_and_clears_it() {
        let project = source_project("source-change");
        crate::platform::test_home::with_home(&project.home, || {
            let other = project.work.parent().unwrap().join("limits");
            git(
                &project.work,
                &["worktree", "add", "-q", "--detach", other.to_str().unwrap()],
            );
            std::fs::create_dir_all(other.join(crate::config::STATE_DIR)).unwrap();
            let command = &crate::commands::refusal::CONFIG_SOURCE;
            let relative = std::path::Path::new("../limits");
            let set = change_source(&project.work, Some(relative), command, false).unwrap();
            let canonical = other.canonicalize().unwrap();
            assert_eq!(set, SourceChange::Set(canonical.clone()));
            assert_eq!(source_of(&project.work), Some(canonical.clone()));
            let cleared = change_source(&project.work, None, command, false).unwrap();
            assert_eq!(cleared, SourceChange::Cleared(canonical));
            assert_eq!(source_of(&project.work), None);
            let again = change_source(&project.work, None, command, false).unwrap();
            assert_eq!(again, SourceChange::NothingSet);
        });
    }

    /// A worktree under the project home's worktrees folder, as a lane's is
    /// cut, on the commit `like` has out, so it carries the same setup.
    fn lane_worktree(work: &Path, like: &Path, name: &str) -> PathBuf {
        let lane = crate::mux::project_home(work)
            .unwrap()
            .join(crate::mux::WORKTREES_DIR)
            .join(name);
        let commit = git(like, &["rev-parse", "HEAD"]);
        git(
            work,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                lane.to_str().unwrap(),
                commit.trim(),
            ],
        );
        lane
    }

    /// Bare `spoolway` is offered a picker only in the main checkout, only
    /// while its record has no `source` line, and only over the worktrees
    /// that hold a `.spoolway/` and are not a lane's. With no such worktree
    /// there is nothing to offer, and discovery refuses as it does for every
    /// other command.
    #[test]
    fn source_choice_lists_the_worktrees_with_a_setup_while_main_reads_none() {
        let project = source_project("source-choice");
        crate::platform::test_home::with_home(&project.home, || {
            assert!(source_choice(&project.work).is_none(), "a source is set");
            let command = &crate::commands::refusal::CONFIG_SOURCE;
            change_source(&project.work, None, command, false).unwrap();
            let lane = lane_worktree(&project.work, &project.detached, "task-x");
            assert!(lane.join(crate::config::STATE_DIR).is_dir());

            let choice = source_choice(&project.work).expect("nothing to read");
            assert_eq!(choice.project, project.work.canonicalize().unwrap());
            let mut listed = choice.folders.clone();
            listed.sort();
            let mut holding = vec![project.source.clone(), project.detached.clone()];
            holding.sort();
            assert_eq!(listed, holding, "plain-wt holds no setup, task-x is a lane");

            // A worktree reads its own setup, or refuses, as it does today.
            assert!(source_choice(&project.plain).is_none());

            for folder in [&project.source, &project.detached] {
                std::fs::remove_dir_all(folder.join(crate::config::STATE_DIR)).unwrap();
            }
            assert!(source_choice(&project.work).is_none());
            let refused = format!("{:#}", Repo::discover(&project.work).err().unwrap());
            assert!(refused.contains("is not on branch"), "{refused}");
        });
    }

    /// The folder picked in bare `spoolway` is written as the `source` line,
    /// and discovery from the main checkout then reads it.
    #[test]
    fn a_picked_source_is_written_and_read_by_the_next_discovery() {
        let project = source_project("source-picked");
        crate::platform::test_home::with_home(&project.home, || {
            let command = &crate::commands::refusal::CONFIG_SOURCE;
            change_source(&project.work, None, command, false).unwrap();
            let choice = source_choice(&project.work).unwrap();
            record_picked_source(&choice.project, &project.detached).unwrap();
            let picked = project.detached.canonicalize().unwrap();
            assert_eq!(source_of(&project.work), Some(picked.clone()));
            let repo = Repo::discover(&project.work).unwrap();
            assert_eq!(repo.source_in_use(), Some(picked));
            assert!(source_choice(&project.work).is_none());
        });
    }

    /// A main checkout on `main` with no `.spoolway/`, no stamp and no
    /// project record, since no command has ever run in it, and `adopt`, a
    /// worktree beside it on a branch that commits one.
    fn unregistered_with_adopt(name: &str) -> (PathBuf, PathBuf, crate::scratch::ScratchRoot) {
        let base = crate::scratch::root(&format!("repo-test-{name}"));
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("work");
        let adopt = base.join("adopt");
        std::fs::create_dir_all(&work).unwrap();
        crate::scratch::git_init(&work, &["-b", "main"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "root"]);
        git(
            &work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "adopt",
                adopt.to_str().unwrap(),
            ],
        );
        let setup = adopt.join(crate::config::STATE_DIR);
        std::fs::create_dir_all(&setup).unwrap();
        std::fs::write(setup.join("config.toml"), "").unwrap();
        git(&adopt, &["add", "-A"]);
        git(&adopt, &["commit", "-q", "-m", "the setup"]);
        (work, adopt, base)
    }

    /// A pick in a main checkout no command has run in binds it first, so
    /// the record that holds the `source` line exists, and discovery from
    /// the main checkout then reads the picked folder.
    #[test]
    fn a_pick_in_an_unregistered_main_checkout_writes_its_record() {
        let (work, adopt, _guard) = unregistered_with_adopt("source-pick-unregistered");
        let (home, _home_guard) = scratch_home("source-pick-unregistered");
        crate::platform::test_home::with_home(&home, || {
            assert!(!work.join(".git").join(ID_FILE).exists());
            let choice = source_choice(&work).expect("adopt holds a setup");
            assert_eq!(choice.folders, std::slice::from_ref(&adopt));
            record_picked_source(&choice.project, &adopt).unwrap();
            assert!(work.join(".git").join(ID_FILE).exists());
            let picked = adopt.canonicalize().unwrap();
            let record = read_binding(&crate::mux::project_home(&work).unwrap())
                .unwrap()
                .expect("the pick wrote a record");
            assert_eq!(record.root, work.canonicalize().unwrap());
            assert_eq!(record.source, Some(picked.clone()));
            let repo = Repo::discover(&work).unwrap();
            assert_eq!(repo.source_in_use(), Some(picked));
        });
    }

    /// No picker for a main checkout with a `.spoolway/` of its own, which
    /// it reads, or for one a workspace lists, which reads the workspace's
    /// `config/` and never a source.
    #[test]
    fn source_choice_is_none_for_a_main_checkout_with_a_setup_or_a_workspace() {
        let (work, _adopt, _guard) = unregistered_with_adopt("source-choice-guards");
        let (home, _home_guard) = scratch_home("source-choice-guards");
        crate::platform::test_home::with_home(&home, || {
            assert!(source_choice(&work).is_some());
            let own = work.join(crate::config::STATE_DIR);
            std::fs::create_dir_all(&own).unwrap();
            assert!(source_choice(&work).is_none(), "main has its own setup");
            std::fs::remove_dir_all(&own).unwrap();
        });
        let canon = work.canonicalize().unwrap();
        let (listed, _listed_guard) = workspace_fixture("source-choice-guards", &canon, "api");
        crate::platform::test_home::with_home(&listed, || {
            assert!(source_choice(&work).is_none(), "a workspace lists main");
        });
    }

    /// A lane's worktree holds a `.spoolway/` and belongs to the repository,
    /// but it goes with its task, so `config source` refuses it by name and
    /// leaves the line alone.
    #[test]
    fn change_source_refuses_a_lanes_worktree() {
        let project = source_project("source-change-lane");
        crate::platform::test_home::with_home(&project.home, || {
            let lane = lane_worktree(&project.work, &project.detached, "task-y");
            let command = &crate::commands::refusal::CONFIG_SOURCE;
            let said = change_source(&project.work, Some(&lane), command, false)
                .unwrap_err()
                .to_string();
            let lane_shown = shorten_home(&lane.canonical().unwrap());
            assert_eq!(
                said,
                format!(
                    "{lane_shown} is a worktree spoolway made for a task, and it is deleted \
                     when that task is handed over, so it cannot be the source\n  give the \
                     folder of a worktree of your own that holds a .spoolway/; `git worktree \
                     list` shows them"
                )
            );
            assert_eq!(source_of(&project.work), Some(project.source.clone()));
        });
    }

    /// A folder with no `.spoolway/` is refused, and the line is left alone.
    #[test]
    fn change_source_refuses_a_folder_without_a_setup() {
        let project = source_project("source-change-bare");
        crate::platform::test_home::with_home(&project.home, || {
            let bare = project.work.parent().unwrap().join("bare");
            git(
                &project.work,
                &["worktree", "add", "-q", "--detach", bare.to_str().unwrap()],
            );
            let command = &crate::commands::refusal::CONFIG_SOURCE;
            let said = change_source(&project.work, Some(&bare), command, false)
                .unwrap_err()
                .to_string();
            assert!(said.contains("holds no .spoolway/"), "{said}");
            assert!(said.contains("spoolway init"), "{said}");
            let said = change_source(&project.work, Some(&bare.join("gone")), command, false)
                .unwrap_err()
                .to_string();
            assert!(said.contains("does not exist"), "{said}");
            // A folder of its own, holding a `.spoolway/`, but outside this
            // repository.
            let stray = project.work.parent().unwrap().join("stray");
            std::fs::create_dir_all(stray.join(crate::config::STATE_DIR)).unwrap();
            let said = change_source(&project.work, Some(&stray), command, false)
                .unwrap_err()
                .to_string();
            assert!(said.contains("not a checkout or worktree of"), "{said}");
            assert!(said.contains("git worktree list"), "{said}");
            assert_eq!(source_of(&project.work), Some(project.source.clone()));
        });
    }

    /// A source holding a `.spoolway/` but no `config.toml` is named, since
    /// neither git nor `sync` can restore a file there.
    #[test]
    fn a_missing_config_in_a_source_names_the_source() {
        let project = source_project("source-no-config");
        crate::platform::test_home::with_home(&project.home, || {
            let said = format!("{:#}", Config::missing_error(&project.work));
            assert!(said.contains("in the source"), "{said}");
            assert!(!said.contains("spoolway sync"), "{said}");
        });
    }

    /// `init` refuses a nested setup whether or not a source stands in for
    /// the top's own.
    #[test]
    fn init_refuses_a_nested_setup_while_a_source_stands_in() {
        let project = source_project("source-nested");
        crate::platform::test_home::with_home(&project.home, || {
            let nested = project.work.join("sub").join(crate::config::STATE_DIR);
            std::fs::create_dir_all(&nested).unwrap();
            std::fs::write(nested.join("config.toml"), "").unwrap();
            let refused = refuse_nested_setup(&project.work.canonical().unwrap());
            assert!(format!("{:#}", refused.unwrap_err()).contains("not at the top"));
        });
    }

    /// A source written as a relative path or with a leading `~` is refused
    /// by name, since it would name a different folder from each directory.
    #[test]
    fn a_relative_source_is_refused_by_name() {
        let (_origin, work, _base_guard) = fixture("source-relative");
        let (home, _home_guard) = scratch_home("source-relative");
        crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work).unwrap();
            git(&work, &["checkout", "-q", "-b", "bare"]);
            git(&work, &["rm", "-q", "-r", crate::config::STATE_DIR]);
            git(&work, &["commit", "-q", "-m", "drop the control plane"]);
            let mut binding = read_binding(&repo.home).unwrap().unwrap();
            for written in ["adopt", "~/adopt"] {
                binding.source = Some(PathBuf::from(written));
                write_binding(&repo.home, &binding).unwrap();
                let said = format!("{:#}", Repo::discover(&work).err().unwrap());
                assert!(said.contains("is not an absolute path"), "{said}");
                assert!(said.contains(written), "{said}");
            }
        });
    }

    /// A rewrite of the record for a moved checkout carries the `source`
    /// line over, because `write_binding` writes the whole file from the
    /// struct.
    #[test]
    fn recording_a_moved_checkout_keeps_the_source_line() {
        let base = crate::scratch::root("bind-keeps-source");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let before = base.join("before");
        std::fs::create_dir_all(&before).unwrap();
        crate::scratch::git_init(&before, &["-b", "plan/demo"]);
        let (home, _home_guard) = scratch_home("bind-keeps-source");

        crate::platform::test_home::with_home(&home, || {
            let bound_home = bind(&before).unwrap();
            let mut binding = read_binding(&bound_home).unwrap().unwrap();
            binding.source = Some(base.join("adopt"));
            write_binding(&bound_home, &binding).unwrap();
            let after = base.join("after");
            std::fs::rename(&before, &after).unwrap();

            bind(&after).unwrap();
            let kept = read_binding(&bound_home).unwrap().unwrap();
            assert_eq!(kept.root, after.canonical().unwrap());
            assert_eq!(kept.source, Some(base.join("adopt")));
        });
    }

    /// While a dispatcher runs, a lane whose main checkout is on a bare
    /// branch runs on the config the dispatcher recorded, caps included. With
    /// no record it stops naming the branch, never on the defaults.
    #[test]
    fn discover_live_reads_the_record_while_main_is_on_a_bare_branch() {
        let (_origin, work, _base_guard) = fixture("live-while-main-is-bare");
        let (home, _home_guard) = scratch_home("live-while-main-is-bare");
        let (without, with) = crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work).unwrap();
            // A lane lives under the home's worktree folder; see the test
            // above.
            let lane = repo.worktree_root().join("x");
            leave_main_on_a_bare_branch(&work, &lane);
            let without = Repo::discover_live(&lane);
            let _recording = dispatcher_recording(&repo, 7);
            (without, Repo::discover_live(&lane))
        });
        let said = format!("{:#}", without.expect_err("nothing recorded to run on"));
        assert!(
            said.contains("`.spoolway/` is not on branch `bare`"),
            "{said}"
        );
        assert_eq!(with.unwrap().config.agents["claude"].concurrency, 7);
    }

    /// A `config.toml` that has gone missing is read as a broken one: the
    /// recorded config answers while a dispatcher runs, and the defaults
    /// stand only where no dispatcher has run. An unreadable record is an
    /// error naming the file, and a record from a run that has ended is not
    /// used.
    #[test]
    fn discover_live_treats_a_missing_config_as_a_broken_one() {
        let (_origin, work, _base_guard) = fixture("live-missing-config");
        let (home, _home_guard) = scratch_home("live-missing-config");
        let outcomes = crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work).unwrap();
            std::fs::remove_file(Config::path_in(&work)).unwrap();
            let no_dispatcher = Repo::discover_live(&work);
            // A dispatcher that never recorded one — its record write
            // failed, or it started over this missing file — holds the lock.
            let unrecorded = {
                let _lock = crate::lock::Lock::acquire(&repo.lock_file(), None).unwrap();
                Repo::discover_live(&work)
            };
            let lock = dispatcher_recording(&repo, 7);
            let recorded = Repo::discover_live(&work);
            let record = crate::pipeline_snapshot::config_record_path(&repo);
            std::fs::write(&record, "lock = [").unwrap();
            let unreadable = Repo::discover_live(&work);
            drop(lock);
            let _ = std::fs::remove_file(&record);
            drop(dispatcher_recording(&repo, 7));
            let ended = Repo::discover_live(&work);
            (no_dispatcher, unrecorded, recorded, unreadable, ended)
        });
        let (no_dispatcher, unrecorded, recorded, unreadable, ended) = outcomes;
        let said = format!("{:#}", unrecorded.expect_err("the defaults drop the caps"));
        assert!(said.contains("config.toml does not exist"), "{said}");
        assert_eq!(
            no_dispatcher.unwrap().config.agents["claude"].concurrency,
            Config::default().agents["claude"].concurrency,
            "a project no dispatcher has run in keeps the defaults"
        );
        assert_eq!(recorded.unwrap().config.agents["claude"].concurrency, 7);
        let said = format!("{:#}", unreadable.expect_err("a record nothing can decode"));
        assert!(said.contains("config.toml does not exist"), "{said}");
        assert!(said.contains("dispatch-config.toml"), "{said}");
        assert_eq!(
            ended.unwrap().config.agents["claude"].concurrency,
            Config::default().agents["claude"].concurrency,
            "a record from a run that has ended is not current"
        );
    }

    /// The shape `project_home` keys a home directory name on: short enough
    /// to read in a path, and drawn from a fixed alphabet so a directory
    /// listing can pick a stamped id back out of `<label>-<id>` unambiguously.
    #[test]
    fn stamped_id_is_six_lowercase_alphanumeric_characters() {
        let (_origin, work, _base_guard) = fixture("stamp-format");
        let (id, minted) = stamped_id(&work)
            .unwrap()
            .expect("a real git repo stamps an id");
        assert!(
            minted,
            "a fresh repo's first stamp is the one that mints it"
        );
        assert_eq!(id.len(), 6, "{id}");
        assert!(
            id.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
            "{id}"
        );
    }

    /// Read back, not re-minted: a second call must not hand a project a new
    /// home every time something asks for one.
    #[test]
    fn stamped_id_is_stable_across_calls() {
        let (_origin, work, _base_guard) = fixture("stamp-stable");
        let (first, first_minted) = stamped_id(&work).unwrap().unwrap();
        let (second, second_minted) = stamped_id(&work).unwrap().unwrap();
        assert_eq!(first, second, "the id is read back, not re-minted");
        assert!(first_minted, "the first call is the one that mints it");
        assert!(!second_minted, "the second call only reads it back");
    }

    /// Written where the task's own mockup draws it: `.git/spoolway-id` in
    /// the ordinary, non-worktree case.
    #[test]
    fn stamped_id_is_written_into_the_common_git_directory() {
        let (_origin, work, _base_guard) = fixture("stamp-file");
        let (id, _minted) = stamped_id(&work).unwrap().unwrap();
        let on_disk = std::fs::read_to_string(work.join(".git").join("spoolway-id")).unwrap();
        assert_eq!(on_disk.trim(), id);
    }

    /// A bare fixture directory with no git repository behind it at all has
    /// nowhere to write a stamp, and nowhere is exactly the answer this
    /// gives — never a made-up id that would tempt a caller into a home it
    /// has no business creating. `Ok(None)`, not an error: this is an
    /// ordinary, expected fact about the directory, not something having
    /// gone wrong.
    #[test]
    fn a_directory_with_no_git_repository_has_no_stamped_id() {
        let base = crate::scratch::root("repo-test-no-git");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        assert!(stamped_id(&base).unwrap().is_none());
    }

    /// A real git repository whose stamp cannot be written — the common git
    /// directory itself is read-only, standing in for a permissions problem
    /// or a full disk — must not read the same as "no git repository at
    /// all": that would send `spoolway init` to refuse for a reason that
    /// is not true, and a caller resolving a home would be told the clone
    /// has no id instead of that something is actually wrong.
    #[test]
    fn a_write_failure_is_an_error_not_an_absent_stamp() {
        use std::os::unix::fs::PermissionsExt;
        let (_origin, work, _base_guard) = fixture("stamp-write-failure");
        let git_dir = work.join(".git");
        let mut perms = std::fs::metadata(&git_dir).unwrap().permissions();
        perms.set_mode(0o500); // read + execute, no write
        std::fs::set_permissions(&git_dir, perms.clone()).unwrap();

        let err = stamped_id(&work);

        // Restore before asserting, so a failed assertion does not leave a
        // directory this test's own cleanup cannot remove.
        perms.set_mode(0o700);
        std::fs::set_permissions(&git_dir, perms).unwrap();

        assert!(
            err.is_err(),
            "a write that fails for a real reason must not read as no repository: {err:?}"
        );
    }

    /// Two processes resolving one project's home for the first time at
    /// once must still agree on one id — the write that lands second reads
    /// the first one's answer back rather than minting a competing one.
    #[test]
    fn concurrent_first_resolvers_agree_on_one_id() {
        let (_origin, work, _base_guard) = fixture("stamp-race");
        let ids: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| stamped_id(&work).unwrap().unwrap().0))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let first = &ids[0];
        assert!(
            ids.iter().all(|id| id == first),
            "every racing resolver must land on the same id: {ids:?}"
        );
    }

    /// Two clones of one repository never share a `.git`, so two calls to
    /// this mint two different ids — the whole reason a home is keyed off
    /// one, rather than off the basename the two clones might well share.
    /// Real clones of one origin, not two independently `git init`ed
    /// directories that only happen to look alike.
    #[test]
    fn two_clones_of_one_repository_stamp_two_different_ids() {
        let (origin, _work, _base_guard) = fixture("stamp-clone-origin");
        let base = origin.parent().unwrap();

        let clone_a = base.join("clone-a");
        let clone_b = base.join("clone-b");
        for clone in [&clone_a, &clone_b] {
            git(
                base,
                &[
                    "clone",
                    "-q",
                    origin.to_str().unwrap(),
                    clone.to_str().unwrap(),
                ],
            );
        }

        assert_ne!(
            stamped_id(&clone_a).unwrap().unwrap().0,
            stamped_id(&clone_b).unwrap().unwrap().0,
            "two clones of the same origin must not share a home"
        );
    }

    /// The label frozen at stamp time survives even when nothing has ever
    /// created `~/.spoolway/<label>-<id>/` on disk — the id and the label
    /// it was minted alongside both live in the checkout's own `.git`, never
    /// recovered by guessing from a directory listing that may not exist
    /// yet.
    #[test]
    fn project_identity_freezes_the_label_at_first_stamp() {
        let work = crate::scratch::root("repo-test-identity-label");
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        crate::scratch::git_init(&work, &["-q", "-b", "main"]);
        stamped_id(&work).unwrap(); // stands in for `spoolway init`

        let Identity::Stamped { label, id } = project_identity(&work).unwrap() else {
            panic!("a stamped clone reads back as stamped");
        };
        assert_eq!(label, crate::mux::project_label(&work));

        // Renamed with nothing under `~/.spoolway/` ever created for it.
        let renamed = crate::scratch::root("repo-test-identity-label-renamed");
        let _ = std::fs::remove_dir_all(&renamed);
        std::fs::rename(&work, &renamed).unwrap();

        let Identity::Stamped {
            label: label_after,
            id: id_after,
        } = project_identity(&renamed).unwrap()
        else {
            panic!("a renamed clone reads back as stamped");
        };
        assert_eq!(label_after, label, "the label must not follow the rename");
        assert_eq!(id_after, id);
    }

    /// A corrupted `spoolway-label` — a person's own edit, a stray write
    /// from something else entirely — must never be trusted as one path
    /// component to `join` onto `~/.spoolway/` unchecked: that is how a
    /// value like `/tmp/victim` or `../../victim` would walk `project_home`
    /// outside its own state root altogether. Read back as no identity at
    /// all — the same as an unstamped project — rather than as a value that
    /// could escape it: `project_identity` only ever peeks, so it has no
    /// valid label of its own to fall back to and mint here.
    #[test]
    fn a_label_that_could_leave_the_state_root_is_never_read_back() {
        let (_origin, work, _base_guard) = fixture("label-traversal");
        stamped_id(&work).unwrap();
        let label_path = work.join(".git").join("spoolway-label");

        for escape in ["/tmp/victim", "../../victim", "..", ".", "a/b", "a\\b"] {
            std::fs::write(&label_path, escape).unwrap();
            assert!(
                matches!(
                    project_identity(&work).unwrap(),
                    Identity::Unlabelled { .. }
                ),
                "`{escape}` was accepted as a safe label"
            );
        }
    }

    /// A checkout basename that is not itself a safe label — `\` is a
    /// perfectly ordinary byte in a Unix filename, but `is_valid_label`
    /// (the same rule a hook name is held to) refuses it as a path
    /// separator — must still come out of `stamped_id` with an identity
    /// `project_identity` can read straight back.
    ///
    /// `read_or_mint` used to write whatever `mint()` returned unchecked:
    /// the committed `spoolway-label` failed `is_valid_label` on the very
    /// next read, so `project_identity` treated the project as never
    /// stamped and every caller fell back to the basename — even though a
    /// file calling itself "the" stamp sat right there in `.git`.
    ///
    /// A raw `\` is a legal Unix filename character and no path separator
    /// at all, so `.join("api\\copy")` below names one unsafe basename
    /// rather than two path components.
    /// `sanitize_label_folds_an_unsafe_character_to_a_safe_one` below covers
    /// the same fix straight against `sanitize_label` rather than through a
    /// real rename.
    #[test]
    fn a_basename_that_is_not_a_safe_label_still_stamps_and_reads_back() {
        let base = crate::scratch::root("repo-test-unsafe-label");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        crate::scratch::git_init(&base, &["-q", "-b", "main"]);
        // Renamed to a basename `is_valid_label` refuses outright — a raw
        // `\` is legal in a Unix filename but is not one path component to
        // `is_bare_filename`, which treats it the same as `/`.
        //
        // The new name is the root's own basename with `-api\copy` appended,
        // not a bare `api\copy` beside it. A bare name sits directly in the
        // shared temporary directory, where every concurrent `cargo test`
        // process picks the identical path — one run's `remove_dir_all` then
        // races the other's `rename`, which fails `ENOTEMPTY`. Appending to
        // the root keeps the pid and sequence number that make the path this
        // process's alone, and `scratch::finished_run_pid` still reclaims it,
        // since it allows exactly this trailing word.
        let weird = base.with_file_name(format!(
            "{}-api\\copy",
            base.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&weird);
        std::fs::rename(&base, &weird).unwrap();

        let (id, minted) = stamped_id(&weird).unwrap().unwrap();
        assert!(minted, "the first call must be the one that mints");

        let Identity::Stamped {
            label,
            id: id_again,
        } = project_identity(&weird).unwrap()
        else {
            panic!("an unsafe basename must still resolve to a real identity");
        };
        assert_eq!(id_again, id);
        assert!(
            is_valid_label(&label),
            "the committed label {label:?} must be safe to join onto the state root"
        );
    }

    /// [`sanitize_label`] directly, on every platform: a basename already
    /// safe is returned unchanged, and one that is not (a `/` or `\`, the
    /// two separators either platform could hand it) comes back safe
    /// without losing the rest of the name.
    #[test]
    fn sanitize_label_folds_an_unsafe_character_to_a_safe_one() {
        assert_eq!(sanitize_label("api"), "api");
        for unsafe_basename in ["api\\copy", "a/b"] {
            let sanitized = sanitize_label(unsafe_basename);
            assert!(
                is_valid_label(&sanitized),
                "{unsafe_basename:?} sanitized to {sanitized:?}, still not a safe label"
            );
            assert_ne!(sanitized, unsafe_basename);
        }
    }

    /// A checkout folder name that is blank once trimmed gets the fixed label
    /// `project`, and a newly minted label is cut to 64 characters, so no
    /// folder name leaves two clones sharing one home or a label too long to
    /// create as a directory.
    #[test]
    fn a_blank_folder_name_gets_the_project_label_and_a_long_one_is_cut_to_64() {
        for blank in [" ", "  ", "\t", " \t "] {
            assert_eq!(sanitize_label(blank), "project", "{blank:?}");
        }
        let long = "a".repeat(252);
        let label = sanitize_label(&long);
        assert!(is_valid_label(&label));
        assert_eq!(label.chars().count(), 64, "{label:?}");

        let wide = sanitize_label(&"\u{1F600}".repeat(63));
        assert!(is_valid_label(&wide));
        assert!(wide.len() <= MAX_LABEL_BYTES, "{} bytes", wide.len());
    }

    /// A scratch `$HOME` carrying a hand-written workspace — `project.toml`
    /// naming `clone` as `dispatcher`, plus `config/` with an empty
    /// `config.toml` — the fixture every `home-mode-discovery` test shares.
    /// Written by hand rather than through `spoolway init`'s own
    /// `create_workspace`, so these tests pin discovery alone.
    fn workspace_fixture(
        name: &str,
        clone: &Path,
        dispatcher: &str,
    ) -> (PathBuf, crate::scratch::ScratchRoot) {
        let (home, home_guard) = scratch_home(name);
        let workspace = home.join(".spoolway").join(format!("{name}-ws"));
        std::fs::create_dir_all(workspace.join("config")).unwrap();
        std::fs::write(workspace.join("config").join("config.toml"), "").unwrap();
        std::fs::write(
            workspace.join(BINDING_FILE),
            format!(
                "id = \"{name}\"\nclones = [{{ root = {:?}, dispatcher = {dispatcher:?} }}]\n",
                clone.display(),
            ),
        )
        .unwrap();
        (home, home_guard)
    }

    /// A checkout with no `.spoolway/` and no stamp, listed by a workspace's
    /// `project.toml`, resolves through it: the setup accessor reads the
    /// workspace's `config/`, and `Repo::home` is the dispatcher folder the
    /// workspace itself names — not a stamp-keyed home anywhere else.
    #[test]
    fn home_mode_checkout_resolves_through_the_workspace() {
        let work = bind_fixture("home-mode-basic");
        let canon = work.canonical().unwrap();
        let (home, _home_guard) = workspace_fixture("home-mode-basic", &canon, "api");

        crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work)
                .expect("a checkout a workspace lists by path is a working project");
            assert_eq!(
                repo.checkout, canon,
                "no branch-local setup to be checkout-specific about"
            );
            assert_eq!(
                repo.home,
                home.join(".spoolway")
                    .join("home-mode-basic-ws")
                    .join("dispatchers")
                    .join("api"),
                "home is the workspace's own dispatcher folder, not a stamp-keyed one"
            );
            assert_eq!(
                repo.setup_dir(),
                home.join(".spoolway")
                    .join("home-mode-basic-ws")
                    .join("config"),
                "the setup accessor reads the workspace's config/"
            );
        });
        assert!(
            std::fs::read_to_string(canon.join(".git").join("spoolway-id")).is_err(),
            "home mode must write nothing into .git"
        );
    }

    /// `all_workspaces` drops a `project.toml` that fails to parse
    /// (`toml::from_str(..).ok()?`) with no message at all, so a workspace
    /// broken by a stray edit or a bad permission simply stops being found.
    /// `Repo::discover` then falls through to the generic "no spoolway
    /// project found … run `spoolway init`" — which, followed, converts the
    /// clone to repo mode and stamps `.git`, exactly the silent-fallback
    /// `workspace-scan-strict` task describes. The fix must make this name
    /// the broken `project.toml` instead.
    #[test]
    fn a_broken_workspace_file_is_reported_instead_of_silently_skipped() {
        let work = bind_fixture("home-mode-broken-toml");
        let canon = work.canonical().unwrap();
        let (home, _home_guard) = workspace_fixture("home-mode-broken-toml", &canon, "api");
        let project_toml = home
            .join(".spoolway")
            .join("home-mode-broken-toml-ws")
            .join(BINDING_FILE);
        let mut broken = std::fs::read_to_string(&project_toml).unwrap();
        broken.push_str("garbage = [\n");
        std::fs::write(&project_toml, broken).unwrap();

        crate::platform::test_home::with_home(&home, || {
            let err = Repo::discover(&work)
                .expect_err("a workspace file that fails to parse must be reported, not skipped")
                .to_string();
            assert!(
                err.contains(&project_toml.display().to_string()),
                "error must name the broken file {}, got: {err}",
                project_toml.display(),
            );
            assert!(
                !err.contains("no spoolway project found"),
                "must not fall through to the generic not-found message, which tells the \
                 person to run `spoolway init` and so converts this clone to repo mode: {err}",
            );
        });
    }

    /// Everything a 0.6.0 install (or an older, legacy one) could have left
    /// under `~/.spoolway/` beside a real workspace: another 0.6.0
    /// repo-mode home (an ordinary [`Binding`] — `id` and `root`, no
    /// `clones` — with none of a workspace's `config/`/`dispatchers/`
    /// folders beside it), a legacy home with no `project.toml` at all, and
    /// a folder that is no home at all. Shared by the home-mode and
    /// repo-mode variants of acceptance criterion 6's test, below.
    fn seed_0_6_0_siblings(state: &Path) {
        let repo_mode = state.join("repo-mode-home-abc123");
        std::fs::create_dir_all(&repo_mode).unwrap();
        std::fs::write(
            repo_mode.join(BINDING_FILE),
            "id = \"abc123\"\nroot = \"/some/other/checkout\"\n",
        )
        .unwrap();

        let legacy = state.join("spoolway");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("lanes.json"), "[]").unwrap();

        std::fs::create_dir_all(state.join("logs")).unwrap();
    }

    /// Acceptance criterion 6, home-mode case: a `~/.spoolway/` mixing a
    /// real workspace with everything a 0.6.0 (or legacy) install could
    /// have left beside it produces no new error or warning. `all_workspaces`
    /// tells these apart from a workspace by shape — a `clones` key, or a
    /// `config/`/`dispatchers/` folder beside `project.toml` — not merely by
    /// failing to parse, so this pins that every one of them is still
    /// skipped silently rather than now being mistaken for a broken
    /// workspace.
    #[test]
    fn a_mixed_home_from_older_installs_produces_no_new_error() {
        let work = bind_fixture("home-mode-mixed");
        let canon = work.canonical().unwrap();
        let (home, _home_guard) = workspace_fixture("home-mode-mixed", &canon, "api");
        let state = home.join(".spoolway");
        seed_0_6_0_siblings(&state);

        crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work)
                .expect("the real workspace still resolves past everything beside it");
            assert_eq!(
                repo.setup_dir(),
                state.join("home-mode-mixed-ws").join("config"),
                "resolution is unaffected by the repo-mode home, the legacy home, or logs/"
            );
        });
    }

    /// Acceptance criterion 6, repo-mode case: the same mixed `~/.spoolway/`
    /// must not trip up a checkout that is itself in repo mode either —
    /// `bind` scans every workspace under `~/.spoolway/` for every ordinary
    /// command, home mode or not, so a repo-mode project is exactly as
    /// exposed to a stray 0.6.0 sibling as a home-mode one.
    #[test]
    fn a_mixed_home_from_older_installs_does_not_affect_a_repo_mode_project() {
        let (_origin, work, _base_guard) = fixture("repo-mode-mixed");
        let (home, _home_guard) = scratch_home("repo-mode-mixed");
        seed_0_6_0_siblings(&home.join(".spoolway"));

        crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&work)
                .expect("a repo-mode project resolves past everything under ~/.spoolway/");
            assert_eq!(
                repo.setup_dir(),
                work.join(crate::config::STATE_DIR),
                "repo mode reads its own tracked .spoolway/, unaffected by any of it"
            );
        });
    }

    /// Acceptance criterion 3, same-workspace case: one `project.toml`
    /// listing `root` twice — two `clones` entries, two dispatcher folders —
    /// is an error naming both entries rather than silently binding to
    /// whichever `clones[]` happens to be found first.
    #[test]
    fn a_checkout_listed_twice_in_one_workspace_is_refused() {
        let work = bind_fixture("home-mode-dup-same-ws");
        let canon = work.canonical().unwrap();
        let (home, _home_guard) = workspace_fixture("home-mode-dup-same-ws", &canon, "api");
        let record = home
            .join(".spoolway")
            .join("home-mode-dup-same-ws-ws")
            .join(BINDING_FILE);
        std::fs::write(
            &record,
            format!(
                "id = \"home-mode-dup-same-ws\"\nclones = [{{ root = {0:?}, dispatcher = \
                 \"api\" }}, {{ root = {0:?}, dispatcher = \"api-2\" }}]\n",
                canon.display(),
            ),
        )
        .unwrap();

        crate::platform::test_home::with_home(&home, || {
            let err = Repo::discover(&work)
                .expect_err("a checkout listed twice in one workspace must refuse")
                .to_string();
            assert!(
                err.contains(&canon.display().to_string()),
                "error must name the checkout, got: {err}"
            );
            assert!(
                err.contains("api") && err.contains("api-2"),
                "error must name both dispatcher entries, got: {err}"
            );
            assert!(
                err.contains(&record.display().to_string()),
                "error must name the file carrying both entries, got: {err}"
            );
        });
    }

    /// Acceptance criterion 3, cross-workspace case: two different
    /// workspaces each listing the same checkout is just as much a
    /// disagreement as one workspace listing it twice, so it refuses the
    /// same way, naming both `project.toml` files.
    #[test]
    fn a_checkout_listed_by_two_workspaces_is_refused() {
        let work = bind_fixture("home-mode-dup-cross-ws");
        let canon = work.canonical().unwrap();
        let (home, _home_guard) = workspace_fixture("home-mode-dup-cross-ws", &canon, "api");
        let first_record = home
            .join(".spoolway")
            .join("home-mode-dup-cross-ws-ws")
            .join(BINDING_FILE);

        let second = home.join(".spoolway").join("home-mode-dup-cross-ws-ws-2");
        std::fs::create_dir_all(second.join("config")).unwrap();
        let second_record = second.join(BINDING_FILE);
        std::fs::write(
            &second_record,
            format!(
                "id = \"home-mode-dup-cross-ws-2\"\nclones = [{{ root = {:?}, dispatcher = \
                 \"api\" }}]\n",
                canon.display(),
            ),
        )
        .unwrap();

        crate::platform::test_home::with_home(&home, || {
            let err = Repo::discover(&work)
                .expect_err("a checkout two workspaces both list must refuse")
                .to_string();
            assert!(
                err.contains(&first_record.display().to_string())
                    && err.contains(&second_record.display().to_string()),
                "error must name both workspaces' project.toml, got: {err}"
            );
        });
    }

    /// Acceptance criterion 4, the dispatcher half: a hand-edited
    /// `dispatcher = "../../../ESCAPED"` is never joined onto the workspace
    /// folder, which is how a command used to end up creating
    /// `$HOME/ESCAPED/`. The file's own checkouts are refused, naming it, and
    /// a project nowhere near it carries on with one note.
    #[test]
    fn a_dispatcher_that_is_not_one_plain_name_stops_only_its_own_checkouts() {
        let work = bind_fixture("home-mode-dispatcher-escape");
        let canon = work.canonical().unwrap();
        let (home, _home_guard) = workspace_fixture("home-mode-dispatcher-escape", &canon, "api");
        let record = home
            .join(".spoolway")
            .join("home-mode-dispatcher-escape-ws")
            .join(BINDING_FILE);
        std::fs::write(
            &record,
            format!(
                "id = \"home-mode-dispatcher-escape\"\nclones = [{{ root = {:?}, dispatcher = \
                 \"../../../ESCAPED\" }}]\n",
                canon.display(),
            ),
        )
        .unwrap();
        let (_origin, unrelated, _unrelated_guard) =
            fixture("home-mode-dispatcher-escape-unrelated");

        crate::platform::test_home::with_home(&home, || {
            let err = Repo::discover(&work)
                .expect_err("a dispatcher carrying a path separator or `..` must be refused")
                .to_string();
            assert!(
                err.contains(&record.display().to_string())
                    && err.contains("ESCAPED")
                    && err.contains(&canon.display().to_string())
                    && err.contains("fix it by hand"),
                "error must name the file, the value and the entry, got: {err}"
            );
            let (_, broken, skipped) = workspace_clone_lenient(&unrelated).unwrap();
            assert!(broken.is_empty());
            assert_eq!(skipped, vec![record.clone()], "one note, for this file");
            Repo::discover(&unrelated)
                .expect("an unrelated project is not stopped by another workspace's file");
            let new_repo = bind_fixture("home-mode-dispatcher-escape-new");
            assert!(
                workspace_clone_checked(&new_repo).unwrap().is_none(),
                "`init` in a repository no file lists must not be stopped either"
            );
        });
        assert!(
            !home.join("ESCAPED").exists(),
            "must never create a folder outside the workspace"
        );
    }

    /// Two entries naming one dispatcher folder would share one queue. The
    /// refusal names both entries, and a checkout of another workspace is
    /// not affected.
    #[test]
    fn two_entries_naming_one_dispatcher_are_refused_naming_both() {
        let work = bind_fixture("home-mode-dup-dispatcher");
        let other = bind_fixture("home-mode-dup-dispatcher-other");
        let canon = work.canonical().unwrap();
        let other_canon = other.canonical().unwrap();
        let (home, _home_guard) = workspace_fixture("home-mode-dup-dispatcher", &canon, "api");
        std::fs::write(
            home.join(".spoolway")
                .join("home-mode-dup-dispatcher-ws")
                .join(BINDING_FILE),
            format!(
                "id = \"home-mode-dup-dispatcher\"\nclones = [{{ root = {:?}, dispatcher = \
                 \"api\" }}, {{ root = {:?}, dispatcher = \"api\" }}]\n",
                canon.display(),
                other_canon.display(),
            ),
        )
        .unwrap();
        let (_origin, unrelated, _unrelated_guard) = fixture("home-mode-dup-dispatcher-unrelated");

        crate::platform::test_home::with_home(&home, || {
            let err = Repo::discover(&work)
                .expect_err("two entries sharing a dispatcher must refuse")
                .to_string();
            assert!(
                err.contains(&canon.display().to_string())
                    && err.contains(&other_canon.display().to_string()),
                "error must name both entries, got: {err}"
            );
            Repo::discover(&unrelated).expect("an unrelated project carries on");
        });
    }

    /// `doctor` lists a workspace that lists no checkout; spoolway never
    /// removes one, so this is how a person finds it.
    #[test]
    fn a_workspace_listing_no_checkout_is_named() {
        let (home, _home_guard) = scratch_home("empty-workspace-listed");
        let workspace = home.join(".spoolway").join("empty-ws");
        std::fs::create_dir_all(workspace.join("config")).unwrap();
        std::fs::write(
            workspace.join(BINDING_FILE),
            "id = \"empty\"\nclones = []\n",
        )
        .unwrap();
        let full = home.join(".spoolway").join("full-ws");
        std::fs::create_dir_all(full.join("config")).unwrap();
        std::fs::write(
            full.join(BINDING_FILE),
            "id = \"full\"\nclones = [{ root = \"/x\", dispatcher = \"x\" }]\n",
        )
        .unwrap();

        crate::platform::test_home::with_home(&home, || {
            assert_eq!(workspaces_listing_no_checkout(), vec![workspace.clone()]);
        });
    }

    /// Acceptance criterion 4, the UTF-8 half: `create_workspace`,
    /// `join_workspace` and `move_clone` all refuse a `root` with bytes that
    /// are not valid UTF-8 rather than let it reach `write_workspace`, where
    /// it could only be recorded lossily (or fail with `toml`'s own, less
    /// specific, serialization error).
    #[cfg(unix)]
    #[test]
    fn a_clone_path_that_is_not_valid_utf8_is_refused_rather_than_stored_lossily() {
        use std::os::unix::ffi::OsStringExt;

        let parent = crate::scratch::root("init-home-non-utf8");
        std::fs::create_dir_all(&parent).unwrap();
        let mut bytes = parent.as_os_str().to_os_string().into_vec();
        bytes.extend_from_slice(b"/bad-\xff-name");
        let root = PathBuf::from(std::ffi::OsString::from_vec(bytes));

        let (home, _home_guard) = scratch_home("home-mode-non-utf8");
        crate::platform::test_home::with_home(&home, || {
            let messages = [
                create_workspace(&root).err().map(|e| e.to_string()),
                join_workspace(&root, "whatever")
                    .err()
                    .map(|e| e.to_string()),
                move_clone(&root, "whatever", None)
                    .err()
                    .map(|e| e.to_string()),
            ];
            for message in messages {
                let message = message.expect("each writer must refuse rather than succeed");
                assert!(
                    message.contains("UTF-8"),
                    "error must say the path is not valid UTF-8, got: {message}"
                );
            }
        });
    }

    /// Bug: `init` took its root from [`run`], whose `from_utf8_lossy` turned
    /// a `0xFF` byte into U+FFFD before [`require_utf8_root`] saw it, so the
    /// lossy spelling was stored and never matched again. [`toplevel_raw`],
    /// what `init` now resolves its root with, keeps git's bytes as they are.
    // Not on macOS: APFS refuses a file name that is not valid UTF-8 ("Illegal
    // byte sequence"), so the checkout this builds cannot exist there.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn init_resolves_a_non_utf8_checkout_losslessly_so_it_is_refused() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let parent = crate::scratch::root("init-toplevel-non-utf8");
        std::fs::create_dir_all(&parent).unwrap();
        let mut bytes = parent.as_os_str().to_os_string().into_vec();
        bytes.extend_from_slice(b"/bad-\xff-name");
        let checkout = PathBuf::from(std::ffi::OsString::from_vec(bytes));
        std::fs::create_dir_all(&checkout).unwrap();
        git(&checkout, &["init", "-q"]);

        let root = toplevel_raw(&checkout).unwrap();
        assert!(
            root.as_os_str().as_bytes().ends_with(b"/bad-\xff-name"),
            "the toplevel must keep git's raw bytes, got {root:?}"
        );

        let (home, _home_guard) = scratch_home("init-toplevel-non-utf8");
        crate::platform::test_home::with_home(&home, || {
            let message = create_workspace(&root)
                .expect_err("a non-UTF-8 root must be refused, not stored lossily")
                .to_string();
            assert!(message.contains("UTF-8"), "got: {message}");
        });
    }

    /// The same checkout, asked about from one of its own linked worktrees —
    /// a lane's own worktree carries no `.spoolway/` either, and there is no
    /// branch-local workspace config to be local about, so it resolves
    /// exactly as the main checkout does.
    #[test]
    fn home_mode_resolves_from_a_linked_worktree() {
        let work = bind_fixture("home-mode-worktree");
        let canon = work.canonical().unwrap();
        let (home, _home_guard) = workspace_fixture("home-mode-worktree", &canon, "api");
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        std::fs::write(work.join("README"), "hello\n").unwrap();
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-q", "-m", "root"]);
        let lane = crate::scratch::root("home-mode-worktree-lane");
        let _ = std::fs::remove_dir_all(&lane);
        git(
            &work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/x",
                lane.to_str().unwrap(),
            ],
        );

        crate::platform::test_home::with_home(&home, || {
            let repo = Repo::discover(&lane)
                .expect("a linked worktree of a home-mode clone resolves the same way");
            assert_eq!(repo.root, canon);
            assert_eq!(
                repo.setup_dir(),
                home.join(".spoolway")
                    .join("home-mode-worktree-ws")
                    .join("config")
            );
        });
    }

    /// A lane's worktree is refused the setup commands in home mode as it is
    /// in repo mode, because `config set` and `override drop` would change the
    /// workspace config every clone shares, or the person's private overrides.
    /// The person's own checkout, and a linked worktree of theirs outside the
    /// dispatcher's worktree folder, are not refused.
    #[test]
    fn a_lane_in_home_mode_is_refused_setup_commands_but_the_person_is_not() {
        let work = bind_fixture("home-mode-lane-refused");
        let canon = work.canonical().unwrap();
        let (home, _home_guard) = workspace_fixture("home-mode-lane-refused", &canon, "api");
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        std::fs::write(work.join("README"), "hello\n").unwrap();
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-q", "-m", "root"]);

        crate::platform::test_home::with_home(&home, || {
            let own = Repo::discover(&work).unwrap();
            let lane = own.worktree_root().join("task-x");
            std::fs::create_dir_all(lane.parent().unwrap()).unwrap();
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/x",
                    lane.to_str().unwrap(),
                ],
            );
            let elsewhere = crate::scratch::root("home-mode-lane-refused-elsewhere");
            let _ = std::fs::remove_dir_all(&elsewhere);
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/y",
                    elsewhere.to_str().unwrap(),
                ],
            );

            let in_lane = Repo::discover(&lane).unwrap();
            let err = in_lane
                .refuse_in_lane(
                    &crate::commands::refusal::OVERRIDE_DROP,
                    "the overrides layer",
                )
                .expect_err("a lane in home mode must be refused, as in repo mode");
            assert!(
                err.to_string()
                    .contains("a lane does not change the project's setup"),
                "{err}"
            );
            assert!(in_lane.in_lane_worktree());
            let err = in_lane
                .tracked_write_root(
                    &crate::commands::refusal::CONFIG_SET,
                    "config",
                    "config set a b",
                )
                .expect_err("`config set` in a home-mode lane must be refused");
            assert!(
                err.to_string()
                    .contains("a lane does not change the project's setup"),
                "{err}"
            );
            own.tracked_write_root(
                &crate::commands::refusal::CONFIG_SET,
                "config",
                "config set a b",
            )
            .expect("the person's own checkout may write the workspace config");

            own.refuse_in_lane(
                &crate::commands::refusal::OVERRIDE_DROP,
                "the overrides layer",
            )
            .expect("the person's own checkout is not a lane");
            assert!(!own.in_lane_worktree());
            Repo::discover(&elsewhere)
                .unwrap()
                .refuse_in_lane(
                    &crate::commands::refusal::OVERRIDE_DROP,
                    "the overrides layer",
                )
                .expect("a worktree outside the dispatcher's worktree folder is not a lane");

            // A lane that changed into the main checkout is told apart by
            // its environment, which the caller hands over.
            let env_lane = own.clone().with_lane_env(true);
            assert!(
                !env_lane.in_lane_worktree(),
                "the folder is still not a lane's"
            );
            let err = env_lane
                .refuse_in_lane(
                    &crate::commands::refusal::OVERRIDE_DROP,
                    "the overrides layer",
                )
                .expect_err("a lane's environment in the main checkout must be refused");
            assert!(err.to_string().contains("into your report"), "{err}");
            let err = env_lane
                .tracked_write_root(
                    &crate::commands::refusal::CONFIG_SET,
                    "config",
                    "config set a b",
                )
                .expect_err("`config set` from a lane's environment must be refused");
            assert!(err.to_string().contains("into your report"), "{err}");
        });
    }

    /// A lane whose branch carries no `.spoolway/` borrows the main
    /// checkout's, so its `checkout` is `root` as in home mode. It is still
    /// a lane: the overrides layer and the tracked write are refused, and
    /// the tracked refusal is the lane's, which prints no `-C` line for the
    /// lane to run.
    #[test]
    fn a_borrowed_lane_in_repo_mode_is_refused_setup_commands() {
        let (_origin, work, _base_guard) = fixture("borrowed-lane-refused");
        let (home, _home_guard) = scratch_home("borrowed-lane-refused");
        crate::platform::test_home::with_home(&home, || {
            let own = Repo::discover(&work).unwrap();
            let lane = own.worktree_root().join("task-x");
            std::fs::create_dir_all(lane.parent().unwrap()).unwrap();
            git(
                &work,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/x",
                    lane.to_str().unwrap(),
                ],
            );
            git(&lane, &["rm", "-q", "-r", crate::config::STATE_DIR]);
            git(&lane, &["commit", "-q", "-m", "drop the control plane"]);

            let in_lane = Repo::discover(&lane).unwrap();
            assert!(in_lane.borrowed && in_lane.checkout == in_lane.root);
            let err = in_lane
                .refuse_in_lane(
                    &crate::commands::refusal::OVERRIDE_DROP,
                    "the overrides layer",
                )
                .expect_err("a borrowed lane is a lane");
            assert!(
                err.to_string()
                    .contains("a lane does not change the project's setup"),
                "{err}"
            );
            let err = in_lane
                .tracked_write_root(
                    &crate::commands::refusal::CONFIG_SET,
                    "config",
                    "config set a b",
                )
                .expect_err("a borrowed lane may not write the main checkout's setup");
            let said = err.to_string();
            assert!(
                said.contains("a lane does not change the project's setup"),
                "{said}"
            );
            assert!(!said.contains("spoolway -C"), "{said}");
        });
    }

    /// A checkout carrying a tracked `.spoolway/` *and* listed by a
    /// workspace is ambiguous — refused, naming both the tracked directory
    /// and the workspace's own record.
    #[test]
    fn home_mode_refuses_a_checkout_that_also_carries_a_tracked_spoolway() {
        let work = bind_fixture("home-mode-conflict");
        let canon = work.canonical().unwrap();
        std::fs::create_dir_all(work.join(crate::config::STATE_DIR)).unwrap();
        std::fs::write(work.join(crate::config::STATE_DIR).join("config.toml"), "").unwrap();
        let (home, _home_guard) = workspace_fixture("home-mode-conflict", &canon, "api");

        let err = crate::platform::test_home::with_home(&home, || Repo::discover(&work))
            .expect_err("a checkout cannot be both a tracked project and a workspace clone");
        let said = format!("{err:#}");
        assert!(said.contains(".spoolway"), "{said}");
        assert!(said.contains(BINDING_FILE), "{said}");
    }

    /// Nothing here names the checkout being asked about, but a workspace
    /// elsewhere lists a clone whose folder is gone, and the checkout being
    /// asked about shares that clone's root commit — exactly the case
    /// [`join_workspace`] would take its queue over for. The "no spoolway
    /// project found" error names that workspace, with the exact,
    /// shell-quoted `init --workspace` line that takes it over, and the old
    /// path that clone used to be at.
    #[test]
    fn no_project_found_lists_a_stale_clone_with_its_workspace_line() {
        let missing = crate::scratch::root("home-mode-stale-gone");
        std::fs::create_dir_all(&missing).unwrap();
        crate::scratch::git_init(&missing, &["-b", "main"]);
        run(
            &missing,
            "git",
            &["commit", "--allow-empty", "-q", "-m", "root"],
        )
        .unwrap();
        let commit = root_commit(&missing).expect("a real commit has a root commit");

        // A clone of the same repository, taken before `missing` is removed
        // — the checkout that replaces it, sharing its root commit.
        let elsewhere = crate::scratch::root("home-mode-stale-elsewhere");
        let _ = std::fs::remove_dir_all(&elsewhere);
        run(
            missing.parent().unwrap(),
            "git",
            &[
                "clone",
                "-q",
                missing.to_str().unwrap(),
                elsewhere.to_str().unwrap(),
            ],
        )
        .unwrap();

        std::fs::remove_dir_all(&missing).unwrap();

        let (home, _home_guard) = scratch_home("home-mode-stale");
        let workspace = home.join(".spoolway").join("home-mode-stale-ws");
        std::fs::create_dir_all(workspace.join("config")).unwrap();
        std::fs::write(workspace.join("config").join("config.toml"), "").unwrap();
        std::fs::write(
            workspace.join(BINDING_FILE),
            format!(
                "id = \"home-mode-stale\"\nclones = [{{ root = {:?}, dispatcher = \"api\", \
                 root_commit = {commit:?} }}]\n",
                missing.display(),
            ),
        )
        .unwrap();

        let err = crate::platform::test_home::with_home(&home, || Repo::discover(&elsewhere))
            .expect_err("the clone of the same repository is still not a project itself");
        let said = format!("{err:#}");
        assert!(
            said.contains("spoolway init --workspace 'home-mode-stale-ws'"),
            "{said}"
        );
        assert!(said.contains(&missing.display().to_string()), "{said}");
    }

    /// The same hint, withheld: a workspace's gone entry recorded no root
    /// commit at all (an entry a version before that field existed wrote,
    /// or one for a `root` that never had any commits), so nothing proves
    /// the checkout asking is the clone that moved — `join_workspace` would
    /// never take this over either, so the hint must not promise it would.
    #[test]
    fn no_project_found_omits_a_stale_clone_with_no_root_commit_to_match() {
        let missing = crate::scratch::root("home-mode-stale-no-commit-gone");
        let (home, _home_guard) = workspace_fixture("home-mode-stale-no-commit", &missing, "api");
        let elsewhere = crate::scratch::root("home-mode-stale-no-commit-elsewhere");
        let _ = std::fs::remove_dir_all(&elsewhere);
        std::fs::create_dir_all(&elsewhere).unwrap();
        crate::scratch::git_init(&elsewhere, &["-b", "main"]);
        run(
            &elsewhere,
            "git",
            &["commit", "--allow-empty", "-q", "-m", "root"],
        )
        .unwrap();

        let err = crate::platform::test_home::with_home(&home, || Repo::discover(&elsewhere))
            .expect_err("an unlisted checkout is still not a project");
        let said = format!("{err:#}");
        assert!(
            !said.contains("--workspace"),
            "no entry here can be taken over, so no line should offer to: {said}"
        );
    }

    /// Six clones joining one workspace at once must all end up listed:
    /// [`join_workspace`] reads `project.toml`, adds its own entry, and
    /// writes the whole file back, with nothing serializing that
    /// read-modify-write against a sibling doing the same thing at the same
    /// time. Two joins racing between the read and the write each write
    /// back a `clones` list that is missing whichever entries landed after
    /// their own read — a lost update, not a crash, so every racer still
    /// reports success.
    #[test]
    fn six_concurrent_joins_all_end_up_listed() {
        let (home, _home_guard) = scratch_home("concurrent-joins");
        let first = crate::scratch::root("concurrent-joins-root-0");
        let _ = std::fs::remove_dir_all(&first);
        std::fs::create_dir_all(&first).unwrap();
        crate::scratch::git_init(&first, &["-q", "-b", "main"]);

        let workspace_name = crate::platform::test_home::with_home(&home, || {
            let clone = create_workspace(&first).expect("the first clone creates the workspace");
            clone
                .workspace
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        });

        let joiners = 5;
        let roots: Vec<crate::scratch::ScratchRoot> = (0..joiners)
            .map(|n| {
                let root = crate::scratch::root(&format!("concurrent-joins-root-{}", n + 1));
                let _ = std::fs::remove_dir_all(&root);
                std::fs::create_dir_all(&root).unwrap();
                crate::scratch::git_init(&root, &["-q", "-b", "main"]);
                root
            })
            .collect();

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(joiners));
        let handles: Vec<_> = roots
            .iter()
            .map(|root| root.to_path_buf())
            .map(|root| {
                let home = home.clone();
                let name = workspace_name.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    crate::platform::test_home::with_home(&home, || join_workspace(&root, &name))
                })
            })
            .collect();
        let results: Vec<Result<(WorkspaceClone, Option<PathBuf>)>> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();
        for result in &results {
            assert!(
                result.is_ok(),
                "no joiner sees an error: {:?}",
                result.as_ref().err().map(|e| format!("{e:#}"))
            );
        }

        let workspace = home.join(".spoolway").join(&workspace_name);
        let parsed: WorkspaceToml =
            toml::from_str(&std::fs::read_to_string(workspace.join(BINDING_FILE)).unwrap())
                .unwrap();
        let listed: std::collections::BTreeSet<PathBuf> =
            parsed.clones.iter().map(|c| c.root.clone()).collect();
        let expected: std::collections::BTreeSet<PathBuf> = std::iter::once(first.to_path_buf())
            .chain(roots.iter().map(|r| r.to_path_buf()))
            .collect();
        assert_eq!(
            listed, expected,
            "every racing join must still be listed, not lost to a concurrent write"
        );
    }

    /// `WorkspaceLock::acquire` no longer `mkdir -p`s its lock file's
    /// parent, and both `join_workspace` and `move_clone` check a workspace
    /// exists before ever reaching it — so naming a workspace that was
    /// never created leaves nothing under `~/.spoolway/`, not even the
    /// folder the lock file would have sat in.
    #[test]
    fn joining_a_workspace_that_does_not_exist_creates_no_folder() {
        let (home, _home_guard) = scratch_home("join-missing-workspace");
        let root = crate::scratch::root("join-missing-workspace-root");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-q", "-b", "main"]);

        crate::platform::test_home::with_home(&home, || {
            let err = join_workspace(&root, "never-created").err().unwrap();
            assert!(
                format!("{err:#}").contains("no workspace named never-created"),
                "{err:#}"
            );
        });
        assert!(
            !home.join(".spoolway").join("never-created").exists(),
            "a missing workspace must not be minted into existence by trying to join it"
        );
    }

    /// Acceptance: a join into a workspace whose `config/` has gone missing
    /// is refused, naming that path, rather than handed a dispatcher folder
    /// that reads nothing.
    #[test]
    fn joining_a_workspace_with_no_config_is_refused() {
        let (home, _home_guard) = scratch_home("join-no-config");
        let workspace = home.join(".spoolway").join("half-made");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join(BINDING_FILE),
            "id = \"half-made\"\nclones = []\n",
        )
        .unwrap();
        let root = crate::scratch::root("join-no-config-root");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-q", "-b", "main"]);

        crate::platform::test_home::with_home(&home, || {
            let err = join_workspace(&root, "half-made").err().unwrap();
            assert!(
                format!("{err:#}").contains(&workspace.join("config").display().to_string()),
                "the refusal names the missing config/ path: {err:#}"
            );
        });
        assert!(
            !workspace.join("dispatchers").exists(),
            "no dispatcher folder is created for a workspace with no config/"
        );
    }

    /// Leaving a workspace never deletes its folder, even when the clone list
    /// is empty: an unlisted `dispatchers/<name>/` folder (left by hand-editing
    /// a clone out of `project.toml`) and a customised `config/` stay where
    /// they are, so nothing a person might still need is lost.
    #[test]
    fn a_workspace_left_with_no_checkout_keeps_its_folder_and_everything_in_it() {
        let (home, _home_guard) = scratch_home("leave-keeps-folder");
        let workspace = home.join(".spoolway").join("c1-5te017");
        let archive = workspace
            .join("dispatchers")
            .join("old-clone")
            .join("archive");
        std::fs::create_dir_all(&archive).unwrap();
        std::fs::create_dir_all(workspace.join("config")).unwrap();
        std::fs::write(archive.join("old-task.md"), "kept\n").unwrap();
        std::fs::write(
            workspace.join("config").join("config.toml"),
            "[agents.claude]\nconcurrency = 9\n",
        )
        .unwrap();
        std::fs::write(
            workspace.join(BINDING_FILE),
            "id = \"c1-5te017\"\nclones = []\n",
        )
        .unwrap();

        crate::platform::test_home::with_home(&home, || {
            left_empty(&workspace).unwrap();
        });

        assert!(
            archive.join("old-task.md").is_file(),
            "an unlisted dispatcher folder's archive must survive the last checkout leaving"
        );
        assert!(
            workspace.join("config").join("config.toml").is_file(),
            "the workspace's customised config/ must survive the last checkout leaving"
        );
    }

    /// The task's read-only case: a join into a workspace folder it cannot
    /// write fails naming a path inside that workspace, and leaves no
    /// `dispatchers/<name>` behind for a retry to step around as `<name>-2`.
    #[cfg(unix)]
    #[test]
    fn joining_a_read_only_workspace_names_the_path_and_leaves_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::scratch::root("join-read-only-root");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-q", "-b", "main"]);
        let (home, _home_guard) =
            workspace_fixture("join-read-only", Path::new("/elsewhere"), "other");
        let workspace = home.join(".spoolway").join("join-read-only-ws");
        std::fs::create_dir_all(workspace.join("dispatchers")).unwrap();
        let before = std::fs::read_to_string(workspace.join(BINDING_FILE)).unwrap();

        std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(0o555)).unwrap();
        // Root ignores the mode bits, so there is nothing to test there.
        let writable = std::fs::write(workspace.join("probe"), "").is_ok();
        let result = (!writable).then(|| {
            crate::platform::test_home::with_home(&home, || {
                join_workspace(&root, "join-read-only-ws")
            })
        });
        std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(0o755)).unwrap();
        let Some(result) = result else { return };

        let err = format!(
            "{:#}",
            result.expect_err("a read-only workspace refuses the join")
        );
        assert!(
            err.contains(&workspace.display().to_string()),
            "the error names a path in the workspace: {err}"
        );
        assert_eq!(
            std::fs::read_dir(workspace.join("dispatchers"))
                .unwrap()
                .count(),
            0,
            "no dispatcher folder is left behind"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join(BINDING_FILE)).unwrap(),
            before,
            "project.toml is untouched"
        );
    }

    /// One throwaway git checkout under its own scratch root, for the
    /// `move_clone` tests below — each needs several, none sharing a
    /// basename with another unless a test asks for exactly that.
    fn move_test_checkout(
        root_name: &str,
        basename: &str,
    ) -> (PathBuf, crate::scratch::ScratchRoot) {
        let base = crate::scratch::root(root_name);
        let root = base.join(basename);
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-q", "-b", "main"]);
        (root, base)
    }

    /// `move_clone`'s whole point: a clone moves to another workspace, its
    /// dispatcher folder — and whatever is in it — moving with it, and the
    /// workspace it came from no longer listing it.
    #[test]
    fn move_clone_moves_the_clone_and_its_dispatcher_folder() {
        let (home, _home_guard) = scratch_home("move-basic");
        let (root_a, _root_a_guard) = move_test_checkout("move-basic-a", "api");
        let (root_b, _root_b_guard) = move_test_checkout("move-basic-b", "other");

        let (from_workspace, from_home, to_name) =
            crate::platform::test_home::with_home(&home, || {
                let a = create_workspace(&root_a).unwrap();
                let b = create_workspace(&root_b).unwrap();
                let home_dir = a.home_dir();
                (
                    a.workspace,
                    home_dir,
                    b.workspace
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                )
            });
        std::fs::write(from_home.join("marker"), "queued-work").unwrap();

        let moved = crate::platform::test_home::with_home(&home, || {
            move_clone(&root_a, &to_name, None).unwrap()
        });

        assert_eq!(
            moved.workspace.file_name().unwrap().to_string_lossy(),
            to_name
        );
        assert!(
            moved.home_dir().join("marker").is_file(),
            "the dispatcher folder's own contents move with it"
        );
        assert!(!from_home.exists(), "the old dispatcher folder is gone");

        crate::platform::test_home::with_home(&home, || {
            let now = workspace_clone_checked(&root_a).unwrap().unwrap();
            assert_eq!(now.workspace, moved.workspace);
            let from_parsed: WorkspaceToml = toml::from_str(
                &std::fs::read_to_string(from_workspace.join(BINDING_FILE)).unwrap(),
            )
            .unwrap();
            assert!(
                from_parsed.clones.is_empty(),
                "the source workspace no longer lists the moved clone"
            );
        });
    }

    /// The whole point of the `git worktree repair` pass this runs after a
    /// successful move: a worktree cut under the clone's own dispatcher
    /// folder before the move rides along with it, and the main checkout's
    /// `.git/worktrees` resolves it at its new path afterwards, not the one
    /// the rename just carried the folder away from.
    #[test]
    fn move_clone_repairs_a_real_worktree_it_carried_across() {
        let (home, _home_guard) = scratch_home("move-repair");
        let (root_a, _root_a_guard) = move_test_checkout("move-repair-a", "api");
        std::fs::write(root_a.join("seed"), "seed\n").unwrap();
        run(&root_a, "git", &["add", "seed"]).unwrap();
        run(&root_a, "git", &["commit", "-qm", "seed"]).unwrap();
        let (root_b, _root_b_guard) = move_test_checkout("move-repair-b", "other");

        let (from_home, to_name) = crate::platform::test_home::with_home(&home, || {
            let a = create_workspace(&root_a).unwrap();
            let b = create_workspace(&root_b).unwrap();
            let from_home = a.home_dir();
            std::fs::create_dir_all(from_home.join("worktrees")).unwrap();
            run(
                &root_a,
                "git",
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "task/lane",
                    &from_home
                        .join("worktrees")
                        .join("lane")
                        .display()
                        .to_string(),
                ],
            )
            .unwrap();
            (
                from_home,
                b.workspace
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            )
        });
        assert!(
            slashed(run(&root_a, "git", &["worktree", "list"]).unwrap())
                .contains(&slashed(from_home.display().to_string())),
            "the fixture's own worktree is recorded under the old dispatcher folder to begin \
             with"
        );

        let moved = crate::platform::test_home::with_home(&home, || {
            move_clone(&root_a, &to_name, None).unwrap()
        });

        let new_worktree = moved.home_dir().join("worktrees").join("lane");
        assert!(
            new_worktree.is_dir(),
            "the worktree rode along with the move"
        );
        let listed = run(&root_a, "git", &["worktree", "list"]).unwrap();
        assert!(
            slashed(&listed).contains(&slashed(new_worktree.display().to_string())),
            "the main checkout resolves the worktree at its new path; got:\n{listed}"
        );
        assert!(
            !slashed(&listed).contains(&slashed(
                from_home
                    .join("worktrees")
                    .join("lane")
                    .display()
                    .to_string()
            )),
            "and no longer names the old one; got:\n{listed}"
        );
    }

    /// Acceptance criterion: a move is refused while a dispatcher is
    /// running over the clone's current folder, and leaves both workspaces
    /// untouched — it succeeds once that dispatcher stops.
    #[test]
    fn move_clone_refuses_while_a_dispatcher_is_running_then_succeeds_once_it_stops() {
        let (home, _home_guard) = scratch_home("move-locked");
        let (root_a, _root_a_guard) = move_test_checkout("move-locked-a", "api");
        let (root_b, _root_b_guard) = move_test_checkout("move-locked-b", "other");

        let (from_home, to_name) = crate::platform::test_home::with_home(&home, || {
            create_workspace(&root_a).unwrap();
            let b = create_workspace(&root_b).unwrap();
            let from_home = workspace_clone_checked(&root_a)
                .unwrap()
                .unwrap()
                .home_dir();
            (
                from_home,
                b.workspace
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            )
        });

        let lock =
            crate::lock::Lock::acquire(&from_home.join(crate::lock::LOCK_FILE), None).unwrap();
        let err =
            crate::platform::test_home::with_home(&home, || move_clone(&root_a, &to_name, None))
                .unwrap_err();
        assert!(
            format!("{err:#}").contains("cannot move while a dispatcher is running"),
            "{err:#}"
        );
        drop(lock);

        crate::platform::test_home::with_home(&home, || move_clone(&root_a, &to_name, None))
            .expect("the move succeeds once the dispatcher is gone");
    }

    /// A destination whose dispatcher folder already has the name the
    /// moved clone's folder carries is refused rather than silently
    /// renamed — `--dispatcher <name>` is what hands it over under a name
    /// chosen on purpose.
    #[test]
    fn move_clone_refuses_a_taken_dispatcher_name_until_one_is_chosen() {
        let (home, _home_guard) = scratch_home("move-collide");
        let (root_a, _root_a_guard) = move_test_checkout("move-collide-a", "api");
        let (root_b, _root_b_guard) = move_test_checkout("move-collide-b", "other");
        let (colliding, _colliding_guard) = move_test_checkout("move-collide-c", "api");

        let to_name = crate::platform::test_home::with_home(&home, || {
            create_workspace(&root_a).unwrap();
            let b = create_workspace(&root_b).unwrap();
            let name = b
                .workspace
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            join_workspace(&colliding, &name).unwrap();
            name
        });

        let err =
            crate::platform::test_home::with_home(&home, || move_clone(&root_a, &to_name, None))
                .unwrap_err();
        let said = format!("{err:#}");
        assert!(said.contains("--dispatcher"), "{said}");

        let moved = crate::platform::test_home::with_home(&home, || {
            move_clone(&root_a, &to_name, Some("api-2")).unwrap()
        });
        assert_eq!(moved.dispatcher, "api-2");
    }

    /// Acceptance criterion: a 0.6.0 repo-mode home — an ordinary `Binding`
    /// with no `clones` key — is never accepted by `move_clone` as a
    /// destination, the same as it is never listed in `init`'s menu.
    #[test]
    fn move_clone_refuses_a_0_6_0_repo_mode_home_as_a_destination() {
        let (home, _home_guard) = scratch_home("move-0-6-0-dest");
        let (root_a, _root_a_guard) = move_test_checkout("move-0-6-0-dest-a", "api");
        let repo_mode_home = home.join(".spoolway").join("repo-mode-home-abc123");
        std::fs::create_dir_all(&repo_mode_home).unwrap();
        std::fs::write(
            repo_mode_home.join(BINDING_FILE),
            "id = \"abc123\"\nroot = \"/some/other/checkout\"\n",
        )
        .unwrap();

        crate::platform::test_home::with_home(&home, || {
            create_workspace(&root_a).unwrap();
            let err = move_clone(&root_a, "repo-mode-home-abc123", None).unwrap_err();
            let said = format!("{err:#}");
            assert!(
                said.contains("is not a workspace spoolway can move a clone into"),
                "{said}"
            );
            assert!(said.contains("spoolway init --setup home"), "{said}");
        });
    }

    /// A scratch repository with one commit, for a test that runs a hook.
    fn hooked_repo(name: &str) -> crate::scratch::ScratchRoot {
        let root = crate::scratch::root(name);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "main"]);
        run(
            &root,
            "git",
            &["commit", "--allow-empty", "-q", "-m", "root"],
        )
        .unwrap();
        root
    }

    /// Write `body` as an executable script at `path`.
    #[cfg(unix)]
    fn write_script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The limit the hook tests give git. It has to outlast git and a shell
    /// starting under a loaded parallel run, or the kill lands before the
    /// hook has written its child's pid and the test fails for a reason
    /// that has nothing to do with the kill.
    const HOOK_TEST_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

    /// A git hook that never exits is stopped, named, and its children go
    /// with it. Before the bound, `git worktree add` ran through `output()`
    /// and a hung husky `post-checkout` held the dispatcher's pass for ever.
    #[test]
    #[cfg(unix)]
    fn a_git_hook_past_its_limit_is_stopped_and_named() {
        let root = hooked_repo("git-hook-limit");
        let child_pid = root.join("child.pid");
        write_script(
            &root.join(".git/hooks/post-checkout"),
            &format!("sleep 300 &\necho $! >'{}'\nwait", child_pid.display()),
        );
        let path_arg = root.join("wt").display().to_string();

        let began = std::time::Instant::now();
        let err = run_git_hooked_within(
            &root,
            &["worktree", "add", "-b", "lane", &path_arg],
            &[],
            &["post-checkout"],
            HOOK_TEST_LIMIT,
        )
        .unwrap_err();

        assert!(began.elapsed() < std::time::Duration::from_secs(60));
        assert!(err.downcast_ref::<GitTimedOut>().is_some(), "{err:#}");
        // Naming the hook reads `/proc`, which only Linux has; elsewhere the
        // message lists the hooks it could have been.
        #[cfg(target_os = "linux")]
        {
            let said = format!("{err:#}");
            assert!(said.contains("its `post-checkout` git hook"), "{said}");
            assert!(said.contains("was stopped after"), "{said}");
        }
        let child: u32 = std::fs::read_to_string(&child_pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            !crate::headless::alive(child),
            "the hook's child outlived the kill"
        );
    }

    /// A hook directory set with `core.hooksPath` is where the hook is looked
    /// for. Husky 9 sets it to `.husky/_`, whose stub runs the real hook, so a
    /// match on a directory called `hooks` never named it. Linux only: naming
    /// a hook reads `/proc`.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_hook_under_core_hooks_path_is_named() {
        let root = hooked_repo("git-hook-hooks-path");
        run(&root, "git", &["config", "core.hooksPath", ".husky/_"]).unwrap();
        write_script(&root.join(".husky/_/pre-commit"), "sh .husky/pre-commit");
        write_script(&root.join(".husky/pre-commit"), "sleep 300");
        std::fs::write(root.join("file"), "x").unwrap();
        run(&root, "git", &["add", "file"]).unwrap();

        let err = run_git_hooked_within(
            &root,
            &["commit", "-q", "-m", "x"],
            &[],
            &["pre-commit", "commit-msg"],
            HOOK_TEST_LIMIT,
        )
        .unwrap_err();

        let said = format!("{err:#}");
        assert!(said.contains("its `pre-commit` git hook"), "{said}");
    }

    /// A call stuck on something that is not a hook is not blamed on one: the
    /// message says it was still running and lists the hooks it could have
    /// been, rather than telling the person to fix a hook that is fine.
    #[test]
    #[cfg(unix)]
    fn a_stuck_call_with_no_hook_in_sight_does_not_blame_one() {
        let root = hooked_repo("git-hook-unseen");

        let err = run_git_hooked_within(
            &root,
            &["-c", "alias.hold=!sleep 300", "hold"],
            &[],
            &["post-checkout"],
            std::time::Duration::from_secs(2),
        )
        .unwrap_err();

        let said = format!("{err:#}");
        assert!(said.contains("was still running after"), "{said}");
        assert!(said.contains("`post-checkout`"), "{said}");
        assert!(!said.contains("because its"), "{said}");
    }

    /// A hooked call that finishes in time answers like `run_with_env`.
    #[test]
    #[cfg(unix)]
    fn a_hooked_git_call_inside_its_limit_answers_normally() {
        let root = crate::scratch::root("git-hook-fast");
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "main"]);
        let branch = run_git_hooked(&root, &["symbolic-ref", "--short", "HEAD"], &[], &[]).unwrap();
        assert_eq!(branch.trim(), "main");
        let err = run_git_hooked(&root, &["no-such-subcommand"], &[], &[]).unwrap_err();
        assert!(format!("{err:#}").contains("failed"), "{err:#}");
    }
}
