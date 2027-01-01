//! A job: a five-field cron expression plus a pipeline, pointed at a routine
//! target. The dispatcher's own pass fires a job when the local clock crosses
//! its expression, queueing the routine through the same path the
//! routines tab runs, as one batch.
//!
//! A job runs one whole top-level routine folder, and a routine has at most
//! one job. A job on a task file, on a folder below a routine, or on a
//! routine another enabled job also runs is named and never fires, by
//! [`Job::refusal`], so the routines tab can show one job beside each routine.
//!
//! A job lives in one of two TOML stores: `jobs.toml` in this machine's
//! per-project home ([`Scope::User`], the default) or `.spoolway/jobs.toml`
//! in the checkout ([`Scope::Project`], tracked and shared). Its firing
//! history lives in a JSON file in machine home — a fired minute is a fact
//! about this machine. A project job in a home-mode workspace is the one
//! exception: its store is shared by every clone, so its history is one file
//! in the workspace, and the clone that holds its copy is named there.
//!
//! Reads dominate. The two stores are written by bare `spoolway`'s routines
//! tab, through [`write`] and [`delete_in`], and by `spoolway
//! pipeline rename`, which moves a renamed pipeline's jobs onto the new
//! name. The routines tab's job items act on the routine's own job, and its
//! delete routine deletes every job pointing into the routine it removes.
//! A missing store is an empty list, not an error, so a project with no job in
//! it lists nothing and the dispatcher behaves exactly as it does today.
//!
//! A missed window stays missed: a job is only ever asked whether it matches
//! the *current* minute, so a window that passed while no dispatcher ran is
//! never queued later.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Span, Timestamp, ZonedDateTime};
use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, Item, Table};

use crate::cron::Cron;
use crate::pipeline::Pipelines;
use crate::problem_log::{Kind, Problem};
use crate::repo::Repo;

/// File recording when each job last fired: in machine home beside
/// `lanes.json` and `usage.jsonl`, and in a home-mode workspace's own folder
/// for its project jobs — see [`Repo::project_jobs_state_file`].
pub const STATE_FILE: &str = "jobs.state.json";

/// How a job's `fired_minute` and `skipped_minute` are stamped: local time
/// to the minute. Six dispatcher passes across one 03:00 all render the same
/// string, so the job fires once.
const MINUTE_FMT: &str = "%Y-%m-%dT%H:%M";

/// Which store a job was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    User,
    Project,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Scope::User => "user",
            Scope::Project => "project",
        }
    }
}

/// One job as its `[jobs.<name>]` table declares it. Not
/// `deny_unknown_fields`: one misspelt key must not refuse the whole store.
/// The keys it drops are collected into [`Job::unknown_keys`] instead, and
/// that job is named and not fired.
#[derive(Debug, Clone, Deserialize)]
pub struct JobSpec {
    /// The five-field cron expression, verbatim. Parsed on use, not here, so
    /// a store with one bad expression still lists the rest and `spoolway
    /// doctor` is what names the bad one.
    pub schedule: String,
    /// The pipeline every task of the routine is queued under.
    pub pipeline: String,
    /// A top-level folder under `.spoolway/routines/`, relative, queued as one
    /// batch. A task file or a nested folder is refused by [`Job::refusal`].
    pub routine: String,
    /// An inactive job is listed but never fired. Absent means enabled.
    #[serde(default = "enabled_default")]
    pub enabled: bool,
    /// The branch every task of the routine is cut from, unless the task
    /// names its own `base:`. Absent means the job has none, and a task
    /// without its own is refused: the checked-out branch is never a
    /// fallback, since it changes with whatever work is in progress.
    #[serde(default)]
    pub base: Option<String>,
}

#[cfg(test)]
impl JobSpec {
    /// An enabled job with no `base`, for a test to spread with `..` and name
    /// only the fields it cares about, so a field added later breaks no test
    /// that does not read it.
    pub(crate) fn neutral() -> JobSpec {
        JobSpec {
            schedule: "0 3 * * *".into(),
            pipeline: "impl".into(),
            routine: "nightly".into(),
            enabled: true,
            base: None,
        }
    }
}

pub(crate) fn enabled_default() -> bool {
    true
}

/// One `[jobs.<name>]` key: its name, whether a store must set it, and one
/// sentence on how to fill it — `{routines_dir}` a placeholder
/// `commands::jobs::build_jobs_contract` fills in with this project's own
/// path, since a job's own store file knows nothing about which project it
/// is in. Kept right beside [`JobSpec`] so the two cannot drift apart: see
/// `commands::jobs::tests::job_keys_name_the_same_fields_jobspec_does`,
/// which checks both directions and fails a test — never the build itself —
/// when a field is renamed, added or removed on one side and not the other.
pub(crate) struct JobKey {
    pub(crate) name: &'static str,
    pub(crate) required: bool,
    pub(crate) text: &'static str,
}

pub(crate) const JOB_KEYS: &[JobKey] = &[
    JobKey {
        name: "schedule",
        required: true,
        text: "The five-field cron expression — see the grammar below. Parsed on use, not \
               on write, so a store with one bad expression still lists the rest; `spoolway \
               doctor` names the bad one.",
    },
    JobKey {
        name: "pipeline",
        required: true,
        text: "Which pipeline every task this job queues runs on.",
    },
    JobKey {
        name: "routine",
        required: true,
        text: "A top-level routine folder under {routines_dir}, relative, queued as one batch. \
               A routine has at most one job.",
    },
    JobKey {
        name: "enabled",
        required: false,
        text: "Absent means enabled. Write `enabled = false` to deactivate a job — it is \
               still listed but never fires; activating it removes the key rather than \
               writing the default back.",
    },
    JobKey {
        name: "base",
        required: false,
        text: "The branch every task this job queues is cut from, for a routine task that \
               sets no `base:` of its own. Absent means no default: a routine with such a \
               task queues nothing, siblings included, and the job is named once for its \
               due minute. The branch the checkout has out is never used.",
    },
];

/// One store file's contents. `[jobs.<name>]` tables, so a name is unique
/// within a store by construction.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    #[serde(default)]
    jobs: BTreeMap<String, JobSpec>,
}

/// One job, merged from whichever store it came from.
#[derive(Debug, Clone)]
pub struct Job {
    pub name: String,
    pub scope: Scope,
    pub spec: JobSpec,
    /// The store file it was read from — for `jobs list`'s footer and
    /// `doctor`'s messages.
    pub source: PathBuf,
    /// Keys in its table that [`JOB_KEYS`] does not name, sorted. A job that
    /// carries one is never fired: `enable = false` is an inactive job that
    /// would otherwise run, since an ignored key leaves `enabled` true.
    pub unknown_keys: Vec<String>,
}

impl Job {
    /// The sentence naming this job's unknown keys, or `None` when it has
    /// none. Shared by `fire_due`, `jobs list` and `doctor` so all three say
    /// the same thing.
    pub fn unknown_keys_note(&self) -> Option<String> {
        if self.unknown_keys.is_empty() {
            return None;
        }
        let keys: Vec<String> = self.unknown_keys.iter().map(|k| format!("`{k}`")).collect();
        Some(format!(
            "job `{}` has unknown key{} {} in {} — it will not fire until {} removed or corrected",
            self.name,
            if keys.len() == 1 { "" } else { "s" },
            keys.join(", "),
            self.source.display(),
            if keys.len() == 1 { "it is" } else { "they are" },
        ))
    }

    /// The path the job's `routine` resolves to under the checkout's
    /// routines directory, [`Repo::routines_dir`].
    ///
    /// Confined to that directory: `routine` is a project-supplied string,
    /// and an absolute path or a `..` component would let a job queue —
    /// or `doctor` stat — a file anywhere on disk. Rejected before any
    /// caller touches the path.
    pub fn target(&self, repo: &Repo) -> Result<PathBuf> {
        let rel = Path::new(&self.spec.routine);
        // `RootDir` as well as `is_absolute`, because the two are not the same
        // thing on Windows: `/etc/passwd` has a root but no drive prefix, so
        // `is_absolute` is false there and `join` still throws the routines
        // directory away and answers `C:/etc/passwd`. Matching the component
        // refuses a leading `/` identically on both platforms.
        let escapes = rel.is_absolute()
            || rel.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::Prefix(_)
                        | std::path::Component::RootDir
                )
            });
        if escapes {
            bail!(
                "job `{}` routine `{}` must be a path inside {} — no leading `/` and no `..`",
                self.name,
                self.spec.routine,
                routines_dir_named(&repo.routines_dir())
            );
        }
        Ok(repo.routines_dir().join(rel))
    }

    /// Why this job must not fire, as the clause that follows `skipped, ` in
    /// the dispatcher's line, or `None` when it runs a whole top-level
    /// routine folder that no other enabled job runs. A `routine` that
    /// escapes the routines directory is `None` here: [`Job::target`] names
    /// that one.
    ///
    /// A job that runs a task file or a nested folder is named before a
    /// clash is, since neither is a routine to share.
    pub fn refusal(&self, repo: &Repo, jobs: &[Job]) -> Option<String> {
        if let Some(fault) = self.routine_fault(repo) {
            return Some(fault.clause);
        }
        let others = self.clashing_jobs(repo, jobs);
        if others.is_empty() {
            return None;
        }
        let names: Vec<&str> = others.iter().map(|job| job.name.as_str()).collect();
        Some(format!(
            "{} run{} routine {} too; deactivate one on the routines tab (o → deactivate job)",
            names.join(", "),
            if names.len() == 1 { "s" } else { "" },
            self.relative_target(repo)?,
        ))
    }

    /// The other enabled jobs whose target is this job's, in `jobs`' order.
    /// Empty for a disabled job, which fires nowhere, and for one whose
    /// `routine` escapes the routines directory.
    ///
    /// Targets are compared as the resolved paths [`Job::target`] returns,
    /// not as the raw strings: `nightly`, `nightly/` and `./nightly` name one
    /// folder, and a path compares by component.
    pub fn clashing_jobs<'a>(&self, repo: &Repo, jobs: &'a [Job]) -> Vec<&'a Job> {
        let Ok(mine) = self.target(repo) else {
            return Vec::new();
        };
        if !self.spec.enabled {
            return Vec::new();
        }
        jobs.iter()
            .filter(|other| other.name != self.name && other.spec.enabled)
            .filter(|other| other.target(repo).is_ok_and(|theirs| theirs == mine))
            .collect()
    }

    /// Whether the `routine` is not a top-level routine folder that exists:
    /// missing, a task file, a folder below a routine, or the routines
    /// directory itself. `None` for a whole routine, and for one that
    /// escapes the routines directory.
    pub fn routine_fault(&self, repo: &Repo) -> Option<RoutineFault> {
        let target = self.target(repo).ok()?;
        let rel = self.relative_target(repo)?;
        let depth = rel.split('/').filter(|part| !part.is_empty()).count();
        let top = rel.split('/').next().unwrap_or_default();
        let fault = |missing: bool, reason: String, fix: &str| RoutineFault {
            missing,
            clause: format!("{reason}; {fix}"),
            reason,
        };
        // `.`, `./` and an empty `routine` resolve to the routines directory
        // itself, which exists but is no routine; it is not reported as
        // missing, since `doctor`'s existence check passes for it.
        if depth == 0 {
            return Some(fault(
                false,
                format!(
                    "routine `{}` is the routines directory itself, not a routine",
                    self.spec.routine
                ),
                "pick a routine folder on the routines tab (o)",
            ));
        }
        if !target.exists() {
            return Some(fault(
                true,
                format!(
                    "routine {} is not under {}",
                    self.spec.routine,
                    routines_dir_named(&repo.routines_dir())
                ),
                "edit the job on the routines tab (o)",
            ));
        }
        let advice = if depth == 1 {
            "pick a routine folder".to_string()
        } else {
            format!("point the job at {top}")
        };
        let fix = format!("{advice} on the routines tab (o)");
        if target.is_file() {
            return Some(fault(
                false,
                format!("{rel} is a task, not a routine"),
                &fix,
            ));
        }
        (depth > 1).then(|| {
            fault(
                false,
                format!("{rel} is inside routine {top}, not a routine itself"),
                &fix,
            )
        })
    }

    /// The target below the routines directory, `/`-separated with a
    /// trailing slash or `./` dropped, so `nightly` and `nightly/` read the
    /// same wherever a message names the routine. `None` when `routine`
    /// escapes it.
    pub fn relative_target(&self, repo: &Repo) -> Option<String> {
        let target = self.target(repo).ok()?;
        let rel = target.strip_prefix(repo.routines_dir()).ok()?;
        let parts: Vec<String> = rel
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        Some(parts.join("/"))
    }
}

/// A job's `routine` that is not a whole routine folder: what
/// [`Job::routine_fault`] found, as a sentence the dispatcher and `doctor`
/// both print.
pub struct RoutineFault {
    /// True when the path names nothing under the routines directory, which
    /// `doctor` already reports as the routine not existing. False for a
    /// path that exists but is not a routine folder.
    pub missing: bool,
    /// The reason and the fix, to follow `skipped, ` in the dispatcher's line.
    pub clause: String,
    /// The reason alone, the part of `clause` before its fix — for the
    /// routines tab's details, which give their own fix under it.
    pub reason: String,
}

/// `routines_dir` as a message names it, with a trailing `/`: by its path
/// from the project root, `.spoolway/routines/`, when it ends in that, and
/// by its full path otherwise. A project joined to a workspace keeps its
/// routines elsewhere (`config/routines/`), where a `.spoolway/` path would
/// send a person to a directory that holds none of them.
pub fn routines_dir_named(routines_dir: &Path) -> String {
    match routines_dir.ends_with(crate::config::ROUTINES_DIR) {
        true => format!("{}/", crate::config::ROUTINES_DIR),
        false => format!("{}/", routines_dir.display()),
    }
}

/// Both stores merged into one list: the user store first, then the project
/// store, each job carrying its [`Scope`] and source path. A missing file is
/// an empty list. A file that is present but will not parse is an error, and
/// so is one name defined in both stores — the two paths are printed.
///
/// The routines tab loads both stores on every tick and key, so a good load is
/// kept per pair of store paths and answered again while both files'
/// [`Stamp`](crate::file_stamp::Stamp)s are as they were. A load that
/// failed is never kept, so a store left broken keeps failing with its message
/// until it is fixed.
pub fn load(repo: &Repo) -> Result<Vec<Job>> {
    type Key = (PathBuf, PathBuf);
    type Stamps = [Option<crate::file_stamp::Stamp>; 2];
    static CACHE: std::sync::Mutex<BTreeMap<Key, (Stamps, Vec<Job>)>> =
        std::sync::Mutex::new(BTreeMap::new());
    let key = (repo.user_jobs_file(), repo.jobs_file());
    // Stamped before the stores are read, so an edit landing in between
    // leaves the old stamp on the new text and the next call reads it again.
    let stamps: Stamps = [
        crate::file_stamp::stamp(&key.0),
        crate::file_stamp::stamp(&key.1),
    ];
    if let Some((seen, jobs)) = crate::file_stamp::held(&CACHE).get(&key)
        && *seen == stamps
    {
        return Ok(jobs.clone());
    }
    let jobs = load_stores(repo)?;
    crate::file_stamp::held(&CACHE).insert(key, (stamps, jobs.clone()));
    Ok(jobs)
}

/// Both stores read from disk, with no memory of an earlier read.
fn load_stores(repo: &Repo) -> Result<Vec<Job>> {
    #[cfg(test)]
    crate::file_stamp::parsed::bump(&crate::file_stamp::parsed::JOBS);
    let mut jobs = Vec::new();
    let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();

    for (scope, path) in [
        (Scope::User, repo.user_jobs_file()),
        (Scope::Project, repo.jobs_file()),
    ] {
        let (store, unknown) = read_store(&path)?;
        for (name, spec) in store.jobs {
            if let Some(other) = seen.get(&name) {
                bail!(
                    "job `{name}` is defined in two stores — remove it from one:\n    {}\n    {}",
                    other.display(),
                    path.display()
                );
            }
            seen.insert(name.clone(), path.clone());
            jobs.push(Job {
                unknown_keys: unknown.get(&name).cloned().unwrap_or_default(),
                name,
                scope,
                spec,
                source: path.clone(),
            });
        }
    }
    Ok(jobs)
}

/// A store file's contents, or an empty store if the file is not there, with
/// each job's keys that [`JOB_KEYS`] does not name. [`JobSpec`] cannot report
/// them itself: serde drops an unknown key while deserializing, so the raw
/// table is read a second time for them.
fn read_store(path: &Path) -> Result<(Store, BTreeMap<String, Vec<String>>)> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let context = || format!("parsing job store {}", path.display());
            let store: Store = toml::from_str(&text).with_context(context)?;
            let raw: toml::Table = toml::from_str(&text).with_context(context)?;
            let mut unknown = BTreeMap::new();
            if let Some(jobs) = raw.get("jobs").and_then(|jobs| jobs.as_table()) {
                for (name, table) in jobs {
                    let Some(table) = table.as_table() else {
                        continue;
                    };
                    let keys: Vec<String> = table
                        .keys()
                        .filter(|key| !JOB_KEYS.iter().any(|known| known.name == key.as_str()))
                        .cloned()
                        .collect();
                    if !keys.is_empty() {
                        unknown.insert(name.clone(), keys);
                    }
                }
            }
            Ok((store, unknown))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Ok((Store::default(), BTreeMap::new()))
        }
        Err(err) => Err(err).with_context(|| format!("reading job store {}", path.display())),
    }
}

