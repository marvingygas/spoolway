//! What the usage sweep has learned about each agent transcript, kept on disk
//! so a later sweep does not open the file to learn it again.
//!
//! A sweep walks every transcript a watched agent has written on the machine.
//! Two questions about one of them cost a read of the file: which directory
//! the session ran in, and whether it holds spend its project has not banked
//! yet. The first answer never changes for a path. The second only changes
//! when the file does. So the index remembers both, per path, together with
//! the size and modification time the file had when they were learned. An
//! entry counts only while the file still has that size and time, which is
//! how a transcript replaced at the same path, or grown since, is read afresh.
//!
//! The file lives under [`crate::usage::state_root`] because a transcript's
//! directory is a fact about the machine, not about one project. A project's
//! own ledger decides what is banked, so the "nothing left to bank" answer is
//! kept per project: two projects that both watch a directory would otherwise
//! hide a transcript from the second one.
//!
//! The index is only ever a shortcut. A missing, unreadable or corrupt file
//! reads as empty, a failed write is ignored, and two processes writing at
//! once lose at most one update. The cost of every one of those is a file read
//! the sweep would have made without the index.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The file's name under the state root.
const FILE: &str = "transcript-index";

/// The size and modification time a transcript had when it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    size: u64,
    mtime_s: u64,
    mtime_ns: u32,
}

impl Stamp {
    /// The stamp of the file at `path`, or `None` when it cannot be read.
    ///
    /// Taken **before** the file is opened, so that a line written while the
    /// sweep reads it leaves a stamp that no longer matches and is read again
    /// on the next sweep.
    pub fn of(path: &Path) -> Option<Stamp> {
        let meta = std::fs::metadata(path).ok()?;
        Stamp::new(meta.len(), meta.modified().ok()?)
    }

    /// A stamp from a size and a modification time read elsewhere, for a
    /// session whose change is the newest of several files.
    pub fn new(size: u64, mtime: SystemTime) -> Option<Stamp> {
        let since = mtime.duration_since(UNIX_EPOCH).ok()?;
        Some(Stamp {
            size,
            mtime_s: since.as_secs(),
            mtime_ns: since.subsec_nanos(),
        })
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Entry {
    /// The directory the session ran in, once read off the transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dir: Option<String>,
    #[serde(flatten)]
    stamp: Option<Stamp>,
    /// The projects whose ledger already carried everything this transcript
    /// held at `stamp`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    settled: BTreeSet<String>,
}

/// The index, loaded once per sweep and written back once at its end.
#[derive(Default)]
pub struct TranscriptIndex {
    path: Option<PathBuf>,
    entries: BTreeMap<String, Entry>,
    seen: HashSet<String>,
    walked: bool,
    dirty: bool,
}

impl TranscriptIndex {
    /// The index on disk, or an empty one when there is none to read.
    pub fn load() -> TranscriptIndex {
        let path = crate::usage::state_root().map(|root| root.join(FILE));
        let entries = path
            .as_deref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        TranscriptIndex {
            path,
            entries,
            seen: HashSet::new(),
            walked: false,
            dirty: false,
        }
    }

    /// Note that the walk found `path`, so [`TranscriptIndex::save`] keeps it.
    pub fn mark_seen(&mut self, path: &Path) {
        self.seen.insert(key(path));
    }

    /// Note that every store was walked and each transcript found was passed
    /// to [`TranscriptIndex::mark_seen`], so [`TranscriptIndex::save`] may
    /// drop the paths that were not. Without it a sweep that returned before
    /// the walk would forget every transcript it never looked at.
    pub fn mark_walked(&mut self) {
        self.walked = true;
    }

    /// The directory recorded for `path`, while the file still matches `at`.
    pub fn dir(&self, path: &Path, at: Stamp) -> Option<PathBuf> {
        let entry = self.entries.get(&key(path))?;
        if entry.stamp != Some(at) {
            return None;
        }
        entry.dir.as_deref().map(PathBuf::from)
    }

    /// Whether `project`'s ledger already held everything in `path` at `at`.
    pub fn settled(&self, path: &Path, at: Stamp, project: &str) -> bool {
        self.entries
            .get(&key(path))
            .is_some_and(|entry| entry.stamp == Some(at) && entry.settled.contains(project))
    }

    /// Record the directory read off `path` while it looked like `at`.
    pub fn record_dir(&mut self, path: &Path, at: Stamp, dir: &Path) {
        let entry = self.entry_at(path, at);
        entry.dir = Some(dir.to_string_lossy().into_owned());
    }

    /// Record that `project` has banked all of `path` as it looked like `at`.
    ///
    /// Call it only once the line is in the ledger, or the bank found nothing
    /// to add: a record made before the append would hide spend whose append
    /// failed.
    pub fn record_settled(&mut self, path: &Path, at: Stamp, project: &str) {
        let entry = self.entry_at(path, at);
        entry.settled.insert(project.to_string());
    }

    /// The entry for `path` at `at`, starting a fresh one when what is held
    /// was learned from a different file state.
    fn entry_at(&mut self, path: &Path, at: Stamp) -> &mut Entry {
        self.dirty = true;
        let entry = self.entries.entry(key(path)).or_default();
        if entry.stamp != Some(at) {
            *entry = Entry {
                stamp: Some(at),
                ..Entry::default()
            };
        }
        entry
    }

    /// Write the index back, without the paths the walk no longer found.
    ///
    /// Written to a temporary file and renamed, so a reader never sees half
    /// an index.
    pub fn save(mut self) {
        if self.walked {
            let before = self.entries.len();
            let seen = &self.seen;
            self.entries.retain(|path, _| seen.contains(path));
            self.dirty |= self.entries.len() != before;
        }
        if !self.dirty {
            return;
        }
        let Some(path) = &self.path else {
            return;
        };
        if let Ok(text) = serde_json::to_string(&self.entries) {
            let _ = crate::task::write_atomic(path, text);
        }
    }
}

fn key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An entry stops counting the moment the file's size or time moves, and
    /// a record made against the new state starts from nothing.
    #[test]
    fn an_entry_counts_only_while_the_file_matches() {
        let path = Path::new("/store/a.jsonl");
        let old = Stamp::new(10, UNIX_EPOCH + std::time::Duration::from_secs(5)).unwrap();
        let grown = Stamp::new(20, UNIX_EPOCH + std::time::Duration::from_secs(5)).unwrap();
        let mut index = TranscriptIndex::default();
        index.record_dir(path, old, Path::new("/work"));
        index.record_settled(path, old, "p");

        assert_eq!(index.dir(path, old), Some(PathBuf::from("/work")));
        assert!(index.settled(path, old, "p"));
        assert!(!index.settled(path, old, "other"), "settled is per project");
        assert_eq!(index.dir(path, grown), None);
        assert!(!index.settled(path, grown, "p"));

        index.record_dir(path, grown, Path::new("/elsewhere"));
        assert!(!index.settled(path, grown, "p"), "a new state starts empty");
    }
}
