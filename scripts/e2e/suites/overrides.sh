#!/usr/bin/env bash
# The override command surface, end to end: forking a knob out of the
# tracked checkout, seeing it listed, and promoting it back in. Also carries
# the four new `contract` commands (`config`, `override`, `template`, `hook`)
# and `spoolway sync`'s removal of the skill directory `spoolway-pipeline`
# was renamed from — CLI-level checks with nowhere better-fitting to live,
# for the same reason the rest of this file is a suite rather than a unit
# test: what matters is the process actually wired up, not the render.
#
# Everything a unit test can decide about this already is — `src/overrides.rs`
# asserts the promoted file is byte-identical apart from the named values,
# `KEY_BLOCK` still findable, every `description:` intact, comments on an
# edited line preserved, empty layer directories swept — all against a
# fixture string, never a checkout. What none of that reaches is the one
# thing the Goal actually promises: that forking a knob touches nothing `git`
# can see, because the layer lives outside the checkout entirely, and that
# promoting one turns into exactly the diff a person would commit. That needs
# a real git repository with a real working tree to ask `git status` and
# `git diff` of, so it is a suite rather than another case in
# `src/overrides.rs`.
#
# No `covers:` tag of its own — see `commands.sh`'s own note: the map
# `coverage.sh` builds only enumerates `config.toml` keys and pipeline step
# keys, and this is CLI behaviour, not a setting.
set -uo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=../lib.sh
source "$HERE/../lib.sh"
# shellcheck source=../fixture.sh
source "$HERE/../fixture.sh"
# shellcheck source=../agents.sh
source "$HERE/../agents.sh"

LIVE=${WORK:-$(mktemp -d)}

new_repo "$LIVE/proj"
configure_project plan/live

TRACKED=.spoolway/pipelines/default.yml
LAYER="$SPOOLWAY_PROJECT_HOME/overrides/pipelines/default.yml"

# `configure_project` points every Claude step's blank model at the cloud
# stand-in `set_models` installs — the `default` pipeline's `implement` step
# among them — so this is the value already sitting in the tracked file
# before anything here forks it.
OLD_MODEL=$(local_model default)

git_clean() { test -z "$(git status --porcelain)"; }
git_dirty() { ! git_clean; }

works "the checkout starts clean" git_clean

says "pipeline override writes the patch and shows the change" \
  "implement.model   $OLD_MODEL -> fake-opus" \
  "$SPOOLWAY" pipeline override default --set implement.model=fake-opus

works "the patch landed in the layer, not the checkout" \
  test -f "$LAYER"
works "forking a knob leaves the tracked checkout untouched" \
  git_clean
says "the tracked file itself is unmoved" "model: $OLD_MODEL" \
  cat "$TRACKED"

says "override list names the pipeline patch and its key" \
  "implement.model" \
  "$SPOOLWAY" override list
says "and prints the artifact count in its footer" \
  "1 artifact" \
  "$SPOOLWAY" override list
says "naming the layer's own fingerprint, not the tracked files' combined one" \
  "layer version" \
  "$SPOOLWAY" override list

says "override promote writes the tracked file and reports the new value" \
  "implement.model   fake-opus" \
  "$SPOOLWAY" override promote default

says "the tracked file now carries the promoted value" \
  "model: fake-opus" \
  cat "$TRACKED"
says "the fenced key block survives the edit" \
  ">>> spoolway >>>" \
  cat "$TRACKED"
says "so does the step description beside the promoted key" \
  "Write the code to satisfy the task's acceptance criteria." \
  cat "$TRACKED"

works "promoting kept the layer entry" \
  test -f "$LAYER"
says "override list still names the promoted key" \
  "implement.model" \
  "$SPOOLWAY" override list

works "the promote is a real, uncommitted change to the tracked file" \
  git_dirty
says "and it is exactly the one line the patch named — nothing else moved" \
  " 1 file changed, 1 insertion(+), 1 deletion(-)" \
  git diff --stat -- "$TRACKED"

# ------------------------------------------- override drop of one key
# A second key, so the first can leave alone. The key is typed the way
# `override list` printed it, and a file left with no key is removed with the
# folders above it, so the layer never lists an empty patch.
must "a second key in the same patch" \
  "$SPOOLWAY" pipeline override default --set implement.effort=high
says "override drop <target> <key> names the key and the file" \
  "cleared implement.model from pipelines/default.yml" \
  "$SPOOLWAY" override drop default implement.model
says "the other key is still listed" \
  "implement.effort" \
  "$SPOOLWAY" override list
silent_about "and the dropped key is not" \
  "implement.model" \
  "$SPOOLWAY" override list
refuses "dropping a key the patch does not set is refused" \
  "does not set" \
  "$SPOOLWAY" override drop default implement.model
says "dropping the last key takes the file off" \
  "cleared implement.effort from pipelines/default.yml" \
  "$SPOOLWAY" override drop pipelines/default.yml implement.effort
works "so the patch file is gone" test ! -e "$LAYER"
says "and the layer lists nothing" \
  "no overrides" \
  "$SPOOLWAY" override list
must "a prompt override for the refusal case" "$SPOOLWAY" prompt override implementer
refuses "override drop of a key on a prompt is refused" \
  "no keys" \
  "$SPOOLWAY" override drop prompts/implementer some.key
must "clean up: drop the prompt override" "$SPOOLWAY" override drop prompts/implementer