/// The file a job of `scope` lives in.
fn store_path(repo: &Repo, scope: Scope) -> PathBuf {
    match scope {
        Scope::User => repo.user_jobs_file(),
        Scope::Project => repo.jobs_file(),
    }
}

/// Refuse a write to the project's own store while that store is inside a
/// `source` folder, the person's own and not this project's to change.
fn refuse_source_store(repo: &Repo, scope: Scope) -> Result<()> {
    if let (Scope::Project, Some(source)) = (scope, repo.source_in_use()) {
        bail!(
            "{}",
            crate::repo::source_write_refusal(&repo.checkout, &source)
        );
    }
    Ok(())
}

/// A store file's text, or `None` when the file is simply not there. Any
/// other read failure — a permission wall, an I/O error — is returned with
/// the path, so a caller never mistakes it for an empty store and overwrites
/// the file that would not open.
fn read_store_text(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading job store {}", path.display())),
    }
}

/// Write one job into its scope's store, editing the `[jobs.<name>]` table in
/// place — its own comments, key order and any key this reader does not know
/// are kept — and leaving every other byte of the file where it was.
///
/// `schedule`, `pipeline` and `routine` are set to `spec`'s values. `enabled`
/// is written as `false` only for an inactive job; an active one has no key,
/// since absent means enabled (see [`JobSpec::enabled`]) — so activating a job
/// removes the key rather than writing the default.
pub fn write(repo: &Repo, scope: Scope, name: &str, spec: &JobSpec) -> Result<()> {
    refuse_source_store(repo, scope)?;
    let path = store_path(repo, scope);
    let text = read_store_text(&path)?.unwrap_or_default();
    let mut doc: DocumentMut = text
        .parse()
        .with_context(|| format!("job store {} is not valid TOML", path.display()))?;

    let jobs = doc
        .as_table_mut()
        .entry("jobs")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .with_context(|| format!("`jobs` in {} is not a table", path.display()))?;
    // `[jobs]` is only ever a parent of `[jobs.<name>]` tables, so it prints
    // as those headers alone rather than an empty `[jobs]` line of its own.
    jobs.set_implicit(true);

    // Edit the job's own table rather than replace it: a store may carry a
    // comment above a job, or a key a newer screen writes that this build
    // does not know, and reconstructing the table from scratch would drop
    // both.
    let entry = jobs
        .entry(name)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .with_context(|| format!("`jobs.{name}` in {} is not a table", path.display()))?;
    entry["schedule"] = toml_edit::value(spec.schedule.as_str());
    entry["pipeline"] = toml_edit::value(spec.pipeline.as_str());
    entry["routine"] = toml_edit::value(spec.routine.as_str());
    if spec.enabled {
        entry.remove("enabled");
    } else {
        entry["enabled"] = toml_edit::value(false);
    }
    // Only ever set, never removed: the screen that calls this has no field
    // for `base`, so an absent one means "not edited", and removing it would
    // drop a base a person wrote by hand.
    if let Some(base) = &spec.base {
        entry["base"] = toml_edit::value(base.as_str());
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    crate::task::write_atomic(&path, doc.to_string())
}

/// Remove a job from `scope`'s store, leaving the rest of that file
/// untouched. Removing a name the store does not have is not an error — the
/// store already says what this was asked to make it say — but a store that
/// will not read is, so a confirmed delete never reports success over a job
/// that is still there. Only the one store is touched: a caller knows which
/// store holds the job, and a store it never needed cannot fail it after the
/// removal landed.
pub fn delete_in(repo: &Repo, scope: Scope, name: &str) -> Result<()> {
    refuse_source_store(repo, scope)?;
    let path = store_path(repo, scope);
    let Some(text) = read_store_text(&path)? else {
        return Ok(());
    };
    let mut doc: DocumentMut = text
        .parse()
        .with_context(|| format!("job store {} is not valid TOML", path.display()))?;
    let removed = doc
        .get_mut("jobs")
        .and_then(Item::as_table_mut)
        .is_some_and(|jobs| jobs.remove(name).is_some());
    if removed {
        crate::task::write_atomic(&path, doc.to_string())?;
    }
    Ok(())
}

/// One job's firing history. All fields optional so a hand-deleted or
/// first-seen record reads as "never fired".
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FireRecord {
    /// The local minute this job last fired, `MINUTE_FMT`. Compared to the
    /// current minute so the job fires once per window however many passes
    /// cross it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fired_minute: Option<String>,
    /// Epoch seconds of that firing, for `jobs list`'s LAST column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fired_at: Option<i64>,
    /// The ids the last firing minted. Checked against the queue so a job
    /// whose previous run is still in flight skips its next window instead of
    /// stacking a second copy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_ids: Vec<String>,
    /// The workspace clone whose queue holds [`FireRecord::queued_ids`], in
    /// a shared record only. Another clone's dispatcher reads that queue to
    /// tell whether the last run is still in flight, since its own queue
    /// never held it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone: Option<String>,
    /// The local minute a window was last skipped or failed — because the
    /// previous run, or another task named after the routine, was still in
    /// the queue, because the routine folder or the job's base will not
    /// resolve, because the job's table carries an unknown key, or because
    /// the firing itself failed (a failing `open` hook, a routine that cannot
    /// be queued), bar an unreachable `origin` and a busy routine, which are
    /// tried again — so it is reported once, not on every pass that crosses
    /// the minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_minute: Option<String>,
    /// The local minute [`fire_due`] last looked at for this job,
    /// `MINUTE_FMT`. The next pass walks every minute after it up to its
    /// own — an hour back at most — so a window that fell between two passes
    /// still fires, but only when [`FireRecord::checked_by`] names the same dispatcher run; see
    /// [`due_minute`]. Disabled jobs keep it moving too, so enabling a job
    /// does not fire the window it was off for. Absent in a state file
    /// written before the field existed, which reads as "the current minute
    /// only", exactly what every pass did until then. Never written to a
    /// workspace's shared record, whose several dispatchers would overwrite
    /// each other's: see [`looks`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_minute: Option<String>,
    /// The dispatcher run that wrote [`FireRecord::checked_minute`], from
    /// [`run_id`]. A different run, or none, means no dispatcher was awake
    /// between that minute and this pass, so nothing in the gap is caught up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_by: Option<String>,
    /// The workspace clone whose dispatcher is waiting on this job's `open`
    /// hook, in a shared record only. A pending firing records nothing else
    /// there, so without it the next clone's pass would find the window due
    /// and start a second hook, and a second ticket would open. See
    /// [`Opening`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening: Option<Opening>,
}

/// A clone's claim on a shared job: its firing is waiting on an `open` hook
/// that runs in that clone's own tracking directory, which no other clone
/// reads.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Opening {
    /// The workspace dispatcher name of the clone that started the hook, from
    /// [`Repo::workspace_dispatcher`].
    pub clone: Option<String>,
    /// Epoch seconds when the holder last asked about its hook.
    pub at: i64,
}

/// How long another clone honours an [`Opening`] that its holder has not
/// renewed. The holder renews it on every pass that finds its hook still
/// running, and ends it when the hook settles or is stopped at
/// [`crate::tracking::OPEN_FETCH_TIMEOUT`], so a claim this old belongs to a
/// dispatcher that stopped asking. Holding every other clone off for ever
/// would stop the job from firing at all. Two minutes is far past the gap
/// between two passes of a live dispatcher, which is seconds.
const OPENING_HELD_SECS: i64 = 120;

/// Names this process, so a pass can tell its own earlier look from one a
/// previous dispatcher run left behind. A pid alone is reused after a
/// restart; the start time in nanoseconds makes the name unique.
fn run_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        format!("{}-{nanos}", std::process::id())
    })
}

/// How far back a pass looks for a window it was not awake for.
const CATCH_UP_LIMIT: SignedDuration = SignedDuration::from_hours(1);

/// The latest minute `cron` fires on, out of the current one and every
/// minute since `checked` — the minute the previous pass looked at, back at
/// most [`CATCH_UP_LIMIT`]. `None` when none of them matches.
///
/// `checked` is `None` unless this same run wrote it: a window that passes
/// while no dispatcher runs is not caught up later (`docs/jobs.md`), and
/// the saved minute alone cannot tell a stopped dispatcher from a slow pass.
///
/// A pass samples the clock once at its top, and passes are as far apart as
/// [`crate::dispatch::PROBE_INTERVAL`] plus however long a pass runs: `0 3 * * *`
/// under a two-minute gap between passes fell between two of them about every
/// other night, and nothing said so (jobs review finding 2). The latest match rather than
/// all of them: one run per pass is what a job gets, and the previous run
/// still being queued would skip the rest anyway.
fn due_minute(cron: &Cron, checked: Option<&str>, now: DateTime) -> Option<DateTime> {
    let start = checked
        .and_then(|minute| DateTime::strptime(MINUTE_FMT, minute).ok())
        // `checked_add`: the state file is hand-editable, and a minute at the
        // end of year 9999 must fall back to `now` like any unreadable one,
        // not panic the dispatcher's pass.
        .and_then(|minute| minute.checked_add(SignedDuration::from_mins(1)).ok())
        .unwrap_or(now)
        .max(now - CATCH_UP_LIMIT)
        .min(now);
    let mut at = now;
    while at >= start {
        if cron.matches(&at) {
            return Some(at);
        }
        at -= SignedDuration::from_mins(1);
    }
    None
}

/// The whole state file: one [`FireRecord`] per job name.
type State = BTreeMap<String, FireRecord>;

/// The newest minute a record holds, of the three it stamps. `MINUTE_FMT`
/// sorts as text, so comparing the strings compares the times.
fn newest_minute(record: &FireRecord) -> Option<&str> {
    [
        record.fired_minute.as_deref(),
        record.skipped_minute.as_deref(),
        record.checked_minute.as_deref(),
    ]
    .into_iter()
    .flatten()
    .max()
}

