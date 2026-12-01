//! What tells a file from the version a cache parsed, shared by every reader
//! that keeps a parsed file between two readings.
//!
//! The board reads once a second, and almost nothing on disk changes between
//! two readings. So the pipeline snapshot, the pipeline files, `config.toml`,
//! `lanes.json`, the lane alias file and the job stores are each kept after
//! they are parsed, and read again only when their [`Stamp`] differs. This
//! module holds the stamp, the lock helper every such cache takes, and the
//! test-only counters that let a test say what a second reading parsed.

use std::path::Path;
use std::sync::Mutex;
use std::time::SystemTime;

/// What tells a file from the version a cache parsed: its size, its
/// modification time and, where the platform has them, its inode and its
/// change time.
///
/// A tool can set the modification time back, so an in-place rewrite that
/// keeps the size and restores the time would pass for the old file. The
/// change time cannot be set back: it moves on every content write, rename
/// and permission change. That last one matters because a file that was
/// unreadable when it was cached, and was fixed with `chmod`, changes neither
/// size nor modification time. The inode adds the editor that saves by
/// renaming a new file into place. Where the platform has no change time, an
/// edit that keeps the size and the modification time is missed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    inode: Option<u64>,
    changed: Option<(i64, i64)>,
}

/// `path`'s [`Stamp`], or `None` when it cannot be read. A link is followed,
/// since a `config.toml` linked into a dotfiles folder is edited at its target.
pub(crate) fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let (inode, changed) = {
        use std::os::unix::fs::MetadataExt;
        (Some(meta.ino()), Some((meta.ctime(), meta.ctime_nsec())))
    };
    #[cfg(not(unix))]
    let (inode, changed) = (None, None);
    Some(Stamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        inode,
        changed,
    })
}

/// A lock held for the length of one lookup. A reader that panicked holding it
/// leaves a cache that is merely stale, which the next stamp check catches.
pub(crate) fn held<T>(cache: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    cache.lock().unwrap_or_else(|e| e.into_inner())
}

/// How many times each cached read went to disk, per thread, so a test can
/// count what a second reading parsed.
#[cfg(test)]
pub(crate) mod parsed {
    use std::cell::Cell;

    thread_local! {
        pub static SNAPSHOTS: Cell<u32> = const { Cell::new(0) };
        pub static SOURCES: Cell<u32> = const { Cell::new(0) };
        pub static CONFIGS: Cell<u32> = const { Cell::new(0) };
        pub static LANES: Cell<u32> = const { Cell::new(0) };
        pub static ALIASES: Cell<u32> = const { Cell::new(0) };
        pub static JOBS: Cell<u32> = const { Cell::new(0) };
        pub static RESOLVED: Cell<u32> = const { Cell::new(0) };
    }

    pub fn bump(counter: &'static std::thread::LocalKey<Cell<u32>>) {
        counter.with(|c| c.set(c.get() + 1));
    }

    /// Snapshots parsed, pipeline files read and configs loaded so far on
    /// this thread. The lane records, alias file, job stores and worktree
    /// paths have their own counters, read directly.
    pub fn counts() -> (u32, u32, u32) {
        (SNAPSHOTS.get(), SOURCES.get(), CONFIGS.get())
    }
}
