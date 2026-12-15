//! Publish this host's ledger as one CSV file, and its finished task files beside
//! it, into a folder a team shares.
//!
//! The ledger (`usage.jsonl`) lives on the host that wrote it, and no line says
//! who that was. A team that wants its spend, pass rate and time side by side
//! has no way to read them together. This module turns the whole ledger into
//! one CSV per host and repo, at a path no other host writes, so any number of hosts
//! can publish into the same folder with no merging and no locking between
//! them. Whoever reads the folder needs no spoolway.
//!
//! The CSV is made from the ledger alone. The columns are `person`, `host`
//! and `project`, then every key any ledger line holds, with a nested object
//! such as `tokens` spread over `tokens_input`, `tokens_output` and so on. A
//! line that lacks a key leaves that cell empty.
//!
//! Beside the CSV, every finished task file in the project's `archive/` is
//! copied as written into `<repo>/tasks/`, so the Status Log, the review
//! findings and the Blocker the lanes wrote reach the team after a local sweep
//! has deleted them. Those files hold lane text and absolute paths. The copy
//! only grows: a task the sweep deleted here stays in the share. A file is
//! written only when the shared copy is missing or differs, so a publish with
//! nothing new touches no task file and, in a git clone, makes no commit.
//! When a later task reuses an id whose old copy is shared, the old copy is
//! renamed `<id>.<YYYY-MM-DD>.md` first, so both records stay.
//!
//! The project's problem log is copied beside the task folder as
//! `<repo>/problems.log`. A line it does not hold yet is added in the local
//! order, and a line the local trim has dropped stays until it is older than
//! `[shared] retention_days`, which is longer than the local window by
//! default. Each publish drops the older lines from this host's copy and never
//! copies an older local one back, so the shared file stops growing at that
//! window. A publish with nothing to add or drop writes nothing, and a
//! project with no problem log makes no shared one.
//!
//! The file is `<dir>/<person>/<hostname>-<id>/<repo>.csv`. `<id>` is a short
//! prefix of the machine id, so two hosts cloned from one image still get a
//! folder each, and `<repo>` is the `origin` URL folded into a file name, so
//! every clone of a repo names it the same way.
//!
//! Nothing in that path names the checkout, so two checkouts of one repository
//! on one host would write the same files and each replace the other's rows.
//! The host notes which checkout wrote each path, and a second one is refused
//! before it writes anything — see [`claim`].
//!
//! When the shared folder is itself a git clone, the publish also commits its own
//! CSV and `<repo>/` folder, pulls with rebase and pushes. Each host writes only
//! its own paths, so the pulls of different hosts never meet in one file.
//!
//! A running dispatcher publishes on a timer, with nobody watching its
//! output, so a failure there would leave the team reading old numbers
//! unseen. [`publish_recorded`] therefore keeps a small [`Record`] in the
//! project home: when the last publish worked, and what went wrong in the last
//! one that did not. `spoolway publish` writes the same record, and
//! `spoolway doctor` reads it through [`notes`].
//!
//! The timer and the eval tab's `[p]` both publish on a thread of their own,
//! so a slow share stops neither. Both start it through [`spawn`], which
//! keeps every such thread where the process can wait for it before it
//! exits — see [`wait_all`].

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::fmt::csv_field;
use crate::lock::PublishLock;
use crate::platform::home_dir;
use crate::repo::Repo;

/// The columns that come first, before any ledger key.
const LEADING: [&str; 3] = ["person", "host", "project"];

/// Ledger columns that are placed in this order when a ledger has them, so the
/// file reads like the ledger's own lines. Every other key follows, in the
/// order the ledger first shows it, so a key spoolway adds later is a new
/// column at the end rather than one that shifts the rest.
const PREFERRED: [&str; 29] = [
    "ts",
    "task",
    "plan",
    "step",
    "pipeline",
    "version",
    "pipeline_version",
    "agent",
    "kind",
    "model",
    "session",
    "round",
    "run",
    "outcome",
    "commit",
    "dir",
    "turns",
    "ctx_peak",
    "wall_s",
    "tokens_input",
    "tokens_output",
    "tokens_cache_read",
    "tokens_cache_write_5m",
    "tokens_cache_write_1h",
    "tokens_reasoning",
    "cost_usd",
    "reported_usd",
    "blocked",
    "complexity",
];

/// How many characters of the machine id name a host in its folder. Four is what
/// keeps the folder name readable, and a collision needs two hosts of one
/// person with one hostname to share them as well.
const ID_LEN: usize = 4;

/// What [`publish`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Sharing is off, for the reason given. Nothing was written.
    Off(String),
    /// The file now at `path` holds `rows` ledger lines, and `tasks` says what
    /// the task folder beside it holds. `pushed` names the remote it was
    /// pushed to, when the shared folder is a git checkout. `problems` is
    /// `None` when the project has no problem log.
    Wrote {
        path: PathBuf,
        rows: usize,
        tasks: Tasks,
        problems: Option<Problems>,
        pushed: Option<String>,
    },
}

/// The task folder a publish copies finished task files into.
#[derive(Debug, PartialEq, Eq)]
pub struct Tasks {
    /// `<repo>/tasks/` beside the CSV.
    pub dir: PathBuf,
    /// How many task files the folder holds, from every earlier publish too.
    pub held: usize,
    /// How many of them this publish put there for the first time.
    pub added: usize,
}

/// The problem log a publish copies beside the task folder.
#[derive(Debug, PartialEq, Eq)]
pub struct Problems {
    /// `<repo>/problems.log`.
    pub path: PathBuf,
    /// How many lines the shared log holds, from every earlier publish too.
    pub held: usize,
    /// How many of them this publish added.
    pub added: usize,
    /// How many lines this publish dropped for being older than `days`.
    pub dropped: usize,
    /// `[shared] retention_days` as this publish read it; `0` keeps every
    /// line.
    pub days: u64,
}

/// Why this project publishes nothing, or `None` when sharing is on.
///
/// The one place that decides it: [`publish_recorded`], the dispatcher's timer
/// and doctor all ask here, so a rule added for one cannot be missed by the
/// others.
fn off_reason(repo: &Repo) -> Option<String> {
    let shared = &repo.config.shared;
    if !shared.enabled {
        return Some("`enabled = false` under [shared] stops this host publishing".to_string());
    }
    if shared.dir.trim().is_empty() {
        return Some(
            "[shared] `dir` is not set. Name the shared folder with \
             `spoolway config set shared.dir <folder>`"
                .to_string(),
        );
    }
    None
}

/// Publish this project's ledger and finished task files. The caller has checked [`off_reason`] and
/// holds the host's publish lock.
fn publish(repo: &Repo) -> Result<Outcome> {
    let shared = &repo.config.shared;
    let home = home_dir().context(
        "no home directory: $HOME is unset or empty. Set HOME to your home directory and run \
         `spoolway publish` again",
    )?;
    let dir = expand_dir(&shared.dir, &home)?;

    let Some(origin) = origin(repo) else {
        bail!("{}", no_origin_message(repo, false));
    };
    let (project, repo_name) = remote_names(&origin);

    let person = match shared.person.trim() {
        "" => repo
            .git(&["config", "user.name"])
            .unwrap_or_default()
            .trim()
            .to_string(),
        named => named.to_string(),
    };
    if person.is_empty() {
        bail!(
            "cannot tell who is publishing: `shared.person` is blank and `git config \
             user.name` has no answer. Set one with `spoolway config override --set \
             shared.person=<name>`, or `git config --global user.name <name>`"
        );
    }
    // `host_name` is inside the publish lock taken by `publish_recorded`: a
    // machine without `/etc/machine-id` makes its fallback id there, and two
    // first publishes at once would each make a different one and leave the
    // CSV under two folders.
    let host = host_name(&home);

    let repo_name = path_safe(&repo_name)?;
    let person_dir = path_safe(&person)?;
    let host_dir = dir.join(&person_dir).join(&host);
    let path = host_dir.join(format!("{repo_name}.csv"));
    let repo_dir = host_dir.join(&repo_name);
    // The CSV by its real path: a symlink, a `..` or a second mount of one
    // folder would otherwise be two paths for one CSV, and the second checkout
    // would pass the check and replace the first one's rows.
    let key = real_path(&path);

    // Before the first write: a refused publish must leave the share, and in a
    // git clone the history, exactly as it found them.
    let noted = claim(repo, &key, &path, &repo_dir, &repo_name, &home)?;

    let ledger = read_ledger(&repo.usage_file())?;
    let (csv, rows) = render(&person, &host, &project, &ledger);
    write_file(&path, &csv, &dir)?;
    // Only now that the CSV is in the share. A publish that failed on an
    // unmounted share must not take a path from the checkout that holds it:
    // the path looks free until the share is back.
    if let Some(claims) = noted {
        write_claims(&home, &claims)?;
    }
    let tasks = copy_tasks(&repo.archive_dir(), &repo_dir.join("tasks"), &dir)?;
    let problems = copy_problems(
        &crate::problem_log::path(repo),
        &repo_dir.join("problems.log"),
        &dir,
        shared.retention_days,
    )?;
    // Still under the lock: a second publish on this host must not commit
    // between the first one's write and its push.
    let pushed = share_by_git(&dir, &[&path, &repo_dir])?;
    Ok(Outcome::Wrote {
        path,
        rows,
        tasks,
        problems,
        pushed,
    })
}

/// The file in the host's `~/.spoolway` that notes which checkout publishes to
/// each shared CSV path.
const CLAIMS_FILE: &str = "shared-claims.json";

/// Who publishes to one shared CSV path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Claim {
    /// The writer's project home, which is what tells two checkouts apart.
    home: PathBuf,
    /// The writer's checkout, so a refusal can name where the other one is.
    checkout: PathBuf,
}

