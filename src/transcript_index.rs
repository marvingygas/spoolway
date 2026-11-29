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
//! hide a transcript from the second one. It is trusted only while that
//! ledger still has a line for the session, or when no ledger could ever have
//! had one: a ledger a person deleted and set up again must bank what the old
//! one had, and a transcript with nothing to bank has nothing to lose.
//!
//! The skill markers and time span the eval tab shows for a session cost a
//! read of the file and only change when it does. They are stored per path
//! under a format version, so a change to how markers are found reads as no
//! entry rather than as an old answer. The index also answers which path
//! holds a session id's transcript, by looking through the paths it holds, so
//! a lane whose transcript it knows is found without walking the agent's
//! whole store.
//!
//! The index is only ever a shortcut. A missing, unreadable or corrupt file
//! reads as empty, a failed write is ignored, and two processes writing at
//! once lose at most one update. The cost of every one of those is the work
//! the index would have saved: a transcript read for a sweep or an eval load,
//! or a walk of the store for a lane lookup.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The file's name under the state root.
const FILE: &str = "transcript-index";

/// Where the index lives for the machine whose home is `home`.
pub fn file_in(home: &Path) -> PathBuf {
    crate::usage::state_root_in(home).join(FILE)
}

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

/// How the stored session reads were made. Raise it whenever the way skill
/// markers or the time span are found changes, so reads stored by an older
/// build are read again rather than believed.
const READ_VERSION: u32 = 1;

/// The skill markers and time span read off one transcript.
#[derive(Clone, Serialize, Deserialize)]
struct StoredRead {
    version: u32,
    skills: BTreeSet<String>,
    span: Option<(jiff::Timestamp, jiff::Timestamp)>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Entry {
    /// What the eval tab shows of the session, read off the transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read: Option<StoredRead>,
    /// The directory the session ran in, once read off the transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dir: Option<String>,
    #[serde(flatten)]
    stamp: Option<Stamp>,
    /// The projects whose ledger already carried everything this transcript
    /// held at `stamp`, and held a line for its session when it did.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    settled: BTreeSet<String>,
    /// The projects that found nothing to bank in this transcript at `stamp`
    /// and had no line for its session. A ledger can be recreated without
    /// that answer changing, so it is not tied to one.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    nothing: BTreeSet<String>,
}

/// The index, loaded once per sweep or eval read and written back once at its
/// end. Lane lookups in [`crate::usage`] keep their own copy in memory, which
/// they reload when the file's stamp changes, and never write.
#[derive(Default)]
pub struct TranscriptIndex {
    path: Option<PathBuf>,
    entries: BTreeMap<String, Entry>,
    seen: HashSet<String>,
    /// The store folders the walk covered, whose unseen entries are stale.
    walked: Vec<PathBuf>,
    dirty: bool,
}

impl TranscriptIndex {
    /// The index on disk, or an empty one when there is none to read.
    pub fn load() -> TranscriptIndex {
        TranscriptIndex::load_from(crate::usage::state_root().map(|root| root.join(FILE)))
    }

    /// The index file at `path`, which is where [`TranscriptIndex::save`]
    /// writes it back; an empty one when it cannot be read.
    pub fn load_from(path: Option<PathBuf>) -> TranscriptIndex {
        let entries = path
            .as_deref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        TranscriptIndex {
            path,
            entries,
            seen: HashSet::new(),
            walked: Vec::new(),
            dirty: false,
        }
    }

    /// Note that the walk found `path`, so [`TranscriptIndex::save`] keeps it.
    pub fn mark_seen(&mut self, path: &Path) {
        self.seen.insert(key(path));
    }

