#!/usr/bin/env bash
# The ways a run ends badly, held against a real dispatcher and real detached
# lanes — a hard kill with lanes live, the stale lock it leaves, a restart
# over a still-running lane, a lane that reports with nobody listening, and a
# stop that leaves every lane running.
#
# `SPOOLWAY_TEST_BACKEND=headless` makes every lane a real `setsid` process of
# its own — see `fixture.sh` — which is what makes a kill of the
# *dispatcher's* group the disaster scenario exactly: the lane is in a
# session of its own by construction, and survives untouched. So most of
# this suite kills the dispatcher directly, by pid, rather than through
# `lib.sh`'s `dispatcher_start`/`dispatcher_stop` pair — those exist to keep
# one dispatcher running across a suite's whole life, and every case here
# wants to end one on purpose and look at what it left behind.
#
# A mid-turn lane, everywhere one is needed, is the `hang` mode `agents/pi`
# already has — it sleeps for five minutes and never reports on its own —
# reached either by naming a task `hang` directly or, where a case wants a
# name of its own, by seeding `$CTL/<task>` with `hang` before it queues: the
# stand-in reads that file before it reads its own task id.
#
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

install_agents "$LIVE/bin" "$CTL"
new_repo "$LIVE/proj"
configure_project plan/disaster

BODY="$LIVE/body.md"
task_body "$BODY"

# queue_hang <task-id>
#
# A task whose implement lane never returns on its own: `agents/pi` sleeps on
# `hang` or `vanish` as its own task id, and on anything a ctl file names —
# see the stand-in's own comment on which one wins. Named tasks other than
# `hang` itself need the file; `hang` needs nothing; both go through this one
# helper so every case reads the same.
#
# Each case is a group of its own, named after itself: a group is one chain,
# and several cases leave a task parked while the next one queues, which a
# shared group would refuse as a second root.
queue_hang() {
  local id=$1
  mkdir -p "$CTL"
  [ "$id" = hang ] || echo hang > "$CTL/$id"
  task_doc "$LIVE/$id.md" "$id" "$BODY" "group: $id"
  must "$id queues" "$SPOOLWAY" queue add --from "$LIVE/$id.md"
}

# Kill the tracked dispatcher's whole process group with `sig`, and wait for
# every member of it to be gone before handing control back — a case that
# asserted the very next instant would be racing the signal's own delivery
# rather than testing anything about spoolway.
kill_dispatcher() {
  local sig=$1
  [ -n "${E2E_DISPATCHER_PID:-}" ] || return 0
  kill "-$sig" -- "-$E2E_DISPATCHER_PID" 2>/dev/null
  poll_while 10 kill -0 -- "-$E2E_DISPATCHER_PID"
  E2E_DISPATCHER_PID=""
}

# The other way a run ends: `ctrl-c`, caught by
# `crate::platform::stop::catch_interrupt` and answered by `dispatch::stop` —
# the sweep several of these cases are about. `SIGTERM`, which
# `kill_dispatcher` also offers, is never caught and never runs that path.
#
# `SIGINT` is not an option against `lib.sh`'s own resident dispatcher,
# though: bash ignores `SIGINT` of its own accord while it is waiting on a
# foreground child — the standard shell answer to `ctrl-c`, so that the shell
# survives a child that catches the signal and keeps going — and
# `dispatcher_start`'s supervisor is exactly that shape, a `while` loop
# waiting on `"$spoolway" dispatch`. `spoolway` catches the signal, sweeps,
# and exits *cleanly* — which the loop reads as "round again" and relaunches
# within half a second, so a case watching for the process to be gone would
# be watching a dispatcher that came straight back, under a different pid,
# and picked up whatever else was queued. Found by watching one do exactly
# that: `stopping: gave back 1 worktree(s)` immediately followed by another
# `started`, in a suite run that kept every lane it was meant to end.
#
# One turn on its own, `exec`'d rather than looped, is what makes `SIGINT`
# final: the pid a case signals is the pid of `spoolway` itself, with no
# shell left standing over it to call it again.
one_shot_start() {
  local pidfile="$LIVE/one-shot.pid"
  rm -f "$pidfile"
  setsid bash -c 'echo $$ >"$1"; shift; exec "$@"' \
    _ "$pidfile" "$SPOOLWAY" dispatch \
    >>"$E2E_DISPATCH_LOG" 2>&1 &
  poll_until 10 test -s "$pidfile" || {
    printf '  \033[31mSETUP\033[0m the one-shot dispatcher never started\n' >&2
    exit 2
  }
  cat "$pidfile"
}

# The board is bare `spoolway`'s dispatch tab, kept open by `lib.sh`'s
# `screen_start` with every frame it draws written to one log for the whole
# suite.
BOARD_LOG="$LIVE/board.out"

# `ctrl-c`, and wait for that one process — no group needed, since
# `one_shot_start` never leaves a shell above it to also be a member of one.
one_shot_stop() {
  local pid=$1
  [ -n "$pid" ] || return 0
  kill -INT "$pid" 2>/dev/null
  poll_while 15 kill -0 "$pid"
}

# Any resident supervisor a case left running, ended hard, so a one-shot pass
# later in the suite never has to race a second dispatcher for the lock. A
# stop no longer gives back anything on its own — see `forget` below for what
# actually reclaims a task's checkout — so there is nothing else left for this
# to do. Not a check itself — nothing here calls `ok` or `bad` — so it costs
# nothing on the tally either way.
sweep() {
  kill_dispatcher KILL
}

# What a person abandoning a task by hand would do — there is no `queue
# remove`, because there is ordinarily no reason to want one, and a stop no
# longer reclaims a checkout either. So this suite's own housekeeping does
# what both used to: the lane's process group is killed outright, its worktree and
# branch go back with git directly, and the task file itself leaves the
# queue. Named for the stage the task is still sitting on — a swept task was
# never a *done* one, so its lane keeps the name of the step it stood on
# rather than any step it never reached.
#
# This suite's own `hang`-mode tasks never report, so nothing ever moves them
# on; left in the queue, every pass from here on would restart one for no
# reason a later case is asking about.
forget() {
  local id=$1 lane pid wt
  lane="$id · $(stage_of "$id")"
  pid=$(cat "$SPOOLWAY_PROJECT_HOME/headless/$lane.pid" 2>/dev/null)
  kill_lane_group "$pid"
  wt=$(worktree_of "$id")
  [ -n "$wt" ] && git worktree remove --force "$wt" 2>/dev/null
  git branch -D "task/$id" 2>/dev/null
  rm -f "$SPOOLWAY_PROJECT_HOME/queue/$id.md"
  true
}