/// The claims on this host, by the CSV path each one is for.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Claims {
    claims: std::collections::BTreeMap<PathBuf, Claim>,
}

/// A second checkout of one repository tried to publish to a path another
/// one writes. A type of its own, so that [`failure_of`] can keep its cause and
/// its fix apart, and `main` can print it with the `error:` prefix.
#[derive(Debug)]
pub struct SecondCheckout {
    /// The checkout that already publishes there.
    other: PathBuf,
    /// The repository, as the file name spells it.
    repo_name: String,
    csv: PathBuf,
    repo_dir: PathBuf,
}

impl SecondCheckout {
    fn cause(&self) -> String {
        format!(
            "{} already publishes {} from this host, and two checkouts of one repository on one \
             host are not supported. Nothing was written",
            self.other.display(),
            self.repo_name
        )
    }

    /// How to free the path, ending as every fix does, so the eval tab can
    /// swap the ending for its key.
    fn fix(&self) -> String {
        format!(
            "Turn sharing off here with `spoolway config override --set shared.enabled=false`, \
             or move {} and {}/ out of the share, {RUN_AGAIN}",
            self.csv.display(),
            self.repo_dir.display()
        )
    }
}

impl std::fmt::Display for SecondCheckout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}. {}", self.cause(), self.fix())
    }
}

impl std::error::Error for SecondCheckout {}

/// Decide whether this checkout may write the shared `csv`, which is noted
/// under `key`, its real path. The answer is
/// the claims to write once it has, or `None` when the note already names it.
///
/// Two checkouts of one repository on one host name the same CSV and the same
/// `<repo>/` folder, and each publish rewrites the CSV whole from its own
/// ledger, so each would replace the other's rows. The host therefore keeps
/// `~/.spoolway/shared-claims.json`, with the project home and checkout that
/// wrote each CSV path, so two spellings of one share folder are one path.
/// Another project home is refused while the CSV or the
/// folder is still in the share.
///
/// A path with no note goes to whoever publishes first, which is every share
/// published before the file existed. A path whose CSV and folder are both gone
/// goes to whoever publishes next, so moving the files out is how a person
/// hands the path over. A note changes otherwise only to follow its own
/// project home to a moved checkout, so a checkout that turns sharing off,
/// points `shared.dir` elsewhere or is deleted keeps its path.
///
/// The caller holds the host's publish lock, which is what makes the read and
/// the write one step: two publishes cannot each find a path free.
fn claim(
    repo: &Repo,
    key: &Path,
    csv: &Path,
    repo_dir: &Path,
    repo_name: &str,
    home: &Path,
) -> Result<Option<Claims>> {
    let file = claims_file(home);
    let mut claims = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str::<Claims>(&text).map_err(|err| err.to_string()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Claims::default()),
        Err(err) => Err(err.to_string()),
    }
    .map_err(|why| {
        // A publish that skipped the check could overwrite another
        // checkout's rows, so it stops instead.
        anyhow::anyhow!(
            "{} cannot be read ({why}), so it is not known which checkout publishes to the \
             shared folder. Delete it, and the next publish notes this checkout as the writer \
             of its path",
            file.display()
        )
    })?;
    let mine = Claim {
        home: repo.home().to_path_buf(),
        checkout: repo.root.clone(),
    };
    match claims.claims.get(key) {
        Some(held) if *held == mine => return Ok(None),
        Some(held) if held.home != mine.home && (csv.exists() || repo_dir.exists()) => {
            return Err(SecondCheckout {
                other: held.checkout.clone(),
                repo_name: repo_name.to_string(),
                csv: csv.to_path_buf(),
                repo_dir: repo_dir.to_path_buf(),
            }
            .into());
        }
        _ => {}
    }
    claims.claims.insert(key.to_path_buf(), mine);
    Ok(Some(claims))
}

/// `path` with every link in it followed. The part that is not there yet, such
/// as a share folder the first publish is about to make, is kept as spelled
/// and joined to the real path of its deepest folder that is. The answer is
/// then the same before and after the folder is made, which a note taken
/// before the write and looked up after it needs.
fn real_path(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    while let Some(parent) = at.parent() {
        if let Ok(real) = at.canonicalize() {
            return rest.iter().rev().fold(real, |real, name| real.join(name));
        }
        match at.file_name() {
            Some(name) => rest.push(name),
            None => break,
        }
        at = parent;
    }
    path.to_path_buf()
}

/// Where the host keeps its claims.
fn claims_file(home: &Path) -> PathBuf {
    home.join(".spoolway").join(CLAIMS_FILE)
}

/// Put `claims` in the host's claims file, whole or not at all.
fn write_claims(home: &Path, claims: &Claims) -> Result<()> {
    let file = claims_file(home);
    let text = serde_json::to_string_pretty(claims).context("writing the shared claims")?;
    crate::task::write_atomic(&file, text + "\n")
        .with_context(|| format!("writing {}", file.display()))
}

/// Copy every `<id>.md` in `archive` into `dest`, byte for byte, and say what
/// `dest` holds after.
///
/// A file is written only when `dest` lacks it or holds other bytes, so a
/// publish with nothing new writes nothing, which on a slow mount saves the
/// time and in a git clone saves a commit every hour. Nothing is ever removed
/// from `dest`: the local archive sweep frees this host, and the team keeps the
/// record. A copy of an older task that a new task's id reuses is renamed
/// beside it, not removed. Only `.md` files are taken, which leaves
/// `index.jsonl` behind.
///
/// The sweep may delete a file between the listing and the read, so one that
/// is gone is skipped. Any other read error names the file and fails the
/// publish. `dest` is made with the first file, so a project with no finished
/// task leaves no empty folder for git to ignore.
fn copy_tasks(archive: &Path, dest: &Path, shared: &Path) -> Result<Tasks> {
    let mut added = 0;
    // A crash between a task file's write and its rename leaves `<id>.md.tmp`
    // here, and in a git clone `git add` of this folder would send it to the
    // team. The publish lock means no other publish on this host is writing one.
    // A removal that fails is an error, since the half file would be pushed.
    for stale in std::fs::read_dir(dest).into_iter().flatten().flatten() {
        if stale.path().to_string_lossy().ends_with(".md.tmp") {
            match std::fs::remove_file(stale.path()) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("removing {}", stale.path().display()))
                        .context(NotWritable(shared.to_path_buf()));
                }
            }
        }
    }
    let listed = match std::fs::read_dir(archive) {
        Ok(listed) => listed.collect::<Vec<_>>(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err).with_context(|| unreadable_task(archive)),
    };
    for entry in listed {
        let entry = entry.with_context(|| unreadable_task(archive))?;
        let from = entry.path();
        if from.extension().is_none_or(|ext| ext != "md") {
            continue;
        }
        let bytes = match std::fs::read(&from) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            // A name that is not a file, such as a folder called `x.md`.
            Err(_) if from.is_dir() => continue,
            Err(err) => return Err(err).with_context(|| unreadable_task(&from)),
        };
        let to = dest.join(entry.file_name());
        // The shared copy is read once, whole, since its `run:` decides
        // whether it is an older task that the local file's id has come back
        // to, and the same bytes then decide whether it needs writing. Only a
        // missing copy is new: one that exists but cannot be read is replaced
        // and still counts as held.
        let held = std::fs::read(&to);
        let mut missing = matches!(&held, Err(err) if err.kind() == std::io::ErrorKind::NotFound);
        match &held {
            Ok(held) if is_reused_id(held, &bytes) => {
                keep_older_copy(&to, held, shared)?;
                // The plain name is free now, so the local file is new there.
                missing = true;
            }
            Ok(held) if *held == bytes => continue,
            _ => {}
        }
        if missing {
            added += 1;
        }
        write_file(&to, &bytes, shared)?;
    }
    let held = match std::fs::read_dir(dest) {
        Ok(listed) => listed
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "md"))
            .count(),
        Err(_) => 0,
    };
    Ok(Tasks {
        dir: dest.to_path_buf(),
        held,
        added,
    })
}

