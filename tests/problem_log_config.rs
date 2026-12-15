//! A project's config trouble reaches its problem log, driven through the real
//! binary: a `config.toml` that does not parse opens `config.broken` until a
//! command loads it again, and a retired key opens `config.retired-key` until
//! it is gone. An override that no longer applies opens the same kind, found
//! in the private layer and not only in what one command happened to load.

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

impl Project {
    /// The project's home under the pinned `HOME`: the folder holding its
    /// `project.toml`, where the private override layer lives.
    fn project_home(&self) -> PathBuf {
        std::fs::read_dir(self.0.join("home/.spoolway"))
            .expect("the project has a home")
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.join("project.toml").is_file())
            .expect("a home holds its project.toml")
    }

    /// Writes one file of the private override layer, `relative` to it.
    fn override_file(&self, relative: &str, text: &str) {
        let path = self.project_home().join("overrides").join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn init(&self) {
        let init = self.run(&["init", "--yes", "--provider", "claude", "--tracker", "none"]);
        assert!(
            init.status.success(),
            "{}",
            String::from_utf8_lossy(&init.stderr)
        );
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

/// A prompt replacement whose tracked prompt is gone opens `config.retired-key`
/// at the first command, though the prompt is only looked up later, when a
/// lane resolves it. Removing the replacement closes it. Fails before the
/// layer is read: only the overrides a command's own loads had found were
/// recorded, and a prompt is not among them.
#[test]
fn a_prompt_override_that_no_longer_applies_opens_a_problem_until_it_is_gone() {
    let project = Project::new();
    project.init();
    project.override_file("prompts/ghost/PROMPT.md", "a prompt nobody tracks\n");
    for _ in 0..2 {
        assert!(project.run(&["queue", "list"]).status.success());
    }
    let opened = project.lines_of("config.retired-key");
    assert_eq!(opened.len(), 1, "{opened:#?}");
    assert!(opened[0].contains("key=prompts/ghost"), "{}", opened[0]);

    std::fs::remove_dir_all(project.project_home().join("overrides/prompts/ghost")).unwrap();
    assert!(project.run(&["queue", "list"]).status.success());
    let lines = project.lines_of("config.retired-key");
    assert_eq!(lines.len(), 2, "{lines:#?}");
    assert!(lines[1].ends_with("cleared"), "{}", lines[1]);
}

/// A command whose pipelines did not load never read the overrides against
/// them, so it cannot say that a stale one is fixed: the line stays open, and
/// is closed by the command that does read them. Fails before: the line was
/// written as `cleared` and opened again by the next good command.
#[test]
fn a_load_that_could_not_read_the_overrides_closes_none_of_them() {
    let project = Project::new();
    project.init();
    project.override_file("pipelines/nope.yml", "description: x\n");
    assert!(project.run(&["queue", "list"]).status.success());
    assert_eq!(project.lines_of("config.retired-key").len(), 1);

    let default = project.0.join(".spoolway/pipelines/default.yml");
    let good = std::fs::read_to_string(&default).unwrap();
    std::fs::write(&default, "garbage: [\n").unwrap();
    assert!(!project.run(&["queue", "list"]).status.success());
    assert_eq!(
        project.lines_of("config.retired-key").len(),
        1,
        "a line for an override that still does not apply was closed"
    );

    std::fs::write(&default, good).unwrap();
    assert!(project.run(&["queue", "list"]).status.success());
    assert_eq!(project.lines_of("config.retired-key").len(), 1);
}
