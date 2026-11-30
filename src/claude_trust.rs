//! Whether Claude Code will ask a person to trust a lane's folder.
//!
//! Claude keeps the folders a person said Yes to in its own config file,
//! `~/.claude.json`, as `projects.<path>.hasTrustDialogAccepted`. A lane
//! started in a folder it finds no Yes for opens on Claude's trust dialog, and
//! sits there until somebody answers it in the pane. spoolway reads that file
//! once per launch, the way Claude does, so the board can name the folder.
//! It never writes it: only Claude's own Yes saves trust.
//!
//! Only the folder a lane starts in is checked. Claude asks about that folder
//! alone, and never about the folders a lane is granted with `--add-dir`:
//! lanes started with untrusted grants show no dialog for them. Naming one
//! would send a person to answer a question Claude is not asking.
//!
//! The rules below are read off Claude Code 2.1.294's own lookup (`rB`, `rw`
//! and `ow` in its bundle):
//!
//! - The repo's canonical root is trusted. For a linked worktree that is the
//!   main checkout, which is also the one entry a Yes in the worktree saves.
//! - Or the folder, or a folder above it, is trusted. Inside a git repo the
//!   walk stops at that checkout's top folder, so a trusted folder above the
//!   repo does not count. Outside one it runs to the filesystem root.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// The folder Claude will ask to trust when a lane starts in `worktree`, or
/// `None` when it will not ask or the answer cannot be read.
///
/// An unreadable or half-written `~/.claude.json` answers `None`: every
/// running Claude rewrites that file, and a wrong guess here only costs the
/// board its plainer line.
pub(crate) fn untrusted_folder(worktree: &Path) -> Option<PathBuf> {
    untrusted_in(&config_file()?, worktree)
}

fn untrusted_in(config_file: &Path, worktree: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(config_file).ok()?;
    let config: Value = serde_json::from_str(&text).ok()?;
    let folder = worktree
        .canonicalize()
        .unwrap_or_else(|_| worktree.to_path_buf());
    let repo = Checkout::of(&folder);
    (!is_trusted(&config, &folder, repo.as_ref())).then_some(folder)
}

/// Where Claude keeps its global config: `$CLAUDE_CONFIG_DIR/.claude.json`
/// when that is set, `~/.claude.json` otherwise.
fn config_file() -> Option<PathBuf> {
    // A test standing in a scratch home reads only that home's file. The
    // person running `cargo test` may have `CLAUDE_CONFIG_DIR` set, and
    // taking it would hand the test their real config instead of its own.
    #[cfg(test)]
    if crate::platform::test_home::current().is_some() {
        return crate::platform::home_dir().map(|home| home.join(".claude.json"));
    }
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir).join(".claude.json")),
        None => crate::platform::home_dir().map(|home| home.join(".claude.json")),
    }
}

/// The git checkout a folder sits in, as far as Claude's trust lookup needs
/// it.
struct Checkout {
    /// The checkout's own top folder: the worktree itself for a linked one.
    top: PathBuf,
    /// The main checkout, which owns the shared git directory. Claude files a
    /// Yes given anywhere in the repo under this path.
    root: PathBuf,
}

impl Checkout {
    fn of(folder: &Path) -> Option<Checkout> {
        let top = crate::repo::git_toplevel(folder).ok()?;
        let root = crate::repo::main_checkout(folder).unwrap_or_else(|| top.clone());
        Some(Checkout { top, root })
    }
}

