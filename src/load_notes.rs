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
//! first known. This module covers the rest, once the command has loaded
//! everything it will load: the pipelines, and the keys and overrides the
//! loads set aside.

use std::collections::BTreeSet;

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
    held.extend(crate::overrides::ignored_seen());
    for (key, said) in &held {
        problem_open::raise(
            repo,
            &Problem::new(Kind::ConfigRetiredKey, said.as_str()).field("key", key),
        );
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
