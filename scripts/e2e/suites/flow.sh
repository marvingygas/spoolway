#!/usr/bin/env bash
# A task's whole life, live.
#
# `SPOOLWAY_TEST_BACKEND=headless` runs lanes as real detached processes, so this
# is the pipeline actually running: queued -> implement -> review -> create-pr
# -> done, with a lane per step, a real worktree, a real pull request, and
# the archive at the end.
#
# It runs both ways. The repo is a seed rather than a project, so what a real
# model is asked for here is one small file — enough that a lane has real work
# to report on, and not so much that the suite is a benchmark of the model.
#
# covers: agents.<profile>.concurrency — one slot admits one lane and the pass says what waits
# covers: step.on_pass — the route a task took is on the record, step by step
# covers: dispatch.priority — a started group keeps a slot through a command step under reserve
# covers: dispatch.priority — an open group with no ready work of its own no longer holds slots from never-run groups
# covers: dispatch.priority — the board counts a held slot beside its cap and names the holding group in NEXT
set -uo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=../lib.sh
source "$HERE/../lib.sh"
# shellcheck source=../fixture.sh
source "$HERE/../fixture.sh"
# shellcheck source=../agents.sh
source "$HERE/../agents.sh"

LIVE=${WORK:-$(mktemp -d)}
CTL="$LIVE/ctl"

# Handing a change over means pushing it and opening a pull request, so every
# suite that drives a task to `done` needs a forge. There is no route that lands
# a change without a remote any more.
new_forge "$LIVE/forge"
install_agents "$LIVE/bin" "$CTL" "" "" "" "$FORGE"

new_repo "$LIVE/proj"
# This suite keeps the actual shipped prompts — implementer, reviewer,
# archivist — rather than `fixture.sh`'s own stand-in prompts: what it
# proves is that the shipped pipeline runs end to end on the prompts the
# product ships, not on a harness-owned substitute. Safe to do here and
# nowhere else needs it: the stand-in agents below decide what to do from
# `$SPOOLWAY_STEP` alone, never from a prompt's wording — except the
# `create-pr` role in `agents/pi`, which matches a prompt's own opening line:
# here that is the shipped prompt's `# Create PR`.
export SPOOLWAY_E2E_KEEP_SHIPPED_PROMPTS=1
configure_project plan/live
publish plan/live

has "the pipeline runs the shipped implementer prompt, not a stand-in" \
  "prompt: implementer" .spoolway/pipelines/default.yml
has "and the shipped reviewer prompt" \
  "prompt: reviewer" .spoolway/pipelines/default.yml
has "and the shipped archivist prompt" \
  "prompt: archivist" .spoolway/pipelines/default.yml

BODY="$LIVE/body.md"
task_body "$BODY"

# ------------------------------------------------------- queued to archived
# The body asks for a file of the task's own: the two side-by-side tasks below
# run at once, and this suite is about the pipeline rather than about what
# happens when two lanes want one file.
task_doc "$LIVE/land.md" land "$BODY" "group: live"
must "the task queues" "$SPOOLWAY" queue add --from "$LIVE/land.md"

if drive land gone; then ok "a task runs queued -> ... -> done and is archived"
else bad "a task runs queued -> ... -> done and is archived (stuck at \`$(stage_of land)\`)"; fi

has "its journey is in the status log" "→ \`create-pr\`" $SPOOLWAY_PROJECT_HOME/archive/land.md
if handed_over land; then ok "the change is handed over as a pushed branch and a pull request"
else bad "the change is handed over as a pushed branch and a pull request"; ls "$FORGE/prs" | sed 's/^/        /'; fi
# With no dependency, a task stacks on the plan branch it was cut from.
if stacked_on land plan/live; then ok "and its pull request targets the branch it sits on"
else bad "and its pull request targets the branch it sits on"; cat "$FORGE"/prs/[0-9]* | sed 's/^/        /'; fi

if [ -e "$SPOOLWAY_PROJECT_HOME/worktrees/task-land" ]; then bad "the task's worktree is gone after cleanup"
else ok "the task's worktree is gone after cleanup"; fi
if git rev-parse --verify -q task/land >/dev/null; then bad "the task's branch is gone after cleanup"
else ok "the task's branch is gone after cleanup"; fi
# A command-step run file leaves with the
# task: nothing routes on a run of an archived task, and a stray `.log` per
# task per step would otherwise pile up for the life of the project.
CMD_LEFT=$(ls "$SPOOLWAY_PROJECT_HOME/commands/" 2>/dev/null | grep -c '^land · ' || true)
if [ "${CMD_LEFT:-0}" -eq 0 ]; then
  ok "the archived task's command run files are reclaimed"
else
  bad "the archived task's command run files are reclaimed"
  ls "$SPOOLWAY_PROJECT_HOME/commands/" | sed 's/^/        /'
fi

# ---------------------------------------------------------- the checkout, not root
# `Repo::checkout` is where the tracked control plane is read from now — the
# worktree a lane actually runs in, not the main checkout `Repo::root` still
# names. A branch's own pipeline set proves it: give one to a branch nobody
# has queued anything on, and only that branch's own checkout sees it.
WT="$LIVE/worktrees/manual-wt"
must "cutting a worktree for the pipeline set" \
  git worktree add -q -b task/pipeline-set "$WT" plan/live
printf 'description: A pipeline only this branch has.\nsteps:\n  - id: solo\n    run: x\n    on_pass: done\n' \
  > "$WT/.spoolway/pipelines/extra.yml"
must "committing the branch's own pipeline" \
  git -C "$WT" add .spoolway/pipelines/extra.yml
must "committing the branch's own pipeline" \
  git -C "$WT" commit -qm "e2e: a pipeline only this branch has"