/// Add every entry of the problem log at `local` that the shared log at `dest`
/// does not hold to the end of `dest`, drop each entry of `dest` older than
/// `days`, and say how many lines `dest` holds after, how many this added and
/// how many it dropped. `None` when there is no local log, since there is
/// nothing to add and no shared log is made for it.
///
/// An entry is new when `dest` lacks that exact text, so two entries with one
/// time are both taken and a clock that moved back loses none. `dest` is never
/// rebuilt from `local`: the local trim drops old lines, and the team keeps
/// them until they are older than `days`. A local entry older than `days` is
/// never added, or the next publish after a trim would copy it straight back.
/// `0` days keeps every line. A publish that neither adds nor drops an entry
/// writes nothing, which in a git clone means no commit.
///
/// An entry is one line that starts with a time, and every line after it that
/// does not. A message can hold newlines, such as git's stderr, and a
/// continuation line like `hint: ...` repeats across entries, so entries are
/// compared whole. Lines of the local log before the first timed one belong
/// to no entry, such as the tail an older release's trim left when it dropped
/// only an entry's first line, so they are left out. Such lines in `dest` are
/// kept, since they have no time to age them by.
///
/// The local log is read while lanes append to it and while the local trim
/// rewrites it, and `dest` loses a line only once it is older than `days`, so
/// a half-read entry would stay in the share for months and the whole one
/// would follow it. The log is used
/// only when two reads agree ([`settled`]); a log that keeps changing adds
/// nothing this time and is tried again at the next publish. A final piece
/// with no newline is a line still being written and is left the same way.
///
/// The new file is written whole beside the old one and renamed over it, so a
/// crash leaves no torn last line. A `dest` that cannot be read fails the
/// publish, since replacing it with the local log would lose its older lines.
fn copy_problems(local: &Path, dest: &Path, shared: &Path, days: u64) -> Result<Option<Problems>> {
    // A crash between the write and the rename leaves `problems.log.tmp`, and
    // in a git clone `git add` of the repo folder would send it to the team.
    let mut stale = dest.as_os_str().to_owned();
    stale.push(".tmp");
    match std::fs::remove_file(&stale) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err)
                .with_context(|| format!("removing {}", Path::new(&stale).display()))
                .context(NotWritable(shared.to_path_buf()));
        }
    }
    let local_bytes = match settled(|| {
        std::thread::sleep(SETTLE_PAUSE);
        std::fs::read(local)
    }) {
        Ok(bytes) => bytes.unwrap_or_default(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "reading the problem log {}. Make it readable, or move it away, and run \
                     `spoolway publish` again",
                    local.display()
                )
            });
        }
    };
    let kept = match std::fs::read(dest) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "reading the shared problem log {}. Make it readable, or move it away, and \
                     run `spoolway publish` again",
                    dest.display()
                )
            });
        }
    };
    // Saturating, like the local trim: an overflow must fall toward keeping
    // lines. `None` for `0`, which keeps every line.
    let cutoff = (days > 0).then(|| {
        let window = i64::try_from(days)
            .unwrap_or(i64::MAX)
            .saturating_mul(24 * 3600);
        jiff::Timestamp::now().as_second().saturating_sub(window)
    });
    let old = |entry: &[u8]| cutoff.is_some_and(|cutoff| entry_time(entry) < cutoff);
    // A final line with no newline still counts as a line.
    let lines = |bytes: &[u8]| {
        bytes.iter().filter(|b| **b == b'\n').count()
            + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"))
    };

    // What `dest` holds above its first entry belongs to no entry, so it has
    // no time to judge it by and is kept, as the local trim keeps such lines.
    // The entries run on from there to the end, so it is whatever they leave.
    let entries = log_entries(&kept, true);
    let head = kept.len() - entries.iter().map(|entry| entry.len()).sum::<usize>();
    let mut dropped = 0;
    let mut out = kept[..head].to_vec();
    let mut known = std::collections::HashSet::new();
    for entry in entries {
        known.insert(entry);
        if old(entry) {
            dropped += lines(entry);
        } else {
            out.extend_from_slice(entry);
        }
    }
    let mut added = 0;
    for entry in log_entries(&local_bytes, false) {
        if !old(entry) && known.insert(entry) {
            // A shared file that ends without a newline is closed before the
            // new entries follow it, or the first would be glued onto its
            // last line.
            if !out.is_empty() && !out.ends_with(b"\n") {
                out.push(b'\n');
            }
            added += lines(entry);
            out.extend_from_slice(entry);
        }
    }
    let held = lines(&out);
    if added > 0 || dropped > 0 {
        write_file(dest, &out, shared)?;
    }
    Ok(Some(Problems {
        path: dest.to_path_buf(),
        held,
        added,
        dropped,
        days,
    }))
}

/// The time an entry from [`log_entries`] starts with, in seconds. Every
/// entry starts with one that parses, since that is how it was found; `MAX`
/// for any other bytes keeps them rather than guessing an age.
fn entry_time(entry: &[u8]) -> i64 {
    entry
        .windows(2)
        .position(|pair| pair == b"  ")
        .and_then(|at| std::str::from_utf8(&entry[..at]).ok())
        .and_then(crate::clock::parse_rfc3339)
        .map_or(i64::MAX, |time| time.as_second())
}

/// How long to wait before each read of the local problem log, so that two
/// reads straddle a write in progress instead of both landing inside it.
const SETTLE_PAUSE: Duration = Duration::from_millis(50);

/// How many times [`settled`] reads twice before it gives up.
const SETTLE_TRIES: usize = 3;

/// The bytes `read` returns twice in a row, or `None` when [`SETTLE_TRIES`]
/// pairs of reads each differ, which means a writer is still at work.
fn settled(mut read: impl FnMut() -> std::io::Result<Vec<u8>>) -> std::io::Result<Option<Vec<u8>>> {
    for _ in 0..SETTLE_TRIES {
        let first = read()?;
        if first == read()? {
            return Ok(Some(first));
        }
    }
    Ok(None)
}

/// Split a problem log into its entries, each with its newlines. See
/// [`copy_problems`] for what one is. With `torn` set, a final piece with no
/// newline is kept as the last line of the last entry, as it is in a file this
/// module wrote whole; without it the piece is dropped.
fn log_entries(bytes: &[u8], torn: bool) -> Vec<&[u8]> {
    let timed = |line: &[u8]| {
        let Some(at) = line.windows(2).position(|pair| pair == b"  ") else {
            return false;
        };
        std::str::from_utf8(&line[..at])
            .is_ok_and(|time| crate::clock::parse_rfc3339(time).is_some())
    };
    let mut entries = Vec::new();
    let mut start = None;
    let mut at = 0;
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        if !torn && !line.ends_with(b"\n") {
            break;
        }
        if timed(line) {
            if let Some(from) = start {
                entries.push(&bytes[from..at]);
            }
            start = Some(at);
        }
        at += line.len();
    }
    if let Some(from) = start {
        entries.push(&bytes[from..at]);
    }
    entries
}

/// Whether the shared copy `held` is an older task whose id the local file
/// `bytes` has come back to: both carry a `run:` and the two differ.
///
/// The sweep deletes a finished task, so a later task can take its id. Both
/// carry a `run:` in their front matter, and two runs of one id carry
/// different ones. A copy with the same `run:` is the same task rewritten, and
/// is brought in line by the plain overwrite. A file with no `run:` on either
/// side cannot be told apart, so it is treated as the same task too: renaming
/// it would keep one rewritten task twice.
fn is_reused_id(held: &[u8], bytes: &[u8]) -> bool {
    matches!((task_run(held), task_run(bytes)), (Some(theirs), Some(ours)) if theirs != ours)
}

/// The `run:` value in a task file's front matter, read the way every other
/// reader of a task reads it, so a byte order mark or a trailing comment does
/// not make two copies of one task look different.
fn task_run(bytes: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct RunOnly {
        run: Option<String>,
    }
    let text = String::from_utf8_lossy(bytes);
    let (yaml, _) = crate::task::split_fence(&text).ok()?;
    let front: RunOnly = serde_norway::from_str(yaml).ok()?;
    front.run.filter(|run| !run.trim().is_empty())
}

/// Rename the older task at `to` to `<id>.<YYYY-MM-DD>.md` beside it, so the
/// plain name is free for the task that reuses the id. The contents are not
/// touched. A taken dated name is never overwritten: `-2`, `-3` and so on go
/// before `.md` until one is free, since an id reused twice in one day would
/// otherwise lose the middle record.
fn keep_older_copy(to: &Path, older: &[u8], shared: &Path) -> Result<()> {
    let date = last_dated_line(older).unwrap_or_else(|| {
        // The Status Log has no dated line, or the file does not read as a
        // task, so the file's own modification date is the nearest thing to
        // when the task finished. A file system
        // that reports no modification time leaves the literal `undated`,
        // which is a safe name: the `-2`, `-3` suffix below still keeps two
        // undated copies of one id apart.
        std::fs::metadata(to)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| jiff::Timestamp::try_from(time).ok())
            .map(|ts| {
                ts.to_zoned_datetime(jiff::tz::TimeZone::system())
                    .date()
                    .to_string()
            })
            .unwrap_or_else(|| "undated".to_string())
    });
    let id = to.file_stem().unwrap_or_default().to_string_lossy();
    let dir = to.parent().context("the file path has no folder")?;
    let mut kept = dir.join(format!("{id}.{date}.md"));
    let mut n = 2;
    while kept.exists() {
        kept = dir.join(format!("{id}.{date}-{n}.md"));
        n += 1;
    }
    std::fs::rename(to, &kept)
        .with_context(|| format!("renaming {} to {}", to.display(), kept.display()))
        .context(NotWritable(shared.to_path_buf()))
}

/// The date of the last dated line in a task's `## Status Log` section, such
/// as `- 2026-11-30 20:49 → done: …`. A dated line under a later section, such
/// as a `## Blocker` that quotes a log, does not count. None when the file
/// does not read as a task.
fn last_dated_line(bytes: &[u8]) -> Option<String> {
    static DATED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^- (\d{4}-\d{2}-\d{2}) ").expect("a constant pattern")
    });
    let text = String::from_utf8_lossy(bytes);
    let task = crate::task::Task::parse(PathBuf::new(), &text).ok()?;
    task.section("## Status Log")?
        .lines()
        .filter_map(|line| DATED.captures(line))
        .next_back()
        .map(|caps| caps[1].to_string())
}

/// The error for a finished task file, or the archive folder, this host cannot
/// read.
fn unreadable_task(path: &Path) -> String {
    format!(
        "reading {}. Check that this host can read it, then run `spoolway publish` again",
        path.display()
    )
}

/// `raw` as an absolute path. `~` and `~/` stand for `home`.
///
/// A relative path is refused rather than read against the checkout: the line
/// is tracked, so one relative value would name a different folder in every
/// clone, and a publish would quietly write into whichever repo it ran in.
fn expand_dir(raw: &str, home: &Path) -> Result<PathBuf> {
    let raw = raw.trim();
    let expanded = if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(raw)
    };
    if !expanded.is_absolute() {
        bail!(
            "[shared] `dir` is `{raw}`, which is not an absolute path. Write the whole path, \
             or start it with ~, for example `spoolway config set shared.dir ~/Sync/team-spoolway`"
        );
    }
    Ok(expanded)
}