# ------------------------------------------------------- a hard kill, live
dispatcher_start
queue_hang hang
PID1=$(lane_pid "hang · implement" 20)
WT1=$(worktree_of hang)
if [ -n "$PID1" ] && [ -n "$WT1" ]; then
  kill_dispatcher KILL
  if kill -0 "$PID1" 2>/dev/null \
     && [ "$(stage_of hang)" = implement ] \
     && [ -d "$WT1" ]; then
    ok "a kill leaves every lane running and the queue where it stood"
  else
    bad "a kill leaves every lane running and the queue where it stood"
    printf '        lane pid %s alive: %s, stage: %s, worktree: %s\n' \
      "$PID1" "$(kill -0 "$PID1" 2>/dev/null && echo yes || echo no)" \
      "$(stage_of hang)" "$([ -d "$WT1" ] && echo present || echo gone)"
  fi
else
  bad "a kill leaves every lane running and the queue where it stood (the lane never started)"
fi

# --------------------------------------------------- the lock it left behind
LOCKFILE="$SPOOLWAY_PROJECT_HOME/dispatch.pid"
OLD_LOCK_PID=$(head -1 "$LOCKFILE" 2>/dev/null || true)
new_holder() {
  local p
  p=$(head -1 "$LOCKFILE" 2>/dev/null) || return 1
  [ -n "$p" ] && [ "$p" != "$OLD_LOCK_PID" ] && kill -0 "$p" 2>/dev/null
}
# Never deleted by this suite — `Lock::acquire` is what has to see through a
# dead pid on its own, or this is testing a suite's own housekeeping instead.
dispatcher_start
if [ -n "$OLD_LOCK_PID" ] && ! kill -0 "$OLD_LOCK_PID" 2>/dev/null \
   && poll_until 10 new_holder \
   && ! grep -q 'dispatcher already running' "$E2E_DISPATCH_LOG"; then
  ok "the lock file a killed dispatcher left behind is not a holder"
else
  bad "the lock file a killed dispatcher left behind is not a holder"
  printf '        old holder: %s, lock now: %s\n' "$OLD_LOCK_PID" "$(cat "$LOCKFILE" 2>/dev/null)"
fi

# The takeover is in the project's problem log with the pid the killed
# dispatcher left in the lock, and the restart opened its own run with a
# `dispatcher.started` line naming its pid and herdr. The OS is not matched:
# the line names it the way Rust does (`macos`), not the way `uname` does.
RESTART_LOG="$HOME/.spoolway/logs/$(basename "$SPOOLWAY_PROJECT_HOME").log"
restart_logged() {
  local p
  p=$(head -1 "$LOCKFILE" 2>/dev/null) || return 1
  grep -aq "lock.taken-over .*dead=$OLD_LOCK_PID " "$RESTART_LOG" 2>/dev/null \
    && grep -aq "dispatcher.started .*pid=$p .*herdr " "$RESTART_LOG" 2>/dev/null
}
if poll_until 10 restart_logged; then
  ok "a restart over a killed dispatcher's lock logs the takeover and its own start"
else
  bad "a restart over a killed dispatcher's lock logs the takeover and its own start"
  grep -a 'lock\.\|dispatcher\.' "$RESTART_LOG" 2>/dev/null | sed 's/^/        log: /'
fi

# ------------------------------------------------ a restart, over a live lane
# The dispatcher just (re)started above is running now, with `hang`'s lane
# from the very first case still alive and unreported. Its own reconciliation
# — matching a task's step against `Mux::list_lanes` — is what has to notice
# that and leave it alone; nothing here is asked to hold that promise, only
# to watch it kept over several passes rather than one. Two passes cost a
# real PROBE_INTERVAL each now — no --interval knob left to shrink it — so
# the wait has to clear twenty seconds of dispatcher time, not fifteen.
STARTS_BEFORE=$(grep -c 'started hang · implement' "$E2E_DISPATCH_LOG" 2>/dev/null || true)
PASSES_BEFORE=$(grep -c 'lanes still working\|nothing to do' "$E2E_DISPATCH_LOG" 2>/dev/null || true)
passed_twice_more() {
  local now
  now=$(grep -c 'lanes still working\|nothing to do' "$E2E_DISPATCH_LOG" 2>/dev/null || true)
  [ "${now:-0}" -ge "$(( ${PASSES_BEFORE:-0} + 2 ))" ]
}
if poll_until 30 passed_twice_more; then
  STARTS_AFTER=$(grep -c 'started hang · implement' "$E2E_DISPATCH_LOG" 2>/dev/null || true)
  PID_NOW=$(cat "$SPOOLWAY_PROJECT_HOME/headless/hang · implement.pid" 2>/dev/null || true)
  if [ "$STARTS_AFTER" = "$STARTS_BEFORE" ] && [ "$PID_NOW" = "$PID1" ] && kill -0 "$PID1" 2>/dev/null; then
    ok "a restarted dispatcher leaves a live lane alone instead of starting a second"
  else
    bad "a restarted dispatcher leaves a live lane alone instead of starting a second"
    printf '        starts before/after: %s/%s, pid then/now: %s/%s\n' \
      "$STARTS_BEFORE" "$STARTS_AFTER" "$PID1" "$PID_NOW"
  fi
else
  bad "a restarted dispatcher leaves a live lane alone instead of starting a second (no second pass seen)"
fi

# `hang`'s own lane is done being useful — every case above has read what it
# needed to. Swept here, with the teardown on, so it is not still asleep five
# minutes from now while later cases run, and forgotten outright — `hang`
# never reports, so left in the queue it is only ever restarted for nothing.
sweep
forget hang

