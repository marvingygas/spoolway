//! `spoolway publish` through the real binary: a project with a ledger and an
//! `origin` writes one CSV at `<dir>/<person>/<hostname>-<id>/<repo>.csv`, and
//! a project without sharing, or without an `origin`, writes nothing.
//!
//! The ledger holds a lane line, a command step line and a directory line, so
//! the header has to be the union of their keys, with the nested `tokens`
//! object spread over columns.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const LEDGER: &str = r#"{"ts":"2026-11-28T07:55:42+00:00","task":"cart-totals","step":"implement","pipeline":"impl","agent":"claude","kind":"claude","model":"claude-sonnet-5","session":"e330f202","round":1,"wall_s":372,"turns":43,"tokens":{"input":86,"output":23798,"cache_read":2847401,"cache_write_5m":0,"cache_write_1h":72518,"reasoning":0},"cost_usd":1.09,"outcome":"pass","run":"reb9ec7cff920e0d8"}
{"ts":"2026-11-28T09:00:00+00:00","task":"lint","step":"check","kind":"command","command":{"id":"c1","exit":0},"wall_s":3}
{"ts":"2026-11-28T20:01:25+00:00","kind":"pi","model":"claude-haiku-5-5","session":"01a0821e","wall_s":0,"turns":2,"tokens":{"input":13693,"output":800},"cost_usd":0.03,"dir":"/home/alice/src/web, shop"}
"#;

struct Project {
    base: PathBuf,
    root: PathBuf,
    shared: PathBuf,
}

impl Project {
    fn new(origin: Option<&str>) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "spoolway-publish-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("proj");
        let shared = base.join("shared");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(base.join("home")).unwrap();
        let project = Self { base, root, shared };
        project.git(&["init", "-q", "-b", "main"]);
        if let Some(url) = origin {
            project.git(&["remote", "add", "origin", url]);
        }
        let init =
            project.spoolway(&["init", "--yes", "--provider", "claude", "--tracker", "none"]);
        assert!(
            init.status.success(),
            "{}",
            String::from_utf8_lossy(&init.stderr)
        );
        project
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(&self.root)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    fn spoolway(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_spoolway"));
        command
            .args(args)
            .current_dir(&self.root)
            .env("HOME", self.base.join("home"))
            .env("SPOOLWAY_SKIP_VERSION_CHECK", "1");
        // A test run from inside a lane inherits that lane's identity.
        for (key, _) in std::env::vars() {
            if key.starts_with("SPOOLWAY_") && key != "SPOOLWAY_SKIP_VERSION_CHECK" {
                command.env_remove(key);
            }
        }
        command.output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.spoolway(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Writes `LEDGER` where the project keeps its ledger: the one folder
    /// `init` made under the scratch home.
    fn bank_ledger(&self) {
        let home = fs::read_dir(self.base.join("home/.spoolway"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.is_dir())
            .expect("init made a project home");
        fs::write(home.join("usage.jsonl"), LEDGER).unwrap();
    }

    fn csvs(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.push(path);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.shared, &mut out);
        out
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// The tracked config names the folder and the overrides layer names the
/// person. One file lands at the drawn path with one row per ledger line.
#[test]
fn publishes_one_csv_per_vm_and_repo() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);
    project.ok(&["config", "override", "--set", "shared.person=alice"]);

    let said = project.ok(&["publish"]);

    let files = project.csvs();
    assert_eq!(files.len(), 1, "{files:?}");
    let path = &files[0];
    let relative = path.strip_prefix(&project.shared).unwrap();
    let parts: Vec<_> = relative.iter().map(|p| p.to_str().unwrap()).collect();
    assert_eq!(parts.len(), 3, "{parts:?}");
    assert_eq!(parts[0], "alice");
    assert_eq!(parts[2], "github.com-acme-webshop.csv");
    let host = parts[1];
    assert!(
        host.rsplit_once('-').is_some_and(|(_, id)| id.len() == 4),
        "<hostname>-<id>: {host}"
    );
    assert_eq!(said, format!("wrote   {}  3 rows\n", path.display()));

    let csv = fs::read_to_string(path).unwrap();
    let mut lines = csv.lines();
    assert_eq!(
        lines.next().unwrap(),
        "person,host,project,ts,task,step,pipeline,agent,kind,model,session,round,run,outcome,\
         dir,turns,wall_s,tokens_input,tokens_output,tokens_cache_read,tokens_cache_write_5m,\
         tokens_cache_write_1h,tokens_reasoning,cost_usd,command_id,command_exit"
    );
    let prefix = format!("alice,{host},github.com/acme/webshop,");
    let rows: Vec<&str> = lines.collect();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.starts_with(&prefix)), "{rows:?}");
    assert!(
        rows[0].contains(",cart-totals,implement,impl,claude,claude,"),
        "{}",
        rows[0]
    );
    assert!(
        rows[0].contains(",86,23798,2847401,0,72518,0,1.09,"),
        "{}",
        rows[0]
    );
    assert!(rows[1].ends_with(",c1,0"), "{}", rows[1]);
    // A directory path is kept as it is, quoted because it holds a comma.
    assert!(
        rows[2].contains(",\"/home/alice/src/web, shop\","),
        "{}",
        rows[2]
    );