/// Why a project with no `origin` is not published, and what to do about it.
/// `spoolway publish` fails with it and `spoolway doctor` prints it.
///
/// `short` names the overrides file the way doctor's notes do, from `~`, and
/// the command's error spells it out in full so it can be pasted as it is.
fn no_origin_message(repo: &Repo, short: bool) -> String {
    format!(
        "this project is not published, because it has no git origin to name it by. \
         Add one with `git remote add origin <url>`, or set `enabled = false` under \
         [shared] in {}",
        overrides_config(repo, short)
    )
}

/// The project's overrides `config.toml`, from `~` when `short`.
fn overrides_config(repo: &Repo, short: bool) -> String {
    let path = repo.overrides_dir().join("config.toml");
    match short {
        true => crate::repo::shorten_home(&path),
        false => path.display().to_string(),
    }
}

/// The project's `origin` URL, or `None` without one.
fn origin(repo: &Repo) -> Option<String> {
    let url = repo.git(&["remote", "get-url", "origin"]).ok()?;
    let url = url.trim();
    (!url.is_empty()).then(|| url.to_string())
}

/// An `origin` URL as the `project` column spells it
/// (`github.com/acme/webshop`) and as the file is named
/// (`github.com-acme-webshop`).
///
/// `git@github.com:acme/webshop.git`, `https://github.com/acme/webshop` and
/// `ssh://git@github.com/acme/webshop.git` all name the same repo, so they
/// all give the same answer. The user, the port, a trailing `.git` and a
/// trailing slash are dropped, and the host is lower-cased.
pub fn remote_names(url: &str) -> (String, String) {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        let host = authority.split(':').next().unwrap_or(authority);
        (host.to_string(), path.to_string())
    } else if let Some((authority, path)) = url.split_once(':')
        && !authority.contains('/')
    {
        let host = authority.rsplit('@').next().unwrap_or(authority);
        (host.to_string(), path.to_string())
    } else {
        // A path on this machine, such as `/srv/git/webshop`.
        (String::new(), url.to_string())
    };
    let path = path.trim_matches('/');
    let project = match (host.is_empty(), path.is_empty()) {
        (true, _) => path.to_string(),
        (false, true) => host.to_lowercase(),
        (false, false) => format!("{}/{path}", host.to_lowercase()),
    };
    let repo_name = project.replace('/', "-");
    (project, repo_name)
}

/// `name` as one folder or file name: anything but letters, digits, `.`, `_`
/// and `-` becomes `-`. A person's git name may hold a space or a slash, and
/// the share it lands on may be Windows or a sync client that refuses either.
/// A letter or digit in any script is kept, so a name such as `山田太郎` still
/// names its folder.
fn path_safe(name: &str) -> Result<String> {
    let safe: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    // `.` and `..` would climb out of the shared folder, and a name made only
    // of replacements names nobody.
    if safe.trim_matches(['.', '-']).is_empty() {
        bail!(
            "`{name}` has no letter or digit to name a folder in the shared folder by. For a \
             person, set another name with `spoolway config override --set \
             shared.person=<name>`"
        );
    }
    Ok(safe)
}

/// `<hostname>-<id>`: this host's folder under the person's.
fn host_name(home: &Path) -> String {
    // The kernel's own answer first: a minimal container or an Arch base has
    // no `hostname` program, and bash does not export `$HOSTNAME`, so asking
    // only those would leave the folder named `host-<id>`. macOS has no such
    // file, and the program answers there.
    let hostname = ["/proc/sys/kernel/hostname", "/etc/hostname"]
        .iter()
        .find_map(|file| std::fs::read_to_string(file).ok())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                .filter(|name| !name.is_empty())
        })
        .or_else(|| {
            std::env::var("HOSTNAME")
                .ok()
                .filter(|name| !name.is_empty())
        })
        .unwrap_or_else(|| "host".to_string());
    let id = machine_id(
        Path::new("/etc/machine-id"),
        &home.join(".spoolway").join("machine-id"),
    );
    // A hostname that cannot be a folder name falls back to a fixed word
    // rather than failing the publish: the id still keeps the host apart.
    let hostname = path_safe(&hostname).unwrap_or_else(|_| "host".to_string());
    format!("{hostname}-{id}")
}

/// A short, stable id for this machine.
///
/// `/etc/machine-id` where the machine has one. macOS has none, and a
/// container may not either, so the fallback is an id made once and kept in
/// `fallback`, which stays the same on every later publish. Without that, a
/// host that changed its id would leave its old file behind as if it were a
/// second machine.
fn machine_id(source: &Path, fallback: &Path) -> String {
    let short = |text: &str| {
        text.trim()
            .chars()
            .filter(char::is_ascii_hexdigit)
            .take(ID_LEN)
            .collect::<String>()
    };
    if let Ok(text) = std::fs::read_to_string(source) {
        let id = short(&text);
        if id.len() == ID_LEN {
            return id;
        }
    }
    if let Ok(text) = std::fs::read_to_string(fallback) {
        let id = short(&text);
        if id.len() == ID_LEN {
            return id;
        }
    }
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default()
        .hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    fallback.hash(&mut hasher);
    let made = format!("{:016x}\n", hasher.finish());
    // Written whole or not at all, so a reader never takes an empty file for
    // a missing one and makes a second id. Not kept is not fatal: the id is
    // only as stable as the file, and the publish itself is still right.
    let _ = crate::task::write_atomic(fallback, &made);
    short(&made)
}

/// Every ledger line that parses as a JSON object, oldest first.
///
/// Read as raw JSON and not as [`crate::usage::Entry`], so a key an older or
/// newer spoolway wrote still gets its column. A line that does not parse is
/// skipped, as every other reader of the ledger does.
fn read_ledger(path: &Path) -> Result<Vec<Map<String, Value>>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "reading {}. Check that this host can read it, then run `spoolway publish` \
                     again",
                    path.display()
                )
            });
        }
    };
    Ok(text
        .lines()
        .filter_map(|line| match serde_json::from_str::<Value>(line) {
            Ok(Value::Object(map)) => Some(map),
            _ => None,
        })
        .collect())
}

/// `value` spread over `out`, a nested object's fields named
/// `<prefix>_<field>`.
fn flatten(prefix: &str, value: &Value, out: &mut Vec<(String, String)>) {
    match value {
        Value::Object(map) => flatten_object(prefix, map, out),
        Value::Null => out.push((prefix.to_string(), String::new())),
        Value::String(text) => out.push((prefix.to_string(), text.clone())),
        // A list has no column of its own to spread over, so it keeps its JSON
        // spelling in one cell.
        other => out.push((prefix.to_string(), other.to_string())),
    }
}

/// `map`'s fields spread over `out`, see [`flatten`].
fn flatten_object(prefix: &str, map: &Map<String, Value>, out: &mut Vec<(String, String)>) {
    for (key, inner) in map {
        let name = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}_{key}")
        };
        flatten(&name, inner, out);
    }
}

/// The CSV for `ledger` and the number of rows in it.
///
/// The header is the union of every key across the whole ledger, so a lane
/// line, a command step line and a directory line fit one file. Lines that
/// lack a key leave its cell empty.
fn render(
    person: &str,
    host: &str,
    project: &str,
    ledger: &[Map<String, Value>],
) -> (String, usize) {
    let rows: Vec<Vec<(String, String)>> = ledger
        .iter()
        .map(|line| {
            let mut cells = Vec::new();
            flatten_object("", line, &mut cells);
            cells
        })
        .collect();

    // A ledger a year old holds a hundred thousand lines, so a cell is found
    // through a map for its row and not by searching the row's cells.
    let mut known = std::collections::HashSet::new();
    let mut seen: Vec<&str> = Vec::new();
    for (name, _) in rows.iter().flatten() {
        if known.insert(name.as_str()) {
            seen.push(name);
        }
    }
    let mut columns: Vec<&str> = PREFERRED
        .iter()
        .copied()
        .filter(|c| known.contains(c))
        .collect();
    columns.extend(seen.iter().filter(|c| !PREFERRED.contains(c)));

    let mut out = String::new();
    let header: Vec<&str> = LEADING
        .iter()
        .copied()
        .chain(columns.iter().copied())
        .collect();
    out.push_str(&header.join(","));
    out.push('\n');
    for cells in &rows {
        let by_name: std::collections::HashMap<&str, &str> = cells
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let mut fields: Vec<String> = [person, host, project]
            .iter()
            .map(|text| csv_field(text).into_owned())
            .collect();
        for column in &columns {
            let value = by_name.get(column).copied().unwrap_or("");
            fields.push(csv_field(value).into_owned());
        }
        out.push_str(&fields.join(","));
        out.push('\n');
    }
    (out, rows.len())
}

/// The shared folder could not be made, or refused the file: a folder that is
/// not mounted, a read-only share, or a folder this host may not write. A type
/// of its own, so that [`failure_of`] can tell this failure, which has one
/// known fix, from the others, whose own messages say what to do.
#[derive(Debug)]
struct NotWritable(PathBuf);

impl std::fmt::Display for NotWritable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cannot write into {}. Mount the shared folder, or set `dir` under [shared] to \
             one this host can write",
            self.0.display()
        )
    }
}