# ------------------------------------------- a lock file deleted under a dispatcher
# `dispatch.pid` is removed while its dispatcher runs a lane, and a second
# dispatcher then starts and takes the lock. Two dispatchers must never work
# one queue, so the first stops at its next pass. The lane it started is not
# its to tear down: it keeps running, and the dispatcher now holding the lock
# adopts it instead of starting another.
#
# A unit test cannot reach this: it takes a real lock file, two real
# dispatcher processes and a detached lane that outlives the one that started
# it. The line is waited on in the log, never slept for.
dispatcher_start
queue_hang lostlock
LL_PID=$(lane_pid "lostlock · implement" 20)
if [ -n "$LL_PID" ]; then
  # The pid file lands before the pass writes its `started` line; the count
  # is only a baseline once that line is there.
  poll_until 20 grep -q 'started lostlock · implement' "$E2E_DISPATCH_LOG"
  LL_STARTS=$(grep -c 'started lostlock · implement' "$E2E_DISPATCH_LOG" 2>/dev/null || true)
  FIRST_HOLDER=$(head -1 "$LOCKFILE" 2>/dev/null)
  rm -f "$LOCKFILE"
  LL_SECOND=$(one_shot_start)
  lock_taken() { [ "$(head -1 "$LOCKFILE" 2>/dev/null)" = "$LL_SECOND" ]; }
  lock_loss_said() { grep -q 'no longer names this dispatcher' "$E2E_DISPATCH_LOG" 2>/dev/null; }
  if poll_until 10 lock_taken && poll_until 40 lock_loss_said; then
    passes_since() {
      grep -c 'lanes still working' "$E2E_DISPATCH_LOG" 2>/dev/null || true
    }
    LL_SEEN=$(passes_since)
    two_more_passes() { [ "$(passes_since)" -ge "$(( LL_SEEN + 2 ))" ]; }
    poll_until 40 two_more_passes
    if kill -0 "$LL_PID" 2>/dev/null \
       && [ "$(stage_of lostlock)" = implement ] \
       && [ "$(grep -c 'started lostlock · implement' "$E2E_DISPATCH_LOG")" = "$LL_STARTS" ] \
       && [ "$(head -1 "$LOCKFILE" 2>/dev/null)" = "$LL_SECOND" ] \
       && ! kill -0 "$FIRST_HOLDER" 2>/dev/null; then
      ok "a dispatcher whose lock file was deleted and re-taken stops, and the new holder adopts its lane"
    else
      bad "a dispatcher whose lock file was deleted and re-taken stops, and the new holder adopts its lane"
      printf '        lane alive: %s, stage: %s, starts %s -> %s, lock: %s (second %s), first alive: %s\n' \
        "$(kill -0 "$LL_PID" 2>/dev/null && echo yes || echo no)" "$(stage_of lostlock)" \
        "$LL_STARTS" "$(grep -c 'started lostlock · implement' "$E2E_DISPATCH_LOG")" \
        "$(head -1 "$LOCKFILE" 2>/dev/null)" "$LL_SECOND" \
        "$(kill -0 "$FIRST_HOLDER" 2>/dev/null && echo yes || echo no)"
    fi
  else
    bad "a dispatcher whose lock file was deleted and re-taken stops, and the new holder adopts its lane (no stop line, or the lock was not re-taken)"
    tail -5 "$E2E_DISPATCH_LOG" | sed 's/^/        /'
  fi
  one_shot_stop "$LL_SECOND"
else
  bad "a dispatcher whose lock file was deleted and re-taken stops, and the new holder adopts its lane (the lane never started)"
fi
sweep
forget lostlock

# ------------------------------------------------ a report, nobody listening
# The claim is about a report that lands with nothing running: the lane says
# it passed, the dispatcher that started it is gone, and the next dispatcher
# to come up reads the report rather than the lane.
#
# This used to raise the interval to sixty seconds, drive `orphan` as far as
# `review` and kill the dispatcher there, on the reading that the interval
# bought "a minute of slack" between the report landing and the pass that
# would read it. It does not. `--interval` bounds an *idle* pass only; with
# work pending the passes chain, so `orphan` walked implement -> review ->
# document -> create-pr -> done inside one second and `review` was never
# observable at all. The scenario could not work as written, and it failed on
# an idle machine, serial, as reliably as it failed in a concurrent tier.
#
# So the window is made instead of caught, the same way `forge.sh` makes its
# own. `linger:` holds the implement turn open for three seconds without
# changing anything else about it — see `agents/pi` — which is a lane that is
# genuinely up and has genuinely not reported. The dispatcher is taken away
# inside that window, and what is waited for afterwards is `review` appearing
# with nothing running at all: `spoolway report` writes the stage move itself,
# so the orphaned lane records its own pass and the task then sits there,
# because there is no pass to carry it on. That is a state, not a window, and
# the assertion below is that a dispatcher coming up finds it.
task_doc "$LIVE/orphan.md" orphan "$BODY" "group: orphan"
mkdir -p "$CTL"
echo "linger:3" > "$CTL/orphan.implement"
dispatcher_start
must "orphan queues" "$SPOOLWAY" queue add --from "$LIVE/orphan.md"
ORPHAN_PID=$(lane_pid "orphan · implement" 30)
if [ -n "$ORPHAN_PID" ]; then
  # Inside the lane's own window: it is running and has reported nothing.
  kill_dispatcher KILL
  orphan_reported() { [ "$(stage_of orphan)" = review ]; }
  if poll_until 30 orphan_reported; then
    ok "a lane whose dispatcher died mid-turn still records its own pass"
    STAGE_ORPHANED=$(stage_of orphan)
    dispatcher_start
    # Read off the Status Log, not off `stage:`. There is nothing to wait for
    # once the pass has read the report: `document` routes on to `create-pr`,
    # which the stand-in passes without a forge, so the task is already
    # sitting on `done` by the time a poll looks. What the claim is
    # about is the hop itself — the pass read the report and routed the task
    # on from the step it was orphaned on — and the task's own log is where
    # that is written down whatever it does afterwards.
    orphan_moved_on() {
      grep -q '→ `document`' "$SPOOLWAY_PROJECT_HOME/queue/orphan.md" 2>/dev/null ||
        grep -q '→ `document`' "$SPOOLWAY_PROJECT_HOME/archive/orphan.md" 2>/dev/null
    }
    if poll_until 20 orphan_moved_on; then
      ok "a lane that reported with no dispatcher up is picked up on the next pass"
    else
      bad "a lane that reported with no dispatcher up is picked up on the next pass"
      printf '        stage while orphaned: %s, stage now: %s\n' \
        "$STAGE_ORPHANED" "$(stage_of orphan)"
    fi
  else
    bad "a lane whose dispatcher died mid-turn still records its own pass"
    printf '        stage with nothing running: %s\n' "$(stage_of orphan)"
    bad "a lane that reported with no dispatcher up is picked up on the next pass (never reached review)"
  fi
else
  bad "a lane whose dispatcher died mid-turn still records its own pass (no lane started)"
  bad "a lane that reported with no dispatcher up is picked up on the next pass (never reached review)"
fi
rm -f "$CTL/orphan.implement"
sweep

