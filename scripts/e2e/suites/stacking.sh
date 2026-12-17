#!/usr/bin/env bash
# A stack, actually built.
#
# `handover` (a command step, `run: spoolway stack`) is never mocked — it is
# the real command, run for real against a real bare-repo forge. For a task
# with no dependency that is enough: `spoolway stack` commits, squashes,
# pushes and opens the pull request, and `base` below hands its own change
# over this way, with nothing standing in for it. `top` depends on `base`,
# and a dependent has one more thing to do — register itself in the pull
# request's stack — which needs `gh api` against a real github.com remote.
# This forge is a bare repo on disk, not github.com, so that one call always
# refuses, after everything else `spoolway stack` does has already
# succeeded. Its `on_fail` is `blocked` now, with no second, LLM-run step
# behind it to reconcile what refused: `spoolway stack` already did every
# bit of real work it could, and what is left is a person's call. Two
# chained tasks: `base` depends on nothing, `top` depends on `base`. What has
# to be true at the end is one fact with two halves, and only both together
# mean anything:
#
#   1. `top`'s pull request *targets* `task/base`, not `base`'s own `base:`
#   2. `top`'s branch *contains* `base`'s commits
#
# Both halves are facts of the cut, not something built afterwards. A
# dependent's worktree is cut straight from its dependency's branch — see
# `src/dispatch.rs`'s `ensure_workspace` — so `top` sits on top of `base` the
# moment it exists, and `base`'s branch is kept alive as long as anything
# queued still names it, exactly so `top` has it to be cut from. `spoolway
# stack` finds nothing left to rebase because of that, not because anything
# reconciled it after the fact; this suite checks both halves are already
# true well before `top`'s own `handover` runs, and again once it has.
#
# Nothing in spoolway's git plumbing knows about pull requests or targets.
# The chain is `depends_on`, written by the plan skill; the target is
# `spoolway stack`'s own, read out of the task file's `starts_from` — the fact
# of the cut `depends_on` produced, not `depends_on` itself. Swapping the
# mock for one that opens flat pull requests should fail exactly the two
# `stacked_on`/ancestry checks below and nothing else in the suite.
#
# The chain is also what `last:` is about, so the second half of this suite adds
# a step carrying it and asks which of the two tasks actually ran the command.
# covers: step.last — the highest task in a chain whose pipeline has a last: step runs it; the tasks below walk past without starting the command
#
# `first:` asks the opposite question of the same chain, read off a task's own
# `depends_on` rather than the graph: the bottom of the stack declares none, so
# it is the root and runs a step carrying `first:`; the task above it declares
# one and walks past.
# covers: step.first — only a chain's declared root runs it; a dependent walks past without starting the command
#
# Last, a pending chain head is stacked onto a queued group from the queue
# tab's options menu, through edit depends on, and its file checked.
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

new_forge "$LIVE/forge"
install_agents "$LIVE/bin" "$CTL" "" "" "" "$FORGE"

new_repo "$LIVE/proj"
configure_project plan/live
# This suite is about what `spoolway stack` does, so its pipelines end the way a
# project's that kept the old `handover` step do.
stack_handover
# A pipeline whose `handover` carries `last:`, copied before the steps below
# are appended to `default`: a chain on it hands over once, from its tip, and
# the tasks beneath walk past `handover` to `done` with commits and no pull
# request. See "a chain that walks past" at the end of the chain sections.
cp .spoolway/pipelines/default.yml .spoolway/pipelines/walk.yml
sed -i '/^  - id: handover$/,$s/^    hide: true$/    hide: true\n    last: true/' .spoolway/pipelines/walk.yml
# One step after `handover` that waits for a file, so the tip can be held
# there with `handover`'s own log still on disk: the log is deleted when the
# task reaches `done`. It carries `last:` too, so the parents walk past it.
SEAL_GATE="$PWD/.seal-gate"
sed -i '/^  - id: handover$/,$s/^    on_pass: done$/    on_pass: seal/' .spoolway/pipelines/walk.yml
cat >> .spoolway/pipelines/walk.yml <<TAIL
  - id: seal
    description: Ends the walking chain after its handover.
    run: while [ ! -e $SEAL_GATE ]; do sleep 0.2; done
    hide: true
    last: true
    on_pass: done
TAIL
publish plan/live

