//! What the dispatcher's own start line says it ran with: herdr, each agent
//! CLI a pipeline uses, and the operating system.
//!
//! A team reading many problem logs needs to know which tool versions a line
//! came from, and a version changes far less often than a line is written, so
//! one `dispatcher.started` line names them for the whole run.
//!
//! Asking a CLI for its version starts a process, and a broken CLI can hang.
//! Each question has [`WAIT`] to be answered, all of them (and the kernel
//! release, on a system that has to ask for it) are asked at once, and a tool
//! that does not answer in time, or at all, is written as `unknown`. The
//! deadline covers reading the answer as well as the process exiting, since a
//! CLI that leaves a background process holding its output pipe would
//! otherwise be waited on for as long as that process lives. A start
//! therefore waits at most [`WAIT`] here, however many tools there are.

use std::collections::BTreeSet;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::pipeline::Pipelines;
use crate::repo::Repo;

/// How long one tool has to print its version before it is written as
/// `unknown`.
const WAIT: Duration = Duration::from_secs(3);

/// The sentence of a `dispatcher.started` line: herdr, then each agent CLI a
/// pipeline's steps run, then the OS and its kernel, joined by commas.
///
/// Only the agent kinds a step names are asked, so a project that never runs
/// `codex` never starts it.
pub fn start_sentence(repo: &Repo, pipelines: &Pipelines) -> String {
    let mut programs = vec!["herdr".to_string()];
    programs.extend(agent_programs(repo, pipelines));
    std::thread::scope(|scope| {
        let asked: Vec<_> = programs
            .iter()
            .map(|program| scope.spawn(move || describe(program, ask(program, &["--version"]))))
            .collect();
        // Asked in the same round as the tools: where the kernel release
        // needs `uname`, a second round after them could add another `WAIT`.
        let os = scope.spawn(os);
        let mut parts: Vec<String> = asked
            .into_iter()
            .zip(&programs)
            .map(|(thread, program)| {
                thread
                    .join()
                    .unwrap_or_else(|_| format!("{program} unknown"))
            })
            .collect();
        parts.push(
            os.join()
                .unwrap_or_else(|_| std::env::consts::OS.to_string()),
        );
        parts.join(", ")
    })
}

/// The program every step's agent profile launches, once each, in name order.
/// A profile the config no longer defines, or a kind with no adapter, is
/// skipped here: the pass that reaches such a step reports it.
fn agent_programs(repo: &Repo, pipelines: &Pipelines) -> BTreeSet<String> {
    pipelines
        .pipelines
        .values()
        .flat_map(|pipeline| &pipeline.steps)
        .filter_map(|step| step.agent.as_deref())
        .filter_map(|name| repo.config.agents.get(name))
        .filter_map(|profile| crate::agent::adapter(&profile.kind))
        .map(|adapter| adapter.program().to_string())
        .collect()
}

/// What `program args` printed on stdout and stderr, joined because a version
/// banner may land on either, or `None` when it could not be started, did not
/// finish within [`WAIT`], or exited non-zero. A process still running at the
/// deadline is killed.
fn ask(program: &str, args: &[&str]) -> Option<String> {
    ask_within(program, args, WAIT)
}

/// [`ask`], with a deadline of the caller's choosing.
///
/// Both pipes are drained on threads of their own, so the deadline holds for
/// the output as well as the exit. Reading them after the exit would block
/// for good on a CLI that leaves a background process holding one open. Such
/// a reader thread is left behind when the deadline passes and ends when that
/// process lets go.
fn ask_within(program: &str, args: &[&str], wait: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + wait;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut text = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut text);
            }
            let _ = sender.send(text);
        });
        receiver
    };
    let stdout = drain(child.stdout.take().map(|p| Box::new(p) as _));
    let stderr = drain(child.stderr.take().map(|p| Box::new(p) as _));
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let read = |receiver: mpsc::Receiver<Vec<u8>>| {
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()
    };
    let out = read(stdout)?;
    let err = read(stderr)?;
    Some(format!(
        "{}{}",
        String::from_utf8_lossy(&out),
        String::from_utf8_lossy(&err)
    ))
}

/// `<name> <version>` for a tool's answer, or `<program> unknown`.
///
/// Tools word it differently: `herdr 0.9.5`, `codex-cli 0.157.1`, and
/// `2.1.294 (Claude Code)` with no name at all. The version is the first
/// word that starts with a digit, and the name is the word before it, or
/// `program` when it leads.
fn describe(program: &str, answer: Option<String>) -> String {
    let unknown = || format!("{program} unknown");
    let Some(answer) = answer else {
        return unknown();
    };
    let words: Vec<&str> = answer.split_whitespace().collect();
    let Some(at) = words
        .iter()
        .position(|word| word.starts_with(|c: char| c.is_ascii_digit()))
    else {
        return unknown();
    };
    let name = match at {
        0 => program,
        _ => words[at - 1],
    };
    format!("{name} {}", words[at])
}

/// The operating system and its kernel release, such as `linux 6.18.0`. The
/// release is left off where it cannot be read.
fn os() -> String {
    let name = std::env::consts::OS;
    let release = match name {
        "linux" => std::fs::read_to_string("/proc/sys/kernel/osrelease").ok(),
        _ => ask("uname", &["-r"]),
    };
    match release.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        Some(release) => format!("{name} {release}"),
        None => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three shapes the shipped tools answer in read as the start line
    /// draws them, and an answer with no version, or none at all, as unknown.
    #[test]
    fn a_tools_answer_reads_as_its_name_and_version() {
        let said = |text: &str| Some(text.to_string());
        assert_eq!(describe("herdr", said("herdr 0.9.5\n")), "herdr 0.9.5");
        assert_eq!(
            describe("claude", said("2.1.294 (Claude Code)\n")),
            "claude 2.1.294"
        );
        assert_eq!(
            describe("codex", said("codex-cli 0.157.1\n")),
            "codex-cli 0.157.1"
        );
        assert_eq!(describe("pi", said("no number here")), "pi unknown");
        assert_eq!(describe("pi", None), "pi unknown");
    }

    /// A tool that never answers is cut off at its deadline and reads as
    /// unknown, rather than hanging the start.
    #[test]
    fn a_tool_that_does_not_answer_is_cut_off() {
        let started = Instant::now();
        let answer = ask_within("sleep", &["30"], Duration::from_millis(200));
        assert!(answer.is_none());
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(ask("spoolway-no-such-tool", &["--version"]).is_none());
    }

    /// A CLI that exits but leaves a background process holding its output
    /// pipe is cut off at the deadline as well, and not waited on until that
    /// process ends. Fails while the output is read after the exit with no
    /// deadline of its own.
    #[test]
    fn a_tool_that_leaves_its_pipe_open_is_cut_off() {
        let started = Instant::now();
        let answer = ask_within(
            "sh",
            &["-c", "sleep 10 & echo 1.0"],
            Duration::from_millis(300),
        );
        assert!(answer.is_none(), "{answer:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// The OS is named, with its kernel release where this machine has one.
    #[test]
    fn the_os_is_named() {
        assert!(os().starts_with(std::env::consts::OS));
    }
}