# ------------------------------------------------------------- a stop, live
# A stop never removes a worktree, workspace, pane or tab any more — every
# live lane is left exactly where it was.
queue_hang stop-live
OS5=$(one_shot_start)
PID5=$(lane_pid "stop-live · implement" 20)
WT5=$(worktree_of stop-live)
if [ -n "$PID5" ] && [ -n "$WT5" ]; then
  one_shot_stop "$OS5"
  if kill -0 "$PID5" 2>/dev/null && [ -d "$WT5" ] && [ "$(stage_of stop-live)" = implement ]; then
    ok "a stop leaves the lane running and its worktree exactly where it stood"
  else
    bad "a stop leaves the lane running and its worktree exactly where it stood"
    printf '        lane alive: %s, worktree: %s, stage: %s\n' \
      "$(kill -0 "$PID5" 2>/dev/null && echo yes || echo no)" \
      "$([ -d "$WT5" ] && echo present || echo gone)" "$(stage_of stop-live)"
  fi

  # And the next run picks the queue back up: its own reconciliation matches
  # the still-running lane against the task's own stage and leaves it alone,
  # rather than starting a second one over the same worktree — the same
  # promise the earlier "a restart, over a live lane" case holds for a kill.
  STARTS_BEFORE=$(grep -c 'started stop-live · implement' "$E2E_DISPATCH_LOG" 2>/dev/null || true)
  dispatcher_start
  if poll_until 15 bash -c \
       '[ "$(cat "$0/headless/stop-live · implement.pid" 2>/dev/null)" = "$1" ]' \
       "$SPOOLWAY_PROJECT_HOME" "$PID5"; then
    STARTS_AFTER=$(grep -c 'started stop-live · implement' "$E2E_DISPATCH_LOG" 2>/dev/null || true)
    if [ "$STARTS_AFTER" = "$STARTS_BEFORE" ] && kill -0 "$PID5" 2>/dev/null; then
      ok "the next run resumes the same lane rather than starting a second one"
    else
      bad "the next run resumes the same lane rather than starting a second one"
      printf '        starts before/after: %s/%s\n' "$STARTS_BEFORE" "$STARTS_AFTER"
    fi
  else
    bad "the next run resumes the same lane rather than starting a second one (pid file changed)"
  fi
  kill_dispatcher KILL
else
  bad "a stop leaves the lane running and its worktree exactly where it stood (the lane never started)"
  one_shot_stop "$OS5"
fi
sweep
forget stop-live

# ------------------------- a pass problem reaches the project log, not the board
# `sweep` first: the resident supervisor `dispatcher_start` keeps running
# prints every problem as a `  ! ` line, and this case is about the one thing
# that differs when the dispatch tab dispatches instead — nothing here works
# if the resident dispatcher might answer for `problem-log` before the
# screen's own does.
sweep
task_doc "$LIVE/problem-log.md" problem-log "$BODY" "group: problem-log"
must "problem-log queues" "$SPOOLWAY" queue add --from "$LIVE/problem-log.md"
# A stage no pipeline defines is the cheapest real problem to manufacture:
# `Dispatcher::pass` hits it on the very first pass, with nothing else to set
# up first — the "sitting on a step that pipeline ... does not define" arm
# in `src/dispatch.rs`.
sed -i 's/^stage: .*/stage: not-a-real-step/' "$SPOOLWAY_PROJECT_HOME/queue/problem-log.md"

# `problem_log::path` keys this off `$SPOOLWAY_PROJECT_HOME`'s own basename
# now — `<label>-<id>`, not the checkout's plain basename — so it survives
# a rename the same way the home itself does; see `src/problem_log.rs` and
# the `binding-record` task.
PROJECT_LOG="$HOME/.spoolway/logs/$(basename "$SPOOLWAY_PROJECT_HOME").log"
rm -f "$PROJECT_LOG"
# However many lines the board's log already carries — only what lands
# after this point is this case's own to judge.
BEFORE_LINES=$(wc -l < "$BOARD_LOG" 2>/dev/null || echo 0)

screen_start "$BOARD_LOG"
screen_dispatch
if wait_for_text 20 "$PROJECT_LOG" 'not-a-real-step'; then
  ok "a pass problem is appended to the project's own log"
  has "and it leads with its kind, the version and the task" \
    "  task.step-undefined  v=" "$PROJECT_LOG"
else
  bad "a pass problem is appended to the project's own log"
fi
screen_stop

if ! grep -qa '  ! ' < <(tail -n +"$((BEFORE_LINES + 1))" "$BOARD_LOG"); then
  ok "and no problem line reaches the board's own output"
else
  bad "and no problem line reaches the board's own output"
  tail -n +"$((BEFORE_LINES + 1))" "$BOARD_LOG" | sed 's/^/        /'
fi
forget problem-log

# ------------------- an unparsable queue file no longer freezes the pass
# `load_dir` used to return the first parse error for the whole directory, so
# one task hand-edited and left without its closing `---` failed every pass,
# every `spoolway report` and the board at once. Now the bad file is skipped
# and named in the project log, and everything else still moves.
sweep
PROJECT_LOG="$HOME/.spoolway/logs/$(basename "$SPOOLWAY_PROJECT_HOME").log"
rm -f "$PROJECT_LOG"
queue_hang survivor
printf -- '---\nid: broken\nstage: queued\n' \
  > "$SPOOLWAY_PROJECT_HOME/queue/broken.md"

BROKEN_PID=$(one_shot_start)
SURVIVOR_PID=$(lane_pid "survivor · implement" 25)
if [ -n "$SURVIVOR_PID" ] && wait_for_text 20 "$PROJECT_LOG" 'broken.md'; then
  ok "a broken queue file is skipped and named, and the rest of the queue still runs"
else
  bad "a broken queue file is skipped and named, and the rest of the queue still runs"
  printf '        survivor stage: %s, lane pid: %s\n' \
    "$(stage_of survivor)" "${SURVIVOR_PID:-none}"
  grep -i broken "$PROJECT_LOG" 2>/dev/null | sed 's/^/        log: /'
fi
# The file stays broken for several passes, yet the log holds one open line
# for it. Removing it makes the next pass write the one `cleared` line.
# Waits for the dispatcher's own count of passes, not for a time.
poll_until 40 bash -c "jq -e '[.[] | select(.fields | map(.[1]) | index(\"broken.md\")) | select(.passes >= 2)] | length > 0' \"\$1\" >/dev/null 2>&1" _ "$SPOOLWAY_PROJECT_HOME/problems-open.json"
if [ "$(grep -ac 'task.unparsable .*file=broken.md' "$PROJECT_LOG")" = 1 ]; then
  ok "a broken queue file writes one open line while it stays broken"
else
  bad "a broken queue file writes one open line while it stays broken"
  grep -a broken "$PROJECT_LOG" | sed 's/^/        log: /'
fi
rm -f "$SPOOLWAY_PROJECT_HOME/queue/broken.md"
if poll_until 20 grep -aq 'file=broken.md lasted=.* passes=.*  cleared' "$PROJECT_LOG" \
  && [ "$(grep -ac 'file=broken.md' "$PROJECT_LOG")" = 2 ]; then
  ok "and one cleared line once the file is removed"
else
  bad "and one cleared line once the file is removed"
  grep -a broken "$PROJECT_LOG" | sed 's/^/        log: /'
fi
one_shot_stop "$BROKEN_PID"
forget survivor

