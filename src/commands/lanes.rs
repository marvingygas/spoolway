//! The pane-facing command: `spoolway lane` — reads a lane, answers it, or
//! attaches to it, depending on which flag was given.
//!
//! `attach`, `answer` and `logs` below keep the bodies and the error text
//! they had as their own clap commands; only [`lane_cmd`] and the argument
//! structs it builds for them are new. That split stays because the three
//! questions really are different functions — `attach` execs into a child
//! process and never returns on success, `answer` needs a live `Mux`, `logs`
//! makes its own — and folding them into one body would tangle three control
//! flows for no reader's benefit.

use super::*;

/// Arguments for [`logs`], [`answer`] and [`attach`] — no longer clap
/// structs themselves, since `spoolway lane` is the one shape clap parses
/// now. [`lane_cmd`] builds one of these from a [`crate::cli::LaneArgs`] and
/// hands it to whichever of the three answers the flags asked for.
pub struct LogsArgs {
    pub lane: Option<String>,
    pub lines: usize,
}

pub struct AnswerArgs {
    pub lane: String,
    pub message: Vec<String>,
}

pub struct AttachArgs {
    pub lane: String,
}

/// `spoolway lane`: which of the three questions the flags ask.
///
/// Not named `lane`: several modules already have their own test-only `lane`
/// helper building a fixture `Entry` or `Lane`, and a name shared with a
/// command is easy to reach for by mistake in a `use super::*` test module.
///
/// At most one of `message` and `attach` can be set — clap already refused
/// the combination, and refused `--lines` alongside either, at parse time —
/// so this is a plain three-way branch rather than a validation.
pub fn lane_cmd(
    repo: &Repo,
    pipelines: &Pipelines,
    mux: &dyn Mux,
    args: &crate::cli::LaneArgs,
    in_lane: bool,
    json: bool,
) -> Result<()> {
    // `requires = "lane"` on both flags in `LaneArgs` means clap has already
    // refused `-m` or `--attach` with no lane, so `expect` here is
    // unreachable rather than a real fallibility. `--json` alongside either
    // is silently ignored, the same as `--json` alongside a subcommand with
    // nothing to render as JSON: `--attach` execs into another process and
    // `-m` sends a message, and neither prints a reading there is a second
    // way to say.
    if args.attach {
        let lane = args
            .lane
            .clone()
            .expect("clap requires a lane with --attach");
        return attach(repo, pipelines, mux, &AttachArgs { lane });
    }
    if let Some(message) = &args.message {
        refuse_from_lane(repo, &refusal::LANE_ANSWER, in_lane, None)?;
        let lane = args.lane.clone().expect("clap requires a lane with -m");
        // A one-element Vec, not a flattened String: `answer`'s body — kept
        // byte-for-byte per the acceptance criteria — still does
        // `args.message.join(" ")`, and a single element joins back to
        // itself, so this is what lets that body stay untouched.
        return answer(
            repo,
            pipelines,
            mux,
            &AnswerArgs {
                lane,
                message: vec![message.clone()],
            },
        );
    }
    logs(
        repo,
        pipelines,
        &LogsArgs {
            lane: args.lane.clone(),
            lines: args.lines,
        },
        json,
    )
}

/// The id of the live task whose lane has `half` for its task half: the task
/// with that id, else the one whose `routine:` it is — see
/// [`crate::mux::lane_owner`]. A name no live task answers to is returned as
/// it stands, so a lane whose task has left the queue still reports its
/// session.
fn task_id_of(repo: &Repo, half: &str) -> String {
    let tasks = repo.tasks().unwrap_or_default();
    crate::mux::lane_owner(half, &tasks)
        .map_or_else(|| half.to_string(), |task| task.id().to_string())
}