# ------------------------------------------------------- a step the stack runs once
# A command step carrying `last:`, between `review` and `document`. It appends a
# line to a file in the control plane rather than in a worktree, so what it
# writes outlives the worktree cleanup that archives each task — and the file
# is then the whole question: one line for a two-task chain, not two, and that
# line naming the task at the top of it.
#
# The line is `$SPOOLWAY_TASK` rather than a bare `ran` because *which* task
# wrote it is what this suite is about, and the count alone could only be read
# while nothing else was running. Nothing stands still for that any more: the
# dispatcher wakes on a change instead of waiting out its interval, so `base`
# being archived and `top` running this step to the end are one moment, not
# two, however early the read is taken.
#
# The `0,/…/` range keeps the rewiring to the first match, which is `review`'s
# `on_pass: document`, not the `on_pass: document` in the step appended just
# above it.
RUNS="$LIVE/proj/suite-runs.txt"
{
  printf '\n  - id: suite\n'
  printf '    description: A stand-in for a check the whole stack needs once.\n'
  printf '    run: echo "$SPOOLWAY_TASK" >> "$SPOOLWAY_REPO/suite-runs.txt"\n'
  printf '    last: true\n'
  printf '    on_pass: document\n    on_fail: blocked\n'
} >> .spoolway/pipelines/default.yml
sed -i "0,/^    on_pass: document\$/s//    on_pass: suite/" .spoolway/pipelines/default.yml

# ------------------------------------------------------- a step the root runs once
# A command step carrying `first:`, between `implement` and `review`. Same
# technique as `suite` above — one line per real run, in the control plane so
# it outlives the worktree it ran in — but bound to a task's own `depends_on`
# rather than to what is still open above it: the bottom of the stack declares
# none and runs this for real, and the task above it declares one and walks
# past without starting the command at all.
BOOT="$LIVE/proj/bootstrap-runs.txt"
{
  printf '\n  - id: bootstrap\n'
  printf "    description: A stand-in for setup work only a chain's root does once.\n"
  printf '    run: echo "$SPOOLWAY_TASK" >> "$SPOOLWAY_REPO/bootstrap-runs.txt"\n'
  printf '    first: true\n'
  printf '    on_pass: review\n    on_fail: blocked\n'
} >> .spoolway/pipelines/default.yml
sed -i "0,/^    on_pass: review\$/s//    on_pass: bootstrap/" .spoolway/pipelines/default.yml

# Hold the bottom after its real handover, before it reaches `done`. That
# leaves its dependent gated without stopping a dispatcher in the middle of
# the dependent's workspace cut — the race this suite is specifically meant
# not to introduce into its own setup.
sed -i "/^  - id: handover\$/,/^    on_pass: done\$/s/^    on_pass: done\$/    on_pass: hold/" \
  .spoolway/pipelines/default.yml
{
  printf '\n  - id: hold\n'
  printf '    description: Hold a handed-over dependency before cleanup.\n'
  printf '    agent: pi\n    prompt: closer\n    model: fake-local\n    effort: ""\n'
  printf '    gate: true\n    on_pass: done\n'
} >> .spoolway/pipelines/default.yml
works "a pipeline whose stack-wide step declares \`last:\` and \`first:\` checks out" \
  "$SPOOLWAY" pipeline check

BODY="$LIVE/body.md"
task_body "$BODY"

ORIGIN="$FORGE/origin.git"

# ------------------------------------------------------------------ the chain
# A chain, which is what the plan skill emits now: ordered always, every task
# depending on the one before it. Two links is the smallest thing that can be a
# stack at all.
task_doc "$LIVE/base.md" base "$BODY" "group: live"
must "the bottom of the stack" "$SPOOLWAY" queue add --from "$LIVE/base.md"
task_doc "$LIVE/top.md" top "$BODY" "group: live" \
  "depends_on: [base]"
must "the task above it" "$SPOOLWAY" queue add --from "$LIVE/top.md"

says "the task above says what it is waiting on" "waiting on: base" \
  "$SPOOLWAY" queue list

# `base` and `top` share a group and `top` depends on `base`, so the group's
# block reads as run order: `base` — what a pass would start next — above
# `top`, whatever the alphabet says about the pair.
QUEUE_LIST=$("$SPOOLWAY" queue list 2>&1)
base_line=$(grep -n -m1 -w base <<<"$QUEUE_LIST" | cut -d: -f1)
top_line=$(grep -n -m1 -w top <<<"$QUEUE_LIST" | cut -d: -f1)
if [ -n "$base_line" ] && [ -n "$top_line" ] && [ "$base_line" -lt "$top_line" ]; then
  ok "and the chain reads top to bottom in run order, base above top"
else
  bad "and the chain reads top to bottom in run order, base above top"
  sed 's/^/        /' <<<"$QUEUE_LIST"
fi