# --------- the retention sweep spares a queued task's scratch and headless state
# (and its `commands/` and `tracking/` run files: a swept exit code makes a
# finished command step or hook run again)
# `retain::sweep_now` runs on every command's startup and deletes byproduct
# entries older than `housekeeping.retention_days`. `scratch/<id>` is what a
# lane is handed as `$SPOOLWAY_SCRATCH` — planner output and all — and
# `headless/` holds the record a running lane is read back through. An entry
# in either must survive for as long as its task is still in the queue,
# whatever stage it sits on, or `spoolway resume` comes back to a lane with
# nothing under it.
sweep
must "a short retention window" "$SPOOLWAY" config set housekeeping.retention_days 1
HOME_DIR=$SPOOLWAY_PROJECT_HOME
queue_hang retained
mkdir -p "$HOME_DIR/scratch/retained" "$HOME_DIR/headless"
echo 'planner output' > "$HOME_DIR/scratch/retained/plan.md"
echo '{}' > "$HOME_DIR/headless/retained · implement.json"
mkdir -p "$HOME_DIR/commands" "$HOME_DIR/tracking"
echo 0 > "$HOME_DIR/commands/retained · check.exit"
echo 0 > "$HOME_DIR/tracking/retained · paused.exit"
# Backdated well past the window — a directory's own mtime does not move while
# a lane only writes files into it, which is the whole trap.
touch -d '3 days ago' \
  "$HOME_DIR/scratch/retained" "$HOME_DIR/scratch/retained/plan.md" \
  "$HOME_DIR/headless/retained · implement.json" \
  "$HOME_DIR/commands/retained · check.exit" \
  "$HOME_DIR/tracking/retained · paused.exit"
"$SPOOLWAY" queue list >/dev/null 2>&1 || true
if [ -f "$HOME_DIR/scratch/retained/plan.md" ] \
   && [ -f "$HOME_DIR/headless/retained · implement.json" ] \
   && [ -f "$HOME_DIR/commands/retained · check.exit" ] \
   && [ -f "$HOME_DIR/tracking/retained · paused.exit" ]; then
  ok "the sweep spares a queued task's scratch, headless, commands and tracking state"
else
  bad "the sweep spares a queued task's scratch, headless, commands and tracking state"
  printf '        scratch: %s, headless: %s, commands: %s, tracking: %s\n' \
    "$([ -f "$HOME_DIR/scratch/retained/plan.md" ] && echo present || echo gone)" \
    "$([ -f "$HOME_DIR/headless/retained · implement.json" ] && echo present || echo gone)" \
    "$([ -f "$HOME_DIR/commands/retained · check.exit" ] && echo present || echo gone)" \
    "$([ -f "$HOME_DIR/tracking/retained · paused.exit" ] && echo present || echo gone)"
fi
# Once the task leaves the queue the same aged entries do age out.
forget retained
"$SPOOLWAY" queue list >/dev/null 2>&1 || true
if [ ! -e "$HOME_DIR/scratch/retained" ] \
   && [ ! -e "$HOME_DIR/headless/retained · implement.json" ] \
   && [ ! -e "$HOME_DIR/commands/retained · check.exit" ] \
   && [ ! -e "$HOME_DIR/tracking/retained · paused.exit" ]; then
  ok "and once its task is gone from the queue they age out as before"
else
  bad "and once its task is gone from the queue they age out as before"
  printf '        scratch: %s, headless: %s, commands: %s, tracking: %s\n' \
    "$([ -e "$HOME_DIR/scratch/retained" ] && echo present || echo gone)" \
    "$([ -e "$HOME_DIR/headless/retained · implement.json" ] && echo present || echo gone)" \
    "$([ -e "$HOME_DIR/commands/retained · check.exit" ] && echo present || echo gone)" \
    "$([ -e "$HOME_DIR/tracking/retained · paused.exit" ] && echo present || echo gone)"
fi
must "retention back to the default" "$SPOOLWAY" config set housekeeping.retention_days 30

# ------------- the retired local-model warning never draws
# The footer's slot counts only ever see the lanes spoolway started, but that
# gap is exactly as true of a manually started cloud session as a local
# one — see docs/dispatcher.md's own accounting for what "slots" counts. The
# board used to single out a `local = true` model with a standing line saying
# manually started sessions are not considered by the slots pool; it draws no
# such line any more, flagged or not — the pooled-slots figure for the model
# itself is a separate thing and is unaffected.
#
# covers: models.<glob>.local — the board never renders the retired manual-session warning, whether or not a queued task's model is flagged local
sweep
LOCAL_MODEL=$(local_model)   # `fake-local`, the model the mock's local steps name
queue_hang localnote          # a task whose default pipeline routes through that step

# Unflagged: no reason to expect the warning, and none appears.
BEFORE=$(wc -l < "$BOARD_LOG" 2>/dev/null || echo 0)
screen_start "$BOARD_LOG"
screen_board
poll_until 15 screen_drew_since "$BEFORE" "slots"
if grep -qaF "not considered by the slots pool" < <(tail -n +"$((BEFORE + 1))" "$BOARD_LOG"); then
  bad "no board frame carries the retired warning (model unflagged)"
  tail -n +"$((BEFORE + 1))" "$BOARD_LOG" | sed 's/^/        /'
else
  ok "no board frame carries the retired warning (model unflagged)"
fi
screen_stop

# Flagged local, and given a pool of its own, `pi` — the profile
# `localnote`'s `implement` step names — still earns a figure on the slots
# row of the frame, with no lane of its own ever started: `slots_used` widens
# `agent_model` over every queued task's whole pipeline, not only its live
# lanes. That accounting is untouched by this task; only the warning beside
# it is gone.
must "flag the model local" "$SPOOLWAY" config set "models.$LOCAL_MODEL.local" true
must "give the model a pool" "$SPOOLWAY" config set "models.$LOCAL_MODEL.slots" 3
BEFORE=$(wc -l < "$BOARD_LOG" 2>/dev/null || echo 0)
screen_start "$BOARD_LOG"
screen_board
if poll_until 20 screen_drew_since "$BEFORE" "$LOCAL_MODEL"; then
  ok "the board still names the pooled model on its slots row"
else
  bad "the board still names the pooled model on its slots row"
  tail -n +"$((BEFORE + 1))" "$BOARD_LOG" | sed 's/^/        /'
fi
tail -n +"$((BEFORE + 1))" "$BOARD_LOG" > "$LIVE/local-pool.out"
# `pi`'s figure on the slots row carries two parts: the profile's own
# (`pi n/∞`, since `pi` has no `concurrency` of its own) and, after it, the
# pool's model and its figure against the model's own cap (`fake-local n/3`).
# Neither live count is asserted — `localnote`'s hung `implement` lane may or
# may not have been dispatched yet by this point, and either way is beside
# what this case is about: the `/3` cap is there at all, beside the model it
# belongs to, off the queued pipeline's own step, whether or not a lane is
# live.
if python3 - "$LIVE/local-pool.out" "$LOCAL_MODEL" <<'PY'
import re
import sys

