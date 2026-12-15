//! `spoolway publish` through the real binary: a project with a ledger and an
//! `origin` writes one CSV at `<dir>/<person>/<hostname>-<id>/<repo>.csv`, and
//! a project without sharing, or without an `origin`, writes nothing.
//!
//! A shared folder that is a git clone is committed and pushed to as well: the
//! tests below publish into a clone of a bare repo, as a team would.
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
        self.spoolway_in(&self.root, args)
    }

    /// `spoolway` run in the checkout `root`, as the same person on the same
    /// host: every checkout of one test shares this project's `$HOME`.
    fn spoolway_in(&self, root: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_spoolway"));
        command
            .args(args)
            .current_dir(root)
            .env("HOME", self.base.join("home"))
            .env("SPOOLWAY_SKIP_VERSION_CHECK", "1")
            // Doctor asks `origin` for the base with `git ls-remote`. The
            // fixture origin is a GitHub repository that does not exist, so
            // GitHub asks for a username, and from a terminal, as a gate in
            // a pane has, git would wait on `/dev/tty` for ever.
            .env("GIT_TERMINAL_PROMPT", "0")
            // That setting does not reach ssh. An ssh origin in a fresh home
            // has no known host, so ssh would ask on `/dev/tty` whether to
            // trust github.com, and wait for ever too.
            .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
            // A task file's date is read in the local zone, so a test that
            // names a date must not depend on the machine's.
            .env("TZ", "UTC");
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

    /// The folder the project keeps finished task files in, made if absent.
    fn archive(&self) -> PathBuf {
        let home = fs::read_dir(self.base.join("home/.spoolway"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.is_dir())
            .expect("init made a project home");
        let archive = home.join("archive");
        fs::create_dir_all(&archive).unwrap();
        archive
    }

    /// The project's problem log, beside its home under the scratch home.
    /// Its folder is made; the file is not.
    fn problem_log(&self) -> PathBuf {
        let home = fs::read_dir(self.base.join("home/.spoolway"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.is_dir() && p.file_name().is_some_and(|n| n != "logs"))
            .expect("init made a project home");
        let log = home.parent().unwrap().join("logs").join(format!(
            "{}.log",
            home.file_name().unwrap().to_string_lossy()
        ));
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        log
    }

    fn bank_ledger_with(&self, ledger: &str) {
        let home = fs::read_dir(self.base.join("home/.spoolway"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.is_dir())
            .expect("init made a project home");
        fs::write(home.join("usage.jsonl"), ledger).unwrap();
    }

    /// A second checkout of this project's repository on the same host,
    /// sharing into the same folder as the same person.
    fn second_checkout(&self, origin: &str) -> PathBuf {
        let root = self.base.join("proj2");
        fs::create_dir_all(&root).unwrap();
        git_at(&root, &["init", "-q", "-b", "main"]);
        git_at(&root, &["remote", "add", "origin", origin]);
        for args in [
            &["init", "--yes", "--provider", "claude", "--tracker", "none"][..],
            &["config", "set", "shared.dir", self.shared.to_str().unwrap()],
            &["config", "set", "shared.person", "alice"],
        ] {
            let out = self.spoolway_in(&root, args);
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        root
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
fn publishes_one_csv_per_host_and_repo() {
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
    assert_eq!(
        said,
        format!(
            "wrote   {}  3 rows\nwrote   {}/tasks/  0 tasks, 0 new\n",
            path.display(),
            path.with_extension("").display()
        )
    );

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

/// Every `<id>.md` in the archive lands byte for byte in `<repo>/tasks/` beside
/// the CSV, `index.jsonl` stays behind, a changed task is copied again, a
/// task swept from the archive stays in the share, and the printed line
/// counts what the folder holds and what this publish added.
#[test]
fn finished_tasks_are_copied_beside_the_csv_and_only_grow() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);
    project.ok(&["config", "override", "--set", "shared.person=alice"]);
    let archive = project.archive();
    // Not valid UTF-8 and with no final newline: copied as written.
    let odd: &[u8] = b"---\nid: b\n---\n\xff\xfe no newline";
    fs::write(archive.join("a.md"), "## Status Log\n- done\n").unwrap();
    fs::write(archive.join("b.md"), odd).unwrap();
    fs::write(archive.join("index.jsonl"), "{}\n").unwrap();

    let said = project.ok(&["publish"]);

    let csv = project
        .csvs()
        .into_iter()
        .find(|p| p.extension().is_some_and(|e| e == "csv"));
    let csv = csv.expect("the CSV is written");
    let folder = csv.with_extension("");
    let tasks = folder.join("tasks");
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.len(), 2, "{said}");
    assert_eq!(
        lines[1],
        format!("wrote   {}/  2 tasks, 2 new", tasks.display())
    );
    assert_eq!(fs::read(tasks.join("b.md")).unwrap(), odd);
    assert_eq!(
        fs::read_to_string(tasks.join("a.md")).unwrap(),
        "## Status Log\n- done\n"
    );
    let mut every: Vec<String> = project
        .csvs()
        .iter()
        .map(|p| {
            p.strip_prefix(csv.parent().unwrap())
                .unwrap()
                .display()
                .to_string()
        })
        .collect();
    every.sort();
    let csv_name = csv.file_name().unwrap().to_string_lossy().into_owned();
    let (a, b) = (
        format!(
            "{}/tasks/a.md",
            folder.file_name().unwrap().to_string_lossy()
        ),
        format!(
            "{}/tasks/b.md",
            folder.file_name().unwrap().to_string_lossy()
        ),
    );
    assert_eq!(every, vec![csv_name, a, b], "no index, no .tmp");

    // Nothing new: nothing is written, and a leftover `.tmp` from a crashed
    // publish is cleared so a git clone never commits it.
    fs::write(tasks.join("c.md.tmp"), "half").unwrap();
    let said = project.ok(&["publish"]);
    assert!(said.contains("/  2 tasks, 0 new\n"), "{said}");
    assert!(!tasks.join("c.md.tmp").exists());
    // A changed local file is copied again.
    fs::write(archive.join("a.md"), "## Status Log\n- done\n- again\n").unwrap();
    let said = project.ok(&["publish"]);
    assert!(said.contains("/  2 tasks, 0 new\n"), "{said}");
    assert_eq!(
        fs::read_to_string(tasks.join("a.md")).unwrap(),
        "## Status Log\n- done\n- again\n"
    );

    // The sweep deletes a task here, and the share keeps it unchanged.
    fs::remove_file(archive.join("b.md")).unwrap();
    fs::write(archive.join("c.md"), "c").unwrap();
    let said = project.ok(&["publish"]);
    assert!(said.contains("/  3 tasks, 1 new\n"), "{said}");
    assert_eq!(fs::read(tasks.join("b.md")).unwrap(), odd);
}

/// In a git clone the publish commits the CSV and this host's folder by path:
/// a file changed elsewhere in the clone stays uncommitted, and a publish
/// with nothing new makes no commit.
#[test]
fn a_git_folder_commits_the_task_folder_and_nothing_else() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    let (bare, clone) = shared_clone(&project, "mine");
    publish_into(&project, &clone);
    fs::write(clone.join("notes.txt"), "mine").unwrap();
    git_at(&clone, &["add", "notes.txt"]);
    git_at(&clone, &["commit", "-q", "-m", "notes"]);
    git_at(&clone, &["push", "-q", "origin", "main"]);
    fs::write(clone.join("notes.txt"), "left changed").unwrap();
    fs::write(clone.join("scratch.txt"), "untracked").unwrap();
    fs::write(project.archive().join("a.md"), "task a\n").unwrap();

    project.ok(&["publish"]);

    let tree = git_at(&bare, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(
        tree.lines()
            .any(|l| l.ends_with("github.com-acme-webshop/tasks/a.md")),
        "{tree}"
    );
    assert!(!tree.contains("scratch.txt"), "{tree}");
    assert_eq!(git_at(&bare, &["show", "main:notes.txt"]), "mine");
    let status = git_at(&clone, &["status", "--porcelain"]);
    assert!(
        status.contains("notes.txt") && status.contains("scratch.txt"),
        "{status}"
    );
    let commits = git_at(&bare, &["rev-list", "--count", "main"]);
    assert_eq!(commits, "2");

    // Nothing new: no commit. A new task: one more.
    project.ok(&["publish"]);
    assert_eq!(git_at(&bare, &["rev-list", "--count", "main"]), "2");
    fs::write(project.archive().join("b.md"), "task b\n").unwrap();
    project.ok(&["publish"]);
    assert_eq!(git_at(&bare, &["rev-list", "--count", "main"]), "3");
    let tree = git_at(&bare, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(tree.contains("tasks/b.md"), "{tree}");
}

/// The problem log is appended to `<repo>/problems.log`: a line the local trim
/// has dropped stays in the share, two lines with one time are both taken, a
/// publish with nothing new writes nothing and makes no commit, and a project
/// that never had a problem makes no shared log and prints no line for it.
#[test]
fn the_problem_log_is_copied_and_the_share_only_gains_lines() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    let (bare, clone) = shared_clone(&project, "mine");
    publish_into(&project, &clone);

    let said = project.ok(&["publish"]);
    assert!(!said.contains("problems.log"), "{said}");
    let tree = git_at(&bare, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(!tree.contains("problems.log"), "{tree}");

    let log = project.problem_log();
    // Inside the local window, which every command's sweep trims to.
    let old = format!(
        "{}  git.branch-kept  v=0.20.0 task=a  old problem",
        days_ago(3)
    );
    let same = format!("{}  git.branch-kept  v=0.20.0 task=b  first", days_ago(2));
    let twin = format!("{}  git.branch-kept  v=0.20.0 task=b  second", days_ago(2));
    fs::write(&log, format!("{old}\n{same}\n")).unwrap();

    let said = project.ok(&["publish"]);
    let shared = clone
        .join("alice")
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let copy = shared.join("github.com-acme-webshop/problems.log");
    assert_eq!(
        fs::read_to_string(&copy).unwrap(),
        format!("{old}\n{same}\n")
    );
    let printed: Vec<&str> = said.lines().collect();
    assert_eq!(
        printed[2],
        format!("wrote   {}  2 lines, 2 new", copy.display()),
        "{said}"
    );
    assert!(printed[3].starts_with("pushed  "), "{said}");
    assert_eq!(git_at(&bare, &["rev-list", "--count", "main"]), "2");

    // Nothing new: the file is left alone and no commit is made.
    let said = project.ok(&["publish"]);
    assert!(said.contains("problems.log  2 lines, 0 new\n"), "{said}");
    assert_eq!(git_at(&bare, &["rev-list", "--count", "main"]), "2");

    // The local trim drops the old line and a new problem shares a time with
    // the one before it. The share keeps the old line and gains the new one.
    fs::write(&log, format!("{same}\n{twin}\n")).unwrap();
    let said = project.ok(&["publish"]);
    assert_eq!(
        fs::read_to_string(&copy).unwrap(),
        format!("{old}\n{same}\n{twin}\n")
    );
    assert!(said.contains("problems.log  3 lines, 1 new\n"), "{said}");
    assert_eq!(git_at(&bare, &["rev-list", "--count", "main"]), "3");
    assert_eq!(
        git_at(
            &bare,
            &[
                "show",
                &format!(
                    "main:alice/{}/github.com-acme-webshop/problems.log",
                    shared.file_name().unwrap().to_string_lossy()
                )
            ]
        ),
        format!("{old}\n{same}\n{twin}")
    );
}

/// A publish drops entries older than `[shared] retention_days` from the
/// share, an old entry's untimed line with it, says how many lines it dropped,
/// and never copies the old local entry back. `0` keeps every line.
#[test]
fn the_share_drops_entries_older_than_its_window_and_never_takes_them_back() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    publish_into(&project, &project.shared);
    // The local log keeps everything, so the old entry is there to copy.
    project.ok(&["config", "set", "housekeeping.retention_days", "0"]);
    let log = project.problem_log();
    let ancient = format!(
        "{}  git.branch-kept  v=0.20.0 task=a  ancient\nhint: its second line\n",
        days_ago(200)
    );
    let recent = format!(
        "{}  git.branch-kept  v=0.20.0 task=b  recent\n",
        days_ago(1)
    );
    fs::write(&log, &recent).unwrap();
    let said = project.ok(&["publish"]);
    let copy = project
        .shared
        .join("alice")
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("github.com-acme-webshop/problems.log");
    assert_eq!(
        said.lines().nth(2).unwrap(),
        format!("wrote   {}  1 line, 1 new", copy.display()),
        "{said}"
    );

    // An earlier publish copied the old entry while it was young.
    fs::write(&copy, format!("{ancient}{recent}")).unwrap();
    fs::write(&log, format!("{ancient}{recent}")).unwrap();
    let said = project.ok(&["publish"]);
    assert_eq!(
        said.lines().nth(2).unwrap(),
        format!(
            "wrote   {}  1 line, 0 new, 2 older than 180 days dropped",
            copy.display()
        ),
        "{said}"
    );
    assert_eq!(fs::read_to_string(&copy).unwrap(), recent);

    // The local log still holds it, and the next publish leaves it out.
    let said = project.ok(&["publish"]);
    assert_eq!(
        said.lines().nth(2).unwrap(),
        format!("wrote   {}  1 line, 0 new", copy.display()),
        "{said}"
    );
    assert_eq!(fs::read_to_string(&copy).unwrap(), recent);

    project.ok(&["config", "set", "shared.retention_days", "0"]);
    let said = project.ok(&["publish"]);
    assert_eq!(
        said.lines().nth(2).unwrap(),
        format!("wrote   {}  3 lines, 2 new", copy.display()),
        "{said}"
    );
    assert_eq!(
        fs::read_to_string(&copy).unwrap(),
        format!("{recent}{ancient}")
    );
}

/// A later task that reuses a swept id leaves both records in the share: the
/// older one under `<id>.<date>.md`, dated by its last Status Log line, and the
/// new one under the plain name. A rewrite of the same run is no new task, a
/// second reuse on one date takes `-2` rather than overwrite, and in a git
/// clone the commit holds every name.
#[test]
fn a_reused_task_id_keeps_the_older_shared_copy_under_a_dated_name() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    let (bare, clone) = shared_clone(&project, "mine");
    publish_into(&project, &clone);
    let task = |run: &str, day: &str| {
        format!(
            "---\nid: eval\ntitle: t\nstage: done\nrun: {run}\n---\n\n## Status Log\n- {day} 20:49 → done: x\n"
        )
    };
    let (first, second, third) = (
        task("r1", "2026-11-30"),
        task("r2", "2026-11-30"),
        task("r3", "2026-12-03"),
    );
    let archive = project.archive().join("eval.md");
    let shared = |name: &str| {
        let tree = git_at(&bare, &["ls-tree", "-r", "--name-only", "main"]);
        let path = tree
            .lines()
            .find(|l| l.ends_with(&format!("tasks/{name}")))?
            .to_string();
        Some(git_at(&bare, &["show", &format!("main:{path}")]))
    };
    let held = |text: &str| Some(text.trim_end().to_string());

    fs::write(&archive, &first).unwrap();
    project.ok(&["publish"]);
    assert_eq!(shared("eval.md"), held(&first));

    // The sweep deletes the task and a new one takes the id.
    fs::write(&archive, &second).unwrap();
    project.ok(&["publish"]);
    assert_eq!(shared("eval.2026-11-30.md"), held(&first));
    assert_eq!(shared("eval.md"), held(&second));

    // The same run rewritten is the same task: no dated copy of it.
    fs::write(&archive, format!("{second}- 2026-11-30 21:00 note\n")).unwrap();
    project.ok(&["publish"]);
    assert_eq!(shared("eval.2026-11-30-2.md"), None);

    // Another reuse whose older copy has the taken date: nothing is lost.
    fs::write(&archive, &third).unwrap();
    project.ok(&["publish"]);
    assert_eq!(shared("eval.2026-11-30.md"), held(&first));
    assert!(
        shared("eval.2026-11-30-2.md").is_some_and(|text| text.contains("run: r2")),
        "the second record is kept under -2"
    );
    assert_eq!(shared("eval.md"), held(&third));
}

/// An older shared copy with no dated Status Log line is dated by its file's
/// modification time, a dated line under a later section does not count, a
/// pair with no `run:` is one rewritten task and leaves no dated copy, and a
/// byte order mark on the new file does not hide its `run:`.
#[test]
fn a_reused_id_is_dated_by_the_status_log_then_the_file_time() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);
    project.ok(&["config", "override", "--set", "shared.person=alice"]);
    let archive = project.archive();
    let task = |run: &str, log: &str| {
        format!("---\nid: x\ntitle: t\nstage: done\nrun: {run}\n---\n\n{log}\n")
    };

    // No dated line: the shared file's own time, set here to a known day.
    fs::write(archive.join("x.md"), task("r1", "## Status Log\n- no date")).unwrap();
    project.ok(&["publish"]);
    let csv = project
        .csvs()
        .into_iter()
        .find(|p| p.extension().is_some_and(|e| e == "csv"));
    let tasks = csv.unwrap().with_extension("").join("tasks");
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_042_400);
    fs::File::options()
        .write(true)
        .open(tasks.join("x.md"))
        .unwrap()
        .set_modified(when)
        .unwrap();
    // A byte order mark on the new file must not hide its `run:`.
    fs::write(
        archive.join("x.md"),
        format!(
            "\u{feff}{}",
            task("r2", "## Status Log\n- 2026-12-01 09:00 → done")
        ),
    )
    .unwrap();
    project.ok(&["publish"]);
    assert!(
        fs::read_to_string(tasks.join("x.2023-11-15.md")).is_ok_and(|t| t.contains("run: r1")),
        "{:?}",
        fs::read_dir(&tasks).unwrap().collect::<Vec<_>>()
    );

    // A dated line under a later section is not the Status Log's last line.
    fs::write(
        archive.join("x.md"),
        task(
            "r3",
            "## Status Log\n- 2026-12-02 09:00 → done\n\n## Blocker\n- 2027-01-01 00:00 quoted",
        ),
    )
    .unwrap();
    project.ok(&["publish"]);
    fs::write(
        archive.join("x.md"),
        task("r4", "## Status Log\n- 2026-12-03 09:00 → done"),
    )
    .unwrap();
    project.ok(&["publish"]);
    assert!(tasks.join("x.2026-12-02.md").exists());
    assert!(!tasks.join("x.2027-01-01.md").exists());

    // No `run:` on either side: the same task rewritten, nothing renamed.
    fs::write(
        archive.join("y.md"),
        "## Status Log\n- 2026-12-01 09:00 a\n",
    )
    .unwrap();
    project.ok(&["publish"]);
    fs::write(
        archive.join("y.md"),
        "## Status Log\n- 2026-12-02 09:00 b\n",
    )
    .unwrap();
    project.ok(&["publish"]);
    assert!(tasks.join("y.md").exists());
    assert!(!tasks.join("y.2026-12-01.md").exists());
}