/// Put `bytes` at `path` so no reader ever sees half of it: write
/// `<path>.tmp`, then rename it over `path`. The CSV, every task file and the
/// problem log go through here.
///
/// `shared` is named in the error, since it is the thing a person has to fix
/// when the folder is not mounted or not writable. A failure to make the folder
/// and a failure to write into it, such as a share mounted read-only, both
/// carry [`NotWritable`] for that reason.
fn write_file(path: &Path, bytes: impl AsRef<[u8]>, shared: &Path) -> Result<()> {
    let parent = path.parent().context("the file path has no folder")?;
    std::fs::create_dir_all(parent).with_context(|| NotWritable(shared.to_path_buf()))?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // Synced before the rename: a power loss after the rename but before the
    // data reached the disk would leave an empty file at `path`, and a sync
    // client would spread it to the team.
    let written = std::fs::File::create(&tmp)
        .and_then(|mut file| {
            std::io::Write::write_all(&mut file, bytes.as_ref())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(err) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(err)
            .with_context(|| format!("writing {}", path.display()))
            .context(NotWritable(shared.to_path_buf()));
    }
    Ok(())
}

/// How long one git call to the shared clone may run. The publish lock is held
/// the whole time and a second publish gives up on it after 30 seconds, so a
/// transport that stalls must be cut off rather than wait for ever.
const GIT_LIMIT: Duration = Duration::from_secs(60);

/// What a finished git call printed.
struct GitRun {
    success: bool,
    /// How the exit reads, such as `exit status: 2`.
    status: String,
    stdout: String,
    stderr: String,
}

/// Run `git` in `dir` and return its output whatever its exit status. The
/// errors are git failing to start and git still running at [`GIT_LIMIT`].
///
/// Prompts are off, so a clone that asks for a password fails instead of
/// waiting for a person who is not there, as the scheduled publish has none.
fn git_in(dir: &Path, args: &[&str]) -> Result<GitRun> {
    let shown = args.join(" ");
    let outcome = crate::mux::git_bounded(
        dir,
        args,
        &[("GIT_TERMINAL_PROMPT", "0")],
        GIT_LIMIT,
        &crate::mux::GitCapture {
            stdout: true,
            stderr: true,
            at_deadline: &|_| {},
        },
    );
    match outcome {
        crate::mux::GitWithin::NotRun => {
            bail!("cannot run `git {shown}`: git did not start. Install git, or put it on PATH")
        }
        crate::mux::GitWithin::TimedOut => bail!(
            "`git {shown}` in {} did not finish within {} seconds and was stopped. Check that \
             this host can reach `origin`, then run `spoolway publish` again",
            dir.display(),
            GIT_LIMIT.as_secs()
        ),
        crate::mux::GitWithin::Finished {
            success,
            stdout,
            stderr,
            status,
        } => Ok(GitRun {
            success,
            status,
            stdout: String::from_utf8_lossy(&stdout).trim().to_string(),
            stderr: scrub_userinfo(String::from_utf8_lossy(&stderr).trim()),
        }),
    }
}

/// Like [`git_in`], but a refusal is an error holding git's message.
fn git_ok(dir: &Path, args: &[&str]) -> Result<String> {
    let run = git_in(dir, args)?;
    if !run.success {
        bail!(
            "`git {}` in {} failed: {}",
            args.join(" "),
            dir.display(),
            run.stderr
        );
    }
    Ok(run.stdout)
}

/// `text` without the `user:password@` part of any URL in it.
///
/// A clone made as `https://x-access-token:<token>@github.com/acme/shared.git`
/// holds its token in `origin`, and the URL is printed on the `pushed` line
/// and quoted in git's own errors, which the timer records. A `user@host:path`
/// address has no `://` and names no secret, so it stays as it is.
fn scrub_userinfo(text: &str) -> String {
    static USERINFO: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"([A-Za-z][A-Za-z0-9+.-]*://)[^/@\s]*@").expect("a valid pattern")
    });
    USERINFO.replace_all(text, "$1").into_owned()
}

/// When `shared` is itself a git clone, commit this host's `paths` in it, pull and
/// push, and return the remote's URL. In any other folder, return `None` and
/// touch nothing.
///
/// The clone's top level has to be `shared`. A folder that merely sits inside
/// some other checkout, such as a home directory kept as a dotfiles repo or
/// the project itself, is a plain folder: committing there would push that
/// repo's unpushed commits and rewrite them with the rebase.
///
/// Only `paths` are named to `git add` and `git commit`, so a file the person
/// left changed in the clone is never committed. Each host writes only its own
/// paths, so the rebase pull has nothing to merge. `--autostash` lets that
/// pull run while such a file is still changed.
///
/// A push that fails is pulled and pushed once more, since another host may
/// have pushed in between. A second failure is an error that names both. A
/// pull that fails is not retried: it is put back as it was and reported.
fn share_by_git(shared: &Path, paths: &[&Path]) -> Result<Option<String>> {
    let top = git_in(shared, &["rev-parse", "--show-toplevel"])?;
    if !top.success || !same_folder(Path::new(&top.stdout), shared) {
        return Ok(None);
    }
    // Checked before anything is committed, so a clone in a state that cannot
    // be pushed is never given a commit it cannot send.
    // `symbolic-ref` answers on a fresh clone with no commit yet, which
    // `rev-parse HEAD` does not, and fails only on a detached HEAD.
    let named = git_in(shared, &["symbolic-ref", "-q", "--short", "HEAD"])?;
    if !named.success {
        bail!(
            "the shared folder {} is on a detached HEAD, so there is no branch to push. Check \
             out a branch there with `git -C {} switch <branch>`",
            shared.display(),
            folder_arg(shared)
        );
    }
    let branch = named.stdout;
    let remote = scrub_userinfo(&git_ok(shared, &["remote", "get-url", "origin"]).map_err(
        |err| {
            err.context(
                "the shared folder is a git checkout with no `origin` to push to. Add one with \
                 `git remote add origin <url>`",
            )
        },
    )?);
    // A folder that was never made, as when no task is finished, is not named:
    // `git add` refuses a path that matches nothing.
    let named: Vec<String> = paths
        .iter()
        .filter(|path| path.exists())
        .map(|path| {
            path.strip_prefix(shared)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let pathspec: Vec<&str> = ["--"]
        .into_iter()
        .chain(named.iter().map(String::as_str))
        .collect();
    // `-f`: a clone whose `.gitignore` holds `*.md` would otherwise skip every
    // task file, exit 0, and leave the publish saying it copied tasks the team
    // never receives. Only the named CSV and `<repo>/` folder are forced.
    git_ok(shared, &[&["add", "-f"], &pathspec[..]].concat())?;
    // Nothing staged under these paths means the CSV and the task files are
    // as last published, so no empty commit is made.
    let unchanged = git_in(
        shared,
        &[&["diff", "--cached", "--quiet"], &pathspec[..]].concat(),
    )?
    .success;
    if !unchanged {
        let name = paths[0]
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        git_ok(
            shared,
            &[
                &["commit", "-q", "-m", &format!("publish {name}")][..],
                &pathspec[..],
            ]
            .concat(),
        )?;
    }
    pull(shared, &branch)?;
    if let Err(first) = push(shared, &branch)? {
        pull(shared, &branch)?;
        if let Err(second) = push(shared, &branch)? {
            // The remedy follows git's message, so it is built as one
            // sentence rather than a context, which would print before the
            // cause.
            bail!(
                "the push was refused twice (first: {first}; second: {second}). Check that this \
                 host can push to {remote}, then run `spoolway publish` again"
            );
        }
    }
    Ok(Some(remote))
}

/// Whether `a` and `b` are one folder once links are followed.
fn same_folder(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Rebase onto what `origin` holds for `branch`. A remote without the branch
/// yet, as in a freshly made bare repo, has nothing to pull.
///
/// A pull that stops is aborted. Left mid-rebase, the clone would be on a
/// detached HEAD and refuse every later publish until a person repaired it.
fn pull(shared: &Path, branch: &str) -> Result<()> {
    let listed = git_in(
        shared,
        &["ls-remote", "--exit-code", "--heads", "origin", branch],
    )?;
    match listed.success {
        true => {}
        // `--exit-code` answers 2 for a remote that answered but lacks the
        // branch, which is told apart from one that did not answer.
        false if listed.status.ends_with(": 2") => return Ok(()),
        false => bail!(
            "cannot reach `origin` from {}: {}. Check that the remote is up and this host can \
             read it, then run `spoolway publish` again",
            shared.display(),
            listed.stderr
        ),
    }
    let pulled = git_in(
        shared,
        &["pull", "-q", "--rebase", "--autostash", "origin", branch],
    )?;
    if !pulled.success {
        // The abort fails when no rebase is under way, which is no harm, so
        // what it said does not matter: whether a rebase is left does.
        let _ = git_in(shared, &["rebase", "--abort"]);
        if rebase_left(shared) {
            bail!(
                "pulling `origin` {branch} into {} failed: {}. The clone is still in the middle \
                 of a rebase. Run `git -C {} rebase --abort`, then run `spoolway publish` again",
                shared.display(),
                pulled.stderr,
                folder_arg(shared)
            );
        }
        bail!(
            "pulling `origin` {branch} into {} failed, and the clone was put back as it was: {}. \
             Resolve it with `git -C {} pull --rebase origin {branch}`, then run `spoolway \
             publish` again",
            shared.display(),
            pulled.stderr,
            folder_arg(shared)
        );
    }
    // `--autostash` that cannot put the person's change back leaves the file
    // unmerged and the change in the stash, yet the pull exits 0. Pushing now
    // would report success on a clone every later publish fails in, since git
    // refuses to commit with unmerged files.
    // `-z` gives each name as it is, where the default quotes a name such as
    // `ä.txt` in a form the printed command could not use.
    let unmerged = git_in(shared, &["diff", "--name-only", "-z", "--diff-filter=U"])?;
    let names = unmerged
        .stdout
        .split('\0')
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>();
    if !names.is_empty() {
        let files = names.join(", ");
        let args = names
            .iter()
            .map(|name| crate::platform::quote(name))
            .collect::<Vec<_>>()
            .join(" ");
        bail!(
            "a change left in {} conflicts with what `origin` sent, so {files} holds conflict \
             markers and the change is in the stash. Nothing was pushed. Run `git -C {} checkout \
             HEAD -- {args}` to drop the markers, then `git -C {} stash pop` to bring the change \
             back and settle it, then run `spoolway publish` again",
            shared.display(),
            folder_arg(shared),
            folder_arg(shared)
        );
    }
    Ok(())
}

/// `shared` quoted to paste after `git -C` in a printed command. A shared
/// folder often has a space in it, such as a synced `OneDrive - Team`, and an
/// unquoted one would reach git as two arguments.
fn folder_arg(shared: &Path) -> String {
    crate::platform::quote(&shared.display().to_string())
}

/// Whether a rebase is still under way in `shared`. A git that cannot answer
/// counts as yes, so the message never claims a clean clone it did not see.
fn rebase_left(shared: &Path) -> bool {
    ["rebase-merge", "rebase-apply"].iter().any(|name| {
        git_in(shared, &["rev-parse", "--git-path", name])
            .map_or(true, |run| !run.success || shared.join(run.stdout).exists())
    })
}

/// Push `branch` to `origin`. The outer error is git failing to start or to
/// finish; the inner one is a push git refused, with its message.
fn push(shared: &Path, branch: &str) -> Result<std::result::Result<(), String>> {
    let pushed = git_in(shared, &["push", "-q", "-u", "origin", branch])?;
    Ok(if pushed.success {
        Ok(())
    } else {
        Err(pushed.stderr)
    })
}

/// `1204` as `1,204`, as the mockup prints a row count.
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The file in the project home that holds the [`Record`].
const RECORD_FILE: &str = "shared-publish.json";

/// Where `repo`'s [`Record`] lives. The eval tab watches this file, so a
/// publish from the dispatcher's timer or a shell reaches a tab already open.
pub fn record_path(repo: &Repo) -> PathBuf {
    repo.home().join(RECORD_FILE)
}

/// What went wrong in the last publish that failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    /// When it failed, as an RFC 3339 timestamp.
    pub at: String,
    /// What was wrong, in a sentence without a final stop.
    pub cause: String,
    /// What to do about it, in a sentence with a final stop.
    pub fix: String,
}

/// How the last publishes went, kept in the project home so that a command
/// other than the dispatcher can show it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    /// When a publish last worked, as an RFC 3339 timestamp.
    pub last_good: Option<String>,
    /// The last failure, which a later good publish clears.
    pub failure: Option<Failure>,
}

impl Record {
    /// The record in `repo`'s home. A file that is not there is an empty
    /// record, as before the first publish. One that is there and cannot be
    /// read is an error that names it, so a doctor that had nothing to show
    /// does not look like a publish that went well.
    pub fn read(repo: &Repo) -> Result<Record> {
        let path = record_path(repo);
        let unreadable = |why: &dyn std::fmt::Display| {
            anyhow::anyhow!(
                "{} cannot be read ({why}), so the last publish is not known. Delete it, and \
                 the next publish writes a new one",
                path.display()
            )
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|err| unreadable(&err)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Record::default()),
            Err(err) => Err(unreadable(&err)),
        }
    }

    fn write(&self, repo: &Repo) {
        // Not fatal: a home that cannot be written to has bigger problems,
        // and the publish itself has already finished.
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = crate::task::write_atomic(&record_path(repo), text + "\n");
        }
    }
}