data = open(sys.argv[1], "rb").read()
data = re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]", b"", data)
model = sys.argv[2].encode()
pool = re.compile(
    rb"slots {2}.*\bpi \d+/(?:\d+|\xe2\x88\x9e) "
    + re.escape(model)
    + rb" \d+/3\b"
)
sys.exit(0 if pool.search(data) else 1)
PY
then
  ok "the pooled slots row names the flagged model"
else
  bad "the pooled slots row names the flagged model"
  sed 's/^/        /' "$LIVE/local-pool.out"
fi
if grep -qF "not considered by the slots pool" "$LIVE/local-pool.out"; then
  bad "flagging a model local does not bring the retired warning back"
  sed 's/^/        /' "$LIVE/local-pool.out"
else
  ok "flagging a model local does not bring the retired warning back"
fi
screen_stop
forget localnote

# ---------------- `spoolway eval` banks no catch-up line for a live lane
# The settled-lane sweep catches up the turns that arrive in a transcript
# after the dispatcher tore its lane down. A lane still in flight is not
# that: its spend is the dispatcher's to bank at teardown, diffed against a
# snapshot the pass read once, so a line `spoolway eval` slipped in behind
# it is counted twice. The sweep skips any session `lanes.json` still names
# — held here against a real dispatcher with a real lane asleep, and a
# ledger line already naming that session so the sweep would otherwise read
# its transcript and bank the delta.
sweep
echo 4000 > "$CTL/transcript"   # the mock writes a transcript for its lanes
dispatcher_start
queue_hang evallive
EVAL_PID=$(lane_pid "evallive · implement" 20)
poll_until 15 lane_on_record "evallive · implement"
SID=$(sed -n 's/.*"session": *"\([^"]*\)".*/\1/p' \
        "$SPOOLWAY_PROJECT_HOME/lanes.json" | head -1)
if [ -n "$EVAL_PID" ] && [ -n "$SID" ]; then
  # A line as though a prior step of this same session had already been
  # banked, dated far in the past so only the live-lane guard — not the
  # sweep's mtime gate — is what keeps the (newer) transcript unread.
  printf '{"ts":"2020-01-01T00:00:00+00:00","task":"evallive","step":"implement","pipeline":"disaster","agent":"pi","kind":"pi","model":"fake-local","session":"%s","turns":1,"tokens":{"input":10,"output":16}}\n' \
    "$SID" >> "$SPOOLWAY_PROJECT_HOME/usage.jsonl"
  BEFORE=$(grep -c "\"session\":\"$SID\"" "$SPOOLWAY_PROJECT_HOME/usage.jsonl")
  # `eval` itself has to succeed: a crash or refusal leaves the ledger
  # untouched too, and asserting "no line appeared" over that would pass for
  # the wrong reason.
  if "$SPOOLWAY" eval >/dev/null 2>&1; then
    AFTER=$(grep -c "\"session\":\"$SID\"" "$SPOOLWAY_PROJECT_HOME/usage.jsonl")
    if [ "$AFTER" = "$BEFORE" ]; then
      ok "\`spoolway eval\` banks no catch-up line for a lane still in flight"
    else
      bad "\`spoolway eval\` banks no catch-up line for a lane still in flight"
      printf '        ledger lines for %s before/after: %s/%s\n' "$SID" "$BEFORE" "$AFTER"
    fi
  else
    bad "\`spoolway eval\` exited non-zero — cannot judge whether its sweep banked a line"
  fi
else
  bad "\`spoolway eval\` banks no catch-up line for a lane still in flight (the lane never started)"
fi
: > "$CTL/transcript"
sweep
forget evallive

# ------------------------------------------- killed during the worktree cut
# `git worktree add` is not atomic: a dispatcher killed inside it leaves the
# checkout registered and part populated, git's `initializing` lock on its
# entry and a stale `index.lock`, with `run` and `base_commit` on the task but
# no `workspace_id` or `worktree_path`, and no lane ever started. A real kill
# timed to land inside the cut is a race against git's own speed, so the case
# builds that state directly and lets a dispatcher find it.
sweep
queue_hang cutkill
CUT_WT="$SPOOLWAY_PROJECT_HOME/worktrees/task-cutkill"
CUT_BASE=$(git rev-parse HEAD)
CUT_FILES=$(git ls-files | wc -l)
git worktree add -q --no-track -b task/cutkill "$CUT_WT" "$CUT_BASE"
git -C "$CUT_WT" ls-files | while read -r f; do rm -f "$CUT_WT/$f"; done
CUT_ADMIN="$(git rev-parse --git-common-dir)/worktrees/task-cutkill"
: > "$CUT_ADMIN/index.lock"
echo initializing > "$CUT_ADMIN/locked"
sed -i -e "/^id:/a run: rbcut0001" -e "/^id:/a base_commit: $CUT_BASE" \
  "$SPOOLWAY_PROJECT_HOME/queue/cutkill.md"
dispatcher_start
CUT_PID=$(lane_pid "cutkill · implement" 20)
if [ -n "$CUT_PID" ] \
   && ! front cutkill | grep -q '^borrowed: true' \
   && [ "$(git -C "$(worktree_of cutkill)" ls-files | wc -l)" = "$CUT_FILES" ] \
   && [ -z "$(git -C "$(worktree_of cutkill)" status --porcelain)" ] \
   && [ ! -e "$CUT_ADMIN/index.lock" ]; then
  ok "a worktree cut a kill left half done is cut again, not borrowed"
else
  bad "a worktree cut a kill left half done is cut again, not borrowed"
  printf '        lane pid: %s, stage: %s, borrowed: %s\n' "$CUT_PID" \
    "$(stage_of cutkill)" "$(front cutkill | grep '^borrowed:')"
  front cutkill | tail -6 | sed 's/^/        /'
fi
sweep
forget cutkill