# --------------------------------------------------- dispatch's gate, no tty
# Every command above ran through `$(...)`, which never hands the child a
# terminal — so this is already the case the acceptance criteria asks for:
# with a layer present and stdout not a terminal, `dispatch` must print the
# notice and proceed without ever waiting on a key nobody can press.
# `src/commands/dispatch.rs`'s own unit tests cover the same shape directly
# against `overrides_gate_with`, with a scripted reader standing in for the
# terminal; what only a real process can show is that a real `spoolway
# dispatch` invocation, piped the way every script pipes it, never blocks on
# this at all.
BODY="$LIVE/body.md"
task_body "$BODY"
task_doc "$LIVE/gate.md" gate "$BODY" "group: live"
must "a task to dispatch against" "$SPOOLWAY" queue add --from "$LIVE/gate.md"

# How each case below runs its dispatch, and why it is no longer a one-liner.
#
# `spoolway dispatch --dry-run` used to be what made each of these a single
# piped pass that printed the gate and stopped. The flag is gone, and there
# is no early exit left anywhere between the three gates and
# `Lock::acquire` — anything that reaches those lines goes on to hold the
# lock and stay resident. So the only way left to ask a gate what it does
# with no tty is to ask a real run: started in its own session with neither
# stream a terminal, watched until its own log shows it past all three gates
# and into the pass loop, then stopped along with every lane it launched.
#
# One run answers every question in its phase, which is why each phase here
# captures once and asserts against that capture several times — three real
# dispatches rather than the seven throwaway ones this file used to do.
#
# `dispatch` prints a line per pass rather than drawing a board — the gates
# and the pane check both sit ahead of that, and the plain log is the only
# form a captured file can be read back from.
GATE_LOG="$LIVE/gate-run.log"
GATE_PID="$LIVE/gate-run.pid"
# Printed by the pass loop, so it is only ever reached past the lock — which
# makes it both the signal to stop watching and the proof that nothing on
# the way there stopped to ask.
PAST_THE_GATES="next pass in"

gate_run() {
  : > "$GATE_LOG"
  rm -f "$GATE_PID"
  # Its own session, so one signal takes the dispatcher and its lanes
  # together — the same shape as `dispatcher_start`, and for the same
  # reason. `setsid` may or may not fork, so the group leader `exec`s the
  # binary over itself after writing its own pid.
  setsid bash -c 'echo $$ > "$2"; exec "$1" dispatch' \
    _ "$SPOOLWAY" "$GATE_PID" >"$GATE_LOG" 2>&1 &
  disown
  poll_until 10 test -s "$GATE_PID"
  wait_for_text 60 "$GATE_LOG" "$PAST_THE_GATES"
  local pid; pid=$(cat "$GATE_PID" 2>/dev/null)
  [ -n "$pid" ] || return 0
  kill -TERM -- "-$pid" 2>/dev/null
  poll_while 5 kill -0 -- "-$pid"
  kill -KILL -- "-$pid" 2>/dev/null
  return 0
}

# The regression this guards: `overrides_gate`'s own `TermGuard` used to be
# taken unconditionally, so a piped dispatch printed a hide/show-cursor
# escape as its first bytes even with no layer at all. With nothing
# overridden yet, this run must be byte-for-byte silent about the cursor.
#
# It has to be a run that actually reaches `overrides_gate` to prove that,
# which is the whole reason for the shape above: clap's own error text for a
# flag that no longer exists contains no escape either, so a refused
# invocation would report `ok` here having asked nothing.
gate_run
lacks "a piped dispatch with no layer never touches the cursor" \
  $'\x1b' "$GATE_LOG"
has "and that run really did get past the gate, rather than never reaching it" \
  "$PAST_THE_GATES" "$GATE_LOG"

must "forking a knob again, for the gate" \
  "$SPOOLWAY" pipeline override default --set implement.model=fake-opus

gate_run
has "dispatch prints the layer's notice with no tty to ask" \
  "overrides are active" "$GATE_LOG"
has "naming the pipeline it touches" \
  "pipelines/default.yml" "$GATE_LOG"
has "and proceeds without anybody there to answer" \
  "$PAST_THE_GATES" "$GATE_LOG"

# ------------------------------------------------- the warnings screen, no tty
# The gate task `warnings-screen` adds sits right beside `overrides_gate`
# above and is proved the same way: `src/commands/dispatch.rs`'s own unit
# tests cover `warnings_gate_with`'s render and its print-and-proceed path
# against a scripted reader, but only a real process piped the way every
# script here pipes it can show that doctor's cheap findings, once they are
# real data rather than a fixture, still never block a `spoolway dispatch`
# with nothing there to answer. Both ceilings sit at their default of 0 in
# this project, so doctor's no-ceiling note, which the gate carries under
# `settings` with nothing of its own added, gives the screen something to
# say without any setting being turned on.
gate_run
has "dispatch prints the warnings screen's own heading with no tty to ask" \
  "before this run starts" "$GATE_LOG"
has "and doctor's own no-ceiling note" \
  "unattended has no ceiling: set unattended.max_output_tokens or" "$GATE_LOG"
has "wrapped onto a second line at the screen's width" \
  "  unattended.max_cost_usd" "$GATE_LOG"
has "and proceeds without anybody there to answer, same as the overrides gate beside it" \
  "$PAST_THE_GATES" "$GATE_LOG"

# Taken back out rather than left behind: the three runs above each started
# a real lane on it and were stopped mid-turn, so it is sitting on
# `implement` with a worktree of its own, and nothing below this line is
# about it. Paused first because of exactly that — `unqueue` takes a stopped
# task only, and tearing the checkout down is the point.
must "the dispatched-against task is stopped" "$SPOOLWAY" queue pause gate
must "the dispatched-against task is taken back out" \
  "$SPOOLWAY" queue unqueue gate

