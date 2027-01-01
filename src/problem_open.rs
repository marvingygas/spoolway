//! The conditions the problem log has written a line for and not yet closed.
//!
//! An event is written each time it happens. A condition holds across passes,
//! such as a queue file that does not parse, so the log carries one line when
//! it first appears and one when it is gone. This module keeps what lies
//! between: `problems-open.json` in the project home, one entry per open
//! condition, keyed by its kind and fields. The key never holds the sentence,
//! because a sentence may carry a number that changes every pass, and such a
//! condition would open again each time.
//!
//! The file lives in the project home, not in memory, so a dispatcher that
//! restarts, and the dispatcher that follows one that died, find the
//! conditions already open instead of writing their lines again.
//!
//! More than one process may change the file: two dispatchers that overlap
//! while one hands over to the next, for one. Every change takes the same
//! kind of lock the ledger uses, reads the file again under it, and writes
//! through a temp file and a rename. A reader therefore sees the old file or
//! the new one, never half of either, and two writers cannot lose an entry.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::problem_log::{Kind, Problem};
use crate::repo::Repo;

/// One open condition: when it first appeared, and how many passes saw it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Entry {
    kind: String,
    fields: Vec<(String, String)>,
    /// Seconds since the epoch.
    since: i64,
    passes: u64,
}

/// The open conditions, by [`key`].
type Open = BTreeMap<String, Entry>;

/// What identifies a condition: its kind and fields, in the order written.
fn key(kind: Kind, fields: &[(String, String)]) -> String {
    let mut key = kind.as_str().to_string();
    for (name, value) in fields {
        key.push_str(&format!(" {name}={value}"));
    }
    key
}

/// Whether a pass raises `kind` itself, so that a pass that does not raise
/// it again may close it. The config kinds come from a reload, not a pass,
/// and are closed by the reload that succeeds. `git.fetch-failed` comes from
/// a fetch, which only some passes make, and is closed by the next one that
/// succeeds, or by [`clear_unwanted`] once no task is left to fetch its base.
/// `model.unpriced` comes from banking a lane's spend, which a pass does only
/// when a lane finishes, and is closed by the next row of that model that has
/// a price, or by [`clear_where`] once the config prices the model.
/// `config.broken`, `config.retired-key` and `doctor.finding` come from a
/// command's own load or from the warnings gate before a start, and the next
/// command or gate that no longer meets the trouble closes them.
/// `publish.failed` comes from a publish, and a good publish closes it.
pub fn raised_by_pass(kind: Kind) -> bool {
    kind.is_condition()
        && !matches!(
            kind,
            Kind::ConfigReloadFailed
                | Kind::ConfigRecordFailed
                | Kind::GitFetchFailed
                | Kind::ModelUnpriced
                | Kind::ConfigBroken
                | Kind::ConfigRetiredKey
                | Kind::DoctorFinding
                | Kind::PublishFailed
        )
}

/// Settles the conditions one pass raised. A condition not yet open writes
/// its line. One already open is only counted. Every open condition of a kind
/// a pass raises, which this pass did not raise, is closed with its
/// `cleared` line, and that includes one a dispatcher that is gone left open.
/// Events in `raised` are ignored.
pub fn settle_pass(repo: &Repo, raised: &[Problem]) {
    settle_pass_at(repo, raised, now());
}

fn settle_pass_at(repo: &Repo, raised: &[Problem], now: i64) {
    // One entry per key, the first raise winning: a pass that raises one key
    // twice has been seen by one pass, and would otherwise count twice.
    let mut seen: BTreeMap<String, &Problem> = BTreeMap::new();
    for problem in raised.iter().filter(|p| p.kind().is_condition()) {
        seen.entry(key(problem.kind(), problem.fields()))
            .or_insert(problem);
    }
    update(repo, |open, lines| {
        for (key, problem) in &seen {
            match open.get_mut(key) {
                Some(entry) => entry.passes += 1,
                None => {
                    open.insert(
                        key.clone(),
                        Entry {
                            kind: problem.kind().as_str().to_string(),
                            fields: problem.fields().to_vec(),
                            since: now,
                            passes: 1,
                        },
                    );
                    lines.push((*problem).clone());
                }
            }
        }
        close(open, lines, now, |kind, key| {
            raised_by_pass(kind) && !seen.contains_key(key)
        });
    });
}