# ---------------------------------------- killed during the worktree removal
# The same for `git worktree remove`: the task sits on `done` with its tree
# part deleted, and the removal marker cleanup writes before it starts is on
# disk, holding the run it was written for. The restart must finish the
# removal without committing the missing files to the branch, which the
# dependent is cut from.
dispatcher_start
queue_hang rmkill
echo hang > "$CTL/rmdep"
task_doc "$LIVE/rmdep.md" rmdep "$BODY" "group: rmkill" "depends_on: [rmkill]"
must "rmdep queues" "$SPOOLWAY" queue add --from "$LIVE/rmdep.md"
RM_PID=$(lane_pid "rmkill · implement" 20)
RM_WT=$(worktree_of rmkill)
if [ -n "$RM_PID" ] && [ -n "$RM_WT" ] && [ -d "$RM_WT" ]; then
  kill_dispatcher KILL
  kill -9 "$RM_PID" 2>/dev/null
  RM_TIP=$(git rev-parse task/rmkill)
  RM_BASE=$(git branch --show-current)
  git -C "$RM_WT" ls-files | tail -n +2 | while read -r f; do rm -f "$RM_WT/$f"; done
  mkdir -p "$SPOOLWAY_PROJECT_HOME/removing"
  front rmkill | sed -n 's/^run: *//p' | tr -d '\n' \
    > "$SPOOLWAY_PROJECT_HOME/removing/rmkill"
  sed -i 's/^stage: .*/stage: done/' "$SPOOLWAY_PROJECT_HOME/queue/rmkill.md"
  dispatcher_start
  poll_until 30 test -f "$SPOOLWAY_PROJECT_HOME/archive/rmkill.md"
  RMDEP_PID=$(lane_pid "rmdep · implement" 30)
  RMDEP_WT=$(worktree_of rmdep)
  if [ -f "$SPOOLWAY_PROJECT_HOME/archive/rmkill.md" ] \
     && [ ! -d "$RM_WT" ] \
     && ! git worktree list --porcelain | grep -qF "$RM_WT" \
     && [ "$(git rev-parse task/rmkill)" = "$RM_TIP" ] \
     && [ -n "$RMDEP_PID" ] && [ -n "$RMDEP_WT" ] \
     && git diff --quiet "$RM_BASE" "task/rmdep"; then
    ok "a removal a kill cut short is finished without committing the half tree"
  else
    bad "a removal a kill cut short is finished without committing the half tree"
    printf '        archived: %s, tip: %s -> %s\n' \
      "$([ -f "$SPOOLWAY_PROJECT_HOME/archive/rmkill.md" ] && echo yes || echo no)" \
      "$RM_TIP" "$(git rev-parse task/rmkill 2>&1)"
  fi
else
  bad "a removal a kill cut short is finished without committing the half tree (the lane never started)"
fi
sweep
forget rmdep
git branch -D task/rmkill 2>/dev/null

# ------------------------------------ a worktree deleted under a live lane
# `docs/dispatcher.md` promises that a worktree deleted while a step is
# running is not quietly cut again: the lane stops and the task goes to
# `blocked`, with a Blocker that names the vanished folder. Before this was
# held, the step's lost output was routed on as a pass.
is_blocked() { [ "$(stage_of vanishwt)" = blocked ]; }
dispatcher_start
queue_hang vanishwt
VW_PID=$(lane_pid "vanishwt · implement" 20)
VW_WT=$(worktree_of vanishwt)
if [ -n "$VW_PID" ] && [ -n "$VW_WT" ] && [ -d "$VW_WT" ]; then
  rm -rf "$VW_WT"
  poll_until 40 is_blocked
  if [ "$(stage_of vanishwt)" = blocked ] \
     && grep -qF "$VW_WT" "$SPOOLWAY_PROJECT_HOME/queue/vanishwt.md"; then
    ok "a worktree deleted under a live lane blocks the task, naming the folder"
  else
    bad "a worktree deleted under a live lane blocks the task, naming the folder"
    printf '        stage: %s\n' "$(stage_of vanishwt)"
  fi
else
  bad "a worktree deleted under a live lane blocks the task (the lane never started)"
fi
sweep
forget vanishwt

# ------------------------------------------ a read-only tree is still removed
# A step can leave a read-only folder behind, as `go mod download` does. A
# plain delete refuses it, which kept the task on `done` for ever and held
# its dependent. Cleanup now makes the tree writable first.
dispatcher_start
queue_hang rotree
echo hang > "$CTL/rodep"
task_doc "$LIVE/rodep.md" rodep "$BODY" "group: rotree" "depends_on: [rotree]"
must "rodep queues" "$SPOOLWAY" queue add --from "$LIVE/rodep.md"
RO_PID=$(lane_pid "rotree · implement" 20)
RO_WT=$(worktree_of rotree)
if [ -n "$RO_PID" ] && [ -n "$RO_WT" ] && [ -d "$RO_WT" ]; then
  kill_dispatcher KILL
  kill -9 "$RO_PID" 2>/dev/null
  mkdir -p "$RO_WT/.cache/mod/sub"
  : > "$RO_WT/.cache/mod/sub/file"
  chmod -R a-w "$RO_WT/.cache"
  sed -i 's/^stage: .*/stage: done/' "$SPOOLWAY_PROJECT_HOME/queue/rotree.md"
  dispatcher_start
  poll_until 40 test -f "$SPOOLWAY_PROJECT_HOME/archive/rotree.md"
  RODEP_PID=$(lane_pid "rodep · implement" 30)
  if [ -f "$SPOOLWAY_PROJECT_HOME/archive/rotree.md" ] \
     && [ ! -d "$RO_WT" ] && [ -n "$RODEP_PID" ]; then
    ok "a task whose worktree holds a read-only folder is archived and its dependent starts"
  else
    bad "a task whose worktree holds a read-only folder is archived and its dependent starts"
    printf '        stage: %s, worktree: %s\n' "$(stage_of rotree)" \
      "$([ -d "$RO_WT" ] && echo present || echo gone)"
  fi
else
  bad "a task whose worktree holds a read-only folder is archived (the lane never started)"
fi
chmod -R u+w "$RO_WT" 2>/dev/null
sweep
forget rodep
git branch -D task/rotree 2>/dev/null

# ---------------- six `queue add` processes at once into one group
# Each process checks the group's shape before it saves. Without the per-group
# lock all six see an empty group and all six save a root, leaving a group
# that refuses every later add (docs/tasks.md says a split group "is still
# caught"). The unit test races threads; this races real processes, which is
# what the lock file's pid check has to survive.
for n in 1 2 3 4 5 6; do
  task_doc "$LIVE/race-$n.md" "race-$n" "$BODY" "group: race"
done
RACE_OUT="$LIVE/race-out"
mkdir -p "$RACE_OUT"
for n in 1 2 3 4 5 6; do
  "$SPOOLWAY" queue add --from "$LIVE/race-$n.md" >"$RACE_OUT/$n.log" 2>&1 &
done
wait
works "exactly one of six parallel adds into one group is queued" \
  bash -c '[ "$(ls "$1"/queue/race-*.md 2>/dev/null | wc -l)" -eq 1 ]' _ "$SPOOLWAY_PROJECT_HOME"