    /// Note that the store folder `root` was walked and each transcript found
    /// under it was passed to [`TranscriptIndex::mark_seen`], so
    /// [`TranscriptIndex::save`] may drop the paths under it that were not.
    ///
    /// Only a walked folder vouches for its own paths. A sweep that returned
    /// before the walk, or that never walks a lane transcript's folder, must
    /// not forget what it did not look at: another project's sweep marks
    /// those.
    pub fn mark_walked(&mut self, root: &Path) {
        self.walked.push(root.to_path_buf());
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
    ///
    /// `has_line` says whether that ledger has a line for the session now. A
    /// fact learned from a line is not believed without one, since a ledger
    /// that was deleted and started again has lost what it said.
    pub fn settled(&self, path: &Path, at: Stamp, project: &str, has_line: bool) -> bool {
        self.entries.get(&key(path)).is_some_and(|entry| {
            entry.stamp == Some(at)
                && (entry.nothing.contains(project)
                    || (has_line && entry.settled.contains(project)))
        })
    }

    /// The skill markers and time span stored for `path`, while the file still
    /// matches `at` and the read was made by the current format.
    #[allow(clippy::type_complexity)]
    pub fn session_read(
        &self,
        path: &Path,
        at: Stamp,
    ) -> Option<(BTreeSet<String>, Option<(jiff::Timestamp, jiff::Timestamp)>)> {
        let entry = self.entries.get(&key(path))?;
        let read = entry.read.as_ref()?;
        if entry.stamp != Some(at) || read.version != READ_VERSION {
            return None;
        }
        Some((read.skills.clone(), read.span))
    }

    /// Store the markers and span read off `path` while it looked like `at`,
    /// in place of any read stored for another state of the file.
    pub fn record_session_read(
        &mut self,
        path: &Path,
        at: Stamp,
        skills: &BTreeSet<String>,
        span: Option<(jiff::Timestamp, jiff::Timestamp)>,
    ) {
        self.entry_at(path, at).read = Some(StoredRead {
            version: READ_VERSION,
            skills: skills.clone(),
            span,
        });
    }

    /// The most recently modified path under `root` whose file stem `keep`
    /// accepts and that still exists, for finding a session's transcript
    /// without walking the store.
    ///
    /// Existence is checked here, so an entry for a file that moved or was
    /// cleaned up is passed over and the caller walks as it would without the
    /// index.
    pub fn find(&self, root: &Path, keep: impl Fn(&str) -> bool) -> Option<PathBuf> {
        let mut best: Option<((u64, u32), PathBuf)> = None;
        for (path, entry) in &self.entries {
            let Some(stamp) = entry.stamp else { continue };
            let path = Path::new(path);
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if path.extension().is_none_or(|ext| ext != "jsonl")
                || !path.starts_with(root)
                || !keep(stem)
            {
                continue;
            }
            let at = (stamp.mtime_s, stamp.mtime_ns);
            if best.as_ref().is_none_or(|(prev, _)| at > *prev) && path.is_file() {
                best = Some((at, path.to_path_buf()));
            }
        }
        best.map(|(_, path)| path)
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
    /// failed. `has_line` is whether the project's ledger then has a line for
    /// the session. Without one there was nothing to bank in the file, which
    /// holds for any ledger.
    pub fn record_settled(&mut self, path: &Path, at: Stamp, project: &str, has_line: bool) {
        let entry = self.entry_at(path, at);
        let set = if has_line {
            &mut entry.settled
        } else {
            &mut entry.nothing
        };
        set.insert(project.to_string());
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
    /// A path outside every walked folder is kept while its file exists, so
    /// the index cannot grow without bound on lane transcripts of a kind the
    /// walk does not cover. Written to a temporary file and renamed, so a
    /// reader never sees half an index.
    pub fn save(mut self) {
        if !self.walked.is_empty() {
            let before = self.entries.len();
            let (seen, walked) = (&self.seen, &self.walked);
            self.entries.retain(|path, _| {
                seen.contains(path)
                    || (!walked.iter().any(|root| Path::new(path).starts_with(root))
                        && Path::new(path).exists())
            });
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
        index.record_settled(path, old, "p", true);

        assert_eq!(index.dir(path, old), Some(PathBuf::from("/work")));
        assert!(index.settled(path, old, "p", true));
        assert!(!index.settled(path, old, "other", true), "per project");
        assert_eq!(index.dir(path, grown), None);
        assert!(!index.settled(path, grown, "p", true));

        index.record_dir(path, grown, Path::new("/elsewhere"));
        assert!(!index.settled(path, grown, "p", true), "starts empty");
    }

    /// A fact learned from a ledger line is not believed once the ledger has
    /// lost its line for the session, and one learned with no line to begin
    /// with is believed whatever the ledger holds.
    #[test]
    fn a_settled_fact_needs_the_ledger_line_it_was_learned_from() {
        let path = Path::new("/store/a.jsonl");
        let at = Stamp::new(10, UNIX_EPOCH + std::time::Duration::from_secs(5)).unwrap();
        let mut index = TranscriptIndex::default();
        index.record_settled(path, at, "banked", true);
        index.record_settled(path, at, "empty", false);

        assert!(index.settled(path, at, "banked", true));
        assert!(
            !index.settled(path, at, "banked", false),
            "ledger recreated"
        );
        assert!(index.settled(path, at, "empty", false));
        assert!(index.settled(path, at, "empty", true));
    }

    /// Saving forgets the paths a walked folder no longer holds and keeps
    /// every path outside the walked folders while its file exists, so one
    /// project's sweep does not drop what another project's own marks.
    #[test]
    fn save_forgets_only_what_its_walk_covered() {
        let dir = crate::scratch::root("transcript-index-prune");
        let walked = dir.join("walked");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&walked).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let kept_outside = outside.join("lane.jsonl");
        std::fs::write(&kept_outside, "{}\n").unwrap();
        let (found, gone) = (walked.join("found.jsonl"), walked.join("gone.jsonl"));
        let deleted = outside.join("deleted.jsonl");
        let at = Stamp::new(1, UNIX_EPOCH + std::time::Duration::from_secs(5)).unwrap();

        let file = dir.join("transcript-index");
        let mut index = TranscriptIndex {
            path: Some(file.clone()),
            ..TranscriptIndex::default()
        };
        for path in [&found, &gone, &kept_outside, &deleted] {
            index.record_dir(path, at, Path::new("/work"));
        }
        index.mark_walked(&walked);
        index.mark_seen(&found);
        index.save();

        let saved: BTreeMap<String, serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let paths: Vec<&str> = saved.keys().map(String::as_str).collect();
        let mut want = vec![found.to_str().unwrap(), kept_outside.to_str().unwrap()];
        want.sort();
        assert_eq!(paths, want);

        std::fs::remove_dir_all(&dir).ok();
    }
}
