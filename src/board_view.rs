//! Whether the board shows its details — the task panel, the slots row and
//! the jobs row under the rule — kept in `board-view.json` in the project
//! home so a person who hid them with `d` finds them hidden when spoolway
//! restarts.
//!
//! Bare `spoolway`'s dispatch tab and the board `spoolway dispatch` draws are
//! the same board, so two processes may write the file. Every change
//! therefore reads the file again, changes what it just read and writes the
//! whole file through [`crate::task::write_atomic`], as
//! [`crate::collapsed_groups`] does. A board never writes back a copy it has
//! held in memory, which would undo another process's change.
//!
//! A missing, empty or unparsable file reads as the details shown. The board
//! must always draw, and hiding the details is a convenience, not a record.

use crate::repo::Repo;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The file's name inside [`Repo::home`].
pub const FILE: &str = "board-view.json";

/// What the file holds. An object rather than a bare flag, so a later board
/// setting can join it without a second file, and a field the file leaves
/// out reads as its default.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardView {
    /// Whether `d` has hidden the task panel, the slots row and the jobs row.
    /// `false` by default, so a project that never pressed `d` shows them.
    pub hide_details: bool,
}

/// Where this project's board view is kept.
pub fn path(repo: &Repo) -> PathBuf {
    repo.home().join(FILE)
}

/// The view the file holds. The default when the file is missing, empty or
/// not a JSON object of the fields above.
pub fn load(repo: &Repo) -> BoardView {
    // Read as an object first: serde also fills a struct from a list of its
    // fields in order, so `[true]` would otherwise hide the details.
    std::fs::read_to_string(path(repo))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .filter(serde_json::Value::is_object)
        .and_then(|value| serde_json::from_value::<BoardView>(value).ok())
        .unwrap_or_default()
}

/// Reads the file afresh, applies `change` to what it holds and writes it back
/// whole, returning the result. Nothing is written when `change` leaves the
/// view as it was.
pub fn update(repo: &Repo, change: impl FnOnce(&mut BoardView)) -> Result<BoardView> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::testutil::fixture;

    /// A file that is missing, empty or not the view's object shows the
    /// details, rather than an error the board would have to draw around.
    #[test]
    fn a_missing_empty_or_broken_file_shows_the_details() {
        let (repo, _root) = fixture("board-view-broken");
        assert_eq!(load(&repo), BoardView::default(), "missing");
        for text in ["", "   \n", "{not json", "[true]", "{\"hide_details\": 1}"] {
            std::fs::write(path(&repo), text).unwrap();
            assert!(!load(&repo).hide_details, "{text:?}");
        }
    }

    /// A saved choice reads back, and a second change is made on the file's
    /// own content: another process's `d` between two reads is the one the
    /// next change starts from, not this process's older copy.
    #[test]
    fn an_update_starts_from_what_the_file_holds_now() {
        let (repo, _root) = fixture("board-view-update");
        let hidden = update(&repo, |view| view.hide_details = true).unwrap();
        assert!(hidden.hide_details);
        assert!(load(&repo).hide_details);
        std::fs::write(path(&repo), "{\"hide_details\": false}").unwrap();
        let after = update(&repo, |view| view.hide_details = !view.hide_details).unwrap();
        assert!(after.hide_details);
        assert_eq!(load(&repo), after);
    }

    /// An update that changes nothing leaves the file unwritten, so a board
    /// that finds the view as it wants it does not touch the file.
    #[test]
    fn an_unchanged_view_is_not_written() {
        let (repo, _root) = fixture("board-view-unchanged");
        update(&repo, |view| view.hide_details = false).unwrap();
        assert!(!path(&repo).exists());
    }
}