# `--dry-run` used to prove this with a single, throwaway pass — see
# `run.sh`'s own note on its removal. Re-expressed against a real one: the
# claim is not that `top` is queued the instant the dispatcher starts — that
# is true of any task that has never had a pass look at it — it is that
# `top` is *still* queued once `base` is demonstrably in flight. So this
# waits for `base` to actually leave `queued` before reading `top` at all;
# `base` takes several steps to reach `done`, so the window between it
# starting and it finishing is wide open for this to catch `top` moving
# early, if it ever did.
base_left_queued() { [ "$(stage_of base)" != queued ]; }
dispatcher_start
if poll_until 60 base_left_queued; then
  if [ "$(stage_of top)" = queued ]; then
    ok "and nothing starts it while the one below is unfinished"
  else
    bad "and nothing starts it while the one below is unfinished (at \`$(stage_of top)\`)"
  fi
else
  bad "and nothing starts it while the one below is unfinished (base never left queued)"
fi

# --------------------------------------------------------- the bottom lands first
# The test-only gated `hold` step catches the bottom after `handover` succeeds
# but before it reaches `done`, so the dependency gate keeps `top` queued while
# the assertions below run. Waiting until `base` disappeared and only then
# stopping the dispatcher left a kill window: under load the next pass could
# already be halfway through cutting `top`, and TERM could land between Git
# creating its worktree and the dispatcher recording that placement in the
# task file.
if drive_and_hold base paused 200; then ok "the bottom of the chain hands over and is held"
else bad "the bottom of the chain hands over and is held (at \`$(stage_of base)\`)"; fi

if handed_over base; then ok "and hands its change over as a branch and a pull request"
else bad "and hands its change over as a branch and a pull request"; ls "$FORGE/prs" | sed 's/^/        /'; fi
# With nothing under it, the bottom stacks on its own `base:` — the branch it
# was queued from.
if stacked_on base plan/live; then ok "targeting its own \`base:\`"
else bad "targeting its own \`base:\`"; cat "$FORGE"/prs/[0-9]* | sed 's/^/        /'; fi

has "it documented its own change on the way" "→ \`document\`" $SPOOLWAY_PROJECT_HOME/queue/base.md
# The pane label a lane's transcript is headed by is its own name now
# (`<task> · <step>`, acceptance criterion 6), not the prompt — so which
# prompt actually ran is read from the composed prompt file it was handed.
has "with a real documenting lane" \
  "You bring this project's documents back in line with what a plan built." \
  "$SPOOLWAY_PROJECT_HOME/system-prompts/base · document.md"

# The bottom of the stack is not the last task of it, so the step was walked
# past rather than run. Two readings of the one fact: `base` wrote no line,
# and no run was ever started for it to write one with — a command that had
# started and failed would have said so either way.
#
# Both are asked of what `base` left behind rather than of what exists right
# now. `top` is free the instant `base` is archived and runs this same step
# itself, so a check that read "is the file there" or "is the log there" was
# reading a race, and `commands/base · suite.log` could not have survived
# `base`'s own archive to be read at all.
if ! grep -qx base "$RUNS" 2>/dev/null; then
  ok "the bottom of the chain never ran the \`last:\` step"
else
  bad "the bottom of the chain never ran the \`last:\` step"
  sed 's/^/        /' "$RUNS"
fi
if ! grep -q "base: running \`suite\`" "$E2E_DISPATCH_LOG" 2>/dev/null; then
  ok "and no run was started for it at all"
else
  bad "and no run was started for it at all"
  grep "base: running" "$E2E_DISPATCH_LOG" | sed 's/^/        /'
fi
# The task's own Status Log names the step it was routed past and the rule, on
# the line for the step it landed on: a move never writes the hidden step as a
# stage, so that line is the only record of the walk-past.
has "and the task's Status Log says why it walked past" \
  "walked past \`suite\` (not last in its chain)" \
  "$SPOOLWAY_PROJECT_HOME/queue/base.md"

# The bottom of the stack is the root of it — an empty `depends_on` — so
# `bootstrap` is the opposite story: `base` really ran it, once, before it
# ever reached `suite`.
if grep -qx base "$BOOT" 2>/dev/null; then
  ok "the bottom of the chain really ran the \`first:\` step"
else
  bad "the bottom of the chain really ran the \`first:\` step"
  sed 's/^/        /' "$BOOT" 2>/dev/null || printf '        no file at all\n'
fi

# Release the gate with the dispatcher still down. The next drive can clean up
# `base` and cut `top` without a stop arriving in the middle of that cut.
must "the held bottom resumes to done" "$SPOOLWAY" resume base

# ------------------------------------------------ cut on top, not beside it
# Read where `top` settles rather than caught somewhere on the way: `top`'s
# worktree and `base`'s own branch both exist for `top`'s whole run, from the
# cut through to the moment `handover` refuses, so any stage shows the same
# thing the instant of the cut itself did — the ancestry is a fact of the
# cut, not something built afterwards.
#
# It used to hold at `handover` for that, and `handover` is not a stage a
# poll can be sure of seeing any more. The dispatcher wakes on a change
# rather than waiting out the interval it announces, so a step that routes
# on a command's own exit is arrived at and left inside a single 0.2s read —
# `top` walked from `queued` to `blocked` between two of them. `blocked` is
# where it stops, and this suite already says so twice below.
if drive_and_hold top blocked 150; then ok "the task above it is cut once the one below is in"
else bad "the task above it is cut once the one below is in (at \`$(stage_of top)\`)"; fi

