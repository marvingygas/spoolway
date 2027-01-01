#!/usr/bin/env bash
# A base branch that only `origin` has.
#
# Cleanup deletes a finished task's local branch once it is pushed, so a
# pending pull request's branch — the ordinary shape of a base for the next
# task in a stack — is usually on `origin` only. `queue add --from` used to
# refuse it outright: `check_task_base` looked at `refs/heads/*` alone. It now
# also asks `git ls-remote`, so a batch naming one queues, and the dispatcher
# cuts the new task's worktree straight from `origin/<base>` with no local
# branch made for it — see `resolve_cut_base` in `src/mux.rs`.
#
# The forge every suite already builds is enough to prove this without any
# scaffold of its own: `new_forge` gives a bare repo on disk as `origin`, and
# a branch made directly in it, never fetched by this project's own checkout,
# is exactly a base only `origin` has.
#
# The next cases are the opposite: a start branch that exists nowhere. A
# person pointed `starts_from:` at a dependency's branch, the dependency's pull
# request merges, GitHub deletes the branch, and the dependent — queued while
# the branch was still there — has nothing to be cut from. It pauses with one
# line saying so, and starts from `main` once the person writes
# `starts_from: main` into its front matter and resumes it. A dependent queued
# after the branch is gone is refused by `queue add` instead, with the same
# advice, and queues once `starts_from: main` is written.
#
# A dependent that names no `starts_from:` of its own is different: the pull
# request of its dependency merged into `plan/live`, so it is cut from, and
# records, `plan/live`, with no pause and no refusal.
#
# The last case is a fetch that hangs. The cut of a remote-only base runs
# `git fetch origin <base>` inside the dispatcher's pass, so a transport stuck
# on a prompt used to hold every other task back with nothing printed. The
# fetch is now given up on after a bound, and an unrelated task still starts.
# The stopped fetch is also written to the problem log as `git.fetch-failed`.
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

# A branch made straight in the bare origin, on top of what `publish` already
# pushed there — never fetched into this checkout, so `refs/heads/…` and
# `refs/remotes/origin/…` both come back empty for it here. That is the whole
# point: `git ls-remote` has to answer this honestly with no local copy at all.
REMOTE_ONLY=task/gh-412-checkout
must "a branch made only in the bare origin, never fetched here" \
  git -C "$FORGE/origin.git" branch "$REMOTE_ONLY" main

no_local_copy() {
  ! git rev-parse --verify --quiet "refs/heads/$REMOTE_ONLY" >/dev/null 2>&1
}
no_remote_tracking_ref() {
  ! git rev-parse --verify --quiet "refs/remotes/origin/$REMOTE_ONLY" >/dev/null 2>&1
}

works "this checkout really has no local copy of it" no_local_copy
works "and no remote-tracking ref for it either — nothing here has fetched it" \
  no_remote_tracking_ref

BODY="$LIVE/body.md"
task_body "$BODY"

# A stand-in's turn is over in milliseconds, so a lane left to run carries the
# task through every step and into the archive between two of `drive`'s polls
# — it never sees `implement`, and the queue file the checks below read is
# gone. Hung mid-turn, the task sits on `implement` with its worktree cut.
echo hang > "$CTL/stacked"

task_doc "$LIVE/stacked.md" stacked "$BODY" "group: live" \
  "base: $REMOTE_ONLY"
must "a task based on a branch only origin has queues" \
  "$SPOOLWAY" queue add --from "$LIVE/stacked.md"

if drive stacked implement 60; then ok "its worktree is cut and the lane starts"
else bad "its worktree is cut and the lane starts (at \`$(stage_of stacked)\`)"; fi

STACKED_WORKTREE=$(worktree_of stacked)
works "the worktree really exists" test -d "$STACKED_WORKTREE"
says "the task file records the remote-only branch as starts_from" \
  "starts_from: $REMOTE_ONLY" cat "$SPOOLWAY_PROJECT_HOME/queue/stacked.md"

works "no local branch was made for the remote-only base by the cut" no_local_copy

# A pull request recorded in the sandbox forge for a dependency's branch, so
# the forge's state matches the story: these two dependencies did open one.
# (`Repo::dependency_start` asks `gh` about it, but the dependents below carry
# a `starts_from` of their own, which it never overrides.) Numbered well past
# anything `pr create` assigns here.
record_pr() {
  local n=$1 head=$2 state=$3
  printf 'number=%s\nbase=plan/live\nhead=%s\ntitle=%s\nstate=%s\n' \
    "$n" "$head" "$head" "$state" > "$FORGE/prs/$n"
  echo "a pull request recorded for the sandbox forge" > "$FORGE/prs/$n.body"
}

