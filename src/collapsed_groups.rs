//! The groups a person has collapsed on the board, kept in
//! `collapsed-groups.json` in the project home so they stay collapsed when
//! spoolway restarts.
//!
//! Bare `spoolway`'s dispatch tab and the board `spoolway dispatch` draws are
//! the same board, and the dispatcher drops a finished group from the file
//! too, so up to three processes may write it. Every change therefore reads
//! the file again, changes what it just read and writes the whole file
//! through [`crate::task::write_atomic`]. A board never writes back a copy it
//! has held in memory, which would undo another process's change.
//!
//! A missing, empty or unparsable file reads as no collapsed group. The board
//! must always draw, and a collapsed group is a convenience, not a record.

use crate::repo::Repo;
use anyhow::Result;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// The file's name inside [`Repo::home`].
pub const FILE: &str = "collapsed-groups.json";

/// Where this project's collapsed groups are kept.
pub fn path(repo: &Repo) -> PathBuf {
    repo.home().join(FILE)
}

/// The groups the file names. Empty when the file is missing, empty or not a
/// JSON list of names.
pub fn load(repo: &Repo) -> BTreeSet<String> {
    std::fs::read_to_string(path(repo))
        .ok()
        .and_then(|text| serde_json::from_str::<BTreeSet<String>>(&text).ok())
        .unwrap_or_default()
}

/// Reads the file afresh, applies `change` to what it holds and writes it back
/// whole, returning the result. Nothing is written when `change` leaves the
/// set as it was, so a dispatcher start that finds nothing to clear does not
/// touch the file.
pub fn update(repo: &Repo, change: impl FnOnce(&mut BTreeSet<String>)) -> Result<BTreeSet<String>> {
    let before = load(repo);
    let mut after = before.clone();
    change(&mut after);
    if after != before {
        let mut text = serde_json::to_string_pretty(&after)?;
        text.push('\n');
        crate::task::write_atomic(&path(repo), text)?;
    }
    Ok(after)
}

/// Drops `group` from the file, for a group whose last task has been archived.
pub fn forget(repo: &Repo, group: &str) -> Result<()> {
    update(repo, |groups| {
        groups.remove(group);
    })
    .map(drop)
}

/// Drops every group that is not in `live`, for the groups a deleted task file
/// or a finished group left behind.
pub fn retain_live(repo: &Repo, live: &BTreeSet<String>) -> Result<()> {
    update(repo, |groups| groups.retain(|group| live.contains(group))).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::testutil::fixture;

    fn names(groups: &[&str]) -> BTreeSet<String> {
        groups.iter().map(|group| group.to_string()).collect()
    }

    /// A file that is missing, empty or not a list of names is no collapsed
    /// group, rather than an error the board would have to draw around.
    #[test]
    fn a_missing_empty_or_broken_file_reads_as_no_groups() {
        let (repo, _root) = fixture("collapsed-broken");
        assert!(load(&repo).is_empty(), "missing");
        for text in ["", "   \n", "{not json", "{\"auth\": true}", "[1, 2]"] {
            std::fs::write(path(&repo), text).unwrap();
            assert!(load(&repo).is_empty(), "{text:?}");
        }
    }

    /// A change is made on the file's own content, so a group another process
    /// added between two changes survives the second one.
    #[test]
    fn an_update_keeps_what_another_writer_added() {
        let (repo, _root) = fixture("collapsed-update");
        update(&repo, |groups| {
            groups.insert("auth".to_string());
        })
        .unwrap();
        std::fs::write(path(&repo), "[\"auth\", \"billing\"]").unwrap();
        let after = update(&repo, |groups| {
            groups.insert("search".to_string());
        })
        .unwrap();
        assert_eq!(after, names(&["auth", "billing", "search"]));
        assert_eq!(load(&repo), after);
    }

    /// Forgetting one group leaves the others, and a group the file does not
    /// name changes nothing.
    #[test]
    fn forget_removes_one_group() {
        let (repo, _root) = fixture("collapsed-forget");
        std::fs::write(path(&repo), "[\"auth\", \"billing\"]").unwrap();
        forget(&repo, "auth").unwrap();
        assert_eq!(load(&repo), names(&["billing"]));
        forget(&repo, "missing").unwrap();
        assert_eq!(load(&repo), names(&["billing"]));
    }

    /// `retain_live` keeps the groups that still have a task and drops the
    /// rest, and leaves an unchanged file untouched.
    #[test]
    fn retain_live_drops_groups_without_a_task() {
        let (repo, _root) = fixture("collapsed-retain");
        std::fs::write(path(&repo), "[\"auth\", \"gone\"]").unwrap();
        retain_live(&repo, &names(&["auth", "other"])).unwrap();
        assert_eq!(load(&repo), names(&["auth"]));
        let modified = std::fs::metadata(path(&repo)).unwrap().modified().unwrap();
        retain_live(&repo, &names(&["auth"])).unwrap();
        let again = std::fs::metadata(path(&repo)).unwrap().modified().unwrap();
        assert_eq!(modified, again);
    }
}