if git rev-parse --verify -q task/base >/dev/null; then
  ok "the branch below it still exists at the moment it is cut from"
else
  bad "the branch below it still exists at the moment it is cut from"
fi

if [ -e "$SPOOLWAY_PROJECT_HOME/worktrees/task-top/work-base.txt" ]; then
  ok "and its worktree already carries the work that branch holds"
else
  bad "and its worktree already carries the work that branch holds"
  ls "$SPOOLWAY_PROJECT_HOME/worktrees/task-top" 2>/dev/null | sed 's/^/        /'
fi

# `starts_from` is a fact about the cut, `base:` a fact about where the plan
# lands, and they read differently apart the moment there is a dependency —
# `queue show` prints both, so nobody has to infer the first from the second.
says "\`queue show\` prints what it was actually cut from" \
  "starts_from: task/base" "$SPOOLWAY" queue show top
says "distinctly from \`base:\`, which still names the plan branch" \
  "base: plan/live" "$SPOOLWAY" queue show top

# ------------------------------------------------------------- and then the top
if drive top blocked 150; then ok "the task above it runs once the one below is in"
else bad "the task above it runs once the one below is in (at \`$(stage_of top)\`)"; fi

if handed_over top; then ok "and it hands its change over too, before the one call that fails"
else bad "and it hands its change over too, before the one call that fails"; ls "$FORGE/prs" | sed 's/^/        /'; fi

# ------------------------------------------------------------ half one: the base
if stacked_on top task/base; then
  ok "its pull request targets the branch below it, not its own \`base:\`"
else
  bad "its pull request targets the branch below it, not its own \`base:\`"
  cat "$FORGE"/prs/[0-9]* | sed 's/^/        /'
fi

# ------------------------------------------------------ half two: the ancestry
# Read off the forge, because the local branches are gone: cleanup deletes
# them, and what the pull request is actually about is what is on the remote.
if git -C "$ORIGIN" merge-base --is-ancestor "task/base" "task/top"; then
  ok "and its branch really sits on top of that one"
else
  bad "and its branch really sits on top of that one"
  git -C "$ORIGIN" log --oneline --graph task/base task/top | sed 's/^/        /' | head -20
fi

# Said the other way round, as the thing anybody reviewing that pull request would
# see: the diff between the two branches is `top`'s work and nothing else. A
# branch that merely names `task/base` without sitting on it shows `base`'s
# files being deleted, which is the exact failure the rebase exists to prevent.
if git -C "$ORIGIN" show "task/top:notes/base.md" >/dev/null 2>&1 \
   || git -C "$ORIGIN" show "task/top:work-base.txt" >/dev/null 2>&1; then
  ok "so the work below it is present in the branch above, not deleted by it"
else
  bad "so the work below it is present in the branch above, not deleted by it"
  git -C "$ORIGIN" diff --stat "task/base" "task/top" | sed 's/^/        /'
fi

# `handover` is a command step (`run: spoolway stack`, no role prompt, no
# system prompt file) — see .spoolway/pipelines/default.yml — and its own log shows both
# halves of what happened: the commit, squash, push and pull request all
# went through for real, and only the stack registration call refused,
# because this forge is a bare repo rather than github.com. `on_fail` is
# `blocked` now, with no second, LLM-run step behind it to reconcile
# anything — there is nothing left for one to do, and no lane is staffed to
# say so on its own: this run is not unattended, so `top` simply waits at
# `blocked` for a person, exactly as it does at any other step's failure.
has "spoolway stack committed, pushed and opened the pull request for real" \
  "pull req" "$SPOOLWAY_PROJECT_HOME/commands/top · handover.log"
has "before the one call that needs a real github.com remote refused it" \
  "is not a github.com remote" "$SPOOLWAY_PROJECT_HOME/commands/top · handover.log"
if [ -e "$SPOOLWAY_PROJECT_HOME/system-prompts/top · blocked.md" ]; then
  bad "and nothing is staffed to paper over the block on its own"
  cat "$SPOOLWAY_PROJECT_HOME/system-prompts/top · blocked.md" | sed 's/^/        /'
else
  ok "and nothing is staffed to paper over the block on its own"
fi

# ---------------------------------------------------- the top runs it, once
# The task at the top carries every change beneath it, so its one run is the
# run the whole stack gets. A line per run, and a chain of two that answered
# "last" twice would show two.
if [ -e "$RUNS" ] && [ "$(wc -l < "$RUNS")" -eq 1 ] && grep -qx top "$RUNS"; then
  ok "the top of the chain ran the \`last:\` step, once for the stack"