/// Records this process could not write, by file. A state file that will not
/// take a write would otherwise be read back as it was, and every pass would
/// fire the same window again — 52 firings in 65 seconds. Read ahead of the
/// disk in [`read_state`] and emptied by the first write that lands.
fn unsaved() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, State>> {
    static UNSAVED: std::sync::Mutex<BTreeMap<PathBuf, State>> =
        std::sync::Mutex::new(BTreeMap::new());
    UNSAVED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A state file's records, and a sentence on why it could not be read when it
/// is there and will not read: that one is named every pass by the caller,
/// not mistaken for a job that never fired. A file that is simply absent is
/// no problem. `seed_names` is `Some` for a workspace's shared file: when that
/// is absent, the records of those job names are seeded from the clones' own
/// files, so a workspace upgraded to one shared record does not fire every
/// job a second time.
fn read_state(
    repo: &Repo,
    path: &Path,
    seed_names: Option<&BTreeSet<String>>,
) -> (State, Option<String>) {
    let (mut state, problem) = match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<State>(&text) {
            Ok(state) => (state, None),
            Err(err) => (
                State::new(),
                Some(format!(
                    "jobs: could not read {}: {err} — fix the file or delete it, and its jobs \
                     fire as if they never had",
                    path.display()
                )),
            ),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (
            seed_names.map_or_else(State::new, |names| seed(repo, names)),
            None,
        ),
        Err(err) => (
            State::new(),
            Some(format!(
                "jobs: could not read {}: {err} — make it readable by this user, and its jobs \
                 fire as if they never had",
                path.display()
            )),
        ),
    };
    if let Some(held) = unsaved().get(path) {
        for (name, kept) in held {
            let newer = state
                .get(name)
                .is_none_or(|disk| newest_minute(kept) >= newest_minute(disk));
            if newer {
                state.insert(name.clone(), kept.clone());
            }
        }
    }
    (state, problem)
}

/// The first shared record of a workspace: for each of `names`, the record
/// of the clone that fired it last, marked with that clone.
///
/// Only the project jobs' names are taken. A clone's own file also holds its
/// user jobs, and one of those sharing a project job's name says nothing
/// about the project job's windows. The clone is picked by its last firing,
/// not its last look: every running clone looks on every pass, and the one
/// that looked last need not be the one holding the live copy. The looks are
/// dropped, since they belong to a dispatcher run, not to the workspace.
fn seed(repo: &Repo, names: &BTreeSet<String>) -> State {
    let mut seeded = State::new();
    for (dispatcher, path) in repo.sibling_jobs_state_files() {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(state) = serde_json::from_str::<State>(&text) else {
            continue;
        };
        for (name, mut record) in state {
            if !names.contains(&name) || record.fired_minute.is_none() {
                continue;
            }
            let newer = seeded
                .get(&name)
                .is_none_or(|have| record.fired_minute > have.fired_minute);
            if newer {
                record.clone = Some(dispatcher.clone());
                record.checked_minute = None;
                record.checked_by = None;
                seeded.insert(name, record);
            }
        }
    }
    seeded
}

fn write_state(path: &Path, state: &State) -> Result<()> {
    let text = serde_json::to_string_pretty(state)?;
    let written = crate::task::write_atomic(path, text);
    match &written {
        Ok(()) => {
            unsaved().remove(path);
        }
        Err(_) => {
            unsaved().insert(path.to_path_buf(), state.clone());
        }
    }
    written
}

/// The file a job's record is kept in. A project job's may be the
/// workspace's shared one, and is [`Repo::jobs_state_file`] everywhere else.
fn state_path(repo: &Repo, scope: Scope) -> PathBuf {
    match scope {
        Scope::User => repo.jobs_state_file(),
        Scope::Project => repo.project_jobs_state_file(),
    }
}

/// One state file read for a pass, and whether the pass changed it.
struct Loaded {
    state: State,
    dirty: bool,
    /// Whether this is a home-mode workspace's shared file.
    shared: bool,
    /// Another clone holds the shared file's lock, or it could not be taken:
    /// no job in it is touched this pass.
    locked_out: bool,
    /// Held from the read to the write of a shared file, so two clones'
    /// passes take turns and the second reads what the first recorded.
    _lock: Option<crate::lock::TaskLock>,
}

/// The minute each dispatcher run last looked at each job of a shared file,
/// by file and job name. A shared record has several dispatchers writing it,
/// and a single `checked_by` in it would be replaced by whichever wrote last,
/// so no run could tell its own earlier look from another's and the catch-up
/// of a window that fell between two passes would be lost. A look is only
/// ever a fact about this run, so it is kept here and never written.
fn looks() -> std::sync::MutexGuard<'static, BTreeMap<(PathBuf, String), String>> {
    static LOOKS: std::sync::Mutex<BTreeMap<(PathBuf, String), String>> =
        std::sync::Mutex::new(BTreeMap::new());
    LOOKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The minute this run last looked at the job, if it did: from the record in
/// a user file, from [`looks`] in a shared one.
fn own_look(record: &FireRecord, shared: bool, path: &Path, name: &str) -> Option<String> {
    if shared {
        return looks()
            .get(&(path.to_path_buf(), name.to_string()))
            .cloned();
    }
    (record.checked_by.as_deref() == Some(run_id()))
        .then(|| record.checked_minute.clone())
        .flatten()
}

/// Note that this run looked at the job in `minute`. Returns whether the
/// record changed and so needs writing, which a shared record's never does.
fn note_look(record: &mut FireRecord, shared: bool, path: &Path, name: &str, minute: &str) -> bool {
    if shared {
        looks().insert((path.to_path_buf(), name.to_string()), minute.to_string());
        return false;
    }
    if record.checked_minute.as_deref() == Some(minute)
        && record.checked_by.as_deref() == Some(run_id())
    {
        return false;
    }
    record.checked_minute = Some(minute.to_string());
    record.checked_by = Some(run_id().to_string());
    true
}

/// Where the clone keeps the mark that a job's firing is waiting on its `open`
/// hook: next to the hook's own run files, so it is the clone that holds the
/// run that holds the mark. A workspace's shared job record is read by every
/// clone, so it only names the clone that waits (see [`Opening`]); the mark
/// says which window and task.
fn opening_path(repo: &Repo, scope: Scope, name: &str) -> PathBuf {
    repo.tracking_dir()
        .join(format!("job-{}-{name}.opening", scope.label()))
}

/// The window a job's firing is waiting on and the task whose `open` hook it
/// waits for. A hook can outlast the minute, and a cron expression other than
/// every-minute will not match again until its next window, so without the
/// mark the firing would be dropped with its hook still running and never
/// recorded.
fn read_opening(repo: &Repo, scope: Scope, name: &str) -> Option<(String, String)> {
    let text = std::fs::read_to_string(opening_path(repo, scope, name)).ok()?;
    let (window, task) = text.split_once('\n')?;
    Some((window.to_string(), task.trim().to_string()))
}

fn write_opening(repo: &Repo, scope: Scope, name: &str, window: &str, task: &str) {
    // A mark that cannot be written costs the firing its later passes, and is
    // not worth failing the pass for: the hook is still bounded, by the sweep
    // in [`stop_stray_opens`], and the next due window asks again.
    let path = opening_path(repo, scope, name);
    let _ = std::fs::create_dir_all(repo.tracking_dir());
    let _ = std::fs::write(path, format!("{window}\n{task}\n"));
}

fn clear_opening(repo: &Repo, scope: Scope, name: &str) {
    let _ = std::fs::remove_file(opening_path(repo, scope, name));
}

/// Stop every `open` hook that no enabled job is waiting on and that has run
/// past its limit: one a `queue add` left running when it was stopped, or one
/// a job's firing left when the job was disabled or deleted, or when a later
/// pass dropped the firing before it could ask again. A hook that settles
/// inside its limit is left, and its answer with it, for the next caller to
/// read; only a hang is ended, with all the processes it started. Called
/// every pass, after [`fire_due`], whose jobs are the ones this must not
/// stop — they are asked about their own.
pub fn stop_stray_opens(repo: &Repo, problems: &mut Vec<Problem>) {
    let Ok(jobs) = load(repo) else {
        return;
    };
    let waited_on: BTreeSet<String> = jobs
        .iter()
        .filter(|job| job.spec.enabled)
        .filter_map(|job| read_opening(repo, job.scope, &job.name))
        .map(|(_, task)| task)
        .collect();
    for (task, ran) in crate::tracking::stop_overdue_strays(repo, &waited_on) {
        let after = crate::tracking::minutes(ran);
        let said = format!(
            "was still running after {after} and was stopped — nothing was queued for it. run \
             `spoolway queue add` again, or let the job that fired it run again, to open it."
        );
        problems.push(
            Problem::new(Kind::JobOpenStopped, format!("the open hook {said}"))
                .task(&task)
                .shown(format!("the open hook for `{task}` {said}")),
        );
    }
}

/// Fire every enabled job whose expression matches the current local minute,
/// recording the minute in the job's state file — machine home, or the
/// workspace's shared file for a project job there. Called at the top of a dispatcher
/// pass, before it reads the queue, so a job's freshly queued tasks are
/// dispatched by the same pass.
///
/// Trouble with one job goes to `problems` and the rest still run. A firing
/// that fails is recorded for its minute, so it is named once and not on every
/// pass of it, unless `origin` could not be asked about its base. A job
/// that fires, and one skipped because its previous run or any other task
/// named after its routine is still in the queue, are each pushed to
/// `actions` naming the job.
pub fn fire_due(
    repo: &Repo,
    pipelines: &Pipelines,
    actions: &mut Vec<String>,
    problems: &mut Vec<Problem>,
) {
    let jobs = match load(repo) {
        Ok(jobs) => jobs,
        Err(err) => {
            problems.push(Problem::new(Kind::JobFailed, format!("jobs: {err:#}")));
            return;
        }
    };
    if jobs.is_empty() {
        return;
    }

    let now = ZonedDateTime::now().datetime();
    let minute = now.strftime(MINUTE_FMT).to_string();
    // Only a pass with an enabled job reads the queue; a project whose jobs
    // are all off would otherwise pay for it every pass.
    let any_enabled = jobs.iter().any(|job| job.spec.enabled);
    let queued = if any_enabled {
        repo.queued_ids()
    } else {
        Default::default()
    };

    // One file per place records are kept, read once. Named every pass when
    // it will not read, since the jobs in it fire as if they never had.
    let project_names: BTreeSet<String> = jobs
        .iter()
        .filter(|job| job.scope == Scope::Project)
        .map(|job| job.name.clone())
        .collect();
    let mut files: BTreeMap<PathBuf, Loaded> = BTreeMap::new();
    for job in &jobs {
        let path = state_path(repo, job.scope);
        if files.contains_key(&path) {
            continue;
        }
        let shared = job.scope == Scope::Project && path != repo.jobs_state_file();
        // The shared record is read, changed and written under a lock, so a
        // second clone's pass reads what the first recorded and not the
        // window as still open. A clone that cannot take it leaves the
        // shared jobs alone this pass: a holder is firing them and it is
        // tried again on the next, and a lock that cannot be written is
        // named as a problem.
        let (lock, locked_out) = if shared {
            let mut name = path.file_name().unwrap_or_default().to_os_string();
            name.push(".lock");
            match crate::lock::TaskLock::acquire(&path.with_file_name(name)) {
                Ok(lock) => (Some(lock), false),
                Err(err) => {
                    if err.downcast_ref::<crate::lock::TaskLockHeld>().is_none() {
                        problems.push(Problem::new(
                            Kind::JobFailed,
                            format!(
                                "jobs: could not lock {}: {err:#} — no project job fires from this \
                                 clone until it can, so make the workspace folder writable by this \
                                 user",
                                path.display()
                            ),
                        ));
                    }
                    (None, true)
                }
            }
        } else {
            (None, false)
        };
        let (state, problem) = if locked_out {
            (State::new(), None)
        } else {
            read_state(repo, &path, shared.then_some(&project_names))
        };
        problems.extend(problem.map(|text| Problem::new(Kind::JobFailed, text)));
        // A record seeded from the clones' files is written at once, so the
        // seeding happens one time and not on every pass until a firing.
        let seeded = shared && !state.is_empty() && !path.exists();
        files.insert(
            path,
            Loaded {
                state,
                dirty: seeded,
                shared,
                locked_out,
                _lock: lock,
            },
        );
    }

    for job in &jobs {
        let path = state_path(repo, job.scope);
        let Loaded {
            state,
            dirty,
            shared,
            locked_out,
            ..
        } = files
            .get_mut(&path)
            .expect("every job's state file was read above");
        if *locked_out {
            continue;
        }
        let shared = *shared;
        if !job.spec.enabled {
            // A disabled job skips its windows. Moving its minute along keeps
            // enabling it later from looking back over the time it was off.
            if let Some(record) = state.get_mut(&job.name) {
                *dirty |= note_look(record, shared, &path, &job.name, &minute);
            } else if shared {
                looks().insert((path.clone(), job.name.clone()), minute.clone());
            }
            continue;
        }
        let Ok(cron) = Cron::parse(&job.spec.schedule) else {
            // An expression that will not parse never fires; `doctor` names it.
            continue;
        };
        let unknown_note = job.unknown_keys_note();

        let record = state.entry(job.name.clone()).or_default();
        let looked = own_look(record, shared, &path, &job.name);
        // A firing still waiting on its hook is asked again before any new
        // window, and a mark for a window since fired or skipped is dropped so
        // it cannot hold the job on one minute for ever.
        let waiting = read_opening(repo, job.scope, &job.name)
            .map(|(window, _)| window)
            .filter(|window| {
                record.fired_minute.as_ref() != Some(window)
                    && record.skipped_minute.as_ref() != Some(window)
            });
        let me = repo.workspace_dispatcher();
        if waiting.is_none() {
            clear_opening(repo, job.scope, &job.name);
            // Drop this clone's own claim with its mark; another clone's is
            // left for that clone to end.
            if record.opening.as_ref().is_some_and(|held| held.clone == me) {
                record.opening = None;
                *dirty = true;
            }
        }
        let due = waiting
            .as_deref()
            .and_then(|window| DateTime::strptime(MINUTE_FMT, window).ok())
            .or_else(|| due_minute(&cron, looked.as_deref(), now));
        *dirty |= note_look(record, shared, &path, &job.name, &minute);
        let Some(due) = due else {
            continue;
        };
        // Another clone's firing is waiting on its `open` hook, which only
        // that clone can see: this window is taken until it settles, or the
        // claim is too old to be a live dispatcher's.
        if record.opening.as_ref().is_some_and(|held| {
            held.clone != me
                && Timestamp::now().as_second().saturating_sub(held.at) < OPENING_HELD_SECS
        }) {
            continue;
        }
        // The window's own minute, not the pass's: a job that fired late is
        // recorded — and deduplicated — against the minute it was due.
        let minute = due.strftime(MINUTE_FMT).to_string();
        if record.fired_minute.as_deref() == Some(minute.as_str())
            || record.skipped_minute.as_deref() == Some(minute.as_str())
        {
            // Already fired, or already reported as skipped, for this minute.
            continue;
        }

        if let Some(note) = unknown_note {
            // A misspelt key (`enable = false`) is ignored by the parser, so
            // the job would run as if enabled. Report it once per window,
            // like a skip, rather than on every pass.
            record.skipped_minute = Some(minute.clone());
            *dirty = true;
            problems.push(Problem::new(Kind::JobFailed, note).field("job", &job.name));
            continue;
        }

        // A job that is not a whole routine, or shares its routine with
        // another enabled job, is named once per window like any skip and
        // never fires until the store is mended.
        if let Some(clause) = job.refusal(repo, &jobs) {
            record.skipped_minute = Some(minute.clone());
            *dirty = true;
            actions.push(format!("job {} · due now · skipped, {clause}", job.name));
            continue;
        }

        // A shared record's copy may sit in another clone's queue.
        let held_elsewhere = shared
            .then_some(record.clone.as_deref())
            .flatten()
            .filter(|clone| Some(*clone) != repo.workspace_dispatcher().as_deref())
            .and_then(|clone| repo.queued_ids_in_clone(clone));
        let queued_now = held_elsewhere.as_ref().unwrap_or(&queued);
        if record.queued_ids.iter().any(|id| queued_now.contains(id)) {
            record.skipped_minute = Some(minute.clone());
            *dirty = true;
            actions.push(format!(
                "job {} · due now · skipped, its last run is still in the queue",
                job.name
            ));
            continue;
        }

        let target = match job.target(repo) {
            Ok(target) => target,
            Err(err) => {
                // A routine path that escapes the routines directory is
                // refused the same on every pass until the store is edited.
                record.skipped_minute = Some(minute.clone());
                *dirty = true;
                problems.push(
                    Problem::new(Kind::JobFailed, format!("{err:#}")).field("job", &job.name),
                );
                continue;
            }
        };
        // A routine folder holding a file that will not parse is refused
        // by `queue_routine_target`, and a refusal alone leaves the window
        // open for the next pass to refuse again. Said once per due minute
        // instead, the way a skip is.
        if let Some(refusal) = crate::commands::routine_target_refusal(&target) {
            record.skipped_minute = Some(minute.clone());
            *dirty = true;
            problems.push(
                Problem::new(Kind::JobFailed, format!("job {}: {refusal}", job.name))
                    .field("job", &job.name),
            );
            continue;
        }
        // Any outcome but "still running" ends the wait; the pending arm
        // below keeps it.
        let mut still_opening = false;
        match crate::commands::queue_routine_target(
            repo,
            pipelines,
            job.spec.base.as_deref(),
            &target,
            &job.spec.pipeline,
        ) {
            Ok(tasks) => {
                let ids: Vec<String> = tasks.iter().map(|task| task.id().to_string()).collect();
                record.fired_minute = Some(minute.clone());
                record.fired_at = Some(Timestamp::now().as_second());
                record.queued_ids = ids.clone();
                record.clone = shared.then(|| repo.workspace_dispatcher()).flatten();
                record.skipped_minute = None;
                *dirty = true;
                actions.push(format!(
                    "job {} · fired · queued {}",
                    job.name,
                    ids.join(", ")
                ));
            }
            Err(err) if err.downcast_ref::<crate::tracking::OpenPending>().is_some() => {
                // The `open` hook is still running, beside this pass. The
                // window stays unrecorded so the next pass asks again, and
                // nothing else waits on it. Said once, when it started.
                if let Some(pending) = err.downcast_ref::<crate::tracking::OpenPending>() {
                    if pending.started {
                        actions.push(format!(
                            "job {} · fired · opening ticket for {}",
                            job.name, pending.task
                        ));
                    }
                    still_opening = true;
                    write_opening(repo, job.scope, &job.name, &minute, &pending.task);
                    if shared {
                        // Renewed on every pass that asks: a routine with
                        // several tasks opens one hook after another, so
                        // the claim outlives any one hook's limit.
                        record.opening = Some(Opening {
                            clone: me.clone(),
                            at: Timestamp::now().as_second(),
                        });
                        *dirty = true;
                    }
                }
            }
            Err(err) if err.downcast_ref::<crate::commands::StillQueued>().is_some() => {
                // A task named after the routine is still in the queue,
                // which this job's own `queued_ids` may not know about: a
                // copy queued from the routines tab, or by another job.
                // Skipped and named once per window, the way a window whose
                // last run is still queued is.
                record.skipped_minute = Some(minute.clone());
                *dirty = true;
                actions.push(format!("job {} · due now · skipped, {err}", job.name));
            }
            Err(err) if err.downcast_ref::<crate::commands::RoutineBusy>().is_some() => {
                // Another submission of the routine held its lock past the
                // wait: one from the routines tab whose issue hook is still
                // running, say. Nothing for a person to do, so no problem
                // line. The minute is left unrecorded, as for an unreachable
                // `origin`, and a pass later within it tries again: it finds
                // that submission's copy once saved and skips as still
                // queued, or fires if the copy never landed.
            }
            Err(err) => {
                // Every failure is recorded for its minute, so the passes
                // left in it neither queue the tasks that did land again nor
                // re-open their tickets (a failing `open` hook), nor repeat
                // an error nothing but an edit will lift (a `gate_at:` naming
                // no step) or start a hung hook over. The
                // next due minute tries again. Only a base `origin` could not
                // be asked about is left open: it is the one refusal that is
                // likely gone by the next pass.
                if err
                    .downcast_ref::<crate::commands::OriginUnreachable>()
                    .is_none()
                {
                    record.skipped_minute = Some(minute.clone());
                    *dirty = true;
                }
                problems.push(
                    Problem::new(Kind::JobFailed, format!("job {}: {err:#}", job.name))
                        .field("job", &job.name),
                );
            }
        }
        if !still_opening {
            clear_opening(repo, job.scope, &job.name);
            if record.opening.take().is_some() {
                *dirty = true;
            }
        }
    }

    // A file with unsaved records is tried again every pass, so a state file
    // that stays unwritable is named every pass and not once.
    for (path, loaded) in &files {
        let pending = unsaved().contains_key(path);
        if !loaded.locked_out
            && (loaded.dirty || pending)
            && let Err(err) = write_state(path, &loaded.state)
        {
            problems.push(Problem::new(
                Kind::JobFailed,
                format!(
                    "jobs: could not write {}: {err:#} — until it can be written, jobs are \
                     kept from firing twice in a window by this dispatcher alone",
                    path.display()
                ),
            ));
        }
    }
}

/// One job's last-fired time, for `jobs list`'s LAST column.
pub fn last_fired(repo: &Repo, name: &str) -> Option<i64> {
    // From the file the job's own scope keeps its record in: a user job and a
    // project job of one name must not read each other's firing.
    let scope = load(repo)
        .ok()?
        .into_iter()
        .find(|job| job.name == name)?
        .scope;
    read_state(repo, &state_path(repo, scope), None)
        .0
        .remove(name)?
        .fired_at
}

/// Why the dispatcher is staying up on an empty queue: which enabled job
/// fires soonest, and when.
#[derive(Clone)]
pub struct StayingUp {
    /// The enabled job that fires soonest, and when — `None` if none is
    /// enabled or none will ever fire.
    pub next: Option<(String, ZonedDateTime)>,
}

/// An enabled job as the dispatcher board's jobs row reads it: its name and
/// its next local firing — `None` when its schedule parses but never comes
/// round, the same fact `doctor`'s own "schedule fires" check names.
#[derive(Debug, Clone)]
pub struct ActiveJob {
    pub name: String,
    pub next: Option<ZonedDateTime>,
}

/// A caller-held memo for [`active_jobs`]. The status board asks on every
/// one-second redraw, and [`next_fire`] behind it runs [`Cron::next_after`]'s
/// calendar scan for every enabled job — so the board keeps one of these and
/// only recomputes when the local minute turns over or a store file is
/// touched. See [`active_jobs_cached`].
pub struct ActiveJobsMemo {
    minute: i64,
    stores: [Option<std::time::SystemTime>; 2],
    value: Vec<ActiveJob>,
}

/// Whether the dispatcher stays up on an empty queue for a job: some job is
/// enabled, or a store will not load. A store that will not parse is not
/// "no jobs" — its jobs are still to run once a person mends it, and exiting
/// would stop every scheduled job without a word. Each pass names the parse
/// error, the way a queue file that will not parse is named. Cheap enough to
/// call every idle pass, where [`active_jobs`] (which also scans for each
/// one's next firing) is not.
pub fn keeps_dispatcher_up(repo: &Repo) -> bool {
    load(repo).map_or(true, |jobs| jobs.iter().any(|job| job.spec.enabled))
}

/// Every enabled job across both stores, ordered by next firing — what the
/// dispatcher board's jobs row reads, on every frame of a busy board, and
/// of an empty one while a dispatcher holds the lock. A job whose schedule
/// will never come round sorts last, carrying `next: None`, rather than
/// being dropped, so [`staying_up`] can tell "no job enabled" from "none
/// will ever fire"; the jobs row leaves it off. A store that will not load draws no rows here; the dispatcher stays up on it
/// all the same and names the parse error each pass (see
/// [`keeps_dispatcher_up`]).
pub fn active_jobs(repo: &Repo) -> Vec<ActiveJob> {
    let Ok(jobs) = load(repo) else {
        return Vec::new();
    };
    let mut active: Vec<ActiveJob> = jobs
        .iter()
        .filter(|job| job.spec.enabled)
        .map(|job| ActiveJob {
            name: job.name.clone(),
            next: next_fire(&job.spec.schedule),
        })
        .collect();
    // `None` sorts after every `Some`, so a job that will never fire always
    // lands at the end rather than scattered among ones that will.
    active.sort_by_key(|job| {
        (
            job.next.is_none(),
            job.next.as_ref().map(ZonedDateTime::timestamp),
        )
    });
    active
}

/// [`active_jobs`], reusing `memo`'s answer while the current local minute
/// and both stores' modification times are unchanged — so a per-second
/// caller pays the calendar scan at most once a minute, and at once when a
/// store is edited.
pub fn active_jobs_cached(repo: &Repo, memo: &mut Option<ActiveJobsMemo>) -> Vec<ActiveJob> {
    let minute = Timestamp::now().as_second().div_euclid(60);
    let stores = [
        store_mtime(&repo.user_jobs_file()),
        store_mtime(&repo.jobs_file()),
    ];
    if let Some(memo) = memo.as_ref()
        && memo.minute == minute
        && memo.stores == stores
    {
        return memo.value.clone();
    }
    let value = active_jobs(repo);
    *memo = Some(ActiveJobsMemo {
        minute,
        stores,
        value: value.clone(),
    });
    value
}

fn store_mtime(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
}

/// The soonest next firing among enabled jobs, for the plain run's
/// "nothing queued" / "next: ..." lines — see [`staying_up_lines`]. Built off
/// [`active_jobs`], which is already sorted by next firing, so the soonest
/// is whichever the first row names: `None` there only when every row is.
pub fn staying_up(repo: &Repo) -> StayingUp {
    let active = active_jobs(repo);
    let next = active
        .first()
        .and_then(|job| job.next.clone().map(|when| (job.name.clone(), when)));
    StayingUp { next }
}

/// The two lines the plain run prints on an empty queue kept resident by a
/// job: `nothing queued`, then which job fires next and when — or that none
/// ever will. The board says `nothing queued` under its own greeting instead,
/// and under that draws the busy board's jobs row, the next job to fire and
/// how many more are active, while a dispatcher holds the lock — see
/// `crate::status::view::greeting_screen`. Assumes at least one job is
/// enabled.
pub fn staying_up_lines(jobs: &StayingUp) -> Vec<String> {
    let next_line = match &jobs.next {
        Some((name, when)) => format!(
            "next: {name}, {}  ({})",
            when.strftime("%a %-d %b %H:%M"),
            until(when.timestamp().duration_since(Timestamp::now())),
        ),
        None => "next: no job will fire — run `spoolway doctor`".to_string(),
    };
    vec!["nothing queued".to_string(), next_line]
}

/// The next local instant an expression fires, from now. `None` if it will
/// not parse, or never comes round within one full Gregorian cycle in a
/// form this machine's timezone actually has.
pub fn next_fire(schedule: &str) -> Option<ZonedDateTime> {
    let cron = Cron::parse(schedule).ok()?;
    let zone = TimeZone::system();
    let now = ZonedDateTime::now();
    let at = next_real_fire(
        &cron,
        now.datetime(),
        now.timestamp().as_second(),
        |naive| resolve_wall(naive, &zone),
    )?;
    Some(Timestamp::from_second(at).ok()?.to_zoned_datetime(zone))
}

/// How `naive` lands in `zone`: once, never (a spring-forward gap) or twice
/// (a fall-back repeat), each occurrence as UTC seconds.
///
/// `to_ambiguous_timestamp` rather than `DateTime::to_zoned_datetime`, which silently
/// picks one occurrence of a repeated minute and moves a skipped one forward
/// by the gap's length — both of which [`next_real_fire`] has to tell apart.
/// An instant outside the range a timestamp holds counts as skipped.
fn resolve_wall(naive: &DateTime, zone: &TimeZone) -> Wall {
    use jiff::tz::AmbiguousOffset;
    let at = |offset: jiff::tz::Offset| offset.to_timestamp(*naive).map(|t| t.as_second());
    match zone.to_ambiguous_timestamp(*naive).offset() {
        AmbiguousOffset::Unambiguous { offset } => at(offset).map_or(Wall::Skipped, Wall::Once),
        AmbiguousOffset::Gap { .. } => Wall::Skipped,
        // `before` is the offset in force before the clocks went back, which
        // reaches the repeated minute first.
        AmbiguousOffset::Fold { before, after } => match (at(before), at(after)) {
            (Ok(earlier), Ok(later)) => Wall::Twice(earlier, later),
            _ => Wall::Skipped,
        },
    }
}

/// The next `count` local firings of `schedule` from now, for the jobs
/// screen's schedule field, which shows the next three as the expression is
/// typed. Empty when the expression will not parse; shorter than `count` only
/// when it fires fewer times than that before [`crate::cron::SEARCH_LIMIT_DAYS`].
///
/// A minute that a spring-forward gap skips is stepped over — the scan simply
/// moves to the next matching minute — the same way [`next_fire`] treats one.
pub fn next_fires(schedule: &str, count: usize) -> Vec<ZonedDateTime> {
    let Ok(cron) = Cron::parse(schedule) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(count);
    let zone = TimeZone::system();
    let mut cursor = ZonedDateTime::now().datetime();
    while out.len() < count {
        let Some(next) = cron.next_after(cursor) else {
            break;
        };
        cursor = next;
        // A repeated minute is listed at its first occurrence only.
        match resolve_wall(&next, &zone) {
            Wall::Once(at) | Wall::Twice(at, _) => {
                if let Ok(at) = Timestamp::from_second(at) {
                    out.push(at.to_zoned_datetime(zone.clone()));
                }
            }
            Wall::Skipped => continue,
        }
    }
    out
}

/// How far before `after` [`next_real_fire`] begins its wall-clock scan, so
/// that a fall-back window which repeats a wall label is not missed.
///
/// A candidate instant `t` later than `now` carries a wall label
/// `t + offset(t)`. `jiff` clamps every UTC offset to the closed interval
/// `[-25:59:59, +25:59:59]`, and `after` is itself `now + offset(now)`, so
/// any such label is greater than `now - 26h`, and `now` is at least
/// `after - 26h`, hence any label is greater than `after - 52h`.
/// Deriving the window from the offset range this way, not from a table of
/// how far known zones roll back, is the whole point: date-line moves have
/// shifted a zone by nearly a full day (Pacific/Kwajalein lost 23 hours in
/// 1969), so any fixed few-hour guess would be a latent bug.
const LOOKBACK_HOURS: i64 = 52;

/// How one naive wall-clock minute lands in a real timezone.
enum Wall {
    /// It happens once, at this UTC-seconds instant.
    Once(i64),
    /// A spring-forward jump skips it — it never occurs.
    Skipped,
    /// A fall-back repeats it: the earlier occurrence, then the later one.
    Twice(i64, i64),
}

/// The UTC-seconds instant of the next firing of `cron` strictly after
/// `now` (UTC seconds), scanning naive-local minutes and asking `resolve`
/// how each one lands in the real timezone.
///
/// The scan starts [`LOOKBACK_HOURS`] before `after`, not at it. During the
/// first pass of a fall-back window the current wall label repeats later, so
/// a matching wall label *behind* `after` can still have a later occurrence
/// whose absolute instant is ahead of `now`. The window has to span the
/// widest a zone can ever roll back; [`LOOKBACK_HOURS`] derives that from the
/// UTC-offset range rather than from any one zone's transition. Candidates
/// that resolve to an instant at or before `now` are dropped by the match
/// arms below, so the earlier start only costs extra iterations, never a
/// wrong answer.
///
/// A spring-forward gap is scanned straight across — no candidate-count
/// bound, so a three-hour jump is no worse than a one-hour one. A fall-back
/// minute that repeats is honoured at whichever of its two occurrences is
/// still ahead of `now`, so the second pass through a repeated window is
/// never advertised at an instant already behind.
///
/// Termination: [`Cron::next_after`]'s own 400-year bound restarts from
/// `cursor` each call, so it cannot bound this loop. `deadline` does — one
/// fixed horizon, 400 years past `after`, past which the answer is `None`
/// whether or not any candidate ever landed on a real future instant.
fn next_real_fire(
    cron: &Cron,
    after: DateTime,
    now: i64,
    resolve: impl Fn(&DateTime) -> Wall,
) -> Option<i64> {
    let deadline = after
        .checked_add(Span::new().days(crate::cron::SEARCH_LIMIT_DAYS))
        .unwrap_or(DateTime::MAX);
    let mut cursor = after - SignedDuration::from_hours(LOOKBACK_HOURS);
    loop {
        let candidate = cron.next_after(cursor)?;
        if candidate > deadline {
            return None;
        }
        cursor = candidate;
        match resolve(&candidate) {
            Wall::Skipped => continue,
            Wall::Once(at) if at > now => return Some(at),
            Wall::Once(_) => continue,
            Wall::Twice(earlier, _) if earlier > now => return Some(earlier),
            Wall::Twice(_, later) if later > now => return Some(later),
            Wall::Twice(..) => continue,
        }
    }
}

/// A rough "in 5h 48m" for a future delta, for the dispatcher's "next:" line
/// and `jobs list`'s NEXT column. Past or within the minute is "now".
pub fn until(delta: SignedDuration) -> String {
    let secs = delta.as_secs();
    if secs <= 30 {
        return "now".to_string();
    }
    // Round up so a delta of a few seconds never renders as "in 0m".
    let mins = (secs + 59) / 60;
    if mins < 60 {
        return format!("in {mins}m");
    }
    let (hours, mins) = (mins / 60, mins % 60);
    if hours < 24 {
        return match mins {
            0 => format!("in {hours}h"),
            _ => format!("in {hours}h {mins}m"),
        };
    }
    let (days, hours) = (hours / 24, hours % 24);
    match (days < 14, hours) {
        (true, 0) => format!("in {days}d"),
        (true, _) => format!("in {days}d {hours}h"),
        (false, _) => format!("in {days}d"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::PathExt as _;

    /// The user-scope record file, which every test below fires its jobs
    /// through; shadows the pass's own, which names the file it reads.
    fn read_state(repo: &Repo) -> State {
        super::read_state(repo, &repo.jobs_state_file(), None).0
    }

    fn write_state(repo: &Repo, state: &State) -> Result<()> {
        super::write_state(&repo.jobs_state_file(), state)
    }
    use crate::commands::testutil::fixture;

    /// [`JOB_KEYS`] and [`JobSpec`]'s own fields have to name exactly the
    /// same keys — checked both ways, read off `JobSpec`'s source rather
    /// than a hand-copied list, so a field renamed, added or removed on
    /// either side fails this test instead of `spoolway jobs contract`
    /// silently drifting from what a store actually parses.
    #[test]
    fn job_keys_name_the_same_fields_jobspec_does() {
        const SRC: &str = include_str!("jobs.rs");
        let struct_start = SRC
            .find("pub struct JobSpec")
            .expect("JobSpec moved or renamed");
        let body_start = SRC[struct_start..].find('{').unwrap() + struct_start;
        let body_end = SRC[body_start..].find("\n}").unwrap() + body_start;
        let body = &SRC[body_start..body_end];

        let mut fields = std::collections::BTreeSet::new();
        for line in body.lines() {
            let line = line.trim();
            let Some((field, _)) = line.split_once(':') else {
                continue;
            };
            let field = field.trim().strip_prefix("pub ").unwrap_or(field.trim());
            if field.is_empty() || !field.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                continue;
            }
            fields.insert(field);
        }
        assert!(
            !fields.is_empty(),
            "found no JobSpec fields to check at all"
        );

        let keys: std::collections::BTreeSet<&str> = JOB_KEYS.iter().map(|key| key.name).collect();
        assert_eq!(
            fields,
            keys.into_iter().collect(),
            "JOB_KEYS and JobSpec's own fields must name exactly the same keys"
        );
    }

    /// A naive local minute, for the timezone-resolution tests.
    fn naive(year: i16, month: i8, day: i8, hour: i8, minute: i8) -> DateTime {
        jiff::civil::date(year, month, day).at(hour, minute, 0, 0)
    }

    /// The UTC-seconds instant a naive minute names if read as UTC.
    fn utc_secs(naive: &DateTime) -> i64 {
        naive
            .to_zoned_datetime(TimeZone::UTC)
            .unwrap()
            .timestamp()
            .as_second()
    }

    fn write_user_store(repo: &Repo, body: &str) {
        std::fs::create_dir_all(repo.home()).unwrap();
        std::fs::write(repo.user_jobs_file(), body).unwrap();
    }

    fn write_project_store(repo: &Repo, body: &str) {
        std::fs::create_dir_all(repo.jobs_file().parent().unwrap()).unwrap();
        std::fs::write(repo.jobs_file(), body).unwrap();
    }

    #[test]
    fn no_store_is_an_empty_list() {
        let (repo, _root_guard) = fixture("jobs-none");
        assert!(load(&repo).unwrap().is_empty());
    }

    #[test]
    fn a_store_is_read_with_its_scope() {
        let (repo, _root_guard) = fixture("jobs-one");
        write_user_store(
            &repo,
            "[jobs.nightly-audit]\nschedule = \"0 3 * * 1-5\"\npipeline = \"impl\"\nroutine = \"nightly\"\n",
        );
        let jobs = load(&repo).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].name, "nightly-audit");
        assert_eq!(jobs[0].scope, Scope::User);
        assert!(jobs[0].spec.enabled, "enabled by default");
    }

    #[test]
    fn the_two_stores_merge() {
        let (repo, _root_guard) = fixture("jobs-merge");
        write_user_store(
            &repo,
            "[jobs.a]\nschedule = \"@daily\"\npipeline = \"impl\"\nroutine = \"nightly\"\n",
        );
        write_project_store(
            &repo,
            "[jobs.b]\nschedule = \"@weekly\"\npipeline = \"impl\"\nroutine = \"weekly\"\n",
        );
        let jobs = load(&repo).unwrap();
        let names: Vec<&str> = jobs.iter().map(|job| job.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b"]);
        assert_eq!(jobs[0].scope, Scope::User);
        assert_eq!(jobs[1].scope, Scope::Project);
    }

    #[test]
    fn one_name_in_both_stores_is_refused_naming_both_paths() {
        let (repo, _root_guard) = fixture("jobs-collide");
        let spec = "schedule = \"@daily\"\npipeline = \"impl\"\nroutine = \"nightly\"\n";
        write_user_store(&repo, &format!("[jobs.dup]\n{spec}"));
        write_project_store(&repo, &format!("[jobs.dup]\n{spec}"));
        let err = format!("{:#}", load(&repo).unwrap_err());
        assert!(err.contains("defined in two stores"), "{err}");
        assert!(err.contains("jobs.toml"), "{err}");
    }

    #[test]
    fn a_malformed_store_is_an_error() {
        let (repo, _root_guard) = fixture("jobs-malformed");
        write_user_store(&repo, "[jobs.x]\nschedule = \"@daily\"\n"); // no pipeline/routine
        assert!(load(&repo).is_err());
    }

    #[test]
    fn a_routine_target_that_escapes_the_routines_directory_is_refused() {
        let (repo, _root_guard) = fixture("jobs-escape");
        for bad in ["../../etc/passwd", "/etc/passwd", "nightly/../../secret"] {
            write_user_store(
                &repo,
                &format!(
                    "[jobs.x]\nschedule = \"@daily\"\npipeline = \"default\"\nroutine = \"{bad}\"\n"
                ),
            );
            let job = &load(&repo).unwrap()[0];
            let err = format!("{:#}", job.target(&repo).unwrap_err());
            assert!(err.contains("inside .spoolway/routines/"), "{bad}: {err}");
        }
    }

    #[test]
    fn a_routine_target_inside_the_routines_directory_resolves() {
        let (repo, _root_guard) = fixture("jobs-inside");
        write_user_store(
            &repo,
            "[jobs.x]\nschedule = \"@daily\"\npipeline = \"default\"\nroutine = \"nightly/audit.md\"\n",
        );
        let job = &load(&repo).unwrap()[0];
        assert_eq!(
            job.target(&repo).unwrap(),
            repo.routines_dir().join("nightly/audit.md")
        );
    }

    fn spec(schedule: &str) -> JobSpec {
        JobSpec {
            schedule: schedule.to_string(),
            ..JobSpec::neutral()
        }
    }

    #[test]
    fn a_written_job_reads_back_through_load() {
        let (repo, _root_guard) = fixture("jobs-write");
        write(&repo, Scope::User, "nightly-audit", &spec("0 3 * * 1-5")).unwrap();

        let jobs = load(&repo).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].name, "nightly-audit");
        assert_eq!(jobs[0].scope, Scope::User);
        assert_eq!(jobs[0].spec.schedule, "0 3 * * 1-5");
        assert!(jobs[0].spec.enabled, "no `enabled` key means enabled");
    }

    #[test]
    fn writing_a_job_leaves_a_sibling_and_a_comment_where_they_were() {
        let (repo, _root_guard) = fixture("jobs-write-preserve");
        write_user_store(
            &repo,
            "# hand-written note\n[jobs.weekly-deps]\nschedule = \"0 3 * * sun\"\n\
             pipeline = \"impl\"\nroutine = \"weekly\"\n",
        );

        write(&repo, Scope::User, "nightly-audit", &spec("@daily")).unwrap();

        let text = std::fs::read_to_string(repo.user_jobs_file()).unwrap();
        assert!(text.contains("# hand-written note"), "{text}");
        assert!(text.contains("[jobs.weekly-deps]"), "{text}");
        assert!(text.contains("[jobs.nightly-audit]"), "{text}");
        let jobs = load(&repo).unwrap();
        assert_eq!(jobs.len(), 2);
    }

    #[test]
    fn editing_a_job_keeps_its_own_comment_and_any_key_this_reader_does_not_know() {
        let (repo, _root_guard) = fixture("jobs-write-inplace");
        write_user_store(
            &repo,
            "# nightly deps audit\n[jobs.nightly]\nschedule = \"0 3 * * *\"\n\
             pipeline = \"impl\"\nroutine = \"nightly\"\nnotify = \"slack\"\n",
        );

        // Re-save with a changed schedule, the way the routines tab's edit
        // job does.
        write(
            &repo,
            Scope::User,
            "nightly",
            &JobSpec {
                schedule: "0 4 * * 1-5".to_string(),
                ..JobSpec::neutral()
            },
        )
        .unwrap();

        let text = std::fs::read_to_string(repo.user_jobs_file()).unwrap();
        assert!(
            text.contains("# nightly deps audit"),
            "comment kept: {text}"
        );
        assert!(
            text.contains("notify = \"slack\""),
            "unknown key kept: {text}"
        );
        assert!(text.contains("0 4 * * 1-5"), "schedule updated: {text}");
        assert!(!text.contains("0 3 * * *"), "old schedule gone: {text}");
    }

    #[test]
    fn write_and_delete_surface_a_store_that_will_not_read_rather_than_treat_it_as_absent() {
        let (repo, _root_guard) = fixture("jobs-store-unreadable");
        // A directory where the store file should be: `read_to_string` fails
        // with something other than NotFound, and neither call may pretend
        // the store is empty.
        std::fs::create_dir_all(repo.home()).unwrap();
        std::fs::create_dir_all(repo.user_jobs_file()).unwrap();

        assert!(write(&repo, Scope::User, "x", &spec("@daily")).is_err());
        assert!(delete_in(&repo, Scope::User, "x").is_err());
    }

    #[test]
    fn an_inactive_job_writes_enabled_false_and_activating_drops_the_key() {
        let (repo, _root_guard) = fixture("jobs-write-inactive");
        let mut inactive = spec("@daily");
        inactive.enabled = false;
        write(&repo, Scope::User, "lint-sweep", &inactive).unwrap();
        assert!(
            std::fs::read_to_string(repo.user_jobs_file())
                .unwrap()
                .contains("enabled = false")
        );

        write(&repo, Scope::User, "lint-sweep", &spec("@daily")).unwrap();
        assert!(
            !std::fs::read_to_string(repo.user_jobs_file())
                .unwrap()
                .contains("enabled"),
            "activating removes the key rather than writing the default"
        );
    }

    #[test]
    fn delete_in_removes_a_job_from_its_store_and_is_quiet_about_a_name_it_lacks() {
        let (repo, _root_guard) = fixture("jobs-delete");
        write(&repo, Scope::Project, "a", &spec("@daily")).unwrap();
        write(&repo, Scope::Project, "b", &spec("@weekly")).unwrap();

        delete_in(&repo, Scope::Project, "a").unwrap();
        delete_in(&repo, Scope::Project, "never-existed").unwrap();

        let names: Vec<String> = load(&repo).unwrap().into_iter().map(|j| j.name).collect();
        assert_eq!(names, vec!["b"]);
    }

    /// What the dispatcher board's jobs row reads: every enabled job, ordered
    /// by next firing, and an inactive one left off entirely.
    #[test]
    fn active_jobs_orders_by_next_firing_and_omits_an_inactive_one() {
        let (repo, _root_guard) = fixture("jobs-active");
        write_user_store(
            &repo,
            "[jobs.weekly]\nschedule = \"0 3 * * sun\"\npipeline = \"impl\"\nroutine = \"nightly\"\n\
             [jobs.nightly]\nschedule = \"0 3 * * *\"\npipeline = \"impl\"\nroutine = \"nightly\"\n\
             [jobs.inactive]\nschedule = \"* * * * *\"\npipeline = \"impl\"\nroutine = \"nightly\"\n\
             enabled = false\n",
        );
        let active = active_jobs(&repo);
        let names: Vec<&str> = active.iter().map(|j| j.name.as_str()).collect();
        // `nightly` fires sooner than `weekly`, and `inactive` never appears.
        assert_eq!(names, vec!["nightly", "weekly"], "{active:#?}");
    }

    /// A schedule that parses but never comes round still leaves its job on
    /// the ledger, `next: None`, sorted after every job that will fire.
    #[test]
    fn active_jobs_keeps_a_job_whose_schedule_never_fires_at_the_end() {
        let (repo, _root_guard) = fixture("jobs-active-impossible");
        write_user_store(
            &repo,
            "[jobs.impossible]\nschedule = \"0 0 30 2 *\"\npipeline = \"impl\"\nroutine = \"nightly\"\n\
             [jobs.nightly]\nschedule = \"0 3 * * *\"\npipeline = \"impl\"\nroutine = \"nightly\"\n",
        );
        let active = active_jobs(&repo);
        let names: Vec<&str> = active.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names, vec!["nightly", "impossible"], "{active:#?}");
        assert!(active[1].next.is_none());
    }

    #[test]
    fn next_fires_returns_the_next_three_in_order() {
        let fires = next_fires("*/30 * * * *", 3);
        assert_eq!(fires.len(), 3);
        assert!(fires[0] < fires[1] && fires[1] < fires[2]);
        assert!(fires[0] > ZonedDateTime::now());
        for when in &fires {
            let minute = when.strftime("%M").to_string();
            assert!(minute == "00" || minute == "30", "on the half hour: {when}");
        }
    }

    #[test]
    fn next_fires_is_empty_for_an_expression_that_will_not_parse() {
        assert!(next_fires("99 3 * * *", 3).is_empty());
    }

    #[test]
    fn until_reads_roughly() {
        assert_eq!(until(SignedDuration::from_secs(10)), "now");
        assert_eq!(until(SignedDuration::from_mins(5)), "in 5m");
        assert_eq!(until(SignedDuration::from_mins(60 * 5 + 48)), "in 5h 48m");
        assert_eq!(until(SignedDuration::from_hours(72)), "in 3d");
    }

    #[test]
    fn a_nonexistent_local_minute_is_stepped_over_not_nudged_forward() {
        // `0 2 * * *` — 02:00 every day. 02:00 does not exist on 2027-03-14
        // (a spring-forward gap): the next real firing is 02:00 the day
        // after, not a fabricated 03:00 on the gap day.
        let cron = Cron::parse("0 2 * * *").unwrap();
        let gap = naive(2027, 3, 14, 2, 0);
        let after = naive(2027, 3, 13, 12, 0);
        let now = utc_secs(&after);

        let at = next_real_fire(&cron, after, now, |when| {
            if *when == gap {
                Wall::Skipped
            } else {
                Wall::Once(utc_secs(when))
            }
        })
        .unwrap();

        assert_eq!(at, utc_secs(&naive(2027, 3, 15, 2, 0)));
    }

    /// Central European time, spelled as a POSIX rule so the test needs no
    /// zone database on the machine: clocks go 02:00 to 03:00 on the last
    /// Sunday of March and 03:00 back to 02:00 on the last Sunday of October.
    fn berlin() -> TimeZone {
        TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap()
    }

    /// The state file can be edited by hand, so a `checked_minute` at the end
    /// of the last year a date holds must read as unusable, not panic when a
    /// minute is added to it.
    #[test]
    fn a_checked_minute_at_the_end_of_time_falls_back_to_the_current_minute() {
        let cron = Cron::parse("* * * * *").unwrap();
        let now = naive(2027, 3, 15, 2, 0);
        assert_eq!(due_minute(&cron, Some("9999-12-31T23:59"), now), Some(now));
    }

    #[test]
    fn a_wall_minute_a_spring_forward_skips_resolves_to_skipped() {
        // 2027-03-28 02:30 never happens in Berlin: 02:00 jumps to 03:00.
        assert!(matches!(
            resolve_wall(&naive(2027, 3, 28, 2, 30), &berlin()),
            Wall::Skipped
        ));
        // The minutes either side of the gap are ordinary.
        assert!(matches!(
            resolve_wall(&naive(2027, 3, 28, 1, 59), &berlin()),
            Wall::Once(_)
        ));
        assert!(matches!(
            resolve_wall(&naive(2027, 3, 28, 3, 0), &berlin()),
            Wall::Once(_)
        ));
    }

    #[test]
    fn a_wall_minute_a_fall_back_repeats_resolves_to_both_occurrences() {
        // 2027-10-31 02:30 happens twice in Berlin: at 00:30 UTC on summer
        // time, then at 01:30 UTC on winter time.
        let Wall::Twice(earlier, later) = resolve_wall(&naive(2027, 10, 31, 2, 30), &berlin())
        else {
            panic!("02:30 on the night the clocks go back is a repeated minute");
        };
        assert_eq!(earlier, utc_secs(&naive(2027, 10, 31, 0, 30)));
        assert_eq!(later, utc_secs(&naive(2027, 10, 31, 1, 30)));
    }

    #[test]
    fn a_job_fires_once_in_the_repeated_hour_and_not_in_the_skipped_one() {
        let zone = berlin();
        let resolve = |when: &DateTime| resolve_wall(when, &zone);
        // A 02:30 job the evening before a spring-forward: the next real
        // firing is the following day's, not a fabricated one in the gap.
        let cron = Cron::parse("30 2 * * *").unwrap();
        let after = naive(2027, 3, 27, 12, 0);
        let at = next_real_fire(&cron, after, utc_secs(&naive(2027, 3, 27, 11, 0)), resolve);
        assert_eq!(at, Some(utc_secs(&naive(2027, 3, 29, 0, 30))));
        // The same job the evening before a fall-back fires at the first
        // 02:30, and once `now` is past it, at the second.
        let after = naive(2027, 10, 30, 12, 0);
        let first = utc_secs(&naive(2027, 10, 31, 0, 30));
        let second = utc_secs(&naive(2027, 10, 31, 1, 30));
        assert_eq!(
            next_real_fire(&cron, after, utc_secs(&naive(2027, 10, 30, 11, 0)), resolve),
            Some(first)
        );
        assert_eq!(
            next_real_fire(&cron, naive(2027, 10, 31, 2, 40), first + 600, resolve),
            Some(second)
        );
    }

    #[test]
    fn a_two_hour_spring_gap_does_not_stop_the_search() {
        // A synthetic zone that jumps 01:00 straight to 03:00 in spring — 120
        // nonexistent minutes. Antarctica/Troll has a real spring gap of this
        // width; the date and offsets here are made up, not its schedule. An
        // every-minute job must still find the first real minute past the
        // gap; a candidate-count bound would give up.
        let cron = Cron::parse("* * * * *").unwrap();
        let gap_start = naive(2027, 3, 27, 1, 0);
        let gap_end = naive(2027, 3, 27, 3, 0);
        let after = naive(2027, 3, 27, 0, 59);
        let now = utc_secs(&after);

        let at = next_real_fire(&cron, after, now, |when| {
            if *when >= gap_start && *when < gap_end {
                Wall::Skipped
            } else {
                Wall::Once(utc_secs(when))
            }
        })
        .unwrap();

        assert_eq!(
            at,
            utc_secs(&gap_end),
            "03:00, the first minute past the two-hour gap"
        );
    }

    #[test]
    fn a_repeated_fall_back_hour_advertises_the_occurrence_still_ahead() {
        // A synthetic fall-back: 01:30 local occurs twice, at `first` then
        // `second`, one hour apart in absolute time. The made-up UTC labels
        // stand in for a real zone's offsets.
        let cron = Cron::parse("30 1 * * *").unwrap();
        let dup = naive(2027, 11, 7, 1, 30);
        let first = utc_secs(&naive(2027, 11, 7, 5, 30));
        let second = utc_secs(&naive(2027, 11, 7, 6, 30));
        let resolve = move |when: &DateTime| {
            if *when == dup {
                Wall::Twice(first, second)
            } else {
                Wall::Once(utc_secs(when))
            }
        };

        // `after` before the wall label, `now` before both occurrences: the
        // earlier one.
        assert_eq!(
            next_real_fire(&cron, naive(2027, 11, 7, 1, 29), first - 600, resolve).unwrap(),
            first
        );
        // `after` already past the 01:30 wall label — the first pass of the
        // repeated hour — with `now` between the two occurrences. The second
        // 01:30 is still ahead in absolute time and must be found even though
        // its wall label is behind `after`. `cron.next_after(01:40)` alone
        // would jump to tomorrow.
        assert_eq!(
            next_real_fire(&cron, naive(2027, 11, 7, 1, 40), first + 600, resolve).unwrap(),
            second
        );
        // `after` past the wall label, `now` past both occurrences: the next
        // day's 01:30.
        assert_eq!(
            next_real_fire(&cron, naive(2027, 11, 7, 1, 40), second + 600, resolve).unwrap(),
            utc_secs(&naive(2027, 11, 8, 1, 30))
        );
    }

    #[test]
    fn a_three_hour_fall_back_window_still_finds_the_later_occurrence() {
        // Casey Station rolls 03:00 back to 00:00 — the 00:00-03:00 window
        // runs twice, three hours apart. A 00:30 job seen at 02:50 on the
        // first pass, with `now` between the two 00:30s, must still be
        // advertised at the second 00:30. A two-hour lookback would miss the
        // 00:30 label and jump to tomorrow.
        let cron = Cron::parse("30 0 * * *").unwrap();
        let dup = naive(2027, 3, 9, 0, 30);
        let first = utc_secs(&naive(2027, 3, 9, 16, 30));
        let second = first + 3 * 3600;
        let resolve = move |when: &DateTime| {
            if *when == dup {
                Wall::Twice(first, second)
            } else {
                Wall::Once(utc_secs(when))
            }
        };

        // `after` well past the wall label, `now` before both: the earlier.
        assert_eq!(
            next_real_fire(&cron, naive(2027, 3, 9, 2, 50), first - 600, resolve).unwrap(),
            first
        );
        // `now` between the two occurrences: the later one, three hours on.
        assert_eq!(
            next_real_fire(&cron, naive(2027, 3, 9, 2, 50), first + 600, resolve).unwrap(),
            second
        );
    }

    #[test]
    fn a_schedule_whose_every_firing_is_a_skipped_local_minute_returns_none_and_terminates() {
        // A resolver that never yields a real instant must not spin forever:
        // one fixed horizon bounds the scan, not `Cron::next_after`'s
        // per-call limit. `0 0 1 1 *` fires once a year, so reaching the
        // 400-year horizon is a few hundred cheap iterations.
        let cron = Cron::parse("0 0 1 1 *").unwrap();
        let after = naive(2027, 1, 1, 0, 0);
        assert_eq!(
            next_real_fire(&cron, after, utc_secs(&after), |_| Wall::Skipped),
            None
        );
    }

    /// A routine folder with one queueable task, and a job pointing at it
    /// on `pipeline` with an expression that matches every minute. The job
    /// sets `base = "plan/demo"`, a branch the fixture has.
    fn every_minute_job(repo: &Repo, routine: &str, pipeline: &str) {
        scheduled_job(repo, routine, pipeline, "* * * * *");
    }

    /// [`every_minute_job`] on any expression.
    fn scheduled_job(repo: &Repo, routine: &str, pipeline: &str, schedule: &str) {
        routine_job(repo, routine, pipeline, schedule, Some("plan/demo"));
    }

    /// [`every_minute_job`] with no `base` key, for the tests that pin what a
    /// job with no base does.
    fn every_minute_job_without_base(repo: &Repo, routine: &str, pipeline: &str) {
        routine_job(repo, routine, pipeline, "* * * * *", None);
    }

    fn routine_job(repo: &Repo, routine: &str, pipeline: &str, schedule: &str, base: Option<&str>) {
        let dir = repo.routines_dir().join(routine);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("audit.md"),
            "---\nid: audit\ntitle: audit, done\ngroup: demo\n---\n## Goal\n\nDo it.\n",
        )
        .unwrap();
        let base = base.map_or(String::new(), |base| format!("base = \"{base}\"\n"));
        write_user_store(
            repo,
            &format!(
                "[jobs.nightly]\nschedule = \"{schedule}\"\npipeline = \"{pipeline}\"\nroutine = \"{routine}\"\n{base}"
            ),
        );
    }

    fn fire(repo: &Repo) -> (Vec<String>, Vec<Problem>) {
        let (mut actions, mut problems) = (Vec::new(), Vec::new());
        fire_due(
            repo,
            &crate::pipeline::Pipelines::builtin(),
            &mut actions,
            &mut problems,
        );
        (actions, problems)
    }

    #[test]
    fn a_due_job_fires_onto_its_own_pipeline_and_records_the_minute() {
        let (repo, _root_guard) = fixture("jobs-fire");
        // `bugfix`, not the default: the job names its own pipeline and every
        // queued task has to land on it.
        every_minute_job(&repo, "nightly", "bugfix");

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            actions
                .iter()
                .any(|line| line.contains("job nightly") && line.contains("fired")),
            "{actions:?}"
        );
        let minted: Vec<String> = repo
            .queued_ids()
            .into_iter()
            .filter(|id| id.starts_with("audit-"))
            .collect();
        assert_eq!(minted.len(), 1, "one task, one minted id: {minted:?}");
        assert_eq!(
            repo.task(&minted[0]).unwrap().front.pipeline.as_deref(),
            Some("bugfix")
        );
        assert!(read_state(&repo)["nightly"].fired_minute.is_some());
    }

    /// A window that fell between two passes — the previous one looked 45
    /// minutes ago, the job was due 30 minutes ago — fires on this pass and
    /// is recorded against the minute it was due (jobs review finding 2).
    /// With no record of a previous look, a state file from before the
    /// field existed included, only the current minute is asked about.
    #[test]
    fn a_window_that_fell_between_two_passes_still_fires() {
        let (repo, _root_guard) = fixture("jobs-missed-window");
        let now = settled_now();
        let due = now - SignedDuration::from_mins(30);
        scheduled_job(
            &repo,
            "nightly",
            "default",
            &format!("{} {} * * *", due.minute(), due.hour()),
        );

        let old: FireRecord = serde_json::from_str(r#"{"fired_minute":"2000-01-01T00:00"}"#)
            .expect("a record written before checked_minute existed still parses");
        assert_eq!(old.checked_minute, None);

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            actions.is_empty(),
            "nothing was due this minute: {actions:?}"
        );
        assert_eq!(
            read_state(&repo)["nightly"].checked_minute.as_deref(),
            Some(now.strftime(MINUTE_FMT).to_string().as_str())
        );

        let mut state = read_state(&repo);
        state
            .entry("nightly".to_string())
            .or_default()
            .checked_minute = Some(
            (now - SignedDuration::from_mins(45))
                .strftime(MINUTE_FMT)
                .to_string(),
        );
        write_state(&repo, &state).unwrap();

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            actions
                .iter()
                .any(|line| line.contains("job nightly") && line.contains("fired")),
            "{actions:?}"
        );
        assert_eq!(
            read_state(&repo)["nightly"].fired_minute.as_deref(),
            Some(due.strftime(MINUTE_FMT).to_string().as_str()),
            "recorded against the minute it was due"
        );

        // And not again: the next pass starts after the minute this one
        // looked at.
        let (actions, _) = fire(&repo);
        assert!(actions.is_empty(), "{actions:?}");
    }

    /// The local time, read where the minute will not turn over before the
    /// test's own `fire` reads the clock again.
    ///
    /// These tests compare the minute they read with the minute `fire` reads a
    /// moment later. Read at 19:04:59, the two land a minute apart and the test
    /// fails on nothing but timing, so the last few seconds of a minute are
    /// waited out first.
    fn settled_now() -> DateTime {
        let now = ZonedDateTime::now();
        if now.second() >= 55 {
            let left = 60 - now.second() as u64;
            std::thread::sleep(std::time::Duration::from_millis(left * 1000 + 100));
        }
        ZonedDateTime::now().datetime()
    }

    /// A job's schedule at a single minute `ago` minutes back, as a cron
    /// expression, with the job's saved `checked_minute` set `looked` minutes
    /// back — the last time any dispatcher pass looked at it.
    fn job_due_between(repo: &Repo, ago: i64, looked: i64) {
        let now = settled_now();
        let due = now - SignedDuration::from_mins(ago);
        scheduled_job(
            repo,
            "nightly",
            "default",
            &format!("{} {} * * *", due.minute(), due.hour()),
        );
        let mut state = State::new();
        state.insert(
            "nightly".to_string(),
            FireRecord {
                checked_minute: Some(
                    (now - SignedDuration::from_mins(looked))
                        .strftime(MINUTE_FMT)
                        .to_string(),
                ),
                ..Default::default()
            },
        );
        write_state(repo, &state).unwrap();
    }

    /// A window that passes while no dispatcher runs is not caught up when
    /// one starts again: the last pass looked six minutes ago, passes are ten
    /// seconds apart, and the job's minute fell inside that silence.
    #[test]
    fn a_window_that_passed_while_no_dispatcher_ran_is_not_fired_on_restart() {
        let (repo, _root_guard) = fixture("jobs-restart-no-catch-up");
        job_due_between(&repo, 3, 6);

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(actions.is_empty(), "nothing is caught up: {actions:?}");
        assert!(
            !repo.queued_ids().iter().any(|id| id.starts_with("audit-")),
            "no task was queued for a window nobody was awake for"
        );
    }

    /// The bug as first seen: the dispatcher stopped just before the window
    /// and came back two minutes after it, so the saved look is only four
    /// minutes old. A short gap cannot be told from a slow pass by its length;
    /// the run that wrote the look decides.
    #[test]
    fn a_short_stop_over_a_window_is_not_fired_on_restart() {
        let (repo, _root_guard) = fixture("jobs-short-stop");
        job_due_between(&repo, 2, 4);

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(actions.is_empty(), "nothing is caught up: {actions:?}");
    }

    /// A job that is disabled skips its windows, so enabling it again does
    /// not fire the one that passed meanwhile.
    #[test]
    fn a_window_that_passed_while_the_job_was_disabled_is_not_fired_on_re_enabling() {
        let (repo, _root_guard) = fixture("jobs-reenable-no-catch-up");
        job_due_between(&repo, 3, 6);
        // The look belongs to this run: the dispatcher is the one that was
        // awake throughout, and only the disabled branch can move it along.
        let mut state = read_state(&repo);
        state.get_mut("nightly").unwrap().checked_by = Some(run_id().to_string());
        write_state(&repo, &state).unwrap();
        let enabled = std::fs::read_to_string(super::store_path(&repo, Scope::User)).unwrap();
        write_user_store(&repo, &format!("{enabled}enabled = false\n"));

        // The dispatcher is running throughout; the job is off for its window.
        let (actions, problems) = fire(&repo);
        assert!(
            actions.is_empty() && problems.is_empty(),
            "{actions:?} {problems:?}"
        );

        write_user_store(&repo, &enabled);
        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            actions.is_empty(),
            "the skipped window stays skipped: {actions:?}"
        );
        assert!(
            !repo.queued_ids().iter().any(|id| id.starts_with("audit-")),
            "no task was queued for a window the job was disabled over"
        );
    }

    #[test]
    fn a_second_pass_in_the_same_minute_does_not_fire_again() {
        let (repo, _root_guard) = fixture("jobs-dedup");
        every_minute_job(&repo, "nightly", "default");

        fire(&repo);
        let before = repo.queued_ids().len();
        let (actions, _) = fire(&repo);
        assert!(
            actions.is_empty(),
            "nothing fired the second time: {actions:?}"
        );
        assert_eq!(repo.queued_ids().len(), before, "no new task was queued");
    }

    /// A routine folder holding a file that will not parse is not fired, and
    /// the problem is named once for the due minute — a second pass in the
    /// same minute says nothing more and fires nothing.
    #[test]
    fn a_routine_with_an_unparseable_file_is_refused_once_per_due_minute() {
        let (repo, _root_guard) = fixture("jobs-unparseable-routine");
        // Waits out the last seconds of a minute, so both `fire` calls below
        // land in one due minute and the second can be told apart from a new
        // one.
        settled_now();
        every_minute_job(&repo, "nightly", "default");
        std::fs::write(
            repo.routines_dir().join("nightly").join("torn.md"),
            "no fence here\n",
        )
        .unwrap();

        let (actions, problems) = fire(&repo);
        assert!(actions.is_empty(), "{actions:?}");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("job nightly") && problems[0].contains("torn.md"),
            "{problems:?}"
        );
        assert!(
            !repo.queued_ids().iter().any(|id| id.starts_with("audit-")),
            "the good task was not queued short"
        );

        let (actions, problems) = fire(&repo);
        assert!(
            actions.is_empty() && problems.is_empty(),
            "{actions:?} {problems:?}"
        );
    }

    /// Writes a task into `repo`'s routines directory at `rel`, for the
    /// refusals that look at what a job's target is.
    fn routine_file(repo: &Repo, rel: &str) {
        let path = repo.routines_dir().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            "---\nid: audit\ntitle: audit, done\ngroup: demo\n---\n## Goal\n\nDo it.\n",
        )
        .unwrap();
    }

    /// One `[jobs.<name>]` table over `routine`, every minute.
    fn job_table(name: &str, routine: &str) -> String {
        format!(
            "[jobs.{name}]\nschedule = \"* * * * *\"\npipeline = \"default\"\n\
             routine = \"{routine}\"\nbase = \"plan/demo\"\n"
        )
    }

    /// Two jobs on one routine — one in each store, and one spelt with a
    /// trailing slash — fire neither. Each says which job it clashes with,
    /// once for the due minute, and nothing reaches the queue.
    #[test]
    fn two_jobs_on_one_routine_fire_neither_and_each_names_the_other() {
        let (repo, _root_guard) = fixture("jobs-clash");
        settled_now();
        routine_file(&repo, "dependabot/review.md");
        write_user_store(&repo, &job_table("dependabot-weekly", "dependabot/"));
        std::fs::create_dir_all(repo.jobs_file().parent().unwrap()).unwrap();
        std::fs::write(
            repo.jobs_file(),
            job_table("dependabot-review", "dependabot"),
        )
        .unwrap();

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            actions,
            [
                "job dependabot-weekly · due now · skipped, dependabot-review runs routine \
                 dependabot too; deactivate one on the routines tab (o → deactivate job)",
                "job dependabot-review · due now · skipped, dependabot-weekly runs routine \
                 dependabot too; deactivate one on the routines tab (o → deactivate job)",
            ]
        );
        assert!(repo.queued_ids().is_empty(), "neither job queued anything");

        let (actions, problems) = fire(&repo);
        assert!(
            actions.is_empty() && problems.is_empty(),
            "named once per minute: {actions:?} {problems:?}"
        );
    }

    /// The routines directory is named from the project root in a project
    /// with its own setup, and by its full path in one joined to a
    /// workspace, whose routines are not under `.spoolway/` at all.
    #[test]
    fn the_routines_directory_is_named_where_its_routines_are() {
        assert_eq!(
            routines_dir_named(Path::new("/src/shop/.spoolway/routines")),
            ".spoolway/routines/"
        );
        assert_eq!(
            routines_dir_named(Path::new("/ws/config/routines")),
            "/ws/config/routines/"
        );
    }

    /// A `routine` of `.` or an empty string is the routines directory
    /// itself: refused, and not reported as missing since it exists.
    #[test]
    fn a_job_on_the_routines_directory_itself_is_a_fault_that_is_not_missing() {
        let (repo, _root_guard) = fixture("jobs-routines-dir");
        std::fs::create_dir_all(repo.routines_dir()).unwrap();
        for routine in [".", "./", ""] {
            write_user_store(&repo, &job_table("whole", routine));
            let jobs = load(&repo).unwrap();
            let fault = jobs[0].routine_fault(&repo).expect(routine);
            assert!(!fault.missing, "{routine}: {}", fault.clause);
            assert!(
                fault.clause.contains("routines directory itself"),
                "{}",
                fault.clause
            );
            assert!(jobs[0].refusal(&repo, &jobs).is_some(), "{routine}");
        }
    }

    /// An inactive job fires nowhere, so it does not take its routine from
    /// the job that is on.
    #[test]
    fn an_inactive_job_does_not_clash_with_the_one_that_is_on() {
        let (repo, _root_guard) = fixture("jobs-clash-inactive");
        settled_now();
        routine_file(&repo, "nightly/audit.md");
        write_user_store(
            &repo,
            &format!(
                "{}{}enabled = false\n",
                job_table("live", "nightly"),
                job_table("inactive", "nightly")
            ),
        );

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(actions.len(), 1, "{actions:?}");
        assert!(actions[0].starts_with("job live · fired"), "{actions:?}");
    }

    /// A job on a task file, on a folder below a routine, or on nothing is
    /// named with how to mend it, once for the due minute, and never fires.
    #[test]
    fn a_job_that_is_not_on_a_whole_routine_is_named_and_never_fires() {
        let (repo, _root_guard) = fixture("jobs-orphan");
        settled_now();
        routine_file(&repo, "dependabot/review-dependabot-prs.md");
        routine_file(&repo, "nested/inner/audit.md");
        write_user_store(
            &repo,
            &format!(
                "{}{}{}",
                job_table("nightly-old", "nightly-old"),
                job_table("deps-only", "dependabot/review-dependabot-prs.md"),
                job_table("deep", "nested/inner"),
            ),
        );

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            actions,
            [
                "job deep · due now · skipped, nested/inner is inside routine nested, not a \
                 routine itself; point the job at nested on the routines tab (o)",
                "job deps-only · due now · skipped, dependabot/review-dependabot-prs.md is a \
                 task, not a routine; point the job at dependabot on the routines tab (o)",
                "job nightly-old · due now · skipped, routine nightly-old is not under \
                 .spoolway/routines/; edit the job on the routines tab (o)",
            ]
        );
        assert!(repo.queued_ids().is_empty(), "no job queued anything");

        let (actions, _) = fire(&repo);
        assert!(actions.is_empty(), "named once per minute: {actions:?}");
    }

    #[test]
    fn a_job_whose_last_run_is_still_in_the_queue_skips_and_says_so() {
        let (repo, _root_guard) = fixture("jobs-overlap");
        every_minute_job(&repo, "nightly", "default");
        crate::commands::testutil::add(&repo, "leftover", &[]);

        // A previous firing, an earlier minute, whose queued task is still here.
        let mut state = State::new();
        state.insert(
            "nightly".to_string(),
            FireRecord {
                fired_minute: Some("2000-01-01T00:00".to_string()),
                queued_ids: vec!["leftover".to_string()],
                ..Default::default()
            },
        );
        write_state(&repo, &state).unwrap();

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            actions
                .iter()
                .any(|line| line.contains("job nightly") && line.contains("skipped")),
            "{actions:?}"
        );
        assert!(
            !repo.queued_ids().iter().any(|id| id.starts_with("audit-")),
            "nothing new was queued while the previous run is in flight"
        );
    }

    /// A copy of the job's routine queued some other way — from the routines
    /// tab here, so the job's own `queued_ids` does not name it — skips the
    /// window the same way, naming the copy's step, and is recorded so the
    /// skip is said once for the minute.
    #[test]
    fn a_job_whose_routine_has_a_live_copy_skips_and_names_its_step() {
        let (repo, _root_guard) = fixture("jobs-live-copy");
        every_minute_job(&repo, "nightly", "default");
        crate::commands::queue_routine_target(
            &repo,
            &crate::pipeline::Pipelines::builtin(),
            Some("plan/demo"),
            &repo.routines_dir().join("nightly"),
            "default",
        )
        .unwrap();

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            actions,
            ["job nightly · due now · skipped, audit is still in the queue, at step queued"]
        );
        assert!(skipped(&repo), "the skip is recorded for its minute");
        assert_eq!(
            repo.queued_ids().into_iter().collect::<Vec<_>>(),
            ["audit-1"],
            "no second copy was queued"
        );
    }

    /// A routine another submission is still queueing, its lock held past
    /// the wait, leaves the window open with no problem line: nothing is
    /// for a person to do, and the next pass in the minute tries again and
    /// fires once the lock is free.
    #[test]
    fn a_job_whose_routine_is_being_queued_tries_again_without_a_problem() {
        let (repo, _root_guard) = fixture("jobs-routine-busy");
        every_minute_job(&repo, "nightly", "default");
        let held = crate::lock::TaskLock::acquire(&repo.routine_lock_file("audit")).unwrap();

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(actions.is_empty(), "{actions:?}");
        assert!(!skipped(&repo), "the minute is left open");
        assert!(repo.queued_ids().is_empty());

        drop(held);
        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(actions, ["job nightly · fired · queued audit-1"]);
    }

    #[test]
    fn an_inactive_job_never_fires() {
        let (repo, _root_guard) = fixture("jobs-inactive");
        let dir = repo.routines_dir().join("nightly");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("audit.md"),
            "---\nid: audit\ntitle: audit, done\ngroup: demo\n---\n## Goal\n\nDo it.\n",
        )
        .unwrap();
        write_user_store(
            &repo,
            "[jobs.nightly]\nschedule = \"* * * * *\"\npipeline = \"default\"\nroutine = \"nightly\"\nenabled = false\n",
        );

        let (actions, problems) = fire(&repo);
        assert!(
            actions.is_empty() && problems.is_empty(),
            "{actions:?} {problems:?}"
        );
        assert!(repo.queued_ids().is_empty());
    }

    /// A misspelt key in a job table is named, with the job's name, and the
    /// job is not fired while it carries one: `enable = false` must not
    /// leave a job meant to be inactive running.
    #[test]
    fn a_job_with_an_unknown_key_is_named_and_does_not_fire() {
        let (repo, _root_guard) = fixture("jobs-unknown-key");
        every_minute_job(&repo, "nightly", "default");
        let store = std::fs::read_to_string(super::store_path(&repo, Scope::User)).unwrap();
        write_user_store(&repo, &format!("{store}enable = false\n"));

        let (actions, problems) = fire(&repo);
        assert!(
            actions.is_empty(),
            "the job must not fire while it has an unknown key: {actions:?}"
        );
        assert!(
            problems
                .iter()
                .any(|line| line.contains("nightly") && line.contains("enable")),
            "the problem names the job and the key: {problems:?}"
        );
        assert!(
            !repo.queued_ids().iter().any(|id| id.starts_with("audit-")),
            "no task was queued"
        );
    }

    /// Whether the job `nightly` has its due minute recorded as skipped. The
    /// tests read this rather than fire a second pass and expect silence:
    /// that holds only when both passes land in one wall-clock minute.
    fn skipped(repo: &Repo) -> bool {
        read_state(repo)
            .get("nightly")
            .is_some_and(|record| record.skipped_minute.is_some())
    }

    /// An every-minute job whose routine task needs an issue, and an `open`
    /// hook that records each start in `hook-starts` and then hangs. Returns
    /// that file.
    fn job_with_a_hanging_open_hook(repo: &mut Repo) -> PathBuf {
        every_minute_job(repo, "nightly", "default");
        std::fs::write(
            repo.routines_dir().join("nightly").join("audit.md"),
            "---\nid: audit\ntitle: audit, done\ngroup: demo\n\
             group_description: nightly audit\n---\n## Goal\n\nDo it.\n",
        )
        .unwrap();
        let starts = repo.root.join("hook-starts");
        let dir = repo.checkout.join(".spoolway/hooks");
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("open.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho started >>'{}'\nsleep 300 &\nwait\n",
                starts.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        repo.config.issue_tracking.hook = "open.sh".to_string();
        starts
    }

    /// A hook that hangs holds up only its own job. The pass that starts it
    /// comes back at once, later passes find the run and start no second,
    /// and once the run is past its limit the next pass stops it and records
    /// the window as failed — what the pass used to wait a whole minute for.
    #[test]
    fn a_hanging_open_hook_does_not_hold_the_pass_or_run_twice() {
        let (mut repo, _root_guard) = fixture("jobs-open-hangs");
        let starts = job_with_a_hanging_open_hook(&mut repo);

        let began = std::time::Instant::now();
        let (actions, problems) = fire(&repo);
        assert!(began.elapsed() < std::time::Duration::from_secs(20));
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            actions,
            ["job nightly · fired · opening ticket for audit-1"]
        );
        assert!(repo.queued_ids().is_empty(), "nothing is queued yet");
        let record = read_state(&repo)["nightly"].clone();
        assert!(record.fired_minute.is_none(), "{record:?}");
        assert!(read_opening(&repo, Scope::User, "nightly").is_some());

        // Later passes, the minute turned over or not: the same run, said once.
        let (actions, problems) = fire(&repo);
        assert!(actions.is_empty() && problems.is_empty(), "{actions:?}");
        assert_eq!(
            hook_starts(&starts),
            1,
            "a pass found the running hook and started no second"
        );

        // Past the limit the run is stopped, and the window fails.
        let key = crate::command_step::Runs::key("open", "audit-1");
        let pid_file = repo.tracking_dir().join(format!("{key}.pid"));
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
        std::fs::File::options()
            .write(true)
            .open(&pid_file)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        let (actions, problems) = fire(&repo);
        assert!(actions.is_empty(), "{actions:?}");
        assert!(
            problems.iter().any(|line| line.contains("nightly")
                && line.contains("still running after 1m and was stopped")),
            "{problems:?}"
        );
        assert!(skipped(&repo), "the failed window is recorded");
        assert!(read_opening(&repo, Scope::User, "nightly").is_none());
        assert!(repo.queued_ids().is_empty(), "nothing was queued");
    }

    /// A firing whose window is not the current minute is still asked about
    /// on every later pass: a once-a-day job does not match again, so
    /// without the mark its hook would run on unbounded and the window would
    /// never be recorded. The mark lives with the clone's hook runs, so a
    /// workspace's shared record needs no field for it.
    #[test]
    fn a_pending_window_is_asked_again_after_its_minute_has_passed() {
        let (mut repo, _root_guard) = fixture("jobs-open-late");
        let starts = job_with_a_hanging_open_hook(&mut repo);
        let window = settled_now() - SignedDuration::from_mins(30);
        scheduled_job(
            &repo,
            "nightly",
            "default",
            &format!("{} {} * * *", window.minute(), window.hour()),
        );
        std::fs::write(
            repo.routines_dir().join("nightly").join("audit.md"),
            "---\nid: audit\ntitle: audit, done\ngroup: demo\n\
             group_description: nightly audit\n---\n## Goal\n\nDo it.\n",
        )
        .unwrap();
        let window = window.strftime(MINUTE_FMT).to_string();
        write_opening(&repo, Scope::User, "nightly", &window, "audit-1");

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            actions,
            ["job nightly · fired · opening ticket for audit-1"]
        );
        let (actions, _) = fire(&repo);
        assert!(actions.is_empty(), "{actions:?}");
        assert_eq!(hook_starts(&starts), 1);

        let key = crate::command_step::Runs::key("open", "audit-1");
        std::fs::File::options()
            .write(true)
            .open(repo.tracking_dir().join(format!("{key}.pid")))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120))
            .unwrap();
        let (_, problems) = fire(&repo);
        assert!(
            problems.iter().any(|line| line.contains("was stopped")),
            "{problems:?}"
        );
        assert_eq!(
            read_state(&repo)["nightly"].skipped_minute.as_deref(),
            Some(window.as_str()),
            "the failed window is the one that was pending, not the current minute"
        );
        assert!(read_opening(&repo, Scope::User, "nightly").is_none());
    }

    /// An `open` hook a stopped `queue add` left running is ended once it
    /// passes its limit, but not while it is young, and not when a job is
    /// the one waiting on it.
    #[test]
    fn a_stray_open_hook_is_stopped_past_its_limit_but_not_a_jobs() {
        let (mut repo, _root_guard) = fixture("jobs-open-stray");
        job_with_a_hanging_open_hook(&mut repo);
        let runs = crate::command_step::Runs::new(&repo.tracking_dir());
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
        for id in ["stray-1", "young-1", "audit-1"] {
            let key = crate::command_step::Runs::key("open", id);
            runs.start(&key, "sleep 300", &repo.root, &Default::default())
                .unwrap();
            if id != "young-1" {
                std::fs::File::options()
                    .write(true)
                    .open(repo.tracking_dir().join(format!("{key}.pid")))
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
            }
        }
        write_opening(&repo, Scope::User, "nightly", "2000-01-01T00:00", "audit-1");

        let mut problems = Vec::new();
        stop_stray_opens(&repo, &mut problems);

        let state = |id: &str| runs.state(&crate::command_step::Runs::key("open", id));
        assert_eq!(state("stray-1"), crate::command_step::RunState::Fresh);
        assert_eq!(state("young-1"), crate::command_step::RunState::Running);
        assert_eq!(state("audit-1"), crate::command_step::RunState::Running);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].to_string().contains("`stray-1`")
                && problems[0].line().contains(" task=stray-1  ")
                && problems[0].contains("queue add")
        );
        for id in ["young-1", "audit-1"] {
            runs.stop(&crate::command_step::Runs::key("open", id));
        }
    }

    /// A dispatcher killed during a firing leaves the hook running; the next
    /// one adopts it, waits on it and queues the answer, with the hook run
    /// once. Standing in for the killed dispatcher is the first `fire`, whose
    /// run state is dropped the way a restart drops it.
    #[test]
    fn a_restarted_dispatcher_adopts_the_open_hook_and_queues_its_answer() {
        let (mut repo, _root_guard) = fixture("jobs-open-adopted");
        let starts = job_with_a_hanging_open_hook(&mut repo);
        std::fs::write(
            repo.checkout.join(".spoolway/hooks/open.sh"),
            format!(
                "#!/bin/sh\necho started >>'{}'\nsleep 1\necho ticket=T-9 >\"$SPOOLWAY_OUT\"\n",
                starts.display()
            ),
        )
        .unwrap();

        let (actions, _) = fire(&repo);
        assert_eq!(
            actions,
            ["job nightly · fired · opening ticket for audit-1"]
        );
        // A new dispatcher run has a different look record: nothing but the
        // saved opening window says this job is due.
        let mut state = read_state(&repo);
        state.get_mut("nightly").unwrap().checked_by = None;
        write_state(&repo, &state).unwrap();

        let mut queued = false;
        for _ in 0..200 {
            let (actions, problems) = fire(&repo);
            assert!(problems.is_empty(), "{problems:?}");
            if actions.iter().any(|line| line.contains("fired · queued")) {
                queued = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(queued, "the answer was never queued");
        assert_eq!(repo.task("audit-1").unwrap().extra_str("ticket"), "T-9");
        assert_eq!(hook_starts(&starts), 1, "the hook ran once");
        assert!(read_opening(&repo, Scope::User, "nightly").is_none());
    }

    /// Put the main checkout on `experiment/local-only`, one local commit
    /// ahead of `plan/demo`, or on a detached HEAD.
    fn check_out_another_branch(repo: &Repo, detached: bool) {
        let git = |args: &[&str]| crate::repo::run(&repo.checkout, "git", args).unwrap();
        if detached {
            git(&["checkout", "-q", "--detach"]);
        } else {
            git(&["checkout", "-q", "-b", "experiment/local-only"]);
            git(&[
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "local work in progress",
            ]);
        }
    }

    /// A job whose routine task names no `base:` has no base to cut from, so
    /// it does not fire, whatever branch the main checkout has out. The
    /// problem is named with the job once for the due minute, and a second
    /// pass in the same minute stays quiet.
    #[test]
    fn a_job_with_no_base_does_not_fire_from_the_checked_out_branch() {
        let (repo, _root_guard) = fixture("jobs-base-checked-out");
        every_minute_job_without_base(&repo, "nightly", "default");
        check_out_another_branch(&repo, false);

        let (actions, problems) = fire(&repo);
        assert!(
            actions.is_empty(),
            "the job must not fire from the branch the checkout has out: {actions:?}"
        );
        assert!(
            !repo.queued_ids().iter().any(|id| id.starts_with("audit-")),
            "no task was queued"
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("nightly") && problems[0].contains("base"),
            "the problem names the job and the base: {problems:?}"
        );
        assert!(
            skipped(&repo),
            "the due minute is recorded, so later passes in it stay quiet"
        );
    }

    /// On a detached HEAD a job with no base is named once for its due
    /// minute, rather than on every pass, and queues nothing.
    #[test]
    fn a_job_with_no_base_on_a_detached_head_is_named_once_per_due_minute() {
        let (repo, _root_guard) = fixture("jobs-base-detached");
        every_minute_job_without_base(&repo, "nightly", "default");
        check_out_another_branch(&repo, true);

        let (actions, problems) = fire(&repo);
        assert!(actions.is_empty(), "{actions:?}");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("nightly") && problems[0].contains("base"),
            "the problem names the job and the base: {problems:?}"
        );
        assert!(
            skipped(&repo),
            "the due minute is recorded, so later passes in it stay quiet"
        );
        assert!(!repo.queued_ids().iter().any(|id| id.starts_with("audit-")));
    }

    /// A job whose `base` names a branch the repository lacks is a base
    /// problem too: it fails the same way until someone fixes the job, so it
    /// is named once per due minute.
    #[test]
    fn a_job_whose_base_branch_is_missing_is_named_once_per_due_minute() {
        let (repo, _root_guard) = fixture("jobs-base-missing");
        routine_job(
            &repo,
            "nightly",
            "default",
            "* * * * *",
            Some("no/such-branch"),
        );

        let (actions, problems) = fire(&repo);
        assert!(actions.is_empty(), "{actions:?}");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("no/such-branch"), "{problems:?}");
        assert!(skipped(&repo), "the due minute is recorded");
    }

    /// A base git itself refuses, a leading `-` or a name that is no branch
    /// name, fails the same way on every pass, so each is a base problem
    /// that is named once per due minute.
    #[test]
    fn a_job_base_that_is_not_a_branch_name_is_named_once_per_due_minute() {
        for (n, base) in ["-x", "a..b"].into_iter().enumerate() {
            let (repo, _root_guard) = fixture(&format!("jobs-base-refused-{n}"));
            routine_job(&repo, "nightly", "default", "* * * * *", Some(base));

            let (actions, problems) = fire(&repo);
            assert!(actions.is_empty(), "{base}: {actions:?}");
            assert_eq!(problems.len(), 1, "{base}: {problems:?}");
            assert!(problems[0].contains(base), "{base}: {problems:?}");
            assert!(skipped(&repo), "{base}: the due minute is recorded");
        }
    }

    /// When `origin` cannot be asked, the base may well exist there, so the
    /// firing fails without recording the minute and the next pass asks
    /// again. A remote that is not there stands in for offline.
    #[test]
    fn a_base_that_origin_cannot_be_asked_about_is_retried_within_the_minute() {
        let (repo, _root_guard) = fixture("jobs-base-offline");
        crate::repo::run(
            &repo.checkout,
            "git",
            &["remote", "add", "origin", "/nonexistent/spoolway-origin"],
        )
        .unwrap();
        routine_job(
            &repo,
            "nightly",
            "default",
            "* * * * *",
            Some("only/on-origin"),
        );

        for pass in 1..=2 {
            let (actions, problems) = fire(&repo);
            assert!(actions.is_empty(), "pass {pass}: {actions:?}");
            assert_eq!(problems.len(), 1, "pass {pass}: {problems:?}");
            assert!(
                problems[0].contains("could not be asked"),
                "pass {pass}: {problems:?}"
            );
            assert!(!skipped(&repo), "pass {pass}: the minute stays open");
        }
    }

    /// A routine that can never be queued, here a folder with no task in
    /// it, is named once for its due minute and recorded, the way a base
    /// problem is: nothing but an edit lifts it, so repeating it every pass
    /// only buries the dispatcher's own output.
    #[test]
    fn a_routine_that_cannot_be_queued_is_named_once_per_due_minute() {
        let (repo, _root_guard) = fixture("jobs-retry-other");
        every_minute_job(&repo, "nightly", "default");
        std::fs::remove_file(repo.routines_dir().join("nightly").join("audit.md")).unwrap();

        let (actions, problems) = fire(&repo);
        assert!(actions.is_empty(), "{actions:?}");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("holds no tasks"), "{problems:?}");
        assert!(skipped(&repo), "the minute is recorded");

        let (actions, problems) = fire(&repo);
        assert!(actions.is_empty(), "{actions:?}");
        assert!(problems.is_empty(), "second pass: {problems:?}");
    }

    /// A routine whose task names a `gate_at:` step its pipeline lacks is
    /// refused on every firing, so the refusal is recorded for its minute
    /// and `doctor` fails the job before it fires.
    #[test]
    fn a_gate_at_naming_no_step_is_recorded_and_doctor_fails_it() {
        let (repo, _root_guard) = fixture("jobs-gate-at");
        every_minute_job(&repo, "nightly", "default");
        std::fs::write(
            repo.routines_dir().join("nightly").join("audit.md"),
            "---\nid: audit\ntitle: audit, done\ngroup: demo\ngate_at: nosuchstep\n---\n\
             ## Goal\n\nDo it.\n",
        )
        .unwrap();

        let (_, problems) = fire(&repo);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("nosuchstep"), "{problems:?}");
        let (_, problems) = fire(&repo);
        assert!(problems.is_empty(), "second pass: {problems:?}");
    }

    /// A routine task that names its own `base:` is cut from it, whatever
    /// branch the main checkout has out.
    #[test]
    fn a_routine_task_with_its_own_base_is_cut_from_it_not_from_the_checkout() {
        let (repo, _root_guard) = fixture("jobs-base-own");
        every_minute_job_without_base(&repo, "nightly", "default");
        let audit = repo.routines_dir().join("nightly").join("audit.md");
        std::fs::write(
            &audit,
            "---\nid: audit\ntitle: audit, done\ngroup: demo\nbase: plan/demo\n---\n## Goal\n\nDo it.\n",
        )
        .unwrap();
        check_out_another_branch(&repo, false);

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            actions.iter().any(|line| line.contains("fired")),
            "{actions:?}"
        );
        let minted: Vec<String> = repo
            .queued_ids()
            .into_iter()
            .filter(|id| id.starts_with("audit-"))
            .collect();
        assert_eq!(minted.len(), 1, "{minted:?}");
        assert_eq!(
            repo.task(&minted[0]).unwrap().front.base.as_deref(),
            Some("plan/demo")
        );
    }

    /// A job's own `base` is what its tasks are cut from, whatever branch the
    /// main checkout has out.
    #[test]
    fn a_job_with_a_base_cuts_its_tasks_from_it_not_from_the_checkout() {
        let (repo, _root_guard) = fixture("jobs-base-key");
        every_minute_job(&repo, "nightly", "default");
        check_out_another_branch(&repo, false);

        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            actions.iter().any(|line| line.contains("fired")),
            "{actions:?}"
        );
        let minted: Vec<String> = repo
            .queued_ids()
            .into_iter()
            .filter(|id| id.starts_with("audit-"))
            .collect();
        assert_eq!(
            repo.task(&minted[0]).unwrap().front.base.as_deref(),
            Some("plan/demo")
        );
    }

    /// The problem for a job with no base names the job's own `base` key,
    /// not `--base`, which a job cannot pass.
    #[test]
    fn the_no_base_problem_names_the_jobs_own_key() {
        let (repo, _root_guard) = fixture("jobs-base-advice");
        every_minute_job_without_base(&repo, "nightly", "default");

        let (_, problems) = fire(&repo);
        assert!(
            problems[0].contains("`base`") && !problems[0].contains("--base"),
            "{problems:?}"
        );
    }

    /// `load` carries each job's unknown keys, so `jobs list` and `doctor`
    /// can name them; a job with only known keys carries none.
    #[test]
    fn load_reports_unknown_keys_per_job() {
        let (repo, _root_guard) = fixture("jobs-unknown-key-load");
        write_user_store(
            &repo,
            "[jobs.a]\nschedule = \"* * * * *\"\npipeline = \"default\"\nroutine = \"r\"\nEnabled = false\n\n\
             [jobs.b]\nschedule = \"* * * * *\"\npipeline = \"default\"\nroutine = \"r\"\n",
        );
        let jobs = load(&repo).unwrap();
        assert_eq!(jobs[0].unknown_keys, vec!["Enabled".to_string()]);
        let note = jobs[0].unknown_keys_note().unwrap();
        assert!(note.contains("`a`") && note.contains("`Enabled`"), "{note}");
        assert!(jobs[1].unknown_keys_note().is_none());
    }

    /// With the record file unwritable, a job still fires once per window:
    /// the dispatcher keeps what it could not save, and names the failure on
    /// every pass. A directory standing where the file belongs stands in for
    /// any unwritable one.
    #[test]
    fn an_unwritable_state_file_fires_the_job_once_and_names_the_problem_every_pass() {
        let (repo, _root_guard) = fixture("jobs-unwritable");
        every_minute_job(&repo, "nightly", "default");
        std::fs::create_dir_all(repo.jobs_state_file()).unwrap();

        let mut fired = 0;
        for pass in 1..=3 {
            let (actions, problems) = fire(&repo);
            fired += actions.iter().filter(|a| a.contains("fired")).count();
            assert!(
                problems.iter().any(|p| p.contains("could not write")),
                "pass {pass}: {problems:?}"
            );
        }
        assert_eq!(fired, 1, "one firing, not one per pass");
    }

    /// A `jobs.toml` that stops parsing keeps the dispatcher up and is named
    /// on every pass; the job fires again once the file parses.
    #[test]
    fn a_store_that_stops_parsing_keeps_the_dispatcher_up_and_is_named_every_pass() {
        let (repo, _root_guard) = fixture("jobs-broken-store");
        every_minute_job(&repo, "nightly", "default");
        let good = std::fs::read_to_string(repo.user_jobs_file()).unwrap();
        assert!(keeps_dispatcher_up(&repo));

        std::fs::write(repo.user_jobs_file(), "[jobs.nightly\nschedule = ").unwrap();
        assert!(keeps_dispatcher_up(&repo), "a broken store is not no jobs");
        for pass in 1..=2 {
            let (actions, problems) = fire(&repo);
            assert!(actions.is_empty(), "pass {pass}: {actions:?}");
            assert_eq!(problems.len(), 1, "pass {pass}: {problems:?}");
            assert!(problems[0].contains("parsing job store"), "{problems:?}");
        }

        std::fs::write(repo.user_jobs_file(), good).unwrap();
        let (actions, problems) = fire(&repo);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(actions.iter().any(|a| a.contains("fired")), "{actions:?}");
    }

    /// No store and nothing enabled is still no reason to stay up.
    #[test]
    fn no_enabled_job_does_not_keep_the_dispatcher_up() {
        let (repo, _root_guard) = fixture("jobs-none-enabled");
        assert!(!keeps_dispatcher_up(&repo));
        write_user_store(
            &repo,
            "[jobs.off]\nschedule = \"* * * * *\"\npipeline = \"default\"\nroutine = \"r\"\n\
             enabled = false\n",
        );
        assert!(!keeps_dispatcher_up(&repo));
    }

    /// Two clones of one home-mode workspace, each with its own queue and
    /// home, sharing the workspace's project job store. The workspace and its
    /// scratch home live as long as the returned guards.
    fn two_clones(name: &str) -> (Repo, Repo, [crate::scratch::ScratchRoot; 3]) {
        let (first, first_guard) = fixture(&format!("{name}-a"));
        let (second, second_guard) = fixture(&format!("{name}-b"));
        let home = crate::scratch::root(&format!("jobs-ws-home-{name}"));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let home_dir = std::path::PathBuf::from(&*home).canonical().unwrap();
        crate::platform::test_home::pin(&home_dir);
        let workspace = home_dir.join(".spoolway").join("shared-ws");
        std::fs::create_dir_all(workspace.join("config")).unwrap();
        std::fs::write(workspace.join("config").join("config.toml"), "").unwrap();
        let mut clones = Vec::new();
        let mut repos = Vec::new();
        for (repo, dispatcher) in [(first, "a"), (second, "b")] {
            let canon = repo.root.canonical().unwrap();
            clones.push(format!(
                "{{ root = {canon:?}, dispatcher = {dispatcher:?} }}"
            ));
            repos.push(Repo {
                root: canon.clone(),
                checkout: canon,
                home: workspace.join("dispatchers").join(dispatcher),
                ..repo
            });
        }
        std::fs::write(
            workspace.join("project.toml"),
            format!("id = \"shared\"\nclones = [{}]\n", clones.join(", ")),
        )
        .unwrap();
        let second = repos.pop().unwrap();
        let first = repos.pop().unwrap();
        (first, second, [first_guard, second_guard, home])
    }

    /// A project job in the shared store, due every minute.
    fn shared_job(repo: &Repo) {
        let dir = repo.routines_dir().join("nightly");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("audit.md"),
            "---\nid: audit\ntitle: audit, done\ngroup: demo\n---\n## Goal\n\nDo it.\n",
        )
        .unwrap();
        write_project_store(
            repo,
            "[jobs.nightly]\nschedule = \"* * * * *\"\npipeline = \"default\"\n\
             routine = \"nightly\"\nbase = \"plan/demo\"\n",
        );
    }

    /// A project job fires once per window across a workspace's clones, and
    /// the next window skips while the copy is still queued in the other
    /// clone.
    #[test]
    fn a_project_job_fires_once_across_the_clones_of_a_workspace() {
        let (first, second, _guards) = two_clones("jobs-ws-once");
        shared_job(&first);
        // Both passes inside one minute, or the second would be a new window.
        settled_now();

        let (actions, problems) = fire(&first);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(actions.len(), 1, "{actions:?}");
        let (actions, problems) = fire(&second);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            actions.is_empty(),
            "the other clone fires nothing: {actions:?}"
        );

        let shared = first.project_jobs_state_file();
        assert!(shared.is_file(), "one record in the workspace");
        assert!(!first.jobs_state_file().exists(), "none per clone");
        let mut state: State =
            serde_json::from_str(&std::fs::read_to_string(&shared).unwrap()).unwrap();
        assert_eq!(state["nightly"].clone.as_deref(), Some("a"));
        assert!(
            state["nightly"].checked_by.is_none() && state["nightly"].checked_minute.is_none(),
            "a look belongs to a dispatcher run, not to the shared record"
        );

        // The next window: the record's last firing is an earlier minute.
        state.get_mut("nightly").unwrap().fired_minute = Some("2000-01-01T00:00".into());
        std::fs::write(&shared, serde_json::to_string(&state).unwrap()).unwrap();
        settled_now();
        let (actions, _) = fire(&second);
        assert_eq!(actions.len(), 1, "{actions:?}");
        assert!(actions[0].contains("skipped"), "{actions:?}");
        assert!(
            second.queued_ids().is_empty(),
            "nothing queued in the other clone"
        );
    }

    /// How many times the hook writing `starts` has started, once it has
    /// started at all. The hook runs beside the pass, so the pass that
    /// started it can return before its first line is written; on a loaded
    /// machine reading the file straight away finds nothing there.
    fn hook_starts(starts: &Path) -> usize {
        let began = std::time::Instant::now();
        while !starts.exists() && began.elapsed() < std::time::Duration::from_secs(20) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::fs::read_to_string(starts).unwrap().lines().count()
    }

    /// Gives each clone of a workspace an `open` hook that appends to
    /// `hook-starts`, waits for a `hook-release` file, and then names a
    /// ticket. Returns both paths. The wait is bounded at ten seconds, so a
    /// test that fails before it releases the hook does not leave one
    /// running; a wait for the file, not a sleep, so a loaded machine cannot
    /// let the hook answer before the test has looked at it running.
    fn slow_open_hook_in_each_clone(clones: &mut [&mut Repo]) -> (PathBuf, PathBuf) {
        let starts = clones[0].root.join("hook-starts");
        let release = clones[0].root.join("hook-release");
        for repo in clones.iter_mut() {
            // The hooks folder is where the workspace looks for them, and
            // creating `.spoolway` in the checkout moves that setup.
            let dir = crate::tracking::hooks_dir_in(&repo.checkout);
            std::fs::create_dir_all(&dir).unwrap();
            let script = dir.join("open.sh");
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\necho started >>'{}'\ni=0\n\
                     while [ ! -f '{}' ] && [ $i -lt 200 ]; do sleep 0.05; i=$((i+1)); done\n\
                     echo ticket=T-1 >\"$SPOOLWAY_OUT\"\n",
                    starts.display(),
                    release.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
            repo.config.issue_tracking.hook = "open.sh".to_string();
        }
        std::fs::write(
            clones[0].routines_dir().join("nightly").join("audit.md"),
            "---\nid: audit\ntitle: audit, done\ngroup: demo\n\
             group_description: nightly audit\n---\n## Goal\n\nDo it.\n",
        )
        .unwrap();
        (starts, release)
    }

    /// While one clone's firing waits on its `open` hook, no other clone
    /// fires the same job: the hook runs in the first clone's own tracking
    /// directory, which the second never reads, so the second would start a
    /// hook of its own and a second ticket would open. Once the first clone
    /// has read the answer and queued the task, the second still has nothing
    /// to fire for that window.
    #[test]
    fn a_clone_does_not_fire_while_another_waits_on_its_open_hook() {
        let (mut first, mut second, _guards) = two_clones("jobs-ws-opening");
        shared_job(&first);
        let (starts, release) = slow_open_hook_in_each_clone(&mut [&mut first, &mut second]);
        settled_now();

        let (actions, problems) = fire(&first);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            actions,
            ["job nightly · fired · opening ticket for audit-1"]
        );
        let record: State = serde_json::from_str(
            &std::fs::read_to_string(first.project_jobs_state_file()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            record["nightly"]
                .opening
                .as_ref()
                .map(|held| held.clone.as_deref()),
            Some(Some("a")),
            "the shared record names the clone that waits"
        );

        let (actions, problems) = fire(&second);
        assert!(
            actions.is_empty() && problems.is_empty(),
            "{actions:?} {problems:?}"
        );
        assert_eq!(hook_starts(&starts), 1, "one hook for the window");

        // Every pass that finds the hook still running renews the claim, so
        // an old one is not read as a dispatcher that stopped asking. The
        // claim is made old by hand, and the first clone asks again until it
        // has seen the claim renewed. Only then is the hook released, and the
        // first clone, and only it, queues the task.
        let shared = first.project_jobs_state_file();
        let mut state: State =
            serde_json::from_str(&std::fs::read_to_string(&shared).unwrap()).unwrap();
        state
            .get_mut("nightly")
            .unwrap()
            .opening
            .as_mut()
            .unwrap()
            .at -= OPENING_HELD_SECS;
        std::fs::write(&shared, serde_json::to_string(&state).unwrap()).unwrap();
        let mut renewed = false;
        let mut queued = false;
        for _ in 0..200 {
            let (actions, problems) = fire(&first);
            assert!(problems.is_empty(), "{problems:?}");
            if actions == ["job nightly · fired · queued audit-1"] {
                queued = true;
                break;
            }
            assert!(actions.is_empty(), "{actions:?}");
            let state: State =
                serde_json::from_str(&std::fs::read_to_string(&shared).unwrap()).unwrap();
            let held = state["nightly"].opening.as_ref().unwrap();
            renewed |= Timestamp::now().as_second() - held.at < 30;
            if renewed {
                std::fs::write(&release, "").unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(queued, "the answer was never queued");
        assert!(
            renewed,
            "a pass that found the hook running renewed the claim"
        );
        let (actions, _) = fire(&second);
        assert!(actions.is_empty(), "{actions:?}");
        let record: State = serde_json::from_str(
            &std::fs::read_to_string(first.project_jobs_state_file()).unwrap(),
        )
        .unwrap();
        assert!(
            record["nightly"].opening.is_none(),
            "a settled firing ends the claim"
        );
        assert_eq!(hook_starts(&starts), 1, "still one hook");
    }

    /// A claim left by a clone whose dispatcher is gone does not keep the
    /// job from firing in the others for ever.
    #[test]
    fn a_claim_older_than_the_hook_limit_does_not_hold_other_clones_off() {
        let (mut first, mut second, _guards) = two_clones("jobs-ws-stale-opening");
        shared_job(&first);
        let (starts, release) = slow_open_hook_in_each_clone(&mut [&mut first, &mut second]);
        settled_now();
        let shared = first.project_jobs_state_file();
        let mut state = State::new();
        state.insert(
            "nightly".to_string(),
            FireRecord {
                opening: Some(Opening {
                    clone: Some("a".to_string()),
                    at: Timestamp::now().as_second() - OPENING_HELD_SECS - 5,
                }),
                ..Default::default()
            },
        );
        std::fs::write(&shared, serde_json::to_string(&state).unwrap()).unwrap();

        let (actions, problems) = fire(&second);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            actions,
            ["job nightly · fired · opening ticket for audit-1"]
        );
        assert_eq!(hook_starts(&starts), 1);
        std::fs::write(&release, "").unwrap();
    }

    /// A clone that finds the shared record's lock held by a live process
    /// leaves the project job alone for the pass, without a problem line: the
    /// holder is mid-firing, and two clones firing at once is what the one
    /// shared record is there to prevent.
    #[test]
    fn a_clone_does_not_fire_while_another_holds_the_shared_record() {
        let (first, second, _guards) = two_clones("jobs-ws-lock");
        shared_job(&first);
        settled_now();
        let mut lock = first
            .project_jobs_state_file()
            .file_name()
            .unwrap()
            .to_os_string();
        lock.push(".lock");
        let lock_path = first.project_jobs_state_file().with_file_name(lock);
        // A lock named for a live process that is not this one: the parent.
        let parent = std::os::unix::process::parent_id();
        let started = crate::lock::started_at(parent).unwrap_or_default();
        std::fs::write(&lock_path, format!("{parent}\n{started}\n")).unwrap();

        let (actions, problems) = fire(&second);
        assert!(
            actions.is_empty() && problems.is_empty(),
            "{actions:?} {problems:?}"
        );
        assert!(second.queued_ids().is_empty());

        std::fs::remove_file(&lock_path).unwrap();
        let (actions, _) = fire(&second);
        assert_eq!(actions.len(), 1, "{actions:?}");
    }

    /// The first shared record is seeded from the clone that fired last, so
    /// a workspace upgraded to it does not fire the window a clone already
    /// did. A clone that only looked more recently does not win, and a user
    /// job of the same name in a clone's file is not taken.
    #[test]
    fn the_shared_record_is_seeded_from_the_clone_that_fired_last() {
        let (first, second, _guards) = two_clones("jobs-ws-seed");
        shared_job(&first);
        let now = settled_now();
        let minute = now.strftime(MINUTE_FMT).to_string();
        let earlier = (now - SignedDuration::from_mins(30))
            .strftime(MINUTE_FMT)
            .to_string();
        // Clone `b` fired this minute; clone `a`, which sorts first, fired
        // long ago but looked this minute.
        let clone_file = |repo: &Repo, record: FireRecord| {
            let path = repo.jobs_state_file();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            super::write_state(&path, &State::from([("nightly".to_string(), record)])).unwrap();
        };
        clone_file(
            &second,
            FireRecord {
                fired_minute: Some(minute),
                ..Default::default()
            },
        );
        clone_file(
            &first,
            FireRecord {
                fired_minute: Some(earlier),
                checked_minute: Some(now.strftime(MINUTE_FMT).to_string()),
                ..Default::default()
            },
        );

        let (actions, problems) = fire(&second);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(actions.is_empty(), "already fired by a clone: {actions:?}");
        let shared: State = serde_json::from_str(
            &std::fs::read_to_string(first.project_jobs_state_file()).unwrap(),
        )
        .unwrap();
        assert_eq!(shared["nightly"].clone.as_deref(), Some("b"));
    }

    /// Only the project jobs' records are taken into the shared file: a
    /// clone's own file also holds its user jobs', which are no business of
    /// the workspace.
    #[test]
    fn the_shared_record_takes_only_project_job_names_from_a_clone_file() {
        let (first, second, _guards) = two_clones("jobs-ws-seed-names");
        shared_job(&first);
        let now = settled_now();
        let path = first.jobs_state_file();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let fired = FireRecord {
            fired_minute: Some(now.strftime(MINUTE_FMT).to_string()),
            ..Default::default()
        };
        super::write_state(&path, &State::from([("userjob".to_string(), fired)])).unwrap();

        let (actions, problems) = fire(&second);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(actions.len(), 1, "nightly was never fired: {actions:?}");
        let shared: State = serde_json::from_str(
            &std::fs::read_to_string(first.project_jobs_state_file()).unwrap(),
        )
        .unwrap();
        assert!(!shared.contains_key("userjob"), "{:?}", shared.keys());
    }
}
