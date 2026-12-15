//! A project's config trouble reaches its problem log, driven through the real
//! binary: a `config.toml` that does not parse opens `config.broken` until a
//! command loads it again, and a retired key opens `config.retired-key` until
//! it is gone.

use std::path::PathBuf;
use std::process::{Command, Output};

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock is after the epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "spoolway-problem-log-config-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create project");
        let status = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&root)
            .status()
            .expect("run git init");
        assert!(status.success(), "git init failed");
        Self(root)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_spoolway"))
            .args(args)
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env("SPOOLWAY_SKIP_VERSION_CHECK", "1")
            .output()
            .expect("run spoolway")
    }

    fn config_path(&self) -> PathBuf {
        self.0.join(".spoolway/config.toml")
    }

    /// The lines of the project's problem log that are of `kind`.
    fn lines_of(&self, kind: &str) -> Vec<String> {
        let logs = self.0.join("home/.spoolway/logs");
        let mut found = Vec::new();
        for entry in std::fs::read_dir(logs).into_iter().flatten().flatten() {
            let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
            found.extend(
                text.lines()
                    .filter(|line| line.contains(&format!("  {kind}  ")))
                    .map(str::to_string),
            );
        }
        found
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A config that does not parse stops the command and opens `config.broken`
/// once however many commands meet it. The next command that loads the file
/// closes it. Fails before the kind: the parse error was on stderr only.
#[test]
fn a_config_that_does_not_parse_opens_a_problem_until_it_loads() {
    let project = Project::new();
    let init = project.run(&["init", "--yes", "--provider", "claude", "--tracker", "none"]);
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let good = std::fs::read_to_string(project.config_path()).unwrap();

    std::fs::write(project.config_path(), "[dispatch\nlane_quiet = ").unwrap();
    for _ in 0..2 {
        let out = project.run(&["queue", "list"]);
        assert!(!out.status.success());
    }
    let opened = project.lines_of("config.broken");
    assert_eq!(opened.len(), 1, "{opened:#?}");
    assert!(opened[0].contains("file=config.toml"), "{}", opened[0]);
    assert!(!opened[0].contains(" lasted="), "{}", opened[0]);

    std::fs::write(project.config_path(), good).unwrap();
    let out = project.run(&["queue", "list"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines = project.lines_of("config.broken");
    assert_eq!(lines.len(), 2, "{lines:#?}");
    assert!(
        lines[1].contains(" lasted=") && lines[1].ends_with("cleared"),
        "{}",
        lines[1]
    );
}

/// A retired key in `config.toml` opens `config.retired-key` with its dotted
/// path, once, and removing the key closes it.
#[test]
fn a_retired_key_opens_a_problem_until_it_is_gone() {
    let project = Project::new();
    let init = project.run(&["init", "--yes", "--provider", "claude", "--tracker", "none"]);
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let good = std::fs::read_to_string(project.config_path()).unwrap();

    let retired = good.replacen("[dispatch]\n", "[dispatch]\nherdr_mode = \"split\"\n", 1);
    assert_ne!(retired, good, "the config has a [dispatch] table");
    std::fs::write(project.config_path(), retired).unwrap();
    for _ in 0..2 {
        let out = project.run(&["queue", "list"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let opened = project.lines_of("config.retired-key");
    assert_eq!(opened.len(), 1, "{opened:#?}");
    assert!(
        opened[0].contains("key=dispatch.herdr_mode"),
        "{}",
        opened[0]
    );

    std::fs::write(project.config_path(), good).unwrap();
    assert!(project.run(&["queue", "list"]).status.success());
    let lines = project.lines_of("config.retired-key");
    assert_eq!(lines.len(), 2, "{lines:#?}");
    assert!(
        lines[1].contains(" lasted=") && lines[1].ends_with("cleared"),
        "{}",
        lines[1]
    );
}