works "the five refused adds name the group's root" \
  bash -c 'root=$(basename "$(ls "$1"/queue/race-*.md)" .md); [ "$(grep -l "has two tasks with no dependency in it" "$2"/*.log | wc -l)" -eq 5 ] && grep -q "$root" "$2"/*.log' _ "$SPOOLWAY_PROJECT_HOME" "$RACE_OUT"
rm -f "$SPOOLWAY_PROJECT_HOME"/queue/race-*.md

# ---------------- a publish that died mid-write, then two at once
# `spoolway publish` writes `<file>.tmp` and renames it over the CSV, under a
# per-host lock in `~/.spoolway/publish.lock`. A publish killed between the two
# leaves a half `.tmp` and a lock whose holder is gone, and the next pass has
# to reap the one and overwrite the other. Two publishes started together must
# also settle on one file: a second id folder would count the host's rows twice
# in a spreadsheet's folder import. A real dead pid, not an invented one.
new_repo "$LIVE/pub"
configure_project plan/pub
PUB_HOME="$SPOOLWAY_PROJECT_HOME"
must "an origin to name the project by" git remote add origin https://github.com/acme/webshop.git
printf '%s\n' '{"ts":1,"kind":"lane","task":"a","cost_usd":0.5}' \
  '{"ts":2,"kind":"lane","task":"b","cost_usd":0.25}' > "$PUB_HOME/usage.jsonl"
PUB_DIR="$LIVE/team"
must "a shared folder is named" "$SPOOLWAY" config set shared.dir "$PUB_DIR"
must "a person is named" "$SPOOLWAY" config set shared.person ada
true & DEAD=$!
wait "$DEAD"
mkdir -p "$HOME/.spoolway"
printf '%s\n' "$DEAD" > "$HOME/.spoolway/publish.lock"
works "a publish after a killed one reaps its dead lock and writes the CSV" "$SPOOLWAY" publish
PUB_CSV=$(ls "$PUB_DIR"/ada/*/github.com-acme-webshop.csv 2>/dev/null)
works "the CSV holds a header and both ledger lines" \
  bash -c '[ -n "$1" ] && [ "$(wc -l < "$1")" -eq 3 ]' _ "$PUB_CSV"
printf 'half a row,' > "$PUB_CSV.tmp"
for n in 1 2 3 4; do
  "$SPOOLWAY" publish >"$LIVE/pub-$n.log" 2>&1 &
done
wait
works "four publishes at once all succeed" \
  bash -c '! grep -il "error" "$@"' _ "$LIVE"/pub-?.log
# The dead lock above was cleared, which the project's problem log now says, so
# a publish also copies that log beside the CSV. The CSVs are what is counted.
works "they leave one id folder, one CSV, and no .tmp or lock behind" \
  bash -c '[ "$(ls "$1"/ada | wc -l)" -eq 1 ] && [ "$(ls "$1"/ada/*/*.csv | wc -l)" -eq 1 ] && ! ls "$1"/ada/*/*.tmp >/dev/null 2>&1 && [ ! -e "$2/.spoolway/publish.lock" ]' _ "$PUB_DIR" "$HOME"
works "the rewritten CSV is whole" \
  bash -c '[ "$(wc -l < "$1")" -eq 3 ] && ! grep -q "half a row" "$1"' _ "$PUB_CSV"
# The same lock covers the record `spoolway doctor` reads, so four publishes
# at once must leave it whole: a last good time and no failure.
works "the publish record is whole after four at once, with a good time and no failure" \
  python3 -I -c 'import json,sys; r=json.load(open(sys.argv[1])); assert r.get("last_good") and not r.get("failure")' "$PUB_HOME/shared-publish.json"

# A second checkout of the same repository on this host shares the CSV's path,
# so the host's `~/.spoolway/shared-claims.json` refuses it before it writes,
# and the first checkout's rows stay. Moving the files out hands the path over:
# the CSV, and the `<repo>/` folder beside it, which holds the problem log the
# cleared lock above wrote into.
PUB_SUM=$(cksum < "$PUB_CSV")
new_repo "$LIVE/pub2"
configure_project plan/pub2
must "an origin to name the second checkout by" git remote add origin https://github.com/acme/webshop.git
must "the second checkout names the same shared folder" "$SPOOLWAY" config set shared.dir "$PUB_DIR"
must "and the same person" "$SPOOLWAY" config set shared.person ada
refuses "a second checkout of one repository on this host is refused" "already publishes" "$SPOOLWAY" publish
works "the refusal left the first checkout's CSV as it was" \
  bash -c '[ "$(cksum < "$1")" = "$2" ]' _ "$PUB_CSV" "$PUB_SUM"
says "the refusal names the files to move out of the share" "$PUB_CSV" "$SPOOLWAY" publish
says "and the folder beside them" "${PUB_CSV%.csv}/" "$SPOOLWAY" publish
mkdir -p "$LIVE/moved"
must "the first checkout's files are moved out of the share" \
  mv "$PUB_CSV" "${PUB_CSV%.csv}" "$LIVE/moved/"
works "the second checkout publishes once the path is free" "$SPOOLWAY" publish

# ---------------- a home deleted by hand refuses, naming both files
# `binding-record`'s own Goal names three ways the checkout's stamp and its
# home's record can stop agreeing, and says each one "stops with an error
# naming both files instead of quietly starting an empty queue" — this is
# the first of the three, held against a real dispatcher-adjacent command
# the way every other hand-broken state in this suite is, rather than as a
# unit test against a bare fixture `$HOME` (the seven states themselves
# already are — see `src/repo.rs`'s `bind_criterion_*` tests). A separate,
# freshly configured project, so deleting its home cannot disturb any case
# still to come.
new_repo "$LIVE/broken"
configure_project plan/broken
BROKEN_STAMP="$PWD/.git/spoolway-id"
BROKEN_HOME="$SPOOLWAY_PROJECT_HOME"
[ -d "$BROKEN_HOME" ] || {
  printf '  \033[31mSETUP\033[0m the broken-binding case: %s does not exist yet\n' "$BROKEN_HOME" >&2
  exit 2
}
rm -rf "$BROKEN_HOME"
if OUT=$("$SPOOLWAY" queue list 2>&1); then
  bad "a home deleted by hand is refused (it was accepted)"
  printf '%s\n' "$OUT" | sed 's/^/        /'
elif grep -qF "$BROKEN_STAMP" <<<"$OUT" && grep -qF "$BROKEN_HOME/project.toml" <<<"$OUT"; then
  ok "a home deleted by hand is refused, naming both the stamp and the record"
else
  bad "a home deleted by hand is refused, naming both the stamp and the record"
  printf '%s\n' "$OUT" | sed 's/^/        /'
fi

finish
