//! `spoolway update` — take the newer binary, and nothing else.
//!
//! This used to also bring a project's own files forward: `config.toml`,
//! pipeline key references, skills. That half moved to [`crate::sync`], and
//! what is left here is a fact about this machine rather than about any
//! project — which release npm or Homebrew has, which of them installed this
//! binary, and whether a dispatcher is running the file this would replace.
//! None of that needs a `.spoolway/` directory anywhere above the current one,
//! so this runs from any directory, project or not — the one command besides
//! `spoolway init` that does.
//!
//! The split is why this and [`crate::sync`] read almost the same, on
//! purpose: installing a binary is done the moment npm or brew says so and
//! the hand-over lands; bringing a checkout's files forward needs a checkout
//! to land them in, and stays exactly where it always was.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// Take the newer release, if there is one, hand over to it, and say what
/// changed.
///
/// `cwd` is the directory this ran in — `cli.repo` if `-C` was given,
/// otherwise the process's own — never resolved into a project: a project is
/// exactly what this command must not require.
pub fn run(cwd: &Path) -> Result<()> {
    use std::io::IsTerminal;

    if let Some(status) = install(cwd)? {
        // The new binary did the hand-over, and its exit code is the one
        // that means anything — this process has nothing left to say.
        if !status.success() {
            std::process::exit(status.code().unwrap_or(1));
        }
        return Ok(());
    }

    let upgraded = std::env::var(crate::release::ENV_UPGRADED).ok();
    if let Some(previous) = digest_previous(upgraded.as_deref(), std::io::stdout().is_terminal())
        && let Some(digest) = crate::release_notes::update_digest(previous, true)?
    {
        println!();
        print!("{digest}");
    }
    if let Some(line) = closing_line(upgraded.as_deref()) {
        println!();
        println!("{line}");
    }
    Ok(())
}

/// What a finished install tells the person to do next. `update` replaces the
/// binary and nothing else, so each project still has its own files to bring
/// forward, and nothing else announces that.
const SYNC_REMINDER: &str = "Run spoolway sync in each project to apply the update.";

/// The line that ends a successful install, or `None` for every run that
/// installed nothing.
///
/// The install is done by the process `update` hands over to, which is the
/// only one carrying [`crate::release::ENV_UPGRADED`]. A run that found
/// nothing newer, an install npm cannot take, or a dispatcher in the way never
/// has it, so none of them tell anybody to sync an update that did not happen.
fn closing_line(upgraded: Option<&str>) -> Option<&'static str> {
    upgraded.map(|_| SYNC_REMINDER)
}

/// Whether this invocation is the successful far side of a person-facing npm
/// or brew handover. The terminal gate keeps stdout stable for scripts and
/// pipes; a forged or stale environment value cannot otherwise make a piped
/// run print a digest meant for a person at a terminal.
fn digest_previous(upgraded: Option<&str>, terminal: bool) -> Option<&str> {
    terminal.then_some(upgraded).flatten()
}

/// Take the newer release, if there is one, and hand over to it.
///
/// `Some(status)` means this process is done: the new binary was run in its
/// place and its exit status is the one that matters. `None` means carry on
/// here — nothing newer, nothing installable, or a dispatcher that must not
/// have its binary rewritten under it.
fn install(cwd: &Path) -> Result<Option<std::process::ExitStatus>> {
    let upgrade = crate::release::upgrade(&dispatcher_lock_file(cwd));
    install_upgrade(
        cwd,
        upgrade,
        crate::release::brew_upgrade,
        crate::release::hand_over,
    )
}

/// The project dispatcher's own lock, if `cwd` sits inside a project — a
/// path nothing will ever hold when it does not, so [`crate::release::
/// upgrade`] reads "no project here" the same way it reads "no dispatcher
/// running": there is nothing for a binary swap to interrupt either way.
fn dispatcher_lock_file(cwd: &Path) -> PathBuf {
    match crate::repo::Repo::discover_lenient(cwd) {
        Ok((repo, _, _)) => repo.lock_file(),
        Err(_) => cwd.join(".spoolway-update-no-project.lock"),
    }
}