/// Opens `problem`, a condition no pass raises, unless it is open already.
/// It opens with no pass counted: [`count_open`] counts the passes that see
/// it, this one included. One that is open already costs a read and no
/// write: an unpriced model raises it for every ledger row.
pub fn raise(repo: &Repo, problem: &Problem) {
    if !problem.kind().is_condition() {
        crate::problem_log::append(repo, problem);
        return;
    }
    let key = key(problem.kind(), problem.fields());
    if any_open(repo, |open, _| open == key) {
        return;
    }
    update(repo, |open, lines| {
        if let std::collections::btree_map::Entry::Vacant(slot) = open.entry(key) {
            slot.insert(Entry {
                kind: problem.kind().as_str().to_string(),
                fields: problem.fields().to_vec(),
                since: now(),
                passes: 0,
            });
            lines.push(problem.clone());
        }
    });
}

/// Counts one pass against every open condition of `kinds`. Called once per
/// pass for the kinds [`raise`] opens, which nothing re-raises while they
/// hold, so that the `cleared` line's `passes=` says how many passes saw them.
pub fn count_open(repo: &Repo, kinds: &[Kind]) {
    update(repo, |open, _| {
        for entry in open.values_mut() {
            if Kind::from_name(&entry.kind).is_some_and(|kind| kinds.contains(&kind)) {
                entry.passes += 1;
            }
        }
    });
}

/// Closes the open condition of `kind` with exactly these `fields`, writing
/// its `cleared` line. Nothing happens when it is not open.
pub fn clear(repo: &Repo, kind: Kind, fields: &[(String, String)]) {
    let wanted = key(kind, fields);
    if !any_open(repo, |found, _| found == wanted) {
        return;
    }
    update(repo, |open, lines| {
        close(open, lines, now(), |_, found| found == wanted);
    });
}

/// Closes each open condition of `kind` whose `field` value `keep` does not
/// list, writing its `cleared` line. `keep` is asked only when a condition of
/// `kind` is open, and under the lock. It answers `None` when it cannot say,
/// and then nothing is closed.
///
/// For a condition that only a later success closes, and that has no way out
/// once nothing is left to succeed.
pub fn clear_unwanted(
    repo: &Repo,
    kind: Kind,
    field: &str,
    keep: impl FnOnce() -> Option<std::collections::BTreeSet<String>>,
) {
    // Read first, as [`clear_kind`] does: a command that loads the setup asks
    // this every time, and taking the lock to rewrite a file that holds
    // nothing of the kind would be a write per command.
    if !any_open(repo, |_, entry| Kind::from_name(&entry.kind) == Some(kind)) {
        return;
    }
    update(repo, |open, lines| {
        let of_kind: Vec<(&String, &Entry)> = open
            .iter()
            .filter(|(_, entry)| Kind::from_name(&entry.kind) == Some(kind))
            .collect();
        if of_kind.is_empty() {
            return;
        }
        let Some(keep) = keep() else { return };
        let unwanted: Vec<String> = of_kind
            .into_iter()
            .filter(|(_, entry)| {
                entry
                    .fields
                    .iter()
                    .any(|(name, value)| name == field && !keep.contains(value))
            })
            .map(|(key, _)| key.clone())
            .collect();
        close(open, lines, now(), |_, key| {
            unwanted.iter().any(|u| u == key)
        });
    });
}