# ------------------------------------------------------------ a stale override
# The incident the group's own task describes: a step's own shape changes
# under an override that still names a key the step no longer takes — here,
# `review` turning from an agent step into a command step while the layer
# still sets `review.agent`. Before this task every command refused to load
# at all; now the stale entry is skipped, one stderr line names it, and
# every other override in the file still applies.
must "fork a knob on the step that is about to change shape" \
  "$SPOOLWAY" pipeline override default --set review.agent=fake-agent
# A command step may declare none of `prompt`, `model`, `effort` or
# `session` — those are a lane's — so turning `review` into one has to drop
# all four, not just swap `agent:` for `run:`, or the tracked file is
# invalid on its own before the override ever enters the picture.
must "review turns into a command step, the override none the wiser" \
  sed -i '/- id: review/,/- id: document/ {
    s/^    agent: claude/    run: echo hi/
    /^    prompt:/d
    /^    model:/d
    /^    effort:/d
    /^    session:/d
  }' "$TRACKED"

LAYER_BYTES_BEFORE=$(cat "$LAYER")

works "a plain command still loads — the stale entry is skipped, not refused" \
  "$SPOOLWAY" pipeline check
says "and its stderr names exactly the override left out" \
  "spoolway: override ignored — pipelines/default.yml step \`review\`: names both \`run:\` and \`agent:\` — a step runs a process or a model, not both" \
  "$SPOOLWAY" pipeline check
says "stdout still carries the ordinary report" \
  "pipeline(s) valid" \
  "$SPOOLWAY" pipeline check

# `says` reads both streams merged, so the three checks above cannot tell
# which stream the notice went to, nor how often. One command loads its
# pipelines several times over (`main.rs` ahead of its dispatch, the command
# again after), which only a whole process shows — so split the streams of
# one real invocation and count.
IGNORED_LINE="spoolway: override ignored — pipelines/default.yml step \`review\`"
STALE_ERR="$LIVE/stale-check.err"
STALE_OUT=$("$SPOOLWAY" pipeline check 2>"$STALE_ERR")
if [ "$(grep -cF -- "$IGNORED_LINE" "$STALE_ERR")" = 1 ]; then
  ok "the notice is printed exactly once, however many times the command loads"
else
  bad "the notice is printed exactly once, however many times the command loads"
  sed 's/^/        /' "$STALE_ERR"
fi
if grep -qF -- "override ignored" <<<"$STALE_OUT"; then
  bad "and it goes to stderr only — stdout is left as it was"
  sed 's/^/        /' <<<"$STALE_OUT"
else
  ok "and it goes to stderr only — stdout is left as it was"
fi

# Inside a lane the same load is silent: `SPOOLWAY_TASK` in the environment
# is how a real process knows it is one.
silent_about "a command run inside a lane prints nothing about the ignored override" \
  "override ignored" \
  env SPOOLWAY_TASK=gate "$SPOOLWAY" pipeline check
works "and still loads" \
  env SPOOLWAY_TASK=gate "$SPOOLWAY" pipeline check

works "the override file is never edited or deleted" \
  test -f "$LAYER"
if [ "$(cat "$LAYER")" = "$LAYER_BYTES_BEFORE" ]; then
  ok "and its bytes are exactly what they were before the load that skipped it"
else
  bad "and its bytes are exactly what they were before the load that skipped it"
fi

says "override list moves the stale entry into its own ignored line" \
  "ignored  review.agent" \
  "$SPOOLWAY" override list
says "while the entry beside it in the same file is still listed as applying" \
  "patch  implement.model" \
  "$SPOOLWAY" override list

# Bare `spoolway` says nothing about the ignored override: it prints no note
# before the screen, and the screen opens with no popup. The override
# shows up where a person starts dispatching instead (the overrides gate).
# The typescript from `script` merges stderr into the screen, so a note
# printed anywhere would be found by reading the whole file. `frame N`
# pulls the Nth frame out of it — every frame opens with the shared frame
# writer's own start code (`\x1b[?2026h\x1b[H`) — with the colour codes taken
# out, so a row reads as the plain line the Mockup draws.
frame() {
  awk -v n="$(($2 + 1))" 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } NR == n { print; exit }' "$1" |
    sed 's/\x1b\[[0-9;]*m//g'
}
IGNORED_SCREEN="$LIVE/ignored-screen.txt"
# `on_screen` runs `spoolway sync` first, and sync rewrites the fixture's
# `config.toml` into its own table order (`[agents.pi]` moves up), which
# `git status` would then blame on the restore below. Settle that rewrite
# into the fixture's history before the screen ever opens.
"$SPOOLWAY" sync >/dev/null 2>&1 || true
git commit -qm "settle config.toml the way sync writes it" -- .spoolway/config.toml >/dev/null 2>&1 || true
on_screen '\r' "$IGNORED_SCREEN"
frame "$IGNORED_SCREEN" 1 >"$IGNORED_SCREEN.first"
has "bare spoolway opens on the dispatch tab" \
  "[1] DISPATCH        [2] QUEUE        [3] ROUTINES        [4] OVERRIDES        [5] EVAL" "$IGNORED_SCREEN.first"
lacks "with no override ignored popup over it" \
  "override ignored" "$IGNORED_SCREEN.first"
lacks "and no ignored-override note anywhere in the session's output" \
  "override ignored" "$IGNORED_SCREEN"

# Opening it again changes nothing: there is no popup to be shown again.
on_screen '\r' "$IGNORED_SCREEN.again"
lacks "the next open is just as quiet" \
  "override ignored" "$IGNORED_SCREEN.again"