else
  bad "the top of the chain ran the \`last:\` step, once for the stack"
  sed 's/^/        /' "$RUNS" 2>/dev/null || printf '        no file at all\n'
fi
if [ -e "$SPOOLWAY_PROJECT_HOME/commands/top · suite.log" ]; then
  ok "and it was the top's own run that did it"
else
  bad "and it was the top's own run that did it"
  ls $SPOOLWAY_PROJECT_HOME/commands/ 2>/dev/null | sed 's/^/        /'
fi

# `top` declares a dependency, so it is never the root — the opposite of
# `suite` above: exactly one line in `$BOOT`, and it names `base`, not `top`.
if [ -e "$BOOT" ] && [ "$(wc -l < "$BOOT")" -eq 1 ] && grep -qx base "$BOOT"; then
  ok "the task above it walked past the \`first:\` step, which stayed the root's alone"
else
  bad "the task above it walked past the \`first:\` step, which stayed the root's alone"
  sed 's/^/        /' "$BOOT" 2>/dev/null || printf '        no file at all\n'
fi
if [ ! -e "$SPOOLWAY_PROJECT_HOME/commands/top · bootstrap.log" ]; then
  ok "and no run was ever started for \`top\` at \`bootstrap\`"
else
  bad "and no run was ever started for \`top\` at \`bootstrap\`"
fi
has "and the task's Status Log says why it walked past" \
  "walked past \`bootstrap\` (not first in its chain)" \
  "$SPOOLWAY_PROJECT_HOME/queue/top.md"

# -------------------------------------------------- a third link, joining both
# A task naming both `base` and `top` in its own `depends_on` — the case
# `chains-not-fans` adds a rule for: the list has to start with whichever
# parent's own history already reaches the other, because that is the only
# one its worktree can be cut from and still carry both. `top` already
# reaches `base` (it depends on it), so the wrong order given below —
# `base` before `top` — is exactly what `check_dependencies_set` has to
# reorder for this to mean anything.
task_doc "$LIVE/apex.md" apex "$BODY" "group: live" \
  "depends_on: [base, top]"
must "a third task naming both parents, in either order" \
  "$SPOOLWAY" queue add --from "$LIVE/apex.md"
says "check_dependencies_set puts the parent that reaches the other one first" \
  $'depends_on:\n- top\n- base' "$SPOOLWAY" queue show apex

# `top` never reaches `done` in this suite — its own handover always blocks
# on the one call this forge cannot answer, which is the whole point of the
# section above. That is real for `top` itself, but it also means nothing
# queued behind it would ever be released to prove the cut this section is
# about. So this simulates the one thing that actually frees it: a person
# reading its still-real pull request and landing it by hand. `stage: done`
# is the same file `add_task_with` writes throughout the unit tests for an
# already-finished task, and `branch_still_needed` (src/dispatch.rs) is what
# then keeps `task/top` alive through the archiving this triggers, because
# `apex` is still in the queue naming it.
sed -i 's/^stage: blocked$/stage: done/' "$SPOOLWAY_PROJECT_HOME/queue/top.md"

# `blocked`, and for the reason the `top` case above gives: `apex`'s own
# handover refuses on the same call, and the stage in between is not one a
# poll can be sure of seeing.
if drive_and_hold apex blocked 150; then ok "apex is cut once both its parents are in"
else bad "apex is cut once both its parents are in (at \`$(stage_of apex)\`)"; fi

says "and it was cut from the deeper parent" "starts_from: task/top" \
  "$SPOOLWAY" queue show apex

if [ -e "$SPOOLWAY_PROJECT_HOME/worktrees/task-apex/work-base.txt" ] && [ -e "$SPOOLWAY_PROJECT_HOME/worktrees/task-apex/work-top.txt" ]; then
  ok "its worktree already carries both parents' work"
else
  bad "its worktree already carries both parents' work"
  ls "$SPOOLWAY_PROJECT_HOME/worktrees/task-apex" 2>/dev/null | sed 's/^/        /'
fi

if drive apex blocked 150; then ok "apex hands its own change over too"
else bad "apex hands its own change over too (at \`$(stage_of apex)\`)"; fi

if stacked_on apex task/top; then
  ok "and its pull request targets the deeper parent, not the shallower one"
else
  bad "and its pull request targets the deeper parent, not the shallower one"
  cat "$FORGE"/prs/[0-9]* | sed 's/^/        /'
fi

if git -C "$ORIGIN" merge-base --is-ancestor "task/top" "task/apex" \
   && git -C "$ORIGIN" merge-base --is-ancestor "task/base" "task/apex"; then
  ok "and both parents' commits are really in its history"
