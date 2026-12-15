//! What a command's own load of the project's setup writes to the problem log.
//!
//! A config or pipeline that does not parse, a retired key and an override
//! that no longer applies each reach a person as a line on stderr, and none
//! reaches a team that counts the kinds across its users' logs. They are
//! conditions: a project holds the trouble from one command to the next, so
//! each opens one line when it first appears and closes with `cleared` when a
//! command loads the setup without it, as `src/problem_open.rs` keeps them.
//!
//! The `config.toml` that does not parse is written by [`crate::repo::Repo`]'s
//! own discovery, which is where that file is read and the project's home is
//! first known. This module covers the rest: the pipelines, the retired keys
//! of the tracked `config.toml`, and every override the private layer holds
//! that no longer applies. The overrides are read off the layer itself, as
//! `spoolway override list` reads them, and not off what this process
//! happened to load. A prompt override is only found when a prompt is
//! resolved, and that comes after this runs, so a record of what was loaded
//! would miss it. A load that failed would also say nothing about the
//! overrides it never reached, and a line closed on that say-so would open
//! again with the next good load.

use std::collections::BTreeSet;

use crate::overrides::Ignored;
use crate::pipeline::Pipelines;
use crate::problem_log::{Kind, Problem};
use crate::problem_open;
use crate::repo::Repo;

/// The `file=` of a `config.broken` line for the pipelines, which are read
/// from several files and say in their own error which one failed.
const PIPELINES_FILE: &str = "pipelines";

/// Writes the lines this command's load of `repo`'s setup earns, and closes
/// the ones it no longer earns. `pipelines` is why the pipelines did not
/// load, when they did not.
pub fn record(repo: &Repo, pipelines: Option<&anyhow::Error>) {
    let pipelines_file = [("file".to_string(), PIPELINES_FILE.to_string())];
    match pipelines {
        Some(err) => problem_open::raise(
            repo,
            &Problem::new(Kind::ConfigBroken, format!("{err:#}")).field("file", PIPELINES_FILE),
        ),
        None => problem_open::clear(repo, Kind::ConfigBroken, &pipelines_file),
    }

    let mut held: Vec<(String, String)> = crate::config::retired_keys_held(&repo.setup_source())
        .into_iter()
        .map(|key| {
            let said = format!(
                "`{key}` is retired in config.toml and loaded past — `spoolway sync` drops it"
            );
            (key, said)
        })
        .collect();
    let ignored = pipelines
        .is_none()
        .then(|| ignored_overrides(repo))
        .flatten();
    held.extend(
        ignored
            .iter()
            .flatten()
            .map(|item| (item.key(), item.notice())),
    );
    for (key, said) in &held {
        problem_open::raise(
            repo,
            &Problem::new(Kind::ConfigRetiredKey, said.as_str()).field("key", key),
        );
    }
    // Nothing is closed on a load that could not read every override: the
    // lines that still hold would be reported fixed and opened again by the
    // next good load.
    if ignored.is_none() {
        return;
    }
    // Closed by key, so one that was fixed is one `cleared` line, and one that
    // is still held is not written twice. `field` rewrites whitespace in a
    // value, so the keys are compared as they were written.
    let keep: BTreeSet<String> = held
        .iter()
        .map(|(key, _)| key.split_whitespace().collect::<Vec<_>>().join("_"))
        .collect();
    problem_open::clear_unwanted(repo, Kind::ConfigRetiredKey, "key", || Some(keep));
}

/// Every override in the private layer that no longer applies, or `None` when
/// that cannot be told: the tracked config or pipelines the layer is checked
/// against do not load, so an override that looks fine may be stale.
fn ignored_overrides(repo: &Repo) -> Option<Vec<Ignored>> {
    if !repo.overrides_dir().is_dir() {
        return Some(Vec::new());
    }
    // The layer is checked against the folder the command itself loads, which
    // is `setup_source()`. In a lane of a project whose main checkout has a
    // setup, `checkout` is the lane's own worktree, and a task branch that
    // renames a step would make every report from that lane open a line for
    // an override the project still applies.
    let source = Repo {
        checkout: repo.setup_source(),
        ..repo.clone()
    };
    crate::config::Config::load_tracked(&source.checkout).ok()?;
    Pipelines::load_tracked(&source.checkout, &source.config).ok()?;
    let rows = crate::commands::collect_override_rows(&source).ok()?;
    Some(rows.into_iter().flat_map(|row| row.ignored).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pipeline that loads, so the setup under the project's root does.
    const DEFAULT: &str = include_str!("../assets/pipelines/default.yml");

    /// In a lane whose own branch no longer carries a prompt the project's
    /// setup still has, the override of that prompt applies, and it is not
    /// listed. The layer is checked against the folder the command loads, not
    /// the lane's worktree. Fails before: the lane's worktree was the folder
    /// checked, and the override read as one that no longer applies.
    #[test]
    fn an_override_is_checked_against_the_setup_the_command_loads() {
        let (mut repo, _guard) = crate::commands::testutil::fixture("load-notes-lane");
        let lane = repo.root.join("lane");
        for checkout in [&repo.root, &lane] {
            for (file, text) in [("config.toml", ""), ("pipelines/default.yml", DEFAULT)] {
                let path = checkout.join(".spoolway").join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
        }
        let ghost = repo.root.join(".spoolway/prompts/ghost");
        std::fs::create_dir_all(&ghost).unwrap();
        std::fs::write(ghost.join("PROMPT.md"), "tracked\n").unwrap();
        let overridden = repo.overrides_dir().join("prompts/ghost");
        std::fs::create_dir_all(&overridden).unwrap();
        std::fs::write(overridden.join("PROMPT.md"), "replaced\n").unwrap();

        repo.checkout = lane;
        assert_eq!(repo.setup_source(), repo.root);

        let found = ignored_overrides(&repo).expect("the setup loads");
        assert!(
            found.is_empty(),
            "an override the project applies was listed: {found:#?}"
        );
    }
}