must "clean up: drop the layer entry" \
  "$SPOOLWAY" override drop pipelines/default.yml
# `git checkout --`, not a reverse `sed`: the edit above deleted lines
# rather than only substituting them, so there is no single reverse
# substitution that puts `review` back — restoring from the commit
# `configure_project` made is the actual inverse.
must "and restore the tracked step from the committed copy" \
  git checkout -- "$TRACKED"
works "the checkout is clean again" git_clean

# ------------------------------------------------- the four new contracts
# Each one is a unit-tested render in src/commands/{config,override,template,
# hook}.rs already; what a unit test cannot see is the command actually
# wired up end to end — clap routing the subcommand, `main.rs` calling the
# right function, and the process exiting zero with something on stdout.
works "config contract exits zero" "$SPOOLWAY" config contract
says "and prints the register config.toml's own header renders from" \
  "dispatch.lane_quiet" \
  "$SPOOLWAY" config contract

works "override contract exits zero" "$SPOOLWAY" override contract
says "and names the merge rule" \
  "already exist on the tracked pipeline" \
  "$SPOOLWAY" override contract

works "template contract exits zero" "$SPOOLWAY" template contract
says "and names the one shape it still has" \
  "TASK —" \
  "$SPOOLWAY" template contract

works "hook contract exits zero" "$SPOOLWAY" hook contract
says "and names the events a hook script runs on" \
  "SPOOLWAY_EVENT" \
  "$SPOOLWAY" hook contract

# ----------------------------- one bad hand-written value stays its own
# A `session_blocked_ctx` at or under `session_reuse_ctx`, typed into the
# tracked file by hand, used to fail every override key and every `config set`
# with a sentence about a pair neither touched.
CONFIG_LAYER="$SPOOLWAY_PROJECT_HOME/overrides/config.toml"
TRACKED_CONFIG=.spoolway/config.toml
must "make the tracked pair wrong by hand: blocked 15 under reuse 20" \
  sed -i '/^\[agents.claude\]/,/^\[/ s/^session_blocked_ctx = .*/session_blocked_ctx = 15/' \
  "$TRACKED_CONFIG"

# Before the layer exists, so the bad pair is the only thing `config set` has
# to cope with.
works "config set of an unrelated key succeeds beside the bad pair" \
  "$SPOOLWAY" config set dispatch.lane_quiet 5m
refuses "a set that itself breaks the pair is still refused" \
  "must be above" \
  "$SPOOLWAY" config set agents.claude.session_reuse_ctx 30
mkdir -p "$(dirname "$CONFIG_LAYER")"
printf '[agents.claude]\nconcurrency = 2\n' > "$CONFIG_LAYER"
says "the override key beside the bad pair still applies" \
  "agents.claude.concurrency" \
  "$SPOOLWAY" override list
silent_about "and is not listed as ignored" \
  "ignored  agents.claude.concurrency" \
  "$SPOOLWAY" override list
# The note an ignored override key prints carries the same sentence on the old
# code, so the assertion is on the check's own row.
says "doctor fails a check for the bad value" \
  "FAIL  agents.claude holds a valid value" \
  "$SPOOLWAY" doctor --no-live
says "and the file it is in" \
  "$TRACKED_CONFIG" \
  "$SPOOLWAY" doctor --no-live

# A layer key that corrects the pair hides it from the merged config, not from
# the file: doctor reads the tracked one, so it still fails.
printf '[agents.claude]\nconcurrency = 2\nsession_reuse_ctx = 10\n' > "$CONFIG_LAYER"
says "doctor still fails the tracked pair when a layer key corrects it" \
  "FAIL  agents.claude holds a valid value" \
  "$SPOOLWAY" doctor --no-live

# The same for a mode the kind does not accept: the layer's valid mode wins in
# the merged config, so the per-agent row passes and only the new check can
# say the file still holds the bad one.
must "make the tracked permission_mode wrong by hand" \
  sed -i '/^\[agents.claude\]/,/^\[/ s/^permission_mode = .*/permission_mode = "nonsense"/' \
  "$TRACKED_CONFIG"
printf '[agents.claude]\npermission_mode = "auto"\n' > "$CONFIG_LAYER"
says "doctor still fails a tracked permission_mode a layer key corrects" \
  "\`agents.claude.permission_mode\`: " \
  "$SPOOLWAY" doctor --no-live

# A `compact_ctx` over 100 on a model row is the same kind of value: Claude
# Code ignores it, and it used to fail every `config set` and drop every key of
# the layer while `doctor` passed it.
printf '[agents.claude]\nconcurrency = 2\n' > "$CONFIG_LAYER"
must "make a model row's compact_ctx wrong by hand" \
  sh -c 'printf "\n[models.\"e2e-wrong-compact\"]\ncompact_ctx = 150\n" >> "$1"' _ "$TRACKED_CONFIG"
works "config set of an unrelated key succeeds beside the bad compact_ctx" \
  "$SPOOLWAY" config set dispatch.lane_quiet 6m
says "the override key beside it still applies" \
  "agents.claude.concurrency" \
  "$SPOOLWAY" override list
silent_about "and is not listed as ignored" \
  "ignored  agents.claude.concurrency" \
  "$SPOOLWAY" override list
says "doctor fails one check for the value" \
  "FAIL  models.\"e2e-wrong-compact\" holds a valid value" \
  "$SPOOLWAY" doctor --no-live
says "naming the value and the range" \
  "\`compact_ctx\` (150) must be between 1 and 100" \
  "$SPOOLWAY" doctor --no-live