/// Closes each open condition of `kind` whose `field` value `done` says is
/// over, writing its `cleared` line. For a condition that a change outside
/// any pass settles, such as a price added to the config.
pub fn clear_where(repo: &Repo, kind: Kind, field: &str, done: impl Fn(&str) -> bool) {
    let over = |entry: &Entry| {
        Kind::from_name(&entry.kind) == Some(kind)
            && entry
                .fields
                .iter()
                .any(|(name, value)| name == field && done(value))
    };
    if !any_open(repo, |_, entry| over(entry)) {
        return;
    }
    update(repo, |open, lines| {
        let ended: Vec<String> = open
            .iter()
            .filter(|(_, entry)| over(entry))
            .map(|(key, _)| key.clone())
            .collect();
        close(open, lines, now(), |_, key| ended.iter().any(|e| e == key));
    });
}

/// Closes every open condition of `kind`, writing a `cleared` line for each.
pub fn clear_kind(repo: &Repo, kind: Kind) {
    // Read first, as [`clear`] does: a command that loads a good config asks
    // this every time, and a rewrite of a file that holds nothing of the kind
    // would be a write per command.
    if !any_open(repo, |_, entry| Kind::from_name(&entry.kind) == Some(kind)) {
        return;
    }
    update(repo, |open, lines| {
        close(open, lines, now(), |found, _| found == kind);
    });
}

/// Removes each entry `closes` says is over, and queues its `cleared` line.
/// An entry whose kind this version does not know stays: it cannot be
/// written as a line, and a newer version still owns it.
fn close(open: &mut Open, lines: &mut Vec<Problem>, now: i64, closes: impl Fn(Kind, &str) -> bool) {
    let gone: Vec<String> = open
        .iter()
        .filter(|(key, entry)| {
            Kind::from_name(&entry.kind).is_some_and(|kind| closes(kind, key.as_str()))
        })
        .map(|(key, _)| key.clone())
        .collect();
    for key in gone {
        let Some(entry) = open.remove(&key) else {
            continue;
        };
        let Some(kind) = Kind::from_name(&entry.kind) else {
            continue;
        };
        let lasted = lasted(now.saturating_sub(entry.since));
        lines.push(Problem::cleared(kind, &entry.fields, &lasted, entry.passes));
    }
}

/// A duration the way the log reads it: `45s`, `43m`, `1h0m`, `2d3h`.
fn lasted(secs: i64) -> String {
    let secs = secs.max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h{}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d{}h", secs / 86400, secs % 86400 / 3600),
    }
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// Whether any open condition satisfies `found`, given its key, read without
/// the lock. For the callers that close a condition and are asked far more
/// often than one is open, such as a ledger append: they skip [`update`]'s
/// lock, stale-file sweep and two-fsync rewrite when there is nothing to
/// close. A condition raised after this read is closed by the next call.
fn any_open(repo: &Repo, found: impl Fn(&str, &Entry) -> bool) -> bool {
    read(&repo.problems_open_file())
        .iter()
        .any(|(key, entry)| found(key, entry))
}

/// Reads the open conditions under the lock, lets `change` edit them and say
/// which lines to write, saves them, and only then appends the lines. The
/// state goes first: a save that fails leaves the lines unwritten and the
/// conditions as they were, so the next pass tries the same change again
/// rather than writing a line twice.
///
/// A lock held past its wait, or a file that cannot be written, ends the
/// call with nothing changed. Like every write to the log, this never stops
/// a pass.
fn update(repo: &Repo, change: impl FnOnce(&mut Open, &mut Vec<Problem>)) {
    let path = repo.problems_open_file();
    let lock_path = path.with_extension("lock");
    let Ok(_lock) = crate::lock::LedgerLock::acquire(&lock_path) else {
        return;
    };
    // A dispatcher killed between its write and the rename leaves its temp
    // file behind, and nothing else looks in the home for it.
    if let Some(home) = path.parent() {
        crate::task::sweep_stale_tmp(home);
    }
    let mut open = read(&path);
    let mut lines = Vec::new();
    change(&mut open, &mut lines);
    if write(&path, &open).is_err() {
        return;
    }
    for line in &lines {
        crate::problem_log::append(repo, line);
    }
}