/// [`publish`], and the [`Record`] updated with how it went. The timer and
/// `spoolway publish` both go through here, so the two never disagree about
/// what the last publish did.
///
/// A good publish clears the last failure, so a record cannot go on naming a
/// problem that has since been fixed. A sharing-off answer leaves the record
/// as it is: nothing was tried. A failure also opens `publish.failed` in the
/// problem log, which the same good publish closes, and so does sharing being
/// off.
///
/// The record is read and written under the same one-per-host lock as the
/// publish. Without that, the timer's publish and one run from a shell could
/// each read the record, and the one that finished first would have its
/// result written over by the other's older answer.
pub fn publish_recorded(repo: &Repo) -> Result<Outcome> {
    if let Some(why) = off_reason(repo) {
        close_failure_line(repo);
        return Ok(Outcome::Off(why));
    }
    let now = crate::clock::rfc3339(jiff::Timestamp::now());
    // One publish per host at a time: two would write the same `<file>.tmp` at
    // once and could splice their bytes, and the slower rename would find the
    // `.tmp` already gone. Without a home directory there is nothing to lock
    // under, and `publish` says so itself.
    let (_lock, result) = match home_dir()
        .map(|home| PublishLock::acquire(&home.join(".spoolway").join("publish.lock")))
        .transpose()
    {
        Ok(lock) => (lock, publish(repo)),
        Err(err) => (None, Err(err)),
    };
    // A record that cannot be read is replaced by this publish's own: the
    // note about it comes from `notes`, which reads it before any publish.
    let mut record = Record::read(repo).unwrap_or_default();
    match &result {
        Ok(Outcome::Off(_)) => {
            close_failure_line(repo);
            return result;
        }
        Ok(Outcome::Wrote { .. }) => {
            record.last_good = Some(now);
            record.failure = None;
            close_failure_line(repo);
        }
        Err(err) => {
            let (cause, fix) = failure_of(repo, err);
            // Opened once and kept while publishes go on failing, so the
            // timer's hourly attempts on a share that is not mounted write
            // one line, and the first good publish closes it. The record
            // above keeps the latest cause for `doctor`.
            crate::problem_open::raise(
                repo,
                &crate::problem_log::Problem::new(
                    crate::problem_log::Kind::PublishFailed,
                    format!("{cause}. {fix}"),
                ),
            );
            record.failure = Some(Failure {
                at: now,
                cause,
                fix,
            });
        }
    }
    record.write(repo);
    result
}

/// Closes the `publish.failed` line, if one is open. Sharing turned off closes
/// it as a good publish does: a person switches sharing off when the share is
/// gone, and no publish that could close it runs after that.
fn close_failure_line(repo: &Repo) {
    crate::problem_open::clear_kind(repo, crate::problem_log::Kind::PublishFailed);
}

/// How every fix [`failure_of`] gives ends. The eval tab swaps it for the
/// key that publishes there — see [`tab_lines`].
const RUN_AGAIN: &str = "then run `spoolway publish`.";

/// The cause and the fix for a failed publish.
///
/// An unwritable folder has one fix, which is to mount it or name another. A
/// second checkout of the repository has one too, which is to free the path.
/// Every other failure is raised with its own advice in its message: git's
/// refusals, an unreadable ledger, a home that cannot hold the publish lock.
/// So the cause is that message whole, on one line, and the fix points back
/// at it.
fn failure_of(repo: &Repo, err: &anyhow::Error) -> (String, String) {
    if let Some(NotWritable(dir)) = err.downcast_ref::<NotWritable>() {
        // A folder that is missing is the usual case, an unmounted share, and
        // reads as such. One that is there but refuses a write is another.
        let cause = match dir.exists() {
            false => format!("{} is not there", dir.display()),
            true => format!("{} cannot be written to", dir.display()),
        };
        return (
            cause,
            format!(
                "Mount the shared folder, or set [shared] dir in {}, {RUN_AGAIN}",
                overrides_config(repo, true)
            ),
        );
    }
    if let Some(second) = err.downcast_ref::<SecondCheckout>() {
        return (second.cause(), second.fix());
    }
    let cause = format!("{err:#}")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (
        cause.trim_end_matches('.').to_string(),
        format!("Fix that, {RUN_AGAIN}"),
    )
}

/// Whether this project is set to publish: sharing is on and names a folder.
pub fn sharing_on(repo: &Repo) -> bool {
    off_reason(repo).is_none()
}

/// The notes `spoolway doctor` prints about sharing: a project with no
/// `origin`, and a last publish that failed. None while sharing is off.
pub fn notes(repo: &Repo) -> Vec<String> {
    if !sharing_on(repo) {
        return Vec::new();
    }
    if origin(repo).is_none() {
        // The failure of a publish with no origin is this same problem, so
        // it is said once, in its own words.
        return vec![format!("shared: {}.", no_origin_message(repo, true))];
    }
    let record = match Record::read(repo) {
        Ok(record) => record,
        Err(err) => return vec![format!("shared: {err}.")],
    };
    let Some(failure) = &record.failure else {
        return Vec::new();
    };
    vec![format!(
        "shared publish failed at {}: {}. {} {}",
        clock_time(&failure.at),
        failure.cause,
        last_good(&record),
        failure.fix
    )]
}

/// The lines the eval tab draws about the last publish, between its table
/// and its key line: none while sharing is off or the last publish worked,
/// and two while it failed. The first gives the cause and the last good
/// publish, the second the fix, which ends on `[p]` there, the key that
/// publishes on that tab. A record that cannot be read is one line naming
/// it, as doctor names it.
pub fn tab_lines(repo: &Repo) -> Vec<String> {
    if !sharing_on(repo) {
        return Vec::new();
    }
    let record = match Record::read(repo) {
        Ok(record) => record,
        Err(err) => return vec![format!("{err}.")],
    };
    let Some(failure) = &record.failure else {
        return Vec::new();
    };
    let fix = match failure.fix.strip_suffix(RUN_AGAIN) {
        Some(head) => format!("{head}then press [p]."),
        None => failure.fix.clone(),
    };
    vec![
        format!(
            "publish failed {}: {}. {}",
            clock_time(&failure.at),
            failure.cause,
            last_good(&record)
        ),
        fix,
    ]
}

/// A record's RFC 3339 time as the local `HH:MM` the notes give, or as it
/// was written when it does not parse.
fn clock_time(raw: &str) -> String {
    crate::clock::format_local(raw, "%H:%M").unwrap_or_else(|| raw.to_string())
}

/// The sentence on when a publish last worked.
fn last_good(record: &Record) -> String {
    match &record.last_good {
        Some(good) => format!("Last good publish {}.", clock_time(good)),
        None => "No publish has worked yet.".to_string(),
    }
}