/// A task file this host cannot read fails the publish, names the file, and is
/// kept as the last failure for doctor.
#[cfg(unix)]
#[test]
fn an_unreadable_task_file_fails_the_publish_and_names_it() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::new(Some("https://github.com/acme/webshop"));
    project.bank_ledger();
    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);
    project.ok(&["config", "set", "shared.person", "alice"]);
    let locked = project.archive().join("locked.md");
    fs::write(&locked, "secret").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // A superuser reads through any mode, so there is nothing to refuse.
    let refused = fs::read(&locked).is_err();

    let failed = project.spoolway(&["publish"]);
    let said = doctor(&project);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
    if !refused {
        return;
    }

    assert!(!failed.status.success());
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(stderr.contains("locked.md"), "{stderr}");
    let note = said
        .lines()
        .find(|line| line.contains("shared publish failed at"))
        .unwrap_or_else(|| panic!("no failure note: {said}"));
    assert!(note.contains("locked.md"), "{note}");
}

/// A leftover `<id>.md.tmp` the publish cannot remove fails it with the shared
/// folder named, so a half-written file is never committed unseen.
#[cfg(unix)]
#[test]
fn a_stale_tmp_that_cannot_be_removed_fails_the_publish() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::new(Some("https://github.com/acme/webshop"));
    project.bank_ledger();
    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);
    project.ok(&["config", "set", "shared.person", "alice"]);
    fs::write(project.archive().join("a.md"), "task a\n").unwrap();
    project.ok(&["publish"]);
    let tasks = project
        .csvs()
        .into_iter()
        .find(|p| p.ends_with("a.md"))
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    fs::write(tasks.join("x.md.tmp"), "half").unwrap();
    fs::set_permissions(&tasks, fs::Permissions::from_mode(0o555)).unwrap();
    // A superuser writes through any mode, so there is nothing to refuse.
    let refused = fs::write(tasks.join("probe"), "").is_err();

    let failed = project.spoolway(&["publish"]);
    let said = doctor(&project);
    fs::set_permissions(&tasks, fs::Permissions::from_mode(0o755)).unwrap();
    if !refused {
        return;
    }

    assert!(!failed.status.success());
    let stderr = String::from_utf8_lossy(&failed.stderr);
    let shared = project.shared.display().to_string();
    assert!(
        stderr.contains(&format!("cannot write into {shared}")),
        "{stderr}"
    );
    let note = said
        .lines()
        .find(|line| line.contains("shared publish failed at"))
        .unwrap_or_else(|| panic!("no failure note: {said}"));
    assert!(
        note.contains(&format!("{shared} cannot be written to")),
        "{note}"
    );
}

