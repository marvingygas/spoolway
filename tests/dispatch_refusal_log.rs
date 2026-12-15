//! A `spoolway dispatch` that is refused because the project's pipeline files
//! do not load, driven through the real binary. The refusal comes from
//! `main`, before the dispatch command runs, and still leaves the
//! `dispatcher.refused` line in the problem log that a terminal's scrolling
//! stderr and the board's popup would otherwise be the only record of.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock is after the epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "spoolway-refusal-log-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("project")).expect("create project");
        let status = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(root.join("project"))
            .status()
            .expect("run git init");
        assert!(status.success(), "git init failed");
        Self(root)
    }

    fn project(&self) -> PathBuf {
        self.0.join("project")
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_spoolway"))
            .args(args)
            .current_dir(self.project())
            .env("HOME", self.0.join("home"))
            .env("SPOOLWAY_SKIP_VERSION_CHECK", "1")
            .env_remove("SPOOLWAY_TASK")
            .output()
            .expect("run spoolway")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every `*.log` under `dir`, joined, so the test does not depend on how the
/// project's log is named.
fn logs_under(dir: &Path) -> String {
    let mut text = String::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return text;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            text.push_str(&logs_under(&path));
        } else if path.extension().is_some_and(|ext| ext == "log") {
            text.push_str(&std::fs::read_to_string(&path).unwrap_or_default());
        }
    }
    text
}

#[test]
fn a_pipeline_file_that_does_not_load_is_a_logged_refusal() {
    let scratch = Scratch::new();
    let init = scratch.run(&["init", "--yes", "--provider", "claude", "--tracker", "none"]);
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let pipelines = scratch.project().join(".spoolway/pipelines");
    std::fs::create_dir_all(&pipelines).unwrap();
    std::fs::write(pipelines.join("broken.yml"), "steps: [unclosed\n").unwrap();

    let dispatch = scratch.run(&["dispatch"]);
    assert!(!dispatch.status.success());

    let logs = logs_under(&scratch.0.join("home"));
    let line = logs
        .lines()
        .find(|line| line.contains("  dispatcher.refused  "))
        .unwrap_or_else(|| panic!("no dispatcher.refused line in {logs}"));
    assert!(line.contains("broken.yml"), "{line}");
}
