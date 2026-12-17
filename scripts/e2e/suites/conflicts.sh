#!/usr/bin/env bash
# A base that moves under a branch on its way to the hand-off.
#
# `create-pr` never rebases and never force-pushes. So the case this suite
# proves is that the base moving under a branch on its way out is a
# non-event: the push and the pull request both go through untouched, and
# nothing in the branch reconciles with what moved, because GitHub computes a
# pull request's diff against the base's live tip and never needed a local
# rebase to do it.
#
# `clash` is held after `document`, immediately before `create-pr`; the base
# moves under it with a change to the same file, and the step hands the
# change over anyway without touching it.
#
# This is the one scenario that wants a real conflict, which is why every other
# suite's stand-in agent writes to a file of the task's own.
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
publish plan/live

BODY="$LIVE/body.md"
task_body "$BODY"

task_doc "$LIVE/clash.md" clash "$BODY" "group: live" \
  "gate_at: document"
must "the task queues" "$SPOOLWAY" queue add --from "$LIVE/clash.md"

# Driven through `document` and held before the final step: its
# work is committed on its own branch, and nothing has been pushed anywhere
# yet. Waiting for `create-pr` itself is a race now that it is the final step:
# a fast step can run and archive the task between two polling reads.
if drive_and_hold clash paused 60; then ok "a finished task is held before the create-pr step"
else bad "a finished task is held before the create-pr step (at \`$(stage_of clash)\`)"; fi

# The base moves with a change to the same file the lane wrote in its own
# worktree, with different content — the one scenario an actual rebase would
# have to reconcile. Pushed, because the forge's own idea of the base is what
# a pull request is computed against, and a change never pushed anywhere
# would prove nothing.
echo "the base's own idea" > work-clash.txt
must "the base moves" git add work-clash.txt
must "the base moves" git commit -qm "the base moves under clash"
must "and the forge hears about it" git push -q origin plan/live

# Spend the one-shot schedule that held `document`'s report. With the
# dispatcher still down, this advances the task to `create-pr` without giving
# that step a chance to run until the drive below starts it deliberately.
must "the held task resumes into create-pr" "$SPOOLWAY" resume clash

# Driven to the end of its own pipeline. The step opens the pull request and
# stops there — the window this suite is about: the base has moved, and nothing
# has merged anything back.
if drive_and_hold clash gone 180; then ok "the create-pr step hands over anyway, without touching what moved"
else bad "the create-pr step hands over anyway, without touching what moved (at \`$(stage_of clash)\`)"; fi
if grep -q "rebased onto\|rebase" $SPOOLWAY_PROJECT_HOME/archive/clash.md; then
  bad "and does not claim a rebase that never happened"
  grep "rebased onto\|rebase" $SPOOLWAY_PROJECT_HOME/archive/clash.md | sed 's/^/        /'
else
  ok "and does not claim a rebase that never happened"
fi

if handed_over clash; then ok "and the change really reached the forge"
else bad "and the change really reached the forge"; ls "$FORGE/prs" | sed 's/^/        /'; fi

# The push leases only the branch's own remote-tracking ref, never the base it
# targets — so the moved base neither blocks the push nor rewrites it. The
# branch on the forge still holds exactly what `clash` wrote, and nothing of
# what moved underneath it.
if [ "$(git -C "$FORGE/origin.git" show task/clash:work-clash.txt)" = "work for clash at implement" ]; then
  ok "the branch handed over still holds only its own work, untouched by what moved"
else
  bad "the branch handed over still holds only its own work, untouched by what moved"
  git -C "$FORGE/origin.git" show task/clash:work-clash.txt | sed 's/^/        /'
fi

works "and the task finished, archived out of the queue" \
  test -f $SPOOLWAY_PROJECT_HOME/archive/clash.md

# A task whose worktree is left off its own branch is held at `blocked` for the
# unblocker once. The stand-in unblocker passes without putting it back, so the
# same hold met again, in an unattended run, parks the task on `paused` and
# starts no second unblocker: nothing else bounds the laps.
must "the run is unattended" "$SPOOLWAY" config set unattended.enabled true
must "and its unblocker is the stand-in" "$SPOOLWAY" config set unattended.blocked_agent pi
task_doc "$LIVE/strayed.md" strayed "$BODY" "group: live2" \
  "gate_at: document"
must "the stray task queues" "$SPOOLWAY" queue add --from "$LIVE/strayed.md"
if drive_and_hold strayed paused 60; then ok "the stray task is held before the create-pr step"
else bad "the stray task is held before the create-pr step (at \`$(stage_of strayed)\`)"; fi
git -C "$(worktree_of strayed)" checkout -q --detach
must "the stray task resumes into create-pr" "$SPOOLWAY" resume strayed
drive_and_hold strayed paused 120 >/dev/null 2>&1
if [ "$(stage_of strayed)" = paused ]; then ok "a hold met again after an unblocker pass parks the task on paused"
else bad "a hold met again after an unblocker pass parks the task on paused (at \`$(stage_of strayed)\`)"; front strayed | tail -25 | sed 's/^/        /'; fi
unblocker_laps=$(grep -c "→ \`blocked\`" "$SPOOLWAY_PROJECT_HOME/queue/strayed.md" 2>/dev/null)
if [ "${unblocker_laps:-0}" -eq 1 ]; then ok "and the unblocker was sent only once"
else bad "and the unblocker was sent only once ($unblocker_laps arrivals at \`blocked\`)"; fi

# The park is still a cleanup hold, so only cleanup is left. Once the worktree
# is back on its branch, the plain resume the hold prints sends the task to
# `done`, and `create-pr` does not run a second time.
strayed_branch=$(grep '^branch:' "$SPOOLWAY_PROJECT_HOME/queue/strayed.md" | awk '{print $2}')
git -C "$(worktree_of strayed)" checkout -q "$strayed_branch"
says "a plain resume of the hold goes back to done" "strayed: -> done" "$SPOOLWAY" resume strayed
if drive_and_hold strayed gone 120; then ok "and cleanup archives the task"
else bad "and cleanup archives the task (at \`$(stage_of strayed)\`)"; front strayed | tail -25 | sed 's/^/        /'; fi
create_pr_runs=$(grep -c "→ \`create-pr\`" "$SPOOLWAY_PROJECT_HOME/archive/strayed.md" 2>/dev/null)
if [ "${create_pr_runs:-0}" -eq 1 ]; then ok "and create-pr ran only once"
else bad "and create-pr ran only once ($create_pr_runs arrivals at \`create-pr\`)"; fi

finish