/// A person's answer to a lane that ended its turn on a question.
///
/// Open a lane's session in this terminal, with its whole conversation.
///
/// The interactive counterpart of [`answer`]. Under a resident backend the
/// session is already open in its pane, and a second client on one session is
/// a corruption nobody asked for — so there this only says where the pane is.
/// Headless, the lane's own session is reopened by the same resume flags a
/// later turn would use, in the same working directory the lane ran in,
/// because at least one kind keys its session store on that directory.
pub fn attach(repo: &Repo, pipelines: &Pipelines, mux: &dyn Mux, args: &AttachArgs) -> Result<()> {
    let lane = args.lane.trim();
    let Some((_, half)) = crate::mux::parse_lane_name(lane, &pipelines.all_step_ids()) else {
        bail!(
            "`{lane}` is not a spoolway lane — a lane is named `<task> · <step>`, and \
             a dispatch run's board names the waiting ones"
        );
    };

    let task_id = task_id_of(repo, half);

    if mux.resident_while_waiting()
        && let Ok(lanes) = mux.list_lanes()
        && let Some(live) = lanes.iter().find(|l| l.name == lane)
    {
        println!(
            "`{lane}` is resident in pane {} (workspace {}) — its session is already \
                     open there; type into it rather than opening it twice.",
            live.pane_id, live.workspace_id
        );
        return Ok(());
    }

    let (kind, session) = crate::dispatch::lane_session(repo, lane).with_context(|| {
        format!(
            "no session recorded for `{lane}` — nothing to reopen. \
             `spoolway lane {lane}` still has its output"
        )
    })?;
    let adapter = crate::agent::adapter(&kind)
        .with_context(|| format!("lane `{lane}` ran an unknown agent kind `{kind}`"))?;
    let argv = adapter.attach_args(&session).with_context(|| {
        format!("`{kind}` has no established resume flags, so its session cannot be reopened")
    })?;

    // The lane's own working directory, while it still exists: at least one
    // kind stores sessions per directory, and resuming from anywhere else
    // would find nothing.
    let cwd = repo
        .task(&task_id)
        .ok()
        .and_then(|task| task.front.worktree_path.clone())
        .filter(|path| path.is_dir())
        .unwrap_or_else(|| repo.root.clone());

    eprintln!("opening `{lane}` ({kind}, session {session})…");
    let mut command = std::process::Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(&cwd)
        // For a kind whose session is pinned by a home rather than by an id,
        // this is what makes the argv above mean *this* session. Empty for
        // every other kind.
        .envs(adapter.session_env(&session));

    use std::os::unix::process::CommandExt;
    // Become the agent: same terminal, same stdio, nothing left behind.
    Err(command.exec()).with_context(|| format!("starting `{}`", argv[0]))
}

/// The counterpart of typing into the lane's pane, for the backend that has no
/// pane. This is the person the gate exists for, so the only checks here are
/// the ones that keep the message from going somewhere it cannot be read.
pub fn answer(repo: &Repo, pipelines: &Pipelines, mux: &dyn Mux, args: &AnswerArgs) -> Result<()> {
    let message = args.message.join(" ");
    let message = message.trim();
    if message.is_empty() {
        bail!("an answer with no words in it is not one");
    }

    let lane_name = args.lane.trim();
    let (step, half) = crate::mux::parse_lane_name(lane_name, &pipelines.all_step_ids())
        .with_context(|| {
            format!(
                "`{lane_name}` is not a lane name — lanes are `<task> · <step>`, and \
                 `spoolway lane` lists the ones that exist"
            )
        })?;
    let task = repo.task(&task_id_of(repo, half))?;

    let lanes = mux.list_lanes()?;
    let lane = lanes
        .iter()
        .find(|lane| lane.name == lane_name)
        .with_context(|| format!("no live lane `{lane_name}` — nothing there to answer"))?;

    // The same ownership rule everything else works to: a name alone does not
    // say whose session it is.
    let ours = lane.cwd == repo.root || Some(&lane.cwd) == task.front.worktree_path.as_ref();
    if !ours {
        bail!(
            "lane `{lane_name}` is working in {}, which is not this project",
            lane.cwd.display()
        );
    }

    // Spelled out rather than `is_busy()`: a lane parked on a permission
    // prompt has not finished its turn either, and sending it `prompt` would
    // land behind whatever the modal is waiting on rather than reach the
    // agent at all.
    if matches!(
        lane.status,
        crate::mux::LaneStatus::Working | crate::mux::LaneStatus::Blocked
    ) {
        bail!(
            "lane `{lane_name}` is `{}` — it has not finished its turn, so there is nothing \
             to answer yet. `spoolway lane {lane_name}` shows where it is.",
            lane.status
        );
    }

    // The pass that writes `prompt.stalled` for the dispatcher's own prompts
    // is not running here, so an answer that needed a second Enter writes its
    // line itself.
    if mux.prompt_noting_stall(lane_name, message)? {
        crate::problem_log::append(repo, &crate::dispatch::prompt_stalled(task.id(), step));
    }
    println!("{lane_name}: answered — `spoolway lane {lane_name}` follows what it does with it");
    Ok(())
}