/// Turn the release layer's exhaustive outcome into update behaviour. Keeping
/// the brew and handover calls injectable makes the success and failure edges
/// testable without replacing the running binary or invoking brew or npm; the
/// production caller passes [`crate::release::brew_upgrade`] and
/// [`crate::release::hand_over`] unchanged.
fn install_upgrade<B, F>(
    cwd: &Path,
    upgrade: crate::release::Upgrade,
    brew_upgrade: B,
    hand_over: F,
) -> Result<Option<std::process::ExitStatus>>
where
    B: FnOnce() -> std::io::Result<(std::process::ExitStatus, String)>,
    F: FnOnce(&[String], &str) -> Result<std::process::ExitStatus>,
{
    use crate::release::Upgrade;

    match upgrade {
        Upgrade::Current => Ok(None),

        Upgrade::Installed(version) => {
            println!("Installing spoolway {version}");
            println!(
                "  npm install -g {}@{version} --ignore-scripts",
                crate::release::PACKAGE
            );
            println!();
            Ok(Some(hand_over(&relaunch(cwd), &version)?))
        }

        // Said before brew runs, unlike npm's lines above, because brew's own
        // progress follows on the terminal and the person should know what
        // it is.
        Upgrade::Homebrew(version) => {
            let command = format!("brew upgrade {}", crate::release::BREW_FORMULA);
            println!("Installing spoolway {version}");
            println!("  {command}");
            println!();
            let (status, said) = brew_upgrade().map_err(|err| {
                note_failed(cwd, &format!("brew could not be started: {err}"));
                anyhow::anyhow!(
                    "could not start brew ({err}), so spoolway {} is still installed; \
                     run `{command}` yourself once brew works",
                    crate::release::current()
                )
            })?;
            if !status.success() {
                note_failed(
                    cwd,
                    &match said.is_empty() {
                        true => format!("`{command}` failed: {status}"),
                        false => format!("`{command}` failed: {said}"),
                    },
                );
                // brew has already printed its own error. Its exit status is
                // handed back so `update` exits with it rather than 0.
                println!();
                println!(
                    "brew upgrade did not finish, so spoolway {} is still installed.",
                    crate::release::current()
                );
                println!("Run it yourself to see the whole error:");
                println!();
                println!("  {command}");
                return Ok(Some(status));
            }
            println!();
            Ok(Some(hand_over(&relaunch(cwd), &version)?))
        }

        // The whole reason a channel is resolved before anything is said: a
        // binary neither npm nor Homebrew installed is told the install line
        // instead of being handed a command that would not replace it. Nothing
        // has been installed, so no sync reminder follows.
        Upgrade::Standalone => {
            println!(
                "This spoolway ({}) was not installed by npm, so it does not",
                crate::release::current()
            );
            println!("update itself. To get the latest release, run the install line again:");
            println!();
            println!("  {}", crate::release::INSTALL_LINE);
            Ok(None)
        }

        Upgrade::Unmanaged(version, said) => {
            note_failed(
                cwd,
                &format!("installing spoolway {version} failed: {said}"),
            );
            println!(
                "spoolway {version} is out. This binary was not installed by npm, so upgrade it"
            );
            println!("the way you installed it.");
            println!();
            Ok(None)
        }

        Upgrade::Dispatching(version, pid) => {
            println!("spoolway {version} is out, and a dispatcher is running (pid {pid}), so the");
            println!("binary was left alone — replacing it would kill the run mid-pass.");
            println!("Stop the dispatcher, then run spoolway update again.");
            println!();
            Ok(None)
        }
    }
}

/// Writes `update.failed` into the problem log of the project `cwd` sits in,
/// saying what npm or brew said. `update` runs from any directory, so a `cwd`
/// that is no project writes nothing: there is no log to put it in, and none
/// is made up.
///
/// The project is only looked up, never settled. Settling a git checkout
/// that no spoolway has stamped would mint an id in its `.git` and a home
/// under `~/.spoolway`, and a failed update run from any repository would
/// make a project of it to hold one line.
fn note_failed(cwd: &Path, said: &str) {
    use crate::repo::{Bind, Repo};
    if let Ok((repo, _, None)) = Repo::discover_lenient_as(cwd, Bind::Peek) {
        crate::problem_log::append(
            &repo,
            &crate::problem_log::Problem::new(crate::problem_log::Kind::UpdateFailed, said),
        );
    }
}

