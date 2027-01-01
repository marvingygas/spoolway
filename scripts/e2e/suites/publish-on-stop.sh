#!/usr/bin/env bash
# A dispatcher that shares its ledger publishes once more when it stops.
#
# With `[shared] dir` set, a run publishes when it starts and then once per
# `publish_every`, an hour by default. A run shorter than that would publish
# only before any of its tasks finished. So the stop — the queue emptying, or
# ctrl-c — must publish once more, and the team's share then holds the task
# files the run archived.
#
# What a unit test cannot reach is the loop itself: a real `spoolway dispatch`
# running a task to `done` and leaving by either way out, with the share read
# from disk afterwards. The dispatcher is started here rather than through
# `dispatcher_start`, whose supervisor starts `dispatch` again after a stop and
# would publish at that start, hiding the stop's own publish.
#
# covers: shared.dir — a dispatcher that stops on an empty queue publishes the tasks it archived
# covers: shared.dir — a dispatcher stopped with ctrl-c publishes the tasks it archived
# covers: shared.dir — a dispatcher with sharing off publishes nothing when it stops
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
SHARE="$LIVE/share"

new_forge "$LIVE/forge"
install_agents "$LIVE/bin" "$CTL" "" "" "" "$FORGE"

new_repo "$LIVE/proj"
configure_project plan/live
publish plan/live

BODY="$LIVE/body.md"
task_body "$BODY"

# The shared copy of a finished task, wherever the share keeps the host's folder.
shared_task() { find "$SHARE" -path '*/tasks/*' -name "$1.md" 2>/dev/null | head -1; }

# Whether a task has finished: out of the queue and in the archive.
archived() { [ -z "$(stage_of "$1")" ] && [ -e "$SPOOLWAY_PROJECT_HOME/archive/$1.md" ]; }

# Runs `spoolway dispatch` on its own, in the background, and remembers its pid.
start_dispatch() {
  "$SPOOLWAY" dispatch >> "$LIVE/dispatch-$1.log" 2>&1 &
  DISPATCH_PID=$!
}

# Waits for the dispatcher to leave; fails only when it is still running
# after the limit.
dispatch_gone() {
  poll_while "${1:-60}" kill -0 "$DISPATCH_PID" || return 1
  wait "$DISPATCH_PID" 2>/dev/null
  return 0
}

# ------------------------------------------------------------ the queue empties
must "sharing is on" "$SPOOLWAY" config set shared.dir "$SHARE"
must "under a name" "$SPOOLWAY" config set shared.person alice

task_doc "$LIVE/empties.md" empties "$BODY" "group: stop"
must "the task queues" "$SPOOLWAY" queue add --from "$LIVE/empties.md"
start_dispatch empties
poll_until 150 archived empties || true
if dispatch_gone 60; then ok "the dispatcher stops by itself when the queue is empty"
else bad "the dispatcher stops by itself when the queue is empty"; kill "$DISPATCH_PID" 2>/dev/null; fi
has "it said why" "queue is empty — every task is done. stopping." "$LIVE/dispatch-empties.log"
if [ -n "$(shared_task empties)" ]; then ok "the share holds the task the run finished"
else bad "the share holds the task the run finished"; find "$SHARE" 2>/dev/null | sed 's/^/        /'; fi

# ------------------------------------------------------------------- ctrl-c
# A second task is paused so the queue is never empty and the run is still
# going when the interrupt comes.
task_doc "$LIVE/held.md" held "$BODY" "group: held"
must "the held task queues" "$SPOOLWAY" queue add --from "$LIVE/held.md"
must "and is paused" "$SPOOLWAY" queue pause held
task_doc "$LIVE/interrupted.md" interrupted "$BODY" "group: stop2"
must "the task queues" "$SPOOLWAY" queue add --from "$LIVE/interrupted.md"
start_dispatch interrupted
poll_until 150 archived interrupted || true
kill -INT "$DISPATCH_PID" 2>/dev/null
if dispatch_gone 60; then ok "the dispatcher leaves on ctrl-c"
else bad "the dispatcher leaves on ctrl-c"; kill -KILL "$DISPATCH_PID" 2>/dev/null; fi
if [ -n "$(shared_task interrupted)" ]; then ok "the share holds the task finished before the ctrl-c"
else bad "the share holds the task finished before the ctrl-c"; find "$SHARE" 2>/dev/null | sed 's/^/        /'; fi

# --------------------------------------------------------------- sharing off
must "sharing is turned off" "$SPOOLWAY" config set shared.dir ""
must "the held task resumes" "$SPOOLWAY" queue resume held
rm -rf "$SHARE"
start_dispatch off
poll_until 150 archived held || true
dispatch_gone 60 || kill "$DISPATCH_PID" 2>/dev/null
works "a stop with sharing off writes nothing to the share" test ! -e "$SHARE"

finish