/// Read a lane, without a model and without attaching to anything.
///
/// This says what a lane wrote, the way looking at a pane costs nothing.
/// Headless it is the only way to watch a lane at all.
pub fn logs(repo: &Repo, pipelines: &Pipelines, args: &LogsArgs, json: bool) -> Result<()> {
    let mux = crate::mux::backend(repo)?;

    let Some(lane) = args.lane.clone() else {
        let lanes = mux.list_lanes()?;
        if json {
            let rows: Vec<serde_json::Value> = lanes
                .iter()
                .map(|lane| serde_json::json!({"name": lane.name, "status": lane.status.to_string()}))
                .collect();
            println!("{}", serde_json::to_string_pretty(&rows)?);
            return Ok(());
        }
        if lanes.is_empty() {
            println!("no lanes are running.");
            return Ok(());
        }
        for lane in lanes {
            println!("  {:<24} {}", lane.name, lane.status);
        }
        return Ok(());
    };

    // Named rather than guessed at, and checked against the pipeline:
    // `<task> · <step>` is what makes a lane spoolway's, and a name that is
    // not one is a person's typo far more often than it is a lane nobody
    // listed.
    if crate::mux::parse_lane_name(&lane, &pipelines.all_step_ids()).is_none() {
        bail!(
            "`{lane}` is not a lane name — lanes are `<task> · <step>`, and `spoolway lane` with \
             no argument lists the ones that exist"
        );
    }

    // A command step's output is never on a pane, and the pane it would be
    // read from is actively misleading: a `run:` step attaches no agent, so
    // what is on screen is residue from whichever agent step ran there last.
    // A lane an hour into a 45-minute suite and a lane whose agent died look
    // identical from there, which is what made a working lane read as a dead
    // one. The wrapper has been writing both streams to a file the whole time,
    // so this reads that instead, and reads it first.
    if let Some(text) = command_log(repo, &lane, args.lines) {
        return print_lane_text(&lane, &text, json);
    }

    // A live pane is still the pane: it is where the lane is actually
    // writing, and reading it costs nothing whether the lane is a staffed
    // `blocked` step's or any other. Only once that fails — no pane, because
    // the lane has already settled and, on an unattended run, its pane was
    // closed before this command could be typed — is there anything to fall
    // back to.
    let text = match mux.read(&lane, args.lines) {
        Ok(text) => text,
        Err(err) => {
            let Some((kind, session)) = crate::dispatch::lane_session(repo, &lane) else {
                return Err(err);
            };
            crate::usage::transcript_tail(&kind, &session, args.lines).ok_or(err)?
        }
    };
    print_lane_text(&lane, &text, json)
}