# A finished dependency whose pull request is still open: its task file is
# archived and names `task/gh-413-merged`, which `origin` still has. The
# dependent pins `starts_from:` to that branch itself. The
# dispatcher is stopped first, so nothing cuts the dependent's worktree
# between queueing it and the branch going.
dispatcher_stop
must "the dependency's branch, on origin while its pull request is open" \
  git -C "$FORGE/origin.git" branch task/gh-413-merged main
record_pr 9413 task/gh-413-merged OPEN
mkdir -p "$SPOOLWAY_PROJECT_HOME/archive"
cat > "$SPOOLWAY_PROJECT_HOME/archive/merged.md" <<'DOC'
---
id: merged
title: merged, its branch deleted
stage: done
group: late
base: plan/live
branch: task/gh-413-merged
run: r-archived
---
DOC
echo hang > "$CTL/late"
task_doc "$LIVE/late.md" late "$BODY" "group: late" "depends_on: [merged]" \
  "base: plan/live" "starts_from: task/gh-413-merged"
must "a dependent of a finished task queues" \
  "$SPOOLWAY" queue add --from "$LIVE/late.md"

# The pull request merges and GitHub deletes the branch, before the
# dependent starts. The dispatcher would have failed the cut three times
# over it.
must "the dependency's branch is deleted on origin" \
  git -C "$FORGE/origin.git" branch -D task/gh-413-merged
sed -i 's/^state=OPEN$/state=MERGED/' "$FORGE/prs/9413"

if drive late paused 60; then
  ok "a queued task whose start branch was deleted pauses instead of failing to start"
else
  bad "a queued task whose start branch was deleted pauses instead of failing to start (at \`$(stage_of late)\`)"
fi
says "and the task file names the branch that is missing" \
  "missing_start_branch: task/gh-413-merged" cat "$SPOOLWAY_PROJECT_HOME/queue/late.md"
works "and no worktree was cut for it" test -z "$(worktree_of late)"
# The pause is saved before the dispatcher prints its line, so the stage can
# read `paused` a moment before the log has the sentence. Wait for it.
poll_until 10 grep -qF 'task/gh-413-merged`, which doesn'"'"'t exist' "$E2E_DISPATCH_LOG"
says "and the dispatch log says what to set" \
  'it starts from `task/gh-413-merged`, which doesn'"'"'t exist. set `starts_from:` in the task front matter and resume.' \
  cat "$E2E_DISPATCH_LOG"

# The person's fix: name a branch that exists, then resume.
sed -i 's/^starts_from: task\/gh-413-merged$/starts_from: main/' "$SPOOLWAY_PROJECT_HOME/queue/late.md"
says "resume puts it back on queued" "late: -> queued" "$SPOOLWAY" resume late

if drive late implement 60; then ok "and it starts, from the branch the person named"
else bad "and it starts, from the branch the person named (at \`$(stage_of late)\`)"; fi
says "the task file records \`main\` as starts_from" \
  "starts_from: main" cat "$SPOOLWAY_PROJECT_HOME/queue/late.md"
lacks "and no longer carries the missing branch" \
  "missing_start_branch" "$SPOOLWAY_PROJECT_HOME/queue/late.md"

# A dependent that pinned nothing: `landed` finished, its pull request merged
# into `plan/live`, and its branch `task/gh-415-landed` was deleted on
# `origin`. The dependent is cut from `plan/live`, where the work is, and
# records it, so its own pull request opens there.
must "the dependency's branch, deleted on origin after its pull request merged" \
  git -C "$FORGE/origin.git" branch task/gh-415-landed main
must "its pull request merges and the branch goes" \
  git -C "$FORGE/origin.git" branch -D task/gh-415-landed
record_pr 9415 task/gh-415-landed MERGED
cat > "$SPOOLWAY_PROJECT_HOME/archive/landed.md" <<'DOC'
---
id: landed
title: landed, its branch deleted
stage: done
group: landed
base: plan/live
branch: task/gh-415-landed
run: r-archived
---
DOC
echo hang > "$CTL/follows"
task_doc "$LIVE/follows.md" follows "$BODY" "group: follows" \
  "depends_on: [landed]" "base: plan/live"
says "queue add accepts a dependent of a merged task whose branch is gone" \
  "queued follows" "$SPOOLWAY" queue add --from "$LIVE/follows.md"
if drive follows implement 60; then
  ok "and it starts instead of pausing"
else
  bad "and it starts instead of pausing (at \`$(stage_of follows)\`)"
fi
says "the task file records where the pull request merged" \
  "starts_from: plan/live" cat "$SPOOLWAY_PROJECT_HOME/queue/follows.md"