else
  bad "and both parents' commits are really in its history"
  git -C "$ORIGIN" log --oneline --graph task/base task/top task/apex \
    | sed 's/^/        /' | head -20
fi

# ---------------------------------------------------------------- never merged
# Handing over stops at a green pull request. Nothing in this suite, or in the
# mock it drives, ever merges a branch or opens a pull request for the plan
# itself — landing is a person's, bottom-up, and out of scope for a dispatch run.
open_count=$(grep -lx 'state=OPEN' "$FORGE"/prs/[0-9]* 2>/dev/null \
  | xargs -r grep -lxE 'head=task/(base|top|apex)' | wc -l)
if [ "$open_count" -eq 3 ]; then
  ok "all three pull requests are still open — nothing merged them"
else
  bad "expected all three pull requests still open, found $open_count"
  cat "$FORGE"/prs/[0-9]* | sed 's/^/        /'
fi

if grep -lx "head=plan/live" "$FORGE"/prs/[0-9]* >/dev/null 2>&1; then
  bad "no plan pull request should exist, but one was opened against plan/live"
  cat "$FORGE"/prs/[0-9]* | sed 's/^/        /'
else
  ok "and no plan pull request was ever opened"
fi

# ----------------------------------------------------- a chain that walks past
# a -> b -> c in one group, on a pipeline whose `handover` carries `last:`. Only
# c runs it, so a and b end at `done` with commits and no pull request, and c's
# one pull request has to carry all three tasks' work. Each task is cut from
# its parent's branch (so the work is in c's worktree), while c records the
# chain's base as its `starts_from`, so the pull request opens against `main`
# and not against `task/b`, a branch that is never pushed.
for id in wa wb wc; do
  case $id in
    wa) deps=() ;;
    wb) deps=("depends_on: [wa]") ;;
    wc) deps=("depends_on: [wb]") ;;
  esac
  task_doc "$LIVE/$id.md" "$id" "$BODY" "group: walk" "base: main" \
    "pipeline: walk" "${deps[@]}"
  must "the walking chain's $id" "$SPOOLWAY" queue add --from "$LIVE/$id.md"
done

# The tip's parent walked past `handover` and opened no pull request, so
# `spoolway stack` opens the tip's own against the chain's base and registers
# no stack: the handover passes and the task reaches `done`.
if drive wc seal 400; then
  ok "the tip of a chain whose parents walked past hands over"
else
  bad "the tip of a chain whose parents walked past hands over (at \`$(stage_of wc)\`)"
fi
has "and its stack line says the parent opened no pull request" \
  "none — dependency \`wb\` opened no pull request, so \`wc\` stands on \`main\`" \
  "$SPOOLWAY_PROJECT_HOME/commands/wc · handover.log"
touch "$SEAL_GATE"
if drive wc gone 150 && grep -q '^stage: done' "$SPOOLWAY_PROJECT_HOME/archive/wc.md"; then
  ok "and the tip then finishes"
else
  bad "and the tip then finishes"
fi

has "the root walked past the handover" \
  "walked past \`handover\` (not last in its chain)" \
  "$SPOOLWAY_PROJECT_HOME/archive/wa.md"
if ! handed_over wa && ! handed_over wb; then
  ok "so neither parent opened a pull request"
else
  bad "so neither parent opened a pull request"
  ls "$FORGE/prs" | sed 's/^/        /'
fi
says "and it records the chain's base as its \`starts_from\`, not \`task/wb\`" \
  "starts_from: main" "$SPOOLWAY" queue show wc
if git -C "$ORIGIN" show "task/wc:work-wa.txt" >/dev/null 2>&1 \
   && git -C "$ORIGIN" show "task/wc:work-wb.txt" >/dev/null 2>&1 \
   && git -C "$ORIGIN" show "task/wc:work-wc.txt" >/dev/null 2>&1; then
  ok "and the tip's pushed branch holds all three tasks' work"
else
  bad "and the tip's pushed branch holds all three tasks' work"
  git -C "$ORIGIN" ls-tree --name-only task/wc 2>/dev/null | sed 's/^/        /'
fi
if stacked_on wc main; then ok "and its pull request targets the chain's base"
else
  bad "and its pull request targets the chain's base"
  cat "$FORGE"/prs/[0-9]* | sed 's/^/        /'
fi

# ------------------------------------------- a dependent cut without its parent
# `wq` names `wp` in `depends_on` but pins `starts_from: main`, so it is cut
# from the base while `wp`, a task that walked past `handover`, ends at `done`
# with commits and no pull request. That is the shape of a task queued before
# a parent's branch was handed on: the commits reach `main` only through `wq`,
# so it stops at `blocked` before its next step rather than run on and drop
# them, and the reason names the branch to merge.
task_doc "$LIVE/wp.md" wp "$BODY" "group: lost" "base: main" "pipeline: walk"
task_doc "$LIVE/wq.md" wq "$BODY" "group: lost" "base: main" \
  "pipeline: walk" "depends_on: [wp]" "starts_from: main"