# ------------------------------------- config set beside an active layer
# `config set` used to build from the override-merged config, so with a layer
# key present it refused every other key, and for the layer's own key it
# printed a value that was not the one in effect.
must "restore the tracked pair the cases above broke" \
  sed -i '/^\[agents.claude\]/,/^\[/ s/^session_blocked_ctx = .*/session_blocked_ctx = 40/; /^\[agents.claude\]/,/^\[/ s/^permission_mode = .*/permission_mode = "auto"/' \
  "$TRACKED_CONFIG"
printf '[dispatch]\nlane_quiet = "7m"\n' > "$CONFIG_LAYER"
works "config set of an unrelated key succeeds beside a layer key" \
  "$SPOOLWAY" config set dispatch.auto_commit false
has "and lands in the tracked file" "auto_commit = false" "$TRACKED_CONFIG"
lacks "without the layer's value" "lane_quiet = \"7m\"" "$TRACKED_CONFIG"
says "setting the layered key says the layer still sets it" \
  "still sets \`dispatch.lane_quiet\`" \
  "$SPOOLWAY" config set dispatch.lane_quiet 20m
has "and writes the new value to the tracked file" "lane_quiet = \"20m\"" "$TRACKED_CONFIG"
must "clean up: drop the config layer" "$SPOOLWAY" override drop config.toml

# ------------------------------------------------ config override --set
# Bare `config override` opens an editor; `--set` writes one key, checked the
# way `config set` checks it, and `override drop config.toml <key>` takes it
# out again.
cp "$TRACKED_CONFIG" "$LIVE/config.beforeset"
says "config override --set shows the old and the new value" \
  "-> 5m" \
  "$SPOOLWAY" config override --set dispatch.lane_quiet=5m
has "the key is in the layer's config.toml" "lane_quiet = \"5m\"" "$CONFIG_LAYER"
says "config get reads the layer's value" "5m" "$SPOOLWAY" config get dispatch.lane_quiet
works "the tracked config is untouched" \
  cmp "$TRACKED_CONFIG" "$LIVE/config.beforeset"
must "a second key in the layer" "$SPOOLWAY" config override --set dispatch.visible_lanes=5
refuses "a value config set refuses is refused here too" \
  "unattended.max_cost_usd" \
  "$SPOOLWAY" config override --set unattended.max_cost_usd=-5
lacks "and nothing was written" "max_cost_usd" "$CONFIG_LAYER"
says "override drop config.toml <key> names the key and the file" \
  "cleared dispatch.lane_quiet from config.toml" \
  "$SPOOLWAY" override drop config.toml dispatch.lane_quiet
lacks "the key left the layer file" "lane_quiet" "$CONFIG_LAYER"
has "and the other key stayed" "visible_lanes = 5" "$CONFIG_LAYER"
must "drop the last key" "$SPOOLWAY" override drop config.toml dispatch.visible_lanes
works "which takes the file off" test ! -e "$CONFIG_LAYER"

# ------------------------- a lane is refused the config writes everywhere
# A lane does not change the person's config, and that holds wherever it runs
# the command. `SPOOLWAY_TASK` is what marks a lane's environment, so a lane
# that changes into the main checkout is refused the same as in its worktree,
# each refusal is logged as `lane.refused-command`, and nothing is written.
LANE_LOG="$HOME/.spoolway/logs/$(basename "$SPOOLWAY_PROJECT_HOME").log"
must "a key in the layer for a lane to try to drop" \
  "$SPOOLWAY" config override --set dispatch.lane_quiet=5m
cp "$TRACKED_CONFIG" "$LIVE/config.beforelane"
cp "$CONFIG_LAYER" "$LIVE/layer.beforelane"
lane_refused_before=$(grep -c "lane.refused-command" "$LANE_LOG" 2>/dev/null || true)
refuses "a lane in the main checkout cannot override a config key" \
  "into your report" \
  env SPOOLWAY_TASK=gate "$SPOOLWAY" config override --set dispatch.visible_lanes=9
refuses "a lane in the main checkout cannot set a config key" \
  "into your report" \
  env SPOOLWAY_TASK=gate "$SPOOLWAY" config set unattended.max_cost_usd 99
refuses "a lane in the main checkout cannot drop a key from the person's layer" \
  "into your report" \
  env SPOOLWAY_TASK=gate "$SPOOLWAY" override drop config.toml dispatch.lane_quiet
refuses "a lane in the main checkout cannot patch a pipeline" \
  "into your report" \
  env SPOOLWAY_TASK=gate "$SPOOLWAY" pipeline override default --set implement.model=fake-opus
refuses "a lane in the main checkout cannot fork a prompt" \
  "into your report" \
  env SPOOLWAY_TASK=gate "$SPOOLWAY" prompt override implementer
refuses "a lane in the main checkout cannot change the source" \
  "into your report" \
  env SPOOLWAY_TASK=gate "$SPOOLWAY" config source "$PWD"
works "the tracked config is untouched by the lane" \
  cmp "$TRACKED_CONFIG" "$LIVE/config.beforelane"
works "and so is the person's layer" \
  cmp "$CONFIG_LAYER" "$LIVE/layer.beforelane"
lane_refused_after=$(grep -c "lane.refused-command" "$LANE_LOG" 2>/dev/null || true)
if [ "$((${lane_refused_after:-0} - ${lane_refused_before:-0}))" -eq 6 ]; then
  ok "each refusal is logged as lane.refused-command"
else
  bad "each refusal is logged as lane.refused-command (before ${lane_refused_before:-0}, after ${lane_refused_after:-0})"