/// A clone whose `.gitignore` holds `*.md` still receives the task files,
/// since the publish adds its own folder by path with force.
#[test]
fn an_ignore_rule_does_not_keep_task_files_out_of_the_clone() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    let (bare, clone) = shared_clone(&project, "mine");
    publish_into(&project, &clone);
    fs::write(clone.join(".gitignore"), "*.md\n").unwrap();
    git_at(&clone, &["add", ".gitignore"]);
    git_at(&clone, &["commit", "-q", "-m", "ignore"]);
    git_at(&clone, &["push", "-q", "origin", "main"]);
    fs::write(project.archive().join("a.md"), "task a\n").unwrap();

    project.ok(&["publish"]);

    let tree = git_at(&bare, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(tree.contains("tasks/a.md"), "{tree}");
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

/// The time `days` ago, written the way a problem log line starts.
fn days_ago(days: i64) -> String {
    (jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * days))
        .strftime("%Y-%m-%dT%H:%M:%S+00:00")
        .to_string()
}

/// `git` in `dir`, panicking with git's message when it refuses.
fn git_at(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A bare repo and a clone of it for `project` to publish into.
fn shared_clone(project: &Project, name: &str) -> (PathBuf, PathBuf) {
    let bare = project.base.join("bare.git");
    git_at(
        &project.base,
        &["init", "-q", "--bare", "-b", "main", "bare.git"],
    );
    let clone = project.base.join(name);
    git_at(
        &project.base,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git_at(&clone, &["config", "user.name", "t"]);
    git_at(&clone, &["config", "user.email", "t@example.com"]);
    (bare, clone)
}

fn publish_into(project: &Project, clone: &Path) {
    project.ok(&["config", "set", "shared.dir", clone.to_str().unwrap()]);
    project.ok(&["config", "set", "shared.person", "alice"]);
}

/// Two publishes with another host's push between them both reach the bare
/// repo, a file left changed in the clone is not committed, and a second
/// publish with nothing new makes no commit.
#[test]
fn a_git_folder_is_committed_pulled_and_pushed() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    let (bare, clone) = shared_clone(&project, "mine");
    publish_into(&project, &clone);
    fs::write(clone.join("notes.txt"), "mine").unwrap();
    git_at(&clone, &["add", "notes.txt"]);
    git_at(&clone, &["commit", "-q", "-m", "notes"]);
    git_at(&clone, &["push", "-q", "origin", "main"]);
    fs::write(clone.join("notes.txt"), "left changed").unwrap();
    fs::write(clone.join("scratch.txt"), "untracked").unwrap();

    let said = project.ok(&["publish"]);
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.len(), 3, "{said}");
    assert!(lines[0].starts_with("wrote   "), "{said}");
    assert!(lines[1].ends_with("/tasks/  0 tasks, 0 new"), "{said}");
    assert_eq!(lines[2], format!("pushed  {}", bare.display()));
    let after_first = git_at(&bare, &["rev-list", "--count", "main"]);
    assert_eq!(after_first, "2");
    let committed = git_at(&bare, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(
        committed.contains("github.com-acme-webshop.csv"),
        "{committed}"
    );
    assert_eq!(git_at(&bare, &["show", "main:notes.txt"]), "mine");
    assert!(!committed.contains("scratch.txt"), "{committed}");
    assert_eq!(
        fs::read_to_string(clone.join("notes.txt")).unwrap(),
        "left changed"
    );
    assert!(git_at(&clone, &["status", "--porcelain"]).contains("notes.txt"));

    // Nothing changed: no commit, and the push has nothing to send.
    project.ok(&["publish"]);
    assert_eq!(git_at(&bare, &["rev-list", "--count", "main"]), "2");

    // Another host pushes its own file, then this one publishes new rows.
    let other = project.base.join("theirs");
    git_at(
        &project.base,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    fs::create_dir_all(other.join("bob")).unwrap();
    fs::write(other.join("bob/theirs.csv"), "a,b\n").unwrap();
    git_at(&other, &["add", "bob"]);
    git_at(&other, &["commit", "-q", "-m", "bob"]);
    git_at(&other, &["push", "-q", "origin", "main"]);
    project.bank_ledger_with(&format!("{LEDGER}{}", LEDGER.lines().next().unwrap()));

    project.ok(&["publish"]);
    assert_eq!(git_at(&bare, &["rev-list", "--count", "main"]), "4");
    let tree = git_at(&bare, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(tree.contains("bob/theirs.csv"), "{tree}");
    assert!(tree.contains("github.com-acme-webshop.csv"), "{tree}");
}

/// A push the bare repo refuses once is pulled and pushed again, and one it
/// refuses twice ends the command with git's message.
#[cfg(unix)]
#[test]
fn a_refused_push_is_tried_once_more_then_reported() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    let (bare, clone) = shared_clone(&project, "mine");
    publish_into(&project, &clone);
    let hook = bare.join("hooks/pre-receive");
    let count = project.base.join("refusals");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\nn=$(cat '{0}' 2>/dev/null || echo 0)\necho $((n+1)) > '{0}'\n\
             [ \"$n\" -ge \"$(cat '{1}')\" ] && exit 0\necho 'no access for alice' >&2\nexit 1\n",
            count.display(),
            project.base.join("allow_after").display()
        ),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

    // Refused once, then accepted.
    fs::write(project.base.join("allow_after"), "1").unwrap();
    let said = project.ok(&["publish"]);
    assert!(said.contains("pushed  "), "{said}");
    assert_eq!(git_at(&bare, &["rev-list", "--count", "main"]), "1");

    // Refused for good.
    fs::write(project.base.join("allow_after"), "99").unwrap();
    project.bank_ledger_with(&format!("{LEDGER}{}", LEDGER.lines().next().unwrap()));
    let out = project.spoolway(&["publish"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no access for alice"), "{err}");
    assert!(err.contains("refused twice"), "{err}");
    assert!(err.contains("then run `spoolway publish` again"), "{err}");
}

/// A pull that stops on a conflict puts the clone back on its branch, says
/// the fault is the pull and not the push, and leaves no rebase behind.
#[test]
fn a_pull_conflict_is_aborted_and_named() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    let (bare, clone) = shared_clone(&project, "mine");
    publish_into(&project, &clone);
    project.ok(&["publish"]);

    // Another clone rewrites this host's own file, as two hosts that share a
    // folder name would.
    let other = project.base.join("theirs");
    git_at(
        &project.base,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    let file = git_at(&other, &["ls-files"]);
    fs::write(other.join(&file), "someone else's rows\n").unwrap();
    git_at(&other, &["commit", "-qam", "theirs"]);
    git_at(&other, &["push", "-q", "origin", "main"]);
    project.bank_ledger_with(&format!("{LEDGER}{}", LEDGER.lines().next().unwrap()));

    for _ in 0..2 {
        let out = project.spoolway(&["publish"]);
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("pulling `origin` main"), "{err}");
        assert!(err.contains("put back as it was"), "{err}");
        assert!(!err.contains("refused"), "{err}");
        assert_eq!(
            git_at(&clone, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "main"
        );
        assert!(!clone.join(".git/rebase-merge").exists());
        assert!(!clone.join(".git/rebase-apply").exists());
    }
}

/// A folder inside a checkout whose top level is some other folder is a plain
/// folder: nothing is committed or pushed there.
#[test]
fn a_folder_inside_a_larger_checkout_is_not_pushed() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    let (bare, clone) = shared_clone(&project, "mine");
    let inner = clone.join("team");
    fs::create_dir_all(&inner).unwrap();
    publish_into(&project, &inner);

    let said = project.ok(&["publish"]);

    assert!(!said.contains("pushed"), "{said}");
    assert!(
        inner.join("alice").is_dir(),
        "the CSV is written into the folder"
    );
    assert!(git_at(&clone, &["status", "--porcelain"]).contains("team/"));
    assert!(git_at(&clone, &["rev-list", "--all", "--count"]) == "0");
    assert_eq!(git_at(&bare, &["for-each-ref"]), "");
}

/// A token in `origin`'s URL is not printed in the error a failed publish
/// ends with.
#[test]
fn a_token_in_the_origin_url_is_not_printed() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    let (_bare, clone) = shared_clone(&project, "mine");
    publish_into(&project, &clone);
    git_at(
        &clone,
        &[
            "remote",
            "set-url",
            "origin",
            "http://x-access-token:s3cr3t@127.0.0.1:1/shared.git",
        ],
    );

    let out = project.spoolway(&["publish"]);

    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cannot reach `origin`"), "{err}");
    assert!(!err.contains("s3cr3t"), "{err}");
}

/// Changes the person left in the clone that conflict with incoming commits
/// are not hidden: the publish stops before pushing, names each file and says
/// the changes are in the stash. Dropping the markers with the checkout it
/// names, and dropping the stash, bring the clone back, and the next publish
/// goes through. The clone sits in a folder with a space in its name, so the
/// printed command has to quote it.
#[test]
fn a_left_change_that_conflicts_is_named_and_recoverable() {
    let project = Project::new(Some("git@github.com:acme/webshop.git"));
    project.bank_ledger();
    let (bare, clone) = shared_clone(&project, "my clone");
    publish_into(&project, &clone);
    fs::write(clone.join("notes.txt"), "base\n").unwrap();
    fs::write(clone.join("ä b.txt"), "base\n").unwrap();
    git_at(&clone, &["add", "notes.txt", "ä b.txt"]);
    git_at(&clone, &["commit", "-q", "-m", "notes"]);
    git_at(&clone, &["push", "-q", "origin", "main"]);
    let other = project.base.join("theirs");
    git_at(
        &project.base,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    fs::write(other.join("notes.txt"), "theirs\n").unwrap();
    fs::write(other.join("ä b.txt"), "theirs\n").unwrap();
    git_at(&other, &["commit", "-qam", "theirs"]);
    git_at(&other, &["push", "-q", "origin", "main"]);
    fs::write(clone.join("notes.txt"), "mine\n").unwrap();
    fs::write(clone.join("ä b.txt"), "mine\n").unwrap();

    let out = project.spoolway(&["publish"]);

    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("notes.txt"), "{err}");
    assert!(err.contains("ä b.txt"), "{err}");
    assert!(err.contains("stash"), "{err}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("pushed"));
    assert!(git_at(&clone, &["stash", "list"]).contains("autostash"));

    let checkout = err
        .split("Run `")
        .nth(1)
        .and_then(|rest| rest.split('`').next())
        .unwrap_or_else(|| panic!("no checkout command in {err}"));
    let ran = Command::new("sh").args(["-c", checkout]).output().unwrap();
    assert!(ran.status.success(), "{checkout}: {ran:?}");
    assert!(git_at(&clone, &["diff", "--name-only", "--diff-filter=U"]).is_empty());
    git_at(&clone, &["stash", "drop", "-q"]);
    let said = project.ok(&["publish"]);
    assert!(said.contains("pushed  "), "{said}");
}

/// What `spoolway doctor` printed, success or not: it exits non-zero when it
/// finds a problem, and a note is not one, but the test reads both streams.
/// `--no-live`: run from a herdr pane, as the gate is, doctor would otherwise
/// open a real pane in that session and wait on it.
fn doctor(project: &Project) -> String {
    doctor_in(project, &project.root)
}

/// [`doctor`] run in the checkout `root`.
fn doctor_in(project: &Project, root: &Path) -> String {
    let out = project.spoolway_in(root, &["doctor", "--no-live"]);
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// A publish into a folder that cannot be made fails, doctor then says when,
/// why and what to do, and the next good publish takes the note away.
///
/// Fails before the record: doctor had nothing to say about a publish, and
/// the failed one left no trace once its error scrolled by.
#[test]
fn a_failed_publish_is_a_doctor_note_until_a_good_one() {
    let project = Project::new(Some("https://github.com/acme/webshop"));
    project.bank_ledger();
    // A folder under a regular file can never be made, whoever runs this.
    let blocker = project.base.join("blocker");
    fs::write(&blocker, "a file").unwrap();
    let missing = blocker.join("team");
    project.ok(&["config", "set", "shared.dir", missing.to_str().unwrap()]);
    project.ok(&["config", "set", "shared.person", "alice"]);

    let out = project.spoolway(&["publish"]);
    assert!(!out.status.success());

    let said = doctor(&project);
    let note = said
        .lines()
        .find(|line| line.contains("shared publish failed at"))
        .unwrap_or_else(|| panic!("no failure note: {said}"));
    assert!(
        note.contains(&format!("{} is not there", missing.display())),
        "{note}"
    );
    assert!(note.contains("No publish has worked yet."), "{note}");
    assert!(
        note.contains("Mount the shared folder, or set [shared] dir in"),
        "{note}"
    );
    assert!(note.contains("then run `spoolway publish`."), "{note}");
    // The scratch home is `$HOME`, so the overrides file is named from `~`.
    assert!(
        note.contains("set [shared] dir in ~/.spoolway/")
            && note.contains("/overrides/config.toml"),
        "{note}"
    );

    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);
    project.ok(&["publish"]);
    let said = doctor(&project);
    assert!(!said.contains("shared publish failed"), "{said}");
}

/// A publish into a share that is not mounted opens `publish.failed` in the
/// problem log, a second failure adds no line, and the next good publish
/// closes it with a `cleared` line.
///
/// Fails before the kind: the failure lived only in the record `doctor` reads,
/// which the next good publish overwrote, so the log never heard of it.
#[test]
fn a_failed_publish_opens_a_problem_until_a_good_one_clears_it() {
    let project = Project::new(Some("https://github.com/acme/webshop"));
    project.bank_ledger();
    // A folder under a regular file can never be made, whoever runs this.
    let blocker = project.base.join("blocker");
    fs::write(&blocker, "a file").unwrap();
    let missing = blocker.join("team");
    project.ok(&["config", "set", "shared.dir", missing.to_str().unwrap()]);
    project.ok(&["config", "set", "shared.person", "alice"]);
    let lines_of_kind = |kind: &str| -> Vec<String> {
        fs::read_to_string(project.problem_log())
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(&format!("  {kind}  ")))
            .map(str::to_string)
            .collect()
    };

    assert!(!project.spoolway(&["publish"]).status.success());
    let opened = lines_of_kind("publish.failed");
    assert_eq!(opened.len(), 1, "{opened:#?}");
    assert!(
        opened[0].contains(&format!("{} is not there", missing.display())),
        "{}",
        opened[0]
    );
    assert!(!opened[0].contains(" lasted="), "{}", opened[0]);

    assert!(!project.spoolway(&["publish"]).status.success());
    assert_eq!(lines_of_kind("publish.failed").len(), 1);

    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);
    project.ok(&["publish"]);
    let lines = lines_of_kind("publish.failed");
    assert_eq!(lines.len(), 2, "{lines:#?}");
    assert!(
        lines[1].contains(" lasted=") && lines[1].ends_with("cleared"),
        "{}",
        lines[1]
    );
}

/// Switching sharing off closes an open `publish.failed`: the share is often
/// gone for good, and no publish that could close it runs once sharing is off.
///
/// Fails before the close on that path: a publish that answered "sharing is
/// off" returned before it, and the line stayed open for good.
#[test]
fn turning_sharing_off_closes_a_failed_publish_problem() {
    let project = Project::new(Some("https://github.com/acme/webshop"));
    project.bank_ledger();
    let blocker = project.base.join("blocker");
    fs::write(&blocker, "a file").unwrap();
    let missing = blocker.join("team");
    project.ok(&["config", "set", "shared.dir", missing.to_str().unwrap()]);
    project.ok(&["config", "set", "shared.person", "alice"]);
    assert!(!project.spoolway(&["publish"]).status.success());

    project.ok(&["config", "set", "shared.enabled", "false"]);
    project.ok(&["publish"]);
    let lines: Vec<String> = fs::read_to_string(project.problem_log())
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("  publish.failed  "))
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 2, "{lines:#?}");
    assert!(lines[1].ends_with("cleared"), "{}", lines[1]);
}