/// How long a process waits at its exit for a publish still running on a
/// thread of its own. A publish that has not finished by then is stalled on
/// the share, and holding a person's Ctrl-C longer would not unstick it.
pub const EXIT_WAIT: Duration = Duration::from_secs(30);

/// Every publish [`spawn`] started in this process that may still run, by
/// the flag each clears as it ends.
static STARTED: Mutex<Vec<Arc<AtomicBool>>> = Mutex::new(Vec::new());

/// A publish running on a thread of its own — see [`spawn`].
pub struct Background(Arc<AtomicBool>);

impl Background {
    /// Whether the publish is still running.
    pub fn running(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// Wait for the publish to end, for up to `limit`. `true` once it has.
    pub fn wait(&self, limit: Duration) -> bool {
        wait_until(&self.0, Instant::now() + limit)
    }
}

/// Wait until `running` is cleared or `deadline` passes. `true` when it was
/// cleared.
fn wait_until(running: &AtomicBool, deadline: Instant) -> bool {
    while running.load(Ordering::Acquire) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Run `publish` on a thread of its own.
///
/// A process that ended under a publish would leave no record, a `.tmp` file
/// in the team's folder, or a commit made but not pushed. So the thread is
/// never left behind for good: the caller can wait for it through the
/// [`Background`] it gets, and every one is listed for [`wait_all`], which a
/// process calls before it exits. The error is the operating system refusing
/// a thread, and nothing ran.
pub fn spawn(publish: impl FnOnce() + Send + 'static) -> std::io::Result<Background> {
    let running = Arc::new(AtomicBool::new(true));
    let flag = running.clone();
    std::thread::Builder::new()
        .name("shared-publish".to_string())
        .spawn(move || {
            // Cleared by a guard, so a publish that panics does not leave
            // anything waiting on it for ever.
            struct Done(Arc<AtomicBool>);
            impl Drop for Done {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            let _done = Done(flag);
            publish();
        })?;
    let mut started = STARTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Ended ones go, so a long session's list holds only what may still run.
    started.retain(|flag| flag.load(Ordering::Acquire));
    started.push(running.clone());
    Ok(Background(running))
}

/// Wait for every publish [`spawn`] started in this process to end, for up
/// to `limit` in all. `true` when none is left running.
pub fn wait_all(limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    let started: Vec<Arc<AtomicBool>> = STARTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    started.iter().all(|running| wait_until(running, deadline))
}

/// [`wait_all`] for up to [`EXIT_WAIT`], saying so on stderr first when a
/// publish is still running, so the pause after the screen closes does not
/// look like a hang.
pub fn wait_at_exit() {
    let running = STARTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .any(|flag| flag.load(Ordering::Acquire));
    if running {
        eprintln!(
            "waiting up to {}s for the publish to finish",
            EXIT_WAIT.as_secs()
        );
        wait_all(EXIT_WAIT);
    }
}

/// `spoolway publish`.
pub fn run(repo: &Repo) -> Result<()> {
    match publish_recorded(repo)? {
        Outcome::Off(why) => println!("not publishing: {why}"),
        Outcome::Wrote {
            path,
            rows,
            tasks,
            problems,
            pushed,
        } => {
            let noun = if rows == 1 { "row" } else { "rows" };
            println!("wrote   {}  {} {noun}", path.display(), thousands(rows));
            let noun = if tasks.held == 1 { "task" } else { "tasks" };
            println!(
                "wrote   {}/  {} {noun}, {} new",
                tasks.dir.display(),
                thousands(tasks.held),
                thousands(tasks.added)
            );
            if let Some(problems) = problems {
                let noun = if problems.held == 1 { "line" } else { "lines" };
                // The drop is said only when there was one, so a publish
                // inside the window prints the line it always has.
                let dropped = match problems.dropped {
                    0 => String::new(),
                    n => format!(
                        ", {} older than {} days dropped",
                        thousands(n),
                        problems.days
                    ),
                };
                println!(
                    "wrote   {}  {} {noun}, {} new{dropped}",
                    problems.path.display(),
                    thousands(problems.held),
                    thousands(problems.added)
                );
            }
            if let Some(remote) = pushed {
                println!("pushed  {remote}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<Map<String, Value>> {
        text.lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .map(|v| v.as_object().unwrap().clone())
            .collect()
    }

    /// A `user:password@` in a URL is dropped from text, and an scp-style
    /// address is kept as it is.
    #[test]
    fn a_token_in_a_url_is_dropped_and_a_scp_address_kept() {
        assert_eq!(
            scrub_userinfo(
                "fatal: unable to access 'https://x-access-token:abc@github.com/a/b.git/'"
            ),
            "fatal: unable to access 'https://github.com/a/b.git/'"
        );
        assert_eq!(
            scrub_userinfo("git@github.com:acme/shared.git"),
            "git@github.com:acme/shared.git"
        );
    }

    /// The three remote spellings of one repo fold to one name, and a name
    /// with no host keeps its path.
    #[test]
    fn remotes_fold_to_one_name() {
        let want = (
            "github.com/acme/webshop".to_string(),
            "github.com-acme-webshop".to_string(),
        );
        for url in [
            "git@github.com:acme/webshop.git",
            "https://github.com/acme/webshop",
            "https://user@GitHub.com:8443/acme/webshop.git/",
            "ssh://git@github.com/acme/webshop.git",
        ] {
            assert_eq!(remote_names(url), want, "{url}");
        }
        assert_eq!(remote_names("/srv/git/shop.git").1, "srv-git-shop");
    }

    /// A folder name cannot climb out of the shared folder or be blank.
    #[test]
    fn path_safe_refuses_names_that_climb_or_vanish() {
        assert_eq!(path_safe("Marvin Gygas").unwrap(), "Marvin-Gygas");
        assert_eq!(path_safe("山田太郎").unwrap(), "山田太郎");
        assert!(path_safe("..").is_err());
        assert!(path_safe("///").is_err());
    }

    /// A lane line, a command step line and a directory line share one file:
    /// the header is the union of their keys, the nested `tokens` object is
    /// flattened, and a key a line lacks is an empty cell.
    #[test]
    fn one_file_holds_every_kind_of_line() {
        let ledger = lines(
            r#"{"ts":"t1","task":"a","step":"implement","kind":"claude","tokens":{"input":5,"output":7},"cost_usd":1.5,"outcome":"pass"}
{"ts":"t2","kind":"command","command":{"id":"c1","exit":0},"wall_s":3}
{"ts":"t3","kind":"pi","dir":"/home/a, b/src","hand":true}"#,
        );
        let (csv, rows) = render("alice", "host-1a2b", "github.com/acme/webshop", &ledger);
        assert_eq!(rows, 3);
        let mut it = csv.lines();
        assert_eq!(
            it.next().unwrap(),
            "person,host,project,ts,task,step,kind,outcome,dir,wall_s,tokens_input,\
             tokens_output,cost_usd,command_id,command_exit,hand"
        );
        assert_eq!(
            it.next().unwrap(),
            "alice,host-1a2b,github.com/acme/webshop,t1,a,implement,claude,pass,,,5,7,1.5,,,"
        );
        assert_eq!(
            it.next().unwrap(),
            "alice,host-1a2b,github.com/acme/webshop,t2,,,command,,,3,,,,c1,0,"
        );
        assert_eq!(
            it.next().unwrap(),
            "alice,host-1a2b,github.com/acme/webshop,t3,,,pi,,\"/home/a, b/src\",,,,,,,true"
        );
    }

    /// The writer reads only the ledger, so every column is `person`, `host`,
    /// `project` or a ledger key, whatever else sits in the home.
    #[test]
    fn every_column_comes_from_the_ledger_or_the_three_leading_ones() {
        let ledger = lines(r#"{"ts":"t","tokens":{"input":1},"future_key":"x"}"#);
        let (csv, _) = render("p", "h", "r", &ledger);
        let header: Vec<&str> = csv.lines().next().unwrap().split(',').collect();
        assert_eq!(
            header,
            [
                "person",
                "host",
                "project",
                "ts",
                "tokens_input",
                "future_key"
            ]
        );
    }

    /// A cost keeps every digit the ledger wrote: reading it as a float and
    /// printing it back would turn 0.21599600000000002 into 0.215996.
    #[test]
    fn a_cost_keeps_the_digits_the_ledger_wrote() {
        let path = crate::scratch::root("publish-float").join("usage.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{\"ts\":\"t\",\"cost_usd\":0.21599600000000002}\n").unwrap();
        let (csv, _) = render("p", "h", "r", &read_ledger(&path).unwrap());
        assert_eq!(csv.lines().nth(1).unwrap(), "p,h,r,t,0.21599600000000002");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    /// An empty ledger is a header and no rows, not an error.
    #[test]
    fn an_empty_ledger_is_a_header_alone() {
        assert_eq!(
            render("p", "h", "r", &[]),
            ("person,host,project\n".to_string(), 0)
        );
    }

    /// A machine without `/etc/machine-id` takes an id kept in the home, and
    /// the same one every time after.
    #[test]
    fn a_missing_machine_id_falls_back_to_a_kept_one() {
        let dir = crate::scratch::root("publish-machine-id");
        std::fs::create_dir_all(&dir).unwrap();
        let absent = dir.join("no-such-machine-id");
        let kept = dir.join("kept");
        let first = machine_id(&absent, &kept);
        assert_eq!(first.len(), ID_LEN);
        assert!(kept.exists());
        assert_eq!(machine_id(&absent, &kept), first);

        let real = dir.join("machine-id");
        std::fs::write(&real, "3f9a1c0de5b84a7f\n").unwrap();
        assert_eq!(machine_id(&real, &kept), "3f9a");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A second publish waits for the first to finish instead of racing it,
    /// and takes the lock once the first lets go.
    #[test]
    fn a_second_publish_waits_for_the_first() {
        let dir = crate::scratch::root("publish-lock");
        let path = dir.join("publish.lock");
        let first = PublishLock::acquire(&path).unwrap();
        let released = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = released.clone();
        let waiter = {
            let path = path.clone();
            std::thread::spawn(move || {
                let _second = PublishLock::acquire(&path).unwrap();
                flag.load(std::sync::atomic::Ordering::SeqCst)
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        released.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(first);
        assert!(
            waiter.join().unwrap(),
            "the second took the lock before the first let go"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn row_counts_read_with_separators() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1204), "1,204");
        assert_eq!(thousands(1_000_000), "1,000,000");
    }

    /// A write leaves the finished file and no `.tmp` beside it, and a second
    /// write replaces the first.
    #[test]
    fn a_write_leaves_no_temp_file() {
        let dir = crate::scratch::root("publish-write");
        let path = dir.join("alice").join("alice-laptop-3f9a").join("r.csv");
        write_file(&path, "a\n", &dir).unwrap();
        write_file(&path, "b\n", &dir).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "b\n");
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["r.csv"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An entry holds the lines after its timed one, so a continuation line
    /// that repeats across entries is kept with each, and an entry already
    /// shared is not added again.
    #[test]
    fn a_continuation_line_is_kept_with_its_entry() {
        let dir = crate::scratch::root("publish-problems-entries");
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("local.log");
        let dest = dir.join("share").join("problems.log");
        let first = "2026-11-01T10:00:00+00:00  pass failed: push\nhint: pull first\n\n";
        let second = "2026-11-02T10:00:00+00:00  pass failed: push\nhint: pull first\n\n";
        std::fs::write(&local, first).unwrap();
        let got = copy_problems(&local, &dest, &dir, 0).unwrap().unwrap();
        assert_eq!((got.held, got.added), (3, 3));
        std::fs::write(&local, format!("{first}{second}")).unwrap();
        let got = copy_problems(&local, &dest, &dir, 0).unwrap().unwrap();
        assert_eq!((got.held, got.added), (6, 3));
        assert_eq!(
            std::fs::read_to_string(&dest).unwrap(),
            format!("{first}{second}")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A last line with no newline is still being written, so it is left for
    /// the next publish and does not stay in the share as a fragment.
    #[test]
    fn a_line_still_being_written_waits_for_the_next_publish() {
        let dir = crate::scratch::root("publish-problems-torn");
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("local.log");
        let dest = dir.join("problems.log");
        let whole = "2026-11-01T10:00:00+00:00  whole\n";
        let torn = "2026-11-02T10:00:00+00:00  half writ";
        std::fs::write(&local, format!("{whole}{torn}")).unwrap();
        let got = copy_problems(&local, &dest, &dir, 0).unwrap().unwrap();
        assert_eq!((got.held, got.added), (1, 1));
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), whole);
        std::fs::write(&local, format!("{whole}{torn}ten\n")).unwrap();
        let got = copy_problems(&local, &dest, &dir, 0).unwrap().unwrap();
        assert_eq!((got.held, got.added), (2, 1));
        assert_eq!(
            std::fs::read_to_string(&dest).unwrap(),
            format!("{whole}{torn}ten\n")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A shared log that ends without a newline is closed before a new entry
    /// follows it, so the entry is not glued onto its last line.
    #[test]
    fn a_shared_log_without_a_final_newline_is_closed_first() {
        let dir = crate::scratch::root("publish-problems-close");
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("local.log");
        let dest = dir.join("problems.log");
        let old = "2026-11-01T10:00:00+00:00  old";
        let new = "2026-11-02T10:00:00+00:00  new\n";
        std::fs::write(&dest, old).unwrap();
        std::fs::write(&local, new).unwrap();
        let got = copy_problems(&local, &dest, &dir, 0).unwrap().unwrap();
        assert_eq!((got.held, got.added), (2, 1));
        assert_eq!(
            std::fs::read_to_string(&dest).unwrap(),
            format!("{old}\n{new}")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A `problems.log.tmp` a crash left is removed even when nothing is
    /// added, or `git add` of the repo folder would push the half file.
    #[test]
    fn a_stale_problems_tmp_is_removed() {
        let dir = crate::scratch::root("publish-problems-tmp");
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("local.log");
        let dest = dir.join("problems.log");
        let line = "2026-11-01T10:00:00+00:00  one\n";
        std::fs::write(&local, line).unwrap();
        std::fs::write(&dest, line).unwrap();
        std::fs::write(dir.join("problems.log.tmp"), "half").unwrap();
        let got = copy_problems(&local, &dest, &dir, 0).unwrap().unwrap();
        assert_eq!((got.held, got.added), (1, 0));
        assert!(!dir.join("problems.log.tmp").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A shared log that exists but cannot be read fails the publish and is
    /// left as it was, rather than being replaced by the local log and losing
    /// the lines the local trim dropped.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_shared_log_fails_and_is_not_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::scratch::root("publish-problems-unreadable");
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("local.log");
        let dest = dir.join("problems.log");
        std::fs::write(&local, "2026-11-02T10:00:00+00:00  new\n").unwrap();
        std::fs::write(&dest, "2026-11-01T10:00:00+00:00  old\n").unwrap();
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o000)).unwrap();
        // A superuser reads through any mode, so there is nothing to refuse.
        let refused = std::fs::read(&dest).is_err();
        let result = copy_problems(&local, &dest, &dir, 0);
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o644)).unwrap();
        if refused {
            let err = format!("{:#}", result.unwrap_err());
            assert!(err.contains("shared problem log"), "{err}");
            assert_eq!(
                std::fs::read_to_string(&dest).unwrap(),
                "2026-11-01T10:00:00+00:00  old\n"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A log that changes between every pair of reads is not used, and one
    /// that holds still is, however many reads it took to settle.
    #[test]
    fn a_log_is_used_only_when_two_reads_agree() {
        let mut n = 0;
        let moving = settled(|| {
            n += 1;
            Ok(vec![n])
        });
        assert_eq!(moving.unwrap(), None);
        let mut reads = vec![vec![1], vec![2], vec![2], vec![2]].into_iter();
        let steady = settled(|| Ok(reads.next().unwrap()));
        assert_eq!(steady.unwrap(), Some(vec![2]));
    }

    #[test]
    fn a_relative_dir_is_refused_and_a_tilde_one_is_expanded() {
        let home = Path::new("/home/a");
        assert_eq!(
            expand_dir("~/Sync/t", home).unwrap(),
            Path::new("/home/a/Sync/t")
        );
        assert_eq!(expand_dir("/mnt/t", home).unwrap(), Path::new("/mnt/t"));
        let err = expand_dir("team/share", home).unwrap_err().to_string();
        assert!(
            err.contains("not an absolute path") && err.contains("~"),
            "{err}"
        );
    }

    /// The eval tab's lines: none with sharing off or nothing failed, and
    /// after a failure the cause with the last good publish, then the fix
    /// ending on `[p]` instead of `spoolway publish`. A good publish clears
    /// them, as it clears the failure from the record.
    #[test]
    fn the_tab_lines_name_the_failure_and_end_the_fix_on_p() {
        let (mut repo, _root_guard) = crate::commands::testutil::fixture("publish-tab-lines");
        let missing = repo.root.join("no-such-mount").join("team");
        let failure = |repo: &Repo| {
            let (cause, fix) = failure_of(repo, &anyhow::Error::msg(NotWritable(missing.clone())));
            Some(Failure {
                at: "2026-11-30T14:02:00Z".to_string(),
                cause,
                fix,
            })
        };
        Record {
            last_good: Some("2026-11-30T13:02:00Z".to_string()),
            failure: failure(&repo),
        }
        .write(&repo);
        assert_eq!(tab_lines(&repo), Vec::<String>::new(), "sharing is off");

        repo.config.shared.dir = missing.display().to_string();
        let at = |raw: &str| crate::clock::format_local(raw, "%H:%M").unwrap();
        let lines = tab_lines(&repo);
        assert_eq!(
            lines[0],
            format!(
                "publish failed {}: {} is not there. Last good publish {}.",
                at("2026-11-30T14:02:00Z"),
                missing.display(),
                at("2026-11-30T13:02:00Z")
            )
        );
        assert!(
            lines[1].starts_with("Mount the shared folder, or set [shared] dir in ")
                && lines[1].ends_with("overrides/config.toml, then press [p]."),
            "{lines:?}"
        );
        assert_eq!(lines.len(), 2, "{lines:?}");

        Record {
            last_good: Some("2026-11-30T15:00:00Z".to_string()),
            failure: None,
        }
        .write(&repo);
        assert_eq!(tab_lines(&repo), Vec::<String>::new(), "a good publish");
    }

    /// A publish started through `spawn` is waited for by `wait_all`, the
    /// wait a process makes before it exits. Fails without the list `spawn`
    /// keeps: `wait_all` returned at once and the publish had not finished.
    #[test]
    fn wait_all_waits_for_a_spawned_publish() {
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            done.store(true, Ordering::SeqCst);
        })
        .unwrap();
        wait_all(Duration::from_secs(10));
        assert!(finished.load(Ordering::SeqCst), "the exit did not wait");
    }

    /// A publish that never ends holds `wait_all` no longer than its limit.
    #[test]
    fn wait_all_does_not_wait_for_ever() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let running = spawn(move || {
            let _ = held.recv();
        })
        .unwrap();
        let waited = Instant::now();
        assert!(!wait_all(Duration::from_millis(100)));
        assert!(waited.elapsed() < Duration::from_secs(5));
        drop(release);
        assert!(running.wait(Duration::from_secs(10)), "released, it ended");
    }
}