# A dependent sent after the branch is gone: `shipped` finished, its pull
# request merged, and its branch `task/gh-414-shipped` was deleted on
# `origin` — this checkout never had a copy. `queue add` refuses `after` with
# one sentence, and nothing is queued. The dispatcher is stopped so the
# accepted task below is not carried off before the suite ends.
dispatcher_stop
must "the finished dependency's branch, on origin while its pull request is open" \
  git -C "$FORGE/origin.git" branch task/gh-414-shipped main
must "its pull request merges, and the branch is deleted on origin" \
  git -C "$FORGE/origin.git" branch -D task/gh-414-shipped
record_pr 9414 task/gh-414-shipped MERGED
works "this checkout has no copy of it either" \
  test -z "$(git branch --list task/gh-414-shipped)"
cat > "$SPOOLWAY_PROJECT_HOME/archive/shipped.md" <<'DOC'
---
id: shipped
title: shipped, its branch deleted
stage: done
group: shipped
base: plan/live
branch: task/gh-414-shipped
run: r-archived
---
DOC
task_doc "$LIVE/after.md" after "$BODY" "group: after" "depends_on: [shipped]" \
  "base: plan/live" "starts_from: task/gh-414-shipped"
refuses "queue add refuses a dependent whose start branch was deleted" \
  "after starts from task/gh-414-shipped, which doesn't exist. set starts_from: in the task front matter and requeue." \
  "$SPOOLWAY" queue add --from "$LIVE/after.md"
works "and queues nothing" test ! -e "$SPOOLWAY_PROJECT_HOME/queue/after.md"

# The person's fix: name a branch that exists, then queue it again.
task_doc "$LIVE/after.md" after "$BODY" "group: after" "depends_on: [shipped]" \
  "base: plan/live" "starts_from: main"
says "and queues it once starts_from: main is written" "queued after" \
  "$SPOOLWAY" queue add --from "$LIVE/after.md"
says "the queued task starts from main" \
  "starts_from: main" cat "$SPOOLWAY_PROJECT_HOME/queue/after.md"

# A base only this checkout has. A person cuts a release branch locally and
# queues work onto it before pushing it. That is valid, so `queue add` still
# queues the task, but the pull request the task ends on cannot open against a
# branch `origin` lacks. `queue add` says so on standard error, naming the
# branch and the push that fixes it, and pushes nothing itself. A base `origin`
# has gets no such warning.
LOCAL_ONLY=release-0.2
must "a base branch made here and never pushed" git branch "$LOCAL_ONLY" main
works "origin really has no such branch" \
  test -z "$(git ls-remote --heads origin "$LOCAL_ONLY")"
task_doc "$LIVE/local-only.md" local-only "$BODY" "group: local-only" \
  "base: $LOCAL_ONLY"
task_doc "$LIVE/on-origin.md" on-origin "$BODY" "group: on-origin" \
  "base: plan/live"
warnings_of() { "$SPOOLWAY" queue add --from "$1" 2>&1 >/dev/null; }
contract_warnings() {
  "$SPOOLWAY" task contract --from "$1" 2>&1 >/dev/null || echo "contract exited non-zero"
}
warnings_of_dry() { "$SPOOLWAY" queue add --dry-run --from "$1" 2>&1 >/dev/null; }
says "a dry run warns too, and writes nothing" \
  "$LOCAL_ONLY" warnings_of_dry "$LIVE/local-only.md"
works "the dry run queued nothing" \
  test ! -e "$SPOOLWAY_PROJECT_HOME/queue/local-only.md"
says "task contract warns the same" \
  "$LOCAL_ONLY" contract_warnings "$LIVE/local-only.md"
silent_about "the contract did not fail over it" "exited non-zero" \
  contract_warnings "$LIVE/local-only.md"
says "queue add warns that a local-only base is not on origin, naming it" \
  "$LOCAL_ONLY" warnings_of "$LIVE/local-only.md"
works "and the task is still queued" \
  test -e "$SPOOLWAY_PROJECT_HOME/queue/local-only.md"
works "and nothing was pushed for it" \
  test -z "$(git ls-remote --heads origin "$LOCAL_ONLY")"
for n in 2 3; do
  task_doc "$LIVE/local-only-$n.md" "local-only-$n" "$BODY" \
    "group: local-only-$n" "base: $LOCAL_ONLY"
done
pair_warnings=$("$SPOOLWAY" queue add --from "$LIVE/local-only-2.md" \
  --from "$LIVE/local-only-3.md" 2>&1 >/dev/null)