/// The open conditions in `path`. A missing file is none. A file that does
/// not parse is none too: the conditions raised again are written once more,
/// which costs a duplicate line, where refusing to run would cost the
/// problem log its conditions for good.
fn read(path: &Path) -> Open {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Writes through a temp file and a rename, so no reader sees a partial
/// file. The temp file is named the way [`crate::task::sweep_stale_tmp`]
/// sweeps.
fn write(path: &Path, open: &Open) -> anyhow::Result<()> {
    let json = serde_json::to_string_pretty(open)?;
    crate::task::write_atomic(path, json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn fixture(name: &str) -> Repo {
        let base = crate::scratch::root(name).to_path_buf();
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            root: base.clone(),
            checkout: base.clone(),
            config: Config::default(),
            home: base.join("proj-abc"),
        }
    }

    fn log(repo: &Repo) -> Vec<String> {
        std::fs::read_to_string(crate::problem_log::path(repo))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn unparsable(file: &str, cause: &str) -> Problem {
        Problem::new(Kind::TaskUnparsable, cause).field("file", file)
    }

    /// A condition raised by many passes writes its line once. The sentence
    /// changes between passes and is not part of the key.
    #[test]
    fn a_lasting_condition_writes_one_line() {
        let repo = fixture("problem-open-once");
        for n in 0..5 {
            settle_pass_at(&repo, &[unparsable("a.md", &format!("line {n}"))], 1000 + n);
        }
        let lines = log(&repo);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("  task.unparsable  v="), "{}", lines[0]);
        assert!(lines[0].ends_with("line 0"), "{}", lines[0]);
    }

    /// One key raised twice in a pass is one pass seen.
    #[test]
    fn a_key_raised_twice_in_one_pass_counts_once() {
        let repo = fixture("problem-open-twice");
        let twice = [unparsable("a.md", "bad"), unparsable("a.md", "bad")];
        settle_pass_at(&repo, &twice, 1000);
        settle_pass_at(&repo, &[], 1060);
        let lines = log(&repo);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].contains(" passes=1  cleared"), "{}", lines[1]);
    }

    /// A pass that stops raising the condition writes the closing line with
    /// the same fields, how long it lasted and how many passes saw it.
    #[test]
    fn a_condition_that_stops_writes_a_cleared_line() {
        let repo = fixture("problem-open-cleared");
        settle_pass_at(&repo, &[unparsable("a.md", "bad")], 1000);
        settle_pass_at(&repo, &[unparsable("a.md", "bad")], 1010);
        settle_pass_at(&repo, &[], 1000 + 43 * 60);
        let lines = log(&repo);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[1].ends_with(" file=a.md lasted=43m passes=2  cleared"),
            "{}",
            lines[1]
        );
        settle_pass_at(&repo, &[], 5000);
        assert_eq!(
            log(&repo).len(),
            2,
            "nothing is open, so nothing is written"
        );
    }

    /// An unpriced model stays open across passes that bank nothing: no pass
    /// raises it, so closing it on the pass after it opened would write a
    /// `cleared` line for a model that still has no price.
    #[test]
    fn an_unpriced_model_stays_open_until_a_priced_row_clears_it() {
        let repo = fixture("problem-open-unpriced");
        let unpriced = Problem::new(Kind::ModelUnpriced, "no price").field("model", "m-1");
        raise(&repo, &unpriced);
        settle_pass_at(&repo, &[], 2000);
        settle_pass_at(&repo, &[], 3000);
        assert_eq!(log(&repo).len(), 1, "{:?}", log(&repo));

        clear(&repo, Kind::ModelUnpriced, unpriced.fields());
        let lines = log(&repo);
        assert!(lines[1].ends_with("  cleared"), "{lines:?}");
    }

    /// Which file sits at `path`. A rewrite renames a new file into place,
    /// so it changes even when the bytes do not.
    #[cfg(unix)]
    fn file_id(path: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).unwrap().ino()
    }

    /// Clearing a condition that is not open leaves the state file alone: a
    /// priced ledger row asks for it, and that is every row. Fails while a
    /// clear takes the lock and rewrites the file whether or not it closes
    /// anything.
    #[cfg(unix)]
    #[test]
    fn clearing_what_is_not_open_writes_nothing() {
        let repo = fixture("problem-open-clear-nothing");
        let fields = [("model".to_string(), "m-1".to_string())];
        clear(&repo, Kind::ModelUnpriced, &fields);
        clear_where(&repo, Kind::ModelUnpriced, "model", |_| true);
        assert!(!repo.problems_open_file().exists());

        raise(
            &repo,
            &Problem::new(Kind::ModelUnpriced, "no price").field("model", "m-2"),
        );
        let written = file_id(&repo.problems_open_file());
        clear(&repo, Kind::ModelUnpriced, &fields);
        clear_where(&repo, Kind::ModelUnpriced, "model", |model| model == "m-1");
        assert_eq!(file_id(&repo.problems_open_file()), written);
    }

    /// Raising a condition that is open already leaves the state file alone:
    /// an unpriced model raises it for every ledger row. Fails while a raise
    /// takes the lock and rewrites the file whether or not it opens anything.
    #[cfg(unix)]
    #[test]
    fn raising_what_is_open_writes_nothing() {
        let repo = fixture("problem-open-raise-open");
        let unpriced = Problem::new(Kind::ModelUnpriced, "no price").field("model", "m-1");
        raise(&repo, &unpriced);
        let written = file_id(&repo.problems_open_file());
        raise(&repo, &unpriced);
        assert_eq!(file_id(&repo.problems_open_file()), written);
        assert_eq!(log(&repo).len(), 1, "{:?}", log(&repo));
    }

    /// A condition closed by its fields closes only the one with those fields:
    /// two bases that failed to fetch are two conditions, and a good fetch of
    /// one leaves the other open.
    #[test]
    fn clearing_by_fields_closes_only_that_condition() {
        let repo = fixture("problem-open-clear-key");
        let failed = |base: &str| Problem::new(Kind::GitFetchFailed, "offline").field("base", base);
        raise(&repo, &failed("main"));
        raise(&repo, &failed("plan/live"));
        // A pass that raises neither leaves them open: a fetch is not made by
        // every pass.
        settle_pass_at(&repo, &[], 2000);
        assert_eq!(log(&repo).len(), 2, "{:?}", log(&repo));

        clear(&repo, Kind::GitFetchFailed, failed("main").fields());
        let lines = log(&repo);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[2].contains("git.fetch-failed")
                && lines[2].contains("base=main")
                && lines[2].ends_with("  cleared"),
            "{}",
            lines[2]
        );
        clear(&repo, Kind::GitFetchFailed, failed("main").fields());
        assert_eq!(log(&repo).len(), 3, "already closed, so nothing is written");
        clear_kind(&repo, Kind::GitFetchFailed);
        assert_eq!(log(&repo).len(), 4, "the other base was still open");
    }

    /// A later dispatcher reads the file instead of writing the line again,
    /// and its first pass closes a condition whose cause went away while
    /// nothing ran.
    #[test]
    fn a_restart_reads_the_open_file_and_closes_what_went_away() {
        let repo = fixture("problem-open-restart");
        settle_pass_at(
            &repo,
            &[unparsable("a.md", "bad"), unparsable("b.md", "bad")],
            1000,
        );
        assert_eq!(log(&repo).len(), 2);
        settle_pass_at(&repo, &[unparsable("a.md", "bad")], 1060);
        let lines = log(&repo);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[2].contains(" file=b.md lasted=1m passes=1  cleared"),
            "{}",
            lines[2]
        );
        assert!(repo.problems_open_file().exists());
    }

    /// Events are not conditions: each one writes its own line, and settling
    /// a pass leaves them out of the open file.
    #[test]
    fn an_event_is_not_kept_open() {
        let repo = fixture("problem-open-event");
        let event = Problem::new(Kind::PassFailed, "boom");
        settle_pass_at(&repo, &[event.clone(), event], 1000);
        assert!(log(&repo).is_empty());
        let open = read(&repo.problems_open_file());
        assert!(open.is_empty(), "{open:?}");
    }

    /// A condition no pass raises stays open across a pass until the reload
    /// that fixed it clears it.
    #[test]
    fn a_config_condition_is_closed_only_by_its_own_kind() {
        let repo = fixture("problem-open-config");
        let broken = Problem::new(Kind::ConfigReloadFailed, "did not reload");
        raise(&repo, &broken);
        raise(&repo, &broken);
        settle_pass_at(&repo, &[], 2000);
        assert_eq!(log(&repo).len(), 1);
        clear_kind(&repo, Kind::ConfigReloadFailed);
        let lines = log(&repo);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].contains("config.reload-failed"), "{}", lines[1]);
        assert!(lines[1].ends_with("  cleared"), "{}", lines[1]);
    }

    /// A condition a reload opens counts each pass that finds it open.
    #[test]
    fn a_config_condition_counts_the_passes_that_see_it() {
        let repo = fixture("problem-open-config-passes");
        let kinds = [Kind::ConfigReloadFailed];
        raise(&repo, &Problem::new(Kind::ConfigReloadFailed, "bad"));
        count_open(&repo, &kinds);
        count_open(&repo, &kinds);
        count_open(&repo, &kinds);
        clear_kind(&repo, Kind::ConfigReloadFailed);
        let lines = log(&repo);
        assert!(lines[1].contains(" passes=3  cleared"), "{}", lines[1]);
    }

    /// A command that finds nothing of a kind open does not touch the file
    /// that holds the open conditions. Fails before the read: the call took
    /// the lock and wrote `problems-open.json` on every command.
    #[test]
    fn clearing_a_kind_that_is_not_open_writes_nothing() {
        let repo = fixture("problem-open-clear-unwanted-idle");
        std::fs::create_dir_all(repo.home()).unwrap();
        clear_unwanted(&repo, Kind::ConfigRetiredKey, "key", || {
            Some(Default::default())
        });
        assert!(!repo.problems_open_file().exists());
        raise(&repo, &Problem::new(Kind::ConfigReloadFailed, "bad"));
        let before = std::fs::read_to_string(repo.problems_open_file()).unwrap();
        clear_unwanted(&repo, Kind::ConfigRetiredKey, "key", || {
            Some(Default::default())
        });
        assert_eq!(
            std::fs::read_to_string(repo.problems_open_file()).unwrap(),
            before
        );
    }

    /// A killed writer's temp file is gone after the next change.
    #[test]
    fn a_dead_writers_temp_file_is_swept() {
        let repo = fixture("problem-open-sweep");
        std::fs::create_dir_all(repo.home()).unwrap();
        let stale = repo.home().join(".problems-open.json.4294967290-0.tmp");
        std::fs::write(&stale, "x").unwrap();
        settle_pass_at(&repo, &[unparsable("a.md", "bad")], 1000);
        assert!(!stale.exists());
    }

    /// Durations read the way the log draws them.
    #[test]
    fn a_duration_reads_in_its_two_largest_units() {
        assert_eq!(lasted(45), "45s");
        assert_eq!(lasted(43 * 60), "43m");
        assert_eq!(lasted(3600), "1h0m");
        assert_eq!(lasted(3600 + 5 * 60 + 9), "1h5m");
        assert_eq!(lasted(2 * 86400 + 3 * 3600), "2d3h");
    }
}