fi
must "a person, with no lane environment, still drops the key" \
  "$SPOOLWAY" override drop config.toml dispatch.lane_quiet

# ------------------------------- a session pair that is valid as a pair
# The layer was applied one key at a time, each against the partly merged
# config, so a reuse of 5 and a blocked of 12 over the tracked 20/40 applied
# the reuse half and dropped the blocked half, and `override promote` refused
# the whole layer.
mkdir -p "$(dirname "$CONFIG_LAYER")"
printf '[agents.claude]\nsession_reuse_ctx = 5\nsession_blocked_ctx = 12\n' > "$CONFIG_LAYER"
says "config get reads the layer's reuse threshold" \
  "5" \
  "$SPOOLWAY" config get agents.claude.session_reuse_ctx
says "and the layer's blocked ceiling beside it" \
  "12" \
  "$SPOOLWAY" config get agents.claude.session_blocked_ctx
silent_about "neither key is listed as ignored" \
  "ignored" \
  "$SPOOLWAY" override list
works "override promote writes the pair" "$SPOOLWAY" override promote config.toml
has "the tracked file holds the reuse threshold" "session_reuse_ctx = 5" "$TRACKED_CONFIG"
has "and the blocked ceiling" "session_blocked_ctx = 12" "$TRACKED_CONFIG"
has "the layer keeps the pair after the promote" "session_blocked_ctx = 12" "$CONFIG_LAYER"
must "clean up: drop the promoted pair" "$SPOOLWAY" override drop config.toml

# ------------------------------- config set races sync and override promote
# `sync` and `override promote` rewrote the tracked config without the edit
# lock, so a `config set` landing between their read and their write was lost
# while it printed success.
# Takes the key prefix and a base number, and sets each model's `input` price
# to `<i>.<base>`, so the two races write keys and values the other left
# nowhere: a set lost to a rewrite must read as missing, not as the same value.
race_sets() {
  local i
  for i in 1 2 3 4 5 6 7 8; do
    "$SPOOLWAY" config set "models.$1-$i.input" "$i.$2" >/dev/null 2>&1 &
  done
}
race_kept() {
  local i kept=0
  for i in 1 2 3 4 5 6 7 8; do
    if [ "$("$SPOOLWAY" config get "models.$1-$i.input" 2>/dev/null)" = "$i.$2" ]; then
      kept=$((kept + 1))
    fi
  done
  echo "$kept"
}
# An empty `prompt_cache_ttl` row is the shape an older release wrote, and
# `sync` rewrites it as a comment. A project this binary just configured has
# nothing for `sync` to rewrite, and the race would pass whether or not `sync`
# took the lock.
must "give sync an older config row to rewrite" \
  sh -c 'printf "\n[models.\"claude-*\"]\nprompt_cache_ttl = \"\"\n" >> "$1"' _ "$TRACKED_CONFIG"
says "sync has the tracked config to rewrite" \
  "would write  .spoolway/config.toml" \
  "$SPOOLWAY" sync --dry-run
race_sets e2e-sync-race 5
"$SPOOLWAY" sync </dev/null >/dev/null 2>&1
wait
works "all eight parallel config sets survive a sync" \
  test "$(race_kept e2e-sync-race 5)" = 8
lacks "and the sync rewrote the row" 'prompt_cache_ttl = ""' "$TRACKED_CONFIG"
mkdir -p "$(dirname "$CONFIG_LAYER")"
printf '[dispatch]\nlane_quiet = "9m"\n' > "$CONFIG_LAYER"
race_sets e2e-promote-race 7
"$SPOOLWAY" override promote config.toml >/dev/null 2>&1
wait
works "and all eight survive an override promote" \
  test "$(race_kept e2e-promote-race 7)" = 8
has "the promote itself landed" "lane_quiet = \"9m\"" "$TRACKED_CONFIG"

# ------------------------------------ a broken layer, and a refused promote
# A layer that does not parse used to stop `override drop` before it ran, and
# `doctor` named the tracked file for it. A layer holding a key the tracked
# config refuses used to be promoted halfway.
mkdir -p "$(dirname "$CONFIG_LAYER")"
printf '[dispatch\nlane_quiet = "7m"\n' > "$CONFIG_LAYER"
says "doctor names the layer's file when that is the one that does not parse" \
  "$CONFIG_LAYER does not parse" \
  "$SPOOLWAY" doctor --no-live
works "a bare override drop removes a layer that does not parse" \
  "$SPOOLWAY" override drop
works "and the broken file is gone" test ! -e "$CONFIG_LAYER"
mkdir -p "$(dirname "$CONFIG_LAYER")"
printf '[dispatch\nlane_quiet = "7m"\n' > "$CONFIG_LAYER"
works "override drop config.toml removes a layer that does not parse" \
  "$SPOOLWAY" override drop config.toml
works "and that file is gone too" test ! -e "$CONFIG_LAYER"

mkdir -p "$(dirname "$CONFIG_LAYER")"
printf '[dispatch]\nauto_commit = true\nlane_quite = "7m"\n' > "$CONFIG_LAYER"
cp "$TRACKED_CONFIG" "$LIVE/config.before"
refuses "promote of a layer holding a typo'd key names the key" \
  "lane_quite" \
  "$SPOOLWAY" override promote config.toml
works "and leaves the tracked config as it was" \
  cmp "$TRACKED_CONFIG" "$LIVE/config.before"
has "and keeps the layer as it was" "lane_quite" "$CONFIG_LAYER"
must "clean up: drop the typo'd layer" "$SPOOLWAY" override drop config.toml