works "two tasks on one local-only base warn once" \
  test "$(grep -c "$LOCAL_ONLY" <<<"$pair_warnings")" = 1
works "and both of them are queued" \
  test -e "$SPOOLWAY_PROJECT_HOME/queue/local-only-2.md" -a \
       -e "$SPOOLWAY_PROJECT_HOME/queue/local-only-3.md"
silent_about "a base origin has is not warned about" "not on \`origin\`" \
  warnings_of "$LIVE/on-origin.md"
# Taken out again so the dispatcher below has only the tasks it is about.
for id in local-only local-only-2 local-only-3 on-origin; do
  must "$id is unqueued" "$SPOOLWAY" queue unqueue "$id"
done

# A task whose own branch an earlier run left on `origin`. Unqueue deletes the
# local branch and keeps the published one, and the shipped `create-pr` prompt
# never force-pushes, so a redo of the same id would run to its push and be
# rejected there. `queue add` refuses it first, naming the remote branch, the
# open pull request and the ways out, and changes nothing: the task is not
# queued and `origin` keeps the branch. With `origin` out of reach nothing can
# be said about its branches, so the task queues as it always did.
dispatcher_stop
must "a task's own branch left on origin by an earlier run" \
  git -C "$FORGE/origin.git" branch task/pushed main
record_pr 9500 task/pushed OPEN
task_doc "$LIVE/pushed.md" pushed "$BODY" "group: pushed" "base: plan/live"
refuses "queue add refuses a task whose branch origin still has" \
  "origin/task/pushed" "$SPOOLWAY" queue add --from "$LIVE/pushed.md"
says "the refusal names the open pull request" "#9500" \
  "$SPOOLWAY" queue add --from "$LIVE/pushed.md"
says "and a command that deletes the remote branch" \
  "git push origin --delete task/pushed" \
  "$SPOOLWAY" queue add --from "$LIVE/pushed.md"
works "nothing was queued" test ! -e "$SPOOLWAY_PROJECT_HOME/queue/pushed.md"
works "and origin still has the branch" \
  git -C "$FORGE/origin.git" rev-parse --verify --quiet refs/heads/task/pushed

must "a branch left on origin for a task that will be queued offline" \
  git -C "$FORGE/origin.git" branch task/offline main
task_doc "$LIVE/offline.md" offline "$BODY" "group: offline" "base: plan/live"
ORIGIN_URL=$(git remote get-url origin)
must "origin points at a path nothing answers on" \
  git remote set-url origin "$LIVE/no-such-origin.git"
says "queue add queues a task when origin cannot be asked" "queued offline" \
  "$SPOOLWAY" queue add --from "$LIVE/offline.md"
must "origin is back" git remote set-url origin "$ORIGIN_URL"

# An `origin` that hangs on the question. `queue add` lists origin's branches
# once for the whole batch, and that ask is given up on after ten seconds. A
# batch of three that paid the limit at every check would hold the person for
# over a minute with nothing printed. The one listing, or its failure, is read
# by every check, so the batch waits one limit and every task still queues. The transport is the person's own `core.sshCommand`,
# a script that holds `git ls-remote` and serves everything else.
for n in 1 2 3; do
  task_doc "$LIVE/slow$n.md" "slow$n" "$BODY" "group: slow$n" "base: plan/live"
done
ORIGIN_URL=$(git remote get-url origin)
cat > "$LIVE/slow-ssh.sh" <<SH
#!/bin/sh
if ps -o args= -p \$PPID | grep -q ' ls-remote '; then
  ps -o pgid= -p \$\$ | tr -d ' ' > '$LIVE/slow-group'
  sleep 40
fi
exec git-upload-pack '$FORGE/origin.git'
SH
chmod +x "$LIVE/slow-ssh.sh"
must "origin is an ssh url" \
  git remote set-url origin ssh://spoolway-e2e.invalid/nowhere.git
must "the person's own ssh command holds a question about branches" \
  git config core.sshCommand "$LIVE/slow-ssh.sh"
SLOW_FROM=$SECONDS
slow_batch() {
  "$SPOOLWAY" queue add --from "$LIVE/slow1.md" --from "$LIVE/slow2.md" \
    --from "$LIVE/slow3.md"
}
says "a batch queues its tasks when origin never answers" "queued slow1" slow_batch
SLOW_FOR=$((SECONDS - SLOW_FROM))
works "origin really held the question" test -s "$LIVE/slow-group"
if [ "$SLOW_FOR" -lt 25 ]; then
  ok "and it waited about one limit, not one per ask (${SLOW_FOR}s)"
else
  bad "and it waited about one limit, not one per ask (${SLOW_FOR}s)"