says "pipeline list in the worktree names its own branch's pipeline" "extra" \
  "$SPOOLWAY" -C "$WT" pipeline list
silent_about "pipeline list in the main checkout does not see it" "extra" \
  "$SPOOLWAY" pipeline list
# The description under `extra`'s name is what a person actually chooses a
# pipeline by, so `list` prints it — in prose and, as a real field, in JSON.
says "pipeline list prints extra's description under its name" \
  "A pipeline only this branch has." \
  "$SPOOLWAY" -C "$WT" pipeline list
says "--json pipeline list carries extra's description as a field" \
  '"description": "A pipeline only this branch has."' \
  "$SPOOLWAY" -C "$WT" --json pipeline list

# Which checkout answered is on the screen, but only where it is not the
# project. The line names the worktree and the branch it has out; in the main
# checkout — the directory almost every command runs in — there is no such
# line at all.
# The line shortens a path under home to `~`, exactly as the command does, so
# this matches wherever the suite's scratch directory happens to sit.
WT_SHOWN=$WT
case "$WT/" in "$HOME"/*) WT_SHOWN="~${WT#"$HOME"}" ;; esac
says "pipeline list in the worktree names the checkout it answered for" \
  "checkout: $WT_SHOWN (task/pipeline-set)" \
  "$SPOOLWAY" -C "$WT" pipeline list
silent_about "pipeline list in the main checkout names no checkout" "checkout:" \
  "$SPOOLWAY" pipeline list
# -C naming the project explicitly is still the main checkout, so still silent.
silent_about "-C naming the project itself names no checkout" "checkout:" \
  "$SPOOLWAY" -C "$LIVE" pipeline list
# --json carries the same two facts as fields rather than prose, so a script
# reads them without parsing English.
says "--json in the worktree carries the checkout as a field" \
  '"branch":"task/pipeline-set"' \
  "$SPOOLWAY" -C "$WT" --json pipeline list
silent_about "--json in the worktree prints no prose line" "checkout: " \
  "$SPOOLWAY" -C "$WT" --json pipeline list
# doctor reports on both sides at once and still says it exactly once.
if [ "$("$SPOOLWAY" -C "$WT" doctor 2>&1 | grep -c '^checkout: ')" = "1" ]; then
  ok "doctor in the worktree names the checkout exactly once"
else
  bad "doctor in the worktree names the checkout exactly once"
fi
# The queue, the lane state and the lock stay one thing across every branch in
# flight, so `-C` naming the worktree still resolves the one project and its
# one shared queue.
if [ "$("$SPOOLWAY" -C "$WT" queue list)" = "$("$SPOOLWAY" queue list)" ]; then
  ok "queue list from the worktree still names the shared queue"
else
  bad "queue list from the worktree still names the shared queue"
fi

# `pipeline check` is the command you run to find out what is wrong with a
# pipeline file, so a project file that no longer parses must not be the thing
# that stops it answering. It reads the checkout in front of it and never the
# project's routing graph — the file below is the shape that actually caused
# this, a key spelled the way it was before `task_template:`. A command that
# does route still refuses on it, as it has to.
BROKEN="$LIVE/proj/.spoolway/pipelines/broken.yml"
printf 'template: default\nsteps:\n  - id: solo\n    run: x\n    on_pass: done\n' > "$BROKEN"

works "pipeline check in the worktree survives a project file that does not parse" \
  "$SPOOLWAY" -C "$WT" pipeline check
refuses "pipeline check in the main checkout names the file that did not parse" "broken.yml" \
  "$SPOOLWAY" pipeline check
refuses "a command that routes off the project's graph still refuses" "broken.yml" \
  "$SPOOLWAY" queue list
# And in the main checkout, where the unreadable file actually is: a command
# that never routes is not stopped by it either. `stack` is the one this was
# found on — it opens a pull request and reads no graph at all — and `group
# list` stands in for it here, being the same shape with nothing to push.
works "a command that does not route survives the same file" \
  "$SPOOLWAY" group list

rm -f "$BROKEN"

# A step id past 26 characters is refused on load: a lane's herdr name is its
# step plus a task tag, and herdr refuses a name past 32 characters. 26 loads;
# 27 does not, and the refusal names the id, its length and the fix.
LONG_STEP="$LIVE/proj/.spoolway/pipelines/long-step.yml"
STEP26="$(printf 's%.0s' $(seq 1 26))"
STEP27="${STEP26}s"
printf 'steps:\n  - id: %s\n    run: x\n    on_pass: done\n' "$STEP26" > "$LONG_STEP"
works "pipeline check loads a 26-character step id" "$SPOOLWAY" pipeline check
printf 'steps:\n  - id: %s\n    run: x\n    on_pass: done\n' "$STEP27" > "$LONG_STEP"
refuses "pipeline check refuses a 27-character step id, naming the herdr limit" \
  "is 27 characters long, and the limit is 26 — a lane's herdr name is its step plus a short task tag, and herdr refuses a name past 32 characters. shorten it to 26 characters or fewer." \
  "$SPOOLWAY" pipeline check
rm -f "$LONG_STEP"

# ------------------------------------------------------------ the private layer
# A private pipeline lives under the project's home, not in any checkout, so a
# lane's worktree has to find the very same `local/` the main checkout does —
# through git's common directory, which is the part no unit test reaches with
# a real linked worktree. One private pipeline naming one private prompt, read
# from both sides.
PRIVATE_DIR="$SPOOLWAY_PROJECT_HOME/local/pipelines"
mkdir -p "$PRIVATE_DIR" "$SPOOLWAY_PROJECT_HOME/local/prompts/helper"
printf 'description: A pipeline only this machine has.\nsteps:\n  - id: solo\n    agent: pi\n    prompt: helper\n    model: %s\n    on_pass: done\n' \
  "$(local_model)" > "$PRIVATE_DIR/strict.yml"
printf '# helper\n\nYou do one small thing and report it.\n' \
  > "$SPOOLWAY_PROJECT_HOME/local/prompts/helper/PROMPT.md"

says "pipeline list marks a private pipeline and names its file" \
  "strict  private · $PRIVATE_DIR/strict.yml" \
  "$SPOOLWAY" pipeline list
says "pipeline list in a worktree finds the same private pipeline" \
  "strict  private · $PRIVATE_DIR/strict.yml" \
  "$SPOOLWAY" -C "$WT" pipeline list
says "--json pipeline list carries the private source as a field" \
  '"source": "private"' \
  "$SPOOLWAY" -C "$WT" --json pipeline list
says "pipeline show marks it the same way" \
  "private · $PRIVATE_DIR/strict.yml" \
  "$SPOOLWAY" -C "$WT" pipeline show
works "pipeline check in the main checkout reads the private prompt" \
  "$SPOOLWAY" pipeline check
works "pipeline check in a worktree reads the private prompt" \
  "$SPOOLWAY" -C "$WT" pipeline check
# And it really was read: take the prompt away and the same check refuses.
rm -rf "$SPOOLWAY_PROJECT_HOME/local/prompts/helper"
refuses "pipeline check in a worktree misses a private prompt that is gone" \
  "helper" "$SPOOLWAY" -C "$WT" pipeline check

rm -rf "$SPOOLWAY_PROJECT_HOME/local"

# ------------------------------------------------------ copy, then promote
# `pipeline copy` and `prompt copy` run from a lane's worktree have to write
# into the project's home, the one `local/` both sides read — and `pipeline
# promote` has to write a real linked worktree's own `.spoolway/` rather than
# the main checkout's, which a unit test only fakes by hand-setting
# `Repo::checkout`. The whole loop the task promised: copy both, point the
# copy at the private prompt, promote, and find the files tracked and
# `local/` empty.
LOCAL="$SPOOLWAY_PROJECT_HOME/local"
present() { if [ -e "$2" ]; then ok "$1"; else bad "$1 (no $2)"; fi; }
says "pipeline copy in a worktree writes the private pipeline" \
  "default-strict.yml" \
  "$SPOOLWAY" -C "$WT" pipeline copy default default-strict
# Named off the shipped prompts directly — `implementer` and `reviewer` —
# since this suite keeps them rather than `own_prompts`'s `builder`/`judge`.
works "prompt copy in a worktree writes the private prompt" \
  "$SPOOLWAY" -C "$WT" prompt copy implementer implementer-strict
has "the copied pipeline lands in the project's home, not the worktree" \
  "steps:" "$LOCAL/pipelines/default-strict.yml"
present "so does its task skeleton" "$LOCAL/templates/tasks/default-strict.md"
present "and the copied prompt" "$LOCAL/prompts/implementer-strict/PROMPT.md"
refuses "pipeline copy refuses a name that is already private" "already exists" \
  "$SPOOLWAY" pipeline copy default default-strict
refuses "prompt copy refuses a name that is already tracked" "already exists" \
  "$SPOOLWAY" prompt copy implementer reviewer

sed -i 's/^\([[:space:]]*prompt:[[:space:]]*\)implementer[[:space:]]*$/\1implementer-strict/' \
  "$LOCAL/pipelines/default-strict.yml"
has "the private pipeline now names the private prompt" \
  "prompt: implementer-strict" "$LOCAL/pipelines/default-strict.yml"

# $WT is a worktree on its own branch with its own `.spoolway/`, so promote
# writes its copy there, leaves the main checkout alone, and says so.
says "pipeline promote in a worktree says the main checkout runs without the files" \
  "the main checkout runs without these files until task/pipeline-set merges" \
  "$SPOOLWAY" -C "$WT" pipeline promote default-strict
present "the promoted pipeline lands in the worktree's own .spoolway/" \
  "$WT/.spoolway/pipelines/default-strict.yml"
present "and so does the private prompt it names" \
  "$WT/.spoolway/prompts/implementer-strict/PROMPT.md"
if [ -e .spoolway/pipelines/default-strict.yml ]; then
  bad "the main checkout's pipelines are untouched by a worktree promote"
else ok "the main checkout's pipelines are untouched by a worktree promote"; fi
# Put the private copy back for the main-checkout promote below.
rm -rf "$WT/.spoolway/pipelines/default-strict.yml" "$WT/.spoolway/prompts/implementer-strict" \
  "$WT/.spoolway/templates/tasks/default-strict.md"
must "copying the pipeline private again" \
  "$SPOOLWAY" -C "$WT" pipeline copy default default-strict
must "copying the prompt private again" \
  "$SPOOLWAY" -C "$WT" prompt copy implementer implementer-strict
sed -i 's/^\([[:space:]]*prompt:[[:space:]]*\)implementer[[:space:]]*$/\1implementer-strict/' \
  "$LOCAL/pipelines/default-strict.yml"

says "pipeline promote in the main checkout moves the pipeline" \
  "moved" \
  "$SPOOLWAY" pipeline promote default-strict
has "the promoted pipeline is tracked" \
  "prompt: implementer-strict" ".spoolway/pipelines/default-strict.yml"
present "the private prompt it names came with it" ".spoolway/prompts/implementer-strict/PROMPT.md"
present "so did its skeleton" ".spoolway/templates/tasks/default-strict.md"
LEFT=$(find "$LOCAL" -type f 2>/dev/null | wc -l)
if [ "$LEFT" -eq 0 ]; then ok "local/ holds nothing after the promote"
else bad "local/ holds nothing after the promote"; find "$LOCAL" -type f | sed 's/^/        /'; fi
works "the promoted pipeline checks clean" "$SPOOLWAY" pipeline check
# Nothing is committed: the promote is the person's change to stage.
says "the promote is left uncommitted" "default-strict.yml" git status --porcelain --untracked-files=all

rm -rf .spoolway/pipelines/default-strict.yml .spoolway/prompts/implementer-strict \
  .spoolway/templates/tasks/default-strict.md "$LOCAL"

must "removing the worktree" git worktree remove --force "$WT"
must "removing its branch" git branch -D task/pipeline-set

# -------------------------------------------------------------- the transcript
# With no pane to attach to, a lane's log is the only account of what it did —
# `spoolway lane` must serve it even after the lane itself is long gone.
says "a lane's transcript outlives it" "stand-in argv" "$SPOOLWAY" lane "land · review"
# The pane a transcript is headed by is labelled with the lane's own name
# (`<task> · <step>`, acceptance criterion 6) rather than the prompt.
says "and is headed by the turn and the lane's own name" "=== turn 1 (land · implement) ===" \
  "$SPOOLWAY" lane "land · implement"

# -------------------------------------------------------- a routine copy's lane
# A copy of a routine is named for the routine on the board, so its lane reads
# `<routine> · <step>`, while the pid, exit and log files stay keyed by the
# numbered id. `queue add` refuses `routine:`, so the copy is queued as an
# ordinary task and given the key in its queue file while no dispatcher runs.
dispatcher_stop
queue_copy() {
  task_doc "$LIVE/$1.md" "$1" "$BODY" "group: relcopies"
  "$SPOOLWAY" queue add --from "$LIVE/$1.md" >/dev/null || return 1
  sed -i "0,/^id: $1\$/s//id: $1\nroutine: rel/" "$SPOOLWAY_PROJECT_HOME/queue/$1.md"
  grep -qx 'routine: rel' "$SPOOLWAY_PROJECT_HOME/queue/$1.md"
}
must "a first copy of the routine, queued" queue_copy rel-1
if drive rel-1 gone; then ok "a routine copy runs to the end"
else bad "a routine copy runs to the end (stuck at \`$(stage_of rel-1)\`)"; fi
if grep -qF "started rel · implement" "$E2E_DISPATCH_LOG"; then ok "its lane is named for the routine"
else bad "its lane is named for the routine"; grep 'started' "$E2E_DISPATCH_LOG" | tail -5 | sed 's/^/        /'; fi
if grep -qF "started rel-1 · implement" "$E2E_DISPATCH_LOG"; then bad "and not for the numbered id"
else ok "and not for the numbered id"; fi
# The routine name finds only a live copy, so once the copy is gone the
# transcript is read by the numbered id it was queued under, and is headed by
# the routine's name.
says "spoolway lane reads its transcript by the numbered id, headed by the routine" \
  "=== turn 1 (rel · implement) ===" "$SPOOLWAY" lane "rel-1 · implement"
present "its log is keyed by the numbered id" "$SPOOLWAY_PROJECT_HOME/headless/logs/rel-1 · implement.log"

# A second copy, once the first has left the queue, starts with a log of its own.
dispatcher_stop
must "a second copy of the routine, queued" queue_copy rel-2
if drive rel-2 gone; then ok "the next copy runs to the end"
else bad "the next copy runs to the end (stuck at \`$(stage_of rel-2)\`)"; fi
present "the next copy keeps a log of its own" "$SPOOLWAY_PROJECT_HOME/headless/logs/rel-2 · implement.log"
if [ "$(grep -c '=== turn' "$SPOOLWAY_PROJECT_HOME/headless/logs/rel-1 · implement.log")" -eq 1 ]; then
  ok "and the first copy's log gained nothing from it"
else bad "and the first copy's log gained nothing from it"; fi

# ------------------------------------------------------ the compaction threshold
# A model's `compact_ctx` reaches its claude lanes as an environment variable.
# `land` ran above on a model that sets none, so its reviewer saw nothing; a
# second task, run after the key is set on that model, sees the percentage.
says "a claude lane on a model with no compact_ctx has no compaction variable" \
  "stand-in compact: unset" "$SPOOLWAY" lane "land · review"
must "a compaction threshold on the cloud model" \
  "$SPOOLWAY" config set models.fake-cloud.compact_ctx 30
task_doc "$LIVE/compacts.md" compacts "$BODY" "group: compacts"
must "a task queued after it" "$SPOOLWAY" queue add --from "$LIVE/compacts.md"
if drive compacts gone; then ok "a task on a model with compact_ctx runs to the end"
else bad "a task on a model with compact_ctx runs to the end (stuck at \`$(stage_of compacts)\`)"; fi
says "a claude lane on that model has the percentage in its environment" \
  "stand-in compact: 30" "$SPOOLWAY" lane "compacts · review"

# A profile that blocks at or below its model's compaction threshold would stop
# every lane before it compacted. Doctor says so, and the dispatcher leaves the
# step unstarted: the task's pi `implement` step runs, and its claude `review`
# step waits. Compaction goes back below block afterwards, and the task then
# runs to the end, so the refusal is shown to be the only thing holding it.
must "a block ceiling on the claude agent" \
  "$SPOOLWAY" config set agents.claude.session_blocked_ctx 40
must "a compaction threshold above it" \
  "$SPOOLWAY" config set models.fake-cloud.compact_ctx 50
says "doctor refuses a step blocked before it compacts" \
  "session_blocked_ctx = 40 is at or below models.\"fake-cloud\".compact_ctx = 50" \
  "$SPOOLWAY" doctor
task_doc "$LIVE/blocked-first.md" blocked-first "$BODY" "group: blocked-first"
must "a task queued under it" "$SPOOLWAY" queue add --from "$LIVE/blocked-first.md"
dispatcher_restart
if wait_for_text 60 "$E2E_DISPATCH_LOG" "session_blocked_ctx = 40 is at or below"; then
  ok "the dispatcher says why the step cannot start"
else
  bad "the dispatcher says why the step cannot start"
  tail -20 "$E2E_DISPATCH_LOG" | sed 's/^/        /'
fi
if grep -qF "started blocked-first · review" "$E2E_DISPATCH_LOG"; then
  bad "no lane starts for the step that would be blocked before it compacts"
else ok "no lane starts for the step that would be blocked before it compacts"; fi
must "compaction back below block" \
  "$SPOOLWAY" config set models.fake-cloud.compact_ctx 30
if drive blocked-first gone; then ok "the task runs to the end once compaction sits below block"
else bad "the task runs to the end once compaction sits below block (stuck at \`$(stage_of blocked-first)\`)"; fi

# --------------------------------------------------------------- the slot counter
# One local slot, two runnable tasks: exactly one lane starts and the pass says
# what the other is waiting for.
must "one slot" "$SPOOLWAY" config set agents.pi.concurrency 1
# Both queued against a stopped dispatcher, so the pass that starts the first
# is the same pass that finds the second runnable and has nowhere to put it.
# Queued one at a time under a running one, the first could be started, done
# and out of the way before the second existed — and a slot nothing is
# contending for is not a slot counter under test.
#
# Two groups, one task each: a group is one chain, so two tasks with no order
# between them are two groups side by side, never two roots of one.
dispatcher_stop
task_doc "$LIVE/par-one.md" par-one "$BODY" "group: par-one"
must "a first task, a group of its own"  "$SPOOLWAY" queue add --from "$LIVE/par-one.md"
task_doc "$LIVE/par-two.md" par-two "$BODY" "group: par-two"
must "a second task, beside it in another group" "$SPOOLWAY" queue add --from "$LIVE/par-two.md"
dispatcher_start
if wait_for_text 30 "$E2E_DISPATCH_LOG" "waiting for a \`pi\` slot"; then
  ok "one slot admits one lane and says so"
else
  bad "one slot admits one lane and says so"
  tail -20 "$E2E_DISPATCH_LOG" | sed 's/^/        /'
fi
must "two slots again" "$SPOOLWAY" config set agents.pi.concurrency 2
# The next pass reads the two slots on its own; the restart is so that no
# pass already under way on one slot is still running when the drives below
# start counting.
dispatcher_restart
# Those two `config set`s edited `.spoolway/config.toml` in the base checkout.
# Nothing merges into it any more, but a task cut from it afterwards would
# inherit an uncommitted change nobody put in its diff — so the suite that made
# the edit commits it.
# Nothing to commit where the slot count came back to what it started as, which
# is the mock configuration exactly — so this asks git whether there is.
must "staging the slot change" git add .spoolway/config.toml
git diff --cached --quiet .spoolway/config.toml \
  || must "committing the slot change" git commit -qm "e2e: back to two slots"

if drive par-one gone 180 && drive par-two gone 180; then
  ok "both side-by-side tasks land once the slot frees"
else
  bad "both side-by-side tasks land once the slot frees"
fi

# ------------------------------------------------- the group gate ranks, it does not reserve
# `dispatch.priority = "group"` — the shipped default, unchanged above — used
# to drop a never-run group's candidates outright while some other group was
# already open, whether or not that open group had any ready work of its own.
# Three slots: `gate-chain`'s own task is started first, so its group is
# genuinely open — past `queued` — before either never-run group is even in
# the queue; only then are the other two queued, against a dispatcher already
# up. The old code would have left their two slots idle for as long as
# `gate-chain` stayed open; this one fills them the very next pass.
#
# What says a task started is the dispatcher's own `started <task> · <step>`
# line, not a live lane pid. A pass that moves a row now runs the next one at
# once instead of waiting, so a stand-in's whole turn — and every step after
# it — can fit between two polls of `headless/<lane>.pid`: `lane_pid` answers
# about a lane that is *running*, and these three lanes are never reliably
# caught running. The suites that do hold a pid (`disaster`, `board-pause`,
# `queue-unqueue`) all drive a lane made to hang on purpose. The log line is
# the durable record of the same fact each check here is actually about.
must "three slots" "$SPOOLWAY" config set agents.pi.concurrency 3
dispatcher_stop
task_doc "$LIVE/chain-a.md" chain-a "$BODY" "group: gate-chain"
task_doc "$LIVE/chain-b.md" chain-b "$BODY" "group: gate-chain" \
  "depends_on: [chain-a]"
must "the chain's first task" "$SPOOLWAY" queue add --from "$LIVE/chain-a.md"
must "the chain's second task, not yet ready" "$SPOOLWAY" queue add --from "$LIVE/chain-b.md"
dispatcher_start

if wait_for_text 30 "$E2E_DISPATCH_LOG" "started chain-a · implement"; then
  ok "the chain's own task starts and its group counts as open"
else
  bad "the chain's own task starts and its group counts as open"
  tail -20 "$E2E_DISPATCH_LOG" | sed 's/^/        /'
fi

# Queued only now, against the dispatcher that already has `gate-chain` open
# and nothing else of it ready — `chain-b` is still waiting on `chain-a`.
task_doc "$LIVE/gate-untouched-a.md" gate-untouched-a "$BODY" \
  "group: gate-untouched-a"
must "a never-run group of its own" "$SPOOLWAY" queue add --from "$LIVE/gate-untouched-a.md"
task_doc "$LIVE/gate-untouched-b.md" gate-untouched-b "$BODY" \
  "group: gate-untouched-b"
must "a second never-run group" "$SPOOLWAY" queue add --from "$LIVE/gate-untouched-b.md"

if wait_for_text 30 "$E2E_DISPATCH_LOG" "started gate-untouched-a · implement" \
  && wait_for_text 30 "$E2E_DISPATCH_LOG" "started gate-untouched-b · implement"; then
  ok "both never-run groups start anyway, on the two slots gate-chain left free"
else
  bad "both never-run groups start anyway, on the two slots gate-chain left free"
  tail -20 "$E2E_DISPATCH_LOG" | sed 's/^/        /'
fi

must "back to two slots" "$SPOOLWAY" config set agents.pi.concurrency 2
dispatcher_restart
must "staging the slot change" git add .spoolway/config.toml
git diff --cached --quiet .spoolway/config.toml \
  || must "committing the slot change" git commit -qm "e2e: back to two slots, again"

if drive chain-a gone 180 && drive chain-b gone 180 \
  && drive gate-untouched-a gone 180 && drive gate-untouched-b gone 180; then
  ok "the chain runs to its real end and both never-run groups land"
else
  bad "the chain runs to its real end and both never-run groups land"
fi

# ------------------------------------------- reserve keeps a started group's slot
# `dispatch.priority = "reserve"`: a group that has started keeps one slot
# away from groups that have never run, even while its task sits on a command
# step, which takes no agent slot. One slot, so the keep-out is the only thing
# that can stop the latecomer: `held`'s task is on a twenty-second command step
# when `late` is queued, and `late` must wait out the command and `held`'s
# agent step rather than take the free slot. `held` is the first to start its
# agent step; `late` follows only once that lane has finished.
must "one slot" "$SPOOLWAY" config set agents.pi.concurrency 1
must "reserve a slot for a started group" "$SPOOLWAY" config set dispatch.priority reserve
mkdir -p "$SPOOLWAY_PROJECT_HOME/local/pipelines" "$SPOOLWAY_PROJECT_HOME/local/prompts/helper"
printf 'description: A command step, then an agent step.\nsteps:\n  - id: wait\n    run: sleep 20\n    on_pass: finish\n  - id: finish\n    agent: pi\n    prompt: helper\n    model: %s\n    on_pass: done\n' \
  "$(local_model)" > "$SPOOLWAY_PROJECT_HOME/local/pipelines/holding.yml"
printf '# helper\n\nYou do one small thing and report it.\n' \
  > "$SPOOLWAY_PROJECT_HOME/local/prompts/helper/PROMPT.md"
dispatcher_stop
task_doc "$LIVE/held.md" held "$BODY" "group: held-group" "pipeline: holding"
must "the group that will hold" "$SPOOLWAY" queue add --from "$LIVE/held.md"
dispatcher_start

held_on_command() { [ "$(stage_of held)" = wait ]; }
if poll_until 30 held_on_command; then
  ok "the holding group's task reaches its command step"
else
  bad "the holding group's task reaches its command step (at \`$(stage_of held)\`)"
fi

task_doc "$LIVE/late.md" late "$BODY" "group: late-group"
must "a never-run group, queued behind it" "$SPOOLWAY" queue add --from "$LIVE/late.md"

if wait_for_text 30 "$E2E_DISPATCH_LOG" "late: waiting for a \`pi\` slot held for group \`held-group\`"; then
  ok "a free slot is kept from the never-run group, and the pass names the holder"
else
  bad "a free slot is kept from the never-run group, and the pass names the holder"
  tail -20 "$E2E_DISPATCH_LOG" | sed 's/^/        /'
fi
# The board says the same thing the pass does. Its footer counts the hold
# beside the cap, on its one slots row, and `late`'s NEXT names the group that holds the slot. A
# board of its own takes the dispatcher over for the look, since the screen
# stops the resident one on opening: `held`'s command step is a detached
# process and `held`'s lane is a task on disk, so the hold outlives the swap.
# The wording is read off the last frame with its colour codes taken out.
screen_start "$LIVE/board.out"
screen_dispatch
board_text() { screen_last_frame | sed -e 's/\x1b\[[0-9;?]*[a-zA-Z]//g'; }
board_says_hold() {
  local frame
  frame=$(board_text)
  grep -qE 'slots .*pi [0-9]+/1 \(1 held\)' <<<"$frame" \
    && grep -qF 'pi slot held for group held-group' <<<"$frame"
}
if poll_until 30 board_says_hold; then
  ok "the board counts the held slot in the footer and names the holding group in NEXT"
else
  bad "the board counts the held slot in the footer and names the holding group in NEXT"
  board_text | sed 's/^/        /'
fi
screen_stop
dispatcher_start

if wait_for_text 60 "$E2E_DISPATCH_LOG" "started held · finish" \
  && wait_for_text 60 "$E2E_DISPATCH_LOG" "started late · implement"; then
  ok "the holder runs its agent step, and the never-run group starts"
else
  bad "the holder runs its agent step, and the never-run group starts"
  tail -20 "$E2E_DISPATCH_LOG" | sed 's/^/        /'
fi
# The order is the point: a hold that lapsed during the command would let
# `late` start first, and both lines would still appear.
held_line=$(grep -nF "started held · finish" "$E2E_DISPATCH_LOG" | head -1 | cut -d: -f1)
late_line=$(grep -nF "started late · implement" "$E2E_DISPATCH_LOG" | head -1 | cut -d: -f1)
if [ -n "$held_line" ] && [ -n "$late_line" ] && [ "$held_line" -lt "$late_line" ]; then
  ok "the never-run group starts only after the holder's agent step has"
else
  bad "the never-run group starts only after the holder's agent step has (held at line ${held_line:-none}, late at ${late_line:-none})"
fi

# Back to the shipped defaults for the scenarios below.
must "back to group priority" "$SPOOLWAY" config set dispatch.priority group
must "back to two slots" "$SPOOLWAY" config set agents.pi.concurrency 2
dispatcher_restart
if drive held gone 180 && drive late gone 180; then
  ok "both groups land"
else
  bad "both groups land"
fi
rm -rf "$SPOOLWAY_PROJECT_HOME/local"

# --------------------------------------------------- blocked has one turn, not a loop
#
# No `covers:` tag of its own — CLI behaviour the map has no row for, same as
# the checkout scenario above. `--pause` (and, for the old habit, `--fail` or
# `--block`) reported from `blocked` has nowhere to go but `paused`: no real
# lane is needed to prove it, the same as `warmth.sh`'s own hand-blocked
# scenario proves the other road out of a block without spending one.
for outcome in pause block; do
  task="stuck-$outcome"
  {
    echo "---"
    echo "id: $task"
    echo "title: stuck, blocked by hand ($outcome)"
    echo "stage: blocked"
    echo "blocked_from: implement"
    echo "pipeline: default"
    echo
    echo "---"
    printf '## Goal\n\nAdd `notes/%s.md`.\n\n## Non-goals\n\nOut of scope.\n\n## Acceptance criteria\n\n- `notes/%s.md` exists.\n' \
      "$task" "$task"
  } > "$SPOOLWAY_PROJECT_HOME/queue/$task.md"

  # Every run staffs `blocked`, so the row names `blocked` itself, and its
  # `state` is queued: it waits for the unblocker lane to start.
  if "$SPOOLWAY" queue list --json | jq -e --arg id "$task" \
    '.tasks[] | select(.id == $id) | .stage == "blocked" and .state == "queued"' >/dev/null
  then ok "queue list names blocked as the step a staffed block waits on, with state queued"
  else bad "queue list names blocked as the step a staffed block waits on, with state queued"
    "$SPOOLWAY" queue list --json | sed 's/^/        /'; fi

  OUT=$("$SPOOLWAY" report "$task" --"$outcome" -m "only the owner can clear this" 2>&1)
  if [ $? -eq 0 ]; then ok "reporting --$outcome from blocked"
  else bad "reporting --$outcome from blocked"; sed 's/^/        /' <<<"$OUT"; fi
  if grep -qF "nothing here could clear it" <<<"$OUT"; then
    ok "--$outcome from blocked says why it went to \`paused\`"
  else
    bad "--$outcome from blocked says why it went to \`paused\`"; sed 's/^/        /' <<<"$OUT"
  fi

  if [ "$(stage_of "$task")" = paused ]; then
    ok "--$outcome from blocked lands on \`paused\`, not back on \`blocked\`"
  else
    bad "--$outcome from blocked lands on \`paused\` (at \`$(stage_of "$task")\`)"
  fi
  has "paused_at names the step it originally blocked on" "paused_at: implement" \
    "$SPOOLWAY_PROJECT_HOME/queue/$task.md"
  has "blocked_from survives the pause, naming the step to hand back to" \
    "blocked_from: implement" "$SPOOLWAY_PROJECT_HOME/queue/$task.md"
  # `blocked` itself paused it, so that is the step the row names, though
  # `paused_at` still names the step that first blocked.
  if "$SPOOLWAY" queue list --json | jq -e --arg id "$task" \
    '.tasks[] | select(.id == $id) | .stage == "blocked" and .state == "paused"' >/dev/null
  then ok "queue list names blocked as the step a --$outcome from blocked came from"
  else bad "queue list names blocked as the step a --$outcome from blocked came from"
    "$SPOOLWAY" queue list --json | sed 's/^/        /'; fi
done

# And resuming either one hands the task back to the step it blocked on —
# `implement` itself, to run again — never past it to `implement`'s own
# `on_pass`: only a `--pass` from `blocked` takes the unblocker at its word.
must "resuming the paused task" "$SPOOLWAY" resume stuck-pause
if [ "$(stage_of stuck-pause)" = implement ]; then
  ok "resuming a pause from \`blocked\` hands the task back to where it blocked"
else
  bad "resuming a pause from \`blocked\` hands the task back to where it blocked (at \`$(stage_of stuck-pause)\`)"
fi
rm -f "$SPOOLWAY_PROJECT_HOME/queue/stuck-pause.md" "$SPOOLWAY_PROJECT_HOME/queue/stuck-block.md"

# ------------------------------------- unqueue keeps the start branch a person chose
# A person builds on a colleague's branch with `starts_from:`. The cut stamps
# that field with the branch it used, which looks the same as the person's own
# value, so unqueue used to drop both and the redo was cut from `base`. The
# first cut now keeps the person's value apart, and unqueue writes it back. A task
# queued with no `starts_from:` has none to give back, whatever the cut stamped.
echo hang > "$CTL/sf-given"
echo hang > "$CTL/sf-plain"
must "a colleague's branch to build on" git branch feature-x plan/live
must "and it is on the remote" git push -q origin feature-x
task_doc "$LIVE/sf-given.md" sf-given "$BODY" "group: sf-given" \
  "starts_from: feature-x"
must "a task that names that branch queues" \
  "$SPOOLWAY" queue add --from "$LIVE/sf-given.md"
task_doc "$LIVE/sf-plain.md" sf-plain "$BODY" "group: sf-plain"
must "a task that names none queues" \
  "$SPOOLWAY" queue add --from "$LIVE/sf-plain.md"
if drive sf-given implement 120 && drive sf-plain implement 120; then
  ok "both reach implement and sit there"
else
  bad "both reach implement and sit there (at \`$(stage_of sf-given)\` and \`$(stage_of sf-plain)\`)"
fi
must "the task that named a branch is paused" "$SPOOLWAY" queue pause sf-given
must "and so is the other" "$SPOOLWAY" queue pause sf-plain
if drive sf-given paused 60 && drive sf-plain paused 60; then
  ok "both stop with their checkouts kept"
else
  bad "both stop with their checkouts kept"
fi
must "the cut one is unqueued" "$SPOOLWAY" queue unqueue sf-given
must "and so is the other" "$SPOOLWAY" queue unqueue sf-plain
has "the pending copy still builds on the branch the person named" \
  "starts_from: feature-x" "$SPOOLWAY_PROJECT_HOME/pending/sf-given.md"
lacks "a start the cut stamped on a task that named none is not carried back" \
  "starts_from" "$SPOOLWAY_PROJECT_HOME/pending/sf-plain.md"
lacks "the key that remembered it is gone from the pending copy" \
  "starts_from_given" "$SPOOLWAY_PROJECT_HOME/pending/sf-given.md"
# A dry run, because the dispatcher is still up and would cut a task actually
# queued before any unqueue could take it back.
must "the pending copy would queue again" \
  "$SPOOLWAY" queue add --dry-run --from "$SPOOLWAY_PROJECT_HOME/pending/sf-given.md"

# ------------------------------------- a task run under a source folder's setup
# Adopting a project: the main checkout carries no `.spoolway/`, a `source`
# line in the project's `project.toml` names a folder that does, and a task is
# cut from a base that has none either. The lane's worktree then has no setup
# to read, so `report` and every step's own commands depend on the lane
# reading the setup its dispatcher runs on.
dispatcher_stop
ADOPT_SRC="$LIVE/adopt-source"
ADOPT_ASIDE="$LIVE/adopt-aside"
must "keeping the main checkout's setup as it stands" cp -a .spoolway "$ADOPT_ASIDE"
must "making a folder that holds the only setup" mkdir -p "$ADOPT_SRC"
must "giving it a copy of the setup" cp -a .spoolway "$ADOPT_SRC/.spoolway"
# A step the source's pipeline runs after `implement`, in the lane's worktree:
# it gives that worktree a `.spoolway/` of its own with another config value,
# as a task whose branch edits the setup has, and prints what `config get`
# answers there. The lane must read the dispatcher's setup, not that copy.
ADOPT_PROBE="$LIVE/adopt-probe.txt"
cat > "$LIVE/adopt-probe.sh" <<PROBE_SH
#!/usr/bin/env bash
mkdir -p .spoolway
printf '[dispatch]\nlane_quiet = "77m"\n' > .spoolway/config.toml
echo "config: \$("$SPOOLWAY" config get dispatch.lane_quiet 2>&1 | grep -v '^checkout: ')" > "$ADOPT_PROBE"
rm -rf .spoolway
PROBE_SH
chmod +x "$LIVE/adopt-probe.sh"
sed -i "0,/^    on_pass: review\$/s//    on_pass: probe/" "$ADOPT_SRC/.spoolway/pipelines/default.yml"
cat >> "$ADOPT_SRC/.spoolway/pipelines/default.yml" <<YML

  - id: probe
    description: Prints what a lane reads once its worktree carries a setup of its own.
    run: $LIVE/adopt-probe.sh
    on_pass: review
YML
must "the main checkout leaves the branch that carries .spoolway/" \
  git checkout -q -f -b adopt-base "$(git rev-list --max-parents=0 HEAD | tail -1)"
rm -rf .spoolway
must "the base is pushed, as the pull request's target" git push -q -u origin adopt-base
if git ls-tree --name-only adopt-base | grep -qx '.spoolway'; then
  bad "the task's base carries no .spoolway/"
else ok "the task's base carries no .spoolway/"; fi
must "naming the folder in project.toml by hand" \
  bash -c 'printf "source = \"%s\"\n" "$1" >> "$2/project.toml"' _ "$ADOPT_SRC" "$SPOOLWAY_PROJECT_HOME"

task_doc "$LIVE/adopt.md" adopt "$BODY" "group: adopt"
must "the task queues" "$SPOOLWAY" queue add --from "$LIVE/adopt.md"
if drive adopt gone; then
  ok "a task runs queued -> ... -> done under a source folder's setup, from a base with no .spoolway/"
else
  bad "a task runs queued -> ... -> done under a source folder's setup, from a base with no .spoolway/ (stuck at \`$(stage_of adopt)\`)"
fi
dispatcher_stop
has "its journey is in the status log" "→ \`create-pr\`" $SPOOLWAY_PROJECT_HOME/archive/adopt.md
has "a lane whose worktree carries its own setup still reads the dispatcher's" "config: 1s" "$ADOPT_PROBE"
if handed_over adopt; then ok "and the change is handed over as a pushed branch and a pull request"
else bad "and the change is handed over as a pushed branch and a pull request"; fi
if stacked_on adopt adopt-base; then ok "and its pull request targets the base it was cut from"
else bad "and its pull request targets the base it was cut from"; fi
if [ -e .spoolway ]; then bad "the main checkout still has no .spoolway/ of its own"
else ok "the main checkout still has no .spoolway/ of its own"; fi

# Forced: the sections above leave `.spoolway/` edited and uncommitted, and the
# copies taken just above are what carry those edits back.
must "the branch that carries .spoolway/ is checked out again" git checkout -q -f plan/live
must "and its setup is back as it was" bash -c 'rm -rf .spoolway && cp -a "$1" .spoolway' _ "$ADOPT_ASIDE"
rm -rf "$ADOPT_ASIDE" "$ADOPT_SRC"

finish