must "the parent that will walk past handover" "$SPOOLWAY" queue add --from "$LIVE/wp.md"
must "and its dependent, pinned to the base" "$SPOOLWAY" queue add --from "$LIVE/wq.md"
if drive_and_hold wq blocked 400; then
  ok "a dependent cut from the base without its parent's commits stops at blocked"
else
  bad "a dependent cut from the base without its parent's commits stops at blocked (at \`$(stage_of wq)\`)"
fi
has "and the Status Log says which branch to merge" \
  "→ \`blocked\`: \`wq\` was cut without the work of its dependency \`wp\`: \`task/wp\` has commits that \`task/wq\` does not, and \`wp\` opened no pull request, so they reach \`main\` only through \`wq\`. merge \`task/wp\` into \`task/wq\`, then resume \`wq\` on the board" \
  "$SPOOLWAY_PROJECT_HOME/queue/wq.md"

# --------------------------------------------------------- two siblings, one slot
# `base` and `top` are a chain — every earlier assertion in this suite is
# about that shape. A GitHub stack can only ever be a chain: `dep` here has
# two dependents, `siba` and `sibb`, and only the first can hold the slot
# above it. A group is one chain, so the only way to reach this shape is two
# groups stacking onto the same third one — each sibling is the first task of
# a group of its own, naming `dep`, the last task of `sib-dep`. `register_stack` (src/commands/stack.rs) has to say so rather
# than fail `handover` over a shape the real stack API refuses outright.
#
# `spoolway stack` is called directly, the way scripts/e2e/suites/stack.sh
# does, rather than through a dispatch pass: `owner_repo()` needs a remote
# that reads as `github.com`, which this suite's own forge deliberately is
# not (the assertion above this block depends on that staying true), so
# `origin` is repointed at a github.com-shaped URL — redirected straight
# back to the same bare forge with `insteadOf` — for this block alone, and
# `gh-stub.sh` stands in for `gh` instead of the sandbox's own double, which
# never tracks stack membership at all (see its own header comment).
cd "$LIVE/proj" || exit 1
must "origin addressed as github, for this block" \
  git remote set-url origin "https://github.com/e2e/spoolway-siblings.git"
must "and redirected straight back to the same bare forge" \
  git config "url.$ORIGIN.insteadOf" "https://github.com/e2e/spoolway-siblings.git"

export GH_STUB_PRS="$LIVE/sib-prs"
export GH_STUB_URL="file://$ORIGIN"
export SPOOLWAY_GH="$HERE/../gh-stub.sh"

# sib_task <id> [extra frontmatter lines…] — a task file with exactly the
# fields a cut worktree carries, written by hand: this block never runs a
# dispatch pass to cut one for real. `pipeline:` is required now, so this
# fills in the built-in `default` pipeline unless a caller already named
# its own — `spoolway stack` never resolves one itself, but a task file
# missing the key should still read like every other fixture's.
sib_task() {
  local id=$1; shift
  mkdir -p "$SPOOLWAY_PROJECT_HOME/queue"
  local has_pipeline=0
  for line in "$@"; do
    case "$line" in
      pipeline:*) has_pipeline=1 ;;
    esac
  done
  {
    echo "---"
    echo "id: $id"
    echo "title: $id, a change of its own"
    echo "stage: handover"
    for line in "$@"; do echo "$line"; done
    if [ "$has_pipeline" -eq 0 ]; then
      echo "pipeline: default"
    fi
    echo "---"
    printf '## Goal\n\nAdd `notes/%s.md`.\n\n## Non-goals\n\nOut of scope.\n\n## Acceptance criteria\n\n- `notes/%s.md` exists.\n' \
      "$id" "$id"
  } > "$SPOOLWAY_PROJECT_HOME/queue/$id.md"
}

WORKTREES_SIB="$LIVE/worktrees-sib"
mkdir -p "$WORKTREES_SIB"

must "dep's branch, off main" git branch task/dep main
must "dep's worktree" git worktree add -q "$WORKTREES_SIB/dep" task/dep
(
  cd "$WORKTREES_SIB/dep" || exit 1
  mkdir -p notes
  echo "# dep" > notes/dep.md
  git add -A
  git commit -qm "wip(dep): implement"
)
sib_task dep "group: sib-dep" "base: main" "branch: task/dep"
dep_out=$(cd "$WORKTREES_SIB/dep" && "$SPOOLWAY" stack dep 2>&1)
if [ $? -eq 0 ]; then ok "the shared dependency hands over"
else bad "the shared dependency hands over"; sed 's/^/        /' <<<"$dep_out"; fi