/// One lane's read-out, as `--json` or as the plain text it always was —
/// shared by both sources `logs` reads from, a command step's log and a
/// live pane, since a JSON consumer wants the same shape whichever one
/// answered.
fn print_lane_text(lane: &str, text: &str, json: bool) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({"lane": lane, "text": text}))?
        );
        return Ok(());
    }
    match text.trim().is_empty() {
        true => println!("`{lane}` has written nothing yet."),
        false => println!("{text}"),
    }
    Ok(())
}

/// The tail of a command step's log, with a line saying which run it is and
/// where the whole of it lives.
///
/// `None` when this lane has no command run at all, which is every agent lane
/// — the caller then reads the pane as it always did. The lane name is turned
/// into its run key first, because a routine copy's lane name drops the
/// numbered id the command run is filed under.
fn command_log(repo: &Repo, lane: &str, lines: usize) -> Option<String> {
    let runs = crate::command_step::Runs::new(&repo.root);
    // Filed under the numbered id, which a routine's lane name drops.
    let key = crate::mux::lane_key(lane, &repo.tasks().unwrap_or_default());
    let path = runs.log_path(&key);
    let body = std::fs::read_to_string(&path).ok()?;

    let tail: Vec<&str> = body.lines().rev().take(lines).collect();
    let tail: String = tail.into_iter().rev().collect::<Vec<_>>().join("\n");

    let state = match runs.state(&key) {
        crate::command_step::RunState::Running => match runs.elapsed(&key) {
            Some(for_) => format!(
                "running for {}",
                crate::config::human_duration::format(for_)
            ),
            None => "running".to_string(),
        },
        crate::command_step::RunState::Exited(code) => format!("exited {code}"),
        crate::command_step::RunState::Interrupted => {
            "interrupted without an exit code — it will be run again".to_string()
        }
        crate::command_step::RunState::Fresh => "over, and its run has been forgotten".to_string(),
    };
    Some(format!(
        "`{lane}` is a command step, {state} — {}\n\n{tail}",
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::testutil::fixture;

    /// `attach` and `answer` turn a lane name's task half into the live task:
    /// a routine's name finds its copy, a numbered id still finds itself, and a
    /// name no live task answers to is returned as it stands. Without the
    /// routine lookup `spoolway lane "rel · implement" -m ...` failed with
    /// `no task rel`.
    #[test]
    fn a_routine_lane_name_finds_its_live_copy_by_routine_and_by_id() {
        let (repo, _root_guard) = fixture("lane-routine-owner");
        let doc = crate::commands::testutil::task_text(
            "rel-1",
            "routine: rel\nstage: implement\n",
            crate::commands::testutil::BODY,
        );
        std::fs::write(repo.queue_dir().join("rel-1.md"), doc).unwrap();

        assert_eq!(task_id_of(&repo, "rel"), "rel-1");
        assert_eq!(task_id_of(&repo, "rel-1"), "rel-1");
        assert_eq!(task_id_of(&repo, "gone"), "gone");
    }

    /// A lane can no longer answer for itself: `spoolway lane -m` refuses
    /// before it ever touches a `Mux`, which is why a real `Headless` backend
    /// is enough here — nothing about it is expected to run.
    #[test]
    fn lane_m_refuses_from_inside_a_lanes_own_environment() {
        let (repo, _root_guard) = fixture("lane-m-in-lane");
        let pipelines = Pipelines::builtin();
        let headless = crate::headless::Headless::new(&repo.root, &repo.home, repo.headless_dir());

        let err = lane_cmd(
            &repo,
            &pipelines,
            &headless,
            &crate::cli::LaneArgs {
                lane: Some("task · step".into()),
                message: Some("go ahead".into()),
                attach: false,
                lines: 200,
            },
            true,
            false,
        )
        .expect_err("a lane must not be able to answer another lane for itself");
        let said = format!("{err:#}");
        assert!(said.contains("lane's own environment"), "{said}");
    }

    /// A backend with one idle lane, whose prompts all report a stall.
    struct StallingMux {
        lane: crate::mux::Lane,
    }

    impl Mux for StallingMux {
        fn name(&self) -> &'static str {
            "stalling"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn unavailable(&self) -> String {
            unimplemented!()
        }
        fn resident_while_waiting(&self) -> bool {
            unimplemented!()
        }
        fn list_lanes(&self) -> Result<Vec<crate::mux::Lane>> {
            Ok(vec![self.lane.clone()])
        }
        fn create_workspace(
            &self,
            _cwd: &std::path::Path,
            _branch: &str,
            _base: &str,
            _label: &str,
        ) -> Result<crate::mux::Workspace> {
            unimplemented!()
        }
        fn remove_workspace(&self, _workspace_id: &str) -> Result<()> {
            unimplemented!()
        }
        fn close_workspace(&self, _workspace_id: &str) -> Result<()> {
            unimplemented!()
        }
        fn close_tab(&self, _tab_id: &str) -> Result<()> {
            unimplemented!()
        }
        fn create_pane(
            &self,
            _cwd: &std::path::Path,
            _label: &str,
        ) -> Result<crate::mux::Workspace> {
            unimplemented!()
        }
        fn split_pane(&self, _tab_id: &str, _cwd: &std::path::Path) -> Result<String> {
            unimplemented!()
        }
        fn close_pane(&self, _pane_id: &str) -> Result<()> {
            unimplemented!()
        }
        fn start_lane(
            &self,
            _spec: &crate::mux::LaneSpec<'_>,
            _tick: &mut dyn FnMut(),
        ) -> Result<()> {
            unimplemented!()
        }
        fn prompt(&self, _name: &str, _text: &str) -> Result<()> {
            Ok(())
        }
        fn prompt_noting_stall(&self, _name: &str, _text: &str) -> Result<bool> {
            Ok(true)
        }
        fn read(&self, _name: &str, _lines: usize) -> Result<String> {
            unimplemented!()
        }
        fn interrupt_lane(&self, _name: &str) -> Result<()> {
            unimplemented!()
        }
        fn stop_lane(&self, _name: &str, _pane_id: &str) -> Result<()> {
            unimplemented!()
        }
        fn focus_lane(&self, _name: &str) -> Result<()> {
            unimplemented!()
        }
        fn rename_pane(&self, _pane_id: &str, _label: &str) -> Result<()> {
            unimplemented!()
        }
    }

    /// A person's answer that needed a second Enter leaves a `prompt.stalled`
    /// line with the task and step the lane name carries, since no dispatcher
    /// pass is there to write it.
    #[test]
    fn a_stalled_answer_writes_prompt_stalled() {
        let (repo, _root_guard) = fixture("lane-answer-stalled");
        crate::commands::testutil::add(&repo, "demo", &[]);
        let pipelines = Pipelines::builtin();
        let mux = StallingMux {
            lane: crate::mux::Lane {
                name: "demo · implement".into(),
                kind: "pi".into(),
                status: crate::mux::LaneStatus::Idle,
                pane_id: "w1:p1".into(),
                tab_id: "w1:t1".into(),
                workspace_id: "w1".into(),
                cwd: repo.root.clone(),
                launch_pending: None,
                interactive_ready: None,
            },
        };

        answer(
            &repo,
            &pipelines,
            &mux,
            &AnswerArgs {
                lane: "demo · implement".into(),
                message: vec!["yes".into()],
            },
        )
        .unwrap();

        let log = std::fs::read_to_string(crate::problem_log::path(&repo)).unwrap();
        let lines: Vec<_> = log
            .lines()
            .filter(|l| l.contains("  prompt.stalled  "))
            .collect();
        assert_eq!(lines.len(), 1, "{log}");
        assert!(
            lines[0].contains(" task=demo step=implement  "),
            "{}",
            lines[0]
        );
    }
}