fi
for n in 1 2 3; do
  works "slow$n is queued" test -e "$SPOOLWAY_PROJECT_HOME/queue/slow$n.md"
done
if [ -s "$LIVE/slow-group" ]; then
  kill -TERM -- "-$(cat "$LIVE/slow-group")" 2>/dev/null
fi
git config --unset core.sshCommand
must "origin is back" git remote set-url origin "$ORIGIN_URL"
# Taken out again so the dispatcher below has only the two tasks it is about.
for n in 1 2 3; do
  must "slow$n is unqueued" "$SPOOLWAY" queue unqueue "slow$n"
done

# A fetch that hangs. `origin` is pointed at an ssh url whose transport is the
# person's own `core.sshCommand`, a script that serves every call from the
# real bare repo except a fetch, which it holds. Pushes keep going to the real
# bare repo through `pushurl`. Both tasks are queued first, because `queue add`
# itself asks `origin` whether the base exists and is not what this case is
# about. The stuck task's base is an `origin` branch nothing here has fetched,
# so its cut fetches. The other task's base is local, but a task that follows
# its own base is cut from `origin/<base>`, so its cut fetches too. Each fetch
# is bounded, so it must still start once the stuck task's fetches and its own
# have stopped, before the transport would answer.
dispatcher_stop
HUNG_BASE=task/gh-415-hung
must "a branch made only in the bare origin for the stuck fetch" \
  git -C "$FORGE/origin.git" branch "$HUNG_BASE" main
echo hang > "$CTL/stuck"
echo hang > "$CTL/free"
task_doc "$LIVE/stuck.md" stuck "$BODY" "group: stuck" "base: $HUNG_BASE"
task_doc "$LIVE/free.md" free "$BODY" "group: free" "base: plan/live"
must "a task on the remote-only base queues" \
  "$SPOOLWAY" queue add --from "$LIVE/stuck.md"
must "an unrelated task on a local base queues" \
  "$SPOOLWAY" queue add --from "$LIVE/free.md"

ORIGIN_URL=$(git remote get-url origin)
# The transport answers `git ls-remote`, which the dispatcher runs to check a
# start branch exists, by serving the real origin itself. It holds `git fetch`,
# which is the call this case is about, for longer than the fetch's bound, and
# first writes down the process group it is held in, so the cleanup below can
# end that group and nothing else. `ps` rather than /proc, which macOS does
# not have.
cat > "$LIVE/hung-ssh.sh" <<SH
#!/bin/sh
if ps -o args= -p \$PPID | grep -q ' fetch '; then
  ps -o pgid= -p \$\$ | tr -d ' ' > '$LIVE/hung-group'
  sleep 40
fi
exec git-upload-pack '$FORGE/origin.git'
SH
chmod +x "$LIVE/hung-ssh.sh"
must "fetches go to an ssh url" \
  git remote set-url origin ssh://spoolway-e2e.invalid/nowhere.git
must "pushes still go to the real origin" \
  git remote set-url --push origin "$ORIGIN_URL"
must "the person's own ssh command is one that hangs on a fetch" \
  git config core.sshCommand "$LIVE/hung-ssh.sh"

if drive free implement 60; then
  ok "an unrelated task starts while another task's fetch hangs"
else
  bad "an unrelated task starts while another task's fetch hangs (at \`$(stage_of free)\`)"
fi
# The stopped fetch is written to the problem log, with the base it was for.
# The dispatcher writes it once the pass that made the cut is over, which can
# be after the task shows on `implement`, so it is waited for.
PROBLEM_LOG="$HOME/.spoolway/logs/$(basename "$SPOOLWAY_PROJECT_HOME").log"
hung_fetch_logged() {
  grep -E -q "^[^ ]+  git\.fetch-failed  v=[^ ]+ base=$HUNG_BASE  .*did not finish within 10s" \
    "$PROBLEM_LOG"
}
if poll_until 30 hung_fetch_logged; then
  ok "the stopped fetch is in the problem log as git.fetch-failed, with its base"
else
  bad "the stopped fetch is in the problem log as git.fetch-failed, with its base"
  sed 's/^/        /' "$PROBLEM_LOG" 2>/dev/null | head -20
fi
dispatcher_stop
# The fetch runs in a process group of its own, so stopping the dispatcher
# does not reach one still in flight. That group holds git, the script and its
# `sleep`, and ending it takes them together.
if [ -s "$LIVE/hung-group" ]; then
  kill -TERM -- "-$(cat "$LIVE/hung-group")" 2>/dev/null
fi
git config --unset core.sshCommand
git remote set-url origin "$ORIGIN_URL"

finish