/// A failure after a good publish names the time of the good one.
#[test]
fn a_failure_names_the_last_good_publish() {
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

    let blocker = project.base.join("blocker");
    fs::write(&blocker, "a file").unwrap();
    project.ok(&[
        "config",
        "set",
        "shared.dir",
        blocker.join("team").to_str().unwrap(),
    ]);
    assert!(!project.spoolway(&["publish"]).status.success());

    let said = doctor(&project);
    assert!(said.contains("Last good publish "), "{said}");
    assert!(!said.contains("No publish has worked yet."), "{said}");
}

/// A project with no `origin` gets one doctor note when sharing is on, and
/// none when it is off.
#[test]
fn doctor_says_a_project_without_origin_is_not_published() {
    let project = Project::new(None);
    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);

    let said = doctor(&project);
    assert!(
        said.contains("shared: this project is not published, because it has no git origin"),
        "{said}"
    );
    assert!(said.contains("`git remote add origin <url>`"), "{said}");
    assert!(
        said.contains("`enabled = false` under [shared] in ~/.spoolway/"),
        "{said}"
    );

    project.ok(&["config", "set", "shared.enabled", "false"]);
    assert!(!doctor(&project).contains("not published"));
}

/// A record that cannot be parsed is named in doctor, not read as a publish
/// that went well, and a good publish writes a fresh one.
#[test]
fn doctor_names_a_record_it_cannot_read() {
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
    let home = fs::read_dir(project.base.join("home/.spoolway"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.join("shared-publish.json").exists())
        .expect("a publish wrote the record");
    fs::write(home.join("shared-publish.json"), "{ not json").unwrap();

    let said = doctor(&project);
    assert!(
        said.contains("shared-publish.json cannot be read"),
        "{said}"
    );
    assert!(said.contains("Delete it"), "{said}");

    project.ok(&["publish"]);
    assert!(!doctor(&project).contains("cannot be read"));
}

/// A share that refuses the file, though its folders exist, gets the same
/// note and the same fix as one that is not mounted.
#[cfg(unix)]
#[test]
fn a_share_that_refuses_the_file_names_the_folder_and_the_fix() {
    use std::os::unix::fs::PermissionsExt;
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
    let folder = project.csvs()[0].parent().unwrap().to_path_buf();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
    // A superuser writes through any mode, so there is nothing to refuse.
    let refused = fs::write(folder.join("probe"), "").is_err();

    let failed = project.spoolway(&["publish"]);
    let said = doctor(&project);
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    if !refused {
        return;
    }

    assert!(!failed.status.success());
    let note = said
        .lines()
        .find(|line| line.contains("shared publish failed at"))
        .unwrap_or_else(|| panic!("no failure note: {said}"));
    assert!(
        note.contains(&format!(
            "{} cannot be written to",
            project.shared.display()
        )),
        "{note}"
    );
    assert!(
        note.contains("Mount the shared folder, or set [shared] dir in"),
        "{note}"
    );
}

const WEBSHOP: &str = "git@github.com:acme/webshop.git";

/// A project set to publish into its own `shared` folder as alice.
fn sharing_project() -> Project {
    let project = Project::new(Some(WEBSHOP));
    project.bank_ledger();
    project.ok(&[
        "config",
        "set",
        "shared.dir",
        project.shared.to_str().unwrap(),
    ]);
    project.ok(&["config", "set", "shared.person", "alice"]);
    project
}

/// Every file under the share with its bytes, to compare before and after a
/// refused publish.
fn share_contents(project: &Project) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files: Vec<_> = project
        .csvs()
        .into_iter()
        .map(|path| {
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    files.sort();
    files
}

/// A second checkout of one repository is refused with an error naming the
/// other checkout and both shared paths, writes nothing, and shows as a failed
/// publish in doctor. It is still refused after the first checkout turns
/// sharing off, which the note outlives.
///
/// Without the claim the second publish rewrote the CSV from its own empty
/// ledger and replaced the first one's rows.
#[test]
fn a_second_checkout_is_refused_before_it_writes() {
    let first = sharing_project();
    first.ok(&["publish"]);
    let second = first.second_checkout(WEBSHOP);
    let before = share_contents(&first);
    assert_eq!(before.len(), 1, "{before:?}");
    let csv = before[0].0.clone();

    let out = first.spoolway_in(&second, &["publish"]);
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stderr)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let folder = csv.with_extension("");
    assert!(
        said.starts_with(&format!(
            "error: {} already publishes github.com-acme-webshop from this host, and two checkouts of \
             one repository on one host are not supported. Nothing was written. Turn sharing \
             off here with `spoolway config override --set shared.enabled=false`, or move {} \
             and {}/ out of the share, then run `spoolway publish`.",
            first.root.display(),
            csv.display(),
            folder.display()
        )),
        "{said}"
    );
    assert_eq!(share_contents(&first), before);

    let note = doctor_in(&first, &second);
    assert!(
        note.contains("shared publish failed at")
            && note.contains("No publish has worked yet. Turn sharing off here"),
        "{note}"
    );

    // The note outlives the first checkout's own settings.
    first.ok(&["config", "set", "shared.enabled", "false"]);
    let out = first.spoolway_in(&second, &["publish"]);
    assert!(!out.status.success());
    assert_eq!(share_contents(&first), before);
}

/// Moving the CSV and the repository folder out of the share hands the path to
/// whoever publishes next, and the old writer is then the one refused.
#[test]
fn moving_the_files_out_frees_the_path() {
    let first = sharing_project();
    first.ok(&["publish"]);
    let second = first.second_checkout(WEBSHOP);
    let csv = first.csvs().remove(0);
    let folder = csv.with_extension("");
    fs::create_dir_all(folder.join("tasks")).unwrap();
    fs::write(folder.join("tasks/old.md"), "a task").unwrap();

    // Either file alone still holds the path.
    fs::remove_file(&csv).unwrap();
    assert!(!first.spoolway_in(&second, &["publish"]).status.success());
    assert!(!csv.exists());
    fs::write(&csv, "person\n").unwrap();
    fs::remove_dir_all(&folder).unwrap();
    assert!(!first.spoolway_in(&second, &["publish"]).status.success());
    assert_eq!(fs::read_to_string(&csv).unwrap(), "person\n");

    fs::remove_file(&csv).unwrap();
    let said =
        String::from_utf8_lossy(&first.spoolway_in(&second, &["publish"]).stdout).into_owned();
    assert!(
        said.starts_with(&format!("wrote   {}", csv.display())),
        "{said}"
    );
    assert!(!first.spoolway(&["publish"]).status.success());
}

/// A share published before the claims file existed has no note, so the first
/// checkout to publish to it afterwards takes the path, whichever one wrote it.
#[test]
fn a_path_with_no_note_goes_to_the_first_publisher() {
    let first = sharing_project();
    first.ok(&["publish"]);
    let second = first.second_checkout(WEBSHOP);
    fs::remove_file(first.base.join("home/.spoolway/shared-claims.json")).unwrap();

    assert!(first.spoolway_in(&second, &["publish"]).status.success());
    assert!(!first.spoolway(&["publish"]).status.success());
}

/// A claims file that cannot be read stops the publish and is named, since
/// going on without it could overwrite the other checkout's rows.
#[test]
fn an_unreadable_claims_file_fails_the_publish_and_names_it() {
    let project = sharing_project();
    let claims = project.base.join("home/.spoolway/shared-claims.json");
    fs::write(&claims, "{ not json").unwrap();

    let out = project.spoolway(&["publish"]);
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains(&claims.display().to_string()), "{said}");
    assert!(said.contains("cannot be read"), "{said}");
    assert!(project.csvs().is_empty());
}