    // Nothing but the finished file is left in the folder.
    let beside: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(beside.len(), 1, "{beside:?}");
}

/// `--json` has no meaning for `publish`, so it is refused rather than
/// answered with text a script cannot parse.
#[test]
fn json_is_refused() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    let out = project.spoolway(&["--json", "publish"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no JSON form"), "{err}");
}

/// A second publish replaces the file rather than adding to it.
#[test]
fn a_second_publish_rewrites_the_same_file() {
    let project = Project::new(Some("https://github.com/acme/webshop"));
    project.bank_ledger();
    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);
    project.ok(&["config", "set", "shared.person", "alice"]);
    project.ok(&["publish"]);
    let again = project.ok(&["publish"]);
    assert!(again.contains("3 rows"), "{again}");
    assert_eq!(project.csvs().len(), 1);
}

/// With no `origin` nothing is written, and the error says why and what to do.
#[test]
fn no_origin_writes_nothing_and_says_what_to_do() {
    let project = Project::new(None);
    project.bank_ledger();
    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);
    project.ok(&["config", "set", "shared.person", "alice"]);

    let out = project.spoolway(&["publish"]);

    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no git origin"), "{err}");
    assert!(err.contains("git remote add origin <url>"), "{err}");
    assert!(err.contains("enabled = false"), "{err}");
    assert!(project.csvs().is_empty());
}

/// Sharing off, by `enabled = false` or by a blank `dir`, writes nothing and
/// still succeeds, and `enabled = false` needs no `origin`.
#[test]
fn sharing_off_writes_nothing() {
    let project = Project::new(None);
    project.bank_ledger();
    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);
    project.ok(&["config", "override", "--set", "shared.enabled=false"]);
    let said = project.ok(&["publish"]);
    assert!(said.contains("enabled = false"), "{said}");
    assert!(project.csvs().is_empty());

    let blank = Project::new(Some("git@github.com:acme/webshop.git"));
    blank.bank_ledger();
    let said = blank.ok(&["publish"]);
    assert!(said.contains("`dir` is not set"), "{said}");
    assert!(blank.csvs().is_empty());
}

/// A value the config cannot read is refused the way other keys are.
#[test]
fn bad_values_are_refused() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    assert!(
        !project
            .spoolway(&["config", "set", "shared.publish_every", "soon"])
            .status
            .success()
    );
    assert!(
        !project
            .spoolway(&["config", "set", "shared.enabled", "maybe"])
            .status
            .success()
    );
    for args in [
        &["config", "set", "shared.dir", "team/share"][..],
        &["config", "override", "--set", "shared.dir=team/share"][..],
    ] {
        let relative = project.spoolway(args);
        assert!(!relative.status.success(), "{args:?} saved a relative dir");
        let err = String::from_utf8_lossy(&relative.stderr);
        assert!(err.contains("absolute path or start with ~"), "{err}");
    }
    // A value written by hand gets past `config set`, and `publish` still
    // refuses it.
    let config = project.root.join(".spoolway/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    assert!(text.contains("dir = \"\""), "{text}");
    fs::write(
        &config,
        text.replacen("dir = \"\"", "dir = \"team/share\"", 1),
    )
    .unwrap();
    let out = project.spoolway(&["publish"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && err.contains("not an absolute path"),
        "{err}"
    );
}
