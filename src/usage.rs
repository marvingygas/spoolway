//! What each lane actually spent.
//!
//! spoolway never sees a token: it starts `pi` and `claude` in panes and reads
//! nothing they say to a model. So usage is not instrumented, it is *collected*
//! — both agents already write a JSONL transcript with per-turn token counts,
//! and spoolway's only real job is knowing which transcript belongs to which task
//! and step.
//!
//! That correlation is the whole design, and it is always a lookup by a name
//! spoolway chose rather than a guess from a working directory and a
//! modification time. Which part of the path carries that name depends on what
//! the CLI will accept. Most take a session id, so the dispatcher mints one per
//! lane, passes it through the `args` template as `{session_id}`, and finds the
//! transcript by its filename. One — codex — mints its own and refuses any
//! other, so what spoolway names is the *directory* instead: see
//! [`FileShape::OwnHome`] and [`crate::agent::Accounting::home_env`].
//!
//! The result is one line per finished lane in the project's own
//! `usage.jsonl` — see [`crate::repo::Repo::usage_file`] — appended
//! and never rewritten. A command step's run banks a line too, with no tokens
//! or session — see [`Entry::command`]. Append-only means there is no state to reconcile and
//! nothing a crash mid-pass can corrupt; it also means the record outlives the
//! task file, which `cleanup` archives.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::platform::home_dir;
use crate::repo::Repo;

/// Runtime state, next to `lanes.json`. Untracked, like the queue.
pub const LEDGER_FILE: &str = "usage.jsonl";

/// Tokens for one lane, by kind.
///
/// The priced classes are disjoint: a provider that reports cached input
/// separately excludes it from `input`, so summing them is right and does not
/// double count. `reasoning` is *not* in [`Tokens::total`] — both agents count
/// thinking inside `output`, and adding it again would inflate every figure.
///
/// Cache writes are split by the cache's lifetime because they are two prices,
/// not one: a five-minute write costs 1.25× the input rate and an hour costs
/// 2×. Claude Code writes an hour cache by default, so charging every write at
/// the five-minute rate understates a real transcript by around a third.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    /// Written to a five-minute cache.
    ///
    /// Ledger lines from before the split carried one undifferentiated
    /// `cache_write`; the alias folds those into this field, which is the
    /// cheaper of the two — an old line is therefore a lower bound rather than
    /// a number invented for it.
    #[serde(alias = "cache_write")]
    pub cache_write_5m: u64,
    /// Written to a one-hour cache.
    pub cache_write_1h: u64,
    /// Reported where the provider breaks it out. Informational: already
    /// counted in `output`.
    pub reasoning: u64,
}

impl Tokens {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write()
    }

    /// Every cache write, whatever its lifetime. For display and totals only —
    /// pricing must use the two fields separately, because they are two rates.
    pub fn cache_write(&self) -> u64 {
        self.cache_write_5m + self.cache_write_1h
    }

    pub fn add(&mut self, other: &Tokens) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write_5m += other.cache_write_5m;
        self.cache_write_1h += other.cache_write_1h;
        self.reasoning += other.reasoning;
    }

    /// What is in `self` and not yet in `already`.
    ///
    /// Saturating, because the only way a total goes backwards is a transcript
    /// that was truncated or rolled over, and the honest answer to "how much
    /// more?" is then zero rather than a negative that would credit the ledger.
    pub fn since(&self, already: &Tokens) -> Tokens {
        Tokens {
            input: self.input.saturating_sub(already.input),
            output: self.output.saturating_sub(already.output),
            cache_read: self.cache_read.saturating_sub(already.cache_read),
            cache_write_5m: self.cache_write_5m.saturating_sub(already.cache_write_5m),
            cache_write_1h: self.cache_write_1h.saturating_sub(already.cache_write_1h),
            reasoning: self.reasoning.saturating_sub(already.reasoning),
        }
    }

    pub fn is_zero(&self) -> bool {
        self.total() == 0
    }

    /// `self` limited, class by class, to what `whole` holds.
    ///
    /// A ledger line's `tier_tokens` is a part of its `tokens`. The split is
    /// recomputed over a whole transcript against today's price table, so
    /// when an earlier line banked none of it, or banked it under another
    /// threshold, the difference alone can exceed the line's own delta.
    pub fn within(&self, whole: &Tokens) -> Tokens {
        self.since(&self.since(whole))
    }
}

/// One finished lane, as written to the ledger — or, when [`Entry::command`]
/// is set, one finished run of a command step, which spent no tokens and has
/// no session. A command line leaves `kind`, `model`, `session` and `tokens`
/// at their defaults; every reader that looks a lane up by `session` already
/// skips an empty one, and [`Entry::is_lane`] is false for it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub ts: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step: String,
    // No `skip_serializing_if` here: `bank_lane`'s headless-interrupt path
    // already writes this blank on a real lane line — see its own doc — and
    // `spoolway eval --json` dumps that key as `""` today. Omitting it would
    // turn `jq '.pipeline'` into `null` on lines this task never touched,
    // which the Goal's "nothing on screen changes" rules out. A directory
    // line satisfies the "no pipeline" criterion by carrying it blank, the
    // same way [`Entry::agent`] does — the test beside `sweep_dirs` asserts
    // `== ""`, not an absent key.
    #[serde(default)]
    pub pipeline: String,
    /// Agent *profile* name from config — `pi`, `claude` — not the binary.
    ///
    /// No `skip_serializing_if`: see [`Entry::pipeline`]'s comment — the same
    /// headless-interrupt path leaves this blank on a real lane line too.
    #[serde(default)]
    pub agent: String,
    /// Agent kind: the CLI that ran, and so which transcript format was read.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub round: u32,
    /// Seconds the lane's pane was actually `Working`, not the whole time it
    /// was open — idle, parked and permission-prompt time bank nothing, so a
    /// gated lane waiting on a person is exactly what this excludes. A delta
    /// against what the same lane already banked, the same shape as
    /// `tokens`: a lane banked twice under the same task, step, round and
    /// session carries only its own share of the busy time on each line, not
    /// the whole span since it was banked before.
    #[serde(default)]
    pub wall_s: i64,
    /// Assistant turns in the transcript.
    #[serde(default)]
    pub turns: u32,
    #[serde(default)]
    pub tokens: Tokens,
    /// The part of `tokens` that came from turns over their model's price
    /// threshold, which `spoolway eval` prices at the tier's rates. Left out of
    /// the line when it is zero, so an untiered lane's line keeps its shape,
    /// and a line written before the field reads as all base-rate.
    #[serde(default, skip_serializing_if = "Tokens::is_zero")]
    pub tier_tokens: Tokens,
    /// Absent when nothing could price this model — never estimated. For a
    /// claude lane that owns its subagents, summed over the
    /// lane's lines it is at least [`Entry::reported_usd`] summed, so a session
    /// whose model nothing prices still has a cost where Claude Code reported
    /// one. That does not hold per line, both being deltas, nor for a session
    /// whose subagents are lines of their own: its reported total includes
    /// them and its cost does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,

    /// What Claude Code itself reported for the session this line belongs to,
    /// as a delta like `tokens` and `cost_usd` — see [`Harvest::reported_usd`].
    /// It is Claude Code's figure as it said it, subagents included, so it can
    /// exceed the `cost_usd` of a line whose subagents are banked as lines of
    /// their own. Absent for every other kind, and on a line written before
    /// the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_usd: Option<f64>,

    /// The largest single-turn context reading the transcript reached, over
    /// every deduped turn rather than just the last — see [`Harvest::ctx_peak`],
    /// which this is copied from. Absent on a line written before this field
    /// existed, and on a lane whose transcript could not be read at all —
    /// never estimated, the same rule [`Entry::cost_usd`] follows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctx_peak: Option<u64>,

    /// The pipeline's own `version:` this lane ran under — see
    /// [`crate::pipeline::Pipeline::version`]. Set once, when the lane
    /// starts, and never re-read: raising the pipeline's version while a
    /// lane is running does not relabel it.
    ///
    /// A line written before this field existed, or one still carrying the
    /// retired `version`/`commit` fingerprint, has no key of this name at
    /// all — the default reads it as `1.0`, the same as a pipeline file that
    /// never set one, rather than as some other version the fingerprint
    /// never meant.
    #[serde(default = "default_pipeline_version")]
    pub pipeline_version: String,
    /// What this lane reported: `pass`, `fail` or `block`.
    ///
    /// Absent means the lane never reported one — it was killed, or it ended
    /// its turn silently. That is a real state and worth telling apart from a
    /// failure, so it is left absent rather than filled in with a guess.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,

    /// Whether the report left the task on `blocked` — see
    /// [`crate::task::LastReport::blocked`]. Set whenever the report's final
    /// destination was `blocked`, including a `pass` or `fail` that ended
    /// there, where `outcome` alone says nothing about it; `spoolway eval`
    /// counts such a lane in `BLOCKS`.
    ///
    /// Absent on every line written before this field existed, which reads as
    /// `false`: those lines count exactly as they did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocked: bool,

    /// The run this lane was banked for: minted once, with the task's
    /// worktree, and copied onto every lane banked for that task from then on.
    ///
    /// Absent on every line written before runs existed — [`crate::eval`]
    /// falls back to a key derived from the task and its earliest round, so a
    /// historical pass is still nameable rather than left out of the table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,

    /// The trial this task is one arm of, banked verbatim from
    /// `task.front.trial` — see [`crate::task::Frontmatter::trial`]. Absent on
    /// every ordinary task, which is what lets `spoolway eval --by task --trial
    /// <id>` find only the arms and nothing else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<String>,

    /// The group the trial arm was forked from, banked verbatim from
    /// `task.front.trial_group` — see
    /// [`crate::task::Frontmatter::trial_group`]. Set exactly when
    /// [`Self::trial`] is, and absent on every ordinary line: an arm's own
    /// task is deleted once its trial settles, and its `group:` was
    /// `<group>-<pipeline>` anyway, so this is what still names a settled
    /// trial by the group a person tried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial_group: Option<String>,

    /// The routine this task is a queued copy of, banked verbatim from
    /// `task.front.routine` — see [`crate::task::Frontmatter::routine`].
    /// `spoolway eval --by task` labels a run by it, so every run of one
    /// routine reads under the routine's own name rather than its copy's
    /// numbered id. Absent on every task queued any other way, and on every
    /// line written before the field existed: those keep their id as label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine: Option<String>,

    /// The planner's complexity estimate for this line's task — see
    /// [`crate::task::Task::complexity`]. Read off the task where
    /// [`Entry::plan`] is, or carried beside it onto a catch-up line, so the
    /// two on one line come from the same copy of the task. `spoolway eval
    /// --by task` draws it as `COMPLEXITY`. Absent on a line whose task set
    /// none, on every directory line, and on every line written before the
    /// field existed: those read exactly as they did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complexity: Option<u32>,

    /// The watched root — see [`crate::config::Config::watch_roots`] — a
    /// session's `cwd` sat under, when this line was banked by
    /// [`sweep`]'s directory walk rather than dispatched as a lane. `None` on
    /// every lane line, historical or fresh: this is what [`Entry::is_lane`]
    /// tests, and a line carrying it also carries no `task`, `step`,
    /// `pipeline`, `agent`, `outcome`, `run` or `pipeline_version`, since none
    /// of those describe a session spoolway never dispatched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,

    /// Set on a lane-style line for a session a person opened by hand in a
    /// task's worktree — see [`sweep_dirs`] — and on every catch-up line
    /// that continues one, never on a line for a session the dispatcher
    /// launched. Both kinds carry the same task, step and run, and
    /// [`Entry::is_lane`] is true for both, so without this nothing in the
    /// ledger tells the two apart — and [`sweep_dirs`] must: a subagent of
    /// a hand session is banked beside its parent, while a subagent of a
    /// dispatched lane is left alone, since how a lane banks its own spend is
    /// not the sweep's to change. Omitted when false, so every other line
    /// reads exactly as it did before this existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hand: bool,

    /// Set on the line a command step's run banked, and on no other: how the
    /// run ended, and the identity that keeps a result read twice from
    /// banking twice. See [`CommandRun`] and [`bank_command_run`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandRun>,

    /// Which project this lane ran in. Never written to disk — a ledger lives
    /// inside its project, so storing the answer in every line would be a
    /// thousand copies of the file's own path. Filled in at load time, and only
    /// interesting once more than one ledger is being read at once.
    #[serde(skip)]
    pub project: String,
}

#[cfg(test)]
impl Entry {
    /// A ledger line with every field at its quietest value that parses, for
    /// a test to spread with `..` and name only the fields it cares about, so
    /// a field added later breaks no test that does not read it. It is a lane
    /// line: no `dir`, no `command`, not a hand session.
    pub(crate) fn neutral() -> Entry {
        Entry {
            ts: "2026-08-04T06:14:15+00:00".into(),
            task: String::new(),
            plan: None,
            step: String::new(),
            pipeline: String::new(),
            agent: "claude".into(),
            kind: "claude".into(),
            model: "claude-opus-5".into(),
            session: "s".into(),
            round: 0,
            wall_s: 0,
            turns: 1,
            tokens: Tokens::default(),
            tier_tokens: Tokens::default(),
            cost_usd: None,
            reported_usd: None,
            ctx_peak: None,
            pipeline_version: "1.0".into(),
            outcome: None,
            blocked: false,
            run: None,
            trial: None,
            trial_group: None,
            routine: None,
            complexity: None,
            dir: None,
            hand: false,
            command: None,
            project: String::new(),
        }
    }
}

/// How a command step's run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandEnd {
    /// The wrapper wrote an exit code, which [`CommandRun::exit`] holds.
    Exited,
    /// The run outstayed the step's `timeout:` and was stopped.
    Timeout,
    /// The run vanished without an exit code and was started over.
    Interrupted,
    /// The run vanished without an exit code for the third time in a row,
    /// which blocks the task instead of starting it over.
    Killed,
}

/// What a command step's run came to, carried on a ledger line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRun {
    /// The run's identity: its key and the moment its pid file was written,
    /// so two runs of one step never share one. [`bank_command_run`] skips a
    /// result whose id is already on the ledger, because the dispatcher reads
    /// an exit code on every pass until the move it routed has landed.
    pub id: String,
    pub ended: CommandEnd,
    /// The exit code. Absent unless the run [`CommandEnd::Exited`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
}

/// What a ledger line with no `pipeline_version` key at all reads as. Kept
/// deliberately equal to [`crate::pipeline`]'s own `default_pipeline_version`
/// — a private copy of the same literal, not a shared function — so a line
/// banked before this field existed and a pipeline that has never raised its
/// own version read the same way, `1.0`.
fn default_pipeline_version() -> String {
    "1.0".to_string()
}

/// The agent name historical interactive lines carry — nothing writes one any
/// more, but the ledger is append-only, so old ones stay on disk. A lane line
/// never carries this: [`Entry::is_lane`]'s whole correctness rests on that.
pub const INTERACTIVE_AGENT: &str = "interactive";

/// The model name Claude Code writes on a message it generated locally, not
/// one a model answered: a spend-limit notice, an API error, an interrupt.
/// The turn's `usage` block is all zeroes, so counting it would both bank the
/// lane under a model nothing prices and report the conversation's size as
/// zero even when a real turn just before it was not small at all. Neither
/// [`read_transcript`] nor [`last_turn_at`] lets a turn under this name
/// overwrite the model, the token totals or the context reading they build.
const SYNTHETIC_MODEL: &str = "<synthetic>";

impl Entry {
    /// Whether this line belongs to a lane, and so is worth a row in
    /// `spoolway eval`'s lanes table, the board's eval tab and the session
    /// catch-up, each of which asks this. Three populations are excluded:
    /// historical interactive lines — nothing writes one any more, but the
    /// ledger is append-only, so old ones stay on disk — a directory line
    /// [`sweep`]'s watched-root walk banked, told apart by [`Entry::dir`]
    /// rather than by a fixed agent name the way the interactive population
    /// is, and a command step's run, told apart by [`Entry::command`]: it has
    /// no tokens and no session, so it would add a lane to every figure that
    /// counts them.
    pub fn is_lane(&self) -> bool {
        self.agent != INTERACTIVE_AGENT && self.dir.is_none() && self.command.is_none()
    }
}

/// A model's window and its per-1M-token prices, matching one glob over its
/// name.
///
/// Named after the model rather than the provider because that is what a
/// transcript reports, and what a step's `model:` names. Holds both facts
/// rather than one apiece because both are true of the model itself, not of
/// a launch profile — `agents.*.context_window` and `[pricing]` used to be
/// two places disagreeing about that.
///
/// Serialised by hand around a derived core — see the `Serialize` and
/// `Deserialize` impls below — because one key is not a field: a tier
/// sub-table carries its threshold in its own name, which no derive can
/// spell. A blank `prompt_cache_ttl` is the second reason: it reads as unset
/// but has to be written back as a blank, which no derive can do either.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(remote = "Self")]
#[serde(default, deny_unknown_fields)]
pub struct ModelPrice {
    /// What one session gets to work in, in tokens. Already final: spoolway
    /// divides it by nothing.
    ///
    /// Mostly planning: the planning skill uses it to judge whether a task is
    /// small enough for this model to finish in one sitting, and it does not
    /// truncate, chunk, or cap anything a lane does. `dispatch::prepare_boot`
    /// is the one runtime reader — a `session:` step's declared bound is a
    /// percentage of this when that profile enables a reuse ceiling. A step
    /// naming a model with no window here can still resume when the ceiling is
    /// off. Zero means unset; a hosted model's planner falls back to what it
    /// publishes.
    #[serde(skip_serializing_if = "unset_usize")]
    pub context_window: usize,
    /// USD per 1M input tokens.
    #[serde(skip_serializing_if = "unset_rate")]
    pub input: f64,
    /// USD per 1M output tokens.
    #[serde(skip_serializing_if = "unset_rate")]
    pub output: f64,
    /// USD per 1M tokens read from the prompt cache. Typically 0.1× input.
    #[serde(skip_serializing_if = "unset_rate")]
    pub cache_read: f64,
    /// USD per 1M tokens written to a five-minute cache. Typically 1.25× input.
    ///
    /// Aliased so a config written before the split keeps working: what used to
    /// be one `cache_write` rate is the five-minute one.
    #[serde(alias = "cache_write", skip_serializing_if = "unset_rate")]
    pub cache_write_5m: f64,
    /// USD per 1M tokens written to a one-hour cache. Typically 2× input.
    ///
    /// Left at zero it falls back to the five-minute rate rather than pricing
    /// an hour cache at nothing — a config that predates the split under-reports
    /// rather than silently dropping a whole class of spend.
    #[serde(skip_serializing_if = "unset_rate")]
    pub cache_write_1h: f64,

    /// How long a session's prompt cache is trusted to stay warm: a carried
    /// session whose last reply is older is refused, whether
    /// `dispatch::carried_session` or a one-shot resume would continue it,
    /// and opens fresh. Age is [`session_age`]'s. Read it through
    /// [`Self::cache_ttl_limit`].
    ///
    /// **Why this is a model's fact and not an agent kind's.** A cache belongs
    /// to whoever serves the model, and pi and codex are *harnesses*
    /// — the same binary talks to Anthropic, to OpenAI or to a llama.cpp
    /// socket on the next port, and no fact about the harness could ever have
    /// answered which. What holds a cache is the provider behind the model, so
    /// the model is where its lifetime is declared — beside the prices, which
    /// are the same kind of fact and are already matched by the same glob.
    ///
    /// `None` means nobody has said, and there is no limit: spoolway does not
    /// guess a cache lifetime for a provider it cannot ask. An explicit zero
    /// (`"0"`) is a statement that reads the same way today, which is why this
    /// is still an `Option` and not a bare duration. Renamed from
    /// `session_reuse_idle`, itself renamed from `cache_ttl`; both old
    /// spellings stay as aliases so an existing config keeps parsing.
    #[serde(
        alias = "session_reuse_idle",
        alias = "cache_ttl",
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::config::human_duration::optional"
    )]
    pub prompt_cache_ttl: Option<std::time::Duration>,

    /// The file wrote `prompt_cache_ttl = ""`: "not chosen yet", which reads
    /// as `None` but has to be written back as a blank.
    ///
    /// `spoolway sync` rewrites `config.toml` whole from the loaded config, and
    /// a `None` is skipped on write, so without this flag the next sync would
    /// delete a blank that sits on a row with other settings. A row holding
    /// nothing else is dropped on load instead, see
    /// [`ModelPrice::is_blank_lifetime_only`]. Set only by
    /// the hand-written `Deserialize` below, which takes the blank out of the
    /// table before the shared duration parser, so no other duration key ever
    /// accepts an empty string. Written only while `prompt_cache_ttl` is
    /// `None`.
    #[serde(skip)]
    pub(crate) prompt_cache_ttl_blank: bool,

    /// How many lanes may run this model at once, in place of its profile's
    /// `agents.<profile>.concurrency` when set.
    ///
    /// A profile's concurrency caps a *binary* — how many `pi` processes this
    /// machine will run at a time — but a local server's own limit is per
    /// *model*: swap `llama.cpp`'s loaded weights and the number of parallel
    /// slots changes with it, whatever a profile still says. `0` means unset,
    /// the same sentinel [`Self::context_window`] uses, so the profile's
    /// figure still answers for a model nobody has sized this way.
    #[serde(skip_serializing_if = "unset_slots")]
    pub slots: u32,

    /// The percentage of context at which a lane on this model compacts, from
    /// 1 to 100. `0` means unset and the agent keeps its own default (about
    /// 95% for claude); there is no value that turns compaction off.
    ///
    /// A fact about the model rather than the agent profile: how early a model
    /// needs compacting depends on the model, since a small local model
    /// degrades long before a large hosted one. `dispatch::prepare_boot` hands
    /// it to a claude lane as a percentage of claude's own window, and to a
    /// codex lane as that percentage of [`Self::context_window`], rounded down;
    /// see [`crate::agent::Compaction`]. Claude only ever moves compaction
    /// earlier, so a value above its default changes nothing. The range is
    /// held by `confkv`, where a person types it.
    #[serde(skip_serializing_if = "unset_compact_ctx")]
    pub compact_ctx: u32,

    /// The retired `exclusive` flag, read only so a config that still sets it
    /// parses past `deny_unknown_fields`. Nothing reads it and it is never
    /// written back; `spoolway sync` drops it from a private override.
    #[serde(rename = "exclusive", default, skip_serializing)]
    pub(crate) retired_exclusive: Option<bool>,

    /// This model runs on hardware you own rather than a metered API.
    ///
    /// It sizes nothing, caps nothing and never reaches the scheduler. Its
    /// only effects are two `spoolway doctor` notes: one for a model that sets
    /// `slots` without it, and one for a model with no `prompt_cache_ttl`,
    /// which a `local` model is spared. spoolway never infers it: a model
    /// carrying `slots` is describing the same kind of hardware, but so is a
    /// local model nobody has sized, and a mistyped hosted model name reads as
    /// unpriced the way a free local one does — so `spoolway doctor` notes a
    /// `slots` model that has not set this rather than assuming either way.
    #[serde(skip_serializing_if = "not_local")]
    pub local: bool,

    /// The rates a request is charged once its prompt passes a threshold,
    /// written as the sub-table `[models."<glob>".above_<N>k_tokens]`.
    ///
    /// One tier at most: litellm lists a second threshold for a handful of
    /// models, and [`crate::models::distill`] keeps only the lowest. Skipped
    /// by the derive because its key is not a fixed name; the hand-written
    /// impls below read and write it.
    #[serde(skip)]
    pub tier: Option<PriceTier>,
}

/// The five rates of one price, in USD per 1M tokens: a model's base rates,
/// or the rates of its higher tier.
///
/// A tier's sub-table holds exactly these keys, so it refuses any other the
/// way the base entry does. A rate left out is zero, which is unset, the same
/// as on the base entry — and [`Rates::apply`] gives both the same one-hour
/// fallback, since the base entry prices through it too.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rates {
    /// USD per 1M input tokens.
    #[serde(skip_serializing_if = "unset_rate")]
    pub input: f64,
    /// USD per 1M output tokens.
    #[serde(skip_serializing_if = "unset_rate")]
    pub output: f64,
    /// USD per 1M tokens read from the prompt cache.
    #[serde(skip_serializing_if = "unset_rate")]
    pub cache_read: f64,
    /// USD per 1M tokens written to a five-minute cache.
    #[serde(skip_serializing_if = "unset_rate")]
    pub cache_write_5m: f64,
    /// USD per 1M tokens written to a one-hour cache. Zero falls back to the
    /// five-minute rate; see [`Rates::apply`].
    #[serde(skip_serializing_if = "unset_rate")]
    pub cache_write_1h: f64,
}

impl Rates {
    /// What `tokens` cost at these rates.
    ///
    /// A one-hour rate left at zero falls back to the five-minute rate rather
    /// than pricing an hour cache at nothing — a config that predates the
    /// split, or a tier that left the rate out, under-reports rather than
    /// silently dropping a whole class of spend.
    pub(crate) fn apply(&self, tokens: &Tokens) -> f64 {
        let per = |n: u64, rate: f64| (n as f64) * rate / 1_000_000.0;
        let hourly = match self.cache_write_1h {
            0.0 => self.cache_write_5m,
            rate => rate,
        };
        per(tokens.input, self.input)
            + per(tokens.output, self.output)
            + per(tokens.cache_read, self.cache_read)
            + per(tokens.cache_write_5m, self.cache_write_5m)
            + per(tokens.cache_write_1h, hourly)
    }
}

/// A model's one higher price tier: the rates a request pays once its prompt
/// passes `above_k` thousand tokens.
///
/// Named the way litellm names it — `input_cost_per_token_above_100k_tokens`
/// becomes the sub-table `above_100k_tokens` — so the threshold lives in the
/// key, and all three price tables share one shape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PriceTier {
    /// The threshold in thousands of tokens: the `100` of `above_100k_tokens`.
    pub above_k: u64,
    pub rates: Rates,
}

impl PriceTier {
    /// The sub-table name this tier is written under.
    pub fn key(&self) -> String {
        format!("above_{}k_tokens", self.above_k)
    }

    /// The threshold a sub-table name carries, or `None` if the name does not
    /// read as `above_<N>k_tokens`.
    ///
    /// Strict, so a name that loads always writes back as itself: digits
    /// only, no leading zero, and not zero itself, since a tier above no
    /// tokens at all is the base price under another name.
    pub fn threshold_in(key: &str) -> Option<u64> {
        let digits = key.strip_prefix("above_")?.strip_suffix("k_tokens")?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if digits.starts_with('0') {
            return None;
        }
        digits.parse().ok()
    }
}

/// Every table-valued key of an entry is a tier attempt, since every field
/// [`ModelPrice`] has is a scalar. So a misspelt sub-table such as
/// `above_100K_token` is refused by its own name rather than sliding past as
/// an unknown field nobody reads, and a second tier is refused rather than
/// one of the two silently winning. What is left is handed to the derived
/// reader, which still refuses an unknown scalar.
///
/// Read through `toml::Value` because both `config.toml` and the JSON price
/// tables arrive here, and the split has to see the keys before the derive
/// does.
impl<'de> Deserialize<'de> for ModelPrice {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;

        let toml::Value::Table(mut table) = toml::Value::deserialize(deserializer)? else {
            return Err(D::Error::custom("a model entry must be a table"));
        };
        let nested: Vec<String> = table
            .iter()
            .filter(|(_, value)| value.is_table())
            .map(|(key, _)| key.clone())
            .collect();
        let mut tier: Option<PriceTier> = None;
        for key in nested {
            let Some(value) = table.remove(&key) else {
                continue;
            };
            let Some(above_k) = PriceTier::threshold_in(&key) else {
                return Err(D::Error::custom(format!(
                    "`{key}` is not a price tier: a tier is named `above_<N>k_tokens`, \
                     such as `above_100k_tokens`"
                )));
            };
            if let Some(first) = tier {
                return Err(D::Error::custom(format!(
                    "`{key}`: a model carries one price tier, and this one already has `{}`; \
                     remove one of the two sub-tables, and keep the lower threshold if both \
                     are wanted, as `models refresh` does",
                    first.key()
                )));
            }
            let rates =
                Rates::deserialize(value).map_err(|e| D::Error::custom(format!("`{key}`: {e}")))?;
            tier = Some(PriceTier { above_k, rates });
        }
        // A blank `prompt_cache_ttl` is taken out here, ahead of the shared
        // duration parser, which must keep refusing an empty string for every
        // other key. Any of the three spellings counts.
        let mut blank = false;
        for key in ["prompt_cache_ttl", "session_reuse_idle", "cache_ttl"] {
            if table
                .get(key)
                .and_then(toml::Value::as_str)
                .is_some_and(|raw| raw.trim().is_empty())
            {
                table.remove(key);
                blank = true;
            }
        }
        let mut price =
            ModelPrice::deserialize(toml::Value::Table(table)).map_err(D::Error::custom)?;
        price.tier = tier;
        price.prompt_cache_ttl_blank = blank;
        Ok(price)
    }
}

impl ModelPrice {
    /// A row that holds nothing but a blank `prompt_cache_ttl`: the reminder
    /// earlier releases wrote, and no setting of anyone's.
    pub(crate) fn is_blank_lifetime_only(&self) -> bool {
        self.prompt_cache_ttl_blank
            && self.prompt_cache_ttl.is_none()
            && crate::models::sets_only_a_lifetime(self)
    }
}

/// The derived fields, then a blank `prompt_cache_ttl` if the file wrote one,
/// then the tier under its own name. Flattened so the tier is a sibling of the
/// rates, and last so a TOML writer can put the sub-table after the entry's
/// own keys.
impl Serialize for ModelPrice {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Written {
            #[serde(flatten, with = "ModelPrice")]
            fields: ModelPrice,
            #[serde(flatten)]
            blank: BTreeMap<&'static str, &'static str>,
            #[serde(flatten)]
            tier: BTreeMap<String, Rates>,
        }
        Written {
            fields: *self,
            // The blank is a scalar, so it goes before the tier sub-table.
            blank: (self.prompt_cache_ttl_blank && self.prompt_cache_ttl.is_none())
                .then_some(("prompt_cache_ttl", ""))
                .into_iter()
                .collect(),
            tier: self
                .tier
                .iter()
                .map(|tier| (tier.key(), tier.rates))
                .collect(),
        }
        .serialize(serializer)
    }
}

/// A zero in `[models]` is *unset*, and unset is written by leaving the key
/// out. Every rate in this table is zero for a local model, and eight lines
/// saying a free model is free is noise around the two fields that carry the
/// answer — `slots` and `local`. See [`ModelPrice::probe`] for the one thing
/// this costs.
fn unset_usize(n: &usize) -> bool {
    *n == 0
}

fn unset_rate(rate: &f64) -> bool {
    *rate == 0.0
}

fn unset_slots(slots: &u32) -> bool {
    *slots == 0
}

fn unset_compact_ctx(compact_ctx: &u32) -> bool {
    *compact_ctx == 0
}

fn not_local(local: &bool) -> bool {
    !*local
}

impl ModelPrice {
    /// The age past which a carried session under this model is refused, or
    /// `None` for no limit. `lifetime` is [`crate::models::Resolved::lifetime`],
    /// `None` for a model that sets none.
    ///
    /// A model that sets no `prompt_cache_ttl`, hosted or `local`, has no
    /// limit: spoolway does not guess one. An explicit `"0"` reads the same
    /// way.
    pub fn cache_ttl_limit(lifetime: Option<std::time::Duration>) -> Option<std::time::Duration> {
        lifetime.filter(|limit| !limit.is_zero())
    }

    /// A value with every field present when serialised — nothing zero,
    /// nothing `None`.
    ///
    /// `ModelPrice::default()` used to serve as the shape of this table: every
    /// field was written, so a rendered default named them all. It does not
    /// any more, because a default is all zeros and a zero is now omitted, so
    /// a rendered default is an empty table. Anything that needs the field
    /// *names* rather than a model's actual values asks for this instead —
    /// `confkv` uses it to tell a real field from a typo, and to know what
    /// type a field it is about to create should hold. The values are
    /// deliberately meaningless; only the keys and their types are read.
    pub fn probe() -> Self {
        Self {
            context_window: 1,
            input: 1.0,
            output: 1.0,
            cache_read: 1.0,
            cache_write_5m: 1.0,
            cache_write_1h: 1.0,
            prompt_cache_ttl: Some(std::time::Duration::from_secs(1)),
            prompt_cache_ttl_blank: false,
            slots: 1,
            compact_ctx: 1,
            retired_exclusive: None,
            local: true,
            tier: Some(PriceTier {
                above_k: 1,
                rates: Rates {
                    input: 1.0,
                    output: 1.0,
                    cache_read: 1.0,
                    cache_write_5m: 1.0,
                    cache_write_1h: 1.0,
                },
            }),
        }
    }

    /// The base rates, in the shape a tier's rates take.
    pub fn rates(&self) -> Rates {
        Rates {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write_5m: self.cache_write_5m,
            cache_write_1h: self.cache_write_1h,
        }
    }

    /// What one request cost: all of it at the tier's rates when its prompt
    /// passed the tier's threshold, at the base rates otherwise.
    ///
    /// The prompt is `input + cache_read + cache_write`, the same reading
    /// [`last_turn`] takes of a request's size. A prompt of exactly the
    /// threshold has not passed it, and the output is charged at the tier's
    /// rate too, because providers bill the whole request at the higher price.
    pub(crate) fn apply_turn(&self, tokens: &Tokens) -> f64 {
        match self.tier_reached(tokens) {
            Some(tier) => tier.rates.apply(tokens),
            None => self.apply(tokens),
        }
    }

    /// The tier one request's prompt passed, if this model has one and the
    /// prompt went over its threshold.
    pub(crate) fn tier_reached(&self, tokens: &Tokens) -> Option<PriceTier> {
        let prompt = tokens.input + tokens.cache_read + tokens.cache_write();
        self.tier.filter(|tier| prompt > tier.above_k * 1000)
    }

    /// What `tokens` cost at the base rates.
    fn apply(&self, tokens: &Tokens) -> f64 {
        self.rates().apply(tokens)
    }
}

/// Price `tokens` for `model`, or `None` if it resolves to nothing.
///
/// Resolves this project's own `[models]` table first, by glob, then falls
/// back to `crate::models`' refreshed and vendored tables by exact name — see
/// [`crate::models::resolve`], which this defers to. Returning `None` rather
/// than zero is deliberate: a model in none has an unknown cost, not a free
/// one, and `spoolway eval` says which models those are instead of quietly
/// under-reporting a total.
///
/// Prices a summed token count at the base rates, which no banking path does
/// any more: [`read_transcript`] prices each turn alone. Kept for the tests
/// that compare against the summed figure.
#[cfg(test)]
pub fn price(prices: &BTreeMap<String, ModelPrice>, model: &str, tokens: &Tokens) -> Option<f64> {
    crate::models::resolve(prices, model)
        .price
        .map(|entry| entry.apply(tokens))
}

/// Every pattern matching `model`, most literal first, where how literal a
/// pattern is counts its characters that are not `*`. `claude-opus-5` comes
/// before `claude-*` for an exact model. Equal counts keep the later key
/// first, as the single best match always did.
///
/// Keys rather than prices, since `crate::models::matching_rows` needs to say
/// *which* rows a name reaches, not only what they are worth.
pub(crate) fn matching_keys<'a>(
    prices: &'a BTreeMap<String, ModelPrice>,
    model: &str,
) -> Vec<&'a str> {
    let literal = |pattern: &str| pattern.chars().filter(|c| *c != '*').count();
    let mut keys: Vec<&str> = prices
        .keys()
        .map(String::as_str)
        .filter(|pattern| glob_match(pattern, model))
        .collect();
    // Stable, and reversed first so the later of two equal keys leads.
    keys.reverse();
    keys.sort_by_key(|pattern| std::cmp::Reverse(literal(pattern)));
    keys
}

/// `*` matches any run of characters; everything else is literal. Enough for
/// model names, and small enough to read. Crate-visible because the known
/// context windows in `config` match model names the same way prices do.
pub(crate) fn glob_match(pattern: &str, value: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    // No `*` at all: the literal had to be the whole thing.
    let [first, middle @ .., last] = parts.as_slice() else {
        return pattern == value;
    };
    // The first and last literals are pinned to the two ends of the name. The
    // last one cannot be searched for from the left: `*-5` against
    // `claude-sonnet-5-5` would stop at the first `-5` and leave `-5` unmatched.
    let Some(inner) = value
        .strip_prefix(first)
        .and_then(|rest| rest.strip_suffix(last))
    else {
        return false;
    };
    // The literals between two `*` can take their earliest occurrence: that
    // leaves the most room for the ones after them.
    let mut rest = inner;
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}

/// How the transcript for a session spoolway pinned is found again.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FileShape {
    /// `<id>.jsonl`.
    Exact,
    /// `<something>_<id>.jsonl` — a timestamp prefix spoolway does not predict.
    AfterUnderscore,
    /// The id is not in the filename at all, because it is not the agent's:
    /// this kind mints its own and refuses any other. What carries spoolway's
    /// id is the *directory*, a home of this session's own — so the transcript
    /// is whichever one is in it, whatever the agent chose to call it.
    ///
    /// Only for a kind whose row also sets [`crate::agent::Accounting::home_env`],
    /// since the home has to actually be handed to the binary for any of this
    /// to be true.
    ///
    /// **Two homes, and the id says which.** All of the above is a *lane's*
    /// session, whose home spoolway made before starting it. An interactive
    /// session has no such home: it was already running when spoolway was
    /// invoked inside it, and it wrote its transcript into the agent's own
    /// home — see [`crate::agent::own_home`]. So the lookup asks first whether
    /// spoolway ever made a home under this id. If it did, the id is one
    /// spoolway minted and the transcript is whatever is inside. If it did
    /// not, the id is the agent's own, arriving from
    /// [`crate::agent::Accounting::session_env`], and the search moves to the
    /// agent's home — where the tree holds every session it ever wrote, so the
    /// id has to be matched in the filename after all.
    OwnHome {
        /// Where under that home the agent puts transcripts, and *only*
        /// transcripts.
        ///
        /// Not a formality. An agent's home is its own scratch space, and codex
        /// keeps unrelated `.jsonl` under `.tmp/plugins` — a plugin fixture
        /// that, taken as the newest file in the tree, would be read back as
        /// the lane's transcript and yield a silent zero. So the walk is rooted
        /// at the one subtree that holds the real thing rather than at the home.
        under: &'static str,
    },
}

/// Where a session's records live, and how they are enumerated.
///
/// Separate from [`Format`], which says how one record *reads*, because the two
/// vary independently. An earlier row proved it: a per-turn record as
/// parseable as anybody's, whose only unusual property was that it lived as a
/// row in a database rather than a line in a file — a fact about the
/// *container*, which is what this enum exists to isolate from the shape of
/// the record itself.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Store {
    /// One JSONL transcript per session, found by [`FileShape`] and read a
    /// line at a time.
    Transcript(FileShape),
}

/// The shape of one assistant record in a transcript.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// `{"message":{"role":"assistant","usage":{"input":..,"cacheRead":..}}}`,
    /// with the agent's own cost already computed.
    Pi,
    /// `{"type":"assistant","message":{"usage":{"input_tokens":..}}}` — the
    /// Anthropic API's own usage shape, as Claude Code records it. Named for
    /// the shape rather than the CLI, since it is the API's, not Claude Code's.
    AnthropicApi,
    /// `{"type":"event_msg","payload":{"type":"token_count","info":{
    /// "last_token_usage":{..},"total_token_usage":{..}}}}` — codex's rollout,
    /// which reports each turn twice over: once on its own and once as the
    /// conversation's running total.
    Codex,
}

/// The one record a kind's transcript writes when a person aborts the turn in
/// progress by pressing Escape — captured verbatim off a real transcript for
/// each kind that has an established one. Read by [`last_turn_aborted`],
/// which only ever asks about the transcript's *last* record: an abort
/// buried earlier in a resumed session already has a real turn written over
/// it, and that is what answers the question now, not the interrupt.
///
/// Three different shapes, so this is a matcher per kind rather than one
/// shared string — see [`crate::agent::Adapter::abort_marker`], the row this
/// names, and the plan this task comes from,
/// `hand-interrupt-parks-the-lane`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AbortMarker {
    /// claude: a `user` record whose text is exactly
    /// `[Request interrupted by user]` —
    /// `{"type":"user","message":{"role":"user","content":
    /// [{"type":"text","text":"[Request interrupted by user]"}]}}`. Matched
    /// whether `content` arrives as that single-block array or as the plain
    /// string an ordinary user turn in the same transcript writes it as.
    ClaudeInterrupted,
    /// codex: a `user` item whose `input_text` opens with `<turn_aborted>` —
    /// `{"role":"user","content":[{"type":"input_text","text":
    /// "<turn_aborted>\nThe user interrupted the previous turn on
    /// purpose…"}]}`, wrapped the way every codex rollout record is, under a
    /// `response_item`'s `payload`. Matched by prefix rather than the whole
    /// text, since the rest of the message is codex's own wording about what
    /// it tore down and not part of the marker.
    CodexTurnAborted,
    /// pi: an `assistant` record carrying `"stopReason":"aborted"` —
    /// `{"type":"message","message":{"role":"assistant","content":[],
    /// "stopReason":"aborted","errorMessage":"Operation aborted"}}` — a
    /// field, not a string to search for.
    PiAborted,
}

impl AbortMarker {
    /// Whether one transcript record is this kind's abort marker.
    fn matches(self, value: &serde_json::Value) -> bool {
        match self {
            AbortMarker::ClaudeInterrupted => {
                if value.get("type").and_then(|t| t.as_str()) != Some("user") {
                    return false;
                }
                match value.get("message").and_then(|m| m.get("content")) {
                    Some(serde_json::Value::String(text)) => {
                        text == "[Request interrupted by user]"
                    }
                    Some(serde_json::Value::Array(blocks)) => {
                        blocks.len() == 1
                            && blocks[0].get("text").and_then(|t| t.as_str())
                                == Some("[Request interrupted by user]")
                    }
                    _ => false,
                }
            }
            AbortMarker::CodexTurnAborted => {
                // Every codex rollout record but the earliest is wrapped in a
                // `payload`; matching the bare shape too costs nothing and
                // keeps this from drifting apart from a fixture written
                // without the wrapper.
                let item = value.get("payload").unwrap_or(value);
                if item.get("role").and_then(|r| r.as_str()) != Some("user") {
                    return false;
                }
                item.get("content")
                    .and_then(|c| c.as_array())
                    .and_then(|blocks| blocks.first())
                    .and_then(|block| block.get("text"))
                    .and_then(|t| t.as_str())
                    .is_some_and(|text| text.starts_with("<turn_aborted>"))
            }
            AbortMarker::PiAborted => {
                let Some(message) = value.get("message") else {
                    return false;
                };
                message.get("role").and_then(|r| r.as_str()) == Some("assistant")
                    && message.get("stopReason").and_then(|s| s.as_str()) == Some("aborted")
            }
        }
    }
}

impl FileShape {
    /// How this shape reads in a report — `spoolway agent verify` prints the
    /// accounting row back at whoever is checking it.
    pub fn label(&self) -> String {
        match self {
            FileShape::Exact => "<id>.jsonl".to_string(),
            FileShape::AfterUnderscore => "<prefix>_<id>.jsonl".to_string(),
            FileShape::OwnHome { under } => format!("<id>/{under}/**/*.jsonl"),
        }
    }
}

impl Store {
    /// How this store reads in a report — `spoolway agent verify` prints the
    /// accounting row back at whoever is checking it.
    pub fn label(&self) -> String {
        match self {
            Store::Transcript(file) => file.label(),
        }
    }
}

impl Format {
    pub fn label(&self) -> &'static str {
        match self {
            Format::Pi => "Pi",
            Format::AnthropicApi => "AnthropicApi",
            Format::Codex => "Codex",
        }
    }
}

/// How this kind's spend is read back, if it can be.
///
/// There is no table here any more. A kind is one row — [`crate::agent::
/// Adapter`] — spanning how it launches and how it is accounted for, and this
/// resolves the second half through the first. `None` means the kind carries
/// no accounting row: either spoolway does not know it at all, or it is a
/// known kind that ships deliberately unmetered. Every reading below returns
/// nothing in that case, which is the same answer they already give for a lane
/// whose transcript cannot be found, and every caller already handles it.
pub fn kind(name: &str) -> Option<&'static crate::agent::Accounting> {
    crate::agent::adapter(name)?.accounting.as_ref()
}

/// The interactive agent sessions this spoolway process is running inside.
///
/// Each is an agent kind and that session's own id. This is how planning and
/// queueing — work no dispatcher started — can still be attributed: the session
/// that ran `spoolway plan close` is the session that did the planning.
///
/// **All of them, not the first.** Agents launch agents: a codex session
/// started from inside a claude one inherits `$CLAUDE_CODE_SESSION_ID` and
/// exports `$CODEX_THREAD_ID` over the top of it, so a spoolway command run
/// down there really is inside both, and both really did spend. Returning one
/// would mean the outer session — first in the table, and the one *not* doing
/// the work — silently swallowed the enrolment of the inner. Banking is a
/// per-session delta, so enrolling both counts each once and neither twice.
///
/// Nothing calls this now that the interactive banking path is gone — its one
/// caller, the enrolment this used to feed, is removed. Kept public and
/// tested rather than removed: [`crate::agent::Accounting::session_env`], the
/// field this reads, is a fact about the agent that outlives any one caller
/// of it, and this is the one place that reads it back off the environment.
#[allow(dead_code)]
pub fn ambient_sessions() -> Vec<(&'static str, String)> {
    crate::agent::ADAPTERS
        .iter()
        .filter_map(|adapter| {
            let var = adapter.accounting.as_ref()?.session_env?;
            let value = std::env::var(var).ok()?;
            let value = value.trim();
            // An exported-but-empty variable means no session, not a session
            // named the empty string.
            (!value.is_empty()).then(|| (adapter.kind, value.to_string()))
        })
        .collect()
}

/// What one transcript added up to.
#[derive(Default)]
pub struct Harvest {
    pub model: String,
    pub tokens: Tokens,
    /// The part of `tokens` that came from turns over their model's price
    /// threshold — see [`Entry::tier_tokens`].
    pub tier_tokens: Tokens,
    pub turns: u32,
    /// The sum of every turn's cost: the agent's own figure for a turn that
    /// reports one, trusted over the price map because a local lane's honest
    /// zero is a fact spoolway should not have to be told, and the price
    /// map's rate for the tier that turn's prompt reached for a turn that does
    /// not. `None` when any turn has neither, since a partial sum would read as
    /// a complete one.
    ///
    /// For a claude session a settled harvest folds Claude Code's reported
    /// total in, so every reader of it banks and compares the same figure; the
    /// raw reading [`read_transcript`] returns is the priced sum alone. The
    /// reported total includes the session's subagents, so how it is folded in
    /// depends on the reading. A lane harvest is the larger of the priced root
    /// plus subagents and [`Harvest::reported_usd`] (see [`with_subagents`]).
    /// A root-only harvest is the larger of the priced root and
    /// [`Harvest::reported_usd`] less what the subagents price to (see
    /// [`settle_root`]), so it can sit below [`Harvest::reported_usd`].
    pub cost_usd: Option<f64>,
    /// Claude Code's own running total for the session, from the `cost-state`
    /// records it appends to the root transcript: the last record of each
    /// process run, summed. The total restarts at zero with the Claude process,
    /// so a record lower than the one before it opens a new run. It covers
    /// spend no assistant turn carries — the auto-mode classifier, web-search
    /// and web-fetch side calls, the title call — and the session's subagents.
    /// Kept as Claude Code said it: it is what [`Entry::reported_usd`] banks,
    /// and only [`Harvest::cost_usd`] is adjusted for the subagents' own
    /// transcripts. `None` for any kind but claude, and for a claude
    /// transcript with no such record.
    pub reported_usd: Option<f64>,
    /// [`Harvest::reported_usd`] split by model, summed over runs the same
    /// way, with the `[1m]` context-window suffix Claude Code puts on a model
    /// name stripped so a model is one key however it was run. Not netted of
    /// subagent spend: it is what Claude Code said, per model. Nothing reads it
    /// in production yet — the ledger banks only the total — but the split is
    /// kept because the record gives it for free and a model's name is the one
    /// thing in it that needs normalising.
    #[allow(dead_code)]
    pub reported_models: BTreeMap<String, f64>,
    /// The largest single-turn context reading seen anywhere in the
    /// transcript — the same figure [`last_turn`] takes of the *last* turn,
    /// maximised over every deduped turn instead. A compaction drops the last
    /// turn's own reading back down, so this is how a lane that ran close to
    /// its window and then compacted is still told apart from one that never
    /// got close.
    pub ctx_peak: u64,
}

/// Read the transcript an agent wrote for `session`, if it can be found.
///
/// Absence is not an error. A lane may have failed before its first turn, or
/// the project's `args` may not pass `{session_id}` through at all — neither is
/// worth failing a dispatch pass over, and both simply produce no ledger line.
///
/// `own_subagents` says whether the session's subagents are part of this
/// reading; see [`LedgerTotals::lane_owns_subagents`] for who decides.
pub fn harvest(
    kind: &str,
    session: &str,
    prices: &BTreeMap<String, ModelPrice>,
    own_subagents: bool,
) -> Option<Harvest> {
    let path = session_file(kind, session)?;
    if own_subagents {
        harvest_lane_file(kind, session, &path, prices)
    } else {
        harvest_file(kind, &path, prices)
    }
}

/// The last assistant turn a transcript records, in whichever of the two
/// shapes this agent writes. See [`last_turn`], the public form built on it.
///
/// One line is parsed at a time and dropped rather than collected into a
/// `Vec<serde_json::Value>` — a 50MB transcript on a board tick is heavy
/// enough without also holding every record of it in memory at once (review
/// finding 48). Only the lines added since the previous read of the same file
/// are parsed: the reading so far is kept in [`TAIL_READS`], and a file that
/// shrank or was replaced is read again from its start.
fn last_turn_at(kind_name: &str, path: &Path) -> Option<Turn> {
    read_tail(kind_name, path)?.last
}

/// [`last_turn_at`]'s read, kept whole: the last turn and the usage limit the
/// transcript ends in, if it does. One read answers both, so asking for the
/// limit costs no second pass over a long transcript.
fn read_tail(kind_name: &str, path: &Path) -> Option<TailRead> {
    // The guard `records_at` used to apply: an unresolvable kind reads as
    // "nothing yet" rather than as a transcript at `path`.
    kind(kind_name)?;
    let meta = std::fs::metadata(path).ok()?;
    let identity = FileIdentity::from_metadata(&meta);
    let key = (kind_name.to_string(), path.to_path_buf());
    let mut state = TAIL_READS
        .lock()
        .ok()
        .and_then(|reads| reads.get(&key).cloned())
        .filter(|state| state.identity.continues_as(&identity))
        .unwrap_or_default();
    if state.offset == identity.len && state.identity == identity {
        return Some(state);
    }

    let (text, whole) = new_whole_lines(path, state.offset, None)?;
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        // A usage limit, which Claude Code writes as a record of its own with
        // no `usage` block, so `read_turn` below never sees it.
        if let Some(limit) = limit_in(&value) {
            state.limit = Some(limit);
            continue;
        }
        // The same two-line dance `read_transcript` does: on a kind that names
        // its model beside the turn rather than on it, the turn alone does not
        // know what ran it.
        if let Some(model) = turn_model(kind_name, &value) {
            state.announced = model;
            continue;
        }
        if let Some(mut turn) = read_turn(kind_name, &value) {
            if turn.model.is_empty() {
                turn.model.clone_from(&state.announced);
            }
            // A synthetic turn is not an answer — see [`SYNTHETIC_MODEL`] — so
            // it must not become "the last turn" a caller sizes the
            // conversation by.
            if turn.model == SYNTHETIC_MODEL {
                continue;
            }
            state.last = Some(turn);
            // The model spoke after the limit, so the limit is over.
            state.limit = None;
        }
    }
    state.offset += whole;
    state.identity = identity;
    if let Ok(mut reads) = TAIL_READS.lock() {
        if reads.len() >= MAX_REMEMBERED {
            reads.clear();
        }
        reads.insert(key, state.clone());
    }
    Some(state)
}

/// A usage limit or rate limit the transcript ends in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    /// The limit's own name for the window it counts over, such as
    /// `five_hour`. `unknown` for an error that carries none.
    pub window: String,
    /// What the harness said went wrong, such as `usage_limit_reached`.
    pub error: String,
    /// When the window opens again, in Unix seconds, if the reply says.
    pub resets_at: Option<i64>,
}

/// The limit one transcript record reports, if it is one: Claude Code marks
/// the reply it writes for a limit with a top-level `apiError`, and puts the
/// window and reset time in `apiErrorParams`. Its server errors and
/// authentication failures are marked `error` instead, so they are not read.
fn limit_in(value: &serde_json::Value) -> Option<Limit> {
    let error = value.get("apiError")?;
    let info = value
        .get("apiErrorParams")
        .and_then(|params| params.get("rate_limit_info"));
    Some(Limit {
        window: info
            .and_then(|info| info.get("rateLimitType"))
            .and_then(|window| window.as_str())
            .unwrap_or("unknown")
            .to_string(),
        error: error.as_str().unwrap_or("api_error").to_string(),
        resets_at: info
            .and_then(|info| info.get("resetsAt"))
            .and_then(|at| at.as_i64()),
    })
}

/// Declares a process-wide memo: a `Mutex` around a map, read as
/// `NAME.lock()`.
///
/// Under test every thread gets a map of its own behind the same `lock()`.
/// The tests assert on what these memos hold, and a memo shared by the whole
/// test process would let one test's reads fill or clear what another is
/// looking at.
macro_rules! process_memo {
    ($(#[$doc:meta])* $name:ident, $map:ty) => {
        $(#[$doc])*
        #[cfg(not(test))]
        static $name: Mutex<$map> = Mutex::new(BTreeMap::new());
        $(#[$doc])*
        #[cfg(test)]
        static $name: PerThreadMemo<$map> = PerThreadMemo::new();
    };
}

/// [`process_memo!`]'s stand-in under test: one leaked map per thread, so a
/// guard can borrow `'static` like the real memo's does.
#[cfg(test)]
struct PerThreadMemo<M: 'static>(Mutex<Vec<(std::thread::ThreadId, &'static Mutex<M>)>>);

#[cfg(test)]
impl<M: Default + 'static> PerThreadMemo<M> {
    const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    fn lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'static, M>> {
        let me = std::thread::current().id();
        let mut threads = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mine = match threads.iter().find(|(id, _)| *id == me) {
            Some((_, memo)) => *memo,
            None => {
                let memo: &'static Mutex<M> = Box::leak(Box::new(Mutex::new(M::default())));
                threads.push((me, memo));
                memo
            }
        };
        drop(threads);
        mine.lock()
    }
}

/// The whole lines of `path` from byte `offset` on, and how many bytes they
/// took.
///
/// Only whole lines are returned. A line the agent is still writing has no
/// newline yet, and parsing its half would drop the turn for good once the
/// offset moved past it; the caller advances by the returned length, which
/// ends at the last newline, so the next read starts that line over.
///
/// `open` is a handle the caller already holds on `path`, read from instead
/// of opening the file again — see [`open_once`].
fn new_whole_lines(
    path: &Path,
    offset: u64,
    open: Option<&mut std::fs::File>,
) -> Option<(String, u64)> {
    let mut opened;
    let file = match open {
        Some(file) => file,
        None => {
            note_transcript_open();
            opened = std::fs::File::open(path).ok()?;
            &mut opened
        }
    };
    std::io::Seek::seek(file, std::io::SeekFrom::Start(offset)).ok()?;
    let mut raw = Vec::new();
    std::io::Read::read_to_end(file, &mut raw).ok()?;
    let whole = raw
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |i| i + 1);
    Some((
        String::from_utf8_lossy(&raw[..whole]).into_owned(),
        whole as u64,
    ))
}

/// What [`last_turn_at`] knows about a transcript after reading it: how far it
/// got and what it had found by then.
#[derive(Clone, Default)]
struct TailRead {
    identity: FileIdentity,
    /// The byte after the last whole line already parsed.
    offset: u64,
    last: Option<Turn>,
    /// The model a kind announced beside its turns, carried across reads.
    announced: String,
    /// The limit the last record that carried one reported, until a turn the
    /// model wrote comes after it.
    limit: Option<Limit>,
}

process_memo!(
/// The reading of each transcript so far, by agent kind and path.
    TAIL_READS, BTreeMap<(String, PathBuf), TailRead>);

/// What a file looked like when it was last read — the one identity
/// [`crate::watch`] also keeps for the screen's idle ticks.
type FileIdentity = crate::watch::Identity;

impl FileIdentity {
    /// Whether a file now looking like `now` is this one with lines appended,
    /// or not touched at all.
    ///
    /// A compacted or restarted session rewrites its transcript: the file is
    /// shorter, or a new inode, or older than what was read. A saved offset
    /// would then point past the end or into the middle of a line, so none of
    /// those counts as a continuation. Neither does a file of the same length
    /// with a newer modified time, which is a rewrite that happened to land on
    /// the same size.
    fn continues_as(&self, now: &Self) -> bool {
        if self == now {
            return true;
        }
        self.inode == now.inode
            && self.len < now.len
            && match (self.modified, now.modified) {
                (Some(before), Some(after)) => before <= after,
                _ => true,
            }
    }
}

/// What a conversation still in flight looks like from outside it.
///
/// Every figure the board puts on a running row, from one read and one scan —
/// see [`live_of`], which is where the three being one pass is the point.
pub struct Live {
    /// What resuming would resend: the last turn's input, cache read and cache
    /// write. See [`last_turn`] for why a sum over the transcript is the wrong
    /// answer to "how big is this conversation".
    pub context: u64,
    /// Everything the conversation has spent so far, each request banked once.
    /// The same reading [`harvest`] takes of a settled lane, off a transcript
    /// still being written — so a caller can price the step in flight with the
    /// arithmetic that will price it when it settles, and the two agree.
    pub harvest: Harvest,
}

/// [`last_turn`]'s size reading plus the whole conversation's spend, from a
/// transcript already located.
///
/// One pass, because the caller is the board: it asks about every live lane,
/// on a timer, and a transcript is the largest file in a run. Requests are
/// banked once by id for the reason [`read_transcript`] does it — Claude Code
/// writes an assistant line per content block and repeats that request's usage
/// verbatim on each, so counting every line roughly doubles the output.
///
/// `session` names the conversation so its subagents' transcripts can be added
/// to the harvest, as [`harvest`] adds them when the lane settles. The board
/// subtracts the ledger's banked lines from this reading, and those lines
/// include the subagents' spend, so leaving them out would read as zero until
/// the root alone passed what was banked. `own_subagents` is
/// [`LedgerTotals::lane_owns_subagents`]'s answer. `context` stays the root's.
pub fn live_of(
    kind: &str,
    session: &str,
    own_subagents: bool,
    path: &Path,
    prices: &BTreeMap<String, ModelPrice>,
) -> Option<Live> {
    let transcript = read_transcript(kind, path, prices);
    let total = transcript.total?;
    // Settled like the harvest the ledger line is diffed against, or the board
    // would read zero spend until the priced turns alone passed what a
    // reported total had already banked.
    Some(Live {
        context: transcript.context,
        harvest: if own_subagents {
            with_subagents(total, kind, session, path, prices)
        } else {
            settle_root(kind, path, prices, total)
        },
    })
}

/// The size of `session`'s last turn, off a single file read and a single
/// scan.
///
/// The input, cache-read and cache-write of the last assistant turn — what a
/// provider already held in context to answer it, and so what resuming would
/// send again. Deliberately not [`Harvest::tokens`], which sums every turn: a
/// sum only grows, so it answers what a session cost rather than how big it
/// has become. The last turn's own usage is the one number a provider ever
/// reports that means "this is the conversation's size", because each
/// request restates the whole conversation as its input.
///
/// Consulted by `dispatch::carried_session`, which checks this against an
/// enabled `agents.<profile>.session_reuse_ctx` and the session's own age against
/// `models.<glob>.prompt_cache_ttl` — the second reading is
/// [`session_age`]'s, not this function's, since it is a fact about when the
/// model last answered rather than about the size of any one turn.
pub fn last_turn(kind: &str, session: &str) -> Option<u64> {
    let path = session_file(kind, session)?;
    let turn = last_turn_at(kind, &path)?;
    Some(turn.tokens.input + turn.tokens.cache_read + turn.tokens.cache_write())
}

/// When the model last wrote a turn in `session`, in Unix seconds, and the
/// usage limit the transcript ends in, from one read of it.
///
/// The time is the timestamp on the last assistant record that is not a
/// harness's own reply. It tells a lane that answered a reminder from one the
/// harness answered on its behalf. A usage limit or an API error is written
/// as a [`SYNTHETIC_MODEL`] turn half a second after the message that
/// provoked it, and an interrupt as one when a person presses Escape. Each
/// moves the transcript's modified time exactly as a real answer would. It is
/// `None` when the transcript cannot be found or no turn carries a timestamp.
///
/// The limit is `None` once the model has written a turn after it.
pub fn last_model_turn_and_limit(kind: &str, session: &str) -> (Option<i64>, Option<Limit>) {
    let Some(tail) = session_file(kind, session).and_then(|path| read_tail(kind, &path)) else {
        return (None, None);
    };
    (
        tail.last.and_then(|turn| turn.at).map(|at| at.as_second()),
        tail.limit,
    )
}

/// Whether this agent kind writes harness replies into its transcript as
/// [`SYNTHETIC_MODEL`] turns, so that a changed transcript is not by itself
/// proof the model spoke. Only Claude Code does; codex and pi write none, and
/// for them [`last_written`] stays the answer to "did the lane write".
pub fn writes_synthetic_turns(kind: &str) -> bool {
    self::kind(kind).is_some_and(|accounting| accounting.format == Format::AnthropicApi)
}

/// Which clock a session's age was read off. See [`session_age`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgeReading {
    /// The timestamp on the transcript's last line that carries model usage.
    LastReply,
    /// The file's modified time, for a transcript with no such timestamp.
    Modified,
}

/// How long ago `session` last had a reply from the model, and which clock
/// said so.
///
/// A provider's prompt cache is refreshed only by a request to the model.
/// Claude Code also appends lines that send nothing — `queue-operation`,
/// `cost-state`, `last-prompt` — and each moves the file's modified time, so
/// a transcript whose last reply was 34 hours ago can have been "touched"
/// seconds ago. The age therefore comes from the last usage-bearing line's
/// own timestamp, read as UTC, and falls back to the modified time only for a
/// transcript that has none, which is the reading this replaced.
///
/// `None` when the transcript cannot be found or neither clock can be read.
/// A timestamp ahead of this machine's clock reads as zero age rather than
/// as an error. A timestamp behind it reads as older, as it is.
pub fn session_age(kind: &str, session: &str) -> Option<(std::time::Duration, AgeReading)> {
    session_age_at(kind, &session_file(kind, session)?)
}

fn session_age_at(kind: &str, path: &Path) -> Option<(std::time::Duration, AgeReading)> {
    let now = std::time::SystemTime::now();
    // jiff 1.0 made the Timestamp to SystemTime conversion fallible. A stamp
    // too far out to represent is no usable reading, so it falls through to
    // the modified time like a transcript with no timestamp.
    let last_reply = last_turn_at(kind, path)
        .and_then(|turn| turn.at)
        .and_then(|at| std::time::SystemTime::try_from(at).ok());
    if let Some(at) = last_reply {
        let age = now.duration_since(at).unwrap_or_default();
        return Some((age, AgeReading::LastReply));
    }
    let age = now.duration_since(touched_at(path)?).unwrap_or_default();
    Some((age, AgeReading::Modified))
}

/// Whether `session`'s transcript, for a lane of this `kind`, ends in a turn
/// a person aborted with Escape.
///
/// The one difference herdr's own status vocabulary cannot see: idle,
/// working, blocked, done and unknown answer exactly the same whether a turn
/// finished on its own or a keystroke cut it off — see
/// [`crate::agent::Adapter::abort_marker`], which this reads.
///
/// "No", never an error, for every reason this cannot be answered: a kind
/// with no established marker, a session whose transcript cannot be found,
/// and an empty transcript.
///
/// Nothing calls this yet — the dispatcher still settles a person's Escape
/// exactly like a finished turn, and wiring that up is the next task's. Kept
/// public and tested rather than removed: this is the whole point of
/// landing it ahead of the caller.
#[allow(dead_code)]
pub fn last_turn_aborted(kind: &str, session: &str) -> bool {
    let Some(home) = home_dir() else {
        return false;
    };
    last_turn_aborted_in(&home, kind, session)
}

/// The same reading, against an explicit home — see [`session_file_in`],
/// which this is tested the same way as.
fn last_turn_aborted_in(home: &Path, kind: &str, session: &str) -> bool {
    let Some(marker) = crate::agent::adapter(kind).and_then(|a| a.abort_marker) else {
        return false;
    };
    let Some(path) = session_file_in(home, kind, session) else {
        return false;
    };
    last_record(kind, &path).is_some_and(|record| marker.matches(&record))
}

/// The transcript's last parseable record, from a bounded read of the file's
/// tail rather than a parse of the whole thing.
///
/// `last_turn_aborted_in` asks only about the final record, yet used to parse
/// every line of a transcript that can run to tens of megabytes, on every
/// dispatch pass (review finding 48). One record is never near the tail's
/// size, so 64 KiB is enough; a transcript whose last 64 KiB holds no
/// parseable line answers `None`, which reads as "not aborted" the same way an
/// unreadable transcript already does.
fn last_record(kind_name: &str, path: &Path) -> Option<serde_json::Value> {
    use std::io::{Read, Seek, SeekFrom};
    // The guard `records_at` applied: an unresolvable kind is "nothing yet".
    kind(kind_name)?;
    let mut file = std::fs::File::open(path).ok()?;
    let end = file.seek(SeekFrom::End(0)).ok()?;
    let start = end.saturating_sub(64 * 1024);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut raw = Vec::new();
    file.read_to_end(&mut raw).ok()?;
    // A tail that began mid-line is discarded up to and including its first
    // newline: that line is unparseable anyway, and a tail that begins
    // mid-*character* — an em dash straddling the boundary — would have had
    // `read_to_string` refuse the whole buffer over its first byte, reading
    // as "no record" and so "not aborted" for a lane a person interrupted.
    // A tail that is the whole file starts on a line and keeps it all. The
    // last parseable line of what is left is the record wanted.
    let skip = match start {
        0 => 0,
        _ => raw
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(raw.len(), |at| at + 1),
    };
    String::from_utf8_lossy(&raw[skip..])
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str(line).ok())
}

/// When `session`'s transcript was last written to, in epoch seconds.
///
/// The one honest reading of "has this agent said anything lately". A turn
/// appends — the model's message, each tool call, each tool result — and a
/// session wedged inside one long tool call appends nothing. That is the
/// question the dispatcher's reminder loop is asking, and the transcript is
/// where it can be asked without looking at a screen: see
/// `dispatch::note_progress`.
///
/// `None` for a lane with no transcript yet, or none that can be found — an
/// agent still starting up, a project whose `args` drop `{session_id}`. Absence
/// is not silence and not progress; it is the caller's to decide what to do
/// with, and the dispatcher measures from the launch instead.
///
/// The mtime rather than the last record's own timestamp: only one of the two
/// is a fact about *this machine's* clock, and a stalled clock comparison
/// against a provider's timestamps is a watchdog that fires on a timezone.
pub fn last_written(kind: &str, session: &str) -> Option<i64> {
    let modified = touched_at(&session_file(kind, session)?)?;
    Some(jiff::Timestamp::try_from(modified).ok()?.as_second())
}

/// When this session's store last moved.
///
/// A plain file mtime — every remaining [`Store`] is one file, read a line at
/// a time or as a whole stream, so there is no sidecar to fold in the way a
/// database in WAL mode would need.
///
/// Public because the board asks the same question before paying to re-read —
/// see `status::live_session`, which must gate on the same reading or it would
/// cache a turn's first answer for the whole of that turn.
pub fn touched_at(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

fn harvest_file(kind: &str, path: &Path, prices: &BTreeMap<String, ModelPrice>) -> Option<Harvest> {
    harvest_file_in(kind, path, prices, None)
}

/// [`harvest_file`], reading through `open` when the caller already holds a
/// handle on `path`.
fn harvest_file_in(
    kind: &str,
    path: &Path,
    prices: &BTreeMap<String, ModelPrice>,
    open: Option<&mut std::fs::File>,
) -> Option<Harvest> {
    let total = read_transcript_in(kind, path, prices, open).total?;
    Some(settle_root(kind, path, prices, total))
}

/// Fold Claude Code's reported total into a root transcript's harvest when the
/// subagents are priced apart from it: `cost_usd` becomes the larger of the
/// priced turns and the reported total less the subagents.
///
/// The reported total includes the session's subagents, which are banked as
/// lines of their own where [`sweep_dirs`] sweeps a hand session, and priced by
/// [`with_subagents`] where a dispatched lane owns them. Taking the larger
/// figure of the root alone would count them twice, so what the subagents'
/// transcripts price to is taken off the reported total first. A lane does not
/// come through here: [`with_subagents`] compares the whole in one pass.
///
/// A subagent with a turn that cannot be priced takes nothing off, so the
/// reported total may then still hold its spend; that spend is unpriced on its
/// own line too, and the overlap is the lesser fault than hiding it.
fn settle_root(
    kind: &str,
    path: &Path,
    prices: &BTreeMap<String, ModelPrice>,
    mut harvest: Harvest,
) -> Harvest {
    let Some(reported) = harvest.reported_usd else {
        return harvest;
    };
    let session = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("");
    let subagents: f64 = subagent_transcripts(path, session)
        .iter()
        .filter_map(|sub| read_transcript(kind, sub, prices).total?.cost_usd)
        .sum();
    let reported = (reported - subagents).max(0.0);
    harvest.cost_usd = Some(
        harvest
            .cost_usd
            .map_or(reported, |priced| priced.max(reported)),
    );
    harvest
}

/// The transcripts of the subagents `session` started, given the path of its
/// root transcript.
///
/// Claude Code writes each subagent's turns to
/// `<session>/subagents/agent-<id>.jsonl`, beside `<session>.jsonl` rather
/// than inside it — the same layout [`parent_of_transcript`] reads in the
/// other direction. Empty for a kind that writes no such directory, and for a
/// session that never started a subagent.
fn subagent_transcripts(path: &Path, session: &str) -> Vec<PathBuf> {
    let Some(dir) = path.parent() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir.join(session).join("subagents")) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    // Directory order is the filesystem's own; a stable order keeps the summed
    // cost from differing in its last digits between two reads.
    found.sort();
    found
}

/// [`harvest_file`] for a dispatched lane's root transcript: the lane's own
/// turns plus every subagent's, as one reading.
///
/// A subagent's spend is the lane's — [`sweep_dirs`] leaves the subagents of
/// a lane session alone, and a lane's live reading ([`live_of`]) sums them
/// the same way. The exception is a session with a hand line, where the sweep
/// banks them: see [`LedgerTotals::lane_owns_subagents`]. They are summed here, into the one
/// reading the lane's ledger line is diffed against, so a subagent whose
/// transcript grows after the lane was banked shows up as a delta on the
/// lane's session like any later root turn.
/// `ctx_peak` and `model` stay the root's: a subagent runs in a context of its
/// own and says nothing about how full the lane's window got. `None` when the
/// root holds no turn, as for [`harvest_file`].
fn harvest_lane_file(
    kind: &str,
    session: &str,
    path: &Path,
    prices: &BTreeMap<String, ModelPrice>,
) -> Option<Harvest> {
    let lane = read_transcript(kind, path, prices).total?;
    Some(with_subagents(lane, kind, session, path, prices))
}

/// `lane`, the root transcript's unsettled reading, with every subagent's
/// spend added and Claude Code's reported total folded in.
fn with_subagents(
    mut lane: Harvest,
    kind: &str,
    session: &str,
    path: &Path,
    prices: &BTreeMap<String, ModelPrice>,
) -> Harvest {
    for sub in subagent_transcripts(path, session) {
        let Some(spent) = harvest_file(kind, &sub, prices) else {
            continue;
        };
        lane.tokens.add(&spent.tokens);
        lane.tier_tokens.add(&spent.tier_tokens);
        lane.turns += spent.turns;
        // Unknown cost is contagious, as within one transcript: a partial sum
        // would read as a complete one.
        lane.cost_usd = lane.cost_usd.zip(spent.cost_usd).map(|(a, b)| a + b);
    }
    // The reported total includes the subagents, so it is compared with the
    // priced root plus subagents and never added to them. It stands even when
    // a subagent turn could not be priced: the lane banks at least that,
    // rather than nothing.
    if let Some(reported) = lane.reported_usd {
        lane.cost_usd = Some(
            lane.cost_usd
                .map_or(reported, |priced| priced.max(reported)),
        );
    }
    lane
}

/// When a lane's spend last moved: the newest modification time among its root
/// transcript and its subagents' transcripts.
pub fn lane_touched_at(path: &Path, session: &str) -> Option<std::time::SystemTime> {
    subagent_transcripts(path, session)
        .iter()
        .filter_map(|sub| touched_at(sub))
        .chain(touched_at(path))
        .max()
}

/// A transcript read once, totalled and sized.
///
/// One pass because both readings need the same dedupe of a request repeated
/// across content blocks — Claude Code writes an assistant line per content
/// block and repeats that request's usage verbatim on each, so counting every
/// line would roughly double a lane's reported spend.
struct Transcript {
    /// `None` when the file holds no assistant turn at all.
    total: Option<Harvest>,
    /// The last turn's own size — its input, cache read and cache write, which
    /// is what resuming this conversation would resend. Not derivable from
    /// [`total`](Transcript::total), which sums every turn: see [`last_turn`].
    context: u64,
}

/// The totals of one transcript, deduped by request, with its cost summed
/// turn by turn against `prices` — the project's `[models]` table.
///
/// A transcript written within [`KEEP_FOLD_FOR`] is not read again from its
/// start: the fold over its lines so far is kept in [`TRANSCRIPT_FOLDS`], and
/// only the whole lines appended since are fed to it. A quieter one is read
/// whole each time it is read. A file that shrank or was replaced, or a
/// `prices` table that changed, starts the fold over, since either makes the
/// kept totals describe something else. So does a model that now resolves to
/// another price, which is what `spoolway models refresh` mid-lane does to a
/// model with no `[models]` row.
fn read_transcript(kind: &str, path: &Path, prices: &BTreeMap<String, ModelPrice>) -> Transcript {
    read_transcript_in(kind, path, prices, None)
}

/// [`read_transcript`], reading through `open` when the caller already holds a
/// handle on `path`.
fn read_transcript_in(
    kind: &str,
    path: &Path,
    prices: &BTreeMap<String, ModelPrice>,
    open: Option<&mut std::fs::File>,
) -> Transcript {
    let none = Transcript {
        total: None,
        context: 0,
    };
    // The guard `records_at` used to apply: an unresolvable kind reads as
    // "nothing yet" rather than as a transcript at `path`.
    if self::kind(kind).is_none() {
        return none;
    }
    let Some(identity) = std::fs::metadata(path)
        .ok()
        .map(|m| FileIdentity::from_metadata(&m))
    else {
        return none;
    };
    let key = (kind.to_string(), path.to_path_buf());
    // Taken out of the map rather than cloned: its `seen` set is the size of
    // the transcript.
    let kept = TRANSCRIPT_FOLDS
        .lock()
        .ok()
        .and_then(|mut folds| folds.remove(&key))
        .filter(|kept| {
            kept.identity.continues_as(&identity)
                && kept.prices == *prices
                && kept.fold.prices_still_resolve(prices)
        });
    let mut kept = kept.unwrap_or_else(|| KeptFold {
        identity: FileIdentity::default(),
        offset: 0,
        prices: prices.clone(),
        fold: TranscriptFold::default(),
    });
    if !(kept.offset == identity.len && kept.identity == identity) {
        let Some((text, whole)) = new_whole_lines(path, kept.offset, open) else {
            return none;
        };
        for line in text.lines() {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
                kept.fold.feed(kind, prices, &value);
            }
        }
        kept.offset += whole;
        kept.identity = identity;
    }
    let read = kept.fold.finish();
    // Kept only for a transcript still being written. A settled session read
    // once, as the eval tab's sweep does for all of history, would otherwise
    // leave its request-id set behind for as long as the process lives.
    if kept.identity.written_within(KEEP_FOLD_FOR)
        && let Ok(mut folds) = TRANSCRIPT_FOLDS.lock()
    {
        // Folds of transcripts that have since gone quiet are let go here, so
        // what is held follows the lanes running now rather than every lane
        // that has run.
        folds.retain(|_, other| other.identity.written_within(KEEP_FOLD_FOR));
        if folds.len() >= MAX_KEPT_FOLDS {
            folds.clear();
        }
        folds.insert(key, kept);
    }
    read.unwrap_or(none)
}

/// How long after its last write a transcript's fold is kept. Longer than a
/// lane waits between turns for a person, so a live lane keeps tailing; a
/// session older than this is read whole when it is read at all.
const KEEP_FOLD_FOR: std::time::Duration = std::time::Duration::from_secs(600);

/// How many folds are held at once, before they are dropped and rebuilt from
/// the lanes still asking. A running lane and its subagents are a few each.
const MAX_KEPT_FOLDS: usize = 64;

/// A [`TranscriptFold`] and how far into its file it has read.
struct KeptFold {
    identity: FileIdentity,
    /// The byte after the last whole line already fed to the fold.
    offset: u64,
    /// The price table the fold's cost was summed against.
    prices: BTreeMap<String, ModelPrice>,
    fold: TranscriptFold,
}

process_memo!(
/// The fold of each recently written transcript read so far by
/// [`read_transcript`], by agent kind and path.
///
/// Each holds the transcript's request-id set, so it is the size of the
/// transcript's turn count rather than of a path and an offset.
    TRANSCRIPT_FOLDS, BTreeMap<(String, PathBuf), KeptFold>);

/// Everything [`read_transcript`] accumulates over a transcript's records, so
/// that it can stop after any whole line and carry on from the next.
#[derive(Default)]
struct TranscriptFold {
    tokens: Tokens,
    tier_tokens: Tokens,
    model: String,
    turns: u32,
    context: u64,
    // The running maximum of every deduped turn's own `context` reading,
    // alongside `context` itself — the last turn's alone can't tell a lane
    // that compacted after peaking close to its window from one that never
    // did. See [`Harvest::ctx_peak`].
    ctx_peak: u64,
    spent: f64,
    // Set by a turn that neither reports a cost nor has a price, which makes
    // the lane's cost unknown rather than the sum of the turns that did.
    any_unpriced: bool,
    resolved: HashMap<String, Option<ModelPrice>>,
    // One request, several records: Claude Code writes an assistant line per
    // content block — text, thinking, each tool call — and repeats that
    // request's usage verbatim on every one of them. In a real transcript half
    // the assistant lines are such repeats, so counting them all roughly
    // doubles a lane's reported spend. Bank each request once.
    seen: HashSet<String>,
    // The same repeat, from a kind whose format mints no id to bank a
    // request by at all — `seen` above has nothing to catch it on, and
    // without this every one of those repeats got counted as its own turn.
    // Consecutive records with identical model, tokens and cost are that
    // request restating itself; anything that differs is a genuinely new
    // turn. Only the immediately preceding turn is compared, not every turn
    // seen so far, because two *different* requests that happen to cost the
    // same are not the repeat this exists to catch.
    last_unidentified: Option<(String, Tokens, Option<f64>)>,
    // The model a kind announces beside its turns rather than on them.
    announced: String,
    reported: ReportedRuns,
}

impl TranscriptFold {
    fn feed(
        &mut self,
        kind: &str,
        prices: &BTreeMap<String, ModelPrice>,
        value: &serde_json::Value,
    ) {
        if let Some((total, models)) = reported_state(kind, value) {
            self.reported.observe(total, models);
            return;
        }
        if let Some(model) = turn_model(kind, value) {
            self.announced = model;
            return;
        }
        let Some(mut turn) = read_turn(kind, value) else {
            return;
        };
        if turn.model.is_empty() {
            turn.model.clone_from(&self.announced);
        }
        // A synthetic turn — see [`SYNTHETIC_MODEL`] — names no model that
        // ever spent, and its all-zero usage is not the conversation's real
        // size. Drop it before it can overwrite `model` or `context` below.
        if turn.model == SYNTHETIC_MODEL {
            return;
        }
        if let Some(id) = turn.id {
            if !self.seen.insert(id) {
                return;
            }
            // An identified turn breaks any run of fingerprint-matched
            // no-id turns before it — the comparison below only means
            // anything between genuinely consecutive records.
            self.last_unidentified = None;
        } else {
            let fingerprint = (turn.model.clone(), turn.tokens, turn.cost);
            if self.last_unidentified.as_ref() == Some(&fingerprint) {
                return;
            }
            self.last_unidentified = Some(fingerprint);
        }

        self.tokens.add(&turn.tokens);
        self.turns += 1;
        // Overwritten by every turn, so what survives is the last one's — the
        // only reading that means "how big has this got".
        self.context = turn.tokens.input + turn.tokens.cache_read + turn.tokens.cache_write();
        self.ctx_peak = self.ctx_peak.max(self.context);
        if !turn.model.is_empty() {
            self.model.clone_from(&turn.model);
        }
        // Priced one turn at a time because a tier depends on a single
        // request's prompt, which the summed tokens cannot show. The agent's
        // own figure wins over the table, as it always has.
        //
        // Resolved once per distinct model: a lookup for a model with no
        // `[models]` row reads the refreshed price file from disk, and a
        // transcript has hundreds of turns on one or two models.
        let entry = *self
            .resolved
            .entry(turn.model.clone())
            .or_insert_with(|| crate::models::resolve(prices, &turn.model).price);
        // Banked whatever pays for the turn: `spoolway eval` re-prices the
        // token classes from today's table, so the split must not depend on
        // whether the agent reported its own cost.
        if entry.is_some_and(|price| price.tier_reached(&turn.tokens).is_some()) {
            self.tier_tokens.add(&turn.tokens);
        }
        match turn.cost.or_else(|| Some(entry?.apply_turn(&turn.tokens))) {
            Some(cost) => self.spent += cost,
            None => self.any_unpriced = true,
        }
    }

    /// Whether every model priced so far still resolves to the price it was
    /// priced at.
    ///
    /// `models::resolve` reads the machine's refreshed price file on each call,
    /// so a full read of the same transcript would price with a refresh made
    /// since. The kept totals are only equal to that read while this holds; the
    /// file is compared by bytes there, so asking once per model is cheap.
    fn prices_still_resolve(&self, prices: &BTreeMap<String, ModelPrice>) -> bool {
        self.resolved
            .iter()
            .all(|(model, price)| crate::models::resolve(prices, model).price == *price)
    }

    /// The reading so far; `None` while no assistant turn has been fed.
    fn finish(&self) -> Option<Transcript> {
        if self.turns == 0 {
            return None;
        }
        let (reported_usd, reported_models) = self.reported.clone().finish();
        Some(Transcript {
            total: Some(Harvest {
                model: self.model.clone(),
                tokens: self.tokens,
                tier_tokens: self.tier_tokens,
                turns: self.turns,
                ctx_peak: self.ctx_peak,
                cost_usd: (!self.any_unpriced).then_some(self.spent),
                reported_usd,
                reported_models,
            }),
            context: self.context,
        })
    }
}

/// The suffix Claude Code puts on a model name run with the 1M-token context
/// window. The price is the same model's, so it is not part of the name.
const LONG_CONTEXT_SUFFIX: &str = "[1m]";

/// Read one `cost-state` record: `{"type":"cost-state","totalCostUSD":..,
/// "modelUsage":{"<model>":{"costUSD":..}}}`, which Claude Code appends to the
/// root transcript at the end of each turn. `None` for any other record and
/// for any kind but claude — no other kind writes one, and only the claude
/// format is known to mean this by the name.
fn reported_state(
    kind_name: &str,
    value: &serde_json::Value,
) -> Option<(f64, BTreeMap<String, f64>)> {
    if kind(kind_name)?.format != Format::AnthropicApi || value.get("type")? != "cost-state" {
        return None;
    }
    let total = value
        .get("totalCostUSD")?
        .as_f64()
        .filter(|total| total.is_finite() && *total >= 0.0)?;
    let mut models = BTreeMap::new();
    // The total stands without the split: a record with no `modelUsage` still
    // says what the session spent.
    let by_model = value.get("modelUsage").and_then(|usage| usage.as_object());
    for (name, usage) in by_model.into_iter().flatten() {
        let Some(cost) = usage.get("costUSD").and_then(|cost| cost.as_f64()) else {
            continue;
        };
        let name = name.strip_suffix(LONG_CONTEXT_SUFFIX).unwrap_or(name);
        *models.entry(name.to_string()).or_insert(0.0) += cost;
    }
    Some((total, models))
}

/// The `cost-state` totals of one transcript, summed across process runs.
///
/// Claude Code's total is cumulative for the process, so it restarts at zero
/// when the process does — a resumed session, a lane relaunched on the same
/// session id. Records are in order, so a total lower than the one before it
/// marks a restart and the earlier run is closed at its last record. A restart
/// that happens to open above where the last run ended looks like growth and
/// is undercounted; the record offers nothing to tell the two apart.
#[derive(Clone, Default)]
struct ReportedRuns {
    closed: f64,
    closed_models: BTreeMap<String, f64>,
    open: Option<(f64, BTreeMap<String, f64>)>,
}

impl ReportedRuns {
    fn observe(&mut self, total: f64, models: BTreeMap<String, f64>) {
        if let Some((last, last_models)) = self.open.take()
            && total < last
        {
            self.close(last, last_models);
        }
        self.open = Some((total, models));
    }

    fn close(&mut self, total: f64, models: BTreeMap<String, f64>) {
        self.closed += total;
        for (name, cost) in models {
            *self.closed_models.entry(name).or_insert(0.0) += cost;
        }
    }

    /// `None` when the transcript held no `cost-state` record at all.
    fn finish(mut self) -> (Option<f64>, BTreeMap<String, f64>) {
        let Some((total, models)) = self.open.take() else {
            return (None, BTreeMap::new());
        };
        self.close(total, models);
        (Some(self.closed), self.closed_models)
    }
}

#[derive(Clone)]
struct Turn {
    id: Option<String>,
    /// The record's own top-level `timestamp`, when it has one that parses.
    /// All three kinds write it on the line that carries the usage; a
    /// transcript from before one did leaves it `None`.
    at: Option<jiff::Timestamp>,
    model: String,
    tokens: Tokens,
    cost: Option<f64>,
}

/// Pull one assistant turn out of a transcript line, in whichever of the two
/// shapes this agent writes.
fn read_turn(kind_name: &str, value: &serde_json::Value) -> Option<Turn> {
    let num = |v: &serde_json::Value, key: &str| v.get(key).and_then(|n| n.as_u64()).unwrap_or(0);
    let at = value
        .get("timestamp")
        .and_then(|t| t.as_str())
        .and_then(crate::clock::parse_rfc3339);

    // Deliberately exhaustive, with no wildcard arm: adding a `Format` should
    // fail to compile here rather than silently account every lane of that
    // agent as zero.
    match kind(kind_name)?.format {
        // pi: `{"type":"message","id":..,"message":{"role":"assistant",
        //      "model":..,"usage":{"input":..,"cacheRead":..,"cost":{..}}}}`
        Format::Pi => {
            let message = value.get("message")?;
            if message.get("role")?.as_str()? != "assistant" {
                return None;
            }
            let usage = message.get("usage")?;
            Some(Turn {
                at,
                id: value.get("id").and_then(|v| v.as_str()).map(str::to_string),
                model: message
                    .get("model")
                    .and_then(|m| m.as_str())
                    .unwrap_or_default()
                    .to_string(),
                tokens: Tokens {
                    input: num(usage, "input"),
                    output: num(usage, "output"),
                    cache_read: num(usage, "cacheRead"),
                    // pi reports one cache-write figure and prices its own
                    // transcripts, so the lifetime split does not arise; the
                    // cheaper class is the honest place to put it.
                    cache_write_5m: num(usage, "cacheWrite"),
                    cache_write_1h: 0,
                    reasoning: num(usage, "reasoning"),
                },
                cost: usage
                    .get("cost")
                    .and_then(|c| c.get("total"))
                    .and_then(|t| t.as_f64()),
            })
        }

        // claude: `{"type":"assistant","requestId":..,"message":{"model":..,
        //          "usage":{"input_tokens":..,"cache_read_input_tokens":..}}}`
        Format::AnthropicApi => {
            if value.get("type")?.as_str()? != "assistant" {
                return None;
            }
            let message = value.get("message")?;
            let usage = message.get("usage")?;
            // `cache_creation` breaks the write down by the cache's lifetime,
            // which is what decides its price. `cache_creation_input_tokens` is
            // the same total undifferentiated, and is all a transcript from
            // before that breakdown existed has — bill that at the five-minute
            // rate rather than guessing it was the dearer hour.
            let (write_5m, write_1h) = match usage.get("cache_creation") {
                Some(detail) => (
                    num(detail, "ephemeral_5m_input_tokens"),
                    num(detail, "ephemeral_1h_input_tokens"),
                ),
                None => (num(usage, "cache_creation_input_tokens"), 0),
            };
            Some(Turn {
                at,
                id: value
                    .get("requestId")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                model: message
                    .get("model")
                    .and_then(|m| m.as_str())
                    .unwrap_or_default()
                    .to_string(),
                tokens: Tokens {
                    input: num(usage, "input_tokens"),
                    output: num(usage, "output_tokens"),
                    cache_read: num(usage, "cache_read_input_tokens"),
                    cache_write_5m: write_5m,
                    cache_write_1h: write_1h,
                    reasoning: 0,
                },
                // Claude Code records no cost in its transcript, so this one is
                // the price map's job.
                cost: None,
            })
        }

        // codex: `{"type":"event_msg","payload":{"type":"token_count","info":{
        //          "last_token_usage":{"input_tokens":..,"cached_input_tokens":..}}}}`
        Format::Codex => {
            let payload = value.get("payload")?;
            if value.get("type")?.as_str()? != "event_msg"
                || payload.get("type")?.as_str()? != "token_count"
            {
                return None;
            }
            // `last_token_usage` is this turn; `total_token_usage` beside it is
            // the conversation so far. The per-turn one, because that is what
            // every other kind reports and what `read_transcript` sums — and
            // the two agree: over a three-turn rollout the `last` figures summed
            // to the final `total` exactly.
            let usage = payload.get("info")?.get("last_token_usage")?;

            // codex nests rather than partitions: `input_tokens` is the whole
            // input, with `cached_input_tokens` a subset of it. `Tokens` wants
            // the classes disjoint — they are summed, and each is priced at its
            // own rate — so the cached part is carved out rather than added
            // beside. Carved saturating, so a transcript that ever reported a
            // subset larger than its whole yields zero fresh input rather than
            // an underflow.
            //
            // The same is assumed of `cache_write_input_tokens`, and less
            // firmly: it was zero on every turn probed, so nothing observed
            // says which side of `input_tokens` it falls. Treating it as inside
            // is what keeps `Tokens::total` equal to codex's own `total_tokens`,
            // which was exact on every turn where it could be checked.
            let input = num(usage, "input_tokens");
            let cache_read = num(usage, "cached_input_tokens");
            let cache_write = num(usage, "cache_write_input_tokens");
            Some(Turn {
                at,
                // No per-request id, and none is needed: codex writes one
                // `token_count` per *request*, each carrying that request's own
                // usage — a task that calls a tool has two, and their `last`
                // figures sum to the running `total_token_usage` exactly
                // (7,525 + 7,786 = 15,311, and on to 31,560 over four records
                // in one rollout). So there are no repeats to bank away the way
                // Claude Code's per-content-block lines need.
                id: None,
                // Not on this record. The model is carried by the
                // `turn_context` line that precedes it — see [`turn_model`],
                // which is how `read_transcript` fills it in.
                model: String::new(),
                tokens: Tokens {
                    input: input.saturating_sub(cache_read).saturating_sub(cache_write),
                    output: num(usage, "output_tokens"),
                    cache_read,
                    // Reported as one figure with no lifetime attached, so it
                    // goes to the cheaper class for the reason pi's does.
                    cache_write_5m: cache_write,
                    cache_write_1h: 0,
                    reasoning: num(usage, "reasoning_output_tokens"),
                },
                // codex records no cost in its rollout — the price map's job.
                cost: None,
            })
        }
    }
}

/// The model a transcript line announces, for a kind that names it somewhere
/// other than on the turn itself.
///
/// codex's `token_count` carries no model; the `turn_context` record that
/// precedes each turn does, and it is per-turn rather than per-session because
/// a session really can change model partway. A record like this one moves
/// `announced` in [`read_transcript`]'s loop rather than being a turn itself.
fn turn_model(kind_name: &str, value: &serde_json::Value) -> Option<String> {
    if kind(kind_name)?.format != Format::Codex {
        return None;
    }
    if value.get("type")?.as_str()? != "turn_context" {
        return None;
    }
    let model = value.get("payload")?.get("model")?.as_str()?.trim();
    (!model.is_empty()).then(|| model.to_string())
}

/// Every record of one session, in file order.
///
/// Only [`transcript_tail`] collects every record this way. The readers that
/// run on a timer never hold the whole file as values (review finding 48):
/// [`read_transcript`] and [`last_turn_at`] parse only the lines added since
/// their last read, and [`last_record`] reads a bounded tail.
///
/// `None` means the store could not be read at all: no transcript yet, an
/// agent still starting up. Absence is never an error here — see
/// [`harvest`].
fn records_at(kind_name: &str, path: &Path) -> Option<Vec<serde_json::Value>> {
    // The guard that makes an unrecognised kind read as "nothing yet" rather
    // than as a real transcript: every remaining `Store` reads a plain file,
    // so nothing below this line needs to know which one — but a kind
    // `kind()` cannot resolve still must not fall through to reading a file
    // that happens to sit at `path`.
    kind(kind_name)?;
    Some(
        std::fs::read_to_string(path)
            .ok()?
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect(),
    )
}

/// A settled lane's transcript, read back as plain text — the fallback
/// `spoolway lane` reaches for once there is no live pane left to read, on a
/// lane whose kind and session id are already known (from the lane records,
/// or the ledger, by way of `dispatch::lane_session`).
///
/// Best-effort, the same way the rest of accounting is: each record is
/// rendered by whatever text field it carries — `text`, `content`, or a
/// nested `message`, tried in that order and recursively through arrays and
/// objects — and a record with none of those falls back to its own compact
/// JSON rather than being dropped silently. `None` only when no transcript
/// can be found at all, which is exactly [`harvest`]'s own answer for that.
pub fn transcript_tail(kind: &str, session: &str, lines: usize) -> Option<String> {
    transcript_tail_in(&home_dir()?, kind, session, lines)
}

/// [`transcript_tail`], against an explicit home rather than this machine's
/// own — the split every other lookup in this module makes, and what lets a
/// test point it at a scratch tree instead of `$HOME`.
fn transcript_tail_in(home: &Path, kind: &str, session: &str, lines: usize) -> Option<String> {
    let path = session_file_in(home, kind, session)?;
    let records = records_at(kind, &path)?;
    let rendered: Vec<String> = records.iter().map(render_record).collect();
    let tail: Vec<&str> = rendered
        .iter()
        .rev()
        .take(lines)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Some(tail.join("\n"))
}

/// One transcript record, rendered to a line of plain text. See
/// [`transcript_tail`].
fn render_record(value: &serde_json::Value) -> String {
    fn text_of(value: &serde_json::Value) -> Option<String> {
        match value {
            serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
            serde_json::Value::Object(map) => ["text", "content", "message"]
                .into_iter()
                .find_map(|key| map.get(key).and_then(text_of)),
            serde_json::Value::Array(items) => items.iter().find_map(text_of),
            _ => None,
        }
    }
    text_of(value).unwrap_or_else(|| value.to_string())
}

/// Where an agent leaves the transcript for a session id spoolway pinned.
///
/// Both agents shard sessions into a directory named after the lane's working
/// directory, escaped in a scheme of their own. Rather than reimplement two
/// escaping rules that can change under us, look for the session id itself —
/// it is a UUID spoolway minted, so a match is unambiguous wherever it landed.
fn session_file(kind: &str, session: &str) -> Option<PathBuf> {
    session_file_in(&home_dir()?, kind, session)
}

/// The same lookup, for a caller that wants to know whether the transcript has
/// changed before paying to read it.
///
/// For a kind whose transcripts share the agent's home, the first search
/// looks through the transcript index and, failing that, walks every session
/// the agent has ever written. A found path is remembered, and later asks cost
/// one existence check. A lane that has written nothing yet, and a kind with a
/// home of its own, are looked up each time.
///
/// The index holds what a sweep or an eval load has met, which can lag the
/// disk. A session whose transcript rolled onto a newer file may be answered
/// with the older one until the index has seen the newer, and the answer is
/// then remembered like a walked one.
pub fn session_path(kind: &str, session: &str) -> Option<PathBuf> {
    session_file(kind, session)
}

/// The lookup itself, against an explicit home, so it is testable without
/// touching the environment of a process that has lanes running in it.
fn session_file_in(home: &Path, kind_name: &str, session: &str) -> Option<PathBuf> {
    let agent = kind(kind_name)?;
    let Store::Transcript(file) = agent.store;
    let suffix = match file {
        FileShape::Exact => format!("{session}.jsonl"),
        FileShape::AfterUnderscore => format!("_{session}.jsonl"),
        // The name spoolway chose is the directory, so everything under it is
        // this session's by construction. Deepest-newest rather than first
        // found: the tree is date-sharded by the agent, and a session that ran
        // past midnight has two days' directories in it.
        FileShape::OwnHome { under } => {
            let mine = state_root_in(home).join(agent.sessions_dir).join(session);
            // The home is made at lane start, before the agent is told to use
            // it, so it exists from the first moment this id means a lane —
            // which makes it the one honest question to ask here. Asked before
            // the search rather than after it, so a lane whose first turn has
            // not landed yet answers "not written yet" instead of falling
            // through to a walk of every session on the machine.
            if mine.is_dir() {
                return newest_transcript(&mine.join(under));
            }
            // No home of spoolway's making, so this id is not one spoolway
            // minted: it is the agent's own, read out of the environment of an
            // interactive session. Its transcript is in the agent's home, in a
            // tree that holds every session it ever wrote — so here the id is
            // in the filename after all, at the end of it:
            // `rollout-<ts>-<id>.jsonl`. Matched on the stem's end rather than
            // on a separator, because which character joins them is the
            // agent's business and the id ending the name is what makes the
            // match unambiguous.
            let own = crate::agent::own_home_in(home, kind_name)?.join(under);
            return newest_matching(&own, |stem| stem.ends_with(session));
        }
    };

    let key = (
        home.to_path_buf(),
        kind_name.to_string(),
        session.to_string(),
    );
    let remembered = FOUND_TRANSCRIPTS
        .lock()
        .ok()
        .and_then(|found| found.get(&key).cloned());
    // Re-checked rather than trusted: a session that moved or was cleaned up
    // leaves a path that no longer exists, and answering with it would read as
    // "no transcript" for a lane that has one elsewhere. The remembered path
    // wins for as long as it exists, so a newer file that later appears with
    // the same id is not picked up; that is the price of not walking every
    // pass. Only the first ask of a process looks further, in the index and
    // then in the store.
    if let Some(path) = remembered.filter(|path| path.is_file()) {
        return Some(path);
    }

    // A full recursive walk rather than the project directory's own files,
    // because a subagent's transcript sits two levels deeper still, at
    // `<project-dir>/<parent-session>/subagents/agent-<id>.jsonl` — see
    // `dir_candidates`, which is what surfaces that id to callers in the
    // first place. The transcript index is asked first: a sweep or an eval
    // load has usually met the file already, and a lane that is new to this
    // process then costs a look through the index instead of the walk.
    let root = home.join(agent.sessions_dir);
    let matches = |stem: &str| format!("{stem}.jsonl").ends_with(&suffix);
    let path =
        indexed_transcript(home, &root, matches).or_else(|| newest_matching(&root, matches))?;
    // Only a found path is remembered: a lane that has not written its first
    // turn yet answers `None` and is looked for again on the next pass.
    if let Ok(mut found) = FOUND_TRANSCRIPTS.lock() {
        // Bounded so a long-lived dispatcher does not keep one entry per
        // session it ever ran; a cleared map costs each live lane one walk.
        if found.len() >= MAX_REMEMBERED {
            found.clear();
        }
        found.insert(key, path.clone());
    }
    Some(path)
}

/// The transcript index as last read for a home, with the stamp its file had
/// then, so [`indexed_transcript`] parses the file again only when it changed.
static LANE_INDEX: std::sync::Mutex<
    Option<(
        PathBuf,
        Option<crate::transcript_index::Stamp>,
        crate::transcript_index::TranscriptIndex,
    )>,
> = std::sync::Mutex::new(None);

/// The newest transcript under `root` that the transcript index holds and
/// whose file stem `keep` accepts, if its file still exists.
///
/// The index is a shortcut and never an answer of its own: a miss, an
/// unreadable file and a path that has since moved all give `None`, and the
/// caller walks the store as it would without an index.
fn indexed_transcript(home: &Path, root: &Path, keep: impl Fn(&str) -> bool) -> Option<PathBuf> {
    let file = crate::transcript_index::file_in(home);
    let stamp = crate::transcript_index::Stamp::of(&file)?;
    let mut held = LANE_INDEX.lock().ok()?;
    let fresh = held
        .as_ref()
        .is_some_and(|(path, at, _)| *path == file && *at == Some(stamp));
    if !fresh {
        let index = crate::transcript_index::TranscriptIndex::load_from(Some(file.clone()));
        *held = Some((file, Some(stamp), index));
    }
    held.as_ref()?.2.find(root, keep)
}

process_memo!(
/// Where [`session_file_in`] last found each session's transcript, by home,
/// agent kind and session id.
///
/// Finding a transcript walks every session an agent has ever written, which
/// on a machine with a long Claude history is thousands of files. The
/// dispatcher asks about every lane every pass, so the answer is remembered.
    FOUND_TRANSCRIPTS, BTreeMap<(PathBuf, String, String), PathBuf>);

/// How many remembered transcript paths and read positions are kept before
/// the memory is dropped and rebuilt from the lanes still asking.
const MAX_REMEMBERED: usize = 256;

/// The session `session` is a subagent of, if it is one at all.
///
/// A subagent's own id carries nothing that says so — `dir_candidates` reads
/// it straight off the file stem, the same as any other session — so this
/// answers off the transcript's own location instead: Claude Code writes a
/// subagent's transcript to `<parent-session>/subagents/agent-<id>.jsonl`,
/// so a transcript found directly inside a directory named `subagents` names
/// its parent in the directory one level further up. `None` either for a
/// root session, or for a subagent whose transcript is no longer on disk to
/// ask.
///
/// `crate::eval`'s own fold of `dirs` entries onto this — the one place this
/// mattered — now goes through [`read_sessions`] instead, which answers the
/// same question from a walk and a read it was already paying for rather
/// than a second one of its own. Kept, with its own test, as the direct
/// question-and-answer this crate's tests hold it to.
#[allow(dead_code)]
pub fn parent_session(kind: &str, session: &str) -> Option<String> {
    parent_session_in(&home_dir()?, kind, session)
}

#[allow(dead_code)]
fn parent_session_in(home: &Path, kind_name: &str, session: &str) -> Option<String> {
    parent_of_transcript(&session_file_in(home, kind_name, session)?)
}

/// [`parent_session`]'s test, asked of a transcript already located — for a
/// caller that found the file by walking the store and so already holds its
/// path, where looking it up again by id would be a second walk of every
/// transcript on the machine for an answer the path in hand already gives.
fn parent_of_transcript(path: &Path) -> Option<String> {
    let subagents_dir = path.parent()?;
    if subagents_dir.file_name()?.to_str()? != "subagents" {
        return None;
    }
    let parent_dir = subagents_dir.parent()?;
    Some(parent_dir.file_name()?.to_string_lossy().into_owned())
}

/// The most recently modified `.jsonl` anywhere under `root`.
///
/// A walk rather than a glob because the shape of the tree below a session's
/// own home is the agent's business, not spoolway's — codex shards by date
/// today, and a version that shards by something else would still land here.
fn newest_transcript(root: &Path) -> Option<PathBuf> {
    newest_matching(root, |_| true)
}

/// The same walk, over the transcripts whose file stem `keep` accepts.
///
/// Newest rather than first found for both callers, and for the same reason in
/// each: under a home of spoolway's making every transcript is the session's,
/// and in the agent's own home a session that outlives a rollover has more than
/// one file carrying its id. The last thing written is the live one either way.
/// That holds at the moment of the walk. [`session_file_in`] remembers the
/// answer of the walk it makes for the shared-home kinds, so it does not hold
/// again for them until the remembered file is gone.
fn newest_matching(root: &Path, keep: impl Fn(&str) -> bool) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    transcripts_matching(root, keep, &mut |at, path| {
        if best.as_ref().is_none_or(|(best, _)| at > *best) {
            best = Some((at, path));
        }
    });
    best.map(|(_, path)| path)
}

#[cfg(test)]
thread_local! {
    /// How many times [`transcripts_matching`] has walked a store on this
    /// thread, for the test that holds a sweep to one walk per kind.
    static STORE_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// How many times a sweep has opened a transcript to read it on this
    /// thread, for the tests that hold a sweep over an unchanged store to none.
    static TRANSCRIPT_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Count one transcript open for [`TRANSCRIPT_OPENS`]; nothing outside tests.
fn note_transcript_open() {
    #[cfg(test)]
    TRANSCRIPT_OPENS.with(|opens| opens.set(opens.get() + 1));
}

/// The shared walk under [`newest_matching`]: every
/// `.jsonl` under `root` whose stem `keep` accepts and whose mtime is
/// readable is handed to `visit`, in no particular order.
fn transcripts_matching(
    root: &Path,
    keep: impl Fn(&str) -> bool,
    visit: &mut impl FnMut(std::time::SystemTime, PathBuf),
) {
    #[cfg(test)]
    STORE_WALKS.with(|walks| walks.set(walks.get() + 1));
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(_) if path.extension().is_some_and(|ext| ext == "jsonl") => {
                    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                    if !keep(&stem) {
                        continue;
                    }
                    let Ok(at) = entry.metadata().and_then(|m| m.modified()) else {
                        continue;
                    };
                    visit(at, path);
                }
                _ => {}
            }
        }
    }
}

/// The transcripts under each store root, listed by one walk apiece and kept
/// for as long as the caller holds this.
///
/// One eval load asks three questions of the same store: which transcript
/// each settled lane wrote, which sessions ran in a watched directory, and
/// where the sessions a table shows are kept. Each used to walk the store
/// itself. Holding the listing here has all three read the one walk.
///
/// A transcript written after the walk is not in the listing, so it is found
/// by the next load, as one written just after a load always was. Hold one for
/// a single load and no longer: the listing never refreshes itself.
#[derive(Default)]
pub struct StoreListing {
    roots: HashMap<PathBuf, Vec<(std::time::SystemTime, PathBuf)>>,
}

impl StoreListing {
    /// Every `.jsonl` under `root` with its modification time, walking
    /// `root` the first time it is asked for and never again.
    fn under(&mut self, root: &Path) -> &[(std::time::SystemTime, PathBuf)] {
        self.roots.entry(root.to_path_buf()).or_insert_with(|| {
            let mut found = Vec::new();
            transcripts_matching(root, |_| true, &mut |at, path| found.push((at, path)));
            found
        })
    }
}

/// Where spoolway keeps state of its own, for the one thing that needs a
/// directory rather than a file — see [`crate::agent::session_home`].
///
/// Deliberately from the home directory alone, and **not** from
/// `$XDG_STATE_HOME` the way [`registry::path`] reads it. The two are not the
/// same kind of path: the registry is written and read by the same command in
/// the same shell, while this one is written by a dispatcher and read back
/// later by whoever runs `spoolway eval` — possibly a different shell, a cron
/// entry, or a lane. An environment variable set for one and not the other
/// would send the reader looking in a directory the writer never used, and the
/// only symptom would be a lane that silently never appears in the ledger.
/// Reproducibility matters more here than honouring an override.
pub fn state_root() -> Option<PathBuf> {
    Some(state_root_in(&home_dir()?))
}

pub(crate) fn state_root_in(home: &Path) -> PathBuf {
    home.join(".local/state").join("spoolway")
}

/// Fill `buf` from the operating system's own CSPRNG.
///
/// - Linux asks `getrandom(2)` first: it needs no file descriptor, so it
///   still answers with a full fd table or a chroot that has no `/dev`.
/// - Every Unix falls back to reading `/dev/urandom`, which is what this
///   always did.
///
/// `false` only when none of those worked, which leaves the caller its
/// counter-plus-clock fallback rather than a panic on a launch path.
fn os_random(buf: &mut [u8]) -> bool {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `getrandom` writes at most `buf.len()` bytes into `buf` and
        // returns how many; the pointer and length describe exactly that
        // slice. A short read or a kernel without the syscall drops through to
        // the device read below.
        let got = unsafe { libc::getrandom(buf.as_mut_ptr().cast(), buf.len(), 0) };
        if got == buf.len() as isize {
            return true;
        }
    }
    #[cfg(unix)]
    {
        // Exactly `buf.len()` bytes. `/dev/urandom` never reaches EOF, so
        // reading it to the end reads until the machine runs out of memory.
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| std::io::Read::read_exact(&mut f, buf))
            .is_ok()
    }
}

/// Distinct bytes when [`os_random`] could not answer: the clock, this
/// process's id, and a counter that advances on every call so two ids minted
/// in one tick by one process still differ. Not unpredictable — that is
/// [`os_random`]'s job — only distinct.
fn distinct_fallback(buf: &mut [u8]) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0) as u64;
    let pid = std::process::id() as u64;
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let lo = nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let hi = pid.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ seq;
    for (i, byte) in buf.iter_mut().enumerate() {
        let word = if i % 16 < 8 { lo } else { hi };
        *byte = (word >> (8 * (i % 8))) as u8;
    }
}

/// Fill `buf` with [`os_random`] bytes, or [`distinct_fallback`]'s stand-in
/// when the CSPRNG cannot be reached — the one rule every id below shares,
/// including [`crate::repo::stamped_id`]'s own id, minted here too rather
/// than duplicating the fallback logic in a module that has no other reason
/// to know about `/dev/urandom` or `ProcessPrng`.
pub(crate) fn fill_random(buf: &mut [u8]) {
    if !os_random(buf) {
        distinct_fallback(buf);
    }
}

/// A v4-shaped UUID, which is what `claude --session-id` insists on.
///
/// From [`os_random`], with a [`distinct_fallback`] so that a machine whose
/// CSPRNG cannot be reached still gets distinct ids rather than a hard failure
/// on the launch path of every lane.
pub fn new_session_id() -> String {
    let mut bytes = [0u8; 16];
    fill_random(&mut bytes);
    // Version 4, variant 1.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// A fresh run id: `r` plus sixteen hex digits.
///
/// Never travels onto a lane name — a run id is stored on the task's own
/// frontmatter and copied onto ledger lines, not folded into `<task> · <step>`
/// — so there is no width budget to leave room in, and nothing gained by
/// keeping it short. 64 bits of entropy instead of 20 pushes a collision
/// (`eval --by task` would silently fold two unrelated runs into one row) from
/// something that starts showing up within a project's lifetime to something
/// that will not happen. From the same [`os_random`] [`new_session_id`] reads,
/// so it costs nothing to distinguish a run from another minted the same
/// second — and [`distinct_fallback`]'s counter keeps two minted in one tick
/// apart even when the CSPRNG cannot be reached.
pub fn new_run_id() -> String {
    let mut bytes = [0u8; 8];
    fill_random(&mut bytes);
    let value = u64::from_le_bytes(bytes);
    format!("r{value:016x}")
}

/// A fresh trial id: `t` plus sixteen hex digits, minted once per trial
/// launch so every arm the batch mints shares one and two trials of the same
/// group are never indistinguishable in the ledger. Same shape and the same
/// reason as [`new_run_id`]: `spoolway eval --by task --trial <id>` narrows
/// to the arms carrying this value, one row per run, so a collision
/// would silently fold two unrelated trials into one comparison table — the
/// one question a trial exists to let a person answer.
pub fn new_trial_id() -> String {
    let mut bytes = [0u8; 8];
    fill_random(&mut bytes);
    let value = u64::from_le_bytes(bytes);
    format!("t{value:016x}")
}

/// How many distinct tasks a trial's usage rows cover — what a trial's
/// completion report names as kept, since the ledger is the one thing
/// teardown leaves standing. Counts tasks, not rows: several steps of the
/// same arm each bank their own row, and "kept usage rows for 3 trial
/// tasks" (see the plan's own "Clean finish" mockup) counts arms.
pub fn trial_task_count(repo: &Repo, trial: &str) -> usize {
    totals(repo).trials.get(trial).map_or(0, HashSet::len)
}

pub fn ledger_path(repo: &Repo) -> PathBuf {
    repo.usage_file()
}

/// Append one line. Opened, written and closed each time: a ledger written once
/// per finished lane is not worth a held file handle, and a short write is one
/// line lost rather than a corrupted file.
///
/// Every command banks to this ledger, once per invocation, and each lane
/// banks again on top of that once per step — see `main.rs:180` and
/// `src/dispatch.rs:1651` — so a project with a few lanes running has several
/// processes appending at once, routinely rather than rarely. A `File` opened
/// in append mode makes each individual `write` atomic relative to every
/// other appender — the kernel puts it at the file's current end and moves
/// the end past it as one step — but `writeln!` on it is *two* writes, the
/// line and its trailing newline, and a second appender's write can land
/// between them. One assembled buffer and one `write_all` is what keeps the
/// per-write atomicity the file mode already offers from being split back
/// open by this function.
pub fn append(repo: &Repo, entry: &Entry) -> Result<()> {
    let path = ledger_path(repo);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let mut line = serde_json::to_string(entry).context("serialising a usage entry")?;
    line.push('\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.write_all(line.as_bytes())
        .with_context(|| format!("appending to {}", path.display()))?;
    Ok(())
}

/// [`append`], and a `ledger.write-failed` line in the problem log when it
/// fails, with the entry's task and step when it has them. `None` for a line
/// that was not written, which every caller already reads as "not banked".
///
/// A row that landed also settles `model.unpriced` for its model, here
/// rather than in any one caller, because a lane's spend is banked from
/// several places (a pass, a pause, the headless interrupt, a catch-up sweep)
/// and a condition only the first of them settled would stay open after a
/// priced row from another.
pub fn append_or_say(repo: &Repo, entry: &Entry) -> Option<()> {
    let Err(err) = append(repo, entry) else {
        settle_unpriced(repo, entry);
        return Some(());
    };
    let mut problem = crate::problem_log::Problem::new(
        crate::problem_log::Kind::LedgerWriteFailed,
        format!(
            "a ledger line was not written, so that spend is missing from the CSV: {err:#}. \
             check the permissions and free space of {}",
            ledger_path(repo).display()
        ),
    );
    if !entry.task.is_empty() {
        problem = problem.task(&entry.task);
    }
    if !entry.step.is_empty() {
        problem = problem.step(&entry.step);
    }
    crate::problem_log::append(repo, &problem);
    None
}

/// Opens `model.unpriced` for the model of a row that has no `cost_usd`
/// because no price covers it, and closes it once a row of that model is
/// priced. The condition is keyed by model, so a model that stays unpriced
/// is one line however many rows it has.
fn settle_unpriced(repo: &Repo, entry: &Entry) {
    if entry.model.is_empty() {
        return;
    }
    let fields = [("model".to_string(), entry.model.clone())];
    let priced = crate::models::resolve(&repo.config.models, &entry.model)
        .price
        .is_some();
    match (entry.cost_usd.is_none(), priced) {
        (true, false) => crate::problem_open::raise(
            repo,
            &crate::problem_log::Problem::new(
                crate::problem_log::Kind::ModelUnpriced,
                "no price covers this model, so its rows have no cost_usd — add a [models.\"<glob>\"] price in config.toml",
            )
            .field("model", &entry.model),
        ),
        (false, true) => crate::problem_open::clear(
            repo,
            crate::problem_log::Kind::ModelUnpriced,
            &fields,
        ),
        _ => {}
    }
}

/// Bank one command step run, unless the ledger already holds a line for that
/// run. Answers whether a line was appended.
///
/// The dispatcher reads a finished run's exit code on every pass until the
/// move it chose has landed, and `reap_stale_runs` reads a background run's
/// code on every pass, since no background code routes anywhere. Each read
/// reaches this function, so the run's own id — see [`CommandRun::id`] — is
/// what keeps one run from being banked once per pass.
///
/// A failed append writes `ledger.write-failed`. A caller that reports the
/// failure itself, with a line of its own, asks [`bank_command_run_unsaid`]
/// so one failure is not two lines.
pub fn bank_command_run(repo: &Repo, entry: &Entry) -> bool {
    run_unbanked(repo, entry) && append_or_say(repo, entry).is_some()
}

/// [`bank_command_run`] that says nothing when the append fails.
pub fn bank_command_run_unsaid(repo: &Repo, entry: &Entry) -> bool {
    run_unbanked(repo, entry) && append(repo, entry).is_ok()
}

/// Whether `entry` is a command run the ledger does not hold yet.
fn run_unbanked(repo: &Repo, entry: &Entry) -> bool {
    entry
        .command
        .as_ref()
        .is_some_and(|run| !command_run_banked(repo, &run.id))
}

/// Whether the ledger already holds a line for the command run with this id.
pub fn command_run_banked(repo: &Repo, id: &str) -> bool {
    totals(repo).command_runs.contains(id)
}

/// Every entry, oldest first. A line that will not parse is skipped rather than
/// fatal — one bad line must not cost you the rest of the history.
///
/// For a reader that needs every line: it streams the file, so the text of
/// the ledger is never held beside the entries, and what it returns is the
/// caller's to drop. A reader that asks a narrow question of the same file
/// every second wants [`totals`] instead.
pub fn read(repo: &Repo) -> Result<Vec<Entry>> {
    read_at(&ledger_path(repo))
}

pub fn read_at(path: &Path) -> Result<Vec<Entry>> {
    #[cfg(test)]
    LEDGER_PARSES.with(|parses| parses.set(parses.get() + 1));
    let mut entries = Vec::new();
    match stream_entries(path, 0, |entry| entries.push(entry)) {
        Ok(_) => Ok(entries),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

#[cfg(test)]
thread_local! {
    /// How many times [`read_at`] has parsed a whole ledger on this thread,
    /// for the test that holds one eval load to a single parse.
    static LEDGER_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Store walks made so far on this thread — see [`STORE_WALKS`].
#[cfg(test)]
pub(crate) fn store_walks() -> usize {
    STORE_WALKS.with(|walks| walks.get())
}

/// How many session stores a watched directory pass walks: one for each
/// kind that keeps its transcripts in a store of its own. A load that
/// walks each once makes this many walks, whatever asks about the store.
#[cfg(test)]
pub(crate) fn store_count() -> usize {
    watched_kinds()
        .filter_map(|adapter| adapter.accounting.as_ref())
        .map(|accounting| accounting.sessions_dir)
        .collect::<BTreeSet<_>>()
        .len()
}

/// Whole-ledger parses made so far on this thread — see [`LEDGER_PARSES`].
#[cfg(test)]
pub(crate) fn ledger_parses() -> usize {
    LEDGER_PARSES.with(|parses| parses.get())
}

/// Hand each entry `path` holds from byte `from` to `each`, one line at a
/// time, and answer where the read stopped — measured from what was actually
/// read rather than a separate `stat` taken first, so a writer appending
/// mid-read can never be double-counted or skipped over. `Ok(None)` when the
/// file is shorter than `from`: it was rotated or truncated out from under
/// the offset, which tells [`totals`] to rebuild instead of trusting an offset
/// that no longer means anything.
///
/// A line that will not parse is skipped, as [`read`] always did. Bytes that
/// are not UTF-8 are an error, as they were when the file was read whole.
fn stream_entries(path: &Path, from: u64, each: impl FnMut(Entry)) -> std::io::Result<Option<u64>> {
    stream_entries_counting(path, from, each, &mut 0)
}

/// [`stream_entries`], adding each line it skipped for not parsing to
/// `skipped`, for the reader that tells the problem log.
fn stream_entries_counting(
    path: &Path,
    from: u64,
    mut each: impl FnMut(Entry),
    skipped: &mut u64,
) -> std::io::Result<Option<u64>> {
    use std::io::{BufRead, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    if file.seek(SeekFrom::End(0))? < from {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(from))?;
    let mut reader = std::io::BufReader::new(file);
    let mut line = String::new();
    let mut at = from;
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(Some(at));
        }
        at += n as u64;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Entry>(&line) {
            Ok(entry) => each(entry),
            Err(_) => *skipped += 1,
        }
    }
}

/// Writes `ledger.write-failed` for what a read of the ledger could not use:
/// lines that would not parse, or a file that could not be read.
///
/// Every process that reads the ledger from the top finds the same bad line
/// again: the board, the dispatcher and each lane's `spoolway report`. What
/// was already said is kept in `ledger-unreadable` in the project home, as a
/// count of bad lines, so a full read says only what is more than that and a
/// tail read, which holds only lines appended since, adds its own. A file
/// that could not be read is kept as the largest count, so it is said once
/// until a read works again.
fn note_unreadable(repo: &Repo, skipped: u64, failed: Option<&std::io::Error>, whole: bool) {
    let marker = repo.home().join("ledger-unreadable");
    let said: u64 = std::fs::read_to_string(&marker)
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .unwrap_or(0);
    // The largest count only says that the last read failed. Once a read works
    // nothing is known to have been said about its lines, so any bad line it
    // finds is new, and counting from the marker's value would hide them all.
    let said_lines = if said == u64::MAX && failed.is_none() {
        0
    } else {
        said
    };
    let now = match (failed, whole) {
        (Some(_), _) => u64::MAX,
        (None, true) => skipped,
        (None, false) => said_lines.saturating_add(skipped),
    };
    if now != said {
        let _ = std::fs::write(&marker, now.to_string());
    }
    let sentence = match failed {
        Some(_) if said == u64::MAX => return,
        Some(err) => format!(
            "the ledger could not be read, so its spend reads as zero: {err}. check the \
             permissions of {}",
            ledger_path(repo).display()
        ),
        None if now <= said_lines => return,
        None => format!(
            "{} ledger line(s) did not parse and were left out of every total: fix or \
             delete them in {}",
            now - said_lines,
            ledger_path(repo).display()
        ),
    };
    crate::problem_log::append(
        repo,
        &crate::problem_log::Problem::new(crate::problem_log::Kind::LedgerWriteFailed, sentence),
    );
}

/// What one task has banked at one step, every round of it summed.
#[derive(Debug, Clone, Default)]
struct StepSpend {
    /// Whether a lane's line (not a command run's) was banked here. Decides
    /// whether `output` and `wall_s` are answers or "never paid for".
    lane: bool,
    output: u64,
    wall_s: i64,
    /// `None` until a line carrying a price arrives — a lane nothing could
    /// price adds nothing rather than zero.
    cost_usd: Option<f64>,
}

/// What one task has banked under one group, lanes only.
#[derive(Debug, Clone, Default)]
pub struct GroupSpend {
    pub output: u64,
    pub wall_s: i64,
    pub cost_usd: Option<f64>,
}

/// What one session has banked so far.
///
/// Both the dispatcher, diffing a transcript's cumulative reading against it,
/// and the board, subtracting it from a live reading, ask this. A line with
/// no session is not a lane's and is not kept.
#[derive(Debug, Clone, Default)]
pub struct SessionBanked {
    pub tokens: Tokens,
    /// The part of `tokens` already banked as over a price threshold.
    pub tier_tokens: Tokens,
    pub turns: u32,
    pub cost_usd: f64,
    /// The part of the session's reported total already banked — see
    /// [`Entry::reported_usd`].
    pub reported_usd: f64,
    /// Whether a person's hand line is among them — see
    /// [`LedgerTotals::lane_owns_subagents`].
    pub hand: bool,
}

/// The newest line a run key or a (task, step) pair has banked under a
/// session: enough to resume that session, or to adopt its lane.
#[derive(Debug, Clone)]
pub struct LastLane {
    /// Position in the ledger, so the newest of several steps can be told.
    seq: u64,
    pub kind: String,
    pub session: String,
    pub agent: String,
    pub model: String,
    pub pipeline_version: String,
}

/// The ledger as running totals, built a line at a time and keeping no line.
///
/// Its size follows the number of tasks, steps and sessions the ledger
/// names, never the number of lines: a ledger of a million lines for a
/// hundred tasks costs a hundred tasks' worth of memory. Every question the
/// board and the dispatcher's banking path ask of the ledger is answered
/// here, so none of them scans it.
///
/// A line is counted by [`LedgerTotals::fold`] exactly once. [`totals`]
/// folds only what was appended since its last read, and rebuilds from
/// nothing whenever the file is not a plain append, so the totals cannot
/// drift from the file by a line counted twice.
#[derive(Debug, Clone, Default)]
pub struct LedgerTotals {
    lines: u64,
    steps: HashMap<(String, String), StepSpend>,
    groups: HashMap<(String, String), GroupSpend>,
    sessions: HashMap<String, SessionBanked>,
    /// By [`crate::mux::run_key`] of the line's step and task.
    last_by_run_key: HashMap<String, LastLane>,
    /// By task and step id, for the newest session a prompt already holds.
    last_by_step: HashMap<(String, String), LastLane>,
    command_runs: HashSet<String>,
    trials: HashMap<String, HashSet<String>>,
}

/// What the lanes of one run have spent: output tokens and cost in dollars,
/// summed over the lines stamped at or after the run's start.
///
/// The unattended ceilings are sums over this window. It moves with every
/// run, so it cannot be a total kept per task, and it is not part of
/// [`LedgerTotals`]: only [`LedgerTotals::read_since`] can answer it, and a
/// caller that built its totals any other way has no window to ask.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunWindow {
    pub output: u64,
    pub cost_usd: f64,
}

impl LedgerTotals {
    /// Count one line. The order lines arrive in is the order they were
    /// banked, which "newest" below relies on.
    pub fn fold(&mut self, entry: &Entry) {
        self.lines += 1;
        if let Some(run) = &entry.command {
            self.command_runs.insert(run.id.clone());
        }
        if let Some(trial) = &entry.trial {
            self.trials
                .entry(trial.clone())
                .or_default()
                .insert(entry.task.clone());
        }
        let step = self
            .steps
            .entry((entry.task.clone(), entry.step.clone()))
            .or_default();
        // A command step's run is not a lane. It spent no tokens, and
        // counting it would turn a step never paid for into `Some(0)`.
        if entry.command.is_none() {
            step.lane = true;
            step.output += entry.tokens.output;
            step.wall_s += entry.wall_s;
        }
        if let Some(usd) = entry.cost_usd {
            *step.cost_usd.get_or_insert(0.0) += usd;
        }
        if let Some(group) = &entry.plan
            && entry.command.is_none()
        {
            let spend = self
                .groups
                .entry((entry.task.clone(), group.clone()))
                .or_default();
            spend.output += entry.tokens.output;
            spend.wall_s += entry.wall_s;
            if let Some(usd) = entry.cost_usd {
                *spend.cost_usd.get_or_insert(0.0) += usd;
            }
        }
        if entry.session.is_empty() {
            return;
        }
        let banked = self.sessions.entry(entry.session.clone()).or_default();
        banked.tokens.add(&entry.tokens);
        banked.tier_tokens.add(&entry.tier_tokens);
        banked.turns += entry.turns;
        banked.cost_usd += entry.cost_usd.unwrap_or(0.0);
        banked.reported_usd += entry.reported_usd.unwrap_or(0.0);
        banked.hand |= entry.hand;
        let last = LastLane {
            seq: self.lines,
            kind: entry.kind.clone(),
            session: entry.session.clone(),
            agent: entry.agent.clone(),
            model: entry.model.clone(),
            pipeline_version: entry.pipeline_version.clone(),
        };
        self.last_by_run_key
            .insert(crate::mux::run_key(&entry.step, &entry.task), last.clone());
        self.last_by_step
            .insert((entry.task.clone(), entry.step.clone()), last);
    }

    /// Totals of exactly these lines, in this order.
    #[cfg(test)]
    pub fn from_entries<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> Self {
        let mut totals = Self::default();
        for entry in entries {
            totals.fold(entry);
        }
        totals
    }

    /// Totals of the ledger at `path`, streamed. A ledger that is not there is
    /// nothing banked.
    pub fn read_at(path: &Path) -> Result<Self> {
        let mut totals = Self::default();
        match stream_entries(path, 0, |entry| totals.fold(&entry)) {
            Ok(_) => Ok(totals),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// [`LedgerTotals::read_at`], also summing the [`RunWindow`] of every line
    /// stamped at or after `since` — all of them when it is `None`. Lines with
    /// no task are a person's own sessions, not the run's, and are left out of
    /// the window.
    pub fn read_since(path: &Path, since: Option<&str>) -> Result<(Self, RunWindow)> {
        let mut totals = Self::default();
        let mut window = RunWindow::default();
        match stream_entries(path, 0, |entry| {
            if !entry.task.is_empty() && since.is_none_or(|since| entry.ts.as_str() >= since) {
                window.output += entry.tokens.output;
                window.cost_usd += entry.cost_usd.unwrap_or(0.0);
            }
            totals.fold(&entry);
        }) {
            Ok(_) => Ok((totals, window)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Output tokens banked for `task` at `step`, every round of it summed, or
    /// `None` where the step has never been paid for at all. A command step's
    /// run is not counted.
    pub fn spent_at(&self, task: &str, step: &str) -> Option<u64> {
        let spend = self.step(task, step)?;
        spend.lane.then_some(spend.output)
    }

    /// What `task` has cost at `step`, every round of it summed, or `None`
    /// where nothing banked there carried a price.
    pub fn cost_at(&self, task: &str, step: &str) -> Option<f64> {
        self.step(task, step)?.cost_usd
    }

    /// Seconds the lanes of `task` were busy at `step`, every round of it
    /// summed, or `None` where no lane ever banked there.
    pub fn lane_time_at(&self, task: &str, step: &str) -> Option<i64> {
        let spend = self.step(task, step)?;
        spend.lane.then_some(spend.wall_s)
    }

    fn step(&self, task: &str, step: &str) -> Option<&StepSpend> {
        // The pair is two owned strings in the map, so a borrowed lookup
        // would need a key type of its own for no saving worth having here.
        self.steps.get(&(task.to_string(), step.to_string()))
    }

    /// What `session` has banked, or nothing for a session never banked.
    pub fn session(&self, session: &str) -> SessionBanked {
        self.sessions.get(session).cloned().unwrap_or_default()
    }

    /// Every session banked, for a pass that diffs transcripts against them.
    pub fn sessions(&self) -> &HashMap<String, SessionBanked> {
        &self.sessions
    }

    /// Whether a dispatched lane banks the subagent spend of `session`.
    ///
    /// One rule for every reader of a lane's transcript: the subagents are the
    /// lane's unless the ledger holds a hand line for the session. A session a
    /// person ran by hand is banked by [`sweep_dirs`] with its subagents as
    /// lines of their own, and a dispatched lane can resume it, so folding the
    /// subagents into the lane's line as well would count them twice. The
    /// sweep applies the same test from its side: it banks a subagent exactly
    /// when the parent has a hand line.
    pub fn lane_owns_subagents(&self, session: &str) -> bool {
        !self.sessions.get(session).is_some_and(|banked| banked.hand)
    }

    /// The newest line banked under [`crate::mux::run_key`] `key` that named a
    /// session.
    pub fn last_lane(&self, key: &str) -> Option<&LastLane> {
        self.last_by_run_key.get(key)
    }

    /// The newest line banked for `task` at any of `steps` that named a
    /// session.
    pub fn last_lane_of<'a>(
        &self,
        task: &str,
        steps: impl IntoIterator<Item = &'a str>,
    ) -> Option<&LastLane> {
        steps
            .into_iter()
            .filter_map(|step| self.last_by_step.get(&(task.to_string(), step.to_string())))
            .max_by_key(|last| last.seq)
    }

    /// Lane spend by (task, group), for the board's group totals.
    pub fn groups(&self) -> impl Iterator<Item = (&str, &str, &GroupSpend)> {
        self.groups
            .iter()
            .map(|((task, group), spend)| (task.as_str(), group.as_str(), spend))
    }
}

/// The ledger's totals, cached process-wide and refreshed only past what was
/// already read, exploiting the one thing [`append`] guarantees: the ledger
/// only ever grows, one full line at a time. For a reader that asks the same
/// question every frame — the board, above all — this turns most calls into
/// "did the file get bigger" rather than a re-parse.
///
/// Nothing per line is kept, so the process holds memory that follows the
/// number of tasks. A warm cache that found nothing new hands back a clone of
/// the `Arc`. A call that finds the file grown folds the new lines into the
/// totals in place whenever no caller still holds the previous answer, and
/// into a copy of the totals (never of the lines) when one does.
///
/// Falls back to rebuilding from nothing for anything that is not a plain
/// append: a shorter file (rotated, truncated, gone), an inode that changed
/// under the path (rotated onto a fresh file), or a same-inode file whose
/// length did not grow but whose mtime moved (rewritten in place — a person
/// trimming bad lines while the board is up). That is what keeps a total
/// from carrying a line the file no longer has. Errors read as nothing
/// banked, the same as `read(..).unwrap_or_default()` every caller of this
/// already wrote.
///
/// The one case left unguarded is a same-inode in-place rewrite that also
/// nets *longer* — rare, since editors and `sed -i` write a new inode — and
/// the inode check catches the common shape of it. On Windows there is no
/// inode: [`file_ino`] returns `None`, so `ino == ino` is always true and
/// only the length and mtime checks guard the cache there.
pub fn totals(repo: &Repo) -> std::sync::Arc<LedgerTotals> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<LedgerCache>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    let path = ledger_path(repo);
    let (len_now, mtime_now, ino_now) = ledger_identity(&path);

    let Ok(mut guard) = cache.lock() else {
        return std::sync::Arc::new(LedgerTotals::read_at(&path).unwrap_or_default());
    };
    if let Some(cached) = guard.as_mut()
        && cached.path == path
        && cached.ino == ino_now
    {
        // Nothing moved: same length, same mtime. The existing `Arc` is still
        // the right answer and cloning it costs nothing but a refcount — this
        // is the common case a board sitting idle between passes takes.
        if len_now == cached.len && mtime_now == cached.mtime {
            return std::sync::Arc::clone(&cached.totals);
        }
        // A plain append: strictly longer, and no older than what was cached.
        // The ledger only ever gains whole lines at its end, so every byte
        // before `cached.len` is unchanged and the tail is all that is new.
        if len_now > cached.len
            && mtime_now
                .zip(cached.mtime)
                .is_none_or(|(now, was)| now >= was)
        {
            // Taken out of the cache so a caller that has let go of the
            // previous answer leaves the totals unshared and they are folded
            // in place. A read that fails halfway leaves lines counted that
            // the offset does not cover; the rebuild below then replaces the
            // whole entry rather than keeping them.
            let mut grown = std::mem::take(&mut cached.totals);
            let mut skipped = 0;
            let folded = stream_entries_counting(
                &path,
                cached.len,
                |entry| std::sync::Arc::make_mut(&mut grown).fold(&entry),
                &mut skipped,
            );
            note_unreadable(repo, skipped, folded.as_ref().err(), false);
            if let Ok(Some(len)) = folded {
                cached.totals = grown;
                cached.len = len;
                cached.mtime = mtime_now;
                return std::sync::Arc::clone(&cached.totals);
            }
        }
    }

    // The length is what the read actually consumed, not the `stat` taken
    // before it: a line the dispatcher appends while a multi-megabyte ledger
    // is being parsed is in the totals already, and a shorter recorded
    // length would have the next call fold it again as new tail and carry the
    // duplicate for the life of the process (release review finding 4).
    // The mtime stays the pre-read one — a write that lands between the two
    // costs one full re-read, never a duplicate.
    let mut built = LedgerTotals::default();
    let mut skipped = 0;
    let read = stream_entries_counting(&path, 0, |entry| built.fold(&entry), &mut skipped);
    // A ledger that is not there yet is every new project's first read.
    let unreadable = read
        .as_ref()
        .err()
        .filter(|err| err.kind() != std::io::ErrorKind::NotFound);
    note_unreadable(repo, skipped, unreadable, true);
    let len = read.ok().flatten();
    let (built, len) = match len {
        Some(len) => (built, len),
        None => (LedgerTotals::default(), 0),
    };
    let built = std::sync::Arc::new(built);
    *guard = Some(LedgerCache {
        path,
        len,
        mtime: mtime_now,
        ino: ino_now,
        totals: std::sync::Arc::clone(&built),
    });
    built
}

/// What [`totals`] last read: the totals it folded, the byte offset the next
/// call resumes from, and the file identity that offset is only valid
/// against — the inode and the modification time. A length that did not shrink
/// is not proof the file only grew: it can also have been rewritten in place
/// to the same or a greater length, which leaves the folded prefix wrong
/// (review finding 41).
struct LedgerCache {
    path: PathBuf,
    len: u64,
    mtime: Option<std::time::SystemTime>,
    ino: Option<u64>,
    totals: std::sync::Arc<LedgerTotals>,
}

/// The file's length, modification time and inode in one `stat` — `(0, None,
/// None)` for a file that is not there, which reads as "nothing cached can
/// match" and forces a full read.
fn ledger_identity(path: &Path) -> (u64, Option<std::time::SystemTime>, Option<u64>) {
    match std::fs::metadata(path) {
        Ok(meta) => (meta.len(), meta.modified().ok(), file_ino(&meta)),
        Err(_) => (0, None, None),
    }
}

#[cfg(unix)]
fn file_ino(meta: &std::fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.ino())
}

/// A half-open window `[from, until)` over the ledger.
///
/// Half-open because the alternative is arithmetic on the last second of a day,
/// and every off-by-one in date filtering lives there. `--until 2026-08-31`
/// means the whole of the 31st, which is `< 2026-09-01T00:00`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Window {
    pub from: Option<jiff::Timestamp>,
    pub until: Option<jiff::Timestamp>,
}

impl Window {
    pub fn contains(&self, ts: &str) -> bool {
        let Some(at) = crate::clock::parse_rfc3339(ts) else {
            // A line whose timestamp will not parse cannot be placed in time.
            // Dropping it from every window is the honest answer; keeping it
            // would put it in windows it may not belong to.
            return false;
        };
        self.from.is_none_or(|from| at >= from) && self.until.is_none_or(|until| at < until)
    }
}

/// Parse one end of a window: a duration ago, an absolute local date, or a
/// whole month.
///
/// `30m`, `4h`, `2d6h` are durations back from now. `2026-08-01` is that date
/// in *your* timezone, because a person asking what August cost means their
/// August, not UTC's. `2026-08` is that whole month: the same half-open rule
/// that turns an `until` date into the start of the next day turns an
/// `until` month into the start of the next month, via [`parse_month`].
pub fn parse_instant(raw: &str, end_of_day: bool) -> Result<jiff::Timestamp> {
    let raw = raw.trim();
    if let Ok(date) = jiff::civil::Date::strptime("%Y-%m-%d", raw) {
        // The end of a day is the start of the next one, so that the bound
        // stays half-open and no second of the 31st is lost.
        let date = if end_of_day {
            date.tomorrow().context("date out of range")?
        } else {
            date
        };
        // A midnight that does not exist locally, which daylight saving
        // really does produce, resolves to the instant after the gap: the
        // honest bound. A midnight that happens twice resolves to the first.
        let local = date
            .at(0, 0, 0, 0)
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .context("date out of range")?;
        return Ok(local.timestamp());
    }

    // `YYYY-MM` shaped, so try it as a month before falling to a duration —
    // `parse_month` already knows how to turn one into a window, and reusing
    // it here keeps the "not a real month" errors in one place. The shape
    // check is what keeps every other dashed string — `last-tuesday`,
    // `08-2026`, `2026-8` — out of `parse_month`: without it those would be
    // handed a month-shaped error instead of the duration one they should
    // get, since `parse_month` itself does no shape checking of its own.
    if let Some((year, month)) = raw.split_once('-')
        && year.len() == 4
        && year.bytes().all(|b| b.is_ascii_digit())
        && month.len() == 2
        && month.bytes().all(|b| b.is_ascii_digit())
    {
        let window = parse_month(raw)?;
        return Ok(if end_of_day {
            window.until.expect("parse_month always sets until")
        } else {
            window.from.expect("parse_month always sets from")
        });
    }

    let duration = crate::config::parse_duration(raw).map_err(|err| {
        anyhow::anyhow!("{err}; or give a date as YYYY-MM-DD, or a month as YYYY-MM")
    })?;
    // Saturating: a timestamp reaches back about 12,000 years, and a
    // duration past that means "from the beginning", which is the answer an
    // unbounded `--since` already gets, not an error about a Unix range.
    let back = jiff::SignedDuration::try_from(duration).unwrap_or(jiff::SignedDuration::MAX);
    Ok(jiff::Timestamp::now()
        .checked_sub(back)
        .unwrap_or(jiff::Timestamp::MIN))
}

/// Turn `YYYY-MM` into the window covering that whole calendar month, locally.
pub fn parse_month(raw: &str) -> Result<Window> {
    let raw = raw.trim();
    let (year, month) = raw
        .split_once('-')
        .context("a month is YYYY-MM, for example 2026-08")?;
    let year: i16 = year.parse().context("a month's year is four digits")?;
    let month: i8 = month.parse().context("a month is 01 to 12")?;

    let first = jiff::civil::Date::new(year, month, 1)
        .with_context(|| format!("`{raw}` is not a real month"))?;
    // Adding a month rolls December into January of the next year.
    let next = first
        .checked_add(jiff::Span::new().months(1))
        .context("month out of range")?;

    Ok(Window {
        from: Some(parse_instant(&first.to_string(), false)?),
        until: Some(parse_instant(&next.to_string(), false)?),
    })
}

/// Every project this machine has run spoolway in.
///
/// A ledger lives inside its project, which is right — it is that project's
/// state, and two projects sharing one file would be a coordination problem
/// nobody asked for. The cost of that choice is that nothing knows where the
/// ledgers are, so a question spanning projects cannot be asked at all.
///
/// This is the index that fixes it, and deliberately nothing more: one
/// entry per project, each a home and the checkout it was last registered
/// from — see [`Entry`]. It holds no usage of its own, so it can be
/// deleted at any time and the worst that happens is `--all` forgets every
/// project until each next registers.
pub mod registry {
    use super::*;

    /// `$XDG_STATE_HOME/spoolway/projects.json`, or the default state directory.
    ///
    /// State rather than config: this is something spoolway observed, not
    /// something anyone configured, and it is not worth syncing between
    /// machines — the paths on another machine are not these paths.
    pub fn path() -> Option<PathBuf> {
        let base = match std::env::var_os("XDG_STATE_HOME") {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => home_dir()?.join(".local/state"),
        };
        Some(base.join("spoolway").join("projects.json"))
    }

    /// One project the registry knows about: the home it was last resolved
    /// to, and the checkout it was registered from at the time.
    ///
    /// `home` is the identity a project keeps across an ordinary rename —
    /// the id and label frozen at its first stamp — so it is what
    /// `register` dedupes on; `root` is only a fallback for a home with no
    /// binding of its own to read a current root back out of (a fixture
    /// with no `.git` at all, or a project stamped before this existed).
    /// See the `binding-record` task.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
    struct Entry {
        home: PathBuf,
        root: PathBuf,
    }

    /// Note that `root` is a spoolway project, if it is not already known —
    /// replacing whichever entry was already this same project's, rather
    /// than adding a second one beside it.
    ///
    /// "Same project" is decided by home, not by the literal path: two
    /// roots that resolve to the same `~/.spoolway/<label>-<id>/` are one
    /// project under two names, most often a rename. A root with no
    /// resolvable home (no git repository behind it — every fixture
    /// directory the tests below use) falls back to the home
    /// `project_home` still answers for it (a plain basename), so it still
    /// dedupes rather than growing one entry per call.
    ///
    /// Best-effort throughout: a read-only home, a corrupt index, a racing
    /// dispatcher — none of them are worth failing a command over, because
    /// nothing in the pipeline depends on this file.
    pub fn register(root: &Path) {
        let Some(path) = path() else { return };
        let mut known = list_at(&path);
        let root = root.to_path_buf();
        let Ok(home) = crate::mux::project_home(&root) else {
            return;
        };
        match known.iter().position(|entry| entry.home == home) {
            Some(i) if known[i].root == root => return,
            Some(i) => known[i].root = root,
            None => known.push(Entry {
                home,
                root: root.clone(),
            }),
        }
        known.sort_by(|a, b| a.home.cmp(&b.home));
        // Written whole rather than appended: it is a set, not a log, and a
        // torn write of a few paths costs nothing to rebuild.
        write_at(&path, &known);
    }

    /// Drop the entry whose home is `home` — a dispatcher folder a move
    /// renamed away, which no longer exists. Best-effort like [`register`].
    pub fn forget_home(home: &Path) {
        let Some(path) = path() else { return };
        let known = list_at(&path);
        let kept: Vec<Entry> = known
            .iter()
            .filter(|entry| entry.home != home)
            .cloned()
            .collect();
        if kept.len() != known.len() {
            write_at(&path, &kept);
        }
    }

    /// Known project roots that still look like projects, oldest
    /// registration order aside — a root [`crate::config::setup_dir_in`]
    /// can no longer find a tracked setup for was moved or deleted, and
    /// silently skipping it is better than reporting a total that omits it
    /// without saying so. A home-mode root is not this case even though it
    /// carries no `.spoolway/` of its own: `setup_dir_in` still finds its
    /// setup, in its workspace's `config/`, so it stays listed exactly like
    /// an ordinary repo-mode root does.
    ///
    /// Each entry's root is read fresh off its own home's `project.toml`
    /// when it has one — the binding [`crate::repo::bind`] keeps current
    /// on every ordinary command, not only on a `register` call — falling
    /// back to the root last registered directly for a home with no
    /// binding of its own. This is what lets a renamed checkout stay
    /// listed without a fresh `register(new_root)`: any command run in the
    /// new location already keeps the home's own record current; `list`
    /// only has to trust it instead of its own last-registered guess.
    pub fn list() -> Vec<PathBuf> {
        let Some(path) = path() else {
            return Vec::new();
        };
        list_at(&path)
            .into_iter()
            .map(|entry| {
                crate::repo::binding_at(&entry.home)
                    .map(|(_id, root)| root)
                    .unwrap_or(entry.root)
            })
            .filter(|root| crate::config::setup_dir_in(root).is_dir())
            .collect()
    }

    /// Read `path` as the current `Vec<Entry>` shape, falling back to the
    /// bare `Vec<PathBuf>` shape every registry on disk before
    /// `binding-record` still is — read once, upgraded on the next
    /// `register`, never rewritten just for reading. A root from the old
    /// shape resolves its own home the same way `register` always has;
    /// one with no resolvable home (no git repository behind it, or a
    /// permissions problem) is dropped rather than kept as an entry
    /// nothing could ever look up again.
    ///
    /// An entry whose `home` *and* `root` are both gone from disk is
    /// dropped here too, and the file is rewritten without it — the
    /// registry otherwise only ever grows, since `register` only appends
    /// or replaces and nothing else has ever pruned it. Either path alone
    /// existing is kept: a fixture root with no binding of its own (no
    /// `.git`, so its `home` is never created) is exactly the common case
    /// in the tests below, and a home kept current by `repo::bind` with
    /// its `root` since moved is the renamed-checkout case `list` already
    /// relies on. The write is best-effort, same as `register`'s: a
    /// failure to persist the prune is not worth losing the read over.
    fn list_at(path: &Path) -> Vec<Entry> {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Vec::new();
        };
        let entries = if let Ok(entries) = serde_json::from_str::<Vec<Entry>>(&raw) {
            entries
        } else {
            serde_json::from_str::<Vec<PathBuf>>(&raw)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|root| {
                    let home = crate::mux::project_home(&root).ok()?;
                    Some(Entry { home, root })
                })
                .collect()
        };
        let total = entries.len();
        let live: Vec<Entry> = entries
            .into_iter()
            .filter(|entry| entry.home.exists() || entry.root.exists())
            .collect();
        if live.len() != total {
            write_at(path, &live);
        }
        live
    }

    /// The write half of [`register`] and [`list_at`]'s pruning, shared so
    /// neither has to restate "write the set whole, atomically, best
    /// effort" — see [`register`]'s own comment for why a torn write here
    /// costs nothing to rebuild.
    fn write_at(path: &Path, known: &[Entry]) {
        if let Some(parent) = path.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return;
        }
        if let Ok(body) = serde_json::to_string_pretty(known) {
            let _ = crate::task::write_atomic(path, format!("{body}\n"));
        }
    }

    /// What a project is called on a report: the last component of its path.
    pub fn name_of(root: &Path) -> String {
        root.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.display().to_string())
    }
}

/// Whether this spoolway process is a lane's rather than a person's.
///
/// A lane has no business writing to the project ledger on its own — that is
/// the dispatcher's job, done through `Dispatcher::record_usage` and
/// `bank_lane_at` under the pass's own snapshot — so a command run from
/// inside a lane's own environment takes no part in a [`sweep`] at all,
/// whatever [`crate::dispatch::live_lane_sessions`] would separately have
/// excluded it for. `dispatch::ENV_STEP` is the one fact only a lane's
/// environment carries.
fn in_lane() -> bool {
    std::env::var_os(crate::dispatch::ENV_STEP).is_some_and(|value| !value.is_empty())
}

/// Bank one lane's spend from outside a dispatch pass, appending only what the
/// ledger has not seen yet for its session.
///
/// The one caller is the headless backend's interrupt: it kills the running
/// turn and drops the lane record with nothing left to account for it, so
/// without this the dispatcher's own `lanes.json` entry meets no listed lane
/// on the next pass, is pruned, and `record_usage` never runs for that turn —
/// its tokens lost (review finding 36). The diff against the ledger is what
/// keeps a later `record_usage` for the same carried session from
/// double-counting: it sees this line and adds only what came after.
///
/// `pipeline` and `agent` are left blank — the caller has a lane name and a
/// transcript, not a loaded pipeline — the same blanks a ledger line written
/// before those fields existed carries. `None` when there is nothing to bank:
/// no session, no readable transcript, or a transcript already fully banked.
pub fn bank_lane(repo: &Repo, kind: &str, session: &str, task: &str, step: &str) -> Option<Entry> {
    if session.is_empty() {
        return None;
    }
    // Read before the harvest, never after it — see [`bank_lane_at`].
    let banked_at = jiff::Timestamp::now();
    // The same rule the dispatcher and the board ask, so a change to it
    // reaches this path too.
    let own_subagents = LedgerTotals::read_at(&ledger_path(repo))
        .unwrap_or_default()
        .lane_owns_subagents(session);
    let harvest = harvest(kind, session, &repo.config.models, own_subagents)?;
    bank_lane_from(repo, kind, session, task, step, banked_at, &harvest)
}

/// [`bank_lane`] against an already-read transcript, so the diff-and-append is
/// testable without a home directory full of sessions.
fn bank_lane_from(
    repo: &Repo,
    kind: &str,
    session: &str,
    task: &str,
    step: &str,
    banked_at: jiff::Timestamp,
    harvest: &Harvest,
) -> Option<Entry> {
    let _lock = crate::lock::LedgerLock::acquire(&repo.ledger_lock_file());
    let ledger = read(repo).unwrap_or_default();
    bank_lane_at(
        repo, kind, session, task, step, banked_at, None, &ledger, harvest,
    )
}

/// What a transcript's harvest adds up to that the ledger has not already
/// banked for its session — the arithmetic [`bank_lane_at`] and
/// [`bank_dir_session`] both need, since both are "diff a harvest against
/// every line already banked for this session, and stop if the two already
/// agree". `None` from [`banked_delta`] when they do.
struct Delta {
    model: String,
    tokens: Tokens,
    tier_tokens: Tokens,
    turns: u32,
    cost_usd: Option<f64>,
    reported_usd: Option<f64>,
}

/// The delta itself: every line in `ledger` naming `session` is summed and
/// subtracted from `harvest`'s own totals, and `cost_usd` is the harvest's
/// cost minus what was already banked of it, floored at zero. The harvest has
/// priced every turn already — see [`read_transcript`] — so a cost it lacks
/// stays absent here.
fn banked_delta(session: &str, ledger: &[Entry], harvest: &Harvest) -> Option<Delta> {
    let mut banked = Tokens::default();
    let mut banked_tier = Tokens::default();
    let mut banked_cost = 0.0f64;
    let mut banked_reported = 0.0f64;
    let mut banked_turns = 0u32;
    for entry in ledger {
        if entry.session == session {
            banked.add(&entry.tokens);
            banked_tier.add(&entry.tier_tokens);
            banked_cost += entry.cost_usd.unwrap_or(0.0);
            banked_reported += entry.reported_usd.unwrap_or(0.0);
            banked_turns += entry.turns;
        }
    }

    let tokens = harvest.tokens.since(&banked);
    // The harvest's cost already covers every turn, each priced at its own
    // tier, so it is absent only when some turn had no price. Pricing the
    // delta here would hide that turn behind the last turn's model.
    let cost_usd = harvest.cost_usd.map(|total| (total - banked_cost).max(0.0));
    let reported_usd = harvest
        .reported_usd
        .map(|total| (total - banked_reported).max(0.0));
    if tokens.is_zero() && !reported_spend_moved(cost_usd, reported_usd) {
        return None;
    }
    let model = harvest.model.clone();
    Some(Delta {
        model,
        tokens,
        // Saturating like `tokens`, for the same truncated-transcript reason,
        // and limited to this line's own `tokens`: see [`Tokens::within`].
        tier_tokens: harvest.tier_tokens.since(&banked_tier).within(&tokens),
        turns: harvest.turns.saturating_sub(banked_turns),
        cost_usd,
        reported_usd,
    })
}

/// Whether a delta with no new tokens still has spend worth a line: Claude
/// Code's reported total grew, and the banked cost grows with it. A reported
/// total can move with no new turn — the title call, a classifier decision or a
/// web side call lands after the last turn.
///
/// Both must have moved. A cost that moved on its own is a price table that
/// changed under a transcript already banked, which has never been a reason to
/// append a line; a reported total that moved while the priced turns stayed
/// larger changes no figure. Moved means over a millionth of a dollar: a banked
/// total is a sum of deltas, so subtracting it from the harvest's own sum can
/// leave a remainder around 1e-16 that would otherwise append an empty line on
/// every sweep, and nothing Claude Code reports is that small (a title call is
/// about $0.0002).
pub(crate) fn reported_spend_moved(cost: Option<f64>, reported: Option<f64>) -> bool {
    let moved = |delta: Option<f64>| delta.is_some_and(|usd| usd > 1e-6);
    moved(cost) && moved(reported)
}

/// The diff-and-append behind [`bank_lane_from`], with the ledger already read
/// and [`crate::lock::LedgerLock`] already held.
///
/// Split out so [`sweep`] can catch a settled lane up against the one snapshot
/// it already took, under the one lock it already holds — re-acquiring the
/// ledger lock from inside a `sweep` that holds it would deadlock on the same
/// process.
///
/// `banked_at` becomes the line's `ts`, and the caller must have read it
/// **before** harvesting the transcript — not from a clock read here, after.
/// A record appended between the harvest reaching EOF and a later clock
/// reading would land with a file mtime older than that reading, and
/// [`catch_up_with_facts`] gates a future sweep on exactly that mtime
/// against this line's `ts`: a `ts` chosen after the read would make every
/// later sweep skip the unread tail. Stamping the line no later than the
/// moment the harvest observed the file keeps the mtime of anything it missed
/// **no older** than the line — and the gate reads on a tie, so "no older" is
/// enough for that record to be swept next time.
///
/// `carry` is the session's most recent lane line. Its `pipeline`, `agent`,
/// `plan`, `run`, `trial`, `trial_group`, `routine`, `complexity`, `round` and
/// `pipeline_version` are copied onto the new line, so spend recovered by a
/// sweep lands in the same `spoolway eval` row the lane's own turns did rather
/// than in a pipeline-less one no group owns — and under the version the lane
/// actually ran, not whatever a pipeline file says by the time the sweep runs.
/// `None` for [`bank_lane`]'s caller — the headless interrupt has a lane name
/// and a transcript, not a loaded pipeline — where those fields stay blank the
/// way a line written before they existed carries them, bar `routine` and
/// `complexity`, which are read off the task's own file.
#[allow(clippy::too_many_arguments)]
fn bank_lane_at(
    repo: &Repo,
    kind: &str,
    session: &str,
    task: &str,
    step: &str,
    banked_at: jiff::Timestamp,
    carry: Option<&Entry>,
    ledger: &[Entry],
    harvest: &Harvest,
) -> Option<Entry> {
    let delta = banked_delta(session, ledger, harvest)?;
    // Only read with no line to carry from: see `routine` and `complexity`
    // below.
    let own = match carry {
        Some(_) => None,
        None => repo.task(task).ok(),
    };
    let entry = Entry {
        ts: crate::clock::rfc3339(banked_at),
        task: task.to_string(),
        plan: carry.and_then(|c| c.plan.clone()),
        step: step.to_string(),
        pipeline: carry.map(|c| c.pipeline.clone()).unwrap_or_default(),
        agent: carry.map(|c| c.agent.clone()).unwrap_or_default(),
        kind: kind.to_string(),
        model: delta.model,
        session: session.to_string(),
        round: carry.map(|c| c.round).unwrap_or(0),
        wall_s: 0,
        turns: delta.turns,
        tokens: delta.tokens,
        tier_tokens: delta.tier_tokens,
        cost_usd: delta.cost_usd,
        reported_usd: delta.reported_usd,
        ctx_peak: Some(harvest.ctx_peak),
        // Carried from the line this sweep continues rather than read fresh
        // — the pipeline that ran this lane, not whatever a pipeline file
        // says right now.
        pipeline_version: carry
            .map(|c| c.pipeline_version.clone())
            .unwrap_or_else(default_pipeline_version),
        // The turns swept up here arrived after the lane reported — or after it
        // was killed without reporting — so nothing judged them. A guessed
        // `pass` would put unjudged work in the pass rate.
        outcome: None,
        blocked: false,
        run: carry.and_then(|c| c.run.clone()),
        trial: carry.and_then(|c| c.trial.clone()),
        trial_group: carry.and_then(|c| c.trial_group.clone()),
        // With no line to carry it from — the headless interrupt's bank —
        // the routine is read off the task's own file instead, so a routine
        // copy paused mid-turn still banks a line eval labels by its routine.
        // Only there: a carry is a line already banked for this task, so it
        // already holds whatever the task's file would say.
        routine: match carry {
            Some(c) => c.routine.clone(),
            None => own.as_ref().and_then(|t| t.front.routine.clone()),
        },
        // Carried beside `plan`, so a catch-up line keeps the estimate its
        // lane's own line banked. The headless interrupt's bank reads it off
        // the task's file instead, as `routine` is, so that line is not the
        // one row of the run without it.
        complexity: match carry {
            Some(c) => c.complexity,
            None => own.as_ref().and_then(crate::task::Task::complexity),
        },
        dir: None,
        // Copied like the columns above: a catch-up of a hand session's own
        // line stays a hand line, and [`sweep_dirs`] marks the first one by
        // handing in a carry it has already marked — see [`Entry::hand`].
        hand: carry.is_some_and(|c| c.hand),
        command: None,
        project: String::new(),
    };
    append_or_say(repo, &entry)?;
    Some(entry)
}

/// What the ledger says about one session, for [`catch_up_with_facts`]'s gate
/// and the line it banks.
struct LaneFacts<'a> {
    /// The newest parseable `ts` of any line naming the session.
    last_banked: Option<jiff::Timestamp>,
    /// The session's most recent lane line, whose columns a catch-up line
    /// inherits.
    carry: Option<&'a Entry>,
    /// Whether any line for the session is a hand line — the negation of
    /// [`LedgerTotals::lane_owns_subagents`].
    hand: bool,
}

/// Every session's [`LaneFacts`], from one pass over the ledger.
///
/// A sweep asks the same three questions of each of the ledger's sessions, and
/// asking each by scanning the whole ledger is a scan per session: thousands of
/// sessions over thousands of lines. One pass answers all of them, with the
/// same rules the per-session scans had — a line counts for a session whatever
/// its `kind`, the carry is the last lane line in ledger order, and a line
/// whose `ts` does not parse never sets the gate's watermark.
fn lane_facts(ledger: &[Entry]) -> HashMap<&str, LaneFacts<'_>> {
    let mut facts: HashMap<&str, LaneFacts<'_>> = HashMap::new();
    for entry in ledger {
        let fact = facts.entry(entry.session.as_str()).or_insert(LaneFacts {
            last_banked: None,
            carry: None,
            hand: false,
        });
        if let Some(ts) = crate::clock::parse_rfc3339(&entry.ts)
            && fact.last_banked.is_none_or(|seen| ts > seen)
        {
            fact.last_banked = Some(ts);
        }
        if entry.is_lane() {
            fact.carry = Some(entry);
        }
        fact.hand |= entry.hand;
    }
    facts
}

/// [`catch_up_with_facts`] for one session against a transcript already
/// located, so a test drives it without a home directory full of sessions.
///
/// Groups the whole ledger to answer for one session, which is why only the
/// tests use it: [`sweep`] groups once and calls [`catch_up_with_facts`] for
/// each session instead.
#[cfg(test)]
fn catch_up_settled_lane_at(
    repo: &Repo,
    kind: &str,
    session: &str,
    path: &Path,
    banked_at: jiff::Timestamp,
    ledger: &[Entry],
) -> Option<Entry> {
    let facts = lane_facts(ledger);
    catch_up_with_facts(
        repo,
        kind,
        session,
        path,
        banked_at,
        ledger,
        facts.get(session)?,
        &mut crate::transcript_index::TranscriptIndex::default(),
        "",
    )
}

/// Whether a bank call left the ledger holding all of `harvest`: it appended
/// a line, or [`banked_delta`] finds nothing to add. A bank call returns
/// `None` for both that and a failed append, and only the first may be
/// remembered as settled — the second must be tried again.
fn banked_or_nothing_to_bank(
    banked: &Option<Entry>,
    session: &str,
    ledger: &[Entry],
    harvest: &Harvest,
) -> bool {
    banked.is_some() || banked_delta(session, ledger, harvest).is_none()
}

/// Remember that nothing can be banked from `path` as it looked like `stamp`,
/// because reading it gave no harvest: a session that never had an assistant
/// turn, or a file with no timestamps. The answer follows from the file alone,
/// so it holds for every ledger, and without it such a transcript would be
/// read in full on every load.
///
/// A read that failed gives the same answer. The file then stays unread until
/// its size or time moves, which is the most a failed read could be retried
/// on anyway.
fn remember_nothing_to_bank(
    index: &mut crate::transcript_index::TranscriptIndex,
    path: &Path,
    stamp: Option<crate::transcript_index::Stamp>,
    project: &str,
) {
    if let Some(stamp) = stamp {
        index.record_settled(path, stamp, project, false);
    }
}

/// Catch one settled lane session up to its transcript, given what the
/// ledger already says about it.
#[allow(clippy::too_many_arguments)]
fn catch_up_with_facts(
    repo: &Repo,
    kind: &str,
    session: &str,
    path: &Path,
    banked_at: jiff::Timestamp,
    ledger: &[Entry],
    facts: &LaneFacts<'_>,
    index: &mut crate::transcript_index::TranscriptIndex,
    project: &str,
) -> Option<Entry> {
    // The gate: read the transcript only if it has moved since this session's
    // most recent banked line. `spoolway eval` sweeps on every invocation,
    // and a lane the dispatcher banked at teardown and never
    // touched again has a transcript no newer than that line — re-parsing the
    // largest file in every finished run each time buys nothing. A tie reads:
    // a line banked in the same second the last turn landed is no proof
    // nothing came after it.
    let last_banked = facts.last_banked?;
    // The lane's most recent line, whose columns the catch-up line inherits.
    // Its own `task` and `step` are read back from it too — a settled lane
    // knows which task it belonged to only through what it was banked as.
    let carry = facts.carry?;
    // See [`LedgerTotals::lane_owns_subagents`]: a hand session's subagents are the sweep's.
    let subagents_are_ours = !facts.hand;
    let touched = if subagents_are_ours {
        // A subagent can finish after the root transcript's last write, so its
        // file moves the gate too.
        lane_touched_at(path, session)
    } else {
        touched_at(path)
    };
    let moved =
        touched.is_some_and(|at| jiff::Timestamp::try_from(at).is_ok_and(|at| at >= last_banked));
    if !moved {
        return None;
    }

    // A transcript that moved after its last line but added no spend is
    // otherwise read in full on every sweep: nothing is banked, so the gate
    // above never advances. The stamp is the newest change of the root file
    // and its subagents, taken before either is read.
    let stamp = touched
        .zip(std::fs::metadata(path).ok())
        .and_then(|(at, meta)| crate::transcript_index::Stamp::new(meta.len(), at));
    if let Some(stamp) = stamp
        && index.settled(path, stamp, project, true)
    {
        return None;
    }

    let harvest = if subagents_are_ours {
        harvest_lane_file(kind, session, path, &repo.config.models)?
    } else {
        harvest_file(kind, path, &repo.config.models)?
    };
    let banked = bank_lane_at(
        repo,
        kind,
        session,
        &carry.task,
        &carry.step,
        banked_at,
        Some(carry),
        ledger,
        &harvest,
    );
    if let Some(stamp) = stamp
        && banked_or_nothing_to_bank(&banked, session, ledger, &harvest)
    {
        // A lane being caught up has a line in the ledger by construction.
        index.record_settled(path, stamp, project, true);
    }
    banked
}

/// Catch the settled lane sessions this ledger names up to their transcripts,
/// and answer the ledger the caller goes on to use: every line it holds, the
/// ones this sweep appended included, so the caller does not parse the file a
/// second time.
///
/// Through [`catch_up_with_facts`], one line for the turns that landed in a
/// lane's transcript after the dispatcher tore it down. A lane
/// [`crate::dispatch::live_lane_sessions`] still names is left out — it is the
/// dispatcher's to bank at teardown — and a lane whose transcript has not
/// moved since its last banked line is not even read. A session is skipped
/// when its `kind` carries no accounting row — one spoolway never knew, or a
/// kind whose row was removed under a ledger that still holds its old lines —
/// since there is then no transcript format to read it back in.
///
/// Idempotent: [`catch_up_with_facts`] banks only the delta since this
/// session was last banked, and the read is gated on the transcript's mtime
/// as well.
///
/// This project's ledger only. A `--all` read spans projects, but writing to
/// another project's ledger from a command run here is not something a read
/// should ever do.
///
/// `listing` is the walk of the store the load shares between this sweep and
/// its session reads. `cancelled` is asked before the lock is taken, between
/// sessions and before each store the directory pass walks, never inside an
/// append, so a sweep that is told to stop leaves the ledger as whole as a
/// finished one and lets go of the lock after at most the session or the store
/// walk it is in.
///
/// `None` when the caller has to read the ledger itself: the sweep was
/// cancelled, ran in a lane, could not take the ledger lock, or could not read
/// the ledger, and a read of its own reports why.
pub fn sweep(
    repo: &Repo,
    listing: &mut StoreListing,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<Entry>> {
    sweep_inner(repo, listing, cancelled).and_then(|(_, ledger)| ledger)
}

/// The sweep itself, answering what it appended and the ledger as it stands
/// after — see [`sweep`].
fn sweep_inner(
    repo: &Repo,
    listing: &mut StoreListing,
    cancelled: &dyn Fn() -> bool,
) -> Option<(Vec<Entry>, Option<Vec<Entry>>)> {
    if in_lane() || cancelled() {
        return None;
    }

    // One lock and one read for the whole sweep, held across every append so
    // a command racing this one still banks only its own delta.
    //
    // A sweep over many large transcripts can outlast [`LedgerLock::WAIT`]
    // without having stalled, so this defers on a lock it cannot take rather
    // than sweeping unlocked and risking the double-bank the lock exists to
    // prevent: the holder is running this exact catch-up, and the next
    // `eval` re-runs it.
    let Ok(_lock) = crate::lock::LedgerLock::acquire(&repo.ledger_lock_file()) else {
        return None;
    };
    let (ledger, readable) = match read(repo) {
        Ok(ledger) => (ledger, true),
        Err(_) => (Vec::new(), false),
    };
    // The lanes a dispatcher still owns. Their spend is banked at teardown and
    // diffed against the snapshot `record_usage` read once at the top of the
    // pass, so a catch-up line appended here would be banked a second time
    // then — see [`crate::dispatch::live_lane_sessions`].
    let live = crate::dispatch::live_lane_sessions(repo);

    let mut lane_seen: HashSet<(&str, &str)> = HashSet::new();
    let mut lane_sessions: Vec<(&str, &str)> = Vec::new();
    for entry in &ledger {
        if entry.session.is_empty() || !entry.is_lane() {
            continue;
        }
        // A kind with no accounting row has no transcript to catch up to —
        // including one whose row was removed under a ledger that still
        // carries its old lines.
        if kind(&entry.kind).is_none() {
            continue;
        }
        let key = (entry.kind.as_str(), entry.session.as_str());
        if !live.contains(&entry.session) && lane_seen.insert(key) {
            lane_sessions.push(key);
        }
    }

    let facts = lane_facts(&ledger);
    let home = home_dir();
    // One walk of each kind's store, however many sessions the ledger names.
    // A kind stored in a home of its own per session has no id to read off a
    // filename, so it is looked up per session below, as it always was.
    let mut by_kind: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (kind_name, session) in &lane_sessions {
        by_kind.entry(kind_name).or_default().push(session);
    }
    let located: HashMap<&str, BTreeMap<String, PathBuf>> = match &home {
        Some(home) => by_kind
            .into_iter()
            .map(|(kind_name, sessions)| {
                (
                    kind_name,
                    lane_session_files_in(home, kind_name, sessions.into_iter(), listing),
                )
            })
            .collect(),
        None => HashMap::new(),
    };

    let mut index = crate::transcript_index::TranscriptIndex::load();
    let project = ledger_path(repo).to_string_lossy().into_owned();
    let mut appended = Vec::new();
    for (kind_name, session) in lane_sessions {
        if cancelled() {
            break;
        }
        let path = match located.get(kind_name).and_then(|found| found.get(session)) {
            Some(path) => path.clone(),
            // Not found by the one walk: either the transcript is not on
            // disk, or the kind is of the `OwnHome` shape, which that walk
            // cannot index and which keeps its own per-session lookup.
            None if is_own_home(kind_name) => match session_file(kind_name, session) {
                Some(path) => path,
                None => continue,
            },
            None => continue,
        };
        let Some(fact) = facts.get(session) else {
            continue;
        };
        index.mark_seen(&path);
        // Taken before the gate and the harvest read the file — see
        // [`bank_lane_at`] for why a stamp chosen after the read loses a
        // racing tail.
        let banked_at = jiff::Timestamp::now();
        if let Some(entry) = catch_up_with_facts(
            repo, kind_name, session, &path, banked_at, &ledger, fact, &mut index, &project,
        ) {
            appended.push(entry);
        }
    }
    // A sweep told to stop during the lane loop stops here, before the
    // directory pass reads the ledger again and walks a store under the lock,
    // work whose result nobody will use.
    if cancelled() {
        return None;
    }
    appended.extend(sweep_dirs(
        repo, &ledger, &live, &mut index, &project, listing, cancelled,
    ));
    // Not saved when cancelled: `sweep_dirs` has marked a store as walked
    // before it has seen every transcript in it, and the index forgets what a
    // walked store did not show it.
    if cancelled() {
        return None;
    }
    index.save();
    // What the ledger holds now is what it held at the read above plus what
    // this sweep appended, so the caller never parses the file a second time.
    // A line another process appended since is left to the next load, as one
    // appended just after a load always was.
    let ledger = readable.then(|| {
        let mut ledger = ledger;
        ledger.extend(appended.iter().cloned());
        ledger
    });
    Some((appended, ledger))
}

/// Catch every session that ran inside a watched directory, or inside one of
/// this project's own worktrees — see [`crate::config::Config::watch_roots`]
/// and [`crate::repo::Repo::worktree_root`] — up to its transcript, the same job
/// [`sweep`] does for a settled lane above, over a population that never
/// dispatched at all.
///
/// A session already carrying a lane line anywhere in the ledger is skipped
/// outright, even if its own `cwd` happens to sit under a watched root or a
/// worktree: [`crate::mux`] cuts a lane's worktree outside every checkout, so
/// the two populations do not overlap in the ordinary case, but a watched
/// root may be anything a project names, and a session banked once must
/// never be banked twice under a different name. That includes a session
/// this same function banked on an earlier sweep: a hand session found in a
/// task's worktree is banked below through [`bank_lane_at`] — the same call
/// [`catch_up_with_facts`] makes for a settled lane — which makes
/// [`Entry::is_lane`] true for it from then on, so the very check just
/// described is what keeps a later sweep from banking it a second time as a
/// directory line instead.
///
/// A subagent transcript follows its parent session, which is told from
/// the transcript's own path (see [`parent_of_transcript`]):
///
/// - Parent is a hand session in a task's worktree — a line marked
///   [`Entry::hand`], already in the ledger or banked earlier in this same
///   sweep — so the subagent is banked beside it: same task, same step,
///   same run, carried from the parent's most recent line. The ledger only
///   has the hand parent once a sweep has banked it, and a subagent it
///   starts after that sweep must still land on its row; sweeping every
///   root transcript before any subagent is what lets one started before
///   the parent's first sweep take the same road.
/// - Parent is a dispatched lane, live or already carrying a lane line: the
///   subagent is left out. Its spend is banked on the lane's own line by
///   [`harvest_lane_file`], so banking it here as well would count it twice.
/// - Anything else, a subagent of an ordinary directory session most often,
///   is classified by its own `cwd` like any other session, and
///   [`crate::eval`] folds a directory one onto its parent's row at read
///   time.
///
/// `live` is the same set [`sweep`]'s own lane loop skips, and for the same
/// reason: a lane in its first round has no ledger line yet to be caught by
/// the check above, and `watch.dirs` accepts a bare `~`, so a lane's
/// worktree under `~/.spoolway/<project>/worktrees/` can sit inside a
/// watched root even though the two populations do not overlap in the
/// ordinary case. Banking it here would be banked a second time at teardown,
/// against the snapshot `record_usage` already took.
fn sweep_dirs(
    repo: &Repo,
    ledger: &[Entry],
    live: &HashSet<String>,
    index: &mut crate::transcript_index::TranscriptIndex,
    project: &str,
    listing: &mut StoreListing,
    cancelled: &dyn Fn() -> bool,
) -> Vec<Entry> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    let roots = repo.config.watch_roots(&repo.root);
    if roots.is_empty() {
        return Vec::new();
    }
    let task_roots = task_worktree_roots(repo);
    let extra_worktrees = known_worktrees(repo);
    // The worktree root itself, next to `extra_worktrees` — a directory
    // under it that no task's own recorded path or recomputed name matches
    // (a deleted task, or one cut under a naming scheme neither of those
    // covers) is still found this way, even once removed: this is a string
    // prefix test against the transcript's own recorded `cwd`, never a check
    // that the directory still exists.
    let wt_root = repo.worktree_root();

    let mut lane_sessions: HashSet<&str> = HashSet::new();
    // The most recent line of each hand session in a task's worktree — the
    // carry a subagent of that session is banked with. The ledger is in
    // append order, so the last one seen is the most recent.
    let mut hand_lines: BTreeMap<String, Entry> = BTreeMap::new();
    // The most recent directory line already banked for a session, if any —
    // its `ts` is the mtime gate's watermark and its `dir` is reused rather
    // than re-read off the transcript every sweep.
    let mut dir_lines: BTreeMap<&str, (jiff::Timestamp, &str)> = BTreeMap::new();
    // The sessions this ledger has any line for, which is what the index asks
    // before it believes a transcript was banked: see
    // [`crate::transcript_index::TranscriptIndex::settled`].
    let mut with_lines: HashSet<&str> = HashSet::new();
    // The tasks a lane has banked a line for, which a session in a task's
    // worktree needs before it can be given a step. The rule is
    // [`task_step_at`]'s own: any lane line with a readable `ts`, whether or
    // not it names a session, since a ledger from an older release holds
    // lane lines with none.
    let mut lane_tasks: HashSet<&str> = HashSet::new();
    for entry in ledger {
        if entry.is_lane() && crate::clock::parse_rfc3339(&entry.ts).is_some() {
            lane_tasks.insert(&entry.task);
        }
        if entry.session.is_empty() {
            continue;
        }
        with_lines.insert(&entry.session);
        if entry.is_lane() {
            lane_sessions.insert(&entry.session);
            if entry.hand {
                hand_lines.insert(entry.session.clone(), entry.clone());
            }
            continue;
        }
        let Some(dir) = entry.dir.as_deref() else {
            continue;
        };
        let Some(ts) = crate::clock::parse_rfc3339(&entry.ts) else {
            continue;
        };
        dir_lines
            .entry(entry.session.as_str())
            .and_modify(|(seen, seen_dir)| {
                if ts > *seen {
                    *seen = ts;
                    *seen_dir = dir;
                }
            })
            .or_insert((ts, dir));
    }

    let mut appended = Vec::new();
    for adapter in watched_kinds() {
        // The walk of a store is the longest stretch this pass holds the
        // ledger lock without a session to check between.
        if cancelled() {
            return appended;
        }
        let mut candidates = dir_candidates(&home, adapter, listing);
        // Every transcript under this store is passed to `mark_seen` below, so
        // the index may forget the paths under it that it no longer finds.
        if let Some(accounting) = &adapter.accounting {
            index.mark_walked(&home.join(accounting.sessions_dir));
        }
        // Root transcripts first, subagents after — a stable sort, so the
        // walk's own order holds within each. See this function's own doc on
        // why a subagent needs its parent classified before it.
        candidates.sort_by_key(|(_, path)| parent_of_transcript(path).is_some());
        for (session, path) in candidates {
            if cancelled() {
                return appended;
            }
            index.mark_seen(&path);
            if lane_sessions.contains(session.as_str()) || live.contains(&session) {
                continue;
            }

            // Taken before the gate and the harvest below read the file, and
            // for the same reason [`catch_up_with_facts`]'s caller does — see
            // [`bank_lane_at`]'s own paragraph on why a stamp chosen after
            // the read would make a future sweep's mtime gate skip a tail
            // that landed during this harvest.
            let banked_at = jiff::Timestamp::now();
            let known = dir_lines.get(session.as_str()).copied();
            // Taken before anything below opens the file, so a line that lands
            // during the read leaves a stamp the next sweep sees as changed.
            let stamp = crate::transcript_index::Stamp::of(&path);
            let has_line = with_lines.contains(session.as_str());
            if let Some(stamp) = stamp
                && index.settled(&path, stamp, project, has_line)
            {
                continue;
            }
            if let Some((last_banked, _)) = known {
                let moved = touched_at(&path).is_some_and(|at| {
                    jiff::Timestamp::try_from(at).is_ok_and(|at| at >= last_banked)
                });
                if !moved {
                    continue;
                }
            }

            // A session already banked as a directory line is diffed against
            // its own known root, exactly as before — it can never turn out
            // to be a task's worktree on a later sweep, since a task's own
            // worktree is never a `dir` line's root (see this function's own
            // doc), so there is nothing new to classify here.
            if let Some((_, dir)) = known {
                let Some(harvest) = harvest_file(adapter.kind, &path, &repo.config.models) else {
                    remember_nothing_to_bank(index, &path, stamp, project);
                    continue;
                };
                let banked = bank_dir_session(
                    repo,
                    adapter.kind,
                    &session,
                    dir,
                    banked_at,
                    ledger,
                    &harvest,
                );
                if let Some(stamp) = stamp
                    && banked_or_nothing_to_bank(&banked, &session, ledger, &harvest)
                {
                    index.record_settled(&path, stamp, project, true);
                }
                appended.extend(banked);
                continue;
            }

            // A subagent's own spend belongs to whichever session started
            // it, and a lane's subagent transcripts sit under that lane's
            // own worktree the same as anything typed by hand there. A
            // subagent of a hand session is banked beside its parent below.
            // A subagent of a dispatched lane is skipped, because
            // [`harvest_lane_file`] banks it on the lane's own line and a
            // second line here would count it twice. Read off the path in
            // hand, never looked up by id: that lookup walks every
            // transcript on the machine, and a session outside every root
            // reaches this line on every sweep. See this function's own doc.
            if let Some(parent) = parent_of_transcript(&path) {
                if let Some(carry) = hand_lines.get(&parent) {
                    let Some(harvest) = harvest_file(adapter.kind, &path, &repo.config.models)
                    else {
                        remember_nothing_to_bank(index, &path, stamp, project);
                        continue;
                    };
                    let banked = bank_lane_at(
                        repo,
                        adapter.kind,
                        &session,
                        &carry.task,
                        &carry.step,
                        banked_at,
                        Some(carry),
                        ledger,
                        &harvest,
                    );
                    if let Some(stamp) = stamp
                        && banked_or_nothing_to_bank(&banked, &session, ledger, &harvest)
                    {
                        index.record_settled(&path, stamp, project, has_line || banked.is_some());
                    }
                    appended.extend(banked);
                    continue;
                }
                if lane_sessions.contains(parent.as_str()) || live.contains(&parent) {
                    continue;
                }
            }

            // The directory a transcript ran in never changes, so the index
            // answers it for as long as the file looks as it did when read.
            //
            // One handle serves the directory read and everything after it,
            // so a transcript the index has not met is opened once even when
            // it turns out to be a watched one that must be read in full.
            let mut opened: Option<std::fs::File> = None;
            let cwd = match stamp.and_then(|stamp| index.dir(&path, stamp)) {
                Some(cwd) => cwd,
                None => {
                    let Some((cwd, file)) = transcript_cwd_open(&path) else {
                        continue;
                    };
                    opened = Some(file);
                    if let Some(stamp) = stamp {
                        index.record_dir(&path, stamp, &cwd);
                    }
                    cwd
                }
            };

            // A task's own worktree wins over every other match: its spend
            // belongs on that task's own step, not on the project row a
            // watched root or a bare `git worktree list` entry would give it.
            if let Some(task_id) = matching_task_worktree(&cwd, &task_roots) {
                // No lane line has ever been banked for this task, so there
                // is nothing yet to carry the pipeline, agent and run from —
                // try again once the lane itself has banked at least one
                // line. Asked before the file is opened, and nothing is
                // remembered: the transcript will not have changed when the
                // line lands, yet it must then be read.
                if !lane_tasks.contains(task_id) {
                    continue;
                }
                let Some(started_at) = open_once(&mut opened, &path)
                    .and_then(session_span_in)
                    .map(|(first, _)| first)
                else {
                    remember_nothing_to_bank(index, &path, stamp, project);
                    continue;
                };
                let Some((step, carry)) = task_step_at(repo, ledger, task_id, started_at) else {
                    continue;
                };
                let Some(harvest) = harvest_file_in(
                    adapter.kind,
                    &path,
                    &repo.config.models,
                    open_once(&mut opened, &path),
                ) else {
                    remember_nothing_to_bank(index, &path, stamp, project);
                    continue;
                };
                // Marked here, on the carry, since the task's own line it
                // was copied from is a dispatched lane's — see
                // [`Entry::hand`].
                let carry = Entry {
                    hand: true,
                    command: None,
                    ..carry.clone()
                };
                let banked = bank_lane_at(
                    repo,
                    adapter.kind,
                    &session,
                    task_id,
                    &step,
                    banked_at,
                    Some(&carry),
                    ledger,
                    &harvest,
                );
                if let Some(stamp) = stamp
                    && banked_or_nothing_to_bank(&banked, &session, ledger, &harvest)
                {
                    index.record_settled(&path, stamp, project, has_line || banked.is_some());
                }
                if let Some(entry) = banked {
                    hand_lines.insert(session.clone(), entry.clone());
                    appended.push(entry);
                }
                continue;
            }

            // Not a task's worktree: an ordinary watched root, a directory
            // under the worktree root no task's own path names, or a
            // worktree `git worktree list` names that no task owns. Either
            // way it has no task or step of its own, so it is banked on the
            // project root's own row — the directory table has no row for a
            // worktree by itself, only for what watches it.
            let under_project_worktrees =
                cwd.starts_with(&wt_root) || matching_root(&cwd, &extra_worktrees).is_some();
            let root = match matching_root(&cwd, &roots) {
                Some(root) => Some(root),
                None if under_project_worktrees => roots.first().cloned(),
                None => None,
            };
            let Some(root) = root else {
                continue;
            };

            let Some(harvest) = harvest_file_in(
                adapter.kind,
                &path,
                &repo.config.models,
                open_once(&mut opened, &path),
            ) else {
                remember_nothing_to_bank(index, &path, stamp, project);
                continue;
            };
            let banked = bank_dir_session(
                repo,
                adapter.kind,
                &session,
                &root.to_string_lossy(),
                banked_at,
                ledger,
                &harvest,
            );
            if let Some(stamp) = stamp
                && banked_or_nothing_to_bank(&banked, &session, ledger, &harvest)
            {
                index.record_settled(&path, stamp, project, has_line || banked.is_some());
            }
            appended.extend(banked);
        }
    }
    appended
}

/// Every task's own worktree — its recorded [`crate::task::Frontmatter::worktree_path`]
/// where one is still on file, or else both directory names
/// [`crate::mux::cut_worktree`]'s callers could have cut it under — over
/// every task this project still queues and every one it has already
/// archived, paired with the task's id.
///
/// The recorded path is trusted first and alone whenever it exists: it is
/// exactly what git was told to cut, under whichever naming scheme was live
/// that day, and it is never cleared when a task is archived — see
/// `Dispatcher::clean_up` — so this still answers correctly for a task
/// finished, and its worktree removed, long ago. Only a task with no
/// recorded path — cleared by a self-heal check, or never dispatched under a
/// build that wrote one — falls back to recomputing both shapes
/// [`crate::mux::worktree_root`] could have named it: `task.id()` for a task an
/// earlier release grouped into a shared tab, `branch_slug(branch)` for every
/// task cut since.
fn task_worktree_roots(repo: &Repo) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut collect = |tasks: Vec<crate::task::Task>| {
        for task in tasks {
            if let Some(recorded) = task.front.worktree_path.clone() {
                out.push((recorded, task.id().to_string()));
                continue;
            }
            let root = repo.worktree_root();
            let branch = task
                .front
                .branch
                .clone()
                .unwrap_or_else(|| crate::task::default_branch(task.id()));
            out.push((root.join(task.id()), task.id().to_string()));
            out.push((
                root.join(crate::mux::branch_slug(&branch)),
                task.id().to_string(),
            ));
        }
    };
    collect(repo.tasks().unwrap_or_default());
    // The archived tasks come from the archive index, which holds the three
    // fields read here, so no archived file is opened. Sorted by id, the
    // order a listing of the folder gave.
    let mut indexed = crate::archive_index::read(repo);
    indexed.sort_by(|a, b| a.id.cmp(&b.id));
    let archive_dir = repo.archive_dir();
    collect(
        indexed
            .iter()
            .map(|entry| entry.to_task(&archive_dir))
            .collect(),
    );
    out
}

/// The most specific task worktree `cwd` sits under, by task id — the same
/// longest-match rule [`matching_root`] uses, over a population that also
/// carries the task each root belongs to.
fn matching_task_worktree<'a>(cwd: &Path, roots: &'a [(PathBuf, String)]) -> Option<&'a str> {
    roots
        .iter()
        .filter(|(root, _)| !root.as_os_str().is_empty() && cwd.starts_with(root))
        .max_by_key(|(root, _)| root.as_os_str().len())
        .map(|(_, id)| id.as_str())
}

/// Every worktree `git worktree list` names right now, repo root included —
/// read fresh on every sweep rather than cached, since this is exactly the
/// population a task's own recorded path cannot stand in for: a worktree
/// nothing here ever dispatched, so no task frontmatter names it at all.
/// Empty, quietly, wherever `git` cannot answer — a checkout this is run
/// against in a test fixture with no real repository behind it, most often.
fn known_worktrees(repo: &Repo) -> Vec<PathBuf> {
    let Ok(listing) = repo.git(&["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    listing
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(|p| PathBuf::from(p.trim()))
        .collect()
}

/// The step a task's worktree was on at `at`, and the lane line to carry the
/// new hand session's pipeline, agent, plan, run and round from.
///
/// A lane's own ledger line is stamped when the step it describes is
/// reported or torn down — see `dispatch::record_usage` — not when that step
/// starts, so the step live at `at` is not the most recent line *before* it;
/// it is named by the next one, the earliest line for this task with
/// `ts >= at`. A session opened during `implement` and caught by this sweep
/// only after `implement` reported is found this way, on `implement`, not on
/// whatever ran after it.
///
/// When no such line exists yet — the sweep runs while that later step is
/// still in progress, with nothing reported for it at all — the task's own
/// file is what is left to answer with; see [`held_or_current_step`]. Falls
/// back to the carry's own step if even that fails — the task's file is
/// gone, or unreadable, or held with no step on record — which is the step
/// that banked last, and a lane held mid-step banks its line when it is
/// held.
///
/// The carry itself is always the task's most recent lane line overall,
/// whichever step that was banked for: the run, pipeline, agent and plan
/// it names hold for the whole life of one worktree, not per step, so the
/// freshest line answers for them regardless of which step's line answers
/// for `at`. `None` only when the task has no lane line in `ledger` at all —
/// nothing to carry those columns from.
fn task_step_at<'a>(
    repo: &Repo,
    ledger: &'a [Entry],
    task_id: &str,
    at: jiff::Timestamp,
) -> Option<(String, &'a Entry)> {
    let mut lines: Vec<(jiff::Timestamp, &Entry)> = ledger
        .iter()
        .filter(|entry| entry.task == task_id && entry.is_lane())
        .filter_map(|entry| crate::clock::parse_rfc3339(&entry.ts).map(|ts| (ts, entry)))
        .collect();
    lines.sort_by_key(|(ts, _)| *ts);

    let carry = lines.last().map(|(_, entry)| *entry)?;
    let step = lines
        .iter()
        .find(|(ts, _)| *ts >= at)
        .map(|(_, entry)| entry.step.clone())
        .or_else(|| held_or_current_step(repo, task_id))
        .unwrap_or_else(|| carry.step.clone());
    Some((step, carry))
}

/// The step a task is on right now, read off its file: its `stage`, unless
/// that is one of [`crate::pipeline::RESERVED`] — `paused`, `blocked`,
/// `hook_failed`, `queued`, `done` — none of which is the step a person
/// opening an agent in its worktree is working on. A held task names that
/// step in `paused_at`, `parked_from` or `blocked_from`; the first that
/// names a step is it, and `None` when none does. Banked under the hold's own name
/// instead, a session opened while a lane was paused — the ordinary way a
/// person ends up fixing something by hand — would sit on a `paused` row of
/// its own in `spoolway eval --by step`, and stay there, since later
/// catch-ups copy the step from that first line.
///
/// A staffed `blocked` step is a step too, but its own lane banks a line
/// under `blocked` once it reports, and a session opened before then is
/// answered by that line, not by this; mid-step, the step it stands in for
/// is the nearest honest answer.
fn held_or_current_step(repo: &Repo, task_id: &str) -> Option<String> {
    let front = repo.task(task_id).ok()?.front;
    let is_step = |step: &String| !crate::pipeline::RESERVED.contains(&step.as_str());
    if is_step(&front.stage) {
        return Some(front.stage);
    }
    [front.paused_at, front.parked_from, front.blocked_from]
        .into_iter()
        .flatten()
        .find(is_step)
}

/// The kinds whose transcripts a directory sweep can walk at all: a kind
/// enumerable by [`FileShape::Exact`] or [`FileShape::AfterUnderscore`],
/// where the session id is read straight off the filename. Not
/// [`FileShape::OwnHome`] — codex's home has no working directory in it, only
/// a date shard of codex's own choosing, so there is no `cwd` to match a
/// watched root against; see the task's own non-goals.
fn watched_kinds() -> impl Iterator<Item = &'static crate::agent::Adapter> {
    crate::agent::ADAPTERS.iter().filter(|adapter| {
        matches!(
            adapter.accounting.as_ref().map(|a| a.store),
            Some(Store::Transcript(
                FileShape::Exact | FileShape::AfterUnderscore
            ))
        )
    })
}

/// Every transcript under `home` for `adapter`'s session store, paired with
/// the session id its filename carries — the same two [`FileShape`] rules
/// [`session_file_in`] matches by, read the other way round: there the id is
/// known and the file is searched for, here the file is found by the walk and
/// the id is read back out of its name.
fn dir_candidates(
    home: &Path,
    adapter: &crate::agent::Adapter,
    listing: &mut StoreListing,
) -> Vec<(String, PathBuf)> {
    let Some(accounting) = &adapter.accounting else {
        return Vec::new();
    };
    let Store::Transcript(shape) = accounting.store;
    let root = home.join(accounting.sessions_dir);
    let mut found = Vec::new();
    for (_, path) in listing.under(&root) {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let session = match shape {
            FileShape::Exact => Some(stem.into_owned()),
            FileShape::AfterUnderscore => stem.rsplit_once('_').map(|(_, id)| id.to_string()),
            FileShape::OwnHome { .. } => None,
        };
        if let Some(session) = session {
            found.push((session, path.clone()));
        }
    }
    found
}

/// The working directory a transcript's records were written from, off the
/// cheapest read that can answer it, and the file it opened to answer it, so a
/// caller that goes on to read the same transcript does not open it a second
/// time.
///
/// The field is carried verbatim on (nearly) every record a lane-capable kind
/// writes, so the first line that has it is read and the rest of a
/// transcript that can run to tens of megabytes is never touched — the same
/// one-line cost [`last_record`] pays for a different question.
fn transcript_cwd_open(path: &Path) -> Option<(PathBuf, std::fs::File)> {
    note_transcript_open();
    let mut reader = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut line = Vec::new();
    loop {
        line.clear();
        if std::io::BufRead::read_until(&mut reader, b'\n', &mut line).ok()? == 0 {
            return None;
        }
        // A line that will not even read as UTF-8 is skipped like any other
        // unparseable one — see [`read_transcript`]'s own `filter_map`.
        // Returning out of the whole search on the first bad byte would make
        // a transcript unbankable on every sweep for a reason indistinguishable
        // from having no `cwd` at all.
        let Ok(text) = std::str::from_utf8(&line) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        if let Some(cwd) = value.get("cwd").and_then(|c| c.as_str()) {
            return Some((PathBuf::from(cwd), reader.into_inner()));
        }
    }
}

/// The handle in `opened`, opening `path` first when nothing has yet.
///
/// A candidate in [`sweep_dirs`] is read for its directory, then for its
/// session span, then for its spend. Each used to open the file on its own;
/// they now share this one handle, so a transcript costs one open however
/// many of them it needs.
fn open_once<'a>(
    opened: &'a mut Option<std::fs::File>,
    path: &Path,
) -> Option<&'a mut std::fs::File> {
    if opened.is_none() {
        note_transcript_open();
        *opened = Some(std::fs::File::open(path).ok()?);
    }
    opened.as_mut()
}

/// The most specific watched root `cwd` sits under, or `None` outside every
/// one of them.
///
/// Longest match wins: the project root is always in the set, and a project
/// may also watch a directory nested inside it, so a `cwd` under the nested
/// one is banked to that root rather than to its ancestor.
fn matching_root(cwd: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    roots
        .iter()
        .filter(|root| cwd.starts_with(root))
        .max_by_key(|root| root.as_os_str().len())
        .cloned()
}

/// Bank one directory session's spend from its transcript, diffed against
/// what the ledger already carries for it.
///
/// The same arithmetic [`bank_lane_at`] does for a settled lane, repeated for
/// a population that never dispatched at all — which is exactly why the line
/// this appends carries no `task`, `step`, `pipeline`, `agent`, `outcome`,
/// `run` or `pipeline_version`: none of those describe a session spoolway did
/// not start.
fn bank_dir_session(
    repo: &Repo,
    kind: &str,
    session: &str,
    dir: &str,
    banked_at: jiff::Timestamp,
    ledger: &[Entry],
    harvest: &Harvest,
) -> Option<Entry> {
    let delta = banked_delta(session, ledger, harvest)?;
    let entry = Entry {
        ts: crate::clock::rfc3339(banked_at),
        task: String::new(),
        plan: None,
        step: String::new(),
        pipeline: String::new(),
        agent: String::new(),
        kind: kind.to_string(),
        model: delta.model,
        session: session.to_string(),
        round: 0,
        wall_s: 0,
        turns: delta.turns,
        tokens: delta.tokens,
        tier_tokens: delta.tier_tokens,
        cost_usd: delta.cost_usd,
        reported_usd: delta.reported_usd,
        ctx_peak: Some(harvest.ctx_peak),
        pipeline_version: String::new(),
        outcome: None,
        blocked: false,
        run: None,
        trial: None,
        trial_group: None,
        routine: None,
        complexity: None,
        dir: Some(dir.to_string()),
        hand: false,
        command: None,
        project: String::new(),
    };
    append_or_say(repo, &entry)?;
    Some(entry)
}

/// The first and last `timestamp` a session's transcript records, read
/// straight off the raw file rather than through [`harvest`] or
/// [`last_turn`]: neither keeps the *span* of a conversation, only its size,
/// and a directory session banks no `wall_s` of its own the way a lane's
/// teardown does — see [`bank_dir_session`]. Every kind this walk can reach
/// writes a top-level `timestamp` on every record, session-meta lines
/// included, so one pass over the file with no per-kind parsing answers both
/// ends at once.
///
/// Deliberately the provider's own clock, not this machine's — unlike
/// [`last_written`]'s mtime, which exists to catch a *stalled* transcript
/// against a clock the provider cannot be trusted for. There is no stall
/// question here, only "how long did this conversation run", which is a
/// question about the provider's own clock.
///
/// `crate::eval::load` now reads a session's span through [`read_sessions`]
/// instead, which shares the walk and the read with the skill markers it
/// also needs. Kept, with its own test, as the direct question this crate's
/// tests hold it to.
#[allow(dead_code)]
pub fn session_span(kind: &str, session: &str) -> Option<(jiff::Timestamp, jiff::Timestamp)> {
    session_span_at(&session_file(kind, session)?)
}

fn session_span_at(path: &Path) -> Option<(jiff::Timestamp, jiff::Timestamp)> {
    note_transcript_open();
    span_in_raw(&std::fs::read_to_string(path).ok()?)
}

/// [`session_span_at`] through a handle the caller already holds on the file.
fn session_span_in(file: &mut std::fs::File) -> Option<(jiff::Timestamp, jiff::Timestamp)> {
    let mut raw = String::new();
    std::io::Seek::seek(file, std::io::SeekFrom::Start(0)).ok()?;
    std::io::Read::read_to_string(file, &mut raw).ok()?;
    span_in_raw(&raw)
}

/// [`session_span_at`]'s own parse, pulled out so [`read_session`] can run it
/// against bytes it already has in hand, rather than paying for a second
/// `read_to_string` of the same transcript.
fn span_in_raw(raw: &str) -> Option<(jiff::Timestamp, jiff::Timestamp)> {
    let mut span = SpanScan::default();
    for value in raw.lines().filter_map(parse_line) {
        span.feed(&value);
    }
    span.finish()
}

/// The first and last `timestamp` a transcript's lines carry, taken from
/// lines parsed by the caller so one parse can feed this and
/// [`MarkerScan`] alike.
#[derive(Default)]
struct SpanScan {
    first: Option<jiff::Timestamp>,
    last: Option<jiff::Timestamp>,
}

impl SpanScan {
    fn feed(&mut self, value: &serde_json::Value) {
        let Some(ts) = value.get("timestamp").and_then(|t| t.as_str()) else {
            return;
        };
        let Some(at) = crate::clock::parse_rfc3339(ts) else {
            return;
        };
        if self.first.is_none() {
            self.first = Some(at);
        }
        self.last = Some(at);
    }

    fn finish(self) -> Option<(jiff::Timestamp, jiff::Timestamp)> {
        Some((self.first?, self.last?))
    }
}

/// One transcript line as JSON, or `None` for a line that is not.
///
/// The one place a transcript line is parsed for a session read, so the test
/// that holds a read to one parse per line has a single call to count.
fn parse_line(line: &str) -> Option<serde_json::Value> {
    #[cfg(test)]
    LINE_PARSES.with(|parses| parses.set(parses.get() + 1));
    serde_json::from_str(line).ok()
}

#[cfg(test)]
thread_local! {
    /// How many transcript lines [`parse_line`] has parsed on this thread, for
    /// the test that holds a session read to one parse per line.
    static LINE_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Every skill a session's transcript shows loading from a folder: the
/// `<command-name>` of a typed command, verbatim and without its surrounding
/// `<command-args>`, and the skill a Skill tool call named — a skill named
/// mid-sentence runs through that tool instead of a typed slash command, and
/// writes no `<command-name>` marker at all. Either form marks only where a
/// skill started and never where it ended, so this only ever answers "did
/// this session run that skill at all", which [`crate::eval`]'s own skill
/// filter is the one thing that asks. The two forms are not normalized
/// against each other here — [`crate::eval::normalize_skill`] is where a
/// typed command's leading slash is dropped so both read as the same skill.
///
/// A marker or a tool call is only a claim. What makes it count is the load
/// line Claude Code writes after it: a `"type":"user"` line with
/// `"isMeta":true` holding the skill's own text, linked by its `parentUuid`
/// to a typed command's line `uuid`, or by its `sourceToolUseID` to the
/// Skill `tool_use` block's `id` — see [`loaded_from_folder`]. A built-in
/// like `/clear` writes `<local-command-stdout>` instead, and a Skill call
/// for a name that does not exist gets only an error result, so neither
/// counts. The link is matched by id, never by position, because another
/// line (an `attachment`, say) can sit between a claim and its load line.
///
/// The `<command-name>` marker is literal text inside a user message's
/// `content`, so each line is parsed and only a `"type":"user"` line's own
/// text is searched: its `content` string, or the `text` blocks of its
/// `content` list. A `tool_result` block, or an assistant message, can quote
/// source code that holds the same tag, and none of that is a skill the
/// session ran. The Skill tool call is a structured `tool_use` block, read
/// from the same per-line parse.
///
/// No skill folder is read to decide any of this — see the note on
/// [`crate::agent::Adapter::skills`] — so a skill deleted since the session
/// ran still counts, and one a plugin keeps where spoolway cannot list it
/// counts too.
///
/// `crate::eval::load` now reads a session's markers through
/// [`read_sessions`] instead, which shares the walk and the read with the
/// span it also needs. Kept, with its own tests, as the direct question this
/// crate's tests hold it to.
#[allow(dead_code)]
pub fn skill_markers(kind: &str, session: &str) -> BTreeSet<String> {
    let Some(path) = session_file(kind, session) else {
        return BTreeSet::new();
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return BTreeSet::new();
    };
    markers_in_raw(&raw)
}

/// [`skill_markers`]'s own scan, pulled out so [`read_session`] can run it
/// against bytes it already has in hand, rather than paying for a second
/// `read_to_string` of the same transcript.
fn markers_in_raw(raw: &str) -> BTreeSet<String> {
    let mut scan = MarkerScan::default();
    for value in raw.lines().filter_map(parse_line) {
        scan.feed(&value);
    }
    scan.finish()
}

/// What [`markers_in_raw`] gathers a line at a time, from lines parsed by the
/// caller so one parse can feed this and [`SpanScan`] alike.
///
/// Claims and proofs are gathered apart and joined at the end, so a load
/// line counts wherever it sits in the file relative to its claim.
#[derive(Default)]
struct MarkerScan {
    typed: Vec<(String, String)>,
    called: Vec<(String, String)>,
    loaded_parents: HashSet<String>,
    loaded_tool_uses: HashSet<String>,
}

impl MarkerScan {
    fn feed(&mut self, value: &serde_json::Value) {
        let content = value.pointer("/message/content");
        let is_user = value.get("type").and_then(|t| t.as_str()) == Some("user");
        if is_user && value.get("isMeta").and_then(|m| m.as_bool()) == Some(true) {
            if loaded_from_folder(content) {
                if let Some(parent) = value.get("parentUuid").and_then(|p| p.as_str()) {
                    self.loaded_parents.insert(parent.to_string());
                }
                if let Some(id) = value.get("sourceToolUseID").and_then(|i| i.as_str()) {
                    self.loaded_tool_uses.insert(id.to_string());
                }
            }
        } else if is_user {
            // A line with no `uuid` has nothing a load line could link to,
            // so its markers could never be proven and are not collected.
            if let Some(uuid) = value.get("uuid").and_then(|u| u.as_str()) {
                let mut names = BTreeSet::new();
                for text in own_texts(content) {
                    command_names_in(text, &mut names);
                }
                self.typed
                    .extend(names.into_iter().map(|n| (n, uuid.to_string())));
            }
        }
        for block in content.and_then(|c| c.as_array()).into_iter().flatten() {
            if block.get("type").and_then(|t| t.as_str()) != Some("tool_use") {
                continue;
            }
            if block.get("name").and_then(|n| n.as_str()) != Some("Skill") {
                continue;
            }
            let skill = block.pointer("/input/skill").and_then(|s| s.as_str());
            let id = block.get("id").and_then(|i| i.as_str());
            if let (Some(skill), Some(id)) = (skill, id) {
                self.called.push((skill.to_string(), id.to_string()));
            }
        }
    }

    fn finish(self) -> BTreeSet<String> {
        let typed = self
            .typed
            .into_iter()
            .filter(|(_, uuid)| self.loaded_parents.contains(uuid));
        let called = self
            .called
            .into_iter()
            .filter(|(_, id)| self.loaded_tool_uses.contains(id));
        typed.chain(called).map(|(name, _)| name).collect()
    }
}

/// A user line's own text: its `content` string, or the `text` blocks of its
/// `content` list. A `tool_result` block is left out — it holds what a tool
/// returned, which can quote any tag at all.
fn own_texts(content: Option<&serde_json::Value>) -> Vec<&str> {
    match content {
        Some(serde_json::Value::String(text)) => vec![text.as_str()],
        Some(serde_json::Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether a load line's text says its skill came from a real folder. Claude
/// Code opens a skill's loaded text with `Base directory for this skill:
/// <path>` when it read the skill from a folder: the repo's, the home's or a
/// plugin's. A skill bundled with Claude Code either has no such line at all
/// (`/loop`, `update-config`) or names Claude Code's own temporary copy under
/// `bundled-skills/<version>/<hash>/` (`claude-api`, `run`, as 2.1.287 and
/// 2.1.293 wrote it). Neither is a skill the person wrote or installed, and
/// telling them apart by the path rather than by a list of names keeps this
/// right across Claude Code releases that add or drop a bundled skill.
fn loaded_from_folder(content: Option<&serde_json::Value>) -> bool {
    const BASE: &str = "Base directory for this skill:";
    let Some(text) = own_texts(content).into_iter().next() else {
        return false;
    };
    let Some(rest) = text.strip_prefix(BASE) else {
        return false;
    };
    let path = rest.lines().next().unwrap_or("").trim();
    // Split on both separators so a Windows path is judged the same way.
    !path.is_empty() && !path.split(['/', '\\']).any(|part| part == "bundled-skills")
}

/// Adds every `<command-name>…</command-name>` in `text` to `out`, verbatim.
fn command_names_in(text: &str, out: &mut BTreeSet<String>) {
    const OPEN: &str = "<command-name>";
    const CLOSE: &str = "</command-name>";
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        rest = &rest[start + OPEN.len()..];
        let Some(end) = rest.find(CLOSE) else {
            break;
        };
        out.insert(rest[..end].to_string());
        rest = &rest[end + CLOSE.len()..];
    }
}

/// What [`read_session`] finds for one session, from one directory walk and
/// at most one file read, for a caller (`eval::load`) that otherwise pays
/// for [`parent_session`], [`skill_markers`] and [`session_span`]
/// separately — each of which walks the store and rereads the transcript on
/// its own.
#[derive(Default, Clone)]
pub struct SessionRead {
    /// See [`parent_session`]. `None` for a root session, same as there.
    pub parent: Option<String>,
    /// See [`skill_markers`]. Empty, not missing, when the transcript has
    /// none — same as there.
    pub skills: BTreeSet<String>,
    /// See [`session_span`].
    pub span: Option<(jiff::Timestamp, jiff::Timestamp)>,
}

/// [`parent_session`], [`skill_markers`] and [`session_span`], answered
/// together from one `session_file` walk and at most one `read_to_string` —
/// see [`SessionRead`]. None at all when the transcript is unchanged since
/// the last call for this path — see [`cached_session_read_from_path`]. A
/// session whose transcript cannot be located or read comes back as
/// [`SessionRead::default`], the same absence each of the three functions
/// this replaces reports on its own.
pub fn read_session(
    kind: &str,
    session: &str,
    index: Option<&mut crate::transcript_index::TranscriptIndex>,
) -> SessionRead {
    match session_file(kind, session) {
        Some(path) => cached_session_read_from_path(&path, index),
        None => SessionRead::default(),
    }
}

/// [`session_read_from_path`], cached process-wide and gated on the
/// transcript's length and modification time — the same shape of problem
/// [`totals`] solves for the ledger. `eval::load` calls [`read_sessions`]
/// fresh on every `[r]` and every filter-panel commit, over the very same
/// transcripts each time, and a file that has not changed since the last
/// call costs nothing to answer again here.
///
/// Behind the cache, which is empty in a new process, sits the transcript
/// index when the caller passes one: see [`session_read_through_index`].
///
/// Keyed by the resolved path rather than by `(kind, session)`: a session's
/// path can itself change (a transcript rolled onto a fresh shard), and the
/// old path's cached read must never stand in for the new one. A path this
/// call is never asked about again — because its session was deleted, or
/// moved to another path — is simply never looked up again; nothing here
/// needs to notice the deletion itself; see `eval`'s own repro for the case
/// a session loses its transcript between loads.
///
/// The lock is only ever held for a map lookup or a map insert, never across
/// the read itself: a superseded load is told to stop, but one already
/// reading sessions finishes all of its session reads, so two loads can call
/// this at once over the very same files. Holding the lock across
/// `session_read_from_path` would make a read of one file block every other
/// thread's lookups and reads of other files, so a superseded load would slow
/// the newer one down file by file. A transcript whose read is already in
/// flight on another thread can still be read twice here as the price of
/// that: both finish with the same answer, and the second to finish simply
/// overwrites the cache entry the first one just wrote.
fn cached_session_read_from_path(
    path: &Path,
    index: Option<&mut crate::transcript_index::TranscriptIndex>,
) -> SessionRead {
    let cache = SESSION_READ_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));

    let (len_now, mtime_now) = std::fs::metadata(path)
        .map(|meta| (meta.len(), meta.modified().ok()))
        .unwrap_or((0, None));

    {
        let Ok(guard) = cache.lock() else {
            // A poisoned lock still answers correctly, just without the
            // cache's speed — never wrong, only slow, same as a cold cache.
            return session_read_from_path(path);
        };
        if let Some(cached) = guard.get(path)
            && cached.len == len_now
            && cached.mtime == mtime_now
        {
            return cached.read.clone();
        }
    }
    // Read unlocked, so a slow parse on one thread never blocks every other
    // thread's cache hits — see this function's own doc comment.
    let read = session_read_through_index(path, index);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(
            path.to_path_buf(),
            CachedSessionRead {
                len: len_now,
                mtime: mtime_now,
                read: read.clone(),
            },
        );
    }
    read
}

/// [`session_read_from_path`], answered from the transcript index when it
/// holds a read made of this file as it is now, and stored there after a
/// read otherwise.
///
/// The parent comes off the path, so it is never stored. A transcript that
/// cannot be read is answered empty and is not stored, so a failure that
/// passes does not outlive itself in the index. The stamp is taken
/// before the file is opened, so a line written during the read leaves a
/// stored read that no longer matches and is made again next time.
fn session_read_through_index(
    path: &Path,
    index: Option<&mut crate::transcript_index::TranscriptIndex>,
) -> SessionRead {
    let stamp = crate::transcript_index::Stamp::of(path);
    if let (Some(index), Some(at)) = (index.as_deref(), stamp)
        && let Some((skills, span)) = index.session_read(path, at)
    {
        return SessionRead {
            parent: parent_of_transcript(path),
            skills,
            span,
        };
    }
    #[cfg(test)]
    if let Ok(mut reads) = SESSION_READS.lock() {
        reads.push(path.to_path_buf());
    }
    let Some(read) = try_read_session(path) else {
        return SessionRead {
            parent: parent_of_transcript(path),
            ..SessionRead::default()
        };
    };
    if let (Some(index), Some(at)) = (index, stamp) {
        index.record_session_read(path, at, &read.skills, read.span);
    }
    read
}

/// [`cached_session_read_from_path`]'s memory cache, by transcript path.
static SESSION_READ_CACHE: std::sync::OnceLock<
    std::sync::Mutex<HashMap<PathBuf, CachedSessionRead>>,
> = std::sync::OnceLock::new();

/// Empty [`SESSION_READ_CACHE`], which is what a new process starts with, so a
/// test can tell what the transcript index answers on its own.
#[cfg(test)]
fn forget_memory_cached_reads() {
    if let Some(cache) = SESSION_READ_CACHE.get()
        && let Ok(mut cache) = cache.lock()
    {
        cache.clear();
    }
}

/// Every transcript [`session_read_through_index`] actually read rather than
/// answered from the memory cache or the transcript index, in the order it
/// read them. Test-only, so a
/// test can count its own reads exactly — by the paths under its own scratch
/// directory — instead of timing two loads against each other while the rest
/// of the suite competes for the same cores.
#[cfg(test)]
static SESSION_READS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// How many transcripts under `dir` [`session_read_through_index`] has
/// actually read so far, in this process — see [`SESSION_READS`].
#[cfg(test)]
pub(crate) fn session_reads_under(dir: &Path) -> usize {
    SESSION_READS
        .lock()
        .map(|reads| reads.iter().filter(|path| path.starts_with(dir)).count())
        .unwrap_or(0)
}

/// One transcript's entry in [`cached_session_read_from_path`]'s cache.
struct CachedSessionRead {
    /// The transcript's length when `read` was taken.
    len: u64,
    /// The transcript's modification time when `read` was taken; `None` where
    /// the filesystem reports none, which only ever matches another `None`.
    mtime: Option<std::time::SystemTime>,
    /// What [`session_read_from_path`] answered for the file at that length
    /// and modification time.
    read: SessionRead,
}

/// [`read_session`]'s own read, once the transcript's path is already known
/// — shared with [`read_sessions`], which resolves a whole batch of paths
/// before reading any of them.
fn session_read_from_path(path: &Path) -> SessionRead {
    try_read_session(path).unwrap_or_else(|| SessionRead {
        // `parent_of_transcript` only inspects the path's own components, so
        // it does not depend on the file being readable.
        parent: parent_of_transcript(path),
        ..SessionRead::default()
    })
}

/// What the transcript at `path` holds, or `None` when it cannot be read.
///
/// Kept apart from the empty read of a transcript that holds nothing, so the
/// transcript index can store the one and not the other: an unreadable file
/// keeps its size and modification time, and a stored "nothing" would outlive
/// the failure that caused it.
fn try_read_session(path: &Path) -> Option<SessionRead> {
    let raw = std::fs::read_to_string(path).ok()?;
    // Each line is parsed once and handed to both scans: a transcript that
    // runs to tens of megabytes was parsed twice over before.
    let mut markers = MarkerScan::default();
    let mut span = SpanScan::default();
    for value in raw.lines().filter_map(parse_line) {
        markers.feed(&value);
        span.feed(&value);
    }
    Some(SessionRead {
        parent: parent_of_transcript(path),
        skills: markers.finish(),
        span: span.finish(),
    })
}

/// [`read_session`], over every one of `requests`' `(kind, session)` pairs
/// at once.
///
/// `session_file`'s own search — see its doc comment — is a walk of every
/// transcript an agent has ever written, paid again for every single
/// session asked about. A caller that already knows every id it will ask
/// about before it asks, the way `eval::load` does, can instead pay for one
/// walk per *kind* and answer every session of that kind from it — see
/// [`session_files_in`]. Grouped by kind here because the walk, and the
/// store directory it walks, are a kind's own.
///
/// `listing` is the load's one walk of each store: a kind whose store it has
/// already walked, for the sweep, is not walked again here.
pub fn read_sessions<'a>(
    requests: impl IntoIterator<Item = (&'a str, &'a str)>,
    listing: &mut StoreListing,
) -> BTreeMap<String, SessionRead> {
    let mut out = BTreeMap::new();
    let Some(home) = home_dir() else {
        return out;
    };
    let mut by_kind: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (kind_name, session) in requests {
        by_kind.entry(kind_name).or_default().push(session);
    }
    // Nothing asked for costs no parse of the index, which holds a line for
    // every transcript on the machine.
    if by_kind.is_empty() {
        return out;
    }
    // Reads stored by an earlier process answer before any transcript is
    // opened; what this call reads is stored for the next one.
    let mut index = crate::transcript_index::TranscriptIndex::load();
    for (kind_name, sessions) in by_kind {
        // `OwnHome` has no id legible off a filename for `session_files_in`
        // to index by — see its own doc comment — so a kind of that shape
        // falls back to the original per-session walk, same as before this
        // batched path existed.
        let batched = kind(kind_name)
            .is_some_and(|a| !matches!(a.store, Store::Transcript(FileShape::OwnHome { .. })));
        if !batched {
            for session in sessions {
                let read = read_session(kind_name, session, Some(&mut index));
                out.insert(session.to_string(), read);
            }
            continue;
        }
        let paths = session_files_in(&home, kind_name, sessions.iter().copied(), listing);
        for session in sessions {
            let read = match paths.get(session) {
                Some(path) => cached_session_read_from_path(path, Some(&mut index)),
                None => SessionRead::default(),
            };
            out.insert(session.to_string(), read);
        }
    }
    index.save();
    out
}

/// Whether `kind_name` keeps each session in a home of its own, which no walk
/// of the store can index by file name — see [`FileShape::OwnHome`].
fn is_own_home(kind_name: &str) -> bool {
    kind(kind_name).is_some_and(|a| matches!(a.store, Store::Transcript(FileShape::OwnHome { .. })))
}

/// [`session_file_in`]'s answer for every one of `sessions`, from one walk of
/// the store, for a kind that is not of the `OwnHome` shape. A session with no
/// transcript, and every session of an `OwnHome` kind, is left out.
///
/// Matches the way [`session_file_in`] does rather than the way
/// [`session_files_in`] does: a file belongs to a session when its name ends
/// in the id (after an underscore, for `AfterUnderscore`), not only when the
/// name is the id. So a subagent's `agent-<id>` file is a hit for `<id>`,
/// exactly as the per-session lookup finds it, and the sweep banks the same
/// lines it did when it looked sessions up one at a time. Every suffix of a
/// file name is tried against the wanted ids, which costs the length of the
/// name and not the number of sessions. Ties go to the most recently modified
/// file, the first met on a tie, as [`newest_matching`] does.
fn lane_session_files_in<'a>(
    home: &Path,
    kind_name: &str,
    sessions: impl Iterator<Item = &'a str>,
    listing: &mut StoreListing,
) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    let Some(accounting) = kind(kind_name) else {
        return out;
    };
    let Store::Transcript(shape) = accounting.store;
    let after_underscore = match shape {
        FileShape::Exact => false,
        FileShape::AfterUnderscore => true,
        FileShape::OwnHome { .. } => return out,
    };
    let wanted: BTreeSet<&str> = sessions.collect();
    if wanted.is_empty() {
        return out;
    }
    let mut newest: BTreeMap<&str, std::time::SystemTime> = BTreeMap::new();
    let root = home.join(accounting.sessions_dir);
    for (at, path) in listing.under(&root) {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        for (start, _) in stem.char_indices() {
            if after_underscore && !stem[..start].ends_with('_') {
                continue;
            }
            let Some(&session) = wanted.get(&stem[start..]) else {
                continue;
            };
            if newest.get(session).is_none_or(|prev| at > prev) {
                newest.insert(session, *at);
                out.insert(session.to_string(), path.clone());
            }
        }
    }
    out
}

/// Every one of `sessions`' transcript files for `kind_name`, from one walk
/// of the store rather than one per session.
///
/// Only for the `Exact`/`AfterUnderscore` shapes `dir_candidates` already
/// walks this same way to read a session id back off a filename — the
/// caller (`read_sessions`) has already turned away an `OwnHome` kind before
/// this runs. The walk visits every transcript once and keeps, per session
/// `sessions` asks for, whichever file [`newest_matching`] would have
/// returned on its own — the most recently modified of any that match,
/// which matters only for the rare case of more than one file carrying the
/// same id.
fn session_files_in<'a>(
    home: &Path,
    kind_name: &str,
    sessions: impl Iterator<Item = &'a str>,
    listing: &mut StoreListing,
) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    let Some(accounting) = kind(kind_name) else {
        return out;
    };
    let Store::Transcript(shape) = accounting.store;
    let wanted: BTreeSet<&str> = sessions.collect();
    if wanted.is_empty() {
        return out;
    }
    let mut newest: BTreeMap<String, std::time::SystemTime> = BTreeMap::new();
    let root = home.join(accounting.sessions_dir);
    for (at, path) in listing.under(&root) {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let session = match shape {
            FileShape::Exact => stem.into_owned(),
            FileShape::AfterUnderscore => match stem.rsplit_once('_') {
                Some((_, id)) => id.to_string(),
                None => continue,
            },
            // Turned away by the caller before this walk starts.
            FileShape::OwnHome { .. } => continue,
        };
        if !wanted.contains(session.as_str()) {
            continue;
        }
        if newest.get(&session).is_none_or(|prev| at > prev) {
            newest.insert(session.clone(), *at);
            out.insert(session, path.clone());
        }
    }
    out
}

/// Read one project's ledger, tagging every entry with the project's name.
///
/// A project whose home cannot be resolved reads as no entries rather than
/// an error: this is `spoolway eval --all`'s own read of *other* registered
/// projects, used to report across a machine, so one unreadable project must
/// not stop a report on every other one. Nothing is written here, so the risk a
/// writer runs on a resolution failure — landing in the wrong directory —
/// does not apply.
pub fn read_project(root: &Path) -> Vec<Entry> {
    let Ok(home) = crate::mux::project_home(root) else {
        return Vec::new();
    };
    tag_project(read_at(&home.join(LEDGER_FILE)).unwrap_or_default(), root)
}

/// `entries`, a project's ledger as already read, with each line tagged with
/// the project's name, as [`read_project`] and a load that has the ledger in
/// hand both hand it on.
pub fn tag_project(mut entries: Vec<Entry>, root: &Path) -> Vec<Entry> {
    let name = registry::name_of(root);
    for entry in &mut entries {
        entry.project = name.clone();
    }
    entries
}

/// The two things a test needs to run [`sweep`] for real, shared with the tests
/// of the modules that reach it — `crate::eval::load` sweeps first.
#[cfg(test)]
pub(crate) mod lane_env {
    /// Taken by every test that sweeps or swaps the home directory out from
    /// under it, including those in other modules. Tests in `stack` and the
    /// registry tests here keep locks of their own for variables only they
    /// touch, and those are not serialised against this one.
    ///
    /// The environment belongs to the process, not to a test, so two of these
    /// running at once read each other's values and each other's restores —
    /// which is a failure in whichever one happened to look while the other was
    /// putting the variable back, and never in the one at fault. There is no
    /// per-test environment to hand out, so they take turns instead.
    ///
    /// Poison is stepped over deliberately: a test that failed while holding
    /// this has already reported itself, and failing the others as well would
    /// bury it.
    pub(crate) static AMBIENT_ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Run `f` with `SPOOLWAY_STEP` out of the environment, so [`sweep`] does
    /// not take its `in_lane` early return — this test binary is itself run
    /// inside a lane as often as not. Restores whatever was there. The caller
    /// holds [`AMBIENT_ENV`], which is what serialises this against every other
    /// test that reaches for the same variable.
    pub(crate) fn out_of_lane<T>(f: impl FnOnce() -> T) -> T {
        let previous = std::env::var_os(crate::dispatch::ENV_STEP);
        crate::platform::remove_test_env(crate::dispatch::ENV_STEP);
        let result = f();
        match previous {
            Some(value) => crate::platform::set_test_env(crate::dispatch::ENV_STEP, value),
            None => crate::platform::remove_test_env(crate::dispatch::ENV_STEP),
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::lane_env::{AMBIENT_ENV, out_of_lane};
    use super::*;
    use crate::platform::PathExt;

    /// [`sweep`] with nothing to share and nothing to cancel, answering the
    /// lines it appended rather than the ledger it leaves.
    fn sweep_appended(repo: &Repo) -> Vec<Entry> {
        sweep_inner(repo, &mut StoreListing::default(), &|| false)
            .map(|(appended, _)| appended)
            .unwrap_or_default()
    }

    /// Test-only: [`last_turn`]'s size reading, taken off an already-located
    /// transcript rather than a session lookup.
    fn last_turn_size_at(kind: &str, path: &Path) -> Option<u64> {
        let tokens = last_turn_at(kind, path)?.tokens;
        Some(tokens.input + tokens.cache_read + tokens.cache_write())
    }

    /// [`catch_up_settled_lane_at`] with the watermark a real sweep would take
    /// — the current instant, read before the harvest. The tests about the
    /// watermark itself call the function directly with a fixed instant.
    fn catch_up(
        repo: &Repo,
        kind: &str,
        session: &str,
        path: &Path,
        ledger: &[Entry],
    ) -> Option<Entry> {
        catch_up_settled_lane_at(repo, kind, session, path, jiff::Timestamp::now(), ledger)
    }

    fn prices() -> BTreeMap<String, ModelPrice> {
        BTreeMap::from([
            (
                "claude-*".to_string(),
                ModelPrice {
                    context_window: 0,
                    input: 3.0,
                    output: 15.0,
                    cache_read: 0.3,
                    cache_write_5m: 3.75,
                    cache_write_1h: 6.0,
                    prompt_cache_ttl: None,
                    prompt_cache_ttl_blank: false,
                    slots: 0,
                    compact_ctx: 0,
                    retired_exclusive: None,
                    local: false,
                    tier: None,
                },
            ),
            (
                "claude-opus-*".to_string(),
                ModelPrice {
                    context_window: 0,
                    input: 5.0,
                    output: 25.0,
                    cache_read: 0.5,
                    cache_write_5m: 6.25,
                    cache_write_1h: 10.0,
                    prompt_cache_ttl: None,
                    prompt_cache_ttl_blank: false,
                    slots: 0,
                    compact_ctx: 0,
                    retired_exclusive: None,
                    local: false,
                    tier: None,
                },
            ),
        ])
    }

    #[test]
    fn the_most_specific_pattern_prices_a_model() {
        let tokens = Tokens {
            input: 1_000_000,
            ..Tokens::default()
        };
        // Both patterns match; the one with more literal characters wins.
        assert_eq!(price(&prices(), "claude-opus-5", &tokens), Some(5.0));
        assert_eq!(price(&prices(), "claude-sonnet-5", &tokens), Some(3.0));
    }

    #[test]
    fn an_unpriced_model_costs_nothing_known_rather_than_nothing() {
        let tokens = Tokens {
            input: 1_000_000,
            ..Tokens::default()
        };
        assert_eq!(price(&prices(), "Qwen3.6-35B-A3B", &tokens), None);
    }

    /// A model this project never configured a glob for is still priced from
    /// the vendored table when no refreshed file exists.
    #[test]
    fn a_model_no_glob_names_still_prices_from_the_built_in_table() {
        let tokens = Tokens {
            input: 1_000_000,
            ..Tokens::default()
        };
        let home = crate::scratch::root("usage-built-in-model-price");
        crate::platform::test_home::with_home(&home, || {
            assert_eq!(
                price(&BTreeMap::new(), "claude-haiku-4-5-20251001", &tokens),
                Some(1.0)
            );
        });
    }

    #[test]
    fn every_priced_token_class_is_charged_at_its_own_rate() {
        let tokens = Tokens {
            input: 1_000_000,
            output: 1_000_000,
            cache_read: 1_000_000,
            cache_write_5m: 1_000_000,
            cache_write_1h: 1_000_000,
            reasoning: 500_000,
        };
        let cost = price(&prices(), "claude-opus-5", &tokens).unwrap();
        // Reasoning is already inside output and must not be charged twice, and
        // the two cache-write lifetimes are charged at their own rates.
        assert!(
            (cost - (5.0 + 25.0 + 0.5 + 6.25 + 10.0)).abs() < 1e-9,
            "{cost}"
        );
    }

    #[test]
    fn reasoning_tokens_are_not_added_to_the_total() {
        let tokens = Tokens {
            input: 10,
            output: 20,
            cache_read: 30,
            cache_write_5m: 25,
            cache_write_1h: 15,
            reasoning: 15,
        };
        assert_eq!(tokens.total(), 100);
    }

    /// The two cache lifetimes are 1.25× and 2× the input rate. Charging an
    /// hour write at the five-minute rate is the understatement this split
    /// exists to fix, so hold the arithmetic apart explicitly.
    #[test]
    fn an_hour_cache_write_costs_more_than_a_five_minute_one() {
        let five = Tokens {
            cache_write_5m: 1_000_000,
            ..Tokens::default()
        };
        let hour = Tokens {
            cache_write_1h: 1_000_000,
            ..Tokens::default()
        };
        assert_eq!(price(&prices(), "claude-opus-5", &five), Some(6.25));
        assert_eq!(price(&prices(), "claude-opus-5", &hour), Some(10.0));
    }

    /// A config written before the split has no hourly rate. Falling back to
    /// the five-minute one under-reports; treating the missing rate as free
    /// would drop the class entirely, which is worse.
    #[test]
    fn a_config_without_an_hourly_rate_falls_back_rather_than_charging_nothing() {
        let legacy = BTreeMap::from([(
            "claude-opus-5".to_string(),
            ModelPrice {
                context_window: 0,
                input: 5.0,
                output: 25.0,
                cache_read: 0.5,
                cache_write_5m: 6.25,
                cache_write_1h: 0.0,
                prompt_cache_ttl: None,
                prompt_cache_ttl_blank: false,
                slots: 0,
                compact_ctx: 0,
                retired_exclusive: None,
                local: false,
                tier: None,
            },
        )]);
        let hour = Tokens {
            cache_write_1h: 1_000_000,
            ..Tokens::default()
        };
        assert_eq!(price(&legacy, "claude-opus-5", &hour), Some(6.25));
    }

    /// `cache_write` was one field before the split. An old ledger line must
    /// still read back, and its tokens must land somewhere rather than vanish.
    #[test]
    fn a_ledger_line_from_before_the_split_still_reads() {
        let raw = r#"{"ts":"2026-08-04T07:00:00+00:00","task":"login","step":"review",
            "pipeline":"default","agent":"claude","kind":"claude","model":"claude-opus-5",
            "session":"s","tokens":{"input":2,"output":516,"cache_read":42609,"cache_write":2169}}"#;
        let entry: Entry = serde_json::from_str(raw).expect("legacy line did not parse");
        assert_eq!(
            entry.tokens.cache_write_5m, 2169,
            "folded into the cheaper class"
        );
        assert_eq!(entry.tokens.cache_write_1h, 0);
        assert_eq!(entry.tokens.cache_write(), 2169);
    }

    /// Claude Code writes an hour cache by default, so the breakdown — not the
    /// flat total beside it — is what a current transcript must be read from.
    #[test]
    fn a_claude_turn_reads_the_cache_lifetime_breakdown() {
        let value = serde_json::json!({
            "type": "assistant",
            "requestId": "req_1",
            "message": {
                "model": "claude-opus-5",
                "usage": {
                    "input_tokens": 2,
                    "output_tokens": 268,
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 21342,
                    "cache_creation": {
                        "ephemeral_1h_input_tokens": 21342,
                        "ephemeral_5m_input_tokens": 0
                    }
                }
            }
        });
        let turn = read_turn("claude", &value).unwrap();
        assert_eq!(turn.tokens.cache_write_1h, 21342);
        assert_eq!(turn.tokens.cache_write_5m, 0);
        // And the flat total is not added on top of the breakdown.
        assert_eq!(turn.tokens.cache_write(), 21342);
    }

    #[test]
    fn globs_anchor_at_both_ends() {
        assert!(glob_match("claude-opus-*", "claude-opus-5"));
        assert!(!glob_match("claude-opus-*", "xclaude-opus-5"));
        assert!(glob_match("*opus*", "claude-opus-5"));
        assert!(glob_match("claude-opus-5", "claude-opus-5"));
        assert!(!glob_match("claude-opus-5", "claude-opus-51"));
        assert!(!glob_match("gpt-*", "claude-opus-5"));
    }

    /// A trailing literal matches where the name ends, even when the same text
    /// also occurs earlier in the name.
    #[test]
    fn a_glob_matches_a_literal_that_occurs_more_than_once() {
        for model in ["claude-opus-5", "claude-sonnet-5-5", "claude-haiku-5-5"] {
            assert!(glob_match("*-5", model), "`*-5` should match {model}");
        }
        assert!(glob_match("claude-*-5", "claude-sonnet-5-5"));
        // Still anchored at the end: the name has to finish with the literal.
        assert!(!glob_match("*-5", "claude-sonnet-5-51"));
    }

    #[test]
    fn a_pi_transcript_sums_its_turns_and_keeps_its_own_zero_cost() {
        let line = |input: u64, output: u64, id: &str| {
            serde_json::json!({
                "type": "message",
                "id": id,
                "message": {
                    "role": "assistant",
                    "model": "Qwen3.6-35B-A3B",
                    "usage": {
                        "input": input, "output": output,
                        "cacheRead": 100, "cacheWrite": 0, "reasoning": 5,
                        "cost": {"total": 0.0}
                    }
                }
            })
        };
        let mut tokens = Tokens::default();
        let mut turns = 0;
        for value in [line(10, 20, "a"), line(30, 40, "b"), line(30, 40, "b")] {
            if let Some(turn) = read_turn("pi", &value) {
                // The repeated id is what dedupe drops; simulate that here.
                if turns < 2 {
                    tokens.add(&turn.tokens);
                }
                turns += 1;
            }
        }
        assert_eq!(tokens.input, 40);
        assert_eq!(tokens.output, 60);
        assert_eq!(tokens.cache_read, 200);
    }

    #[test]
    fn a_claude_turn_keeps_cached_and_fresh_input_apart() {
        let value = serde_json::json!({
            "type": "assistant",
            "requestId": "req_1",
            "message": {
                "model": "claude-opus-5",
                "usage": {
                    "input_tokens": 2,
                    "output_tokens": 516,
                    "cache_read_input_tokens": 42609,
                    "cache_creation_input_tokens": 2169
                }
            }
        });
        let turn = read_turn("claude", &value).unwrap();
        assert_eq!(turn.tokens.input, 2);
        assert_eq!(turn.tokens.cache_read, 42609);
        assert_eq!(turn.tokens.cache_write_5m, 2169);
        // Summing the classes must not double count the cached prefix.
        assert_eq!(turn.tokens.total(), 2 + 516 + 42609 + 2169);
        assert_eq!(turn.cost, None);
    }

    #[test]
    fn a_user_turn_is_not_a_turn() {
        let value = serde_json::json!({
            "type": "message",
            "id": "u1",
            "message": {"role": "user", "content": "hello"}
        });
        assert!(read_turn("pi", &value).is_none());
    }

    /// A scratch home laid out the way each agent lays out its own, holding one
    /// transcript under the session id spoolway would have pinned.
    fn home_with(kind: &str, session: &str, lines: &str) -> crate::scratch::ScratchRoot {
        let root = crate::scratch::root(&format!("usage-{kind}-{session}"));
        let (dir, file) = match kind {
            // Both shard by an escaping of the lane's working directory, which
            // is exactly what the lookup must not have to reproduce.
            "pi" => (
                root.join(".pi/agent/sessions/--home-someone-work--"),
                format!("2026-08-04T06-14-15-743Z_{session}.jsonl"),
            ),
            // codex names the file itself, from an id of its own that spoolway
            // never sees; what spoolway named is the directory two levels up,
            // and the date shard below it is codex's business.
            "codex" => (
                root.join(".local/state/spoolway/codex")
                    .join(session)
                    .join("sessions/2026/08/13"),
                "rollout-2026-08-13T10-09-40-019ffa2b-76f7-7f71-a2bf-008fbc08d63d.jsonl"
                    .to_string(),
            ),
            _ => (
                root.join(".claude/projects/-home-someone-work"),
                format!("{session}.jsonl"),
            ),
        };
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file), lines).unwrap();
        root
    }

    /// Two turns in the shape codex actually writes, taken verbatim from a
    /// rollout — trimmed to the records that matter, with nothing renamed.
    const CODEX_TRANSCRIPT: &str = r#"{"timestamp":"2026-08-13T10:09:40.0Z","type":"session_meta","payload":{"session_id":"019ffa2b","cwd":"/home/someone/work","cli_version":"0.147.0","model_provider":"local"}}
{"timestamp":"2026-08-13T10:09:41.0Z","type":"turn_context","payload":{"turn_id":"t1","cwd":"/home/someone/work","model":"Muse-Glimmer-30B","approval_policy":"never"}}
{"timestamp":"2026-08-13T10:09:42.0Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1","model_context_window":258400}}
{"timestamp":"2026-08-13T10:09:59.0Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":9630,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":76,"reasoning_output_tokens":0,"total_tokens":9706},"last_token_usage":{"input_tokens":9630,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":76,"reasoning_output_tokens":0,"total_tokens":9706}}}}
{"timestamp":"2026-08-13T10:10:15.0Z","type":"turn_context","payload":{"turn_id":"t2","cwd":"/home/someone/work","model":"Muse-Glimmer-30B","approval_policy":"never"}}
{"timestamp":"2026-08-13T10:10:16.0Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t2","model_context_window":258400}}
{"timestamp":"2026-08-13T10:10:31.0Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":19353,"cached_input_tokens":9705,"cache_write_input_tokens":0,"output_tokens":118,"reasoning_output_tokens":30,"total_tokens":19471},"last_token_usage":{"input_tokens":9723,"cached_input_tokens":9705,"cache_write_input_tokens":0,"output_tokens":42,"reasoning_output_tokens":30,"total_tokens":9765}}}}
"#;

    /// Two turns in the shape pi actually writes, taken from a real transcript.
    const PI_TRANSCRIPT: &str = r#"{"type":"session","id":"s","cwd":"/home/someone/work","timestamp":"2026-08-04T06:14:15.743Z","version":"1"}
{"type":"message","id":"02585358","parentId":"2b4db76f","timestamp":"2026-08-04T06:14:22.633Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"..."}],"api":"openai-completions","provider":"qwen","model":"Qwen3.6-35B-A3B","usage":{"input":2336,"output":61,"cacheRead":0,"cacheWrite":0,"reasoning":0,"totalTokens":2397,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},"stopReason":"toolUse"}}
{"type":"message","id":"u1","message":{"role":"user","content":"go on"}}
{"type":"message","id":"02585359","parentId":"02585358","timestamp":"2026-08-04T06:14:29.100Z","message":{"role":"assistant","content":[],"provider":"qwen","model":"Qwen3.6-35B-A3B","usage":{"input":26,"output":58,"cacheRead":6048,"cacheWrite":0,"reasoning":12,"totalTokens":6132,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},"stopReason":"endTurn"}}
"#;

    /// The same, in the shape Claude Code writes — including one request split
    /// across two records with its usage repeated on both, which is what a turn
    /// containing both text and a tool call actually looks like on disk.
    const CLAUDE_TRANSCRIPT: &str = r#"{"type":"user","message":{"role":"user","content":"hi"},"uuid":"a","timestamp":"2026-08-04T06:14:15.743Z"}
{"type":"assistant","requestId":"req_1","uuid":"b","timestamp":"2026-08-04T06:14:20.000Z","message":{"model":"claude-opus-5","usage":{"input_tokens":2,"output_tokens":268,"cache_read_input_tokens":0,"cache_creation_input_tokens":21342,"service_tier":"standard"}}}
{"type":"assistant","requestId":"req_1","uuid":"c","timestamp":"2026-08-04T06:14:21.000Z","message":{"model":"claude-opus-5","usage":{"input_tokens":2,"output_tokens":268,"cache_read_input_tokens":0,"cache_creation_input_tokens":21342}}}
{"type":"assistant","requestId":"req_2","uuid":"d","timestamp":"2026-08-04T06:14:44.000Z","message":{"model":"claude-opus-5","usage":{"input_tokens":2,"output_tokens":516,"cache_read_input_tokens":42609,"cache_creation_input_tokens":2169}}}
"#;

    /// The record claude's transcript ends in once Escape lands mid-turn,
    /// taken verbatim off a real one — see the plan this task comes from.
    const CLAUDE_ABORT: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]},"uuid":"e","timestamp":"2026-08-04T06:14:50.000Z"}
"#;

    /// One of Claude Code's own locally generated messages — a spend-limit
    /// notice, an API error, an interrupt — recorded as an assistant turn
    /// under model `<synthetic>` with an all-zero `usage` block. Nothing
    /// prices `<synthetic>`, and its zero tokens are not the conversation's
    /// real size.
    const CLAUDE_SYNTHETIC: &str = r#"{"type":"assistant","requestId":"req_3","uuid":"g","timestamp":"2026-08-04T06:15:20.000Z","message":{"model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
"#;

    /// The record codex's rollout ends in once Escape lands mid-turn, taken
    /// verbatim off a real one — see the plan this task comes from.
    const CODEX_ABORT: &str = r#"{"timestamp":"2026-08-13T10:10:40.0Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<turn_aborted>\nThe user interrupted the previous turn on purpose. Any running unified exec processes were terminated."}]}}
"#;

    /// The record pi's transcript ends in once Escape lands mid-turn, taken
    /// verbatim off a real one — see the plan this task comes from.
    const PI_ABORT: &str = r#"{"type":"message","id":"u2","parentId":"02585359","timestamp":"2026-08-04T06:15:00.000Z","message":{"role":"assistant","content":[],"stopReason":"aborted","errorMessage":"Operation aborted"}}
"#;

    /// A turn that landed normally after the abort — appended in the "not
    /// last" tests below, to prove a marker earlier in the file is not read
    /// as "the lane is parked now".
    const CLAUDE_FOLLOWUP: &str = r#"{"type":"assistant","requestId":"req_3","uuid":"f","timestamp":"2026-08-04T06:15:10.000Z","message":{"model":"claude-opus-5","usage":{"input_tokens":3,"output_tokens":10,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
"#;

    #[test]
    fn each_kinds_own_marker_is_read_off_the_real_record_it_writes() {
        let session = "0198e2c0-6666-4000-8000-000000000006";

        let home = home_with(
            "claude",
            session,
            &format!("{CLAUDE_TRANSCRIPT}{CLAUDE_ABORT}"),
        );
        assert!(
            last_turn_aborted_in(&home, "claude", session),
            "claude's own interrupt record must be recognised"
        );
        std::fs::remove_dir_all(&home).ok();

        let home = home_with(
            "codex",
            session,
            &format!("{CODEX_TRANSCRIPT}{CODEX_ABORT}"),
        );
        assert!(
            last_turn_aborted_in(&home, "codex", session),
            "codex's own <turn_aborted> record must be recognised"
        );
        std::fs::remove_dir_all(&home).ok();

        let home = home_with("pi", session, &format!("{PI_TRANSCRIPT}{PI_ABORT}"));
        assert!(
            last_turn_aborted_in(&home, "pi", session),
            "pi's own stopReason:aborted record must be recognised"
        );
        std::fs::remove_dir_all(&home).ok();
    }

    /// An abort that is not the *last* record is history, not a parked lane
    /// — a turn landed on top of it, so the transcript no longer ends in an
    /// interrupt. Only checked against claude here: the matcher itself is
    /// per-kind, but "only the last record counts" is the reader's own logic
    /// and does not vary by kind.
    #[test]
    fn an_abort_that_is_not_the_last_record_answers_no() {
        let session = "0198e2c0-7777-4000-8000-000000000007";
        let home = home_with(
            "claude",
            session,
            &format!("{CLAUDE_TRANSCRIPT}{CLAUDE_ABORT}{CLAUDE_FOLLOWUP}"),
        );

        assert!(
            !last_turn_aborted_in(&home, "claude", session),
            "a turn written after the interrupt must win"
        );

        std::fs::remove_dir_all(&home).ok();
    }

    /// The 64 KiB tail `last_record` reads can begin one byte into a
    /// multi-byte character — em dashes and curly quotes are routine in a
    /// transcript — and a `read_to_string` of that buffer fails whole,
    /// answering "no record" for a transcript that ends in one (release
    /// review finding 3). The partial first line is dropped as bytes before
    /// anything is read as text.
    #[test]
    fn last_record_survives_a_tail_that_starts_inside_a_multi_byte_character() {
        let dir = crate::scratch::root("usage-last-record-mid-char");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("transcript.jsonl");
        let last = r#"{"type":"marker","text":"the last record"}"#;
        let dashes = "—".repeat(30_000);
        // A filler line after the dashes, sized so the tail's first byte
        // lands inside one of them rather than on a dash boundary.
        let mut fill = 0;
        let end = loop {
            let end = dashes.len() + 1 + fill + 1 + last.len() + 1;
            if !(end - 64 * 1024).is_multiple_of(3) {
                break end;
            }
            fill += 1;
        };
        std::fs::write(&path, format!("{dashes}\n{}\n{last}\n", "x".repeat(fill))).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), end);
        assert!(
            std::str::from_utf8(&bytes[end - 64 * 1024..]).is_err(),
            "the fixture's tail must start mid-character for this to prove anything"
        );

        assert_eq!(
            last_record("claude", &path),
            Some(serde_json::from_str(last).unwrap())
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A kind spoolway does not even know carries no marker at all — see
    /// [`crate::agent::Adapter::abort_marker`] — so this answers "no" with no
    /// transcript read at all, regardless of what is in it.
    #[test]
    fn a_kind_with_no_marker_answers_no() {
        let session = "0198e2c0-8888-4000-8000-000000000008";
        assert!(!last_turn_aborted_in(
            &crate::scratch::root("usage-no-marker"),
            "nosuchkind",
            session
        ));
    }

    /// No transcript on disk at all — a lane never launched, or one whose
    /// session cannot be found — answers "no" rather than panicking or
    /// erroring.
    #[test]
    fn a_transcript_that_cannot_be_found_answers_no() {
        assert!(!last_turn_aborted_in(
            &crate::scratch::root("usage-abort-no-transcript"),
            "claude",
            "0198e2c0-9999-4000-8000-000000000009",
        ));
    }

    /// A transcript that exists but holds nothing yet — a lane between start
    /// and its first written line — answers "no" rather than treating an
    /// empty file as an aborted one.
    #[test]
    fn an_empty_transcript_answers_no() {
        let session = "0198e2c0-aaaa-4000-8000-00000000000a";
        let home = home_with("claude", session, "");

        assert!(!last_turn_aborted_in(&home, "claude", session));

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_pi_lane_is_found_by_the_session_spoolway_pinned_and_costs_nothing() {
        let session = "0198e2c0-1111-4000-8000-000000000001";
        let home = home_with("pi", session, PI_TRANSCRIPT);

        let path = session_file_in(&home, "pi", session).expect("transcript not found");
        let harvest = harvest_file("pi", &path, &BTreeMap::new()).expect("nothing harvested");

        assert_eq!(harvest.model, "Qwen3.6-35B-A3B");
        assert_eq!(harvest.turns, 2, "the user turn must not count");
        assert_eq!(harvest.tokens.input, 2336 + 26);
        assert_eq!(harvest.tokens.output, 61 + 58);
        assert_eq!(harvest.tokens.cache_read, 6048);
        assert_eq!(harvest.tokens.reasoning, 12);
        // A local lane's zero is reported by the agent, not inferred by spoolway.
        assert_eq!(harvest.cost_usd, Some(0.0));

        std::fs::remove_dir_all(&home).ok();
    }

    /// `spoolway lane`'s fallback once there is no live pane: the same
    /// transcript `harvest` reads, rendered back as the text a person would
    /// actually want to read rather than the usage it adds up to.
    #[test]
    fn a_settled_lanes_transcript_reads_back_as_plain_text() {
        let session = "0198e2c0-4444-4000-8000-000000000004";
        let home = home_with("pi", session, PI_TRANSCRIPT);

        let text = transcript_tail_in(&home, "pi", session, 100).expect("nothing read back");
        assert!(text.contains("Qwen3.6-35B-A3B"), "{text}");

        std::fs::remove_dir_all(&home).ok();
    }

    /// No transcript at all — never launched, or a kind `records_at` cannot
    /// read — answers `None` exactly as `harvest` does for the same lane,
    /// rather than an empty string a caller might mistake for "read, and
    /// empty".
    #[test]
    fn no_transcript_at_all_is_none_not_an_empty_read() {
        let home = crate::scratch::root("usage-no-transcript");
        assert_eq!(
            transcript_tail_in(&home, "pi", "0198e2c0-5555-4000-8000-000000000005", 100),
            None
        );
    }

    #[test]
    fn render_record_prefers_a_text_field_over_the_raw_json() {
        let value = serde_json::json!({"type": "assistant", "text": "hello there"});
        assert_eq!(render_record(&value), "hello there");
    }

    #[test]
    fn render_record_falls_back_to_compact_json_when_nothing_reads_as_text() {
        let value = serde_json::json!({"usage": {"input_tokens": 2}});
        assert_eq!(render_record(&value), value.to_string());
    }

    /// The lookup codex needed a different shape for: nothing in the filename
    /// is spoolway's, so what is matched is the directory above it.
    ///
    /// Worth stating what this proves beyond "a file was found": the transcript
    /// is named after an id codex minted, in a date-sharded tree codex chose,
    /// and neither appears anywhere in what spoolway asked for.
    #[test]
    fn a_codex_lane_is_found_by_the_home_spoolway_named_not_the_file_codex_did() {
        let session = "0198e2c0-3333-4000-8000-000000000003";
        let home = home_with("codex", session, CODEX_TRANSCRIPT);

        let path = session_file_in(&home, "codex", session).expect("transcript not found");
        assert!(
            path.file_name()
                .is_some_and(|name| !name.to_string_lossy().contains(session)),
            "the filename must not be what matched — codex named it, not spoolway"
        );
        assert!(path.starts_with(home.join(".local/state/spoolway/codex").join(session)));

        std::fs::remove_dir_all(&home).ok();
    }

    /// codex reports each turn's input *inclusive* of the part that was cached,
    /// and `Tokens` needs the classes disjoint because it sums them and prices
    /// each at its own rate. Counting the cached part twice would inflate every
    /// resumed turn — which is most of them — so this pins the carve-out.
    #[test]
    fn a_codex_turn_carves_the_cached_part_out_of_its_input() {
        let session = "0198e2c0-4444-4000-8000-000000000004";
        let home = home_with("codex", session, CODEX_TRANSCRIPT);

        let path = session_file_in(&home, "codex", session).expect("transcript not found");
        let harvest = harvest_file("codex", &path, &BTreeMap::new()).expect("nothing harvested");

        assert_eq!(harvest.turns, 2, "one `token_count` per turn, and no more");
        // Turn two reported 9,723 input of which 9,705 was cached: 18 fresh.
        assert_eq!(harvest.tokens.input, 9630 + 18);
        assert_eq!(harvest.tokens.cache_read, 9705);
        assert_eq!(harvest.tokens.output, 76 + 42);
        // Counted inside `output`, so it must not be added to the total again.
        assert_eq!(harvest.tokens.reasoning, 30);
        assert_eq!(
            harvest.tokens.total(),
            9706 + 9765,
            "the summed turns must come to codex's own `total_tokens`"
        );
        // Not on the `token_count` record at all — carried by the
        // `turn_context` line ahead of it.
        assert_eq!(harvest.model, "Muse-Glimmer-30B");
        // codex records no cost of its own, so this is the price map's job.
        assert_eq!(harvest.cost_usd, None);

        std::fs::remove_dir_all(&home).ok();
    }

    /// The other half of [`FileShape::OwnHome`], and the one that closes the
    /// interactive gap: a session codex minted for *itself*, in the home codex
    /// chose, found by the id it exports as `$CODEX_THREAD_ID`.
    ///
    /// Everything spoolway pins is absent here — no home it made, no id it
    /// minted — so what has to work is the opposite lookup: the agent's own
    /// tree, holding every session it ever wrote, picked apart by the id at the
    /// end of the filename.
    #[test]
    fn an_interactive_codex_session_is_found_in_the_home_codex_chose() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let previous = std::env::var_os("CODEX_HOME");
        crate::platform::remove_test_env("CODEX_HOME");

        // Both ids are real ones codex minted, and both rollouts are named the
        // way codex named them.
        let session = "019ffa86-b076-78a0-9ee3-cda940041941";
        let other = "019ffa85-78c5-75c3-ba31-44a6799b9439";
        let home = crate::scratch::root(&format!("usage-codex-own-{session}"));
        let dir = home.join(".codex/sessions/2026/08/13");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("rollout-2026-08-13T11-49-18-{session}.jsonl")),
            CODEX_TRANSCRIPT,
        )
        .unwrap();
        // Written second, so it is the newest file in the tree: the id has to
        // be what picks, not the mtime.
        std::fs::write(
            dir.join(format!("rollout-2026-08-13T11-47-59-{other}.jsonl")),
            CODEX_TRANSCRIPT,
        )
        .unwrap();

        let path = session_file_in(&home, "codex", session).expect("transcript not found");
        assert!(
            path.file_name().is_some_and(|name| name
                .to_string_lossy()
                .ends_with(&format!("-{session}.jsonl"))),
            "the id ends the filename, and that is what matched"
        );
        assert_eq!(
            harvest_file("codex", &path, &BTreeMap::new()).map(|h| h.turns),
            Some(2)
        );

        // `CODEX_HOME` moves the tree for this lookup exactly as it moves it
        // for codex — a person who relocates their codex home keeps being
        // accounted for.
        let moved = home.join("elsewhere");
        let rollout = format!("sessions/2026/08/13/rollout-2026-08-13T12-00-00-{session}.jsonl");
        std::fs::create_dir_all(moved.join("sessions/2026/08/13")).unwrap();
        std::fs::write(moved.join(&rollout), CODEX_TRANSCRIPT).unwrap();
        crate::platform::set_test_env("CODEX_HOME", &moved);
        assert_eq!(
            session_file_in(&home, "codex", session),
            Some(moved.join(&rollout))
        );
        crate::platform::remove_test_env("CODEX_HOME");

        // And a home spoolway made for this id settles it the other way, even
        // empty: that home is made at lane start, so its existence means the id
        // is a lane's and its transcript is nowhere else. Without that question
        // asked first, every lane still waiting for its first turn would fall
        // through to a walk of every session on the machine.
        std::fs::create_dir_all(home.join(".local/state/spoolway/codex").join(session)).unwrap();
        assert_eq!(session_file_in(&home, "codex", session), None);

        std::fs::remove_dir_all(&home).ok();
        if let Some(value) = previous {
            crate::platform::set_test_env("CODEX_HOME", value);
        }
    }

    /// The reading `dispatch::carried_session` sizes a carried session by.
    #[test]
    fn a_codex_session_reports_its_size() {
        let session = "0198e2c0-5555-4000-8000-000000000005";
        let home = home_with("codex", session, CODEX_TRANSCRIPT);

        let path = session_file_in(&home, "codex", session).expect("transcript not found");
        // The last turn's own input is the conversation's size — 9,723, whether
        // it arrived cached or fresh — not the 19,353 the two turns sum to.
        assert_eq!(last_turn_size_at("codex", &path), Some(9723));

        let live = live_of("codex", "s", true, &path, &BTreeMap::new()).expect("no live reading");
        assert_eq!(live.context, 9723);
        assert_eq!(live.harvest.tokens.output, 76 + 42);

        std::fs::remove_dir_all(&home).ok();
    }

    /// One Claude assistant line whose context reads as `input` tokens.
    fn claude_turn(id: &str, input: u64) -> String {
        format!(
            r#"{{"type":"assistant","requestId":"{id}","timestamp":"2026-08-04T06:14:44.000Z","message":{{"model":"claude-opus-5","usage":{{"input_tokens":{input},"output_tokens":1}}}}}}"#
        ) + "\n"
    }

    /// The offset [`last_turn_at`] has saved for `path`, if it saved one.
    fn saved_offset(path: &Path) -> Option<u64> {
        TAIL_READS
            .lock()
            .unwrap()
            .get(&("claude".to_string(), path.to_path_buf()))
            .map(|state| state.offset)
    }

    /// The board and the dispatcher ask about the same lane over and over.
    /// After the first lookup, none of those asks may walk the store again.
    #[test]
    fn a_found_transcript_is_not_searched_for_again() {
        let session = "0198e2c0-5555-4000-8000-000000000001";
        let home = home_with("claude", session, CLAUDE_TRANSCRIPT);

        let first = session_file_in(&home, "claude", session).expect("not found");
        let before = STORE_WALKS.with(|walks| walks.get());
        for _ in 0..5 {
            assert_eq!(
                session_file_in(&home, "claude", session),
                Some(first.clone())
            );
        }
        assert_eq!(STORE_WALKS.with(|walks| walks.get()) - before, 0);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A new process starts with an empty memory cache, so what it reads
    /// comes from the index on disk. Each pass below loads the index afresh,
    /// the way a new process does, and the memory cache is not consulted.
    #[test]
    fn a_stored_session_read_spares_a_new_process_the_transcript() {
        let session = "0198e2c0-5555-4000-8000-0000000000a1";
        let skilled = CLAUDE_TRANSCRIPT.to_string()
            + &jsonl(&[
                typed_command("u-plan", "/spoolway-plan"),
                load_line(
                    SkillLink::Parent("u-plan"),
                    &from_folder("/w/spoolway/.claude/skills/spoolway-plan"),
                ),
            ]);
        let home = home_with("claude", session, &skilled);
        let path = session_file_in(&home, "claude", session).expect("not found");
        let file = crate::transcript_index::file_in(&home);
        let pass = || {
            let mut index = crate::transcript_index::TranscriptIndex::load_from(Some(file.clone()));
            let before = session_reads_under(&home);
            let read = session_read_through_index(&path, Some(&mut index));
            index.save();
            (read, session_reads_under(&home) - before)
        };

        let (first, opened) = pass();
        assert_eq!(opened, 1, "an unseen transcript is read");
        assert_eq!(first.skills, BTreeSet::from(["/spoolway-plan".to_string()]));
        assert!(first.span.is_some());
        let (second, opened) = pass();
        assert_eq!(opened, 0, "a matching entry is not read again");
        assert_eq!(second.span, first.span);
        assert_eq!(second.skills, first.skills);
        assert_eq!(second.parent, first.parent);

        let mut grown = std::fs::read_to_string(&path).unwrap();
        grown.push_str(
            r#"{"type":"user","message":{"role":"user","content":"more"},"uuid":"z","timestamp":"2026-08-04T07:00:00.000Z"}
"#,
        );
        std::fs::write(&path, grown).unwrap();
        let (third, opened) = pass();
        assert_eq!(opened, 1, "a changed transcript is read again");
        assert_ne!(third.span, first.span);
        let (fourth, opened) = pass();
        assert_eq!(opened, 0, "and its new read replaced the stored one");
        assert_eq!(fourth.span, third.span);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A transcript that cannot be read keeps its size and modification time,
    /// so what is stored for it would outlive the failure. Nothing is stored,
    /// and the next load reads it again.
    #[test]
    fn a_transcript_that_cannot_be_read_is_not_stored_as_empty() {
        let dir = crate::scratch::root("usage-unreadable-read");
        // A directory with a transcript's name has a stamp and no content.
        let path = dir.join("unreadable.jsonl");
        std::fs::create_dir_all(&path).unwrap();
        let file = crate::transcript_index::file_in(&dir);
        let mut index = crate::transcript_index::TranscriptIndex::load_from(Some(file));

        let read = session_read_through_index(&path, Some(&mut index));
        assert!(read.skills.is_empty() && read.span.is_none());
        let at = crate::transcript_index::Stamp::of(&path).unwrap();
        assert!(index.session_read(&path, at).is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A stored read made by another format version is not believed.
    #[test]
    fn a_stored_session_read_of_another_version_is_read_again() {
        let session = "0198e2c0-5555-4000-8000-0000000000a2";
        let home = home_with("claude", session, CLAUDE_TRANSCRIPT);
        let path = session_file_in(&home, "claude", session).expect("not found");
        let file = crate::transcript_index::file_in(&home);
        let mut index = crate::transcript_index::TranscriptIndex::load_from(Some(file.clone()));
        session_read_through_index(&path, Some(&mut index));
        index.save();

        let text = std::fs::read_to_string(&file).unwrap();
        let old = text.replace("\"version\":1", "\"version\":0");
        assert_ne!(old, text, "the stored read carries a version");
        std::fs::write(&file, old).unwrap();

        let mut index = crate::transcript_index::TranscriptIndex::load_from(Some(file));
        let before = session_reads_under(&home);
        session_read_through_index(&path, Some(&mut index));
        assert_eq!(session_reads_under(&home) - before, 1);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A lane the index knows is found without walking the store, an indexed
    /// path that has since moved falls back to the walk, and a session the
    /// index has never met is walked for.
    #[test]
    fn a_transcript_in_the_index_is_found_without_a_walk() {
        let session = "0198e2c0-5555-4000-8000-0000000000a3";
        let home = home_with("claude", session, CLAUDE_TRANSCRIPT);
        let path = newest_matching(&home.join(".claude/projects"), |_| true).expect("no file");
        let file = crate::transcript_index::file_in(&home);
        let mut index = crate::transcript_index::TranscriptIndex::load_from(Some(file.clone()));
        let at = crate::transcript_index::Stamp::of(&path).unwrap();
        index.record_dir(&path, at, Path::new("/work"));
        index.save();

        let before = STORE_WALKS.with(|walks| walks.get());
        assert_eq!(
            session_file_in(&home, "claude", session),
            Some(path.clone())
        );
        assert_eq!(STORE_WALKS.with(|walks| walks.get()) - before, 0);

        // The indexed file moves: the index's path is passed over and one walk
        // finds it where it went.
        let moved = home.join(".claude/projects/-elsewhere");
        std::fs::create_dir_all(&moved).unwrap();
        let moved = moved.join(path.file_name().unwrap());
        std::fs::rename(&path, &moved).unwrap();
        let before = STORE_WALKS.with(|walks| walks.get());
        assert_eq!(session_file_in(&home, "claude", session), Some(moved));
        assert_eq!(STORE_WALKS.with(|walks| walks.get()) - before, 1);

        let other = "0198e2c0-5555-4000-8000-0000000000a4";
        let before = STORE_WALKS.with(|walks| walks.get());
        assert_eq!(session_file_in(&home, "claude", other), None);
        assert_eq!(STORE_WALKS.with(|walks| walks.get()) - before, 1);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A remembered path that no longer exists must not be answered with: the
    /// session may have moved, so one walk finds it again.
    #[test]
    fn a_remembered_transcript_that_moved_is_searched_for_once() {
        let session = "0198e2c0-5555-4000-8000-000000000002";
        let home = home_with("claude", session, CLAUDE_TRANSCRIPT);
        let old = session_file_in(&home, "claude", session).expect("not found");
        let moved = home
            .join(".claude/projects/-home-someone-elsewhere")
            .join(old.file_name().unwrap());
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&old, &moved).unwrap();

        assert_eq!(session_file_in(&home, "claude", session), Some(moved));

        std::fs::remove_dir_all(&home).ok();
    }

    /// Appended lines are the only ones read the second time, and the answer
    /// is the one a read of the whole file gives.
    #[test]
    fn a_second_read_parses_only_the_appended_lines() {
        let session = "0198e2c0-5555-4000-8000-000000000003";
        let home = home_with("claude", session, &claude_turn("r1", 10));
        let path = session_file_in(&home, "claude", session).unwrap();

        let first = last_turn_at("claude", &path).unwrap();
        assert_eq!(first.tokens.input, 10);
        let first_len = std::fs::metadata(&path).unwrap().len();
        assert_eq!(saved_offset(&path), Some(first_len));

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(claude_turn("r2", 20).as_bytes()).unwrap();
        drop(file);
        let second = last_turn_at("claude", &path).unwrap();
        assert_eq!(second.tokens.input, 20);
        assert_eq!(
            saved_offset(&path),
            Some(std::fs::metadata(&path).unwrap().len())
        );

        // The same file read from nothing: what a full read answers.
        TAIL_READS
            .lock()
            .unwrap()
            .remove(&("claude".to_string(), path.clone()));
        let full = last_turn_at("claude", &path).unwrap();
        assert_eq!(full.tokens, second.tokens);
        assert_eq!(full.id, second.id);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A line the agent is half-way through writing is not parsed, and is
    /// read whole once its newline lands.
    #[test]
    fn a_half_written_line_is_left_for_the_next_read() {
        let session = "0198e2c0-5555-4000-8000-000000000004";
        let first = claude_turn("r1", 10);
        let home = home_with("claude", session, &first);
        let path = session_file_in(&home, "claude", session).unwrap();
        last_turn_at("claude", &path).unwrap();

        let second = claude_turn("r2", 20);
        let (head, tail) = second.split_at(second.len() / 2);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(head.as_bytes()).unwrap();
        assert_eq!(last_turn_at("claude", &path).unwrap().tokens.input, 10);
        assert_eq!(saved_offset(&path), Some(first.len() as u64));

        file.write_all(tail.as_bytes()).unwrap();
        drop(file);
        assert_eq!(last_turn_at("claude", &path).unwrap().tokens.input, 20);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A rewritten transcript — shorter, as after a compaction — is read from
    /// its start rather than from an offset that no longer means anything.
    #[test]
    fn a_shrunken_or_replaced_transcript_is_read_from_the_start() {
        let session = "0198e2c0-5555-4000-8000-000000000005";
        let long = claude_turn("r1", 10) + &claude_turn("r2", 20) + &claude_turn("r3", 30);
        let home = home_with("claude", session, &long);
        let path = session_file_in(&home, "claude", session).unwrap();
        assert_eq!(last_turn_at("claude", &path).unwrap().tokens.input, 30);

        std::fs::write(&path, claude_turn("n1", 7)).unwrap();
        assert_eq!(last_turn_at("claude", &path).unwrap().tokens.input, 7);

        // Replaced by a new file under the same name, longer than the offset
        // the old one left, so only its identity says it is not a
        // continuation. Renamed over the old file while a handle keeps the old
        // inode alive, so the new one cannot be handed the same number; and
        // its first line is longer than the one read before, so a read from
        // the old offset would start inside it and keep the old file's turn.
        let none = BTreeMap::new();
        assert_eq!(read_transcript("claude", &path, &none).context, 7);
        let keep_old_inode = std::fs::File::open(&path).unwrap();
        let replacement = claude_turn("a-much-longer-request-id", 1)
            + &claude_turn("m2", 2)
            + &claude_turn("m3", 3)
            + &claude_turn("m4", 4);
        let staged = path.with_extension("staged");
        std::fs::write(&staged, replacement).unwrap();
        std::fs::rename(&staged, &path).unwrap();
        assert_eq!(last_turn_at("claude", &path).unwrap().tokens.input, 4);
        // Summed, so the turn the old file held (7) cannot hide in the count.
        let replaced = read_transcript("claude", &path, &none).total.unwrap();
        assert_eq!((replaced.turns, replaced.tokens.input), (4, 1 + 2 + 3 + 4));
        drop(keep_old_inode);

        std::fs::remove_dir_all(&home).ok();
    }

    /// The board's live reading after an append equals a read of the whole
    /// file, and the second read starts at the first one's end.
    #[test]
    fn a_second_live_read_matches_a_full_read_of_the_grown_file() {
        let session = "0198e2c0-5555-4000-8000-000000000006";
        // `r1` appears twice: the repeat of a request must still be banked once
        // across the two reads.
        let home = home_with(
            "claude",
            session,
            &(claude_turn("r1", 10) + &claude_turn("r1", 10)),
        );
        let path = session_file_in(&home, "claude", session).unwrap();
        let prices = BTreeMap::new();
        let first = read_transcript("claude", &path, &prices);
        assert_eq!(first.total.as_ref().unwrap().turns, 1);
        let first_len = std::fs::metadata(&path).unwrap().len();
        let offset_of = |path: &Path| {
            TRANSCRIPT_FOLDS
                .lock()
                .unwrap()
                .get(&("claude".to_string(), path.to_path_buf()))
                .map(|kept| kept.offset)
        };
        assert_eq!(offset_of(&path), Some(first_len));

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        for line in [
            claude_turn("r1", 10),
            claude_turn("r2", 20),
            claude_turn("r3", 30),
        ] {
            file.write_all(line.as_bytes()).unwrap();
        }
        drop(file);
        let second = read_transcript("claude", &path, &prices);
        assert_eq!(
            offset_of(&path),
            Some(std::fs::metadata(&path).unwrap().len())
        );

        TRANSCRIPT_FOLDS
            .lock()
            .unwrap()
            .remove(&("claude".to_string(), path.clone()));
        let full = read_transcript("claude", &path, &prices);
        let (second, full) = (second.total.unwrap(), full.total.unwrap());
        assert_eq!(second.turns, 3);
        assert_eq!(second.turns, full.turns);
        assert_eq!(second.tokens, full.tokens);
        assert_eq!(second.ctx_peak, full.ctx_peak);
        assert_eq!(second.cost_usd, full.cost_usd);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A transcript rewritten shorter, or priced by a different table, is
    /// read from the start: the kept totals describe something else.
    #[test]
    fn a_live_read_starts_over_when_the_file_shrank_or_the_prices_changed() {
        let session = "0198e2c0-5555-4000-8000-000000000007";
        let home = home_with(
            "claude",
            session,
            &(claude_turn("r1", 10) + &claude_turn("r2", 20) + &claude_turn("r3", 30)),
        );
        let path = session_file_in(&home, "claude", session).unwrap();
        let none = BTreeMap::new();
        assert_eq!(
            read_transcript("claude", &path, &none).total.unwrap().turns,
            3
        );

        std::fs::write(&path, claude_turn("n1", 7)).unwrap();
        let after = read_transcript("claude", &path, &none);
        assert_eq!(after.total.unwrap().turns, 1);
        assert_eq!(after.context, 7);

        let priced = BTreeMap::from([(
            "claude-opus-5".to_string(),
            ModelPrice {
                input: 1.0,
                ..ModelPrice::default()
            },
        )]);
        let before = read_transcript("claude", &path, &none).total.unwrap();
        let with = read_transcript("claude", &path, &priced).total.unwrap();
        assert_ne!(before.cost_usd, with.cost_usd);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A file that grew but carries an older modified time than the one read
    /// was rewritten, not appended to, even though its inode is the same and
    /// its offset still falls inside it.
    #[test]
    fn a_longer_file_with_an_older_modified_time_is_read_from_the_start() {
        let session = "0198e2c0-5555-4000-8000-000000000008";
        let home = home_with("claude", session, &claude_turn("r1", 10));
        let path = session_file_in(&home, "claude", session).unwrap();
        let none = BTreeMap::new();
        read_transcript("claude", &path, &none);
        assert_eq!(last_turn_at("claude", &path).unwrap().tokens.input, 10);

        // The first line is longer than the one read, so a read from the old
        // offset would begin inside it.
        let rewritten = claude_turn("a-much-longer-request-id", 1000)
            + &claude_turn("r2", 2000)
            + &claude_turn("r3", 3000);
        let handle = std::fs::File::create(&path).unwrap();
        std::io::Write::write_all(&mut &handle, rewritten.as_bytes()).unwrap();
        handle
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000))
            .unwrap();
        drop(handle);

        assert_eq!(
            read_transcript("claude", &path, &none).total.unwrap().turns,
            3
        );
        assert_eq!(last_turn_at("claude", &path).unwrap().tokens.input, 3000);

        std::fs::remove_dir_all(&home).ok();
    }

    /// `spoolway models refresh` mid-lane reprices the models a transcript
    /// already used, and the next read answers as a full read would.
    #[test]
    fn a_live_read_follows_a_price_refresh_made_between_reads() {
        let session = "0198e2c0-5555-4000-8000-000000000009";
        let home = home_with("claude", session, &claude_turn("r1", 1_000_000));
        let path = session_file_in(&home, "claude", session).unwrap();
        let write_price = |input: f64| {
            let table = serde_json::json!({
                "source": "fixture",
                "license": "MIT",
                "generated": "2026-09-09",
                "models": { "claude-opus-5": { "input": input } },
            });
            std::fs::create_dir_all(home.join(".spoolway")).unwrap();
            std::fs::write(
                home.join(".spoolway/model-prices.json"),
                serde_json::to_vec(&table).unwrap(),
            )
            .unwrap();
        };
        crate::platform::test_home::with_home(&home, || {
            let none = BTreeMap::new();
            write_price(2.0);
            let before = read_transcript("claude", &path, &none).total.unwrap();

            write_price(9.0);
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            file.write_all(claude_turn("r2", 1_000_000).as_bytes())
                .unwrap();
            drop(file);
            let kept = read_transcript("claude", &path, &none).total.unwrap();

            TRANSCRIPT_FOLDS
                .lock()
                .unwrap()
                .remove(&("claude".to_string(), path.clone()));
            let full = read_transcript("claude", &path, &none).total.unwrap();
            assert_eq!(kept.cost_usd, full.cost_usd);
            assert_ne!(before.cost_usd, kept.cost_usd);
        });

        std::fs::remove_dir_all(&home).ok();
    }

    /// A settled session read once — as the eval tab's sweep reads all of
    /// history — leaves no fold behind, while one being written does.
    #[test]
    fn only_a_recently_written_transcript_keeps_its_fold() {
        let session = "0198e2c0-5555-4000-8000-00000000000a";
        let home = home_with("claude", session, &claude_turn("r1", 10));
        let path = session_file_in(&home, "claude", session).unwrap();
        let none = BTreeMap::new();
        let key = ("claude".to_string(), path.clone());

        read_transcript("claude", &path, &none);
        assert!(TRANSCRIPT_FOLDS.lock().unwrap().contains_key(&key));

        let handle = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        handle
            .set_modified(std::time::SystemTime::now() - KEEP_FOLD_FOR * 2)
            .unwrap();
        drop(handle);
        assert_eq!(read_transcript("claude", &path, &none).context, 10);
        assert!(!TRANSCRIPT_FOLDS.lock().unwrap().contains_key(&key));

        std::fs::remove_dir_all(&home).ok();
    }

    /// A repro of the lookup this fixed: `session_file_in` used to read only
    /// the files directly inside a project directory, one level below
    /// `sessions_dir`, so nothing nested any deeper was ever found. This
    /// fixture nests one level deeper than that — under a bare `subagents/`,
    /// looser than the real `<parent-session>/subagents/` Claude Code
    /// actually writes (see [`parent_session_in_names_the_session_a_subagent_transcript_sits_under`]
    /// for that layout) — which is already enough to prove the walk is no
    /// longer bounded to one level at all.
    #[test]
    fn session_file_in_finds_a_subagent_transcript_nested_under_subagents() {
        let session = "0198e2c0-2222-4000-8000-000000000010";
        let subagent = "agent-01k2ffed";
        let root = home_with("claude", session, CLAUDE_TRANSCRIPT);
        let subagents_dir = root
            .join(".claude/projects/-home-someone-work")
            .join("subagents");
        std::fs::create_dir_all(&subagents_dir).unwrap();
        std::fs::write(
            subagents_dir.join(format!("{subagent}.jsonl")),
            CLAUDE_TRANSCRIPT,
        )
        .unwrap();

        let path = session_file_in(&root, "claude", subagent);
        assert!(
            path.is_some(),
            "a subagent transcript next to its parent must be found by its own id"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    /// Real layout, not the looser one [`session_file_in_finds_a_subagent_transcript_nested_under_subagents`]
    /// uses: a subagent's transcript sits under a directory named after its
    /// parent session, so `parent_session_in` must read that name back out of
    /// the path rather than off the subagent's own id, which carries nothing
    /// of its parent at all.
    #[test]
    fn parent_session_in_names_the_session_a_subagent_transcript_sits_under() {
        let parent = "0198e2c0-2222-4000-8000-000000000011";
        let subagent = "agent-01k2ffed";
        let root = home_with("claude", parent, CLAUDE_TRANSCRIPT);
        let subagents_dir = root
            .join(".claude/projects/-home-someone-work")
            .join(parent)
            .join("subagents");
        std::fs::create_dir_all(&subagents_dir).unwrap();
        std::fs::write(
            subagents_dir.join(format!("{subagent}.jsonl")),
            CLAUDE_TRANSCRIPT,
        )
        .unwrap();

        assert_eq!(
            parent_session_in(&root, "claude", subagent),
            Some(parent.to_string())
        );
        assert_eq!(
            parent_session_in(&root, "claude", parent),
            None,
            "a root session's own transcript is not anyone's subagent"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_claude_lane_is_priced_from_the_map_and_banks_each_request_once() {
        let session = "0198e2c0-2222-4000-8000-000000000002";
        let home = home_with("claude", session, CLAUDE_TRANSCRIPT);

        let path = session_file_in(&home, "claude", session).expect("transcript not found");
        let harvest = harvest_file("claude", &path, &prices()).expect("nothing harvested");

        // req_1 spans two records and is banked once.
        assert_eq!(harvest.turns, 2);
        assert_eq!(harvest.tokens.output, 268 + 516);
        assert_eq!(harvest.tokens.cache_write(), 21342 + 2169);
        assert_eq!(harvest.tokens.cache_read, 42609);
        // req_2 is the fullest point: 2 fresh + 42609 read back from cache.
        // Claude Code records no cost, so the price map is what answers.
        let cost = harvest.cost_usd.expect("no price matched");
        let expected = (4.0 * 5.0 + 784.0 * 25.0 + 42609.0 * 0.5 + 23511.0 * 6.25) / 1e6;
        assert!((cost - expected).abs() < 1e-9, "{cost} vs {expected}");

        std::fs::remove_dir_all(&home).ok();
    }

    /// One request under the threshold and one over it, for a model that prices
    /// a tier at 100k tokens. Turn one is 1k in and 100 out; turn two is 150k
    /// of prompt (50k fresh, 100k cached) and 200 out.
    const TIERED_TRANSCRIPT: &str = r#"{"type":"assistant","requestId":"req_1","uuid":"b","timestamp":"2026-08-04T06:14:20.000Z","message":{"model":"claude-tiered","usage":{"input_tokens":1000,"output_tokens":100,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
{"type":"assistant","requestId":"req_2","uuid":"d","timestamp":"2026-08-04T06:14:44.000Z","message":{"model":"claude-tiered","usage":{"input_tokens":50000,"output_tokens":200,"cache_read_input_tokens":100000,"cache_creation_input_tokens":0}}}
"#;

    /// A price table whose `claude-tiered` charges double from 100k prompt
    /// tokens up, on every class.
    fn tiered_prices() -> BTreeMap<String, ModelPrice> {
        let base = Rates {
            input: 1.0,
            output: 10.0,
            cache_read: 0.1,
            ..Rates::default()
        };
        let over = Rates {
            input: 2.0,
            output: 20.0,
            cache_read: 0.2,
            ..Rates::default()
        };
        BTreeMap::from([(
            "claude-tiered".to_string(),
            ModelPrice {
                input: base.input,
                output: base.output,
                cache_read: base.cache_read,
                tier: Some(PriceTier {
                    above_k: 100,
                    rates: over,
                }),
                ..ModelPrice::default()
            },
        )])
    }

    /// The tier depends on one request's prompt, which a summed delta cannot
    /// show, so each turn is priced alone and only the costs are added.
    #[test]
    fn a_turn_over_the_threshold_is_charged_whole_at_the_tier_rates() {
        let session = "0198e2c0-2222-4000-8000-000000000021";
        let home = home_with("claude", session, TIERED_TRANSCRIPT);
        let path = session_file_in(&home, "claude", session).expect("transcript not found");

        let harvest = harvest_file("claude", &path, &tiered_prices()).expect("nothing harvested");

        let first = (1_000.0 * 1.0 + 100.0 * 10.0) / 1e6;
        let second = (50_000.0 * 2.0 + 200.0 * 20.0 + 100_000.0 * 0.2) / 1e6;
        let cost = harvest.cost_usd.expect("a priced lane has a cost");
        assert!(
            (cost - (first + second)).abs() < 1e-12,
            "{cost} vs {}",
            first + second
        );

        std::fs::remove_dir_all(&home).ok();
    }

    /// Writing a price for a model must not drop the table's tier: a
    /// 150,000-token Haiku turn is banked at the tier's $0.50 per million
    /// input tokens ($0.075), and the turn lands in `tier_tokens`. Before the
    /// tier was kept, the same turn was banked at $0.015.
    #[test]
    fn a_row_that_writes_a_price_still_banks_a_large_turn_at_the_tier_rate() {
        let session = "0198e2c0-2222-4000-8000-000000000041";
        let transcript = r#"{"type":"assistant","requestId":"req_1","uuid":"b","timestamp":"2026-08-04T06:14:20.000Z","message":{"model":"claude-haiku-5-5","usage":{"input_tokens":150000,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
"#;
        let home = home_with("claude", session, transcript);
        let path = session_file_in(&home, "claude", session).expect("transcript not found");
        let config = BTreeMap::from([(
            "claude-haiku-5-5".to_string(),
            ModelPrice {
                input: 0.10,
                ..ModelPrice::default()
            },
        )]);
        let prices = crate::platform::test_home::with_home(&home, || {
            BTreeMap::from([(
                "claude-haiku-5-5".to_string(),
                crate::models::resolve(&config, "claude-haiku-5-5")
                    .price
                    .unwrap(),
            )])
        });

        let harvest = harvest_file("claude", &path, &prices).expect("nothing harvested");

        let cost = harvest.cost_usd.expect("a priced lane has a cost");
        assert!((cost - 0.075).abs() < 1e-12, "{cost}");
        assert_eq!(harvest.tier_tokens.input, 150_000);
    }

    /// The split `spoolway eval` re-prices from: only the turn over the
    /// threshold lands in `tier_tokens`, and the second bank subtracts it.
    #[test]
    fn the_harvest_banks_the_turns_over_the_threshold_and_a_second_bank_subtracts_them() {
        let session = "0198e2c0-2222-4000-8000-000000000031";
        let home = home_with("claude", session, TIERED_TRANSCRIPT);
        let path = session_file_in(&home, "claude", session).expect("transcript not found");
        let harvest = harvest_file("claude", &path, &tiered_prices()).expect("nothing harvested");

        let over = Tokens {
            input: 50_000,
            output: 200,
            cache_read: 100_000,
            ..Tokens::default()
        };
        assert_eq!(harvest.tier_tokens, over);

        let mut banked = entry_for(session, &harvest);
        assert_eq!(banked.tier_tokens, over);
        let line = serde_json::to_string(&banked).unwrap();
        assert!(line.contains("\"tier_tokens\""), "{line}");

        // Nothing new: the whole split is already banked.
        assert!(banked_delta(session, std::slice::from_ref(&banked), &harvest).is_none());

        // One token more, none of it over the threshold: the split stays put.
        let mut more = Harvest {
            tokens: Tokens {
                input: harvest.tokens.input + 1,
                ..harvest.tokens
            },
            ..harvest
        };
        let delta = banked_delta(session, std::slice::from_ref(&banked), &more).unwrap();
        assert!(delta.tier_tokens.is_zero());

        // A split larger than the harvest's saturates at zero.
        banked.tier_tokens.input += 10;
        more.tier_tokens = over;
        let delta = banked_delta(session, &[banked], &more).unwrap();
        assert_eq!(delta.tier_tokens.input, 0);

        std::fs::remove_dir_all(&home).ok();
    }

    /// Nothing banked a split before, so the harvest's whole share is new;
    /// the line still cannot claim more than the tokens it carries.
    #[test]
    fn a_delta_limits_its_split_to_its_own_tokens() {
        let session = "0198e2c0-2222-4000-8000-000000000033";
        let home = home_with("claude", session, TIERED_TRANSCRIPT);
        let path = session_file_in(&home, "claude", session).expect("transcript not found");
        let harvest = harvest_file("claude", &path, &tiered_prices()).expect("nothing harvested");
        let earlier = Entry {
            tokens: Tokens {
                input: 50_000,
                cache_read: 100_000,
                output: 200,
                ..Tokens::default()
            },
            tier_tokens: Tokens::default(),
            turns: 1,
            ..entry_for(session, &harvest)
        };

        let delta = banked_delta(session, &[earlier], &harvest).expect("a first turn is new");
        assert_eq!(delta.tokens.input, 1_000);
        assert_eq!(delta.tier_tokens, delta.tier_tokens.within(&delta.tokens));
        assert_eq!(delta.tier_tokens.input, 1_000);
        std::fs::remove_dir_all(&home).ok();
    }

    /// An untiered lane's line is byte-for-byte the shape it always was.
    #[test]
    fn an_untiered_line_is_written_without_tier_tokens() {
        let session = "0198e2c0-2222-4000-8000-000000000032";
        let home = home_with("claude", session, CLAUDE_TRANSCRIPT);
        let path = session_file_in(&home, "claude", session).expect("transcript not found");
        let harvest = harvest_file("claude", &path, &prices()).expect("nothing harvested");
        assert!(harvest.tier_tokens.is_zero());
        let line = serde_json::to_string(&entry_for(session, &harvest)).unwrap();
        assert!(!line.contains("tier_tokens"), "{line}");
        std::fs::remove_dir_all(&home).ok();
    }

    /// The ledger line `bank_dir_session` would write for `harvest`.
    fn entry_for(session: &str, harvest: &Harvest) -> Entry {
        let (repo, _, _root_guard) = fixture("tier-tokens-entry");
        bank_dir_session(
            &repo,
            "claude",
            session,
            "/work",
            jiff::Timestamp::now(),
            &[],
            harvest,
        )
        .expect("a line")
    }

    /// A prompt of exactly the threshold is not over it.
    #[test]
    fn a_turn_exactly_at_the_threshold_stays_at_the_base_rates() {
        let session = "0198e2c0-2222-4000-8000-000000000022";
        let transcript = r#"{"type":"assistant","requestId":"req_1","uuid":"b","message":{"model":"claude-tiered","usage":{"input_tokens":100000,"output_tokens":100,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
"#;
        let home = home_with("claude", session, transcript);
        let path = session_file_in(&home, "claude", session).expect("transcript not found");

        let harvest = harvest_file("claude", &path, &tiered_prices()).expect("nothing harvested");

        let expected = (100_000.0 * 1.0 + 100.0 * 10.0) / 1e6;
        assert!((harvest.cost_usd.unwrap() - expected).abs() < 1e-12);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A model with no tier costs what pricing the summed tokens always gave.
    #[test]
    fn an_untiered_model_banks_the_same_cost_as_pricing_the_summed_tokens() {
        let session = "0198e2c0-2222-4000-8000-000000000023";
        let home = home_with("claude", session, CLAUDE_TRANSCRIPT);
        let path = session_file_in(&home, "claude", session).expect("transcript not found");

        let harvest = harvest_file("claude", &path, &prices()).expect("nothing harvested");

        let summed = price(&prices(), &harvest.model, &harvest.tokens).expect("no price matched");
        let cost = harvest.cost_usd.expect("a priced lane has a cost");
        assert!((cost - summed).abs() < 1e-9, "{cost} vs {summed}");

        std::fs::remove_dir_all(&home).ok();
    }

    /// One turn with no price makes the lane's cost unknown. Summing only the
    /// priced turns would bank a figure that reads as complete.
    #[test]
    fn a_turn_whose_model_has_no_price_leaves_the_cost_absent() {
        let session = "0198e2c0-2222-4000-8000-000000000024";
        let transcript = format!(
            "{TIERED_TRANSCRIPT}{}",
            r#"{"type":"assistant","requestId":"req_3","uuid":"e","message":{"model":"mystery-model","usage":{"input_tokens":10,"output_tokens":10,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
"#
        );
        let home = home_with("claude", session, &transcript);
        let path = session_file_in(&home, "claude", session).expect("transcript not found");

        let harvest = harvest_file("claude", &path, &tiered_prices()).expect("nothing harvested");
        assert_eq!(harvest.cost_usd, None);

        std::fs::remove_dir_all(&home).ok();
    }

    /// `seen` above only catches a repeat by its id, and Claude Code is not
    /// the only format this reads — the next adapter added may write no id
    /// at all, the way codex's own `token_count` line does not. Two
    /// consecutive records with identical model, tokens and cost stand in
    /// for that adapter repeating one request's usage the same way Claude
    /// Code does per content block; a third, genuinely different record
    /// proves the fallback is not just collapsing everything id-less into
    /// one turn.
    #[test]
    fn a_repeated_turn_with_no_id_is_deduped_the_same_as_one_with_a_repeated_id() {
        let session = "0198e2c0-2222-4000-8000-000000000009";
        let transcript = r#"{"type":"user","message":{"role":"user","content":"hi"},"uuid":"a","timestamp":"2026-08-04T06:14:15.743Z"}
{"type":"assistant","uuid":"b","timestamp":"2026-08-04T06:14:20.000Z","message":{"model":"claude-opus-5","usage":{"input_tokens":2,"output_tokens":268,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
{"type":"assistant","uuid":"c","timestamp":"2026-08-04T06:14:21.000Z","message":{"model":"claude-opus-5","usage":{"input_tokens":2,"output_tokens":268,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
{"type":"assistant","uuid":"d","timestamp":"2026-08-04T06:14:44.000Z","message":{"model":"claude-opus-5","usage":{"input_tokens":2,"output_tokens":516,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
"#;
        let home = home_with("claude", session, transcript);
        let path = session_file_in(&home, "claude", session).expect("transcript not found");
        let harvest = harvest_file("claude", &path, &BTreeMap::new()).expect("nothing harvested");

        assert_eq!(
            harvest.turns, 2,
            "the repeated record must be banked once, and the different one kept"
        );
        assert_eq!(harvest.tokens.output, 268 + 516);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A lane whose transcript ends on one of Claude Code's synthetic
    /// messages must still be banked under the model that actually answered,
    /// with the real last turn's size — not `<synthetic>` and not zero.
    #[test]
    fn a_synthetic_turn_contributes_no_model_context_or_turn_count() {
        let session = "0198e2c0-8888-4000-8000-000000000008";
        let home = home_with(
            "claude",
            session,
            &format!("{CLAUDE_TRANSCRIPT}{CLAUDE_SYNTHETIC}"),
        );
        let path = session_file_in(&home, "claude", session).expect("transcript not found");

        let harvest = harvest_file("claude", &path, &BTreeMap::new()).expect("nothing harvested");
        assert_eq!(
            harvest.model, "claude-opus-5",
            "the synthetic turn must not overwrite the real model"
        );
        assert_eq!(
            harvest.turns, 2,
            "the synthetic turn must not be counted as a turn"
        );

        // req_2, the last *real* turn: 2 input, 42609 cache-read, 2169
        // cache-write. If the synthetic turn's all-zero usage is read as the
        // conversation's size, this comes back 0 instead.
        let size = last_turn_size_at("claude", &path).expect("nothing sized");
        assert_eq!(
            size,
            2 + 42609 + 2169,
            "a synthetic turn must not report the conversation as empty"
        );

        std::fs::remove_dir_all(&home).ok();
    }

    /// Sizing reads the *last* turn, not the sum of every turn `harvest_file`
    /// banks — the second pi record's own usage, not the two turns added
    /// together.
    #[test]
    fn last_turn_size_reads_the_final_turn_not_the_sum() {
        let session = "0198e2c0-4444-4000-8000-000000000004";
        let home = home_with("pi", session, PI_TRANSCRIPT);
        let path = session_file_in(&home, "pi", session).expect("transcript not found");

        let size = last_turn_size_at("pi", &path).expect("nothing sized");

        // The final turn alone: input 26, cacheRead 6048, no cache write.
        assert_eq!(size, 26 + 6048);

        std::fs::remove_dir_all(&home).ok();
    }

    /// The reason `ctx_peak` exists at all: a session that grows large and
    /// then comes back down — a compaction — must still be told apart from
    /// one that never got close. `PI_TRANSCRIPT`'s own two turns happen to
    /// grow, so this one shrinks instead: the first turn is the largest, the
    /// second and last is small, and `harvest_file`'s `ctx_peak` has to be
    /// the first's reading, not the last's.
    #[test]
    fn ctx_peak_is_the_largest_turn_even_when_it_is_not_the_last() {
        let shrinking = r#"{"type":"message","id":"t1","message":{"role":"assistant","model":"m","usage":{"input":90000,"output":10,"cacheRead":0,"cacheWrite":0}}}
{"type":"message","id":"t2","message":{"role":"assistant","model":"m","usage":{"input":100,"output":10,"cacheRead":0,"cacheWrite":0}}}
"#;
        let session = "0198e2c0-4444-4000-8000-000000000044";
        let home = home_with("pi", session, shrinking);
        let path = session_file_in(&home, "pi", session).expect("transcript not found");

        // The last turn alone is the small one — `last_turn_size_at` and
        // `ctx_peak` must disagree, or this is not testing anything.
        assert_eq!(last_turn_size_at("pi", &path), Some(100));

        let harvest = harvest_file("pi", &path, &BTreeMap::new()).expect("nothing harvested");
        assert_eq!(harvest.ctx_peak, 90000);

        std::fs::remove_dir_all(&home).ok();
    }

    /// The board reads a live lane's transcript once and gets every figure
    /// off it: how big the conversation has got, what it has produced, and
    /// what it spent doing so. The last two are sums over every request, which
    /// is exactly where Claude Code's repeated assistant lines would double
    /// them if they were not banked once each.
    #[test]
    fn a_live_transcript_gives_its_size_and_its_spend_in_one_pass() {
        let session = "0198e2c0-6666-4000-8000-000000000006";
        let home = home_with("claude", session, CLAUDE_TRANSCRIPT);
        let path = session_file_in(&home, "claude", session).expect("transcript not found");

        let live = live_of("claude", "s", true, &path, &BTreeMap::new()).expect("nothing read");

        // The same last turn `last_turn_size_at` sizes, and the same totals
        // `harvest_file` banks — one read rather than two.
        assert_eq!(live.context, 2 + 42609 + 2169);
        assert_eq!(live.harvest.tokens.output, 268 + 516);

        let banked = harvest_file("claude", &path, &BTreeMap::new()).expect("nothing harvested");
        assert_eq!(
            live.harvest.tokens.output, banked.tokens.output,
            "the board and the ledger must agree about one transcript"
        );
        // Priced the same way, off the same reading: what the board shows a
        // step running is what the ledger banks when it settles.
        assert_eq!(
            price(&prices(), &live.harvest.model, &live.harvest.tokens),
            price(&prices(), &banked.model, &banked.tokens)
        );

        std::fs::remove_dir_all(&home).ok();
    }

    /// The claude shape splits a cache write across two possible fields; a
    /// transcript with no `cache_creation` breakdown falls back to the
    /// undifferentiated one, exactly as `harvest_file` already does.
    #[test]
    fn last_turn_size_sums_input_cache_read_and_cache_write() {
        let session = "0198e2c0-5555-4000-8000-000000000005";
        let home = home_with("claude", session, CLAUDE_TRANSCRIPT);
        let path = session_file_in(&home, "claude", session).expect("transcript not found");

        let size = last_turn_size_at("claude", &path).expect("nothing sized");

        // req_2, the transcript's last record: 2 input, 42609 cache-read,
        // 2169 cache-write.
        assert_eq!(size, 2 + 42609 + 2169);

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_session_that_was_never_written_is_absence_not_failure() {
        let home = crate::scratch::root("usage-empty");
        std::fs::create_dir_all(&home).unwrap();
        assert!(session_file_in(&home, "pi", "0198e2c0-3333-4000-8000-000000000003").is_none());
        assert!(
            harvest(
                "nushell",
                "0198e2c0-3333-4000-8000-000000000003",
                &BTreeMap::new(),
                true
            )
            .is_none()
        );
    }

    #[test]
    fn the_ledger_round_trips_and_survives_a_bad_line() {
        let dir = crate::scratch::root("usage-ledger");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("usage.jsonl");
        std::fs::remove_file(&path).ok();

        let entry = Entry {
            task: "login".into(),
            plan: Some("auth".into()),
            step: "review".into(),
            pipeline: "default".into(),
            round: 2,
            wall_s: 214,
            turns: 9,
            tokens: Tokens {
                input: 2,
                output: 516,
                cache_read: 42609,
                cache_write_5m: 2169,
                cache_write_1h: 0,
                reasoning: 0,
            },
            cost_usd: Some(0.41),
            pipeline_version: "1.1".into(),
            outcome: Some("pass".into()),
            run: Some("r00001".into()),
            ..Entry::neutral()
        };
        let line = serde_json::to_string(&entry).unwrap();
        std::fs::write(&path, format!("{line}\nnot json at all\n\n{line}\n")).unwrap();

        let back = read_at(&path).unwrap();
        assert_eq!(back.len(), 2, "a bad line must cost only itself");
        assert_eq!(back[0].task, "login");
        assert_eq!(back[0].tokens.cache_read, 42609);
        assert_eq!(back[0].cost_usd, Some(0.41));
        assert_eq!(back[0].pipeline_version, "1.1");
        assert_eq!(back[0].outcome.as_deref(), Some("pass"));
        assert_eq!(back[0].run.as_deref(), Some("r00001"));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// `trial_group` is a trial arm's alone: an ordinary line never writes
    /// the key at all, and an arm's line writes it beside `trial`, so a
    /// ledger reader can tell the two apart by the key's presence.
    #[test]
    fn trial_group_is_absent_on_an_ordinary_line_and_beside_trial_on_an_arms() {
        let ordinary = serde_json::to_string(&minimal_entry("plain")).unwrap();
        assert!(!ordinary.contains("trial_group"), "{ordinary}");
        assert!(!ordinary.contains("\"trial\""), "{ordinary}");

        let mut arm = minimal_entry("plain-1");
        arm.trial = Some("t1".into());
        arm.trial_group = Some("plain".into());
        let line = serde_json::to_string(&arm).unwrap();
        assert!(line.contains("\"trial\":\"t1\""), "{line}");
        assert!(line.contains("\"trial_group\":\"plain\""), "{line}");
        let back: Entry = serde_json::from_str(&ordinary).unwrap();
        assert_eq!(back.trial_group, None);
    }

    /// `routine` is a routine copy's alone: a line for any other task never
    /// writes the key, so it reads exactly as it did before the field
    /// existed, and a copy's line writes the routine's id as it was given.
    #[test]
    fn routine_is_absent_on_an_ordinary_line_and_written_on_a_copys() {
        let ordinary = serde_json::to_string(&minimal_entry("plain")).unwrap();
        assert!(!ordinary.contains("routine"), "{ordinary}");

        let mut copy = minimal_entry("release-6");
        copy.routine = Some("release".into());
        let line = serde_json::to_string(&copy).unwrap();
        assert!(line.contains("\"routine\":\"release\""), "{line}");
        let back: Entry = serde_json::from_str(&ordinary).unwrap();
        assert_eq!(back.routine, None);
    }

    fn minimal_entry(task: &str) -> Entry {
        Entry {
            ts: crate::clock::rfc3339(jiff::Timestamp::now()),
            task: task.to_string(),
            step: "implement".into(),
            pipeline: "default".into(),
            agent: "pi".into(),
            kind: "pi".into(),
            model: "priced-model".into(),
            ..Entry::neutral()
        }
    }

    /// A line written before `pipeline_version` existed, or one still
    /// carrying the retired `version`/`commit` fingerprint, still parses —
    /// the fingerprint is never read back as a pipeline version, and the
    /// missing key reads as `1.0`, the same as a pipeline file that never
    /// raised its own.
    #[test]
    fn a_line_with_no_pipeline_version_reads_as_1_0_and_a_fingerprint_line_still_parses() {
        let old = r#"{"ts":"2026-08-04T06:14:15+00:00","task":"login","step":"review","pipeline":"default","agent":"claude","kind":"claude","model":"claude-opus-5","session":"s","tokens":{"input":1,"output":1,"cache_read":0,"cache_write_5m":0,"cache_write_1h":0,"reasoning":0},"version":"3f9a1c04","commit":"a91c33e"}"#;
        let entry: Entry = serde_json::from_str(old).unwrap();
        assert_eq!(entry.pipeline_version, "1.0");

        let newer = r#"{"ts":"2026-08-04T06:14:15+00:00","task":"login","step":"review","pipeline":"default","agent":"claude","kind":"claude","model":"claude-opus-5","session":"s","tokens":{"input":1,"output":1,"cache_read":0,"cache_write_5m":0,"cache_write_1h":0,"reasoning":0}}"#;
        let entry: Entry = serde_json::from_str(newer).unwrap();
        assert_eq!(entry.pipeline_version, "1.0");
    }

    /// A lane line that spent something, for the totals to tell apart.
    fn spend_entry(task: &str, step: &str, output: u64, cost: f64, wall_s: i64) -> Entry {
        Entry {
            step: step.into(),
            tokens: Tokens {
                output,
                ..Tokens::default()
            },
            cost_usd: Some(cost),
            wall_s,
            session: format!("{task}-{step}"),
            ..minimal_entry(task)
        }
    }

    /// Asserts that two totals give the same answer to every question the
    /// board and the dispatcher ask about `tasks`, and counted the same lines.
    fn same_answers(a: &LedgerTotals, b: &LedgerTotals, tasks: &[&str]) {
        assert_eq!(a.lines, b.lines, "a line was counted twice or missed");
        for task in tasks {
            for step in ["implement", "review"] {
                assert_eq!(
                    a.spent_at(task, step),
                    b.spent_at(task, step),
                    "{task} {step}"
                );
                assert_eq!(
                    a.cost_at(task, step),
                    b.cost_at(task, step),
                    "{task} {step}"
                );
                assert_eq!(
                    a.lane_time_at(task, step),
                    b.lane_time_at(task, step),
                    "{task} {step}"
                );
            }
            let session = format!("{task}-implement");
            assert_eq!(
                a.session(&session).tokens.output,
                b.session(&session).tokens.output
            );
        }
    }

    /// A ledger line that will not parse stays out of the totals, and the
    /// problem log says how many were left out. Fails while the line is
    /// skipped without a word.
    #[test]
    fn an_unreadable_ledger_line_is_written_to_the_problem_log() {
        let (repo, _, _root_guard) = fixture("totals-unreadable-line");
        append(&repo, &spend_entry("first", "implement", 10, 1.0, 5)).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(ledger_path(&repo))
            .unwrap();
        file.write_all(b"{not json}\nalso not\n").unwrap();
        drop(file);

        assert_eq!(totals(&repo).spent_at("first", "implement"), Some(10));
        let log = std::fs::read_to_string(crate::problem_log::path(&repo)).unwrap();
        assert!(log.contains("  ledger.write-failed  "), "{log}");
        assert!(log.contains("2 ledger line(s) did not parse"), "{log}");
    }

    /// The same bad line read by one process after another is said once, and
    /// a line appended after that is said once more. Fails while every full
    /// read of the ledger writes its own line.
    #[test]
    fn a_bad_ledger_line_is_said_once_however_many_processes_read_it() {
        let (repo, _, _root_guard) = fixture("totals-unreadable-once");
        let said = |repo: &Repo| {
            std::fs::read_to_string(crate::problem_log::path(repo))
                .unwrap_or_default()
                .matches("  ledger.write-failed  ")
                .count()
        };
        note_unreadable(&repo, 2, None, true);
        note_unreadable(&repo, 2, None, true);
        assert_eq!(said(&repo), 1);
        note_unreadable(&repo, 1, None, false);
        assert_eq!(said(&repo), 2);
        note_unreadable(&repo, 3, None, true);
        assert_eq!(said(&repo), 2, "three are known already");
    }

    /// Bad lines found by the first read that works after a failed one are
    /// said, and the failure itself is said once. Fails while the marker a
    /// failed read leaves hides every line a later read finds.
    #[test]
    fn bad_lines_found_after_a_failed_read_are_said() {
        let (repo, _, _root_guard) = fixture("totals-unreadable-after-failure");
        let said = |repo: &Repo| {
            std::fs::read_to_string(crate::problem_log::path(repo))
                .unwrap_or_default()
                .matches("  ledger.write-failed  ")
                .count()
        };
        let err = std::io::Error::other("denied");
        note_unreadable(&repo, 0, Some(&err), true);
        note_unreadable(&repo, 0, Some(&err), true);
        assert_eq!(said(&repo), 1, "a failed read is said once");
        note_unreadable(&repo, 2, None, true);
        assert_eq!(said(&repo), 2, "the two bad lines are new");
        note_unreadable(&repo, 2, None, true);
        assert_eq!(said(&repo), 2, "and said once");
    }

    /// A foreground command run whose ledger line cannot be written writes
    /// `ledger.write-failed` with its task and step, and reads as not banked.
    /// The ledger path is made a directory, which no append can open.
    #[test]
    fn a_command_run_that_cannot_be_banked_writes_ledger_write_failed() {
        let (repo, _, _root_guard) = fixture("command-run-write-failed");
        std::fs::create_dir_all(ledger_path(&repo)).unwrap();
        let mut entry = minimal_entry("t");
        entry.step = "test".into();
        entry.command = Some(CommandRun {
            id: "t · test@1".into(),
            ended: CommandEnd::Exited,
            exit: Some(0),
        });
        assert!(!bank_command_run(&repo, &entry));
        let log = std::fs::read_to_string(crate::problem_log::path(&repo)).unwrap();
        let line = log
            .lines()
            .find(|line| line.contains("  ledger.write-failed  v=") && line.contains(" task=t "))
            .unwrap_or_else(|| panic!("{log}"));
        assert!(line.contains(" task=t step=test "), "{line}");
    }

    /// A model no price covers opens `model.unpriced` once, keyed by its name,
    /// however many rows it banks, and a priced row of that model closes it.
    /// Fails while nothing says a row's `cost_usd` is empty for want of a
    /// price, and while the closing arm of `settle_unpriced` is missing.
    #[test]
    fn an_unpriced_model_opens_one_condition_and_a_priced_row_closes_it() {
        let (mut repo, _, _root_guard) = fixture("unpriced-model-condition");
        let row = |cost: Option<f64>| Entry {
            model: "no-price-model-xyz".into(),
            cost_usd: cost,
            ..minimal_entry("t")
        };
        for _ in 0..3 {
            append_or_say(&repo, &row(None)).unwrap();
        }
        let log_path = crate::problem_log::path(&repo);
        let log = || std::fs::read_to_string(&log_path).unwrap();
        assert_eq!(log().matches("model.unpriced  ").count(), 1, "{}", log());
        assert!(log().contains(" model=no-price-model-xyz "), "{}", log());
        assert_eq!(log().matches("  cleared").count(), 0, "{}", log());

        repo.config.models.insert(
            "no-price-model-xyz".to_string(),
            ModelPrice {
                output: 1.0,
                ..ModelPrice::default()
            },
        );
        append_or_say(&repo, &row(Some(0.5))).unwrap();
        assert_eq!(log().matches("  cleared").count(), 1, "{}", log());
    }

    /// A row banked by a path other than a lane's own pass, here a command
    /// run's, opens the condition as well. Fails while only the dispatcher's
    /// `record_usage` opened it.
    #[test]
    fn a_row_banked_outside_a_pass_opens_model_unpriced_too() {
        let (repo, _, _root_guard) = fixture("unpriced-model-bank-lane");
        let entry = Entry {
            model: "no-price-model-xyz".into(),
            command: Some(CommandRun {
                id: "t · test@1".into(),
                ended: CommandEnd::Exited,
                exit: Some(0),
            }),
            ..minimal_entry("t")
        };
        assert!(bank_command_run(&repo, &entry));
        let log = std::fs::read_to_string(crate::problem_log::path(&repo)).unwrap();
        assert!(log.contains("model.unpriced  "), "{log}");
    }

    /// `totals` reads the ledger once and folds in only what was appended
    /// since. Proven by appending between reads and comparing the answer with
    /// totals built from a full re-read: a line counted twice or missed shows
    /// in the line count and in the sums.
    #[test]
    fn totals_pick_up_only_what_was_appended_since() {
        let (repo, _, _root_guard) = fixture("totals-append");
        append(&repo, &spend_entry("first", "implement", 10, 1.0, 5)).unwrap();
        let after_first = totals(&repo);
        assert_eq!(after_first.spent_at("first", "implement"), Some(10));

        append(&repo, &spend_entry("second", "implement", 20, 2.0, 7)).unwrap();
        append(&repo, &spend_entry("first", "implement", 3, 0.5, 1)).unwrap();
        let after_second = totals(&repo);
        assert_eq!(after_second.spent_at("second", "implement"), Some(20));
        assert_eq!(after_second.spent_at("first", "implement"), Some(13));
        assert_eq!(after_second.cost_at("first", "implement"), Some(1.5));
        assert_eq!(after_second.lane_time_at("first", "implement"), Some(6));

        let rebuilt = LedgerTotals::from_entries(&read(&repo).unwrap());
        same_answers(&after_second, &rebuilt, &["first", "second"]);
        // The handle a caller kept is a snapshot, not a view of later lines.
        assert_eq!(after_first.spent_at("second", "implement"), None);
    }

    /// Many lines for one task are one entry in the totals, not many: nothing
    /// the cache keeps grows with the number of ledger lines.
    #[test]
    fn totals_keep_one_entry_per_task_and_step_however_many_lines() {
        let (repo, _, _root_guard) = fixture("totals-size");
        for _ in 0..50 {
            append(&repo, &spend_entry("busy", "implement", 1, 0.1, 1)).unwrap();
        }
        let held = totals(&repo);
        assert_eq!(held.lines, 50);
        assert_eq!(held.steps.len(), 1);
        assert_eq!(held.sessions.len(), 1);
        assert_eq!(held.last_by_run_key.len(), 1);
        assert_eq!(held.spent_at("busy", "implement"), Some(50));
    }

    /// A ledger rewritten in place to the same byte length — a person trimming
    /// a bad line out while the board reads through the cache — is rebuilt
    /// rather than served from the stale prefix an offset-and-length check
    /// would still trust (review finding 41).
    #[test]
    fn totals_rebuild_after_a_ledger_is_rewritten_in_place() {
        let (repo, _, _root_guard) = fixture("totals-rewrite");
        append(&repo, &spend_entry("keep", "implement", 4, 1.0, 1)).unwrap();
        append(&repo, &spend_entry("drop", "implement", 9, 1.0, 1)).unwrap();
        assert_eq!(totals(&repo).spent_at("drop", "implement"), Some(9));

        // Same length, same inode, only the content and the mtime change. The
        // sleep is to make the mtime move by more than the filesystem's
        // granularity so the change is unambiguous.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let path = ledger_path(&repo);
        let rewritten = std::fs::read_to_string(&path)
            .unwrap()
            .replace("\"drop\"", "\"kept\"");
        std::fs::write(&path, &rewritten).unwrap();

        let after = totals(&repo);
        assert_eq!(after.spent_at("drop", "implement"), None);
        assert_eq!(after.spent_at("kept", "implement"), Some(9));
        same_answers(
            &after,
            &LedgerTotals::from_entries(&read(&repo).unwrap()),
            &["keep", "kept", "drop"],
        );
    }

    /// A ledger that shrinks — rotated or truncated out from under the
    /// offset — is rebuilt from what is left, not added to.
    #[test]
    fn totals_rebuild_after_a_ledger_shrinks() {
        let (repo, _, _root_guard) = fixture("totals-shrink");
        append(&repo, &spend_entry("old", "implement", 4, 1.0, 1)).unwrap();
        append(&repo, &spend_entry("old", "implement", 4, 1.0, 1)).unwrap();
        assert_eq!(totals(&repo).spent_at("old", "implement"), Some(8));

        // Shortened in place, so the inode is the cached one and only the
        // length says the offset no longer means anything.
        let path = ledger_path(&repo);
        let mut line = serde_json::to_string(&spend_entry("new", "implement", 1, 1.0, 1)).unwrap();
        line.push('\n');
        assert!(line.len() < std::fs::metadata(&path).unwrap().len() as usize);
        std::fs::write(&path, line).unwrap();

        let after = totals(&repo);
        assert_eq!(after.spent_at("old", "implement"), None);
        assert_eq!(after.spent_at("new", "implement"), Some(1));
        assert_eq!(after.lines, 1);
    }

    /// A command step's run is not a lane: it adds no output and no lane
    /// time, so a step only ever run as a command reads as never paid for.
    #[test]
    fn a_command_run_is_not_counted_as_spend_but_is_remembered_by_id() {
        let (repo, _, _root_guard) = fixture("totals-command");
        let run = Entry {
            step: "gate".into(),
            wall_s: 90,
            command: Some(CommandRun {
                id: "run-1".into(),
                ended: CommandEnd::Exited,
                exit: Some(0),
            }),
            ..minimal_entry("login")
        };
        append(&repo, &run).unwrap();
        let held = totals(&repo);
        assert_eq!(held.spent_at("login", "gate"), None);
        assert_eq!(held.lane_time_at("login", "gate"), None);
        assert!(command_run_banked(&repo, "run-1"));
        assert!(!command_run_banked(&repo, "run-2"));
    }

    /// A trial's task count is tasks, not rows: several steps of one arm each
    /// bank their own line.
    #[test]
    fn trial_task_count_counts_tasks_not_lines() {
        let (repo, _, _root_guard) = fixture("totals-trial");
        for (task, step) in [("a", "implement"), ("a", "review"), ("b", "implement")] {
            let line = Entry {
                trial: Some("t1".into()),
                ..spend_entry(task, step, 1, 0.1, 1)
            };
            append(&repo, &line).unwrap();
        }
        append(&repo, &spend_entry("c", "implement", 1, 0.1, 1)).unwrap();
        assert_eq!(trial_task_count(&repo, "t1"), 2);
        assert_eq!(trial_task_count(&repo, "other"), 0);
    }

    /// The unattended ceilings sum a window the totals are not kept per task
    /// for. Streaming the window must give what summing the full list gives:
    /// lines before the start and lines with no task are not the run's.
    #[test]
    fn read_since_sums_the_window_a_full_read_would() {
        let (repo, _, _root_guard) = fixture("totals-since");
        let at = |secs: i64| {
            crate::clock::rfc3339(jiff::Timestamp::now() + jiff::SignedDuration::from_secs(secs))
        };
        let lines = [
            Entry {
                ts: at(-300),
                ..spend_entry("before", "implement", 100, 9.0, 1)
            },
            Entry {
                ts: at(10),
                ..spend_entry("in", "implement", 7, 0.5, 1)
            },
            Entry {
                ts: at(20),
                ..spend_entry("in", "review", 5, 0.25, 1)
            },
            Entry {
                ts: at(30),
                task: String::new(),
                ..spend_entry("", "implement", 1000, 50.0, 1)
            },
        ];
        for line in &lines {
            append(&repo, line).unwrap();
        }
        let start = at(0);
        let (_, streamed) = LedgerTotals::read_since(&ledger_path(&repo), Some(&start)).unwrap();

        let all = read(&repo).unwrap();
        let in_window = |entry: &&Entry| !entry.task.is_empty() && entry.ts >= start;
        let output: u64 = all.iter().filter(in_window).map(|e| e.tokens.output).sum();
        let cost: f64 = all
            .iter()
            .filter(in_window)
            .filter_map(|e| e.cost_usd)
            .sum();
        assert_eq!((streamed.output, streamed.cost_usd), (output, cost));
        assert_eq!((streamed.output, streamed.cost_usd), (12, 0.75));

        let (totals, everything) = LedgerTotals::read_since(&ledger_path(&repo), None).unwrap();
        assert_eq!(everything.output, 112);
        // The totals streamed beside the window are the same ones `read_at`
        // builds.
        same_answers(
            &totals,
            &LedgerTotals::from_entries(&all),
            &["in", "before"],
        );
    }

    /// What a session has banked, as the dispatcher diffs a transcript against
    /// it and the board subtracts it from a live reading, is the sum of that
    /// session's lines — checked against summing the full list.
    #[test]
    fn a_sessions_banked_totals_equal_the_sum_of_its_lines() {
        let lines: Vec<Entry> = (1..=4)
            .map(|n| Entry {
                session: "shared".into(),
                turns: n,
                reported_usd: Some(0.5),
                tier_tokens: Tokens {
                    output: n as u64,
                    ..Tokens::default()
                },
                ..spend_entry("login", "implement", n as u64 * 10, 0.25, 1)
            })
            .collect();
        let held = LedgerTotals::from_entries(&lines);
        let banked = held.session("shared");
        assert_eq!(
            banked.tokens.output,
            lines.iter().map(|e| e.tokens.output).sum::<u64>()
        );
        assert_eq!(banked.tier_tokens.output, 10);
        assert_eq!(banked.turns, 10);
        assert_eq!(banked.cost_usd, 1.0);
        assert_eq!(banked.reported_usd, 2.0);
        assert_eq!(held.sessions().len(), 1);
    }

    /// The newest session wins across steps, a session with a hand line is
    /// not owned by its lane, and a line with no session is nobody's.
    #[test]
    fn totals_answer_which_session_is_newest_and_who_owns_its_subagents() {
        let older = Entry {
            session: "s-old".into(),
            ..spend_entry("login", "implement", 1, 0.1, 1)
        };
        let newer = Entry {
            session: "s-new".into(),
            ..spend_entry("login", "review", 1, 0.1, 1)
        };
        let hand = Entry {
            hand: true,
            session: "s-hand".into(),
            ..spend_entry("login", "implement", 1, 0.1, 1)
        };
        let anonymous = Entry {
            session: String::new(),
            ..spend_entry("login", "review", 1, 0.1, 1)
        };
        let held = LedgerTotals::from_entries(&[older, newer, hand, anonymous]);
        let last = held.last_lane_of("login", ["implement", "review"]).unwrap();
        assert_eq!(last.session, "s-hand");
        let last = held.last_lane_of("login", ["review"]).unwrap();
        assert_eq!(last.session, "s-new");
        assert!(held.last_lane_of("login", ["merge"]).is_none());
        assert!(held.lane_owns_subagents("s-new"));
        assert!(!held.lane_owns_subagents("s-hand"));
        assert!(held.session("").tokens.is_zero());
    }

    /// A line written before runs existed has none, and must still parse —
    /// the whole point of the fallback key `spoolway eval` derives for it.
    #[test]
    fn a_line_from_before_runs_existed_still_reads_with_no_run() {
        let raw = r#"{"ts":"2026-08-04T07:00:00+00:00","task":"login","step":"review",
            "pipeline":"default","agent":"claude","kind":"claude","model":"claude-opus-5",
            "session":"s","tokens":{"input":2,"output":516}}"#;
        let entry: Entry = serde_json::from_str(raw).expect("legacy line did not parse");
        assert_eq!(entry.run, None);
    }

    #[test]
    fn run_ids_are_wide_and_distinct() {
        let a = new_run_id();
        let b = new_run_id();
        assert!(a.starts_with('r'));
        assert_eq!(a.len(), 17, "{a}");
        // Not a strict guarantee — it is 64 bits of entropy — but a pair of
        // freshly minted ids colliding would be worth knowing about.
        assert_ne!(a, b);
    }

    /// The same shape and the same distinctness as [`new_run_id`], under its
    /// own `t` prefix — two trials of the same group must read apart in the
    /// ledger, which a reused value could never promise.
    #[test]
    fn trial_ids_are_wide_and_distinct() {
        let a = new_trial_id();
        let b = new_trial_id();
        assert!(a.starts_with('t'));
        assert_eq!(a.len(), 17, "{a}");
        assert_ne!(a, b);
    }

    /// What a trial's own completion report reads to say what was kept: the
    /// number of distinct tasks a trial's usage rows cover, not the row
    /// count — several steps of the same arm each bank their own row, and
    /// the mockup's "usage rows for 3 trial tasks" counts arms, not lanes.
    #[test]
    fn trial_task_count_counts_distinct_tasks_not_rows() {
        let (repo, _, _root_guard) = fixture("trial-task-count");
        let mut a1 = minimal_entry("alpha-1");
        a1.trial = Some("t1".into());
        a1.step = "implement".into();
        let mut a2 = minimal_entry("alpha-1");
        a2.trial = Some("t1".into());
        a2.step = "review".into();
        let mut b1 = minimal_entry("beta-1");
        b1.trial = Some("t1".into());
        let mut other = minimal_entry("gamma-1");
        other.trial = Some("t2".into());
        for entry in [&a1, &a2, &b1, &other] {
            append(&repo, entry).unwrap();
        }

        assert_eq!(
            trial_task_count(&repo, "t1"),
            2,
            "alpha-1's two rows are one arm, and t2's row is a different trial"
        );
        assert_eq!(trial_task_count(&repo, "nope"), 0);
    }

    /// The stand-in used when the CSPRNG cannot be reached still hands back
    /// distinct bytes on two back-to-back calls in one process — review
    /// finding 42, where two run ids minted in one clock tick used to be
    /// identical. The counter is what breaks the tie.
    #[test]
    fn the_distinct_fallback_does_not_repeat_within_a_process() {
        let mut a = [0u8; 8];
        let mut b = [0u8; 8];
        distinct_fallback(&mut a);
        distinct_fallback(&mut b);
        assert_ne!(a, b);

        let mut wide = [0u8; 16];
        distinct_fallback(&mut wide);
        assert_ne!(&wide[..8], &wide[8..], "the two halves are seeded apart");
    }

    /// A wall clock reading, here, as a ledger line would carry it.
    ///
    /// These windows are local by design — a person asking what August cost
    /// means their August — so the assertions have to be written in the
    /// runner's own timezone. Spelling a fixed `+02:00` instead only agrees
    /// with the clock in one place on earth, and CI is not that place.
    fn at(wall: &str) -> String {
        let naive = jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M:%S", wall)
            .expect("a wall clock reading is YYYY-MM-DDTHH:MM:SS");
        let ambiguous = jiff::tz::TimeZone::system().to_ambiguous_zoned_datetime(naive);
        // `earlier` does not fail on a gap: it reads the wall time with the
        // offset after it, an hour early, so the gap is refused here.
        assert!(
            !matches!(ambiguous.offset(), jiff::tz::AmbiguousOffset::Gap { .. }),
            "that wall clock reading does not exist here"
        );
        crate::clock::rfc3339(ambiguous.earlier().unwrap().timestamp())
    }

    #[test]
    fn an_absolute_date_bounds_the_whole_of_that_day() {
        let window = Window {
            from: Some(parse_instant("2026-08-01", false).unwrap()),
            until: Some(parse_instant("2026-08-31", true).unwrap()),
        };
        // The first instant of the 1st is in; the last of the 31st is too.
        assert!(window.contains(&at("2026-08-01T00:00:00")));
        assert!(window.contains(&at("2026-08-31T23:59:59")));
        // And the neighbouring days are not.
        assert!(!window.contains(&at("2026-07-31T23:59:59")));
        assert!(!window.contains(&at("2026-09-01T00:00:00")));
    }

    #[test]
    fn a_month_covers_itself_and_nothing_either_side() {
        let window = parse_month("2026-08").unwrap();
        assert!(window.contains(&at("2026-08-01T00:00:00")));
        assert!(window.contains(&at("2026-08-31T23:59:59")));
        assert!(!window.contains(&at("2026-07-31T23:59:59")));
        assert!(!window.contains(&at("2026-09-01T00:00:00")));
    }

    /// The month that rolls the year is the one an off-by-one hides in.
    #[test]
    fn december_rolls_into_the_next_year() {
        let window = parse_month("2026-12").unwrap();
        assert!(window.contains(&at("2026-12-31T23:00:00")));
        assert!(!window.contains(&at("2027-01-01T00:00:00")));
    }

    #[test]
    fn a_month_that_is_not_a_month_is_refused() {
        assert!(parse_month("2026-13").is_err());
        assert!(parse_month("2026").is_err());
        assert!(parse_month("august").is_err());
        assert!(parse_month("").is_err());
    }

    #[test]
    fn a_duration_reaching_further_back_than_a_timestamp_holds_means_from_the_start() {
        assert_eq!(
            parse_instant("999999999d", false).unwrap(),
            jiff::Timestamp::MIN
        );
    }

    #[test]
    fn a_duration_and_a_date_are_both_accepted_as_a_bound() {
        // Durations stay relative to now.
        let hour_ago = parse_instant("1h", false).unwrap();
        assert!(hour_ago < jiff::Timestamp::now());
        assert!(hour_ago > jiff::Timestamp::now() - jiff::SignedDuration::from_hours(2));
        // Dates are absolute.
        assert!(parse_instant("2026-08-01", false).is_ok());
        // And nonsense is refused with both forms named — both of which
        // `parse_instant` actually accepts, so the message no longer
        // recommends a form it would then turn around and reject.
        let err = parse_instant("last tuesday", false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("YYYY-MM-DD"), "{err}");
        assert!(err.contains("month as YYYY-MM"), "{err}");
    }

    /// `parse_instant` takes `YYYY-MM` too, resolving it the same way
    /// `parse_month` would: the start of that month for a `since` bound, the
    /// start of the *next* month for an `until` bound, so `--since 2026-08`
    /// and `--until 2026-08` bound a month exactly the way a date bounds a
    /// day.
    #[test]
    fn a_month_is_accepted_as_a_bound_start_and_end() {
        assert_eq!(
            parse_instant("2026-08", false).unwrap(),
            parse_instant("2026-08-01", false).unwrap()
        );
        assert_eq!(
            parse_instant("2026-08", true).unwrap(),
            parse_instant("2026-09-01", false).unwrap()
        );
    }

    /// A month that is not real is refused the same way whether it is typed
    /// straight into `--month` or found inside `--since`/`--until`, and the
    /// error still says it is the month that is wrong.
    #[test]
    fn a_month_that_is_not_real_is_refused_through_parse_instant_too() {
        for bad in ["2026-13", "2026-00"] {
            let err = parse_instant(bad, false).unwrap_err().to_string();
            assert!(err.contains(bad), "{err}");
        }
    }

    #[test]
    fn an_unbounded_window_holds_everything() {
        let window = Window::default();
        // Written in UTC rather than locally: an unbounded window holds every
        // instant however it was written down, which is the point here.
        assert!(window.contains("2019-01-01T00:00:00Z"));
        assert!(window.contains("2099-01-01T00:00:00Z"));
        // But a timestamp that cannot be read cannot be placed in time.
        assert!(!window.contains("whenever"));
    }

    /// `XDG_STATE_HOME` is process-global, and every test below that points
    /// the registry at a scratch directory has to set it — so two of them
    /// running at once (the ordinary case; `cargo test` is parallel by
    /// default) race on the same variable and each can read back the
    /// other's value. This is that lock, held for the whole of a test
    /// rather than just around the `set_test_env` call, since the race is
    /// really over the whole read-modify-write the env var gates.
    static REGISTRY_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// [`REGISTRY_ENV_LOCK`], taken whether or not a previous holder
    /// panicked while holding it.
    ///
    /// `lock().unwrap()` propagates a `PoisonError`, so one failing test
    /// below took the other two down with it and reported three failures
    /// for one defect — which is how a single Windows path bug read as
    /// three unrelated ones. The lock guards nothing a panic can leave
    /// half-written: it serialises `XDG_STATE_HOME`, which every holder
    /// sets for itself on the way in, so the next test is entitled to the
    /// lock regardless and poison here carries no information worth
    /// failing on.
    fn registry_env_lock() -> std::sync::MutexGuard<'static, ()> {
        REGISTRY_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn the_registry_keeps_one_entry_per_project_and_forgets_deleted_ones() {
        let _guard = registry_env_lock();
        let home = crate::scratch::root("registry-test");
        std::fs::remove_dir_all(&home).ok();
        std::fs::create_dir_all(&home).unwrap();
        // Point the registry at a scratch state dir rather than the real one.
        let previous = std::env::var_os("XDG_STATE_HOME");
        crate::platform::set_test_env("XDG_STATE_HOME", &home);

        let live = home.join("live");
        crate::scratch::stamped(&live);
        std::fs::create_dir_all(live.join(crate::config::STATE_DIR)).unwrap();
        let gone = home.join("gone");

        registry::register(&live);
        registry::register(&live);
        registry::register(&gone);

        let listed = registry::list();
        assert_eq!(
            listed,
            vec![live.clone()],
            "registered twice or kept a ghost"
        );
        assert_eq!(registry::name_of(&live), "live");

        match previous {
            Some(value) => crate::platform::set_test_env("XDG_STATE_HOME", value),
            None => crate::platform::remove_test_env("XDG_STATE_HOME"),
        }
        std::fs::remove_dir_all(&home).ok();
    }

    /// `registry::list` already hides a dead entry from its caller, but
    /// nothing ever drops it from `projects.json` itself — the file a
    /// deleted checkout was ever registered under keeps growing forever,
    /// since every `register` call only ever appends or replaces, never
    /// prunes. A registry that has filtered an entry out of every answer
    /// it gives should stop carrying it at all.
    #[test]
    fn listing_the_registry_drops_a_dead_entry_from_the_file_on_disk() {
        let _guard = registry_env_lock();
        let home = crate::scratch::root("registry-prune-disk");
        std::fs::remove_dir_all(&home).ok();
        std::fs::create_dir_all(&home).unwrap();
        let previous = std::env::var_os("XDG_STATE_HOME");
        crate::platform::set_test_env("XDG_STATE_HOME", &home);

        let live = home.join("live");
        crate::scratch::stamped(&live);
        std::fs::create_dir_all(live.join(crate::config::STATE_DIR)).unwrap();
        let gone = home.join("gone");

        registry::register(&live);
        registry::register(&gone);

        // `gone` is already missing from `list()`'s answer (covered above);
        // the question here is whether the file backing it still says so.
        let _ = registry::list();

        let path = registry::path().unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            !raw.contains("gone"),
            "a dead entry is still on disk after list(): {raw}"
        );
        assert!(
            raw.contains("live"),
            "pruning the dead entry also lost the live one: {raw}"
        );

        match previous {
            Some(value) => crate::platform::set_test_env("XDG_STATE_HOME", value),
            None => crate::platform::remove_test_env("XDG_STATE_HOME"),
        }
        std::fs::remove_dir_all(&home).ok();
    }

    /// A `projects.json` written by every version before `binding-record`
    /// — a bare array of checkout paths — still reads back, rather than
    /// every existing registry looking corrupt and empty (and `eval
    /// --all` forgetting every project until each re-registers) the
    /// moment the schema changed underneath it.
    #[test]
    fn an_old_schema_registry_still_reads_back() {
        let _guard = registry_env_lock();
        let home = crate::scratch::root("registry-old-schema");
        std::fs::remove_dir_all(&home).ok();
        std::fs::create_dir_all(&home).unwrap();
        let previous = std::env::var_os("XDG_STATE_HOME");
        crate::platform::set_test_env("XDG_STATE_HOME", &home);

        let live = home.join("live");
        crate::scratch::stamped(&live);
        std::fs::create_dir_all(live.join(crate::config::STATE_DIR)).unwrap();
        let path = registry::path().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // The old shape, written by hand rather than through `register` —
        // exactly what a real upgrade finds already on disk.
        std::fs::write(&path, serde_json::to_string(&vec![live.clone()]).unwrap()).unwrap();

        assert_eq!(
            registry::list(),
            vec![live.clone()],
            "an old-shape registry must still list its projects"
        );

        match previous {
            Some(value) => crate::platform::set_test_env("XDG_STATE_HOME", value),
            None => crate::platform::remove_test_env("XDG_STATE_HOME"),
        }
        std::fs::remove_dir_all(&home).ok();
    }

    /// An old-shape registry that names a checkout with no id drops that root
    /// rather than keying it on a folder named after the checkout, and keeps
    /// the root that has one.
    #[test]
    fn an_old_schema_registry_drops_a_root_with_no_id() {
        let _guard = registry_env_lock();
        let home = crate::scratch::root("registry-old-schema-no-id");
        std::fs::remove_dir_all(&home).ok();
        std::fs::create_dir_all(&home).unwrap();
        let previous = std::env::var_os("XDG_STATE_HOME");
        crate::platform::set_test_env("XDG_STATE_HOME", &home);

        let live = home.join("live");
        crate::scratch::stamped(&live);
        std::fs::create_dir_all(live.join(crate::config::STATE_DIR)).unwrap();
        let bare = home.join("bare");
        std::fs::create_dir_all(&bare).unwrap();
        crate::scratch::git_init(&bare, &["-q"]);
        let path = registry::path().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            serde_json::to_string(&vec![bare.clone(), live.clone()]).unwrap(),
        )
        .unwrap();

        assert_eq!(registry::list(), vec![live.clone()]);

        match previous {
            Some(value) => crate::platform::set_test_env("XDG_STATE_HOME", value),
            None => crate::platform::remove_test_env("XDG_STATE_HOME"),
        }
        std::fs::remove_dir_all(&home).ok();
    }

    /// A checkout with no id has no home to key a registry entry on, so it is
    /// not registered, and its own ledger reads as empty: neither invents a
    /// folder from the checkout's name.
    #[test]
    fn a_checkout_with_no_id_is_neither_registered_nor_read() {
        let _guard = registry_env_lock();
        let home = crate::scratch::root("registry-no-id");
        std::fs::remove_dir_all(&home).ok();
        std::fs::create_dir_all(&home).unwrap();
        let previous = std::env::var_os("XDG_STATE_HOME");
        crate::platform::set_test_env("XDG_STATE_HOME", &home);

        let bare = home.join("bare");
        std::fs::create_dir_all(&bare).unwrap();
        crate::scratch::git_init(&bare, &["-q"]);

        registry::register(&bare);
        assert!(registry::list().is_empty());
        assert!(read_project(&bare).is_empty());

        match previous {
            Some(value) => crate::platform::set_test_env("XDG_STATE_HOME", value),
            None => crate::platform::remove_test_env("XDG_STATE_HOME"),
        }
        std::fs::remove_dir_all(&home).ok();
    }

    /// A renamed checkout replaces its old registry entry rather than
    /// piling up a second one beside it — both resolve to the one home its
    /// frozen label-and-id keys, unaffected by the rename. See the
    /// `binding-record` task.
    #[test]
    fn a_renamed_checkout_replaces_its_old_entry_rather_than_duplicating() {
        let _guard = registry_env_lock();
        let scratch_home = crate::scratch::root("registry-rename-home");
        std::fs::remove_dir_all(&scratch_home).ok();
        std::fs::create_dir_all(&scratch_home).unwrap();
        let previous = std::env::var_os("XDG_STATE_HOME");
        crate::platform::set_test_env("XDG_STATE_HOME", &scratch_home);

        let base = crate::scratch::root("registry-rename-project");
        std::fs::remove_dir_all(&base).ok();
        let before = base.join("before");
        std::fs::create_dir_all(&before).unwrap();
        crate::scratch::git_init(&before, &["-b", "plan/demo"]);
        // `registry::list` only counts a root that still looks like a
        // project — see its own doc — so the fixture needs the tracked
        // control plane too, not only a `.git`.
        std::fs::create_dir_all(before.join(crate::config::STATE_DIR)).unwrap();

        crate::platform::test_home::with_home(&scratch_home, || {
            // Actually bound, not just registered — the checkout must
            // carry a real stamp for its home to be id-keyed rather than
            // basename-keyed, or a rename changes which home it resolves
            // to and there is nothing for `register` to dedupe against.
            crate::repo::bind(&before).unwrap();
            registry::register(&before);

            // The checkout is renamed on disk — its `.git` moves with it,
            // so the same id (and the same frozen label) still stamps it,
            // and so the same home. Only `bind` runs again here, the way
            // any ordinary command would after the rename — never
            // `registry::register` — proving `list` needs no fresh
            // registration to find the checkout at its new path.
            let after = base.join("renamed");
            std::fs::rename(&before, &after).unwrap();
            crate::repo::bind(&after).unwrap();

            let listed = registry::list();
            assert_eq!(
                listed,
                vec![after.canonical().unwrap()],
                "the rename must replace the old entry, not sit beside it: {listed:?}"
            );
        });

        match previous {
            Some(value) => crate::platform::set_test_env("XDG_STATE_HOME", value),
            None => crate::platform::remove_test_env("XDG_STATE_HOME"),
        }
        std::fs::remove_dir_all(&base).ok();
        std::fs::remove_dir_all(&scratch_home).ok();
    }

    /// `registry::list`'s own filter drops a root whose tracked `.spoolway/`
    /// is gone — see its doc — and a home-mode project never had one to
    /// begin with. It must not be read as the same thing: a checkout a
    /// workspace lists by path stays listed, because `setup_dir_in` finds
    /// its `config/` the same way every other setup reader does.
    #[test]
    fn a_home_mode_project_survives_the_registrys_own_filter() {
        let _guard = registry_env_lock();
        let scratch_home = crate::scratch::root("registry-home-mode-home");
        std::fs::remove_dir_all(&scratch_home).ok();
        std::fs::create_dir_all(&scratch_home).unwrap();
        let previous = std::env::var_os("XDG_STATE_HOME");
        crate::platform::set_test_env("XDG_STATE_HOME", &scratch_home);

        let clone = crate::scratch::root("registry-home-mode-clone");
        std::fs::remove_dir_all(&clone).ok();
        std::fs::create_dir_all(&clone).unwrap();
        crate::scratch::git_init(&clone, &["-b", "plan/demo"]);
        let canon = clone.canonical().unwrap();

        let workspace = scratch_home.join(".spoolway").join("ws");
        std::fs::create_dir_all(workspace.join("config")).unwrap();
        std::fs::write(
            workspace.join(crate::repo::BINDING_FILE),
            format!(
                "id = \"ws\"\nclones = [{{ root = \"{}\", dispatcher = \"api\" }}]\n",
                canon.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        crate::platform::test_home::with_home(&scratch_home, || {
            registry::register(&canon);
            let listed = registry::list();
            assert_eq!(
                listed,
                vec![canon.clone()],
                "a home-mode project's root was dropped by the registry filter: {listed:?}"
            );
        });

        match previous {
            Some(value) => crate::platform::set_test_env("XDG_STATE_HOME", value),
            None => crate::platform::remove_test_env("XDG_STATE_HOME"),
        }
        std::fs::remove_dir_all(&clone).ok();
        std::fs::remove_dir_all(&scratch_home).ok();
    }

    /// The accounting half is reached through the adapter table now, so the
    /// invariant worth holding here is the resolution itself: a kind that
    /// declares an accounting row resolves to it, and a kind that declares
    /// none resolves to nothing rather than to a neighbour's transcript shape.
    /// The table's own invariants — one row per kind, and that these two
    /// answers agree — are asserted in `agent.rs`, where the table lives.
    #[test]
    fn accounting_resolves_only_for_a_kind_that_declares_it() {
        for adapter in crate::agent::ADAPTERS {
            assert_eq!(
                kind(adapter.kind).is_some(),
                adapter.meters(),
                "`{}` resolves differently from what its row declares",
                adapter.kind
            );
        }
        // Every shipped kind is metered now — the loop above already checks
        // that against each row's own declaration — so there is no longer a
        // known-but-unmetered kind to assert against, only an unknown one.
        assert!(
            kind("nosuchkind").is_none(),
            "an unknown kind must not resolve"
        );
    }

    /// The shipped agent profiles name kinds the ledger can actually read.
    /// Without this, a profile could be added whose lanes silently never
    /// appear in `spoolway eval`.
    ///
    /// Note what this does *not* say: that every launchable kind is metered.
    /// An unmetered kind is a legal state a project may adopt on purpose — see
    /// [`crate::agent::Accounting`]. It says only that the two profiles
    /// spoolway itself ships are ones whose spend it can read.
    #[test]
    fn every_shipped_profile_names_a_kind_the_ledger_understands() {
        for (name, profile) in crate::config::AgentProfile::defaults() {
            assert!(
                kind(&profile.kind).is_some(),
                "profile `{name}` has kind `{}`, which nothing can account for",
                profile.kind
            );
        }
    }

    /// A planning session is read while it is still running, so each close
    /// banks only what arrived since the last one. This is the arithmetic that
    /// keeps one session from being counted once per plan it closed.
    #[test]
    fn banking_a_session_twice_records_only_what_is_new() {
        let first = Tokens {
            input: 348,
            output: 126_300,
            cache_read: 26_080_000,
            cache_write_5m: 215_300,
            cache_write_1h: 0,
            reasoning: 0,
        };
        let later = Tokens {
            input: 352,
            output: 127_400,
            cache_read: 26_556_900,
            cache_write_5m: 217_000,
            cache_write_1h: 0,
            reasoning: 0,
        };

        let delta = later.since(&first);
        assert_eq!(delta.input, 4);
        assert_eq!(delta.output, 1_100);
        assert_eq!(delta.cache_write_5m, 1_700);

        // The whole point: the two bankings sum to the session, not to twice it.
        let mut total = first;
        total.add(&delta);
        assert_eq!(total, later);
    }

    #[test]
    fn a_session_with_nothing_new_banks_nothing() {
        let tokens = Tokens {
            input: 10,
            output: 20,
            ..Tokens::default()
        };
        assert!(tokens.since(&tokens).is_zero());
    }

    /// A truncated or rolled-over transcript can read lower than what was
    /// already banked. That must not credit the ledger with negative spend.
    #[test]
    fn a_total_that_went_backwards_yields_nothing_rather_than_a_credit() {
        let banked = Tokens {
            input: 100,
            output: 200,
            cache_read: 300,
            cache_write_5m: 400,
            cache_write_1h: 0,
            reasoning: 0,
        };
        let smaller = Tokens {
            input: 1,
            output: 2,
            cache_read: 3,
            cache_write_5m: 4,
            cache_write_1h: 0,
            reasoning: 0,
        };
        assert!(smaller.since(&banked).is_zero());
    }

    // ------------------------------------------------------------ skills

    /// A transcript in the shape Claude Code writes: a slash command as a
    /// user record, then the assistant turns it spent. [`read_transcript`]
    /// only totals, and the marker carries no load line, so
    /// [`skill_markers`] would not count it — the settled-lane tests below
    /// use this to build a transcript with more than one turn in it.
    fn transcript(records: &[(&str, u64)]) -> String {
        let mut out = String::new();
        for (n, (marker, output)) in records.iter().enumerate() {
            if !marker.is_empty() {
                out += &format!(
                    "{}\n",
                    serde_json::json!({
                        "type": "user",
                        "message": {"role": "user", "content":
                            format!("<command-name>{marker}</command-name>\n<command-args></command-args>")},
                    })
                );
            }
            out += &format!(
                "{}\n",
                serde_json::json!({
                    "type": "assistant",
                    "requestId": format!("req-{n}"),
                    "message": {
                        "model": "claude-opus-5",
                        "usage": {"input_tokens": 10, "output_tokens": output},
                    },
                })
            );
        }
        out
    }

    fn fixture(name: &str) -> (Repo, PathBuf, crate::scratch::ScratchRoot) {
        let root = crate::scratch::root(&format!("skill-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(crate::config::STATE_DIR)).unwrap();
        let transcript = root.join("session.jsonl");
        let mut config = crate::config::Config::default();
        config.models.insert(
            "claude-*".to_string(),
            ModelPrice {
                output: 10.0,
                ..ModelPrice::default()
            },
        );
        let home = root.join("home");
        (
            Repo {
                borrowed: false,
                started_in_lane: false,
                lane_env: false,
                checkout: root.to_path_buf(),
                root: root.to_path_buf(),
                config,
                home,
            },
            transcript,
            root,
        )
    }

    /// A ledger line with only the fields a test overrides left to say —
    /// everything else is the quietest value that parses.
    fn plain_entry() -> Entry {
        Entry::neutral()
    }

    /// A row written by a release that formatted with `chrono` — a `+00:00`
    /// offset and a nine-digit fraction — loads, reads back as the same
    /// instant, and falls inside a window that names that instant. Writing it
    /// out again gives the same text, so a ledger that is read and appended to
    /// never mixes two spellings of one moment.
    #[test]
    fn a_ledger_row_written_in_the_chrono_form_reads_back_the_same_instant() {
        let (repo, _, _root_guard) = fixture("ledger-chrono-row");
        let written = "2026-11-19T20:34:59.123456789+00:00";
        let row = Entry {
            ts: written.to_string(),
            task: "t".to_string(),
            step: "implement".to_string(),
            session: "s".to_string(),
            ..plain_entry()
        };
        let path = ledger_path(&repo);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{}\n", serde_json::to_string(&row).unwrap())).unwrap();

        let loaded = read(&repo).unwrap();
        assert_eq!(loaded.len(), 1, "{loaded:#?}");
        assert_eq!(loaded[0].ts, written);

        let instant = crate::clock::parse_rfc3339(&loaded[0].ts).expect("the row's ts parses");
        assert_eq!(
            instant,
            jiff::Timestamp::from_nanosecond(1_795_120_499_123_456_789).unwrap()
        );
        assert_eq!(crate::clock::rfc3339(instant), written);
        let window = Window {
            from: Some(instant),
            until: Some(instant + jiff::SignedDuration::from_secs(1)),
        };
        assert!(window.contains(&loaded[0].ts));
    }

    /// Banking a lane from outside a pass — the headless interrupt's path —
    /// appends only what the ledger has not already seen for its session, so a
    /// later `record_usage` for the same carried session cannot double-count
    /// it (review finding 36).
    #[test]
    fn bank_lane_appends_only_a_lanes_unbanked_delta() {
        let (repo, _, _root_guard) = fixture("bank-lane");
        let harvest = |input, output, turns| Harvest {
            tier_tokens: Default::default(),
            model: "claude-opus-5".to_string(),
            tokens: Tokens {
                input,
                output,
                ..Tokens::default()
            },
            turns,
            cost_usd: None,
            reported_usd: None,
            reported_models: Default::default(),
            ctx_peak: input,
        };

        let first = bank_lane_from(
            &repo,
            "claude",
            "sL",
            "demo",
            "implement",
            jiff::Timestamp::now(),
            &harvest(1_000, 200, 3),
        )
        .expect("a first bank");
        assert_eq!(
            (first.task.as_str(), first.step.as_str()),
            ("demo", "implement")
        );
        assert_eq!(first.tokens.input, 1_000);

        // The turn kept running: a second bank adds only what came after.
        let more = bank_lane_from(
            &repo,
            "claude",
            "sL",
            "demo",
            "implement",
            jiff::Timestamp::now(),
            &harvest(1_600, 260, 4),
        )
        .expect("a second bank");
        assert_eq!(more.tokens.input, 600);
        assert_eq!(more.tokens.output, 60);
        assert_eq!(more.turns, 1);

        // Nothing new since — nothing appended.
        assert!(
            bank_lane_from(
                &repo,
                "claude",
                "sL",
                "demo",
                "implement",
                jiff::Timestamp::now(),
                &harvest(1_600, 260, 4)
            )
            .is_none()
        );

        let banked: u64 = read(&repo)
            .unwrap()
            .iter()
            .filter(|e| e.session == "sL")
            .map(|e| e.tokens.input)
            .sum();
        assert_eq!(banked, 1_600, "totals to the transcript, not past it");
    }

    /// A newly written line has no `skill` key at all — nothing writes one any
    /// more, and the field itself is gone from [`Entry`].
    #[test]
    fn a_new_line_serialises_with_no_skill_key() {
        let json = serde_json::to_string(&plain_entry()).unwrap();
        assert!(
            !json.contains("\"skill\""),
            "a freshly written line must carry no skill key: {json}"
        );
    }

    /// `bank_lane`'s headless-interrupt path writes a real lane line with
    /// `pipeline` and `agent` both blank — see its own doc comment — and
    /// `spoolway eval --json` has always dumped that as `"pipeline":""` and
    /// `"agent":""`. Neither key may start disappearing because of a change
    /// this task makes for an unrelated population: `jq '.pipeline'` reading
    /// `null` instead of `""` on a line nobody touched is exactly the
    /// on-screen change the task's own Goal rules out.
    #[test]
    fn a_blank_pipeline_and_agent_still_serialise_their_keys() {
        let entry = Entry {
            pipeline: String::new(),
            agent: String::new(),
            ..plain_entry()
        };
        let json = serde_json::to_string(&entry).unwrap();
        assert!(
            json.contains("\"pipeline\":\"\""),
            "a headless-interrupt line's blank pipeline must stay a key: {json}"
        );
        assert!(
            json.contains("\"agent\":\"\""),
            "a headless-interrupt line's blank agent must stay a key: {json}"
        );
    }

    /// The ledger is append-only, so a line an old build banked with a
    /// `skill` key on it — from the interactive banking path this task
    /// removes — must still parse. The extra key is simply not there to read
    /// back: nothing under `Entry` names it any more.
    #[test]
    fn a_line_with_a_skill_key_still_parses() {
        let line = r#"{"ts":"2026-08-04T06:14:15+00:00","task":"","step":"","pipeline":"","agent":"interactive","kind":"claude","model":"","session":"s1","tokens":{"input":0,"output":0,"cache_read":0,"cache_write_5m":0,"cache_write_1h":0,"reasoning":0},"skill":"spoolway-plan"}"#;
        let entry: Entry = serde_json::from_str(line).expect("an old skill line must still parse");
        assert_eq!(entry.session, "s1");
        assert!(!entry.is_lane(), "an interactive line, not a lane's");
    }

    /// `is_lane` is what `spoolway eval` filters the ledger through —
    /// pinned against both an interactive line and a lane line so the two
    /// never trade places.
    #[test]
    fn is_lane_tells_a_lane_from_an_interactive_session() {
        let lane = Entry {
            task: "login".into(),
            step: "review".into(),
            pipeline: "default".into(),
            ..plain_entry()
        };
        assert!(lane.is_lane());

        let interactive = Entry {
            agent: INTERACTIVE_AGENT.into(),
            ..plain_entry()
        };
        assert!(!interactive.is_lane());
    }

    // ------------------------------------------------ settled lanes, swept

    /// A lane the dispatcher banked at teardown, whose transcript then grew —
    /// the turns a person's Escape or a late tool result left behind. `sweep`
    /// catches it up with exactly one line, and a second sweep over the same
    /// session appends nothing.
    #[test]
    fn a_settled_lane_whose_transcript_grew_gains_one_line_then_nothing() {
        let (repo, path, _root_guard) = fixture("settled-lane-grew");
        let torn_down = Entry {
            ts: crate::clock::rfc3339(jiff::Timestamp::now() - jiff::SignedDuration::from_secs(30)),
            task: "demo".into(),
            step: "implement".into(),
            session: "s".into(),
            turns: 3,
            tokens: Tokens {
                output: 100,
                ..Tokens::default()
            },
            ..plain_entry()
        };
        append(&repo, &torn_down).unwrap();

        // Turns that landed after teardown: the transcript totals to more now.
        std::fs::write(&path, transcript(&[("", 100), ("", 40)])).unwrap();

        let ledger = read(&repo).unwrap();
        let first = catch_up(&repo, "claude", "s", &path, &ledger).expect("the catch-up line");
        assert_eq!(first.tokens.output, 40, "only what the ledger had not seen");
        assert_eq!(first.session, "s");
        assert!(first.is_lane(), "a lane line, not an interactive one");

        // Read again with nothing new in the transcript.
        let ledger = read(&repo).unwrap();
        assert!(
            catch_up(&repo, "claude", "s", &path, &ledger).is_none(),
            "the session is already caught up"
        );

        let banked: u64 = read(&repo)
            .unwrap()
            .iter()
            .filter(|e| e.session == "s")
            .map(|e| e.tokens.output)
            .sum();
        assert_eq!(banked, 140, "totals to the transcript, not past it");
    }

    /// The whole path, through `sweep`: a settled lane no `lanes.json` still
    /// names is caught up to its transcript, and reading twice appends once.
    #[test]
    fn sweep_catches_up_a_settled_lane_the_dispatcher_has_let_go() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, _, _root_guard) = fixture("sweep-settled-lane");
        let session = "0198e2c0-8888-4000-8000-000000000008";
        let home = home_with("claude", session, &transcript(&[("", 100), ("", 500)]));

        let banked = Entry {
            ts: crate::clock::rfc3339(jiff::Timestamp::now() - jiff::SignedDuration::from_secs(60)),
            task: "demo".into(),
            step: "implement".into(),
            pipeline: "impl_tdd".into(),
            agent: "pi".into(),
            round: 1,
            session: session.into(),
            tokens: Tokens {
                output: 100,
                ..Tokens::default()
            },
            ..plain_entry()
        };
        append(&repo, &banked).unwrap();

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(appended.len(), 1, "one catch-up line");
        assert_eq!(appended[0].session, session);
        assert_eq!(appended[0].tokens.output, 500);
        assert_eq!(appended[0].step, "implement", "the lane's own step");
        assert_eq!(appended[0].pipeline, "impl_tdd");
        assert!(appended[0].is_lane());

        let again =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(again.is_empty(), "idempotent");

        std::fs::remove_dir_all(&home).ok();
    }

    /// A home with `n` claude transcripts, `perf-<i>.jsonl`, one per lane
    /// session, and `extra_lines + 1` ledger lines for each, all banked well
    /// before the transcript was written, so every session is caught up.
    fn many_lane_sessions(
        name: &str,
        repo: &Repo,
        n: usize,
        extra_lines: usize,
    ) -> crate::scratch::ScratchRoot {
        let root = crate::scratch::root(&format!("usage-many-{name}"));
        let project = root.join(".claude/projects/-home-someone-work");
        std::fs::create_dir_all(&project).unwrap();
        let old = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(600);
        for i in 0..n {
            let session = format!("perf-{i:04}");
            std::fs::write(
                project.join(format!("{session}.jsonl")),
                transcript(&[("", 100), ("", 500)]),
            )
            .unwrap();
            for line in 0..=extra_lines {
                let at = old - jiff::SignedDuration::from_secs((extra_lines - line) as i64);
                append(
                    repo,
                    &Entry {
                        ts: crate::clock::rfc3339(at),
                        task: "demo".into(),
                        step: "implement".into(),
                        session: session.clone(),
                        tokens: Tokens {
                            output: 100,
                            ..Tokens::default()
                        },
                        ..plain_entry()
                    },
                )
                .unwrap();
            }
        }
        root
    }

    /// However many sessions the ledger names, one sweep walks the claude
    /// store once for the lane catch-up. Looking each session up on its own
    /// walked the whole store once per session. `sweep_dirs` walks the stores
    /// too, for a count of its own that does not depend on the ledger, so the
    /// number of walks over many sessions is held to the number over one.
    /// Every session is still caught up, so the one walk finds what the many
    /// did.
    #[test]
    fn sweep_walks_the_store_once_however_many_sessions_the_ledger_names() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let walks_for = |name: &str, sessions: usize| {
            let (repo, _, _root_guard) = fixture(name);
            let home = many_lane_sessions(name, &repo, sessions, 2);
            let (appended, walks) = crate::platform::test_home::with_home(&home, || {
                out_of_lane(|| {
                    let before = STORE_WALKS.with(|walks| walks.get());
                    let appended = sweep_appended(&repo);
                    (appended, STORE_WALKS.with(|walks| walks.get()) - before)
                })
            });
            assert_eq!(appended.len(), sessions, "every session caught up");
            std::fs::remove_dir_all(&home).ok();
            walks
        };

        let one = walks_for("sweep-walks-one", 1);
        let many = walks_for("sweep-walks-many", 40);
        assert_eq!(
            many, one,
            "{many} walks for 40 sessions against {one} for one: the catch-up \
             walks the store once per session"
        );
    }

    /// A session read parses each transcript line once, however many scans
    /// read it. Markers and span used to parse every line each, twice over.
    #[test]
    fn a_session_read_parses_each_transcript_line_once() {
        let home = crate::scratch::root("usage-parse-once");
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("s.jsonl");
        let body = (0..40)
            .map(|n| {
                format!(r#"{{"type":"user","uuid":"u{n}","timestamp":"2026-09-01T09:00:{n:02}Z"}}"#)
            })
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, format!("{body}\nnot json at all\n")).unwrap();

        let before = LINE_PARSES.with(|parses| parses.get());
        let read = try_read_session(&path).unwrap();
        let parses = LINE_PARSES.with(|parses| parses.get()) - before;

        assert_eq!(parses, 41, "one parse for each of the 41 lines");
        assert!(
            read.span.is_some(),
            "the span still comes from the same pass"
        );
        std::fs::remove_dir_all(&home).ok();
    }

    /// The ledger a sweep hands back is the file as the sweep left it: what it
    /// read, then what it appended, so a load parses the ledger once. Compared
    /// with a fresh read of the file, line for line.
    #[test]
    fn a_sweeps_ledger_is_the_file_as_the_sweep_left_it() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, _, _root_guard) = fixture("sweep-shared-ledger");
        let home = many_lane_sessions("sweep-shared-ledger", &repo, 3, 1);
        let before = read(&repo).unwrap().len();

        let (ledger, parses, walks) = crate::platform::test_home::with_home(&home, || {
            out_of_lane(|| {
                let (parses, walks) = (ledger_parses(), store_walks());
                let ledger = sweep(&repo, &mut StoreListing::default(), &|| false);
                (ledger, ledger_parses() - parses, store_walks() - walks)
            })
        });

        let ledger = ledger.expect("the sweep ran and read the ledger");
        let on_disk = read(&repo).unwrap();
        assert!(on_disk.len() > before, "the sweep appended lines");
        assert_eq!(
            serde_json::to_value(&ledger).unwrap(),
            serde_json::to_value(&on_disk).unwrap()
        );
        assert_eq!(parses, 1, "the sweep parses the ledger once");
        assert_eq!(walks, store_count(), "the sweep walks each store once");
        std::fs::remove_dir_all(&home).ok();
    }

    /// A sweep told to stop between sessions lets go of the ledger lock, so
    /// the load that replaced it takes the lock and sweeps, instead of waiting
    /// out the lock's 3 seconds and skipping its sweep.
    ///
    /// The old sweep is held after its first session, with the lock, until the
    /// new one has had time to ask for it. It then banked that one session and
    /// no more, which the new sweep shows by banking the other three: a sweep
    /// that ignored the stop until its end would have banked all four itself.
    #[test]
    fn a_replaced_sweep_lets_go_of_the_ledger_lock_for_the_one_that_replaced_it() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, _, _root_guard) = fixture("sweep-replaced");
        let home = many_lane_sessions("sweep-replaced", &repo, 4, 1);
        let stop = std::sync::atomic::AtomicBool::new(false);
        let (mid_tx, mid_rx) = std::sync::mpsc::channel();

        let (old, new, waited) = out_of_lane(|| {
            std::thread::scope(|scope| {
                // `with_home` swaps the home of the thread it runs on, so each
                // sweep takes it up on its own thread.
                let old = scope.spawn(|| {
                    crate::platform::test_home::with_home(&home, || {
                        let checks = std::cell::Cell::new(0);
                        let cancelled = || {
                            checks.set(checks.get() + 1);
                            // Asked before the lock, then at the top of each
                            // session: the third time is the second session,
                            // with the first banked and the lock held.
                            if checks.get() == 3 {
                                mid_tx.send(()).unwrap();
                                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                                    std::thread::sleep(std::time::Duration::from_millis(5));
                                }
                            }
                            stop.load(std::sync::atomic::Ordering::SeqCst)
                        };
                        sweep(&repo, &mut StoreListing::default(), &cancelled)
                    })
                });

                mid_rx.recv().unwrap();
                let start = std::time::Instant::now();
                let new = scope.spawn(|| {
                    crate::platform::test_home::with_home(&home, || {
                        sweep_inner(&repo, &mut StoreListing::default(), &|| false)
                    })
                });
                // Long enough for the new sweep to be waiting on the lock.
                std::thread::sleep(std::time::Duration::from_millis(200));
                stop.store(true, std::sync::atomic::Ordering::SeqCst);
                let new = new.join().unwrap();
                (old.join().unwrap(), new, start.elapsed())
            })
        });

        assert!(old.is_none(), "the replaced sweep stops");
        let (appended, ledger) = new.expect("the new sweep took the lock and ran");
        assert!(ledger.is_some());
        assert_eq!(
            appended.len(),
            3,
            "the replaced sweep banked its first session and no more"
        );
        assert!(
            waited < std::time::Duration::from_secs(2),
            "the new sweep waited {waited:?}; the lock's own wait is 3 seconds"
        );
        std::fs::remove_dir_all(&home).ok();
    }

    /// A sweep told to stop during its lane catch-up does not go on to walk the
    /// stores for the directory pass, which it would do under the ledger lock
    /// for a result nobody reads.
    #[test]
    fn a_sweep_stopped_after_its_lane_catch_up_walks_no_store_for_the_directory_pass() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, _, _root_guard) = fixture("sweep-stopped-before-dirs");
        let home = many_lane_sessions("sweep-stopped-before-dirs", &repo, 1, 1);

        let (swept, walks) = crate::platform::test_home::with_home(&home, || {
            out_of_lane(|| {
                let checks = std::cell::Cell::new(0);
                // Before the lock, at the one session, then after it.
                let cancelled = || {
                    checks.set(checks.get() + 1);
                    checks.get() >= 3
                };
                let before = store_walks();
                let swept = sweep(&repo, &mut StoreListing::default(), &cancelled);
                (swept, store_walks() - before)
            })
        });

        assert!(swept.is_none());
        assert_eq!(walks, 1, "the lane catch-up's one walk, and no more");
        std::fs::remove_dir_all(&home).ok();
    }

    /// A sweep that is already cancelled takes no lock and appends nothing.
    #[test]
    fn a_cancelled_sweep_appends_nothing() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, _, _root_guard) = fixture("sweep-cancelled");
        let home = many_lane_sessions("sweep-cancelled", &repo, 3, 1);
        let before = read(&repo).unwrap().len();

        let swept = crate::platform::test_home::with_home(&home, || {
            out_of_lane(|| sweep(&repo, &mut StoreListing::default(), &|| true))
        });

        assert!(swept.is_none());
        assert_eq!(read(&repo).unwrap().len(), before);
        std::fs::remove_dir_all(&home).ok();
    }

    /// The one walk finds a transcript the way the per-session lookup does: by
    /// the end of its name. A file `agent-<id>.jsonl` is the lookup's answer
    /// for `<id>`, so the sweep banks from it as it always has.
    #[test]
    fn the_one_walk_matches_a_session_by_the_end_of_a_file_name() {
        let home = crate::scratch::root("usage-lane-files-suffix");
        let project = home.join(".claude/projects/-home-someone-work");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("agent-aaaa.jsonl"), "x").unwrap();
        std::fs::write(project.join("bbbb.jsonl"), "x").unwrap();
        std::fs::write(project.join("unrelated.jsonl"), "x").unwrap();

        let found = lane_session_files_in(
            &home,
            "claude",
            ["aaaa", "bbbb", "cccc"].into_iter(),
            &mut StoreListing::default(),
        );
        assert_eq!(
            found.get("aaaa"),
            session_file_in(&home, "claude", "aaaa").as_ref()
        );
        assert_eq!(
            found.get("bbbb"),
            session_file_in(&home, "claude", "bbbb").as_ref()
        );
        assert!(found.contains_key("aaaa"), "found by the end of the name");
        assert!(!found.contains_key("cccc"), "no transcript, no entry");
        assert_eq!(found.len(), 2);

        std::fs::remove_dir_all(&home).ok();
    }

    /// The `AfterUnderscore` shape (pi) matches a file only when the id
    /// follows an underscore, as the per-session lookup does. An id that
    /// merely ends a longer word in the name is no hit.
    #[test]
    fn the_one_walk_matches_an_id_after_an_underscore_for_pi() {
        let home = crate::scratch::root("usage-lane-files-pi");
        let project = home.join(".pi/agent/sessions/--work--");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("2026-08-04T06-14-15-743Z_aaaa.jsonl"), "x").unwrap();
        std::fs::write(project.join("x_abbbb.jsonl"), "x").unwrap();

        let found = lane_session_files_in(
            &home,
            "pi",
            ["aaaa", "bbbb"].into_iter(),
            &mut StoreListing::default(),
        );
        assert_eq!(
            found.get("aaaa"),
            session_file_in(&home, "pi", "aaaa").as_ref()
        );
        assert!(found.contains_key("aaaa"), "found after the underscore");
        assert_eq!(
            found.get("bbbb"),
            session_file_in(&home, "pi", "bbbb").as_ref()
        );
        assert!(
            !found.contains_key("bbbb"),
            "an id after any other character is no hit"
        );

        std::fs::remove_dir_all(&home).ok();
    }

    /// A kind stored in a home per session is not found by file name, so the
    /// one walk leaves it out and `sweep` looks it up the way it always did.
    #[test]
    fn the_one_walk_leaves_out_a_kind_stored_in_a_home_per_session() {
        let session = "0198e2c0-aaaa-4000-8000-00000000000a";
        let home = home_with("codex", session, "x");
        assert!(
            lane_session_files_in(
                &home,
                "codex",
                [session].into_iter(),
                &mut StoreListing::default()
            )
            .is_empty()
        );
        assert!(is_own_home("codex"));
        assert!(!is_own_home("claude"));
        std::fs::remove_dir_all(&home).ok();
    }

    /// A lane still in flight — one `lanes.json` names — is the dispatcher's
    /// alone. Its spend is banked at teardown and diffed against the snapshot
    /// `record_usage` took once at the top of the pass, so a catch-up line
    /// appended behind its back is banked a second time when that snapshot is
    /// diffed. `sweep` leaves it alone even though the ledger names its
    /// session and its transcript has grown.
    #[test]
    fn sweep_leaves_a_lane_the_dispatcher_still_owns_alone() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, _, _root_guard) = fixture("sweep-live-lane");
        let session = "0198e2c0-9999-4000-8000-000000000009";
        let home = home_with("claude", session, &transcript(&[("", 100), ("", 500)]));

        let banked = Entry {
            ts: crate::clock::rfc3339(jiff::Timestamp::now() - jiff::SignedDuration::from_secs(60)),
            task: "demo".into(),
            step: "implement".into(),
            session: session.into(),
            tokens: Tokens {
                output: 100,
                ..Tokens::default()
            },
            ..plain_entry()
        };
        append(&repo, &banked).unwrap();

        std::fs::create_dir_all(repo.home()).unwrap();
        std::fs::write(
            repo.lanes_file(),
            format!(
                "{{\"demo · implement\":{{\"started_at\":0,\"last_progress\":0,\
                 \"output_hash\":0,\"session\":\"{session}\"}}}}"
            ),
        )
        .unwrap();

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(
            appended.is_empty(),
            "a live lane is the dispatcher's to bank"
        );
        assert_eq!(
            read(&repo).unwrap().len(),
            1,
            "no catch-up line was written"
        );

        std::fs::remove_dir_all(&home).ok();
    }

    /// The catch-up line stands in the same `spoolway eval` row the lane's own
    /// turns did: `task`, `step`, `pipeline`, `agent`, `plan`, `run`, `trial`,
    /// `trial_group`, `routine` and `round` are copied from the session's most
    /// recent lane line. It
    /// carries no `outcome` — the turns swept up here were never judged.
    #[test]
    fn the_catch_up_line_copies_the_lanes_own_columns_and_carries_no_outcome() {
        let (repo, path, _root_guard) = fixture("settled-lane-columns");
        let lane = Entry {
            ts: crate::clock::rfc3339(jiff::Timestamp::now() - jiff::SignedDuration::from_secs(30)),
            task: "demo".into(),
            step: "implement".into(),
            pipeline: "impl_tdd".into(),
            agent: "pi".into(),
            plan: Some("epic".into()),
            round: 4,
            run: Some("r1234".into()),
            trial: Some("t9".into()),
            trial_group: Some("demo-group".into()),
            routine: Some("demo-routine".into()),
            outcome: Some("pass".into()),
            session: "s".into(),
            tokens: Tokens {
                output: 10,
                ..Tokens::default()
            },
            ..plain_entry()
        };
        append(&repo, &lane).unwrap();
        std::fs::write(&path, transcript(&[("", 10), ("", 7)])).unwrap();

        let ledger = read(&repo).unwrap();
        let line = catch_up(&repo, "claude", "s", &path, &ledger).expect("the catch-up line");

        assert_eq!(line.task, "demo");
        assert_eq!(line.step, "implement");
        assert_eq!(line.pipeline, "impl_tdd");
        assert_eq!(line.agent, "pi");
        assert_eq!(line.plan.as_deref(), Some("epic"));
        assert_eq!(line.round, 4);
        assert_eq!(line.run.as_deref(), Some("r1234"));
        assert_eq!(line.trial.as_deref(), Some("t9"));
        assert_eq!(line.trial_group.as_deref(), Some("demo-group"));
        assert_eq!(line.routine.as_deref(), Some("demo-routine"));
        assert_eq!(line.outcome, None, "late turns were never judged");
    }

    /// A catch-up line carries the complexity its lane's own line banked,
    /// beside `plan`, and none where that line had none — so a run's rows
    /// never disagree on it. Fails while the builder leaves it out: the
    /// first line has no complexity.
    #[test]
    fn the_catch_up_line_carries_the_lanes_complexity() {
        let (repo, path, _root_guard) = fixture("settled-lane-complexity");
        let lane = |session: &str, complexity: Option<u32>| Entry {
            ts: crate::clock::rfc3339(jiff::Timestamp::now() - jiff::SignedDuration::from_secs(30)),
            task: "demo".into(),
            step: "implement".into(),
            plan: Some("epic".into()),
            complexity,
            session: session.into(),
            tokens: Tokens {
                output: 10,
                ..Tokens::default()
            },
            ..plain_entry()
        };
        append(&repo, &lane("s1", Some(18))).unwrap();
        append(&repo, &lane("s2", None)).unwrap();
        std::fs::write(&path, transcript(&[("", 10), ("", 7)])).unwrap();

        let ledger = read(&repo).unwrap();
        let line = catch_up(&repo, "claude", "s1", &path, &ledger).expect("the catch-up line");
        assert_eq!(line.complexity, Some(18));
        let line = catch_up(&repo, "claude", "s2", &path, &ledger).expect("the catch-up line");
        assert_eq!(line.complexity, None);
        let written = std::fs::read_to_string(repo.usage_file()).unwrap();
        let last = written.lines().last().unwrap();
        assert!(!last.contains("complexity"), "{last}");
    }

    /// The two requests of [`TIERED_TRANSCRIPT`], stamped with a working
    /// directory so the directory and worktree sweeps can place them.
    fn tiered_transcript_in(cwd: &Path) -> String {
        let cwd = cwd.to_string_lossy();
        let turn = |n: u32, input: u64, cache_read: u64, output: u64| {
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "assistant",
                    "requestId": format!("req-{n}"),
                    "timestamp": format!("2026-08-04T07:00:0{n}.000Z"),
                    "cwd": cwd,
                    "message": {
                        "model": "claude-tiered",
                        "usage": {
                            "input_tokens": input,
                            "output_tokens": output,
                            "cache_read_input_tokens": cache_read,
                        },
                    },
                })
            )
        };
        turn(1, 1_000, 0, 100) + &turn(2, 50_000, 100_000, 200)
    }

    /// The second turn of [`tiered_transcript_in`], the one over the threshold.
    fn tiered_split() -> Tokens {
        Tokens {
            input: 50_000,
            output: 200,
            cache_read: 100_000,
            ..Tokens::default()
        }
    }

    /// What [`tiered_transcript_in`] costs under [`tiered_prices`]: the first
    /// turn at the base rates, the second at the tier's.
    fn tiered_cost() -> f64 {
        (1_000.0 * 1.0 + 100.0 * 10.0) / 1e6
            + (50_000.0 * 2.0 + 200.0 * 20.0 + 100_000.0 * 0.2) / 1e6
    }

    /// The settled-lane catch-up passes the project's `[models]` to the reader.
    /// Pricing the summed delta at the base rates would bank the first turn's
    /// rates for the second, which crossed the threshold.
    #[test]
    fn a_settled_lane_catch_up_prices_each_turn_at_its_own_tier() {
        let (mut repo, path, _root_guard) = fixture("settled-lane-tiered");
        repo.config.models = tiered_prices();
        std::fs::write(&path, tiered_transcript_in(Path::new("/work"))).unwrap();
        append(
            &repo,
            &Entry {
                ts: crate::clock::rfc3339(
                    jiff::Timestamp::now() - jiff::SignedDuration::from_secs(60),
                ),
                task: "demo".into(),
                step: "implement".into(),
                session: "s".into(),
                ..plain_entry()
            },
        )
        .unwrap();

        let ledger = read(&repo).unwrap();
        let line = catch_up(&repo, "claude", "s", &path, &ledger).expect("the catch-up line");

        let cost = line.cost_usd.expect("a priced lane has a cost");
        assert!((cost - tiered_cost()).abs() < 1e-12, "{cost}");
        assert_eq!(line.tier_tokens, tiered_split());
    }

    /// The headless interrupt's `bank_lane` reads the transcript itself, so it
    /// needs the project's `[models]` as well.
    #[test]
    fn bank_lane_prices_each_turn_at_its_own_tier() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (mut repo, _, _root_guard) = fixture("bank-lane-tiered");
        repo.config.models = tiered_prices();
        let session = "0198e2c0-9999-4000-8000-000000000031";
        let home = home_with("claude", session, &tiered_transcript_in(Path::new("/work")));

        let line = crate::platform::test_home::with_home(&home, || {
            bank_lane(&repo, "claude", session, "demo", "implement")
        })
        .expect("a banked line");

        let cost = line.cost_usd.expect("a priced lane has a cost");
        assert!((cost - tiered_cost()).abs() < 1e-12, "{cost}");
        assert_eq!(line.tier_tokens, tiered_split());

        std::fs::remove_dir_all(&home).ok();
    }

    /// `bank_lane` streams the ledger for a hand line instead of reading it
    /// whole. The subagents it banks must be those the full-list rule leaves to
    /// the lane: in with no hand line, out with one.
    #[test]
    fn bank_lane_leaves_subagents_out_exactly_when_the_ledger_has_a_hand_line() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, _, _root_guard) = fixture("bank-lane-hand");
        for (session, hand, output) in [
            ("0198e2c0-9999-4000-8000-000000000041", false, 100 + 30),
            ("0198e2c0-9999-4000-8000-000000000042", true, 100),
        ] {
            if hand {
                let line = Entry {
                    task: "other".into(),
                    step: "implement".into(),
                    session: session.into(),
                    hand: true,
                    ..Entry::neutral()
                };
                append(&repo, &line).unwrap();
            }
            let home = home_with("claude", session, &transcript(&[("", 100)]));
            let subagents = home
                .join(".claude/projects/-home-someone-work")
                .join(session)
                .join("subagents");
            std::fs::create_dir_all(&subagents).unwrap();
            std::fs::write(subagents.join("agent-a1.jsonl"), transcript(&[("", 30)])).unwrap();

            let line = crate::platform::test_home::with_home(&home, || {
                bank_lane(&repo, "claude", session, "demo", "implement")
            })
            .expect("a banked line");

            let owns =
                LedgerTotals::from_entries(&read(&repo).unwrap()).lane_owns_subagents(session);
            assert_eq!(owns, !hand);
            assert_eq!(line.tokens.output, output, "hand line: {hand}");
            std::fs::remove_dir_all(&home).ok();
        }
    }

    /// A session banked twice banks only what it had not banked before: the
    /// new total minus the banked cost, never below zero.
    #[test]
    fn a_session_banked_twice_banks_only_the_cost_not_banked_before() {
        let (mut repo, _, _root_guard) = fixture("bank-twice-tiered");
        repo.config.models = tiered_prices();
        let dir = crate::scratch::root("bank-twice-tiered-files");
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("first.jsonl");
        let both = dir.join("both.jsonl");
        let whole = tiered_transcript_in(Path::new("/work"));
        let first_line = whole.lines().next().unwrap();
        std::fs::write(&first, format!("{first_line}\n")).unwrap();
        std::fs::write(&both, &whole).unwrap();

        let harvest = |path: &Path| harvest_file("claude", path, &repo.config.models).unwrap();
        let one = bank_lane_from(
            &repo,
            "claude",
            "s",
            "demo",
            "implement",
            jiff::Timestamp::now(),
            &harvest(&first),
        )
        .expect("a first bank");
        let two = bank_lane_from(
            &repo,
            "claude",
            "s",
            "demo",
            "implement",
            jiff::Timestamp::now(),
            &harvest(&both),
        )
        .expect("a second bank");

        let base_turn = (1_000.0 * 1.0 + 100.0 * 10.0) / 1e6;
        assert!((one.cost_usd.unwrap() - base_turn).abs() < 1e-12);
        assert!((two.cost_usd.unwrap() - (tiered_cost() - base_turn)).abs() < 1e-12);
        assert!(
            (one.cost_usd.unwrap() + two.cost_usd.unwrap() - tiered_cost()).abs() < 1e-12,
            "the two lines total the transcript"
        );

        // A later total below what the ledger already holds is floored.
        let whole = harvest(&both);
        let ledger = read(&repo).unwrap();
        let delta = banked_delta(
            "s",
            &ledger,
            &Harvest {
                tokens: Tokens {
                    input: whole.tokens.input + 1,
                    ..whole.tokens
                },
                cost_usd: Some(0.0),
                ..whole
            },
        )
        .expect("one token more than banked");
        assert_eq!(delta.cost_usd, Some(0.0));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A turn with no price makes the lane's cost unknown even when the last
    /// turn's model is priced; pricing the delta at that last model would bank
    /// a figure that hides the unpriced turn.
    #[test]
    fn a_lane_with_an_unpriced_turn_banks_no_cost() {
        let (mut repo, _, _root_guard) = fixture("bank-unpriced-turn");
        repo.config.models = tiered_prices();
        let dir = crate::scratch::root("bank-unpriced-turn-files");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let unpriced = r#"{"type":"assistant","requestId":"req-0","message":{"model":"mystery-model","usage":{"input_tokens":10,"output_tokens":10}}}"#;
        std::fs::write(
            &path,
            format!("{unpriced}\n{}", tiered_transcript_in(Path::new("/work"))),
        )
        .unwrap();
        let harvest = harvest_file("claude", &path, &repo.config.models).unwrap();
        assert_eq!(harvest.model, "claude-tiered", "the last turn is priced");

        let line = bank_lane_from(
            &repo,
            "claude",
            "s",
            "demo",
            "implement",
            jiff::Timestamp::now(),
            &harvest,
        )
        .expect("a banked line");
        assert_eq!(line.cost_usd, None);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A settled lane whose transcript has not moved since its last banked line
    /// is not read at all — `spoolway eval` runs on every invocation, and
    /// re-parsing the largest file in every finished run each time is the
    /// cost this gate removes.
    #[test]
    fn a_settled_lane_whose_transcript_has_not_moved_is_not_read() {
        let (repo, path, _root_guard) = fixture("settled-lane-still");
        // The transcript holds spend the ledger has never seen...
        std::fs::write(&path, transcript(&[("", 100), ("", 999)])).unwrap();
        // ...but its clock sits before the line the dispatcher last banked.
        crate::scratch::set_mtime(
            &path,
            std::time::SystemTime::now() - std::time::Duration::from_secs(120),
        );
        let banked = Entry {
            ts: crate::clock::rfc3339(jiff::Timestamp::now()),
            task: "demo".into(),
            step: "implement".into(),
            session: "s".into(),
            tokens: Tokens {
                output: 100,
                ..Tokens::default()
            },
            ..plain_entry()
        };
        append(&repo, &banked).unwrap();

        let ledger = read(&repo).unwrap();
        assert!(
            catch_up(&repo, "claude", "s", &path, &ledger).is_none(),
            "nothing has arrived since the ledger last saw this session"
        );
        assert_eq!(read(&repo).unwrap().len(), 1, "no line was appended");
    }

    /// A real Claude Code transcript's shape: the last reply is old, and later
    /// lines that never reach the model — a queue operation, a user line, and
    /// two with no timestamp at all — moved the file's modified time to now.
    #[test]
    fn session_age_reads_the_last_reply_not_the_modified_time() {
        let root = crate::scratch::root("usage-session-age-last-reply");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("s.jsonl");
        let reply = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(34);
        let later = crate::clock::rfc3339(jiff::Timestamp::now());
        std::fs::write(
            &path,
            format!(
                "{{\"type\":\"assistant\",\"requestId\":\"r1\",\"timestamp\":\"{}\",\
                 \"message\":{{\"model\":\"claude-opus-5\",\"usage\":{{\"input_tokens\":2,\
                 \"output_tokens\":1,\"cache_read_input_tokens\":376693,\
                 \"cache_creation_input_tokens\":0}}}}}}\n\
                 {{\"type\":\"system\",\"timestamp\":\"{later}\"}}\n\
                 {{\"type\":\"queue-operation\",\"timestamp\":\"{later}\"}}\n\
                 {{\"type\":\"cost-state\"}}\n\
                 {{\"type\":\"last-prompt\"}}\n",
                crate::clock::rfc3339(reply)
            ),
        )
        .unwrap();
        let (age, reading) = session_age_at("claude", &path).unwrap();
        assert_eq!(reading, AgeReading::LastReply);
        assert!(age > std::time::Duration::from_secs(33 * 3600), "{age:?}");
    }

    /// No timestamp on the usage line: the modified time is the only clock,
    /// and the reading says so.
    #[test]
    fn session_age_falls_back_to_the_modified_time_without_a_reply_timestamp() {
        let root = crate::scratch::root("usage-session-age-modified");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("s.jsonl");
        std::fs::write(
            &path,
            "{\"type\":\"assistant\",\"requestId\":\"r1\",\"message\":{\"model\":\"claude-opus-5\",\
             \"usage\":{\"input_tokens\":2,\"output_tokens\":1,\"cache_read_input_tokens\":0,\
             \"cache_creation_input_tokens\":0}}}\n",
        )
        .unwrap();
        let (age, reading) = session_age_at("claude", &path).unwrap();
        assert_eq!(reading, AgeReading::Modified);
        assert!(age < std::time::Duration::from_secs(60), "{age:?}");
    }

    /// The tie: a transcript last written in the very second its banked line
    /// was is read, not skipped — a line banked as the last turn landed is no
    /// proof nothing came after it.
    #[test]
    fn a_transcript_touched_at_the_banked_lines_instant_is_read() {
        let (repo, path, _root_guard) = fixture("settled-lane-tie");
        let banked = Entry {
            ts: crate::clock::rfc3339(jiff::Timestamp::now()),
            task: "demo".into(),
            step: "implement".into(),
            session: "s".into(),
            tokens: Tokens {
                output: 10,
                ..Tokens::default()
            },
            ..plain_entry()
        };
        append(&repo, &banked).unwrap();
        std::fs::write(&path, transcript(&[("", 10), ("", 5)])).unwrap();
        let at = std::time::SystemTime::try_from(crate::clock::parse_rfc3339(&banked.ts).unwrap())
            .unwrap();
        crate::scratch::set_mtime(&path, at);

        let ledger = read(&repo).unwrap();
        let line =
            catch_up(&repo, "claude", "s", &path, &ledger).expect("a tie is read, not skipped");
        assert_eq!(line.tokens.output, 5);
    }

    /// The catch-up line is stamped with the instant the caller took *before*
    /// the harvest, not a clock read after it. A record that lands between the
    /// harvest reaching EOF and a later reading gets a file mtime older than
    /// that reading; the next sweep's gate compares the transcript's mtime to
    /// this line's `ts`, so a `ts` chosen after the read would make every
    /// future sweep skip the unread tail. Here the transcript's own clock
    /// sits just past the watermark, and that alone must make the next sweep
    /// read it.
    #[test]
    fn a_record_landing_after_the_harvest_watermark_is_still_swept() {
        let (repo, path, _root_guard) = fixture("settled-lane-watermark");
        let torn_down = Entry {
            ts: crate::clock::rfc3339(
                jiff::Timestamp::now() - jiff::SignedDuration::from_secs(300),
            ),
            task: "demo".into(),
            step: "implement".into(),
            session: "s".into(),
            tokens: Tokens {
                output: 100,
                ..Tokens::default()
            },
            ..plain_entry()
        };
        append(&repo, &torn_down).unwrap();
        std::fs::write(&path, transcript(&[("", 100), ("", 40)])).unwrap();

        // The watermark a sweep takes before it reads the file.
        let watermark = jiff::Timestamp::now();
        let ledger = read(&repo).unwrap();
        let first = catch_up_settled_lane_at(&repo, "claude", "s", &path, watermark, &ledger)
            .expect("the catch-up line");
        assert_eq!(
            first.ts,
            crate::clock::rfc3339(watermark),
            "stamped with the pre-harvest watermark, not a later clock"
        );

        // A turn the first harvest never saw lands now. Its file mtime is just
        // past the watermark — the only thing newer than the banked line.
        std::fs::write(&path, transcript(&[("", 100), ("", 40), ("", 7)])).unwrap();
        crate::scratch::set_mtime(
            &path,
            std::time::SystemTime::try_from(watermark).unwrap()
                + std::time::Duration::from_millis(500),
        );

        let ledger = read(&repo).unwrap();
        let tail = catch_up(&repo, "claude", "s", &path, &ledger)
            .expect("the tail written past the watermark is not lost to the gate");
        assert_eq!(tail.tokens.output, 7);
    }

    /// A dispatched lane's spend includes the subagents it started. Claude Code
    /// writes each subagent's turns to `<session>/subagents/agent-<id>.jsonl`
    /// beside the root transcript, so catching a settled lane up to its
    /// transcript must bank those turns on the lane's own line, once.
    #[test]
    fn a_settled_lanes_catch_up_banks_the_spend_of_its_subagents() {
        let (repo, path, _root_guard) = fixture("settled-lane-subagent");
        let torn_down = Entry {
            ts: crate::clock::rfc3339(
                jiff::Timestamp::now() - jiff::SignedDuration::from_secs(300),
            ),
            task: "demo".into(),
            step: "implement".into(),
            session: "s".into(),
            tokens: Tokens {
                output: 100,
                ..Tokens::default()
            },
            ..plain_entry()
        };
        append(&repo, &torn_down).unwrap();
        std::fs::write(&path, transcript(&[("", 100)])).unwrap();
        // The root has not moved since the torn-down line, so only the
        // subagent's file can open the catch-up's gate.
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();
        let subagents = path.parent().unwrap().join("s/subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(
            subagents.join("agent-a1.jsonl"),
            transcript(&[("", 30), ("", 12)]),
        )
        .unwrap();

        let ledger = read(&repo).unwrap();
        let line = catch_up(&repo, "claude", "s", &path, &ledger)
            .expect("a subagent's spend the ledger has not seen is banked on the lane");
        assert_eq!(line.session, "s");
        assert_eq!(line.step, "implement");
        assert_eq!(line.tokens.output, 30 + 12);

        let ledger = read(&repo).unwrap();
        assert!(
            catch_up(&repo, "claude", "s", &path, &ledger).is_none(),
            "the subagent's spend is counted once"
        );
    }

    /// [`transcript`] with no input tokens on its turns. The fixture's row
    /// prices output only, and a rate a row leaves out falls back to the
    /// built-in table, so the turns' input would otherwise put a few millionths
    /// of a dollar on every figure these tests compare exactly.
    fn output_only(records: &[(&str, u64)]) -> String {
        let text = transcript(records);
        assert!(text.contains("\"input_tokens\":10"), "{text}");
        text.replace("\"input_tokens\":10", "\"input_tokens\":0")
    }

    /// One `cost-state` record, as Claude Code appends it to the root transcript.
    fn cost_state(total: f64, model: &str) -> String {
        format!(
            "{}\n",
            serde_json::json!({
                "type": "cost-state",
                "totalCostUSD": total,
                "modelUsage": {model: {"costUSD": total}},
                "hasUnknownModelCost": false,
            })
        )
    }

    /// Claude Code's total restarts with its process, so the session's spend is
    /// the last record of each run added up, and a model run with the
    /// long-context window is the same model.
    #[test]
    fn the_reported_total_is_the_last_record_of_each_process_run() {
        let (_repo, path, _root_guard) = fixture("reported-runs");
        let mut text = transcript(&[("", 10)]);
        // One run climbing to 3.0, a restart that climbs to 2.0, a third at 0.5.
        for (total, model) in [
            (1.0, "claude-opus-5[1m]"),
            (3.0, "claude-opus-5[1m]"),
            (0.5, "claude-opus-5"),
            (2.0, "claude-opus-5"),
            (0.5, "claude-haiku-5-5"),
        ] {
            text += &cost_state(total, model);
        }
        std::fs::write(&path, text).unwrap();

        let harvest = harvest_file("claude", &path, &BTreeMap::new()).expect("nothing read");
        assert_eq!(harvest.reported_usd, Some(3.0 + 2.0 + 0.5));
        assert_eq!(harvest.reported_models["claude-opus-5"], 3.0 + 2.0);
        assert_eq!(harvest.reported_models["claude-haiku-5-5"], 0.5);
        assert!(
            !harvest
                .reported_models
                .keys()
                .any(|name| name.contains("[1m]")),
            "{:?}",
            harvest.reported_models
        );
    }

    /// A kind other than claude never writes one, and a record of the name in
    /// a transcript of another shape is not Claude Code's total.
    #[test]
    fn only_a_claude_transcript_is_read_for_a_reported_total() {
        let (_repo, path, _root_guard) = fixture("reported-pi");
        let text = format!("{CLAUDE_TRANSCRIPT}{}", cost_state(9.0, "claude-opus-5"));
        std::fs::write(&path, &text).unwrap();
        assert_eq!(
            harvest_file("claude", &path, &BTreeMap::new())
                .unwrap()
                .reported_usd,
            Some(9.0)
        );
        // A transcript pi does read turns from, with the record in it: the
        // total is Claude Code's, so no other kind takes it.
        let pi_turn = r#"{"type":"message","id":"t1","message":{"role":"assistant","model":"fake-local","usage":{"input":5,"output":1,"cacheRead":0,"cacheWrite":0}}}"#;
        std::fs::write(&path, format!("{pi_turn}\n{}", cost_state(9.0, "x"))).unwrap();
        let pi = read_transcript("pi", &path, &BTreeMap::new())
            .total
            .expect("pi reads its own turn");
        assert_eq!(pi.reported_usd, None);
        let plain = home_with("claude", "s0", CLAUDE_TRANSCRIPT);
        let found = session_file_in(&plain, "claude", "s0").unwrap();
        assert_eq!(
            harvest_file("claude", &found, &BTreeMap::new())
                .unwrap()
                .reported_usd,
            None
        );
    }

    /// What the session is banked at is the larger of the reported total and
    /// the priced turns, whichever way round they fall.
    #[test]
    fn the_banked_cost_is_the_larger_of_reported_and_priced() {
        let (repo, path, _root_guard) = fixture("reported-larger");
        // 1M output tokens at the fixture's $10/M.
        let priced = output_only(&[("", 1_000_000)]);

        std::fs::write(
            &path,
            format!("{priced}{}", cost_state(10.5, "claude-opus-5")),
        )
        .unwrap();
        let harvest = harvest_file("claude", &path, &repo.config.models).unwrap();
        assert_eq!(harvest.cost_usd, Some(10.5));

        std::fs::write(
            &path,
            format!("{priced}{}", cost_state(9.0, "claude-opus-5")),
        )
        .unwrap();
        let harvest = harvest_file("claude", &path, &repo.config.models).unwrap();
        assert_eq!(harvest.cost_usd, Some(10.0));
        assert_eq!(harvest.reported_usd, Some(9.0));

        std::fs::write(&path, &priced).unwrap();
        let harvest = harvest_file("claude", &path, &repo.config.models).unwrap();
        assert_eq!(harvest.cost_usd, Some(10.0));
        assert_eq!(harvest.reported_usd, None);
    }

    /// The reported total includes the subagents, which are priced from their
    /// own transcripts too. A lane's figure is the larger of the reported total
    /// and the priced root plus subagents — never the two added — and a root
    /// read alone, as the sweep reads it, leaves the subagents out.
    #[test]
    fn a_reported_total_is_not_added_to_the_subagents_it_already_holds() {
        let (repo, path, _root_guard) = fixture("reported-subagents");
        let path = path.with_file_name("s.jsonl");
        // Root: $10 priced. Subagent: $4 priced.
        let subagents = path.parent().unwrap().join("s/subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(
            subagents.join("agent-a1.jsonl"),
            output_only(&[("", 400_000)]),
        )
        .unwrap();
        // Claude Code reports $15: the $14 of priced turns plus $1 of its own.
        std::fs::write(
            &path,
            format!(
                "{}{}",
                output_only(&[("", 1_000_000)]),
                cost_state(15.0, "claude-opus-5")
            ),
        )
        .unwrap();

        let lane = harvest_lane_file("claude", "s", &path, &repo.config.models).unwrap();
        assert_eq!(lane.cost_usd, Some(15.0));
        assert_eq!(lane.reported_usd, Some(15.0));

        let root = harvest_file("claude", &path, &repo.config.models).unwrap();
        assert_eq!(
            root.cost_usd,
            Some(11.0),
            "the $4 is the subagent's own line"
        );
        assert_eq!(root.reported_usd, Some(15.0), "as Claude Code said it");

        // Reported below the priced sum: the priced sum stands.
        std::fs::write(
            &path,
            format!(
                "{}{}",
                output_only(&[("", 1_000_000)]),
                cost_state(12.0, "claude-opus-5")
            ),
        )
        .unwrap();
        let lane = harvest_lane_file("claude", "s", &path, &repo.config.models).unwrap();
        assert_eq!(lane.cost_usd, Some(14.0));
    }

    /// A subagent whose model nothing prices must not take the lane's reported
    /// total with it: Claude Code's figure still covers that spend.
    #[test]
    fn an_unpriced_subagent_leaves_the_reported_total_banked() {
        let (repo, path, _root_guard) = fixture("reported-unpriced-sub");
        let path = path.with_file_name("s.jsonl");
        let subagents = path.parent().unwrap().join("s/subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(
            subagents.join("agent-a1.jsonl"),
            transcript(&[("", 10)]).replace("claude-opus-5", "fake-cloud"),
        )
        .unwrap();
        std::fs::write(
            &path,
            format!(
                "{}{}",
                transcript(&[("", 10)]),
                cost_state(5.0, "claude-opus-5")
            ),
        )
        .unwrap();

        let lane = harvest_lane_file("claude", "s", &path, &repo.config.models).unwrap();
        assert_eq!(lane.reported_usd, Some(5.0));
        assert_eq!(lane.cost_usd, Some(5.0));
    }

    /// A lane's reported total is Claude Code's own figure, even when it lags
    /// what the subagents price to; the cost stays the priced sum.
    #[test]
    fn a_lagging_reported_total_is_banked_as_reported_and_costs_the_priced_sum() {
        let (repo, path, _root_guard) = fixture("reported-lagging");
        let path = path.with_file_name("s.jsonl");
        let subagents = path.parent().unwrap().join("s/subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(
            subagents.join("agent-a1.jsonl"),
            output_only(&[("", 400_000)]),
        )
        .unwrap();
        std::fs::write(
            &path,
            format!(
                "{}{}",
                output_only(&[("", 10)]),
                cost_state(0.01, "claude-opus-5")
            ),
        )
        .unwrap();

        let lane = harvest_lane_file("claude", "s", &path, &repo.config.models).unwrap();
        assert_eq!(lane.reported_usd, Some(0.01));
        assert!((lane.cost_usd.unwrap() - 4.0001).abs() < 1e-9);
    }

    /// The board's live reading is the harvest the ledger line is diffed
    /// against, so it holds the reported total too: root alone, and root with
    /// the subagents a lane owns.
    #[test]
    fn a_live_reading_holds_the_reported_total() {
        let (repo, path, _root_guard) = fixture("reported-live");
        let path = path.with_file_name("s.jsonl");
        std::fs::write(
            &path,
            format!(
                "{}{}",
                output_only(&[("", 1_000_000)]),
                cost_state(10.5, "claude-opus-5")
            ),
        )
        .unwrap();
        let live = live_of("claude", "s", false, &path, &repo.config.models).unwrap();
        assert_eq!(live.harvest.cost_usd, Some(10.5));

        let subagents = path.parent().unwrap().join("s/subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(
            subagents.join("agent-a1.jsonl"),
            output_only(&[("", 400_000)]),
        )
        .unwrap();
        let live = live_of("claude", "s", true, &path, &repo.config.models).unwrap();
        assert_eq!(
            live.harvest.cost_usd,
            Some(14.0),
            "reported 10.5 is below the priced $14, which stands"
        );
        let live = live_of("claude", "s", false, &path, &repo.config.models).unwrap();
        assert_eq!(
            live.harvest.cost_usd,
            Some(10.0),
            "a root read alone takes the subagents' $4 off the reported 10.5"
        );
    }

    /// The total does not depend on the per-model split being there.
    #[test]
    fn a_cost_state_without_a_model_split_still_gives_its_total() {
        let (_repo, path, _root_guard) = fixture("reported-no-split");
        std::fs::write(
            &path,
            format!(
                "{}{}\n",
                transcript(&[("", 10)]),
                r#"{"type":"cost-state","totalCostUSD":2.5}"#
            ),
        )
        .unwrap();
        let harvest = harvest_file("claude", &path, &BTreeMap::new()).unwrap();
        assert_eq!(harvest.reported_usd, Some(2.5));
        assert!(harvest.reported_models.is_empty());
    }

    /// The headless interrupt banks with no line to carry from, so a routine
    /// copy's line takes its routine from the task's own file. Fails while
    /// only a carry could supply it: the line had no routine.
    #[test]
    fn a_line_banked_with_no_carry_reads_the_routine_off_its_task() {
        let (repo, path, _root_guard) = fixture("bank-no-carry-routine");
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("release-6.md"),
            "---\nid: release-6\nroutine: release\nstage: implement\n---\n## Goal\ndemo\n",
        )
        .unwrap();
        std::fs::write(&path, transcript(&[("", 10)])).unwrap();
        let harvest = harvest_file("claude", &path, &repo.config.models).unwrap();

        let bank = |task: &str, session: &str| {
            bank_lane_from(
                &repo,
                "claude",
                session,
                task,
                "implement",
                jiff::Timestamp::now(),
                &harvest,
            )
            .expect("a banked line")
        };
        assert_eq!(bank("release-6", "s1").routine.as_deref(), Some("release"));
        assert_eq!(
            bank("plain", "s2").routine,
            None,
            "no task file, no routine"
        );
    }

    /// With no line to carry from, the headless interrupt's line reads the
    /// complexity off the task's own file, as it does the routine, so that
    /// line is not the one row of the run without it. Fails while only a
    /// carry could supply it: the line has none.
    #[test]
    fn a_line_banked_with_no_carry_reads_the_complexity_off_its_task() {
        let (repo, path, _root_guard) = fixture("bank-no-carry-complexity");
        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("hard.md"),
            "---\nid: hard\ncomplexity: 64\nstage: implement\n---\n## Goal\ndemo\n",
        )
        .unwrap();
        std::fs::write(&path, transcript(&[("", 10)])).unwrap();
        let harvest = harvest_file("claude", &path, &repo.config.models).unwrap();

        let bank = |task: &str, session: &str| {
            bank_lane_from(
                &repo,
                "claude",
                session,
                task,
                "implement",
                jiff::Timestamp::now(),
                &harvest,
            )
            .expect("a banked line")
        };
        assert_eq!(bank("hard", "s1").complexity, Some(64));
        assert_eq!(bank("plain", "s2").complexity, None, "no task file");
    }

    /// A reported total that lands after the lane was banked, with no new turn
    /// beside it, is picked up as a delta of its own — once.
    #[test]
    fn a_reported_total_landing_after_the_bank_is_caught_up_as_a_delta() {
        let (repo, path, _root_guard) = fixture("reported-late");
        std::fs::write(
            &path,
            format!(
                "{}{}",
                output_only(&[("", 1_000_000)]),
                cost_state(10.0, "claude-opus-5")
            ),
        )
        .unwrap();
        let first = bank_lane_at(
            &repo,
            "claude",
            "s",
            "demo",
            "implement",
            jiff::Timestamp::now() - jiff::SignedDuration::from_secs(300),
            None,
            &[],
            &harvest_file("claude", &path, &repo.config.models).unwrap(),
        )
        .expect("the lane's own line");
        assert_eq!(first.cost_usd, Some(10.0));
        assert_eq!(first.reported_usd, Some(10.0));
        let carried = Entry {
            task: "demo".into(),
            step: "implement".into(),
            ..first
        };
        // The classifier and title calls land after teardown: no new turn.
        let mut text = std::fs::read_to_string(&path).unwrap();
        text += &cost_state(10.25, "claude-opus-5");
        std::fs::write(&path, text).unwrap();

        let ledger = vec![carried];
        let late = catch_up(&repo, "claude", "s", &path, &ledger)
            .expect("a cost-state with no new turn still moves the bank");
        assert!(late.tokens.is_zero());
        assert!((late.cost_usd.unwrap() - 0.25).abs() < 1e-9);
        assert!((late.reported_usd.unwrap() - 0.25).abs() < 1e-9);

        let ledger = vec![ledger[0].clone(), late];
        assert!(
            catch_up(&repo, "claude", "s", &path, &ledger).is_none(),
            "the late spend is counted once"
        );
    }

    /// The board subtracts the ledger's banked lines from the live reading, and
    /// those lines now include subagent spend, so the live reading has to
    /// include it too or a resumed lane reads zero.
    #[test]
    fn a_live_reading_counts_the_subagents_the_ledger_line_counts() {
        let (_repo, path, _root_guard) = fixture("live-lane-subagent");
        std::fs::write(&path, transcript(&[("", 100)])).unwrap();
        let subagents = path.parent().unwrap().join("s/subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(
            subagents.join("agent-a1.jsonl"),
            transcript(&[("", 30), ("", 12)]),
        )
        .unwrap();

        let live = live_of("claude", "s", true, &path, &BTreeMap::new()).expect("nothing read");
        assert_eq!(live.harvest.tokens.output, 100 + 30 + 12);
    }

    /// A hand session's subagents are banked by the sweep as lines of their own,
    /// so a settled lane's catch-up on a session it resumed from a hand line
    /// must not bank them too. Covers the catch-up only: the teardown and
    /// interrupt paths share the rule but are not driven here.
    #[test]
    fn a_lane_resuming_a_hand_session_leaves_its_subagents_to_the_sweep() {
        let (repo, path, _root_guard) = fixture("hand-session-subagent");
        let hand_line = Entry {
            ts: crate::clock::rfc3339(
                jiff::Timestamp::now() - jiff::SignedDuration::from_secs(300),
            ),
            task: "demo".into(),
            step: "implement".into(),
            session: "s".into(),
            hand: true,
            command: None,
            tokens: Tokens {
                output: 100,
                ..Tokens::default()
            },
            ..plain_entry()
        };
        append(&repo, &hand_line).unwrap();
        // The lane that resumed the session banked at teardown, so the newest
        // line is the dispatcher's and a per-line `hand` check alone would
        // fold the subagent in.
        let lane_line = Entry {
            ts: crate::clock::rfc3339(
                jiff::Timestamp::now() - jiff::SignedDuration::from_secs(200),
            ),
            hand: false,
            command: None,
            tokens: Tokens::default(),
            ..hand_line.clone()
        };
        append(&repo, &lane_line).unwrap();
        std::fs::write(&path, transcript(&[("", 100), ("", 5)])).unwrap();
        let subagents = path.parent().unwrap().join("s/subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(subagents.join("agent-a1.jsonl"), transcript(&[("", 30)])).unwrap();

        let ledger = read(&repo).unwrap();
        let totals = LedgerTotals::from_entries(&ledger);
        assert!(!totals.lane_owns_subagents("s"));
        assert!(totals.lane_owns_subagents("another"));
        let line = catch_up(&repo, "claude", "s", &path, &ledger).expect("root moved");
        assert_eq!(line.tokens.output, 5, "the subagent's 30 is the sweep's");
    }

    /// The board's cache gate and the catch-up's gate both read this: a
    /// subagent that finishes after the root's last write still moves it.
    #[test]
    fn a_lane_is_touched_when_only_a_subagent_file_moved() {
        let (_repo, path, _root_guard) = fixture("lane-touched-subagent");
        std::fs::write(&path, transcript(&[("", 1)])).unwrap();
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();
        let subagents = path.parent().unwrap().join("s/subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(subagents.join("agent-a1.jsonl"), transcript(&[("", 1)])).unwrap();

        assert!(lane_touched_at(&path, "s") > touched_at(&path));
        assert_eq!(lane_touched_at(&path, "none"), touched_at(&path));
    }

    // -------------------------------------------- watched directories, swept

    /// A scratch repo whose `[watch]` table names nothing extra — its own root
    /// is always in the resolved set — paired with a scratch home laid out the
    /// way `home_with` lays claude's and pi's out, so `sweep_dirs` can be
    /// driven with both real directories on disk that `Config::watch_roots`
    /// requires.
    fn dir_fixture(name: &str) -> (Repo, PathBuf, crate::scratch::ScratchRoot) {
        let (mut repo, _, root_guard) = fixture(name);
        std::fs::create_dir_all(&repo.root).unwrap();
        repo.root = repo.root.canonical().unwrap();
        let root = repo.root.clone();
        (repo, root, root_guard)
    }

    /// A transcript in the shape a real one carries `cwd` in: one record per
    /// turn, each stamped with the session's working directory the way both
    /// claude and pi write it on every line.
    fn transcript_in(cwd: &Path, records: &[(&str, u64)]) -> String {
        let mut out = String::new();
        for (n, (marker, output)) in records.iter().enumerate() {
            if !marker.is_empty() {
                out += &format!(
                    "{}\n",
                    serde_json::json!({
                        "type": "user",
                        "cwd": cwd.to_string_lossy(),
                        "message": {"role": "user", "content":
                            format!("<command-name>{marker}</command-name>\n<command-args></command-args>")},
                    })
                );
            }
            out += &format!(
                "{}\n",
                serde_json::json!({
                    "type": "assistant",
                    "requestId": format!("req-{n}"),
                    "cwd": cwd.to_string_lossy(),
                    "message": {
                        "model": "claude-opus-5",
                        "usage": {"input_tokens": 10, "output_tokens": output},
                    },
                })
            );
        }
        out
    }

    /// A `.claude/projects/<escaped>/<session>.jsonl` transcript under a fresh
    /// scratch home — the directory name is nonsense on purpose, since the
    /// walk must read `cwd` off the transcript and never reproduce the
    /// escaping that names the directory.
    fn claude_home_with(name: &str, session: &str, lines: &str) -> crate::scratch::ScratchRoot {
        let root = crate::scratch::root(&format!("dir-sweep-{name}"));
        let dir = root.join(".claude/projects/-nonsense-escaping-nobody-should-read");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{session}.jsonl")), lines).unwrap();
        root
    }

    /// A transcript whose `cwd` sits under a watched root is banked as a
    /// directory line: `dir` names the root, and the line is invisible to
    /// `is_lane`.
    #[test]
    fn a_transcript_under_a_watched_root_is_banked_as_a_directory_line() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-match");
        let session = "0198e2c0-1111-4000-8000-00000000d001";
        let home = claude_home_with("match", session, &transcript_in(&root, &[("", 42)]));

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(appended.len(), 1, "one directory line");
        assert_eq!(appended[0].session, session);
        assert_eq!(
            appended[0].dir.as_deref(),
            Some(root.to_string_lossy().as_ref())
        );
        assert_eq!(appended[0].tokens.output, 42);
        assert!(!appended[0].is_lane(), "invisible to eval");
        assert_eq!(appended[0].task, "");
        assert_eq!(appended[0].step, "");
        assert_eq!(appended[0].pipeline, "");
        assert_eq!(appended[0].outcome, None);
        assert_eq!(appended[0].run, None);
        assert_eq!(appended[0].pipeline_version, "");

        std::fs::remove_dir_all(&home).ok();
    }

    /// A transcript whose `cwd` sits outside every watched root banks
    /// nothing.
    #[test]
    fn a_transcript_outside_every_watched_root_banks_nothing() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, _root, _root_guard) = dir_fixture("dir-no-match");
        let elsewhere = crate::scratch::root("dir-sweep-elsewhere-cwd");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let session = "0198e2c0-2222-4000-8000-00000000d002";
        let home = claude_home_with("no-match", session, &transcript_in(&elsewhere, &[("", 42)]));

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(appended.is_empty(), "cwd never entered a watched root");
        assert!(read(&repo).unwrap().is_empty());

        std::fs::remove_dir_all(&home).ok();
    }

    /// A transcript with no readable `cwd` at all banks nothing — absence is
    /// never guessed at.
    #[test]
    fn a_transcript_with_no_readable_cwd_banks_nothing() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, _root, _root_guard) = dir_fixture("dir-no-cwd");
        let session = "0198e2c0-3333-4000-8000-00000000d003";
        let lines = format!(
            "{}\n",
            serde_json::json!({"type": "mode", "mode": "normal", "sessionId": session})
        );
        let home = claude_home_with("no-cwd", session, &lines);

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(appended.is_empty(), "no cwd to match against");

        std::fs::remove_dir_all(&home).ok();
    }

    /// A byte that will not even read as UTF-8 ahead of the first `cwd` must
    /// not make the whole transcript unbankable — it is skipped like any
    /// other unparseable line, and the search continues to the one after it.
    #[test]
    fn transcript_cwd_skips_a_line_that_will_not_read_as_utf8() {
        let root = crate::scratch::root("transcript-cwd-bad-utf8");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("session.jsonl");
        let mut bytes = vec![0xff, 0xfe, 0xfd];
        bytes.push(b'\n');
        bytes.extend_from_slice(
            serde_json::json!({"type": "user", "cwd": "/home/someone/work"})
                .to_string()
                .as_bytes(),
        );
        bytes.push(b'\n');
        std::fs::write(&path, bytes).unwrap();

        assert_eq!(
            transcript_cwd_open(&path).map(|(cwd, _)| cwd),
            Some(PathBuf::from("/home/someone/work")),
            "the bad line must cost only itself"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    /// A session already banked as a lane is never banked again as a
    /// directory line, even though its transcript's `cwd` sits under a
    /// watched root.
    #[test]
    fn a_session_already_banked_as_a_lane_is_never_banked_as_a_directory_line() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-lane-drop");
        let session = "0198e2c0-4444-4000-8000-00000000d004";
        let home = claude_home_with("lane-drop", session, &transcript_in(&root, &[("", 42)]));

        // Already caught up to the whole transcript, so the settled-lane
        // catch-up this same sweep also runs has nothing left to append —
        // what is under test here is the directory walk leaving it alone,
        // not the catch-up's own idempotence.
        let lane = Entry {
            task: "demo".into(),
            step: "implement".into(),
            session: session.into(),
            turns: 1,
            tokens: Tokens {
                input: 10,
                output: 42,
                ..Tokens::default()
            },
            ..plain_entry()
        };
        append(&repo, &lane).unwrap();

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(
            appended.is_empty(),
            "a lane session must never gain a directory line"
        );

        std::fs::remove_dir_all(&home).ok();
    }

    /// A lane still in its first round has no ledger line yet — the check
    /// above cannot see it — but `lanes.json` already names it, and its
    /// worktree can sit inside a watched root when `watch.dirs` names `~`.
    /// The directory walk must still leave it alone, or `record_usage`
    /// double-banks it at teardown against the snapshot it already took.
    #[test]
    fn sweep_dirs_leaves_a_lane_the_dispatcher_still_owns_alone_even_with_no_ledger_line_yet() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-live-lane");
        let session = "0198e2c0-8080-4000-8000-00000000d008";
        let home = claude_home_with("live-lane", session, &transcript_in(&root, &[("", 42)]));

        std::fs::create_dir_all(repo.home()).unwrap();
        std::fs::write(
            repo.lanes_file(),
            format!(
                "{{\"demo · implement\":{{\"started_at\":0,\"last_progress\":0,\
                 \"output_hash\":0,\"session\":\"{session}\"}}}}"
            ),
        )
        .unwrap();

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(
            appended.is_empty(),
            "a live lane with no ledger line yet must still be left for record_usage"
        );
        assert!(read(&repo).unwrap().is_empty(), "no line was appended");

        std::fs::remove_dir_all(&home).ok();
    }

    /// A sweep with nothing new on disk appends no line at all, and a session
    /// swept twice with turns in between appends only the delta — summing the
    /// session's lines equals the transcript's own total.
    #[test]
    fn a_directory_session_swept_twice_appends_only_the_delta() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-delta");
        let session = "0198e2c0-5555-4000-8000-00000000d005";
        let home = claude_home_with("delta", session, &transcript_in(&root, &[("", 42)]));

        let first =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].tokens.output, 42);

        // Nothing new: a second sweep appends nothing at all.
        let again =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(again.is_empty(), "idempotent with nothing new on disk");

        // Turns landed after the first sweep.
        let path = home
            .join(".claude/projects/-nonsense-escaping-nobody-should-read")
            .join(format!("{session}.jsonl"));
        std::fs::write(&path, transcript_in(&root, &[("", 42), ("", 17)])).unwrap();

        let second =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(second.len(), 1, "only the delta");
        assert_eq!(second[0].tokens.output, 17);

        let total: u64 = read(&repo)
            .unwrap()
            .iter()
            .filter(|e| e.session == session)
            .map(|e| e.tokens.output)
            .sum();
        assert_eq!(total, 59, "sums to the transcript's own total");
        let ledger = read(&repo).unwrap();
        let distinct: HashSet<&str> = ledger.iter().map(|e| e.session.as_str()).collect();
        assert_eq!(distinct.len(), 1, "one distinct session value");

        std::fs::remove_dir_all(&home).ok();
    }

    /// A transcript whose mtime has not moved since its last banked directory
    /// line is not parsed at all.
    #[test]
    fn a_directory_sessions_transcript_untouched_since_its_last_line_is_not_read() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-mtime-gate");
        let session = "0198e2c0-6666-4000-8000-00000000d006";
        let home = claude_home_with("mtime-gate", session, &transcript_in(&root, &[("", 42)]));

        let first =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(first.len(), 1);

        // The clock on disk sits before the line just banked, even though the
        // bytes on disk would total to more if they were re-read.
        let path = home
            .join(".claude/projects/-nonsense-escaping-nobody-should-read")
            .join(format!("{session}.jsonl"));
        std::fs::write(&path, transcript_in(&root, &[("", 42), ("", 999)])).unwrap();
        crate::scratch::set_mtime(
            &path,
            std::time::SystemTime::now() - std::time::Duration::from_secs(120),
        );

        let again =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(again.is_empty(), "the gate must not even parse the file");
        let total: u64 = read(&repo)
            .unwrap()
            .iter()
            .filter(|e| e.session == session)
            .map(|e| e.tokens.output)
            .sum();
        assert_eq!(total, 42, "the un-gated write past the mtime is not seen");

        std::fs::remove_dir_all(&home).ok();
    }

    /// A claude home of `projects` project folders holding `per_project`
    /// transcripts each, and the transcript paths of the first folder, which
    /// is the one that ran in `watched`. Every other folder ran somewhere
    /// spoolway does not watch.
    fn many_directory_sessions(
        name: &str,
        watched: &Path,
        projects: usize,
        per_project: usize,
    ) -> (crate::scratch::ScratchRoot, Vec<PathBuf>) {
        let home = crate::scratch::root(&format!("dir-sweep-{name}"));
        let mut watched_paths = Vec::new();
        for project in 0..projects {
            let folder = home.join(format!(".claude/projects/-work-proj-{project:03}"));
            std::fs::create_dir_all(&folder).unwrap();
            let cwd = match project {
                0 => watched.to_path_buf(),
                _ => PathBuf::from(format!("/nowhere/proj-{project:03}")),
            };
            for n in 0..per_project {
                let path = folder.join(format!("s{project:03}-{n:03}.jsonl"));
                std::fs::write(&path, transcript_in(&cwd, &[("", 42)])).unwrap();
                if project == 0 {
                    watched_paths.push(path);
                }
            }
        }
        (home, watched_paths)
    }

    fn opens_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
        let before = TRANSCRIPT_OPENS.with(|opens| opens.get());
        let out = f();
        (out, TRANSCRIPT_OPENS.with(|opens| opens.get()) - before)
    }

    /// On a store of 5,000 transcripts in 200 project folders, one of them
    /// watched and none banked, a first load with no index opens each
    /// transcript once. A watched one is opened once although it is read for
    /// its directory and then in full.
    #[test]
    fn the_first_load_with_no_index_opens_each_transcript_once() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("index-first");
        let (home, _) = many_directory_sessions("index-first", &root, 200, 25);

        let (appended, opens) = crate::platform::test_home::with_home(&home, || {
            opens_during(|| out_of_lane(|| sweep_appended(&repo)))
        });
        assert_eq!(appended.len(), 25, "the watched transcripts are banked");
        assert_eq!(opens, 5000, "one open for each of the 5,000 transcripts");

        std::fs::remove_dir_all(&home).ok();
    }

    /// On a store of 5,000 transcripts in 200 project folders, one of them
    /// watched, the first load with no index opens each unwatched transcript
    /// once, and the next load with nothing changed opens none. A watched
    /// transcript that grew is read again and its new spend is banked, and one
    /// that moved without new spend is read once and then left alone.
    #[test]
    fn an_unchanged_transcript_is_never_opened_again() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("index-store");
        let (home, watched) = many_directory_sessions("index-store", &root, 200, 25);
        let sweep_here = || {
            crate::platform::test_home::with_home(&home, || {
                opens_during(|| out_of_lane(|| sweep_appended(&repo)))
            })
        };
        let index_file = home.join(".local/state/spoolway/transcript-index");

        // The watched folder is banked once, as a project that has swept before
        // would have it; then the index goes, as it is on a first visit.
        let (banked, _) = sweep_here();
        assert_eq!(banked.len(), 25, "every watched transcript banked");
        assert!(index_file.is_file(), "the sweep wrote the index");
        std::fs::remove_file(&index_file).unwrap();

        let (appended, opens) = sweep_here();
        assert!(appended.is_empty());
        assert_eq!(opens, 4975, "each unwatched transcript opened once");

        let (appended, opens) = sweep_here();
        assert!(appended.is_empty());
        assert_eq!(opens, 0, "nothing changed, so nothing is opened");

        // A transcript that grows is read on the next load, and only it.
        let grown = &watched[0];
        std::fs::write(grown, transcript_in(&root, &[("", 42), ("", 7)])).unwrap();
        let (appended, opens) = sweep_here();
        assert_eq!(appended.len(), 1, "the new spend is banked");
        assert_eq!(opens, 1);
        let (appended, opens) = sweep_here();
        assert!(appended.is_empty());
        assert_eq!(opens, 0);

        // One that moved with no new spend is read once, then left alone.
        let touched = &watched[1];
        crate::scratch::set_mtime(
            touched,
            std::time::SystemTime::now() + std::time::Duration::from_secs(60),
        );
        let (appended, opens) = sweep_here();
        assert!(appended.is_empty());
        assert_eq!(opens, 1);
        let (appended, opens) = sweep_here();
        assert!(appended.is_empty());
        assert_eq!(opens, 0, "a read that found nothing is remembered");

        std::fs::remove_dir_all(&home).ok();
    }

    /// On a store of 5,000 transcripts in 200 project folders, one of them
    /// watched, the first load of the watched sessions' reads opens each of
    /// the 25 once. A new process, which starts with an empty memory cache,
    /// opens none of them, and one that grew since is read again and answers
    /// with its new read from then on.
    #[test]
    fn a_new_process_reads_no_watched_transcript_the_index_holds() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("index-reads");
        let (home, watched) = many_directory_sessions("index-reads", &root, 200, 25);
        let sessions: Vec<String> = watched
            .iter()
            .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
            .collect();
        let load = || {
            crate::platform::test_home::with_home(&home, || {
                let before = session_reads_under(&home);
                let reads = read_sessions(
                    sessions.iter().map(|s| ("claude", s.as_str())),
                    &mut StoreListing::default(),
                );
                (reads, session_reads_under(&home) - before)
            })
        };
        crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));

        let (first, opened) = load();
        assert_eq!(opened, 25, "each watched transcript is read once");
        forget_memory_cached_reads();
        let (second, opened) = load();
        assert_eq!(opened, 0, "a new process reads none the index holds");
        for session in &sessions {
            assert_eq!(second[session].span, first[session].span);
            assert_eq!(second[session].skills, first[session].skills);
        }

        std::fs::write(&watched[0], transcript_in(&root, &[("", 42), ("", 7)])).unwrap();
        forget_memory_cached_reads();
        let (third, opened) = load();
        assert_eq!(opened, 1, "only the changed transcript is read again");
        forget_memory_cached_reads();
        let (fourth, opened) = load();
        assert_eq!(opened, 0, "its new read replaced the stored one");
        assert_eq!(fourth[&sessions[0]].skills, third[&sessions[0]].skills);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A corrupt index reads as empty, so eval banks and shows what it does
    /// with none, and the sweep writes a good one back.
    #[test]
    fn a_corrupt_index_changes_nothing_but_the_work() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("index-corrupt");
        let session = "0198e2c0-7777-4000-8000-00000000d007";
        let home = claude_home_with("index-corrupt", session, &transcript_in(&root, &[("", 42)]));
        let index_file = home.join(".local/state/spoolway/transcript-index");
        std::fs::create_dir_all(index_file.parent().unwrap()).unwrap();
        std::fs::write(&index_file, "{ not json").unwrap();

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(appended.len(), 1, "banked as it is with no index");
        assert_eq!(appended[0].tokens.output, 42);
        let text = std::fs::read_to_string(&index_file).unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(&text).is_ok());

        std::fs::remove_dir_all(&home).ok();
    }

    /// A watched transcript with no assistant turn has nothing to bank. It is
    /// opened on the load that finds it and then left alone, as any other
    /// unchanged transcript is.
    #[test]
    fn a_watched_transcript_with_no_turns_is_not_opened_again() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("index-no-turns");
        let session = "0198e2c0-8888-4000-8000-00000000d008";
        let prompt_only = format!(
            "{}\n",
            serde_json::json!({"type": "user", "cwd": root.to_string_lossy(),
                "message": {"role": "user", "content": "hello"}})
        );
        let home = claude_home_with("index-no-turns", session, &prompt_only);
        let sweep_here = || {
            crate::platform::test_home::with_home(&home, || {
                opens_during(|| out_of_lane(|| sweep_appended(&repo)))
            })
        };

        let (appended, opens) = sweep_here();
        assert!(appended.is_empty(), "no turns, nothing to bank");
        assert_eq!(opens, 1);
        let (appended, opens) = sweep_here();
        assert!(appended.is_empty());
        assert_eq!(opens, 0, "a file that gave nothing is remembered");

        std::fs::remove_dir_all(&home).ok();
    }

    /// A ledger deleted and set up again at the same path banks what the old
    /// one had, even though the index remembers the transcript as banked.
    #[test]
    fn a_recreated_ledger_banks_what_the_index_remembers_as_settled() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("index-new-ledger");
        let session = "0198e2c0-8888-4000-8000-00000000d009";
        let home = claude_home_with(
            "index-new-ledger",
            session,
            &transcript_in(&root, &[("", 42)]),
        );
        let sweep_here = || {
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)))
        };

        assert_eq!(sweep_here().len(), 1, "banked the first time");
        assert!(sweep_here().is_empty(), "and settled");

        std::fs::remove_file(ledger_path(&repo)).unwrap();
        let again = sweep_here();
        assert_eq!(again.len(), 1, "the new ledger is given the spend again");
        assert_eq!(again[0].tokens.output, 42);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A session in a task's worktree that no lane has banked a line for yet
    /// is not opened on each load, and is banked once a lane line lands even
    /// though the transcript has not changed since.
    #[test]
    fn a_session_waiting_for_its_tasks_first_line_is_banked_when_it_lands() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("index-waiting");
        let worktree = root.join("nonexistent-task-worktree");
        write_task(&repo.queue_dir(), "wt-task", "review", &worktree);
        let session = "0198e2c0-8888-4000-8000-00000000d00a";
        let lines = hand_session_record(&worktree, "2026-08-04T07:00:00.000Z", 42);
        let home = claude_home_with("index-waiting", session, &lines);
        let sweep_here = || {
            crate::platform::test_home::with_home(&home, || {
                opens_during(|| out_of_lane(|| sweep_appended(&repo)))
            })
        };

        let (appended, opens) = sweep_here();
        assert!(appended.is_empty(), "no lane line to carry it yet");
        assert_eq!(opens, 1);
        let (appended, opens) = sweep_here();
        assert!(appended.is_empty());
        assert_eq!(opens, 0, "waiting costs no read");

        let lane = Entry {
            ts: "2026-08-04T06:00:00+00:00".into(),
            task: "wt-task".into(),
            step: "implement".into(),
            pipeline: "default".into(),
            agent: "claude".into(),
            kind: "claude".into(),
            session: "sL".into(),
            run: Some("r1".into()),
            ..plain_entry()
        };
        append(&repo, &lane).unwrap();
        let (appended, _) = sweep_here();
        assert_eq!(appended.len(), 1, "banked once its task has a line");
        assert_eq!(appended[0].tokens.output, 42);

        std::fs::remove_dir_all(&home).ok();
    }

    /// A task whose only lane line carries no session, as an older release
    /// wrote them, still gives a session in its worktree a step to be banked
    /// on.
    #[test]
    fn a_session_less_lane_line_still_lets_its_tasks_worktree_session_bank() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("index-anonymous-lane");
        let worktree = root.join("nonexistent-task-worktree");
        write_task(&repo.queue_dir(), "wt-task", "review", &worktree);
        let lane = Entry {
            ts: "2026-08-04T06:00:00+00:00".into(),
            task: "wt-task".into(),
            step: "implement".into(),
            pipeline: "default".into(),
            agent: "claude".into(),
            kind: "claude".into(),
            session: String::new(),
            ..plain_entry()
        };
        append(&repo, &lane).unwrap();
        let session = "0198e2c0-8888-4000-8000-00000000d00c";
        let lines = hand_session_record(&worktree, "2026-08-04T07:00:00.000Z", 42);
        let home = claude_home_with("index-anonymous-lane", session, &lines);

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(appended.len(), 1, "banked on the task's step");
        assert_eq!(appended[0].task, "wt-task");
        assert_eq!(appended[0].tokens.output, 42);

        std::fs::remove_dir_all(&home).ok();
    }

    /// [`Entry::is_lane`] over both non-lane populations: the historical
    /// interactive line, told apart by its fixed agent name, and a directory
    /// line, told apart by `dir`.
    #[test]
    fn is_lane_tells_a_directory_line_from_a_lane_too() {
        let dir_line = Entry {
            dir: Some("/home/someone/notes".into()),
            ..plain_entry()
        };
        assert!(!dir_line.is_lane());

        let lane = Entry {
            task: "login".into(),
            ..plain_entry()
        };
        assert!(lane.is_lane());
    }

    /// A command step's run is neither a lane nor a session: its line leaves
    /// `kind`, `model`, `session` and `tokens` out, reads back with them
    /// empty, and `is_lane` is false for it so no lane count takes it in.
    #[test]
    fn a_command_line_reads_back_without_a_session_and_is_not_a_lane() {
        let line = r#"{"ts":"2026-08-01T12:00:00+00:00","task":"t","step":"test","pipeline":"default","command":{"id":"t · test@1","ended":"exited","exit":1},"outcome":"fail","blocked":true}"#;
        let entry: Entry = serde_json::from_str(line).unwrap();
        assert!(entry.session.is_empty() && entry.kind.is_empty() && entry.tokens.is_zero());
        assert_eq!(entry.command.as_ref().unwrap().exit, Some(1));
        assert!(!entry.is_lane());
        let back = serde_json::to_string(&entry).unwrap();
        assert!(back.contains(r#""ended":"exited""#), "{back}");
    }

    /// The same run read on every pass banks one line, and a second run of
    /// the same step banks its own.
    #[test]
    fn bank_command_run_skips_a_run_the_ledger_already_holds() {
        let (repo, _, _root_guard) = fixture("bank-command-run");
        let line = |id: &str| Entry {
            session: String::new(),
            command: Some(CommandRun {
                id: id.into(),
                ended: CommandEnd::Exited,
                exit: Some(0),
            }),
            ..minimal_entry("t")
        };

        assert!(bank_command_run(&repo, &line("t · test@1")));
        assert!(!bank_command_run(&repo, &line("t · test@1")));
        assert!(bank_command_run(&repo, &line("t · test@2")));
        assert!(
            !bank_command_run(&repo, &minimal_entry("t")),
            "a lane line is not a command run"
        );
        assert_eq!(read(&repo).unwrap().len(), 2);
    }

    /// pi shards by [`FileShape::AfterUnderscore`], not [`FileShape::Exact`]
    /// — the session id has to be read back out of a filename that also
    /// carries a timestamp prefix, which is exactly what
    /// [`dir_candidates`]'s `rsplit_once('_')` is for.
    #[test]
    fn a_pi_transcript_under_a_watched_root_is_banked_too() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-pi-match");
        let session = "0198e2c0-7777-4000-8000-00000000d007";
        let scratch_root = crate::scratch::root(&format!("dir-sweep-pi-{session}"));
        let dir = scratch_root.join(".pi/agent/sessions/nonsense-escaping");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("2026-08-04T06-14-15-743Z_{session}.jsonl")),
            format!(
                "{}\n{}\n",
                serde_json::json!({"type": "session", "id": "s", "cwd": root.to_string_lossy()}),
                serde_json::json!({
                    "type": "message",
                    "id": "m1",
                    "cwd": root.to_string_lossy(),
                    "message": {
                        "role": "assistant",
                        "model": "Qwen3.6-35B-A3B",
                        "usage": {"input": 5, "output": 9, "cacheRead": 0, "cacheWrite": 0, "cost": {"total": 0.0}},
                    },
                })
            ),
        )
        .unwrap();

        let appended = crate::platform::test_home::with_home(&scratch_root, || {
            out_of_lane(|| sweep_appended(&repo))
        });
        assert_eq!(appended.len(), 1);
        assert_eq!(appended[0].session, session, "the id after the underscore");
        assert_eq!(appended[0].tokens.output, 9);
        assert_eq!(
            appended[0].dir.as_deref(),
            Some(root.to_string_lossy().as_ref())
        );

        std::fs::remove_dir_all(&scratch_root).ok();
    }

    /// A minimal task file, written straight as YAML so the test only says
    /// what it cares about — everything else falls to `Frontmatter`'s own
    /// `#[serde(default)]` — the same shortcut `Task::parse` itself takes.
    fn write_task(dir: &Path, id: &str, stage: &str, worktree_path: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(format!("{id}.md")),
            format!(
                "---\nid: {id}\nstage: {stage}\nworktree_path: \"{}\"\n---\n## Goal\ndemo\n",
                worktree_path.display()
            ),
        )
        .unwrap();
    }

    /// One transcript record with a real `timestamp`, the field
    /// `session_span_at` reads and `transcript_in`'s bare records leave out.
    fn hand_session_record(cwd: &Path, at: &str, output: u64) -> String {
        format!(
            "{}\n",
            serde_json::json!({
                "type": "assistant",
                "timestamp": at,
                "cwd": cwd.to_string_lossy(),
                "message": {
                    "model": "claude-opus-5",
                    "usage": {"input_tokens": 10, "output_tokens": output},
                },
            })
        )
    }

    /// A hand session opened in a task's own worktree is banked onto that
    /// task's current step and run — not as a directory line, and never
    /// under a row of its own — and the whole thing still finds the session
    /// once the worktree directory backing it is gone, since nothing here
    /// ever checks that it still exists on disk.
    ///
    /// The task's only banked lane line is still on `implement`, but the
    /// task file itself has since moved to `review` — mid-step, with nothing
    /// reported for it yet — so a session starting after that line proves
    /// [`task_step_at`]'s fallback: it reads the step from the task's own
    /// current file rather than from that stale line.
    #[test]
    fn a_hand_session_in_a_tasks_worktree_is_banked_onto_that_tasks_step() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-task-worktree");
        let worktree = root.join("nonexistent-task-worktree");

        write_task(&repo.queue_dir(), "wt-task", "review", &worktree);

        let lane = Entry {
            ts: "2026-08-04T06:00:00+00:00".into(),
            task: "wt-task".into(),
            step: "implement".into(),
            pipeline: "default".into(),
            agent: "claude".into(),
            kind: "claude".into(),
            session: "sL".into(),
            run: Some("r1".into()),
            ..plain_entry()
        };
        append(&repo, &lane).unwrap();

        let session = "0198e2c0-9999-4000-8000-00000000d00b";
        let lines = hand_session_record(&worktree, "2026-08-04T07:00:00.000Z", 42);
        let home = claude_home_with("task-worktree", session, &lines);

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(appended.len(), 1, "one banked line for the hand session");
        let banked = &appended[0];
        assert_eq!(banked.task, "wt-task");
        assert_eq!(
            banked.step, "review",
            "the task's current stage, not the stale implement line"
        );
        assert_eq!(banked.run.as_deref(), Some("r1"));
        assert_eq!(banked.session, session);
        assert_eq!(banked.tokens.output, 42);
        assert!(banked.outcome.is_none(), "no verdict is guessed");
        assert!(banked.dir.is_none(), "never a directory line");
        assert!(
            banked.is_lane(),
            "joins the lanes table, not the directory one"
        );
        assert!(banked.hand, "told apart from the lane's own line");

        // Swept again: already carries a lane line, so it is never banked a
        // second time, as a lane line or as a directory line.
        let again =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(again.is_empty(), "idempotent across repeated sweeps");
        let count = read(&repo)
            .unwrap()
            .into_iter()
            .filter(|e| e.session == session)
            .count();
        assert_eq!(count, 1, "banked once, even across sweeps");

        std::fs::remove_dir_all(&home).ok();
    }

    /// A hand session started between two of a task's own lane lines is
    /// banked on the step that reported *after* it started, not the one
    /// that had already finished: a lane line is stamped when its step ends,
    /// so `implement` reporting at `T1` and `review` reporting at `T2`
    /// means a session opened at `T1 + 5m` ran while `review` was live, and
    /// belongs on `review`.
    #[test]
    fn a_hand_session_started_between_two_lane_lines_is_banked_on_the_later_step() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-task-worktree-mid-step");
        let worktree = root.join("nonexistent-task-worktree");

        write_task(&repo.queue_dir(), "wt-task2", "review", &worktree);

        append(
            &repo,
            &Entry {
                ts: "2026-08-04T06:00:00+00:00".into(),
                task: "wt-task2".into(),
                step: "implement".into(),
                pipeline: "default".into(),
                agent: "claude".into(),
                kind: "claude".into(),
                session: "sImplement".into(),
                run: Some("r2".into()),
                ..plain_entry()
            },
        )
        .unwrap();
        append(
            &repo,
            &Entry {
                ts: "2026-08-04T08:00:00+00:00".into(),
                task: "wt-task2".into(),
                step: "review".into(),
                pipeline: "default".into(),
                agent: "claude".into(),
                kind: "claude".into(),
                session: "sReview".into(),
                run: Some("r2".into()),
                ..plain_entry()
            },
        )
        .unwrap();

        // Opened at 06:05, five minutes after `implement` reported and
        // nearly two hours before `review` does.
        let session = "0198e2c0-9999-4000-8000-00000000d00c";
        let lines = hand_session_record(&worktree, "2026-08-04T06:05:00.000Z", 7);
        let home = claude_home_with("task-worktree-mid-step", session, &lines);

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(appended.len(), 1, "one banked line for the hand session");
        let banked = &appended[0];
        assert_eq!(banked.task, "wt-task2");
        assert_eq!(
            banked.step, "review",
            "review was live at 06:05, even though it had not reported yet"
        );
        assert_eq!(banked.run.as_deref(), Some("r2"));

        std::fs::remove_dir_all(&home).ok();
    }

    /// A lane held on `paused` banks its line when it is held, so a session
    /// a person opens during the pause has no lane line after it until the
    /// task is resumed. It is banked on the step the task was held from —
    /// `paused_at` — not on `paused`, which is no step and would otherwise
    /// open a row of its own under `--by step`.
    #[test]
    fn a_hand_session_opened_while_the_task_is_paused_is_banked_on_the_step_it_was_held_from() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-task-worktree-paused");
        let worktree = root.join("nonexistent-task-worktree");

        std::fs::create_dir_all(repo.queue_dir()).unwrap();
        std::fs::write(
            repo.queue_dir().join("wt-paused.md"),
            format!(
                "---\nid: wt-paused\nstage: paused\npaused_at: review\nworktree_path: \"{}\"\n---\n## Goal\ndemo\n",
                worktree.display()
            ),
        )
        .unwrap();

        for (ts, step, session) in [
            ("2026-08-04T06:00:00+00:00", "implement", "sImplement"),
            ("2026-08-04T08:00:00+00:00", "review", "sReview"),
        ] {
            append(
                &repo,
                &Entry {
                    ts: ts.into(),
                    task: "wt-paused".into(),
                    step: step.into(),
                    pipeline: "default".into(),
                    agent: "claude".into(),
                    kind: "claude".into(),
                    session: session.into(),
                    run: Some("r4".into()),
                    ..plain_entry()
                },
            )
            .unwrap();
        }

        // Opened at 08:30, half an hour into the pause review's line marks.
        let session = "0198e2c0-9999-4000-8000-00000000d00e";
        let lines = hand_session_record(&worktree, "2026-08-04T08:30:00.000Z", 11);
        let home = claude_home_with("task-worktree-paused", session, &lines);

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(appended.len(), 1, "one banked line for the hand session");
        assert_eq!(appended[0].step, "review", "the step it was held from");
        assert_eq!(appended[0].run.as_deref(), Some("r4"));

        std::fs::remove_dir_all(&home).ok();
    }

    /// A subagent a hand session starts after that session's first sweep
    /// is banked beside it on the next one — same task, step and run, and
    /// marked a hand line too — rather than left out as if its parent were
    /// a dispatched lane. Swept once more, nothing is banked twice.
    #[test]
    fn a_hand_sessions_later_subagent_is_banked_on_its_parents_step() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-hand-subagent-later");
        let worktree = root.join("nonexistent-task-worktree");

        write_task(&repo.queue_dir(), "wt-task5", "implement", &worktree);
        append(
            &repo,
            &Entry {
                ts: "2026-08-04T06:00:00+00:00".into(),
                task: "wt-task5".into(),
                step: "implement".into(),
                pipeline: "default".into(),
                agent: "claude".into(),
                kind: "claude".into(),
                session: "sLane".into(),
                run: Some("r5".into()),
                ..plain_entry()
            },
        )
        .unwrap();

        let parent = "0198e2c0-9999-4000-8000-00000000d00f";
        let home = claude_home_with(
            "hand-subagent-later",
            parent,
            &hand_session_record(&worktree, "2026-08-04T05:00:00.000Z", 3),
        );
        let first =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(first.len(), 1, "the hand session alone");
        assert!(first[0].hand);

        let subagent = "agent-later1";
        let dir = home
            .join(".claude/projects/-nonsense-escaping-nobody-should-read")
            .join(parent)
            .join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{subagent}.jsonl")),
            hand_session_record(&worktree, "2026-08-04T09:00:00.000Z", 21),
        )
        .unwrap();

        let second =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(second.len(), 1, "the subagent, and nothing else");
        let banked = &second[0];
        assert_eq!(banked.session, subagent);
        assert_eq!(banked.task, "wt-task5");
        assert_eq!(banked.step, first[0].step, "the parent's own step");
        assert_eq!(banked.run.as_deref(), Some("r5"));
        assert_eq!(banked.tokens.output, 21);
        assert!(banked.hand && banked.is_lane() && banked.outcome.is_none());

        let third =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(third.is_empty(), "idempotent across repeated sweeps");

        std::fs::remove_dir_all(&home).ok();
    }

    /// A subagent already on disk when its hand parent is first found is
    /// swept after that parent, whatever order the walk found them in, so
    /// it lands on the parent's step in the very same sweep.
    #[test]
    fn a_hand_sessions_subagent_found_with_it_is_banked_on_its_parents_step() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-hand-subagent-same");
        let worktree = root.join("nonexistent-task-worktree");

        write_task(&repo.queue_dir(), "wt-task6", "review", &worktree);
        append(
            &repo,
            &Entry {
                ts: "2026-08-04T06:00:00+00:00".into(),
                task: "wt-task6".into(),
                step: "implement".into(),
                pipeline: "default".into(),
                agent: "claude".into(),
                kind: "claude".into(),
                session: "sLane6".into(),
                run: Some("r6".into()),
                ..plain_entry()
            },
        )
        .unwrap();

        // The parent started before implement's line, so it is on
        // implement; the subagent's own start, after it, would read review
        // if it were classified by itself.
        let parent = "0198e2c0-9999-4000-8000-00000000d010";
        let home = claude_home_with(
            "hand-subagent-same",
            parent,
            &hand_session_record(&worktree, "2026-08-04T05:00:00.000Z", 3),
        );
        let dir = home
            .join(".claude/projects/-nonsense-escaping-nobody-should-read")
            .join(parent)
            .join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("agent-same1.jsonl"),
            hand_session_record(&worktree, "2026-08-04T07:00:00.000Z", 8),
        )
        .unwrap();

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(appended.len(), 2, "the parent and its subagent");
        assert!(appended.iter().all(|e| e.step == "implement" && e.hand));

        std::fs::remove_dir_all(&home).ok();
    }

    /// A worktree with no task behind it — the kind `git worktree list`
    /// still names even though nothing here ever dispatched into it — banks
    /// its sessions onto the project root's own directory row, not a row of
    /// its own.
    #[test]
    fn a_hand_session_in_a_worktree_with_no_task_is_banked_on_the_project_root() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-non-task-worktree");

        crate::scratch::git_init(&root, &[]);
        std::fs::write(root.join("README.md"), "demo").unwrap();
        crate::repo::run(&root, "git", &["add", "."]).unwrap();
        crate::repo::run(&root, "git", &["commit", "-q", "-m", "init"]).unwrap();
        let extra = root.with_file_name(format!(
            "{}-extra-worktree",
            root.file_name().unwrap().to_string_lossy()
        ));
        std::fs::remove_dir_all(&extra).ok();
        crate::repo::run(
            &root,
            "git",
            &[
                "worktree",
                "add",
                "-b",
                "extra-wt",
                &extra.display().to_string(),
            ],
        )
        .unwrap();

        let session = "0198e2c0-aaaa-4000-8000-00000000d00a";
        let home = claude_home_with(
            "non-task-worktree",
            session,
            &transcript_in(&extra, &[("", 17)]),
        );

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(appended.len(), 1, "one directory line");
        assert_eq!(appended[0].session, session);
        assert_eq!(
            appended[0].dir.as_deref(),
            Some(root.to_string_lossy().as_ref()),
            "grouped onto the project root's own row, not the worktree's"
        );
        assert!(!appended[0].is_lane(), "a directory line, not a lane");
        assert_eq!(appended[0].task, "");

        // Swept again: already carries a directory line for this session, so
        // it is diffed rather than banked a second time.
        let again =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(again.is_empty(), "idempotent across repeated sweeps");
        let count = read(&repo)
            .unwrap()
            .into_iter()
            .filter(|e| e.session == session)
            .count();
        assert_eq!(count, 1, "banked once, even across sweeps");

        std::fs::remove_dir_all(&home).ok();
        std::fs::remove_dir_all(&extra).ok();
    }

    /// A directory under the worktree root that no task's own recorded or
    /// recomputed path names — a deleted task, or one cut under a naming
    /// scheme neither covers — is still found, even once it is gone: the
    /// match is a string prefix test against the transcript's own `cwd`,
    /// never a check that the directory still exists.
    #[test]
    fn an_orphaned_directory_under_the_worktree_root_is_banked_on_the_project_root() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-worktree-root-orphan");

        let home = crate::scratch::root("dir-sweep-wt-root-orphan");
        std::fs::create_dir_all(&home).unwrap();
        let wt_root = repo.worktree_root();
        // No task recorded this directory — it stands for one already
        // deleted, or cut before this project used the current naming.
        let orphan = wt_root.join("gone-task-worktree");

        let session = "0198e2c0-bbbb-4000-8000-00000000d00d";
        let dir = home.join(".claude/projects/-nonsense-escaping-nobody-should-read");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{session}.jsonl")),
            transcript_in(&orphan, &[("", 5)]),
        )
        .unwrap();

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert_eq!(appended.len(), 1, "one directory line");
        assert_eq!(appended[0].session, session);
        assert_eq!(
            appended[0].dir.as_deref(),
            Some(root.to_string_lossy().as_ref()),
            "grouped onto the project root's own row"
        );
        assert!(!appended[0].is_lane());

        std::fs::remove_dir_all(&home).ok();
    }

    /// The directory sweep hands the project's `[models]` to the reader: a hand
    /// session in the project root is banked as a directory line whose second
    /// turn is priced at the tier.
    #[test]
    fn the_directory_sweep_prices_each_turn_at_its_own_tier() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (mut repo, root, _root_guard) = dir_fixture("dir-sweep-tiered");
        repo.config.models = tiered_prices();
        let session = "0198e2c0-bbbb-4000-8000-00000000f001";
        let home = claude_home_with("dir-sweep-tiered", session, &tiered_transcript_in(&root));

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));

        assert_eq!(appended.len(), 1, "one directory line");
        assert!(!appended[0].is_lane());
        let cost = appended[0].cost_usd.expect("a priced session has a cost");
        assert!((cost - tiered_cost()).abs() < 1e-12, "{cost}");
        assert_eq!(appended[0].tier_tokens, tiered_split());

        std::fs::remove_dir_all(&home).ok();
    }

    /// The worktree sweep hands it over too: a hand session in a task's
    /// worktree is banked on that task, its second turn priced at the tier.
    #[test]
    fn the_worktree_sweep_prices_each_turn_at_its_own_tier() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (mut repo, root, _root_guard) = dir_fixture("wt-sweep-tiered");
        repo.config.models = tiered_prices();
        let worktree = root.join("nonexistent-task-worktree");
        write_task(&repo.queue_dir(), "wt-tiered", "review", &worktree);
        append(
            &repo,
            &Entry {
                ts: "2026-08-04T06:00:00+00:00".into(),
                task: "wt-tiered".into(),
                step: "implement".into(),
                pipeline: "default".into(),
                agent: "claude".into(),
                kind: "claude".into(),
                session: "sL".into(),
                run: Some("r1".into()),
                ..plain_entry()
            },
        )
        .unwrap();
        let session = "0198e2c0-bbbb-4000-8000-00000000f002";
        let home = claude_home_with("wt-sweep-tiered", session, &tiered_transcript_in(&worktree));

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));

        assert_eq!(appended.len(), 1, "one banked line for the hand session");
        assert_eq!(appended[0].task, "wt-tiered");
        let cost = appended[0].cost_usd.expect("a priced session has a cost");
        assert!((cost - tiered_cost()).abs() < 1e-12, "{cost}");
        assert_eq!(appended[0].tier_tokens, tiered_split());

        std::fs::remove_dir_all(&home).ok();
    }

    /// A lane's own subagent transcript sits under that lane's own worktree,
    /// exactly the way a hand session's transcript does — but its parent
    /// session is a lane, so it must never be banked as a hand session of
    /// its own, on a step nobody chose for it.
    #[test]
    fn a_lane_sessions_own_subagent_is_never_banked_as_a_hand_session() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, root, _root_guard) = dir_fixture("dir-lane-subagent");
        let worktree = root.join("lane-worktree");

        write_task(&repo.queue_dir(), "wt-task3", "implement", &worktree);

        let lane_session = "sParent";
        append(
            &repo,
            &Entry {
                ts: "2026-08-04T06:00:00+00:00".into(),
                task: "wt-task3".into(),
                step: "implement".into(),
                pipeline: "default".into(),
                agent: "claude".into(),
                kind: "claude".into(),
                session: lane_session.into(),
                run: Some("r3".into()),
                ..plain_entry()
            },
        )
        .unwrap();

        let subagent_id = "agent-abc123";
        let lines = hand_session_record(&worktree, "2026-08-04T07:00:00.000Z", 99);
        let home = crate::scratch::root("dir-sweep-lane-subagent");
        let dir = home
            .join(".claude/projects/-nonsense-escaping-nobody-should-read")
            .join(lane_session)
            .join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{subagent_id}.jsonl")), &lines).unwrap();

        let appended =
            crate::platform::test_home::with_home(&home, || out_of_lane(|| sweep_appended(&repo)));
        assert!(
            appended.is_empty(),
            "a lane's own subagent is never banked as a hand session"
        );
        let count = read(&repo)
            .unwrap()
            .into_iter()
            .filter(|e| e.session == subagent_id)
            .count();
        assert_eq!(count, 0, "no line of its own, on either table");

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    #[allow(clippy::items_after_test_module)]
    fn every_ambient_session_is_read_from_the_environment() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let vars = ["CLAUDE_CODE_SESSION_ID", "CODEX_THREAD_ID"];
        let previous = vars.map(|var| (var, std::env::var_os(var)));
        for var in vars {
            crate::platform::remove_test_env(var);
        }

        crate::platform::set_test_env("CLAUDE_CODE_SESSION_ID", "abc-123");
        assert_eq!(ambient_sessions(), vec![("claude", "abc-123".to_string())]);

        // A codex session started from inside a claude one: codex inherits the
        // outer variable and exports its own over the top, so both are really
        // in the environment and both sessions are really spending. Read off a
        // real nested run — an `env` dump from inside such a session carried
        // `CLAUDE_CODE_SESSION_ID` *and* `CODEX_THREAD_ID`. Returning only the
        // first would leave the inner session — the one doing the work —
        // permanently unenrolled.
        crate::platform::set_test_env("CODEX_THREAD_ID", "019ffa86-b076");
        assert_eq!(
            ambient_sessions(),
            vec![
                ("claude", "abc-123".to_string()),
                ("codex", "019ffa86-b076".to_string())
            ]
        );

        // Exported but empty is no session, not a session with an empty name.
        crate::platform::set_test_env("CLAUDE_CODE_SESSION_ID", "");
        assert_eq!(
            ambient_sessions(),
            vec![("codex", "019ffa86-b076".to_string())]
        );

        for var in vars {
            crate::platform::remove_test_env(var);
        }
        assert!(ambient_sessions().is_empty());

        for (var, value) in previous {
            if let Some(value) = value {
                crate::platform::set_test_env(var, value);
            }
        }
    }

    #[test]
    fn a_minted_session_id_is_a_v4_uuid() {
        let id = new_session_id();
        assert_eq!(id.len(), 36);
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
        assert!(id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
        assert_eq!(&id[14..15], "4", "version nibble: {id}");
        assert!(
            matches!(&id[19..20], "8" | "9" | "a" | "b"),
            "variant: {id}"
        );
        assert_ne!(new_session_id(), new_session_id());
    }

    /// Every command banks to the ledger once, and every lane banks again on
    /// top of that once per step — `main.rs:180` and `src/dispatch.rs:1651`
    /// — so several processes appending at once is routine. Real OS threads
    /// exercise the same `open(O_APPEND)` + write syscalls two processes
    /// racing the same ledger would; the atomicity a single `write_all` gets
    /// from append mode is the kernel's, not anything specific to being a
    /// separate process. Before this task's fix, `writeln!` split the line
    /// and its newline into two writes that a second appender could land
    /// between, so every line below has to come back out whole.
    #[test]
    fn two_writers_racing_append_leave_every_line_parseable() {
        let (repo, _, _root_guard) = fixture("append-race");
        let repo = std::sync::Arc::new(repo);

        let writers = 16;
        let handles: Vec<_> = (0..writers)
            .map(|i| {
                let repo = repo.clone();
                std::thread::spawn(move || {
                    let entry = Entry {
                        session: format!("writer-{i}"),
                        ..plain_entry()
                    };
                    append(&repo, &entry).unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }

        let raw = std::fs::read_to_string(ledger_path(&repo)).unwrap();
        let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), writers, "a torn write drops or fuses a line");
        for line in &lines {
            serde_json::from_str::<Entry>(line)
                .unwrap_or_else(|e| panic!("line failed to parse: {e}: {line}"));
        }
        let sessions: HashSet<String> = read(&repo)
            .unwrap()
            .into_iter()
            .map(|e| e.session)
            .collect();
        assert_eq!(sessions.len(), writers, "every writer's line must survive");
    }

    /// A typed slash command's own user line, with the `uuid` its load line
    /// links back to.
    fn typed_command(uuid: &str, name: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "user",
            "uuid": uuid,
            "timestamp": "2026-08-04T06:14:15.000Z",
            "message": {"role": "user", "content":
                format!("<command-message>{name}</command-message>\n<command-name>{name}</command-name>\n<command-args></command-args>")},
        })
    }

    /// An assistant line calling the Skill tool for `skill`, its `tool_use`
    /// block carrying the `id` a load line links back to.
    fn skill_call(id: &str, skill: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-08-04T06:14:20.000Z",
            "message": {
                "model": "claude-opus-5",
                "usage": {"input_tokens": 2, "output_tokens": 10},
                "content": [{"type": "tool_use", "id": id, "name": "Skill", "input": {"skill": skill}}]
            }
        })
    }

    /// The hidden line Claude Code writes when a skill's text loads, in the
    /// shape it writes it: `isMeta`, the text in one `text` block, and linked
    /// to its claim by `parentUuid` for a typed command or `sourceToolUseID`
    /// for a Skill call.
    fn load_line(link: SkillLink, text: &str) -> serde_json::Value {
        let mut line = serde_json::json!({
            "type": "user",
            "isMeta": true,
            "uuid": format!("load-{text:.8}"),
            "timestamp": "2026-08-04T06:14:21.000Z",
            "message": {"role": "user", "content": [{"type": "text", "text": text}]},
        });
        match link {
            SkillLink::Parent(uuid) => line["parentUuid"] = uuid.into(),
            SkillLink::ToolUse(id) => {
                line["parentUuid"] = "some-other-line".into();
                line["sourceToolUseID"] = id.into();
            }
        }
        line
    }

    /// What a [`load_line`] links back to.
    enum SkillLink<'a> {
        Parent(&'a str),
        ToolUse(&'a str),
    }

    /// The loaded text of a skill read from `dir`'s own folder.
    fn from_folder(dir: &str) -> String {
        format!("Base directory for this skill: {dir}\n\n# a skill\n\nDo the thing.")
    }

    /// One JSON value per line, the way a transcript holds them.
    fn jsonl(lines: &[serde_json::Value]) -> String {
        lines.iter().map(|v| format!("{v}\n")).collect()
    }

    /// `skill_markers` over `lines`, written as one claude session's
    /// transcript under a scratch home named `name`.
    fn markers_of(name: &str, lines: &[serde_json::Value]) -> BTreeSet<String> {
        let session = "0198e2c0-8888-4000-8000-00000000d0ff";
        let home = claude_home_with(name, session, &jsonl(lines));
        let markers =
            crate::platform::test_home::with_home(&home, || skill_markers("claude", session));
        std::fs::remove_dir_all(&home).ok();
        markers
    }

    /// Every typed command whose skill loaded from a folder comes back,
    /// deduplicated and stripped of its surrounding `<command-args>` — what
    /// `spoolway eval`'s own `skill` filter cycles over.
    #[test]
    fn skill_markers_reads_every_command_name_a_transcript_holds() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let markers = markers_of(
            "skills",
            &[
                typed_command("u-plan", "/spoolway-plan"),
                load_line(
                    SkillLink::Parent("u-plan"),
                    &from_folder("/w/spoolway/.claude/skills/spoolway-plan"),
                ),
                serde_json::json!({"type":"assistant","timestamp":"2026-08-04T06:14:20.000Z","message":{"model":"claude-opus-5","usage":{"input_tokens":2,"output_tokens":10}}}),
                typed_command("u-tasks", "/spoolway-tasks"),
                load_line(
                    SkillLink::Parent("u-tasks"),
                    &from_folder("/w/spoolway/.claude/skills/spoolway-tasks"),
                ),
                typed_command("u-plan-again", "/spoolway-plan"),
                load_line(
                    SkillLink::Parent("u-plan-again"),
                    &from_folder("/w/spoolway/.claude/skills/spoolway-plan"),
                ),
            ],
        );
        assert_eq!(
            markers,
            BTreeSet::from(["/spoolway-plan".to_string(), "/spoolway-tasks".to_string()])
        );
    }

    /// A skill named mid-sentence runs through the Skill tool rather than a
    /// slash command, and writes an assistant `tool_use` block
    /// (`name: "Skill"`, `input.skill: "spoolway-plan"`, no leading slash)
    /// instead of a `<command-name>` marker. `skill_markers` must count that
    /// the same as a typed `/spoolway-plan` once its load line, linked by
    /// `sourceToolUseID`, shows the skill's text loading from a folder.
    #[test]
    fn skill_markers_reads_a_skill_named_mid_sentence_through_the_skill_tool() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let markers = markers_of(
            "skill-tool",
            &[
                skill_call("toolu_1", "spoolway-plan"),
                serde_json::json!({
                    "type":"user",
                    "timestamp":"2026-08-04T06:14:21.000Z",
                    "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"Launching skill: spoolway-plan"}]},
                    "sourceToolUseID":"toolu_1"
                }),
                load_line(
                    SkillLink::ToolUse("toolu_1"),
                    &from_folder("/home/someone/.claude/skills/spoolway-plan"),
                ),
            ],
        );
        assert_eq!(
            markers,
            BTreeSet::from(["spoolway-plan".to_string()]),
            "a skill run through the Skill tool must be read the same as a typed slash command"
        );
    }

    /// A `<command-name>` tag counts only when it is in a user line's own
    /// text, whether that content is a plain string or a list of `text`
    /// blocks. The same tag inside a `tool_result` block (source code a tool
    /// returned) or inside an assistant message was only read by the
    /// session, never run, and must not come back as a skill — even when a
    /// load line links to the line that quotes it.
    #[test]
    fn skill_markers_counts_only_a_command_name_in_a_user_lines_own_text() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let tag = |name: &str| format!("<command-name>{name}</command-name>");
        let loaded = |uuid: &str| {
            load_line(
                SkillLink::Parent(uuid),
                &from_folder(&format!("/w/.claude/skills/{uuid}")),
            )
        };
        let markers = markers_of(
            "skills-user-text-only",
            &[
                serde_json::json!({"type":"user","uuid":"u1","timestamp":"2026-08-04T06:14:15.000Z","message":{"role":"user","content":tag("/typed-as-string")}}),
                loaded("u1"),
                serde_json::json!({"type":"user","uuid":"u2","timestamp":"2026-08-04T06:14:16.000Z","message":{"role":"user","content":[{"type":"text","text":tag("/typed-as-text-block")}]}}),
                loaded("u2"),
                serde_json::json!({"type":"user","uuid":"u3","timestamp":"2026-08-04T06:14:17.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":format!("const OPEN: &str = \"{}\";", tag("{marker}"))}]}}),
                loaded("u3"),
                serde_json::json!({"type":"user","uuid":"u4","timestamp":"2026-08-04T06:14:18.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_2","content":[{"type":"text","text":tag("/perf-{tag}-{j}")}]}]}}),
                loaded("u4"),
                serde_json::json!({"type":"assistant","uuid":"u5","timestamp":"2026-08-04T06:14:19.000Z","message":{"model":"claude-opus-5","content":[{"type":"text","text":tag("/said-by-assistant")}]}}),
                loaded("u5"),
            ],
        );
        assert_eq!(
            markers,
            BTreeSet::from([
                "/typed-as-string".to_string(),
                "/typed-as-text-block".to_string()
            ])
        );
    }

    /// A built-in command loads no skill text: `/clear` is followed by its
    /// `<local-command-stdout>` line, not a load line. A Skill call for a
    /// name with no skill behind it writes no load line either. Neither is a
    /// skill the session ran.
    #[test]
    fn skill_markers_skips_a_built_in_command_and_a_skill_call_that_never_loaded() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let markers = markers_of(
            "skills-built-in",
            &[
                typed_command("u-clear", "/clear"),
                serde_json::json!({
                    "type": "user",
                    "uuid": "u-clear-out",
                    "parentUuid": "u-clear",
                    "timestamp": "2026-08-04T06:14:16.000Z",
                    "message": {"role": "user", "content": "<local-command-stdout></local-command-stdout>"},
                }),
                skill_call("toolu_missing", "no-such-skill"),
                serde_json::json!({
                    "type": "user",
                    "parentUuid": "a1",
                    "timestamp": "2026-08-04T06:14:21.000Z",
                    "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_missing", "is_error": true, "content": "Unknown skill: no-such-skill"}]},
                    "sourceToolUseID": "toolu_missing"
                }),
            ],
        );
        assert!(markers.is_empty(), "{markers:?}");
    }

    /// A skill bundled with Claude Code is not one the person has: its
    /// loaded text either has no base directory line at all, or names
    /// Claude Code's own temporary copy under `bundled-skills/`. Both drop
    /// out, for a typed command and a Skill call alike, with no list of
    /// bundled names to keep up to date.
    #[test]
    fn skill_markers_skips_a_skill_bundled_with_claude_code() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let markers = markers_of(
            "skills-bundled",
            &[
                typed_command("u-loop", "/loop"),
                load_line(
                    SkillLink::Parent("u-loop"),
                    "# /loop — schedule a recurring or self-paced prompt\n\nRun it.",
                ),
                skill_call("toolu_cfg", "update-config"),
                load_line(
                    SkillLink::ToolUse("toolu_cfg"),
                    "# Update Config Skill\n\nModify settings.json.",
                ),
                typed_command("u-run", "/run"),
                load_line(
                    SkillLink::Parent("u-run"),
                    &from_folder("/tmp/claude-1000/bundled-skills/2.1.293/9f8e7d6c/run"),
                ),
                skill_call("toolu_api", "claude-api"),
                load_line(
                    SkillLink::ToolUse("toolu_api"),
                    &from_folder("/tmp/claude-1000/bundled-skills/2.1.287/0a1b2c3d/claude-api"),
                ),
            ],
        );
        assert!(markers.is_empty(), "{markers:?}");
    }

    /// A plugin's skill loads from the plugin's own folder under
    /// `~/.claude/plugins/`, which spoolway cannot list — but the load line
    /// names that folder, so the skill counts like any other.
    #[test]
    fn skill_markers_counts_a_plugin_skill_that_loaded_from_its_folder() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let markers = markers_of(
            "skills-plugin",
            &[
                skill_call("toolu_plugin", "plugin:skill"),
                load_line(
                    SkillLink::ToolUse("toolu_plugin"),
                    &from_folder(
                        "/home/someone/.claude/plugins/cache/market/plugin/1.0.0/skills/skill",
                    ),
                ),
            ],
        );
        assert_eq!(markers, BTreeSet::from(["plugin:skill".to_string()]));
    }

    /// A load line is found by the id it links to, not by sitting on the line
    /// right after its claim: an `attachment` line, or any other, can come
    /// between them.
    #[test]
    fn skill_markers_finds_a_load_line_that_is_not_the_next_line() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let attachment = serde_json::json!({
            "type": "attachment",
            "uuid": "u-attach",
            "parentUuid": "u-pr",
            "timestamp": "2026-08-04T06:14:15.500Z",
        });
        let markers = markers_of(
            "skills-not-adjacent",
            &[
                typed_command("u-pr", "/create-pr"),
                skill_call("toolu_h", "herdr"),
                attachment,
                typed_command("u-clear", "/clear"),
                load_line(
                    SkillLink::ToolUse("toolu_h"),
                    &from_folder("/home/someone/.claude/skills/herdr"),
                ),
                load_line(
                    SkillLink::Parent("u-pr"),
                    &from_folder("/w/.claude/skills/create-pr"),
                ),
            ],
        );
        assert_eq!(
            markers,
            BTreeSet::from(["/create-pr".to_string(), "herdr".to_string()])
        );
    }

    /// A session with no transcript at all holds no markers — absence, not a
    /// panic on a lookup that failed.
    #[test]
    fn skill_markers_is_empty_for_a_session_with_no_transcript() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let home = crate::scratch::root("skill-markers-missing");
        std::fs::create_dir_all(&home).unwrap();
        let markers =
            crate::platform::test_home::with_home(&home, || skill_markers("claude", "no-such"));
        assert!(markers.is_empty());
        std::fs::remove_dir_all(&home).ok();
    }

    /// A session's own span is its transcript's first and last `timestamp` —
    /// not the machine's clock, and not `wall_s`, which a directory session
    /// never banks. What `spoolway eval`'s `by session` table reads its `WHEN`
    /// and `TIME` columns from.
    #[test]
    fn session_span_reads_the_first_and_last_timestamp() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let session = "0198e2c0-9999-4000-8000-00000000d009";
        let lines = format!(
            "{}\n{}\n",
            serde_json::json!({"type":"user","timestamp":"2026-08-04T06:14:15.000Z","message":{"role":"user","content":"hi"}}),
            serde_json::json!({"type":"assistant","timestamp":"2026-08-04T07:18:15.000Z","message":{"model":"claude-opus-5","usage":{"input_tokens":2,"output_tokens":10}}}),
        );
        let home = claude_home_with("span", session, &lines);
        let (first, last) =
            crate::platform::test_home::with_home(&home, || session_span("claude", session))
                .expect("a span");
        assert_eq!(first.strftime("%H:%M:%S").to_string(), "06:14:15");
        assert_eq!(
            last.duration_since(first).as_secs(),
            64 * 60,
            "1h 04m apart"
        );
        std::fs::remove_dir_all(&home).ok();
    }

    /// `read_sessions` must answer exactly what `parent_session`,
    /// `skill_markers` and `session_span` would answer on their own —
    /// per-session, per-call — for both shapes its batched walk
    /// (`session_files_in`) actually handles: `Exact` (claude, where the
    /// filename *is* the id) and `AfterUnderscore` (pi, where the id is
    /// everything after the last `_`). Also covers a subagent, so `parent`
    /// is exercised and not just `skills`/`span`.
    #[test]
    fn read_sessions_agrees_with_the_three_functions_it_replaces_for_exact_and_after_underscore_kinds()
     {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let root = crate::scratch::root("read-sessions-agrees");

        let claude_session = "0198e2c0-7777-4000-8000-00000000e001";
        let claude_dir = root.join(".claude/projects/-home-someone-work");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(
            claude_dir.join(format!("{claude_session}.jsonl")),
            CLAUDE_TRANSCRIPT,
        )
        .unwrap();

        let subagent = "agent-e002";
        let subagents_dir = claude_dir.join(claude_session).join("subagents");
        std::fs::create_dir_all(&subagents_dir).unwrap();
        std::fs::write(
            subagents_dir.join(format!("{subagent}.jsonl")),
            skill_transcript_for_test(),
        )
        .unwrap();

        let pi_session = "0198e2c0-7777-4000-8000-00000000e003";
        let pi_dir = root.join(".pi/agent/sessions/--home-someone-work--");
        std::fs::create_dir_all(&pi_dir).unwrap();
        std::fs::write(
            pi_dir.join(format!("2026-08-04T06-14-15-743Z_{pi_session}.jsonl")),
            PI_TRANSCRIPT,
        )
        .unwrap();

        crate::platform::test_home::with_home(&root, || {
            let batched = read_sessions(
                [
                    ("claude", claude_session),
                    ("claude", subagent),
                    ("pi", pi_session),
                ],
                &mut StoreListing::default(),
            );

            for (kind, session) in [
                ("claude", claude_session),
                ("claude", subagent),
                ("pi", pi_session),
            ] {
                let one = batched
                    .get(session)
                    .expect("read_sessions dropped a session it was asked for");
                assert_eq!(
                    one.parent,
                    parent_session(kind, session),
                    "parent disagrees for {kind}/{session}"
                );
                assert_eq!(
                    one.skills,
                    skill_markers(kind, session),
                    "skills disagree for {kind}/{session}"
                );
                assert_eq!(
                    one.span,
                    session_span(kind, session),
                    "span disagrees for {kind}/{session}"
                );
            }
            assert_eq!(
                batched.get(subagent).unwrap().parent.as_deref(),
                Some(claude_session),
                "the subagent's own parent must still come back right"
            );
        });

        std::fs::remove_dir_all(&root).ok();
    }

    /// A transcript for a session that typed `/spoolway-plan` and loaded it
    /// from a folder, timestamped so `session_span` has something to read —
    /// used by the `read_sessions` equivalence test above for its subagent,
    /// kept separate from [`skill_transcript`] (`eval`'s own copy, not
    /// reachable from here).
    fn skill_transcript_for_test() -> String {
        jsonl(&[
            typed_command("u-plan", "/spoolway-plan"),
            load_line(
                SkillLink::Parent("u-plan"),
                &from_folder("/w/spoolway/.claude/skills/spoolway-plan"),
            ),
        ])
    }

    /// Two files can carry the same session id when a transcript rolled over
    /// — `session_file_in`'s own per-session walk keeps whichever is newest,
    /// and `session_files_in`'s batched walk must keep the same one, not
    /// whichever the directory walk happens to visit first.
    #[test]
    fn read_sessions_keeps_the_newest_of_two_files_sharing_one_session_id() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let session = "0198e2c0-7777-4000-8000-00000000e010";
        let root = crate::scratch::root("read-sessions-duplicate-id");
        let project = root.join(".claude/projects/-home-someone-work");
        let old_dir = project.join("old-shard");
        let new_dir = project.join("new-shard");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();

        let stale = format!(
            "{}\n",
            serde_json::json!({"type":"user","timestamp":"2020-01-01T00:00:00.000Z","message":{"role":"user","content":"stale"}}),
        );
        let fresh = format!(
            "{}\n",
            serde_json::json!({"type":"user","timestamp":"2026-09-01T09:00:00.000Z","message":{"role":"user","content":"fresh"}}),
        );
        std::fs::write(old_dir.join(format!("{session}.jsonl")), &stale).unwrap();
        std::fs::write(new_dir.join(format!("{session}.jsonl")), &fresh).unwrap();
        crate::scratch::set_mtime(
            &old_dir.join(format!("{session}.jsonl")),
            std::time::SystemTime::now() - std::time::Duration::from_secs(3600),
        );

        let span = crate::platform::test_home::with_home(&root, || {
            read_sessions([("claude", session)], &mut StoreListing::default())
                .get(session)
                .and_then(|r| r.span)
                .expect("a span")
        });
        assert_eq!(
            span.0.strftime("%Y").to_string(),
            "2026",
            "the newer file's own timestamp must win, not the older one's"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    /// `session_files_in` turns away an `OwnHome` kind (codex) before it
    /// ever walks — its session id is not legible off a filename — so
    /// `read_sessions` must fall back to the original per-session
    /// `session_file`/`read_session` path for it instead of silently
    /// dropping it.
    #[test]
    fn read_sessions_falls_back_to_the_per_session_walk_for_an_own_home_kind() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let session = "0198e2c0-7777-4000-8000-00000000e020";
        let home = home_with("codex", session, CODEX_TRANSCRIPT);

        let (batched, direct) = crate::platform::test_home::with_home(&home, || {
            (
                read_sessions([("codex", session)], &mut StoreListing::default()),
                read_session("codex", session, None),
            )
        });
        let one = batched.get(session).expect("codex session missing");
        assert_eq!(one.span, direct.span);
        assert_eq!(one.skills, direct.skills);
        assert!(
            one.span.is_some(),
            "the codex transcript's own span must still be read"
        );

        std::fs::remove_dir_all(&home).ok();
    }

    /// A session asked about that has no transcript on disk at all comes
    /// back as [`SessionRead::default`] — absence, not a panic on a lookup
    /// that found nothing.
    #[test]
    fn read_sessions_defaults_for_a_session_with_no_transcript() {
        let _ambient = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let home = crate::scratch::root("read-sessions-missing");
        std::fs::create_dir_all(&home).unwrap();
        let batched = crate::platform::test_home::with_home(&home, || {
            read_sessions(
                [("claude", "no-such-session")],
                &mut StoreListing::default(),
            )
        });
        let one = batched
            .get("no-such-session")
            .expect("the session must still be in the map");
        assert!(one.parent.is_none());
        assert!(one.skills.is_empty());
        assert!(one.span.is_none());
        std::fs::remove_dir_all(&home).ok();
    }

    /// Eval finds an archived task's worktree through the archive index: no
    /// task file is opened, and the list of worktree paths and ids is the one
    /// the files give — a recorded `worktree_path` where there is one, both
    /// branch-derived names where there is not — after archivings, a sweep
    /// and a rebuild.
    #[test]
    fn task_worktree_roots_read_archived_tasks_from_the_index() {
        use crate::archive_index::testutil::*;
        let (repo, _, _root_guard) = fixture("roots-from-index");
        archive(&repo, "kept", "group: g\nworktree_path: /w/kept\n");
        archive(&repo, "bare", "group: g\nbranch: task/proj-bare\n");
        archive(&repo, "doomed", "group: g\nworktree_path: /w/doomed\n");

        let root = repo.worktree_root();
        let expected = |ids: &[&str]| -> Vec<(PathBuf, String)> {
            let mut out = Vec::new();
            for id in ids {
                match *id {
                    "kept" => out.push((PathBuf::from("/w/kept"), "kept".to_string())),
                    "doomed" => out.push((PathBuf::from("/w/doomed"), "doomed".to_string())),
                    _ => {
                        out.push((root.join("bare"), "bare".to_string()));
                        out.push((
                            root.join(crate::mux::branch_slug("task/proj-bare")),
                            "bare".to_string(),
                        ));
                    }
                }
            }
            out
        };

        reset_rebuilds();
        let indexed = with_unreadable_files(&repo, || task_worktree_roots(&repo));
        assert_eq!(rebuilds(), 0, "eval opened archived task files");
        assert_eq!(indexed, expected(&["bare", "doomed", "kept"]));

        sweep(&repo, "doomed");
        assert_eq!(task_worktree_roots(&repo), expected(&["bare", "kept"]));
        lose_index(&repo);
        assert_eq!(task_worktree_roots(&repo), expected(&["bare", "kept"]));
    }

    /// The haiku entry as a project writes it, tier included.
    const TIERED_ENTRY: &str = r#"
[models."claude-haiku-5-5"]
input = 0.10
output = 0.50
cache_read = 0.01
cache_write_5m = 0.125
cache_write_1h = 0.20

[models."claude-haiku-5-5".above_100k_tokens]
input = 0.50
output = 2.50
cache_read = 0.05
cache_write_5m = 0.625
"#;

    #[derive(Debug, Deserialize, Serialize)]
    struct Models {
        models: BTreeMap<String, ModelPrice>,
    }

    #[test]
    fn a_tier_sub_table_loads_beside_the_base_rates() {
        let parsed: Models = toml::from_str(TIERED_ENTRY).unwrap();
        let price = parsed.models["claude-haiku-5-5"];
        assert_eq!(price.input, 0.10);
        let tier = price.tier.expect("the sub-table is the tier");
        assert_eq!(tier.above_k, 100);
        assert_eq!(
            tier.rates,
            Rates {
                input: 0.50,
                output: 2.50,
                cache_read: 0.05,
                cache_write_5m: 0.625,
                cache_write_1h: 0.0,
            }
        );
    }

    /// The tier leaves out `cache_write_1h`, so an hour write prices at the
    /// tier's own five-minute rate — the base entry's fallback, not zero.
    #[test]
    fn a_tier_rate_left_out_falls_back_like_the_base_entry() {
        let parsed: Models = toml::from_str(TIERED_ENTRY).unwrap();
        let tier = parsed.models["claude-haiku-5-5"].tier.unwrap();
        let hour = Tokens {
            cache_write_1h: 1_000_000,
            ..Tokens::default()
        };
        assert_eq!(tier.rates.apply(&hour), 0.625);
    }

    #[test]
    fn a_tier_round_trips_through_toml_and_json() {
        let parsed: Models = toml::from_str(TIERED_ENTRY).unwrap();

        let toml_text = toml::to_string(&parsed).unwrap();
        assert!(
            toml_text.contains("[models.claude-haiku-5-5.above_100k_tokens]"),
            "{toml_text}"
        );
        let again: Models = toml::from_str(&toml_text).unwrap();
        assert_eq!(again.models, parsed.models);

        let json = serde_json::to_value(&parsed).unwrap();
        assert_eq!(
            json["models"]["claude-haiku-5-5"]["above_100k_tokens"]["input"],
            0.5
        );
        let again: Models = serde_json::from_value(json).unwrap();
        assert_eq!(again.models, parsed.models);
    }

    /// An untiered entry writes no tier key at all, so tables written before
    /// tiers existed read and write exactly as they did.
    #[test]
    fn an_untiered_entry_writes_no_tier_key() {
        let price = ModelPrice {
            input: 1.0,
            ..ModelPrice::default()
        };
        assert_eq!(serde_json::to_string(&price).unwrap(), r#"{"input":1.0}"#);
    }

    #[test]
    fn a_sub_table_not_named_as_a_tier_is_refused_by_name() {
        for name in [
            "above_100K_token",
            "above_100k",
            "above_k_tokens",
            "above_0k_tokens",
            "above_0100k_tokens",
            "tier",
        ] {
            let text = format!("[models.m]\ninput = 1.0\n\n[models.m.{name}]\ninput = 2.0\n");
            let err = toml::from_str::<Models>(&text).unwrap_err().to_string();
            assert!(err.contains(&format!("`{name}`")), "{name}: {err}");
            assert!(err.contains("above_<N>k_tokens"), "{name}: {err}");
        }
    }

    #[test]
    fn a_second_tier_and_an_unknown_tier_rate_are_refused() {
        let two = "[models.m.above_100k_tokens]\ninput = 1.0\n\n\
                   [models.m.above_200k_tokens]\ninput = 2.0\n";
        let err = toml::from_str::<Models>(two).unwrap_err().to_string();
        assert!(err.contains("one price tier"), "{err}");
        assert!(err.contains("remove one of the two sub-tables"), "{err}");

        let typo = "[models.m.above_100k_tokens]\ninptu = 1.0\n";
        let err = toml::from_str::<Models>(typo).unwrap_err().to_string();
        assert!(err.contains("`above_100k_tokens`"), "{err}");
        assert!(err.contains("inptu"), "{err}");

        // An unknown scalar on the base entry is still refused as before.
        let typo = "[models.m]\ninptu = 1.0\n";
        let err = toml::from_str::<Models>(typo).unwrap_err().to_string();
        assert!(err.contains("inptu"), "{err}");
    }

    /// A record is a limit when it carries `apiError`, whatever else is on
    /// it. The window and reset time come from `rate_limit_info`, and a
    /// reply without one is still a limit, with an unknown window. A reply
    /// Claude Code marks `error` is not.
    #[test]
    fn a_record_with_an_api_error_is_a_limit() {
        let usage_limit = serde_json::json!({
            "type": "assistant",
            "apiError": "usage_limit_reached",
            "apiErrorParams": {"rate_limit_info": {
                "status": "rejected", "resetsAt": 1791680400, "rateLimitType": "five_hour"
            }},
        });
        assert_eq!(
            limit_in(&usage_limit),
            Some(Limit {
                window: "five_hour".into(),
                error: "usage_limit_reached".into(),
                resets_at: Some(1791680400),
            })
        );

        let bare = serde_json::json!({"type": "assistant", "apiError": "rate_limited"});
        assert_eq!(
            limit_in(&bare),
            Some(Limit {
                window: "unknown".into(),
                error: "rate_limited".into(),
                resets_at: None,
            })
        );

        let server_error = serde_json::json!({
            "type": "assistant", "error": "server_error", "isApiErrorMessage": true
        });
        assert_eq!(limit_in(&server_error), None, "not marked `apiError`");

        let turn = serde_json::json!({"type": "assistant", "message": {"model": "claude-x"}});
        assert_eq!(limit_in(&turn), None, "an ordinary turn is not a limit");
    }
}