# --------------------------------- promote from a worktree of its own
# On a feature branch in its own worktree, `override promote` writes that
# worktree's pipeline file, so the change can be committed and opened as a
# pull request. The layer entry stays, since the dispatcher reads nothing from
# the worktree; the main checkout's file stays as it was until the branch
# merges.
must "fork a knob for the worktree case" \
  "$SPOOLWAY" pipeline override default --set implement.model=fake-wt
cp "$TRACKED" "$LIVE/tracked.before"
must "add a worktree of its own on a feature branch" \
  git worktree add -q -b feature/promote "$LIVE/wt"
says "override promote in a worktree of its own names the branch" \
  "the main checkout keeps its own copy until feature/promote merges" \
  "$SPOOLWAY" -C "$LIVE/wt" override promote default
has "the worktree's pipeline file carries the promoted value" \
  "model: fake-wt" "$LIVE/wt/$TRACKED"
works "the main checkout's pipeline file is byte-identical" \
  cmp "$TRACKED" "$LIVE/tracked.before"
says "the promote says it kept the layer entry" \
  "kept pipelines/default.yml in the layer until you drop it" \
  "$SPOOLWAY" -C "$LIVE/wt" override promote default
works "and the layer entry is still there" test -f "$LAYER"
must "clean up: drop the layer entry" "$SPOOLWAY" override drop default
must "remove the worktree" git worktree remove --force "$LIVE/wt"
must "and its branch" git branch -D feature/promote

# --------------------------------------- the promote picker fetches origin
# `promote selected` on the overrides tab opens a branch picker that fetches
# `origin` as it opens: a `fetching origin…` row while the fetch runs, then
# the branches it brought, a branch only `origin` has marked `origin`. With
# `origin` out of reach it lists the branches the last fetch saw, under rows
# giving git's reason. The fixture has no `origin`, so one is made here, and
# a branch pushed to it is forgotten locally so only the fetch brings it back.
must "a bare origin for the picker case" \
  git init -q --bare -b main "$LIVE/origin.git"
must "point origin at it" git remote add origin "$LIVE/origin.git"
must "push a branch only origin will have" \
  git push -q origin HEAD:refs/heads/feature/e2e-remote
must "forget it here, so only a fetch brings it back" \
  git update-ref -d refs/remotes/origin/feature/e2e-remote
must "fork a knob for the picker case" \
  "$SPOOLWAY" pipeline override default --set implement.model=fake-pick

# The popup's own rows in the last frame, its borders and margins taken off
# and joined with spaces, so a sentence wrapped over several rows reads as
# one. Cut at the popup's own columns: the list drawn either side of it
# shares each row.
picker_text() {
  screen_last_frame | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g' | python3 -I -c '
import sys
rows = sys.stdin.read().splitlines()
top = next(i for i, r in enumerate(rows) if "╭─ promote " in r)
left = rows[top].index("╭─ promote ")
right = rows[top].index("╮", left)
words = []
for row in rows[top + 1:]:
    cut = row[left:right + 1]
    if cut.startswith("╰"):
        break
    words.extend(cut.strip("│").split())
print(" ".join(words))
'
}
picker_says() { picker_text | grep -qF -- "$1"; }
picker_open() { screen_last_frame | grep -qF "╭─ promote "; }
# `bad`, with the popup as it was last drawn, so a failure shows what it saw.
picker_bad() { bad "$1"; picker_text | sed 's/^/        /' >&2; }

PICK_LOG="$LIVE/picker.out"
screen_start "$PICK_LOG"
# Queue tab, `4` onto the overrides tab, then `←` onto the active section,
# its cursor on the default pipeline's file.
PICK_MARK=$(wc -l < "$PICK_LOG")
screen_press 4
poll_until 10 screen_drew_since "$PICK_MARK" "[config]" || bad "the overrides tab never drew"
screen_press $'\x1b[D'
poll_until 10 screen_drew_since "$PICK_MARK" "pipelines/default.yml" || bad "the active section never drew"

PICK_MARK=$(wc -l < "$PICK_LOG")
screen_press $'o\x1b[B\r'
if poll_until 10 screen_drew_since "$PICK_MARK" "fetching origin…"; then
  ok "the picker opens on its fetching origin… row"
else
  bad "the picker opens on its fetching origin… row"
fi
if poll_until 15 picker_says "feature/e2e-remote origin"; then
  ok "and lists the branch the fetch brought, marked origin"
else
  picker_bad "and lists the branch the fetch brought, marked origin"
fi
works "a reachable origin draws no failure rows" \
  bash -c '! grep -qaF "fetch failed:" < <(tail -n "+$(($2 + 1))" "$1")' _ "$PICK_LOG" "$PICK_MARK"

# Waited for before the next key: an `o` landing within the screen's escape
# timeout of this `esc` would be read with it as one sequence.
screen_press $'\x1b'
poll_while 10 picker_open
must "point origin out of reach" git remote set-url origin "$LIVE/nowhere.git"
PICK_MARK=$(wc -l < "$PICK_LOG")
screen_press $'o\x1b[B\r'
if poll_until 10 screen_drew_since "$PICK_MARK" "fetching origin…"; then
  ok "the reopened picker waits on its fetching origin… row again"
else
  bad "the reopened picker waits on its fetching origin… row again"
fi
if poll_until 15 picker_says "showing the last fetch's branches. esc and reopen to try again."; then
  ok "an unreachable origin says the fetch failed and what is shown"
else
  picker_bad "an unreachable origin says the fetch failed and what is shown"