/// This command, as the new binary should run it.
///
/// `-C` is passed whether or not it was typed, and that is the point: the
/// child inherits a working directory, not a discovery. A `spoolway -C
/// /elsewhere update` that handed over without it would upgrade the binary
/// while sitting in whichever directory the terminal happened to have out,
/// rather than the one `-C` named.
fn relaunch(cwd: &Path) -> Vec<String> {
    vec![
        "-C".to_string(),
        cwd.display().to_string(),
        "update".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_terminal_interactive_handover_gets_a_digest() {
        assert_eq!(digest_previous(Some("0.1.0"), true), Some("0.1.0"));
        assert_eq!(digest_previous(None, true), None, "no handover happened");
        assert_eq!(digest_previous(Some("0.1.0"), false), None, "piped output");
    }

    #[test]
    fn only_a_successful_install_ends_with_the_sync_reminder() {
        assert_eq!(closing_line(Some("0.1.0")), Some(SYNC_REMINDER));
        assert_eq!(closing_line(None), None, "nothing was installed");
    }

    fn successful_status() -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(0)
    }

    #[test]
    fn every_upgrade_outcome_has_one_explicit_update_path() {
        use crate::release::Upgrade;

        let cwd = crate::scratch::root("update-upgrade-outcomes");
        assert!(
            install_upgrade(&cwd, Upgrade::Current, no_brew, |_, _| panic!(
                "no handover"
            ))
            .unwrap()
            .is_none()
        );
        assert!(
            install_upgrade(&cwd, Upgrade::Standalone, no_brew, |_, _| panic!(
                "no handover"
            ))
            .unwrap()
            .is_none()
        );
        assert!(
            install_upgrade(
                &cwd,
                Upgrade::Unmanaged("0.2.0".into(), "npm failed".into()),
                no_brew,
                |_, _| panic!("no handover")
            )
            .unwrap()
            .is_none()
        );
        assert!(
            install_upgrade(
                &cwd,
                Upgrade::Dispatching("0.2.0".into(), 42),
                no_brew,
                |_, _| panic!("no handover")
            )
            .unwrap()
            .is_none()
        );

        let status = install_upgrade(
            &cwd,
            Upgrade::Installed("0.2.0".into()),
            no_brew,
            |args, version| {
                assert_eq!(args, relaunch(&cwd));
                assert_eq!(version, "0.2.0");
                Ok(successful_status())
            },
        )
        .unwrap()
        .expect("an installed release hands over");
        assert!(status.success());
    }

    fn no_brew() -> std::io::Result<(std::process::ExitStatus, String)> {
        panic!("no brew upgrade")
    }

    fn exit_status(code: i32) -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(code << 8)
    }

    /// A finished `brew upgrade` hands over to the new binary; one that fails
    /// does not, and its own exit status is what `update` exits with.
    #[test]
    fn a_homebrew_upgrade_hands_over_and_a_failed_one_does_not() {
        use crate::release::Upgrade;

        let cwd = crate::scratch::root("update-homebrew-outcomes");
        let status = install_upgrade(
            &cwd,
            Upgrade::Homebrew("0.2.0".into()),
            || Ok((successful_status(), String::new())),
            |args, version| {
                assert_eq!(args, relaunch(&cwd));
                assert_eq!(version, "0.2.0");
                Ok(successful_status())
            },
        )
        .unwrap()
        .expect("an upgraded release hands over");
        assert!(status.success());

        let status = install_upgrade(
            &cwd,
            Upgrade::Homebrew("0.2.0".into()),
            || Ok((exit_status(3), "Error: it broke".to_string())),
            |_, _| panic!("no handover after a failed brew upgrade"),
        )
        .unwrap()
        .expect("a failed brew upgrade still ends the command");
        assert_eq!(status.code(), Some(3));

        let missing = install_upgrade(
            &cwd,
            Upgrade::Homebrew("0.2.0".into()),
            || Err(std::io::Error::other("not found")),
            |_, _| panic!("no handover without brew"),
        );
        assert!(missing.is_err());
    }

    /// A git checkout that carries a `.spoolway/` no spoolway has stamped yet,
    /// and a scratch home for it to be bound in. The guards come back with the
    /// paths: each directory goes when its guard drops.
    fn checkout_in_scratch_home(
        name: &str,
    ) -> (PathBuf, PathBuf, [crate::scratch::ScratchRoot; 2]) {
        let cwd = crate::scratch::root(&format!("update-failed-{name}"));
        let _ = std::fs::remove_dir_all(&cwd);
        std::fs::create_dir_all(&cwd).unwrap();
        crate::scratch::git_init(&cwd, &["-b", "main"]);
        std::fs::create_dir_all(cwd.join(crate::config::STATE_DIR)).unwrap();
        std::fs::write(cwd.join(crate::config::STATE_DIR).join("config.toml"), "").unwrap();
        crate::repo::run(&cwd, "git", &["add", "."]).unwrap();
        crate::repo::run(&cwd, "git", &["commit", "-q", "-m", "init"]).unwrap();
        let home = crate::scratch::root(&format!("update-failed-home-{name}"));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        (cwd.to_path_buf(), home.canonicalize().unwrap(), [cwd, home])
    }

    /// The `update.failed` lines of the log the project at `cwd` keeps.
    fn update_failed_lines(cwd: &Path) -> Vec<String> {
        let (repo, _, _) =
            crate::repo::Repo::discover_lenient_as(cwd, crate::repo::Bind::Peek).unwrap();
        std::fs::read_to_string(crate::problem_log::path(&repo))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("  update.failed  "))
            .map(str::to_string)
            .collect()
    }

    /// A failed `brew upgrade`, and an install of a binary npm did not make,
    /// each write `update.failed` with what the tool said, in the project the
    /// command runs in. Fails before the append: nothing reached the log.
    #[test]
    fn a_failed_update_writes_what_the_tool_said_to_the_project_log() {
        use crate::release::Upgrade;

        let (cwd, home, _guard) = checkout_in_scratch_home("said");
        crate::platform::test_home::with_home(&home, || {
            crate::repo::bind(&cwd).unwrap();
            install_upgrade(
                &cwd,
                Upgrade::Homebrew("0.2.0".into()),
                || Ok((exit_status(3), "Error: it broke".to_string())),
                |_, _| panic!("no handover after a failed brew upgrade"),
            )
            .unwrap();
            install_upgrade(
                &cwd,
                Upgrade::Unmanaged("0.2.0".into(), "npm error code E404".into()),
                no_brew,
                |_, _| panic!("no handover"),
            )
            .unwrap();
            let lines = update_failed_lines(&cwd);
            assert_eq!(lines.len(), 2, "{lines:#?}");
            assert!(lines[0].contains("Error: it broke"), "{}", lines[0]);
            assert!(lines[1].contains("npm error code E404"), "{}", lines[1]);
        });
    }

    /// A failed update run inside a git checkout no spoolway has stamped
    /// writes nothing, and does not make a project of it: no id in its `.git`
    /// and no home under `~/.spoolway`. Fails before the lookup: settling the
    /// checkout minted both to hold one line.
    #[test]
    fn a_failed_update_outside_a_project_makes_no_project_of_it() {
        use crate::release::Upgrade;

        let (cwd, home, _guard) = checkout_in_scratch_home("no-project");
        crate::platform::test_home::with_home(&home, || {
            install_upgrade(
                &cwd,
                Upgrade::Homebrew("0.2.0".into()),
                || Ok((exit_status(3), "Error: it broke".to_string())),
                |_, _| panic!("no handover after a failed brew upgrade"),
            )
            .unwrap();
            assert!(!crate::mux::state_root().exists());
        });
        let stamped: Vec<_> = std::fs::read_dir(cwd.join(".git"))
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("spoolway-"))
            .collect();
        assert!(stamped.is_empty(), "{stamped:?}");
    }

    /// `-C <dir> update` has to still target that directory after the
    /// handover, whatever directory this process itself is running in.
    #[test]
    fn relaunch_targets_cwd_not_the_process_directory() {
        let cwd = PathBuf::from("/some/elsewhere");
        assert_eq!(
            relaunch(&cwd),
            vec![
                "-C".to_string(),
                cwd.display().to_string(),
                "update".to_string(),
            ]
        );
    }

    /// No project at all: the dispatcher lock file this resolves to must
    /// never exist, so `crate::lock::Lock::holder` reads it as "nothing is
    /// running" rather than erroring — the whole point of `update` working
    /// from a directory with no `.spoolway/` above it.
    #[test]
    fn dispatcher_lock_file_with_no_project_never_exists() {
        let cwd = crate::scratch::root("update-no-project-lock");
        let _ = std::fs::remove_dir_all(&cwd);
        std::fs::create_dir_all(&cwd).unwrap();

        let lock_file = dispatcher_lock_file(&cwd);
        assert!(!lock_file.exists());
        assert!(crate::lock::Lock::holder(&lock_file).unwrap().is_none());
    }
}