/// In a git share a refused publish makes no commit and pushes nothing.
#[test]
fn a_refused_publish_in_a_git_share_makes_no_commit() {
    let first = Project::new(Some(WEBSHOP));
    first.bank_ledger();
    let (bare, clone) = shared_clone(&first, "mine");
    publish_into(&first, &clone);
    first.ok(&["publish"]);
    let second = first.second_checkout(WEBSHOP);
    first.spoolway_in(
        &second,
        &["config", "set", "shared.dir", clone.to_str().unwrap()],
    );
    let commits = git_at(&bare, &["rev-list", "--count", "main"]);
    let head = git_at(&clone, &["rev-parse", "HEAD"]);

    let out = first.spoolway_in(&second, &["publish"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already publishes"));
    assert_eq!(git_at(&bare, &["rev-list", "--count", "main"]), commits);
    assert_eq!(git_at(&clone, &["rev-parse", "HEAD"]), head);
    assert_eq!(git_at(&clone, &["status", "--porcelain"]), "");
}

/// A publish that fails on an unmounted share does not take the path from the
/// checkout that holds it: the path looks free only because the files are not
/// there to see, and the first checkout is refused no differently after the
/// share is back.
#[test]
fn a_failed_publish_does_not_take_a_path() {
    let first = sharing_project();
    first.ok(&["publish"]);
    let second = first.second_checkout(WEBSHOP);
    let before = share_contents(&first);
    let claims = first.base.join("home/.spoolway/shared-claims.json");
    let noted = fs::read_to_string(&claims).unwrap();

    // A file where the share's folder should be: nothing can be made there.
    let away = first.base.join("shared-away");
    fs::rename(&first.shared, &away).unwrap();
    fs::write(&first.shared, "not a folder").unwrap();
    let out = first.spoolway_in(&second, &["publish"]);
    fs::remove_file(&first.shared).unwrap();
    fs::rename(&away, &first.shared).unwrap();
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("already publishes"));

    assert_eq!(fs::read_to_string(&claims).unwrap(), noted);
    let out = first.spoolway_in(&second, &["publish"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("already publishes"));
    assert_eq!(share_contents(&first), before);
    assert!(first.spoolway(&["publish"]).status.success());
}

/// One share folder reached through a symlink is the same share: the second
/// checkout is refused, and the first one's rows stay.
#[cfg(unix)]
#[test]
fn a_second_spelling_of_the_share_folder_is_the_same_path() {
    let first = sharing_project();
    first.ok(&["publish"]);
    let second = first.second_checkout(WEBSHOP);
    let before = share_contents(&first);
    let link = first.base.join("shared-link");
    std::os::unix::fs::symlink(&first.shared, &link).unwrap();
    let out = first.spoolway_in(
        &second,
        &["config", "set", "shared.dir", link.to_str().unwrap()],
    );
    assert!(out.status.success());

    let out = first.spoolway_in(&second, &["publish"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already publishes"));
    assert_eq!(share_contents(&first), before);
}

/// A share folder that does not exist yet, reached through a symlink, is noted
/// under the same path the next publish looks it up by, so the second checkout
/// with the same `shared.dir` is refused.
#[cfg(unix)]
#[test]
fn a_share_folder_made_by_the_first_publish_is_noted_by_its_real_path() {
    let first = Project::new(Some(WEBSHOP));
    first.bank_ledger();
    let real = first.base.join("real");
    fs::create_dir_all(&real).unwrap();
    let link = first.base.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let team = link.join("team");
    first.ok(&["config", "set", "shared.dir", team.to_str().unwrap()]);
    first.ok(&["config", "set", "shared.person", "alice"]);
    let second = first.second_checkout(WEBSHOP);
    first.spoolway_in(
        &second,
        &["config", "set", "shared.dir", team.to_str().unwrap()],
    );
    first.ok(&["publish"]);
    let before: Vec<_> = {
        let csv = fs::read_dir(real.join("team/alice"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("github.com-acme-webshop.csv");
        vec![(csv.clone(), fs::read(&csv).unwrap())]
    };

    let out = first.spoolway_in(&second, &["publish"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already publishes"));
    assert_eq!(fs::read(&before[0].0).unwrap(), before[0].1);
}