must "the first sibling's branch, off task/dep" git branch task/siba task/dep
must "its worktree" git worktree add -q "$WORKTREES_SIB/siba" task/siba
(
  cd "$WORKTREES_SIB/siba" || exit 1
  mkdir -p notes
  echo "# siba" > notes/siba.md
  git add -A
  git commit -qm "wip(siba): implement"
)
sib_task siba "group: sib-a" "depends_on: [dep]" \
  "base: main" "starts_from: task/dep" "branch: task/siba"
siba_out=$(cd "$WORKTREES_SIB/siba" && "$SPOOLWAY" stack siba 2>&1)
if [ $? -eq 0 ]; then ok "the first sibling takes the slot above it, in a stack of its own"
else bad "the first sibling takes the slot above it, in a stack of its own"; sed 's/^/        /' <<<"$siba_out"; fi
if grep -qF "created, bottom #" <<<"$siba_out"; then
  ok "and the report says a stack was created"
else
  bad "and the report says a stack was created"; sed 's/^/        /' <<<"$siba_out"
fi

must "the second sibling's branch, also off task/dep" git branch task/sibb task/dep
must "its worktree" git worktree add -q "$WORKTREES_SIB/sibb" task/sibb
(
  cd "$WORKTREES_SIB/sibb" || exit 1
  mkdir -p notes
  echo "# sibb" > notes/sibb.md
  git add -A
  git commit -qm "wip(sibb): implement"
)
sib_task sibb "group: sib-b" "depends_on: [dep]" \
  "base: main" "starts_from: task/dep" "branch: task/sibb"
sibb_out=$(cd "$WORKTREES_SIB/sibb" && "$SPOOLWAY" stack sibb 2>&1)
sibb_status=$?
if [ "$sibb_status" -eq 0 ]; then
  ok "the second sibling still exits zero — a full slot is not a failure"
else
  bad "the second sibling still exits zero — a full slot is not a failure"
  printf '        exit %s: %s\n' "$sibb_status" "$sibb_out"
fi
if grep -qE "stack +none — .sibb. is a sibling of #[0-9]+ on #[0-9]+, outside stack #[0-9]+" <<<"$sibb_out"; then
  ok "and its \`stack\` line names the sibling and the stack it is outside of"
else
  bad "and its \`stack\` line names the sibling and the stack it is outside of"
  sed 's/^/        /' <<<"$sibb_out"
fi


# -------------------------------------------- stacking a pending head from the menu
# Edit depends on, the queue tab's options menu item on a pending chain head,
# stacks the head's group onto another group's last task and copies where
# that group lands. `sibb` above is the last and only task of `sib-b`, a
# group still in the queue, landing in `main`; the head below lands in
# `plan/live` until the pick. The menu lists the groups it can stack onto
# once `gh` has been asked about the done ones, so the list is waited for
# before `f` searches it down to `sibb` and `enter` picks it.
PENDING="$SPOOLWAY_PROJECT_HOME/pending"
mkdir -p "$PENDING"
task_doc "$PENDING/menu-head.md" menu-head "$BODY" "group: menu-stack" "base: plan/live"
# Waited for by the `sibb` row itself, not by `checking pull requests…` going
# missing: a frame repaints only what changed, so a frame drawn while the
# picker still waits can leave that row out, and an `enter` sent then lands on
# an empty list and picks nothing. The row replaces the waiting line, so a
# frame showing it was drawn after the list came back.
depends_on_listed() { screen_last_frame | grep -qE "sibb +sib-b"; }
MENU_LOG="$LIVE/depends-on.out"
screen_start "$MENU_LOG"
# `→` onto the tasks pane, `o`, `↓` three times past edit pipeline and
# edit lands in onto edit depends on, `enter`.
screen_press $'\x1b[Co\x1b[B\x1b[B\x1b[B\r'
if poll_until 30 depends_on_listed; then
  ok "edit depends on opens the picker titled with the head and lists its targets"
else
  bad "edit depends on opens the picker titled with the head and lists its targets"
  screen_last_frame | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/^/        /' >&2
fi
screen_press $'fsibb\r\r'
stacked_from_menu() { grep -qx 'depends_on: \[sibb\]' "$PENDING/menu-head.md"; }
if poll_until 10 stacked_from_menu; then
  ok "enter writes the pick as the head's depends_on"
else
  bad "enter writes the pick as the head's depends_on"
  sed 's/^/        /' "$PENDING/menu-head.md"
fi
has "and the lands-in branch of the group it stacks on as its base" \
  "base: main" "$PENDING/menu-head.md"
lacks "in place of the one it landed in" "base: plan/live" "$PENDING/menu-head.md"
screen_stop

finish