fi
# Not the path git names: a long one is broken across rows, which the join
# reads as two words.
works "the failure rows give git's reason" \
  picker_says "does not appear to be a git repository. showing"
works "under the words fetch failed" picker_says "fetch failed: "
works "and the list keeps the branch the last fetch saw" \
  picker_says "feature/e2e-remote origin"
screen_stop

must "clean up: drop the picker case's layer entry" "$SPOOLWAY" override drop default
must "and its origin" git remote remove origin

# ------------------------------------------- a patch that still says headless:
# `headless:` is the retired name of `hide: true`. A patch naming it is left
# out of the merge with a notice, like any key a step cannot take, so a private
# override written before the rename would quietly stop applying. `sync`
# renames it in the layer, writes only that file, and the patch applies again.
# `review` is made a command step first, since `hide:` is a command step's key.
must "review turns into a command step for the headless: case" \
  sed -i '/- id: review/,/- id: document/ {
    s/^    agent: claude/    run: echo hi/
    /^    prompt:/d
    /^    model:/d
    /^    effort:/d
    /^    session:/d
  }' "$TRACKED"
must "a hand-written patch that still says headless: on that step" \
  bash -c 'mkdir -p "$(dirname "$1")" && printf "%s\n" "# headless: true, in a comment" "steps:" "  review:" "    headless: true" "    timeout: 5m" >"$1"' _ "$LAYER"
says "the patch is left out of the merge, naming the retired key" \
  "sets \`headless:\` — the key is now \`hide:\`" \
  "$SPOOLWAY" pipeline check
cp "$LAYER" "$LIVE/layer.before"
cp "$TRACKED" "$LIVE/tracked.before-sync"

says "sync --dry-run reports the rename as a write it would make" \
  "would write" \
  "$SPOOLWAY" sync --dry-run
works "and the dry run left the patch as it was" cmp "$LAYER" "$LIVE/layer.before"

says "sync names the patch it renamed and the step" \
  "(migrated: default: \`headless:\` renamed to \`hide:\` on step review)" \
  "$SPOOLWAY" sync
works "the patch says hide: where it said headless:" \
  grep -q '^    hide: true$' "$LAYER"
works "and nothing else in the patch moved, comment and timeout included" \
  cmp "$LAYER" <(sed 's/^    headless:/    hide:/' "$LIVE/layer.before")
works "sync wrote no tracked step, since none carried the key" \
  cmp "$TRACKED" "$LIVE/tracked.before-sync"
silent_about "the patch applies again, with no override ignored" \
  "override ignored" \
  "$SPOOLWAY" pipeline check
says "and a second sync has nothing left to rename" \
  "Nothing updating." \
  "$SPOOLWAY" sync

must "clean up: drop the layer entry" \
  "$SPOOLWAY" override drop pipelines/default.yml
must "and restore the tracked step from the committed copy" \
  git checkout -- "$TRACKED"
# Not `git_clean`: the syncs above refreshed files of the checkout of their own.
works "the tracked pipeline is back as committed" git diff --quiet -- "$TRACKED"

# ----------------------------------------------- sync removes the old skill
# `spoolway-pipeline` was renamed to `spoolway-config`; a project that ran
# `install` before the rename has the old directory on disk, and `sync`
# is the one chance to clean it up without touching anything else there.
STALE=.claude/skills/spoolway-pipeline
UNRELATED=.claude/skills/a-projects-own-skill
mkdir -p "$STALE" "$UNRELATED"
echo "the old skill" > "$STALE/SKILL.md"
echo "not spoolway's" > "$UNRELATED/SKILL.md"

must "sync, to clean up the rename" "$SPOOLWAY" sync

works "the stale renamed skill is gone" test ! -e "$STALE"
works "a directory not on the retired list is untouched" \
  test -f "$UNRELATED/SKILL.md"
works "and the renamed skill itself is installed" \
  test -f .claude/skills/spoolway-config/SKILL.md

# ------------------------------------------- config set lands in the source
# A main checkout with no `.spoolway/` reads the setup in the folder its
# `source` line names, so that is the file `config set` has to change, and the
# note after it names the folder rather than a branch.
must "a worktree that will hold the setup" \
  git worktree add -q -b source-wt "$LIVE/source-wt"
SRC_WT=$(cd "$LIVE/source-wt" && pwd -P)
must "gives it the setup" cp -a .spoolway "$SRC_WT/.spoolway"
must "and takes the main checkout's own away" rm -rf .spoolway
must "reading the setup from it" "$SPOOLWAY" config source "$SRC_WT"
SET_OUT=$("$SPOOLWAY" config set dispatch.visible_lanes 5 2>&1)
if grep -qxF "  spoolway uses $SRC_WT as its setup" <<<"$SET_OUT"; then
  ok "config set in the main checkout names the source folder"
else
  bad "config set in the main checkout names the source folder"; sed 's/^/        /' <<<"$SET_OUT"
fi
has "and wrote the source's config.toml" "visible_lanes = 5" "$SRC_WT/.spoolway/config.toml"
works "and wrote no setup into the main checkout" test ! -e .spoolway
says "the value is the one the project reads" "5" "$SPOOLWAY" config get dispatch.visible_lanes
refuses "a pipeline write the source does not follow still refuses" "would land in that folder" \
  "$SPOOLWAY" pipeline promote nothing
must "an override to promote" "$SPOOLWAY" config override --set dispatch.lane_quiet=7m
says "override promote writes the source and names it" \
  "  spoolway uses $SRC_WT as its setup" "$SPOOLWAY" override promote config.toml
has "its config.toml carries the promoted key" "7m" "$SRC_WT/.spoolway/config.toml"

finish