fn is_trusted(config: &Value, folder: &Path, repo: Option<&Checkout>) -> bool {
    let accepted = |path: &Path| {
        config
            .pointer("/projects")
            .and_then(|projects| projects.get(path.to_string_lossy().as_ref()))
            .and_then(|entry| entry.get("hasTrustDialogAccepted"))
            .and_then(Value::as_bool)
            == Some(true)
    };
    if repo.is_some_and(|repo| accepted(&repo.root)) {
        return true;
    }
    let stop = repo.map(|repo| repo.top.as_path());
    for path in folder.ancestors() {
        if stop.is_some_and(|stop| !path.starts_with(stop)) {
            return false;
        }
        if accepted(path) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A scratch directory that removes itself, without a dev-dependency —
    /// the same pattern `lane_alias.rs` uses for the same reason.
    struct TempDir(PathBuf);
    impl TempDir {
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn tempdir() -> TempDir {
        let base = std::env::temp_dir().join(format!(
            "spoolway-claude-trust-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        TempDir(base)
    }

    fn trusting(paths: &[&str]) -> Value {
        let projects: serde_json::Map<String, Value> = paths
            .iter()
            .map(|path| (path.to_string(), json!({ "hasTrustDialogAccepted": true })))
            .collect();
        json!({ "projects": projects })
    }

    #[test]
    fn a_folder_under_a_trusted_parent_is_trusted() {
        let config = trusting(&["/home/me/work"]);
        assert!(is_trusted(
            &config,
            Path::new("/home/me/work/notes/today"),
            None
        ));
    }

    #[test]
    fn a_worktree_of_a_trusted_repo_is_trusted() {
        let config = trusting(&["/home/me/dev/shop"]);
        let repo = Checkout {
            top: PathBuf::from("/home/me/.spoolway/shop/worktrees/task-a"),
            root: PathBuf::from("/home/me/dev/shop"),
        };
        assert!(is_trusted(
            &config,
            Path::new("/home/me/.spoolway/shop/worktrees/task-a"),
            Some(&repo)
        ));
    }

    #[test]
    fn a_folder_nothing_trusts_is_untrusted() {
        let config = trusting(&["/home/me/dev/shop"]);
        assert!(!is_trusted(
            &config,
            Path::new("/home/me/scratch/pad"),
            None
        ));
    }

    /// Claude's walk stops at the checkout's top folder, so a Yes given for a
    /// folder above a repo does not cover the repo.
    #[test]
    fn a_trusted_folder_above_a_repo_does_not_cover_it() {
        let config = trusting(&["/home/me"]);
        let repo = Checkout {
            top: PathBuf::from("/home/me/.spoolway/shop/worktrees/task-a"),
            root: PathBuf::from("/home/me/dev/shop"),
        };
        assert!(!is_trusted(
            &config,
            Path::new("/home/me/.spoolway/shop/worktrees/task-a"),
            Some(&repo)
        ));
    }

    /// A clone made with `--separate-git-dir` keeps its git directory away
    /// from the checkout, so the checkout is not that directory's parent.
    /// Its linked worktree is still covered by a Yes for the main checkout.
    #[test]
    fn a_worktree_of_a_trusted_separate_git_dir_clone_is_trusted() {
        let dir = tempdir();
        let git = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        let base = dir.path().canonicalize().unwrap();
        let git_dir = base.join("elsewhere").join("git");
        std::fs::create_dir_all(git_dir.parent().unwrap()).unwrap();
        let work = base.join("work");
        let separate = format!("--separate-git-dir={}", git_dir.display());
        git(
            &base,
            &[
                "init",
                "-q",
                "-b",
                "main",
                &separate,
                work.to_str().unwrap(),
            ],
        );
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "x"]);
        // What `spoolway init` records, and how `repo::main_checkout` finds
        // a checkout whose git directory's parent is not it.
        crate::repo::stamped_id(&work).unwrap();
        let worktree = base.join("task-wt");
        git(
            &work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/a",
                worktree.to_str().unwrap(),
            ],
        );

        let file = base.join(".claude.json");
        let trusted =
            json!({ "projects": { work.to_string_lossy(): { "hasTrustDialogAccepted": true } } });
        std::fs::write(&file, trusted.to_string()).unwrap();
        assert_eq!(untrusted_in(&file, &worktree), None);
    }

    #[test]
    fn an_entry_that_says_false_is_not_trust() {
        let config = json!({ "projects": { "/home/me": { "hasTrustDialogAccepted": false } } });
        assert!(!is_trusted(&config, Path::new("/home/me/scratch"), None));
    }

    #[test]
    fn a_half_written_config_finds_nothing() {
        let dir = tempdir();
        let file = dir.path().join(".claude.json");
        std::fs::write(&file, "{\"projects\": {").unwrap();
        assert_eq!(untrusted_in(&file, dir.path()), None);
        assert_eq!(
            untrusted_in(&dir.path().join("missing.json"), dir.path()),
            None
        );
    }

    #[test]
    fn a_folder_the_config_does_not_trust_is_named() {
        let dir = tempdir();
        let file = dir.path().join(".claude.json");
        std::fs::write(&file, "{\"projects\": {}}").unwrap();
        let folder = dir.path().canonicalize().unwrap();
        assert_eq!(untrusted_in(&file, &folder), Some(folder.clone()));

        let trusted =
            json!({ "projects": { folder.to_string_lossy(): { "hasTrustDialogAccepted": true } } });
        std::fs::write(&file, trusted.to_string()).unwrap();
        assert_eq!(untrusted_in(&file, &folder), None);
    }
}
