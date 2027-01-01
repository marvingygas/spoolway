#!/usr/bin/env bash
# Bare `spoolway`: the one screen with its dispatch, queue, routines,
# overrides and eval tabs, driven end to end as the whole binary. It opens only with stdout on a
# terminal, so the run is wrapped in `script`, which gives it a pty for stdout
# while the keys still arrive on an ordinary pipe — the same way every other
# screen suite scripts its keystrokes.
#
# What is asserted is the order of the frames it drew: the first is the dispatch
# tab's board under a strip numbering every tab, the arrows leave it there and
# `2` reaches the queue tab. In a narrow pty the strip breaks between two
# labels onto a second row. On the
# board `enter` starts a dispatcher and, with no step running and nothing queued, stops it at once
# with no popup. With a task queued it asks first. `u` there asks the running
# dispatcher to reload, and the popup it opens closes itself once loaded.
# While one screen is open, a second `spoolway` or `spoolway dispatch` in
# the same project refuses. A refusal on the queue tab is drawn in a popup
# over the tab, and so is what a clean submission queued, ending on whether a
# dispatcher will pick it up. `3` from the opening tab reaches the routines tab.
# Delete off the queue tab's options menu removes a pending group and every
# pending task, in any group, that depends on one of its tasks, after one
# popup. A plan page no task names draws as a row of its own, and the tasks
# pane beside it says `use /spoolway-tasks`. Delete off that row's options
# menu removes its page after one popup. Edit pipeline off a pending task's
# options menu writes the picked pipeline into its pending file, and the
# tasks pane shows it. Edit lands in off a chain head's options menu writes
# the picked branch as its `base:`, and the tasks pane shows it. On the
# overrides tab a config key no
# file sets is drawn dimmed, two listed config keys are each set through their
# popup, and both land in the overrides layer, one step field is set on steps
# in two pipelines, one prompt is copied into the layer, and the active
# section deletes one config key from it, then promotes one pipeline onto a
# local branch with no checkout, into a worktree it makes beside the project.
# A full board in a short pane scrolls its task table under a marker row and
# keeps its key line. The dispatch tab's box ends on a tip row, `tip:`, a
# section label and a `·` before the tip, on the empty board and the full one
# alike, and `dispatch.tips = false` draws none. Off a
# terminal, bare `spoolway` still prints the grouped help. In a main checkout
# with no setup and no source line, it opens a picker of the worktrees that
# hold a `.spoolway/` first; `esc` writes nothing, and `enter` writes the
# source line and opens the screen with a row naming the setup it reads.
#
# covers: dispatch.tips — set to false, the full board draws no tip row and keeps its table
#
# Every other check here is a screen gesture. The coverage map lists only
# `config.toml` keys and pipeline step keys, so it has no row for those.
set -uo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=../lib.sh
source "$HERE/../lib.sh"
# shellcheck source=../fixture.sh
source "$HERE/../fixture.sh"
# shellcheck source=../agents.sh
source "$HERE/../agents.sh"

LIVE=${WORK:-$(mktemp -d)}

# Bare `spoolway` shows a newer release as a popup over the opening tab, and a
# popup takes every key — so a release cache that names one, or the lookup
# the first run here starts, would eat the keys every check below sends.
# What this suite drives is the screen, not the release check.
export SPOOLWAY_SKIP_VERSION_CHECK=1

new_repo "$LIVE/proj"
configure_project plan/live

# A fixture is never synced — every other command asks that only on a
# terminal — so the screen would open on its sync popup, which takes every
# key too. Brought up to date first, the same as `lib.sh`'s `on_screen` does.
must "the project synced" "$SPOOLWAY" sync

# One pending group, so the queue tab has a row of its own to draw.
BODY="$LIVE/body.md"
task_body "$BODY"
pending_doc cart-totals "$BODY" "group: cart"

# `script -qec` runs the pipeline under a pty and exits with its status. The
# pty is what makes stdout a terminal; stdin is the `printf` pipe, so the
# screen reads `2` and then runs out of keys, which ends it. The typescript
# `script` writes is everything the screen drew.
#
# Every run whose eight-column strip is matched below sets the pty to 88
# columns or more first, 100 where nothing else asks for a size. Left alone
# it takes the size of whatever terminal runs the suite, and in one narrower
# than 88 columns the strip narrows its gap or breaks onto a second row, so
# `$STRIP` and `lit` would no longer match. With no terminal around the
# suite at all the pty has no rows, and the screen falls back to the same
# 100 columns it draws at here.
DRAWN="$LIVE/drawn.txt"
works "bare spoolway opens and ends when its keys run out" \
  script -qec "stty cols 100; printf '2' | '$SPOOLWAY'" "$DRAWN"

# The real `TermGuard` the screen holds across its whole life enters the
# alternate screen and turns wheel-as-arrows off before drawing a thing, and
# reverses both on the way out — the one thing standing between a herdr pane
# and turning every cleared frame into scrollback (see platform.rs). `has`
# only checks that a string is somewhere in the file, so opening and closing
# are checked against the program's own output: `script`'s own "Script
# started"/"Script done" lines bookend it, one full line each, however `-q`
# is documented. Leaving first ends synchronized output (`ESC[?2026l`), so a
# terminal holding its paint for a frame cut off mid-write lets go of it
# before the screen is restored.
ENTER_ALT_SCREEN_AND_STOP_WHEEL=$'\033[?1049h\033[?1007l'
END_SYNC_RESTORE_WHEEL_AND_LEAVE_ALT_SCREEN=$'\033[?2026l\033[?1007h\033[?1049l'
PROGRAM_OUTPUT=$(sed -e '1d' -e '$d' "$DRAWN")
if [[ "$PROGRAM_OUTPUT" == "$ENTER_ALT_SCREEN_AND_STOP_WHEEL"* ]]; then
  ok "opens by entering the alternate screen and stopping the wheel"
else
  bad "opens by entering the alternate screen and stopping the wheel"
  head -c 40 "$DRAWN" | cat -v
fi
if [[ "$PROGRAM_OUTPUT" == *"$END_SYNC_RESTORE_WHEEL_AND_LEAVE_ALT_SCREEN" ]]; then
  ok "ends by ending synchronized output, restoring the wheel and leaving the alternate screen"
else
  bad "ends by ending synchronized output, restoring the wheel and leaving the alternate screen"
  tail -c 40 "$DRAWN" | cat -v
fi

# Every frame opens with the shared frame writer's own start code
# (`\x1b[?2026h\x1b[H` — see `src/screen/frame_writer.rs`), so the transcript
# splits into frames on it. The first one drawn is the dispatch tab's, the
# one label on the strip that is not dimmed. Colour codes are taken out of
# each frame — the strip's own bold and dim and the colour of the tab drawn
# under it — except in the `.raw` copies the lit-tab checks read.
FIRST="$LIVE/first.txt"
LAST="$LIVE/last.txt"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } NR == 2 { print; exit }' "$DRAWN" >"$FIRST.raw"
sed 's/\x1b\[[0-9;]*m//g' "$FIRST.raw" >"$FIRST"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$DRAWN" >"$LAST.raw"
sed 's/\x1b\[[0-9;]*m//g' "$LAST.raw" >"$LAST"

# The strip draws every label bold, and every one but the open tab's dim as
# well. A dimmed label ends on `ESC[22m`, which ends bold too, so the strip
# writes its bold again straight after: a lit label past the first is the
# one that follows that pair and the gap with no dim of its own.
dimmed() { printf '\033[2m%s' "$1"; }
lit() { printf '\033[22m\033[1m        %s' "$1"; }

STRIP="[1] DISPATCH        [2] QUEUE        [3] ROUTINES        [4] OVERRIDES        [5] EVAL"
has "the strip numbers all five tabs in order" "$STRIP" "$FIRST"
works "with no arrow at either end" \
  bash -c '! grep -F "[1] DISPATCH" "$1" | grep -q "[←→]"' _ "$FIRST"
lacks "with dispatch the one tab not dimmed" "$(dimmed '[1] DISPATCH')" "$FIRST.raw"
has "and queue dimmed beside it" "$(dimmed '[2] QUEUE')" "$FIRST.raw"
has "and eval dimmed at the far end" "$(dimmed '[5] EVAL')" "$FIRST.raw"
has "it opens on the dispatch tab's board" "dispatcher stopped" "$FIRST"
lacks "drawn inside a box with no title" "─ dispatch" "$FIRST"
# Both spellings, since the queue tab brackets whichever pane has focus.
lacks "not on the queue tab" "─ [groups] ─" "$FIRST"
lacks "under either spelling of its title" "─ groups ─" "$FIRST"

# The row above the box's bottom border in the frame drawn to `$1`. Each row
# ends in the frame writer's save-cursor, clear-to-end, restore-cursor, which
# is taken out with every other cursor code, as the margin check below does.
box_last_row() {
  tr -d '\r' <"$1" | sed -e 's/\x1b7\x1b\[K\x1b8//g' -e 's/\x1b\[[0-9;?]*[A-Za-z]//g' |
    awk '/^ *╰/ { print prev; exit } { prev = $0 }'
}
# `$1` names the board, `$2` the frame it was drawn to.
ends_on_a_tip() {
  local row tip='^ *│ tip: [a-z][a-z0-9 -]* · [^ ]'
  row=$(box_last_row "$2")
  if [[ "$row" =~ $tip ]]; then ok "the $1 board's box ends on a tip"
  else bad "the $1 board's box ends on a tip (its last row: '$row')"; fi
}
ends_on_a_tip "empty" "$FIRST"

has "2 reaches the queue tab, its groups pane focused" "─ [groups] ─" "$LAST"
has "beside the tasks pane's plain title" "─ tasks ─" "$LAST"
has "with the pending group listed" "cart" "$LAST"
has "with queue the open tab on the strip" "$(lit '[2] QUEUE')" "$LAST.raw"
has "and dispatch dimmed beside it" "$(dimmed '[1] DISPATCH')" "$LAST.raw"
lacks "which is no longer the dispatch tab" "dispatcher" "$LAST"
# A key is named only while it would act: with nothing selected `enter`
# queues nothing, so the line leaves it out until `space` ticks the group.
has "with nothing selected the key line names space and o" \
  "[space] select   [o] group options   [f] search   [h] show done tasks" "$LAST"
lacks "and no enter, which would queue nothing" "[enter] queue" "$LAST"

# A 60-column pty leaves the strip 58 columns, too few for every label on
# one row even at the narrower four-column gap. The strip breaks between two
# labels, never inside one: three labels over two, the widest row centred
# and the second starting in the same column. Every escape code and the `\r`
# a tty adds are taken out, so each row reads as the columns it fills, the
# frame writer's one-column indent included.
NARROW="$LIVE/narrow.txt"
works "bare spoolway in a 60-column pty ends when its keys run out" \
  script -qec "stty rows 30 cols 60; printf '' | '$SPOOLWAY'" "$NARROW"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$NARROW" |
  sed -e 's/\x1b\[[0-9;?]*[A-Za-z]//g' -e 's/\x1b[78]//g' -e 's/\r$//' |
  grep -A1 -F "[1] DISPATCH" >"$LAST"
NARROW_STRIP="         [1] DISPATCH    [2] QUEUE    [3] ROUTINES
         [4] OVERRIDES    [5] EVAL"
if [ "$(cat "$LAST")" = "$NARROW_STRIP" ]; then
  ok "a narrow strip draws three labels over two, on one left edge"
else
  bad "a narrow strip draws three labels over two, on one left edge"
  sed 's/^/        |/' "$LAST"
fi

SPACE="$LIVE/space.txt"
works "2 then space ends when its keys run out" \
  script -qec "printf '2 ' | '$SPOOLWAY'" "$SPACE"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$SPACE" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "space ticks the group" "> [x] cart" "$LAST"
has "and the key line names enter once something is selected" \
  "[space] select   [enter] queue   [o] group options   [f] search" "$LAST"

# Back on the dispatch tab after another one, the board draws the reading it
# last had at once and does not wait for a new one. `herdr` here is a wrapper
# that holds every `agent list` for 2.5 seconds before the double answers it,
# so a reading takes that long. The keys are `2`, then `1` after the first
# reading has landed and the entry's own has begun, then one second of quiet
# that ends well inside the slow reading. A board that waited for a fresh
# reading on entry would still be waiting when the keys ran out, and the last
# frame it drew would be the queue tab's. Leaving the queue tab with a reading
# in flight must not hold the screen either, or `1` would draw nothing.
SLOWBIN="$LIVE/herdr-bin-slow"
SLOWSTATE="$LIVE/herdr-stub-slow"
mkdir -p "$SLOWBIN" "$SLOWSTATE"
install -m 755 "$HERE/../herdr-stub.sh" "$SLOWBIN/herdr-double"
cat >"$SLOWBIN/herdr" <<WRAP
#!/usr/bin/env bash
case "\$*" in *"agent list"*) sleep 2.5 ;; esac
exec "$SLOWBIN/herdr-double" "\$@"
WRAP
chmod +x "$SLOWBIN/herdr"
BACK="$LIVE/back.txt"
works "2 then 1 ends when its keys run out, over a slow reading"   script -qec "stty cols 100; { sleep 4; printf 2; sleep 0.3; printf 1; sleep 1; } | env PATH='$SLOWBIN':\$PATH HERDR_STUB_STATE='$SLOWSTATE' SPOOLWAY_TEST_BACKEND=1 '$SPOOLWAY'" "$BACK"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$BACK" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "1 draws the dispatch tab again before the new reading lands" "dispatcher stopped" "$LAST"
lacks "and not the queue tab it left" "─ [groups] ─" "$LAST"

# The arrows no longer switch tabs: both of them, in either order, leave the
# screen on the dispatch tab it opened on.
ARROWS="$LIVE/arrows.txt"
works "the arrows on the dispatch tab end when their keys run out" \
  script -qec "printf '\\033[C\\033[D\\033[C' | '$SPOOLWAY'" "$ARROWS"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$ARROWS" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "the arrows leave the dispatch tab open" "dispatcher stopped" "$LAST"
lacks "and reach no queue tab" "─ [groups] ─" "$LAST"

# `→` moves focus, and the brackets with it, onto the tasks pane, and `←`
# from there wraps round to the groups pane. `tab` moves nothing.
FOCUS="$LIVE/focus.txt"
works "→ on the queue tab ends when its keys run out" \
  script -qec "printf '2\\033[C' | '$SPOOLWAY'" "$FOCUS"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$FOCUS" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "→ brackets the tasks pane's title" "─ [tasks] ─" "$LAST"
has "and leaves the groups pane's plain" "─ groups ─" "$LAST"
has "the key line names the task's options over the tasks pane" \
  "[space] select   [o] task options   [f] search" "$LAST"
lacks "and names no tab" "[tab]" "$LAST"
works "→ then ← on the queue tab ends when its keys run out" \
  script -qec "printf '2\\033[C\\033[D\\t' | '$SPOOLWAY'" "$FOCUS"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$FOCUS" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "← brings the brackets back to the groups pane, and tab leaves them" \
  "─ [groups] ─" "$LAST"
has "and leaves the tasks pane's plain" "─ tasks ─" "$LAST"

# `enter` on the dispatch tab starts a `spoolway dispatch` child and `enter`
# again, with no step running, stops it at once and draws no stop popup.
# This project's fake models give the warnings gate something to say, so the
# first `enter` opens the warnings popup first and `↓` `enter` picks its
# second answer — hiding it and starting the child. The keys are paced so the child has time to take
# the lock before the second `enter`, and time to go once asked; the pipe then
# runs out and the screen ends.
# Nothing is queued, which a child the screen started waits on rather than
# exiting — so a frame naming its pid while the queue is empty is also the
# proof it stayed up.
RUN="$LIVE/run.txt"
works "enter on the dispatch tab starts dispatching, and enter again stops it" \
  script -qec "{ printf '\\r'; sleep 1; printf '\\033[B\\r'; sleep 5; printf '\\r'; sleep 3; } | '$SPOOLWAY'" "$RUN"
sed 's/\x1b\[[0-9;]*m//g' "$RUN" >"$RUN.plain"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$RUN" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"

has "enter asks the warnings gate first, as a popup" "─ before dispatching " "$RUN.plain"
has "listing its answers, the first under the cursor" "> start dispatching" "$RUN.plain"
has "with the hide answer under it" "hide until these change" "$RUN.plain"
has "and the shared key row" "[enter] confirm   [esc] close" "$RUN.plain"
lacks "with no letter answer left" "[x] hide until" "$RUN.plain"
has "the header names the child's pid while it runs" "dispatcher running · pid " "$RUN.plain"
has "and enter is offered to stop it" "[enter] stop dispatching" "$RUN.plain"
has "and it stays up on an empty queue" "nothing queued" "$RUN.plain"
if grep -qaE "Good (morning|afternoon|evening)|Working late" "$RUN.plain"; then
  ok "the empty board greets the person"
else
  bad "the empty board greets the person (no greeting in $RUN.plain)"
fi
lacks "enter over it with no step running draws no stop popup" "─ stop dispatching " "$RUN.plain"
lacks "the start was not refused" "the dispatcher did not start" "$RUN.plain"
has "enter stops it at once" "dispatcher stopped" "$LAST"
has "and offers to start it again" "[enter] start dispatching" "$LAST"
lacks "with no popup about a stop it was asked for" "the dispatcher stopped" "$LAST"
LOCKFILE="$SPOOLWAY_PROJECT_HOME/dispatch.pid"
child_gone() {
  local p
  p=$(head -1 "$LOCKFILE" 2>/dev/null) || return 0
  [ -z "$p" ] || ! kill -0 "$p" 2>/dev/null
}
if poll_until 10 child_gone; then ok "the child is gone once the screen has ended"
else bad "the child is gone once the screen has ended"; fi

# Every exit of the board's dispatcher leaves a line in the problem log, named
# off the project home the same way `problem_log::path` does. The stop above
# was asked by `enter`, and the screen ended a few seconds later.
PROBLEM_LOG="$HOME/.spoolway/logs/$(basename "$SPOOLWAY_PROJECT_HOME").log"
has "the problem log names the stop enter asked for" \
  "stopped: asked by the board (enter on the dispatch tab); it exited with" "$PROBLEM_LOG"
# The kind is the third space-separated field, which is what a team counts
# across many users' logs, and the stop's pid sits in a field, not the words.
if grep -E -q '^[^ ]+  dispatcher\.stopped  v=[^ ]+ pid=[0-9]+  stopped: asked by the board \(enter' \
  "$PROBLEM_LOG" 2>/dev/null; then
  ok "the stop line carries dispatcher.stopped, the version and the pid"
else
  bad "the stop line carries dispatcher.stopped, the version and the pid"; sed 's/^/        /' "$PROBLEM_LOG" 2>/dev/null | head -30
fi
# The child was started with `--from-screen`, so it leaves its own stop to the
# board: one exit, one line.
lacks "the board's dispatcher does not log its own stop as well" \
  "stopped on ctrl-c" "$PROBLEM_LOG"

# With a task queued and no step running, `enter` asks before it stops: a
# stop then is silent, and the task just waits. `held-after` waits on
# `held-gate`, which sits on `paused`, so the dispatcher started here claims
# nothing and the one task on `queued` stays there. Both are written straight
# into the queue, the same way a suite seeds any task past `queued`. `esc`
# leaves the dispatcher running; `enter` on the popup's first answer stops it.
# Both files go once the screen is down, so the cases below see the queue
# this suite left them.
task_doc "$SPOOLWAY_PROJECT_HOME/queue/held-gate.md" held-gate "$BODY" \
  "group: held" "stage: paused" "paused_at: implement"
task_doc "$SPOOLWAY_PROJECT_HOME/queue/held-after.md" held-after "$BODY" \
  "group: held" "stage: queued" "depends_on: [held-gate]"
HELD_STOP="$LIVE/held-stop.txt"
# Whether the frame on screen now, colour taken out, says `$1`. Fed to
# `grep -q` through a process substitution rather than a pipe: `-q` exits at
# the first match, and under `pipefail` the `sed` it leaves writing to a closed
# pipe would fail the whole check.
now_says() { grep -qaF -- "$1" < <(screen_last_frame | sed 's/\x1b\[[0-9;]*m//g'); }
now_lacks() { ! now_says "$1"; }
screen_start "$HELD_STOP"
screen_dispatch
screen_press $'\r'
if poll_until 10 now_says "1 task is queued and will not start."
then ok "enter with a task queued asks before it stops, naming the count"
else bad "enter with a task queued asks before it stops, naming the count"; fi
screen_last_frame | sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "under the stop popup's title" "─ stop dispatching " "$LAST"
has "the cursor on the stop" "> stop dispatching" "$LAST"
has "with keeping it running under it" "keep it running" "$LAST"
lacks "not the popup for a running step" "let running steps finish" "$LAST"
lacks "and the key line drops enter, which answers the popup" \
  "[enter] stop dispatching" "$LAST"
screen_press $'\x1b'
if poll_until 10 now_lacks "keep it running"; then ok "esc closes it"
else bad "esc closes it"; fi
screen_last_frame | sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "and leaves the dispatcher running" "dispatcher running · pid " "$LAST"
screen_press $'\r'
if poll_until 10 now_says "> stop dispatching"; then ok "enter asks again once it was kept running"
else bad "enter asks again once it was kept running"; fi
screen_press $'\r'
if poll_until 10 now_says "[enter] start dispatching"
then ok "enter on stop dispatching stops it"
else bad "enter on stop dispatching stops it"; fi
works "and the queued task is still queued" grep -q '^stage: queued' \
  "$SPOOLWAY_PROJECT_HOME/queue/held-after.md"
screen_stop
rm -f "$SPOOLWAY_PROJECT_HOME/queue/held-gate.md" "$SPOOLWAY_PROJECT_HOME/queue/held-after.md"

# `u` on the dispatch tab reaches the dispatcher the tab started through a
# reload request in the project home, and its answer comes back the same way:
# a real child serving a real request, which no unit test runs. The key line
# offers `u` only once the lock is held and a pipeline file has changed since
# the run started: with nothing to load, a held lock alone draws no pair.
# The board names the kind of change on a `config changed:` line above the
# key line while the edit waits, and drops it once the reload has loaded it.
# The loading spool turns until the answer lands; `successfully loaded`
# then shows and closes itself, with no key pressed. Looked for in the whole
# log since `u`, not in the last frame: it is up for a second, and a poll can
# land either side of it. The edit is a comment, so the reload loads the same
# pipeline, and the file is put back once the screen is down.
UPDATE="$LIVE/update.txt"
cp .spoolway/pipelines/default.yml "$LIVE/default.yml.update"
screen_start "$UPDATE"
screen_dispatch
if poll_until 10 now_says "dispatcher running · pid "
then ok "the dispatcher the tab started holds the lock"
else bad "the dispatcher the tab started holds the lock"; fi
# Two readings' worth, so a pair the board would draw has had time to land.
sleep 2
if now_lacks "[u] update config"
then ok "the key line leaves u off while nothing changed"
else bad "the key line leaves u off while nothing changed"; fi
if now_lacks "config changed"
then ok "the board draws no config changed line while nothing changed"
else bad "the board draws no config changed line while nothing changed"; fi
printf '# edited while the dispatcher runs\n' >> .spoolway/pipelines/default.yml
if poll_until 10 now_says "[u] update config"
then ok "the key line offers u once a pipeline file changed"
else bad "the key line offers u once a pipeline file changed"; fi
if now_says "config changed: pipelines updated"
then ok "the board names the change on its config changed line"
else bad "the board names the change on its config changed line"; fi
UPDATE_MARK=$(wc -l < "$UPDATE")
screen_press u
if poll_until 15 screen_drew_since "$UPDATE_MARK" "successfully loaded"
then ok "u reloads the running dispatcher and says it loaded"
else bad "u reloads the running dispatcher and says it loaded"; fi
works "under the update config popup" screen_drew_since "$UPDATE_MARK" "─ update config "
if poll_until 10 now_lacks "successfully loaded"
then ok "and the popup closes itself"
else bad "and the popup closes itself"; fi
screen_last_frame | sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "leaving the dispatcher running" "dispatcher running · pid " "$LAST"
if poll_until 10 now_lacks "[u] update config"
then ok "and u goes once the edit is loaded"
else bad "and u goes once the edit is loaded"; fi
if now_lacks "config changed"
then ok "and so does the config changed line"
else bad "and so does the config changed line"; fi
screen_stop
cp "$LIVE/default.yml.update" .spoolway/pipelines/default.yml

# The warnings gate checks the pipelines on disk when `enter` is pressed, not
# the copy the screen opened with. A pipeline written while the screen is up,
# whose prompt does not exist, is named by the popup; the earlier `x` hid only
# the findings that were there then, so the new one is not hidden by it.
LATE=".spoolway/pipelines/late-pipeline.yml"
RUN="$LIVE/late.txt"
works "a pipeline added after the screen opened is checked on enter" \
  script -qec "{ sleep 1; printf 'steps:\\n  - id: build\\n    agent: pi\\n    prompt: late-prompt\\n    model: m\\n    on_pass: finish\\n  - id: finish\\n    run: x\\n    on_pass: done\\n' >'$LATE'; printf '\\r'; sleep 2; } | '$SPOOLWAY'" "$RUN"
sed 's/\x1b\[[0-9;]*m//g' "$RUN" >"$RUN.plain"
rm -f "$LATE"
has "the popup names the prompt of the pipeline added since" "late-prompt" "$RUN.plain"

# One `spoolway` per project. A screen held open by a pipe that stays open
# for a few seconds takes `spoolway.pid`; while it is up, a second bare
# `spoolway` and a typed `spoolway dispatch` both refuse with the one line.
# A real second process against a real one holding the lock, which a unit
# test's in-process lock cannot stand in for.
SCREEN_LOCK="$SPOOLWAY_PROJECT_HOME/spoolway.pid"
screen_held() {
  local p
  p=$(head -1 "$SCREEN_LOCK" 2>/dev/null) && [ -n "$p" ] && kill -0 "$p" 2>/dev/null
}
HELD="$LIVE/held.txt"
script -qec "sleep 8 | '$SPOOLWAY'" "$HELD" >/dev/null 2>&1 &
HELD_PID=$!
if poll_until 10 screen_held; then ok "an open screen holds spoolway.pid"
else bad "an open screen holds spoolway.pid"; fi

SECOND="$LIVE/second.txt"
works "a second bare spoolway in the same project ends on its own" \
  script -qec "stty cols 100; printf '' | '$SPOOLWAY'" "$SECOND"
sed 's/\x1b\[[0-9;]*m//g' "$SECOND" >"$SECOND.plain"
has "and says the one line" "dispatcher already running" "$SECOND.plain"
lacks "without drawing a screen" "$STRIP" "$SECOND.plain"
says "spoolway dispatch refuses while the screen is open" \
  "dispatcher already running" "$SPOOLWAY" dispatch
exit_code "with the lock's own exit code" 4 "$SPOOLWAY" dispatch

wait "$HELD_PID"
if poll_until 10 bash -c '! kill -0 "$(head -1 "$1" 2>/dev/null)" 2>/dev/null' _ "$SCREEN_LOCK"
then ok "the screen lets go of spoolway.pid when it quits"
else bad "the screen lets go of spoolway.pid when it quits"; fi
AFTER="$LIVE/after.txt"
works "a screen opened after it opens as usual" \
  script -qec "stty cols 100; printf '' | '$SPOOLWAY'" "$AFTER"
sed 's/\x1b\[[0-9;]*m//g' "$AFTER" >"$AFTER.plain"
lacks "not refused" "dispatcher already running" "$AFTER.plain"
has "drawing the strip" "$STRIP" "$AFTER.plain"

# A refusal on the queue tab is a popup over the tab, not a frame of its own:
# a group whose document sets a key spoolway reserves is refused at `enter`.
# Written last, so it is the newest group and the one the cursor opens on;
# `space` selects it and `enter` submits it. The pipe then runs out with the
# popup still up — it closes on `enter` alone — so the last frame is the one
# with the popup on it.
pending_doc bad-stage "$BODY" "group: refused" "stage: taken"
REFUSED="$LIVE/refused.txt"
works "a refused submission on the queue tab ends when its keys run out" \
  script -qec "stty cols 100; printf '2 \\r' | '$SPOOLWAY'" "$REFUSED"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$REFUSED" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "the refusal is drawn in a popup" "╭─ submission refused " "$LAST"
has "naming the reserved key" "stage" "$LAST"
has "answered by enter" "[enter] confirm" "$LAST"
has "over the queue tab, still drawn under it" "─ [groups]" "$LAST"
has "under the strip" "$STRIP" "$LAST"
works "nothing was queued" test ! -e "$SPOOLWAY_PROJECT_HOME/queue/bad-stage.md"

# A clean submission lands on the queued popup, which ends by saying whether a
# dispatcher will pick the work up. It has no key row: it closes itself after
# 2 seconds, and the keys run out long before that, so the last frame holds
# it. The dispatcher started above has stopped, so nothing holds its lock and
# the popup asks for one to be started. The refused group is cleared first so
# the new one is the only group written since `cart`, and the one the cursor
# opens on.
rm -f "$SPOOLWAY_PROJECT_HOME/pending/bad-stage.md"
pending_doc billing-export "$BODY" "group: billing"
QUEUED="$LIVE/queued.txt"
works "a clean submission on the queue tab ends when its keys run out" \
  script -qec "printf '2 \\r' | '$SPOOLWAY'" "$QUEUED"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$QUEUED" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "the queued popup is drawn over the tab" "╭─ queued " "$LAST"
has "naming the task it queued" "billing-export" "$LAST"
has "saying no dispatcher will pick it up yet" "start the dispatcher to begin working" "$LAST"
lacks "never that one is running" "dispatcher is running" "$LAST"
lacks "with no key row, since it closes itself" "[enter] confirm" "$LAST"
works "the task was queued" test -e "$SPOOLWAY_PROJECT_HOME/queue/billing-export.md"

# A submission that takes longer than 300 ms turns a bright white spool over
# the dimmed tab, between the frame that picked the group and the queued popup.
# A `git` in front of the real one sleeps on every call but the branch lookup
# once the `slow` file exists, which stretches the submission past a second. The file
# is made only after the screen is up, so it opens at full speed. The mark's
# two frames are `▀█▀██▀` and `▀██▀█▀`, and the board's own lockup spells the
# first, so only the frames drawn after the first two are read.
pending_doc slow-spool "$BODY" "group: slowspool"
mkdir -p "$LIVE/slowbin"
{
  echo '#!/usr/bin/env bash'
  echo "if [ -e '$LIVE/slow' ] && [ \"\$1 \$2\" != 'branch --show-current' ]; then sleep 0.25; fi"
  echo "exec '$(command -v git)' \"\$@\""
} >"$LIVE/slowbin/git"
chmod +x "$LIVE/slowbin/git"
SLOW="$LIVE/slow.txt"
works "a slow submission on the queue tab ends when its keys run out" \
  script -qec "stty cols 100 rows 30; { sleep 1.5; printf 2; sleep 1; touch '$LIVE/slow'; printf ' \\r'; sleep 4; } | PATH='$LIVE/slowbin':\$PATH '$SPOOLWAY'" "$SLOW"
rm -f "$LIVE/slow"
WHITE=$'\033[97m'
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } NR > 3' "$SLOW" >"$LIVE/slow-frames.raw"
has "a slow submission draws the spool's frame A in bright white" "${WHITE}▀█▀██▀" "$LIVE/slow-frames.raw"
has "and then its frame B" "${WHITE}▀██▀█▀" "$LIVE/slow-frames.raw"
works "the spool frames come before the queued popup" bash -c '
  spool=$(grep -an "▀██▀█▀" "$1" | head -1 | cut -d: -f1)
  popup=$(grep -an "╭─ queued " "$1" | head -1 | cut -d: -f1)
  [ -n "$spool" ] && [ -n "$popup" ] && [ "$spool" -le "$popup" ]' _ "$LIVE/slow-frames.raw"
works "and the group was queued" test -e "$SPOOLWAY_PROJECT_HOME/queue/slow-spool.md"
rm -f "$SPOOLWAY_PROJECT_HOME/pending/slow-spool.md"

# Switching tabs turns the same spool over the tab being left until the next tab
# draws its first frame. Opening the queue tab runs git, so with the slow `git`
# above the switch from the dispatch tab takes over 300 ms. The spool is bright
# white and is read only after the first frame, the dispatch tab's own, since the
# board's lockup spells the mark too. The next tab's frame must come after the
# last spool frame, and the key typed meanwhile is dropped, so `3` never lands.
# Opening the queue tab runs only the cheap branch lookup and one `rev-parse`, so
# this `git` sleeps on every call, the branch lookup too.
mkdir -p "$LIVE/slowall"
{
  echo '#!/usr/bin/env bash'
  echo "if [ -e '$LIVE/slow' ]; then sleep 0.3; fi"
  echo "exec '$(command -v git)' \"\$@\""
} >"$LIVE/slowall/git"
chmod +x "$LIVE/slowall/git"
SWITCH="$LIVE/slow-switch.txt"
works "a slow tab switch ends when its keys run out" \
  script -qec "stty cols 100 rows 30; { sleep 1.5; touch '$LIVE/slow'; printf 2; sleep 0.1; printf 3; sleep 4; } | PATH='$LIVE/slowall':\$PATH '$SPOOLWAY'" "$SWITCH"
rm -f "$LIVE/slow"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } NR > 2' "$SWITCH" >"$LIVE/switch-frames.raw"
has "a slow tab switch draws the spool's frame A in bright white" "${WHITE}▀█▀██▀" "$LIVE/switch-frames.raw"
works "and a tab frame is drawn after the last spool frame" awk -v c="${WHITE}▀" '
  BEGIN { RS = "\033\\[\\?2026h\033\\[H" }
  NR > 2 { if (index($0, c)) last = NR; n = NR }
  END { exit !(last && n > last) }' "$SWITCH"

# A failed task hook is named once, when a dispatcher is asked for, and never
# on the board. `billing-export` is queued above, so a non-zero `.exit` for
# its `started` hook under `tracking/` is a failure the popup has to name
# under `problems`. `fetch-*` runs belong to `spoolway issue show` and give
# no row. The screen opens on the dispatch tab, so the pipe sends only `enter` to ask,
# then runs out with the popup still up, so the last frame holds both the
# popup and the board footer under it. Wording is checked, not line breaks:
# the row wraps at the pane's width.
TRACKING="$SPOOLWAY_PROJECT_HOME/tracking"
mkdir -p "$TRACKING"
printf '1\n' >"$TRACKING/billing-export · started.exit"
printf 'hook said no\n' >"$TRACKING/billing-export · started.log"
printf '1\n' >"$TRACKING/fetch-acme-app-7.exit"
HOOKFAIL="$LIVE/hookfail.txt"
works "asking to dispatch with a failed hook on a queued task ends when its keys run out" \
  script -qec "{ sleep 1; printf '\\r'; sleep 2; } | '$SPOOLWAY'" "$HOOKFAIL"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$HOOKFAIL" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
# Words wrap between lines, with the popup's border and the cursor save,
# erase and restore codes and carriage returns between them, so the frame is joined into one line
# with those taken out first.
HOOKFLAT="$LIVE/hookfail.flat"
sed -e 's/\x1b[78]//g' -e 's/\x1b\[K//g' -e 's/│//g' "$LAST" | tr '\r\n' '  ' | tr -s ' ' >"$HOOKFLAT"
has "the before-dispatching popup is drawn" "─ before dispatching " "$LAST"
has "it has a problems section" "problems" "$LAST"
has "it labels the row as the issue tracker" "issue tracker:" "$HOOKFLAT"
has "and says which task stopped and why" 'billing-export stopped because its issue could not be marked as started (hook said no)' "$HOOKFLAT"
has "and what restarts it" '`spoolway resume billing-export`' "$HOOKFLAT"
has "and where its log is" "started.log" "$HOOKFLAT"
lacks "the board draws no hook-failure line" "hook failures" "$LAST"
lacks "and no pointer at tracking/" "see tracking/" "$LAST"
lacks "a fetch run gives no row" "fetch-acme-app-7" "$LAST"
rm -f "$TRACKING/billing-export · started.exit" "$TRACKING/billing-export · started.log" \
  "$TRACKING/fetch-acme-app-7.exit"

# Every tab, both directions, on a real pty — the acceptance criterion the
# task `frames-onto-writer` exists for: no redrawing screen erases the whole
# terminal any more, all five of them painting through the shared frame
# writer instead (`src/screen/frame_writer.rs`). `2` to `5` walk from
# dispatch, where the screen opens, through queue, routines and overrides to
# eval, and `4` to `1` walk all the way back — every tab
# this screen has, both ways, with no `enter` anywhere so nothing is started
# or queued.
ALL_TABS="$LIVE/all-tabs.txt"
works "cycling every tab does not crash the screen" \
  script -qec "stty cols 100; printf '23454321' | '$SPOOLWAY'" "$ALL_TABS"
if grep -aqF $'\x1b[2J' "$ALL_TABS"; then
  bad "no frame drawn while cycling every tab still erases the whole screen"
  tail -30 "$ALL_TABS" | cat -v
else
  ok "no frame drawn while cycling every tab still erases the whole screen"
fi
sed 's/\x1b\[[0-9;]*m//g' "$ALL_TABS" >"$ALL_TABS.plain"
# The check above passes on an empty capture too — a screen that crashed or
# quit before drawing a single tab has no `ESC[2J` in it either. These five
# require every tab this walk visits actually drew, so the check above is
# proof about frames that were really there.
has "the walk actually reached the dispatch tab" "dispatcher stopped" "$ALL_TABS.plain"
has "and the queue tab" "─ [groups]" "$ALL_TABS.plain"
has "and the routines tab" "$(lit '[3] ROUTINES')" "$ALL_TABS"
has "and the overrides tab" "$(lit '[4] OVERRIDES')" "$ALL_TABS"
# The eval tab's first frame is drawn before its load can have run past the
# spool's delay, so nothing dims it and its own label is lit, as the others'.
has "and the eval tab, 5 from overrides" "$(lit '[5] EVAL')" "$ALL_TABS"
lacks "with no JOBS label left on the strip" "JOBS" "$ALL_TABS.plain"
has "and the eval tab" "╭─ [eval]   directories   trials " "$ALL_TABS.plain"

# A tab keeps its view until spoolway quits: the eval tab is left on per task
# and visited again, and the second visit opens on per task, not on totals.
# Its load runs on a thread, so each key waits for the frame before it.
EVAL_KEEP="$LIVE/eval-keep.txt"
works "leaving the eval tab on per task and coming back ends when its keys run out" \
  script -qec "stty cols 100 rows 30; { sleep 1.5; printf 5; sleep 2; printf t; sleep 1; printf 2; sleep 1; printf 5; sleep 3; } | '$SPOOLWAY'" "$EVAL_KEEP"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$EVAL_KEEP" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "the second visit to the eval tab draws it" "$(lit '[5] EVAL')" "$EVAL_KEEP"
has "and opens it on per task, as it was left" " · per task " "$LAST"
# It keeps its rows too: the second visit draws the rows the first one loaded
# and reads nothing. Its first frame, the one after the queue tab's last, is
# already a table under the full key line, where a visit that loads opens on
# an empty frame keyed `[q] quit` alone. No frame of it dims the strip under
# the loading spool.
EVAL_BACK="$LIVE/eval-back.raw"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" }
     { plain = $0; gsub(/\033\[[0-9;]*m/, "", plain) }
     back { print > OUT; if (!first) { print plain > FIRST; first = 1 } }
     index(plain, "─ [groups]") { back = 1; first = 0; close(OUT); printf "" > OUT; close(FIRST); printf "" > FIRST }' \
  OUT="$EVAL_BACK" FIRST="$LAST" "$EVAL_KEEP"
has "coming back to the eval tab draws its rows at once" "[r] refresh" "$LAST"
lacks "with no spool turned over them" "$(dimmed '[5] EVAL')" "$EVAL_BACK"

# `3` from the dispatch tab, where the screen opens, reaches the routines tab,
# between queue and overrides, listing the one routine under `.spoolway/routines/`.
# Written last, so no check above runs with a routine in the checkout.
mkdir -p .spoolway/routines/nightly
task_doc .spoolway/routines/nightly/audit-deps.md audit-deps "$BODY" "group: nightly"
ROUTINES="$LIVE/routines.txt"
works "3 from the opening tab ends when its keys run out" \
  script -qec "stty cols 100; printf '3' | '$SPOOLWAY'" "$ROUTINES"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$ROUTINES" >"$LAST.raw"
sed 's/\x1b\[[0-9;]*m//g' "$LAST.raw" >"$LAST"
has "3 reaches the routines tab" "$(lit '[3] ROUTINES')" "$LAST.raw"
has "titled routines, bracketed while the list has focus" "─ [routines] ─" "$LAST"
has "listing the routine" "> [ ] nightly" "$LAST"
has "under its own key line, naming no enter with nothing ticked" \
  "[space] select   [o] routine options   [q] quit" "$LAST"

# A full board in a short pane scrolls its task table rather than cutting the
# frame off at the bottom. Thirty queued tasks in six groups are more than a
# 30-row terminal leaves the dispatch tab's table, so its last table row is a
# marker counting the tasks under it, and the key line is still drawn under
# the box. `stty` sizes the pty `script` opens before the screen measures it;
# nothing is dispatched, so the tasks stay where they were written.
for g in 1 2 3 4 5 6; do
  for t in 1 2 3 4 5; do
    task_doc "$SPOOLWAY_PROJECT_HOME/queue/full-$g-$t.md" "full-$g-$t" "$BODY" \
      "stage: queued" "group: full-$g"
  done
done
FULL="$LIVE/full.txt"
works "a full board in a short pane ends when its keys run out" \
  script -qec "stty rows 30 cols 120; printf '' | '$SPOOLWAY'" "$FULL"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$FULL" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "the full board is under the strip" "[1] DISPATCH        [2] QUEUE" "$LAST"
has "its cursor's row is drawn" "▸ " "$LAST"
has "its last table row counts the tasks out of view" "tasks below" "$LAST"
has "the key line is still drawn under it" "[o] task options" "$LAST"
ends_on_a_tip "full" "$LAST"

# `dispatch.tips = false` takes the row away. The frame goes to a file of its
# own, so the margin check below still measures the board with its tip row, and
# the setting is put back straight after.
must "tips are turned off" "$SPOOLWAY" config set dispatch.tips false
NOTIPS="$LIVE/no-tips.txt"
works "the full board is drawn again" \
  script -qec "stty rows 30 cols 120; printf '' | '$SPOOLWAY'" "$NOTIPS"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$NOTIPS" |
  sed 's/\x1b\[[0-9;]*m//g' >"$NOTIPS.plain"
has "with tips off it is still the full board" "tasks below" "$NOTIPS.plain"
lacks "with tips off no tip row is drawn" "│ tip: " "$NOTIPS.plain"
must "tips are turned back on" "$SPOOLWAY" config set dispatch.tips true

# The margin, read off a real pty rather than a test terminal: at 120 columns
# no row of the full board touches column 0 or column 119. Each row ends in the
# writer's save-cursor, clear-to-end, restore-cursor, which is taken out before
# a row is measured, and its width is counted in characters, not bytes, since
# the boxes are drawn in multi-byte glyphs. The rows stop at the key line's last
# row, before `script`'s own closing lines. The two blank rows under the key
# line are cleared rather than written, so a transcript cannot show them; the
# unit test over every tab decides those.
tr -d '\r' <"$LAST" | sed -e 's/\x1b7\x1b\[K\x1b8//g' -e 's/\x1b\[[0-9;?]*[A-Za-z]//g' | sed '/\[q\] quit/q' >"$LAST.rows"
EDGE=$(LC_ALL=C.UTF-8 awk '/[^[:space:]]/ && (substr($0, 1, 1) != " " || length($0) > 119) { n++ } END { print n + 0 }' "$LAST.rows")
if [ "$EDGE" = 0 ]; then ok "no row of the full board touches either edge of a 120-column terminal"
else bad "no row of the full board touches either edge of a 120-column terminal ($EDGE rows do)"; head -40 "$LAST.rows"; fi
rm -f "$SPOOLWAY_PROJECT_HOME"/queue/full-*.md

# Delete on the queue tab (`o`, down twice, `enter`) takes a pending group
# and every pending task in any group that depends on one of its tasks.
# `checkout-total` depends on `cart-totals`, so deleting `cart` takes it too,
# and `checkout-page` stays. `cart-discounts` is written last, so `cart` is
# the newest group and the one the cursor opens on.
PENDING="$SPOOLWAY_PROJECT_HOME/pending"
pending_doc checkout-page "$BODY" "group: checkout"
pending_doc checkout-total "$BODY" "group: checkout" "depends_on: [cart-totals]"
pending_doc cart-discounts "$BODY" "group: cart" "depends_on: [cart-totals]"

# Delete asks, esc keeps every file.
DELETE="$LIVE/pending-delete.txt"
on_screen 'o\x1b[B\x1b[B\r\x1b' "$DELETE"
works "delete then esc keeps the group's tasks" \
  test -f "$PENDING/cart-totals.md" -a -f "$PENDING/cart-discounts.md"
works "and the dependent in another group" test -f "$PENDING/checkout-total.md"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } /delete group cart/ { last = $0 } END { print last }' \
  "$DELETE" | sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "delete opens the delete popup" "─ delete group cart " "$LAST"
has "counting every pending task it takes" "delete 3 pending tasks:" "$LAST"
has "naming the dependent in another group" "checkout-total   (depends on cart-totals)" "$LAST"
lacks "never a task nothing in the set depends on" "checkout-page" "$LAST"
lacks "and no row for its one answer" "> delete" "$LAST"

# Delete asks, enter removes the files and the group leaves the list.
on_screen 'o\x1b[B\x1b[B\r\r' "$DELETE"
works "delete then enter removes the group's tasks" \
  test ! -e "$PENDING/cart-totals.md" -a ! -e "$PENDING/cart-discounts.md"
works "and the dependent in another group" test ! -e "$PENDING/checkout-total.md"
works "a task nothing in the set depends on stays" test -f "$PENDING/checkout-page.md"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$DELETE" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "the cursor is on the group that is left" "> [ ] checkout" "$LAST"
lacks "the deleted group has left the list" "cart" "$LAST"
lacks "with no popup over it" "[enter] confirm" "$LAST"

# A plan page no task names gets a row of its own under the queueable
# groups. The screen opened above over an empty `plans/`, so the stamp it
# wrote then lets every later page through. `↓` moves onto the plan row, and
# the tasks pane beside it names only the skill that cuts it.
PLAN_ROW="$LIVE/plan-row.txt"
mkdir -p "$SPOOLWAY_PROJECT_HOME/plans"
echo '<html></html>' >"$SPOOLWAY_PROJECT_HOME/plans/2026-10-21-search.html"
on_screen '\x1b[B' "$PLAN_ROW"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$PLAN_ROW" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "the queueable group keeps its checkbox" "[ ] checkout" "$LAST"
has "the plan row is drawn under it, by name, with no checkbox" "│ >     search " "$LAST"
has "the tasks pane beside it says how to cut it" "│   use /spoolway-tasks " "$LAST"
lacks "with no task drawn for it" "pipeline:" "$LAST"

# The plan row's menu opens on open plan; delete, its second item, asks
# once, and `enter` removes the page, so the row leaves the list.
PLAN_DELETE="$LIVE/plan-delete.txt"
on_screen '\x1b[Bo\x1b[B\r\r' "$PLAN_DELETE"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } /delete plan search/ { last = $0 } END { print last }' \
  "$PLAN_DELETE" | sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "delete on a plan row opens its popup" "─ delete plan search " "$LAST"
has "naming its one page" "plans/2026-10-21-search.html" "$LAST"
works "delete then enter removes the plan page" \
  test ! -e "$SPOOLWAY_PROJECT_HOME/plans/2026-10-21-search.html"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$PLAN_DELETE" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
# Matched with the row's indent: the key line under the frame says
# `[f] search` too.
lacks "the plan row has left the list" "    search " "$LAST"

# Edit pipeline on a pending task (`→`, `o`, `↓`, `enter`) opens the
# picker over the project's other pipelines. `f` searches it down to
# bugfix, `enter` leaves the search and `enter` picks it: the task's pending
# file then names bugfix, and the tasks pane shows it with no popup left.
# `checkout-page` is the one pending task left, on `default`.
EDIT_PIPELINE="$LIVE/edit-pipeline.txt"
on_screen '\x1b[Co\x1b[B\rfbugfix\r\r' "$EDIT_PIPELINE"
sed 's/\x1b\[[0-9;]*m//g' "$EDIT_PIPELINE" >"$EDIT_PIPELINE.plain"
has "a pending task's menu lists edit pipeline after open task" \
  "│    edit pipeline " "$EDIT_PIPELINE.plain"
has "edit pipeline opens the picker titled with the task" \
  "╭─ pipeline for checkout-page ─" "$EDIT_PIPELINE.plain"
has "under the picker's key row" "[enter] confirm   [f] search   [esc] back" \
  "$EDIT_PIPELINE.plain"
has "enter writes the pick into the pending file" "pipeline: bugfix" \
  "$PENDING/checkout-page.md"
lacks "over the pipeline it named before" "pipeline: default" "$PENDING/checkout-page.md"
has "and keeps its other keys" "group: checkout" "$PENDING/checkout-page.md"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$EDIT_PIPELINE" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
works "the tasks pane shows the new pipeline" grep -qE 'pipeline: +bugfix' "$LAST"
lacks "with no popup left over it" "╭─ pipeline for checkout-page" "$LAST"

# Edit lands in on the same task, a chain head since it depends on nothing in
# its group (`→`, `o`, `↓` twice, `enter`), opens the picker over the
# project's branches, task branches included. `f` searches it down to a task
# branch made here, `enter` leaves the search and `enter` picks it: the
# pending file then names it as `base:`, and the tasks pane's `lands in:` row
# shows it. The project has no `origin`, so the picker lists at once.
must "a task branch to land in" git branch task/e2e-lands-in
EDIT_LANDS_IN="$LIVE/edit-lands-in.txt"
on_screen '\x1b[Co\x1b[B\x1b[B\rftask/e2e-lands-in\r\r' "$EDIT_LANDS_IN"
sed 's/\x1b\[[0-9;]*m//g' "$EDIT_LANDS_IN" >"$EDIT_LANDS_IN.plain"
has "a chain head's menu lists edit lands in after edit pipeline" \
  "│    edit lands in " "$EDIT_LANDS_IN.plain"
has "edit lands in opens the picker titled with the task" \
  "╭─ lands in for checkout-page ─" "$EDIT_LANDS_IN.plain"
has "enter writes the pick into the pending file" "base: task/e2e-lands-in" \
  "$PENDING/checkout-page.md"
has "and keeps its other keys" "pipeline: bugfix" "$PENDING/checkout-page.md"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$EDIT_LANDS_IN" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
works "the tasks pane shows where it lands" grep -qE 'lands in: +task/e2e-lands-in' "$LAST"
lacks "with no popup left over it" "╭─ lands in for checkout-page" "$LAST"
must "clean up: the task branch" git branch -D task/e2e-lands-in

# Delete routine on the routines tab (`3`, `o`, down, `enter`) asks with one
# answer, so its popup draws no `> delete` row: it ends on its body, a blank
# row and the shared key row, and `enter` still deletes the routine folder.
ROUTINE_DELETE="$LIVE/routine-delete.txt"
on_screen '3o\x1b[B\r\r' "$ROUTINE_DELETE"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } /delete this routine/ { last = $0 } END { print last }' \
  "$ROUTINE_DELETE" | sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "delete routine opens its popup" "─ delete this routine " "$LAST"
has "naming the routine and its task count" "nightly · 1 task" "$LAST"
lacks "with no answer row" "> delete" "$LAST"
works "its body is followed by a blank row and the key row" bash -c \
  'grep -B2 -F "[enter] confirm   [esc] close" "$1" | head -1 |
     grep -qF "and only git can bring it back."' _ "$LAST"
works "enter deletes the routine" test ! -e .spoolway/routines/nightly

# Before anything is written the overrides layer is empty, so the active
# section (`←` from config wraps onto it) has nothing for `space`, `a` or
# `o` to act on, and its key line names only `w` and `q`. Read off the last
# frame, since the config section's own key line ends the same way.
EMPTY_LAYER="$LIVE/overrides-empty-layer.txt"
on_screen '4\x1b[D' "$EMPTY_LAYER"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$EMPTY_LAYER" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "← from config wraps onto the empty active section" \
  "╭─ config   pipeline   prompts   [active (0)] ─" "$LAST"
has "an empty layer's key line names only w and q" " [w] open workspace   [q] quit" "$LAST"
lacks "and no select" "[space] select" "$LAST"
lacks "nor options" "[o] options" "$LAST"

# The overrides tab (`4` from the queue tab) opens on its config
# section. Two listed keys are set through their fields: `f` searches the
# list down to `lane_quiet`, which leaves the cursor on it, `enter` leaves
# the search, and `enter` opens its field filled with the value in use,
# which the backspaces clear before `5m` is typed and saved. `f` again, the
# old query backspaced away and `visible_lanes` typed, reaches the second
# key, set to `4` the same way. Run after every other screen check, since
# the layer it leaves would open the overrides gate on the dispatch tab.
OVERRIDES_TAB="$LIVE/overrides-tab.txt"
on_screen '4flane_quiet\r\r\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f5m\rf\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7fvisible_lanes\r\r\x7f\x7f\x7f\x7f4\r' \
  "$OVERRIDES_TAB"
sed 's/\x1b\[[0-9;]*m//g' "$OVERRIDES_TAB" >"$OVERRIDES_TAB.plain"
has "4 reaches the overrides tab" "$(lit '[4] OVERRIDES')" "$OVERRIDES_TAB"
has "it opens on config, its sections named in the box title" \
  "╭─ [config]   pipeline   prompts   active (0) ─" "$OVERRIDES_TAB.plain"
has "enter on a key opens its field" "╭─ set dispatch.lane_quiet ─" "$OVERRIDES_TAB.plain"
has "and on the second key opens its own" "╭─ set dispatch.visible_lanes ─" "$OVERRIDES_TAB.plain"
lacks "the list draws no + new key row" "+ new key" "$OVERRIDES_TAB.plain"
# The fixture's `[agents.pi]` profile leaves `concurrency` out, and the layer
# does not set it either, so its row, the one under the table's heading, is
# drawn with the dim code and reads `not set`.
works "a concurrency no file sets is dimmed and reads not set" bash -c \
  'grep -A1 -F "│   agents.pi " "$1" | grep -qF "$2"' _ "$OVERRIDES_TAB" \
  "$(printf '\033[2m    concurrency                 not set\033[0m')"
CONFIG_LAYER="$SPOOLWAY_PROJECT_HOME/overrides/config.toml"
has "the listed key is in the layer as typed" 'lane_quiet = "5m"' "$CONFIG_LAYER"
has "and so is the second, written as a number" "visible_lanes = 4" "$CONFIG_LAYER"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$OVERRIDES_TAB" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "active counts both keys" "active (2)" "$LAST"

# The overrides tab's pipeline section sets one step field on steps in two
# pipelines. bugfix's steps leave `effort` out, with its lines deleted here,
# and default's carry it blank. With no step setting it, hiding the steps
# that leave it out would leave nothing to pick, so the picker lists them
# all and offers no `h`. `→` moves onto the section, seven `↓` past the
# six fields every step takes and model onto effort, and `enter` lists both
# pipelines with their steps under them, with no `enter` named until `a`
# selects every step. `enter` opens the value field, `low` is typed and
# saved, and `enter` closes the popup the save opened.
sed -i '/^[[:space:]]*effort: ""[[:space:]]*$/d' .spoolway/pipelines/bugfix.yml
lacks "bugfix's steps leave effort out" "effort:" .spoolway/pipelines/bugfix.yml
PIPELINE_TAB="$LIVE/overrides-pipeline.txt"
on_screen '4\x1b[C\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\ra\rlow\r\r' \
  "$PIPELINE_TAB"
sed 's/\x1b\[[0-9;]*m//g' "$PIPELINE_TAB" >"$PIPELINE_TAB.plain"
has "→ moves onto the pipeline section" \
  "╭─ config   [pipeline]   prompts   active (2) ─" "$PIPELINE_TAB.plain"
has "it lists the fields every step takes first" "all steps" "$PIPELINE_TAB.plain"
has "it lists effort under the agent steps" "agent steps" "$PIPELINE_TAB.plain"
has "the field list's key line names enter as select" \
  "[enter] select   [f] search   [o] options   [w] open workspace" "$PIPELINE_TAB.plain"
lacks "and no key line names tab" "[tab]" "$PIPELINE_TAB.plain"
lacks "the step selection keeps the section names over its box" "select steps for" \
  "$PIPELINE_TAB.plain"
has "the step picker names no enter before a step is selected, and no h where no step sets the field" \
  "[space] select   [a] select all   [esc] back" "$PIPELINE_TAB.plain"
has "and names enter as set value once a selects every step" \
  "[space] select   [a] select all   [enter] set value   [esc] back" "$PIPELINE_TAB.plain"
has "every pipeline lists its not-set steps before any is selected" \
  "[ ] reproduce            not set" "$PIPELINE_TAB.plain"
has "a step that leaves effort out reads not set" "[x] reproduce            not set" \
  "$PIPELINE_TAB.plain"
# The board's task panel, drawn in the opening frames of this transcript, is
# titled "details current selected task", so its line is left out of the search.
works "a pipeline row draws no count of its selected steps" \
  bash -c '! grep -v "details current selected task" "$1" | grep -qF " selected "' _ \
  "$PIPELINE_TAB.plain"
has "the save says what it wrote" "effort on 10 steps in 2 pipelines" "$PIPELINE_TAB.plain"
PATCHES="$SPOOLWAY_PROJECT_HOME/overrides/pipelines"
has "bugfix's patch sets the effort its steps left out" "effort: low" "$PATCHES/bugfix.yml"
has "and default's sets it too" "effort: low" "$PATCHES/default.yml"

# On a field some step sets, the picker opens with the steps that leave it
# out hidden. `→` moves onto the section, two `↓` onto on_fail, and
# `enter` lists the steps that route a failure. bugfix's reproduce leaves
# on_fail out, so it is not listed until `h` shows it. No step is selected
# yet, so the key line names no `enter`.
ON_FAIL_TAB="$LIVE/overrides-on-fail.txt"
on_screen '4\x1b[C\x1b[B\x1b[B\r' "$ON_FAIL_TAB"
sed 's/\x1b\[[0-9;]*m//g' "$ON_FAIL_TAB" >"$ON_FAIL_TAB.plain"
has "the step picker's key line names h on a field some step sets" \
  "[space] select   [a] select all   [h] show not set   [esc] back" \
  "$ON_FAIL_TAB.plain"
lacks "and no enter with no step selected" "[a] select all   [enter] set value" \
  "$ON_FAIL_TAB.plain"
lacks "a step that leaves on_fail out starts hidden" "[ ] reproduce " "$ON_FAIL_TAB.plain"

# The overrides tab's prompts section copies one prompt into the layer.
# `→` twice moves onto the section, `f` searches it down to implementer,
# `enter` leaves the search, and `enter` on the prompt writes the copy and
# opens the popup naming it, which `enter` closes. `w` is left to the unit
# tests, since it starts a file manager outside this run.
PROMPTS_TAB="$LIVE/overrides-prompts.txt"
on_screen '4\x1b[C\x1b[Cfimplementer\r\r\r' "$PROMPTS_TAB"
sed 's/\x1b\[[0-9;]*m//g' "$PROMPTS_TAB" >"$PROMPTS_TAB.plain"
has "→ twice moves onto the prompts section" \
  "╭─ config   pipeline   [prompts]   active (" "$PROMPTS_TAB.plain"
has "its key line names enter and w" \
  "[enter] override   [f] search   [w] open workspace" "$PROMPTS_TAB.plain"
lacks "and no key line names tab" "[tab]" "$PROMPTS_TAB.plain"
has "enter says where the copy is" "wrote overrides/prompts/implementer/PROMPT.md" \
  "$PROMPTS_TAB.plain"
PROMPT_COPY="$SPOOLWAY_PROJECT_HOME/overrides/prompts/implementer/PROMPT.md"
works "the copy is in the layer" test -f "$PROMPT_COPY"
works "and holds the tracked prompt" cmp -s .spoolway/prompts/implementer/PROMPT.md "$PROMPT_COPY"

# The overrides tab's active section deletes one key from the layer. `←`
# from config wraps round onto the section, which lists config.toml first
# with its keys sorted under it, so `↓` lands on dispatch.lane_quiet. `o`
# opens its menu on `edit`, `↓` moves onto `delete selected`, `enter` there
# opens the confirm popup naming the file and the key, and `enter` deletes
# it.
ACTIVE_TAB="$LIVE/overrides-active.txt"
on_screen '4\x1b[D\x1b[Bo\x1b[B\r\r' "$ACTIVE_TAB"
sed 's/\x1b\[[0-9;]*m//g' "$ACTIVE_TAB" >"$ACTIVE_TAB.plain"
has "← from config wraps onto the active section" \
  "╭─ config   pipeline   prompts   [active (" "$ACTIVE_TAB.plain"
has "it lists the layer's config.toml" "[ ] config.toml" "$ACTIVE_TAB.plain"
has "with the key set earlier under it" "[ ] dispatch.lane_quiet" "$ACTIVE_TAB.plain"
has "a prompt reads whole file" "[ ] prompts/implementer            whole file" \
  "$ACTIVE_TAB.plain"
has "its key line names space, a, o and w" \
  "[space] select   [a] select all   [o] options   [w] open workspace" \
  "$ACTIVE_TAB.plain"
lacks "and no key line names tab" "[tab]" "$ACTIVE_TAB.plain"
has "o opens the key's menu" "╭─ dispatch.lane_quiet ─" "$ACTIVE_TAB.plain"
has "the menu opens on edit" "│  > edit " "$ACTIVE_TAB.plain"
has "delete selected opens one confirm popup" "╭─ delete this override ─" \
  "$ACTIVE_TAB.plain"
has "which names the file and the key" "config.toml   dispatch.lane_quiet" \
  "$ACTIVE_TAB.plain"
lacks "enter deletes the key from the layer" "lane_quiet" "$CONFIG_LAYER"
has "and keeps the other key" "visible_lanes = 4" "$CONFIG_LAYER"

# The active section promotes pipelines/bugfix.yml onto a local branch no
# checkout has. config.toml is first with its one key left, so `↓` twice
# lands on bugfix's file row. `o` opens its menu with `promote selected`
# under `edit`, `↓` moves onto it, and `enter` opens the branch picker,
# where `f` searches it down to the branch. `enter` leaves the search,
# `enter` picks the branch, and `enter` on the confirm popup makes the
# worktree and writes the file.
must "a local branch with no checkout" git branch feature/promote
PROMOTE_TAB="$LIVE/overrides-promote.txt"
on_screen '4\x1b[D\x1b[B\x1b[Bo\x1b[B\rffeature/promote\r\r\r' "$PROMOTE_TAB"
sed 's/\x1b\[[0-9;]*m//g' "$PROMOTE_TAB" >"$PROMOTE_TAB.plain"
has "o on a whole file offers promote selected" "│  > promote selected" \
  "$PROMOTE_TAB.plain"
has "promote opens the branch picker" "╭─ promote pipelines/bugfix.yml to ─" \
  "$PROMOTE_TAB.plain"
has "the confirm popup names the worktree it makes" \
  "makes a worktree for feature/promote at" "$PROMOTE_TAB.plain"
has "and the file, uncommitted" "and writes .spoolway/pipelines/bugfix.yml there," \
  "$PROMOTE_TAB.plain"
has "the write says where it landed" "╭─ promoted ─" "$PROMOTE_TAB.plain"
PROMOTED="$LIVE/proj-feature-promote"
works "a worktree is made beside the project" test -d "$PROMOTED"
has "on the picked branch" "feature/promote" \
  <(git -C "$PROMOTED" branch --show-current)
has "its bugfix pipeline holds the promoted effort" "effort: low" \
  "$PROMOTED/.spoolway/pipelines/bugfix.yml"
lacks "the main checkout's is untouched" "effort: low" .spoolway/pipelines/bugfix.yml
works "nothing is committed on the branch" \
  test "$(git rev-parse feature/promote)" = "$(git rev-parse HEAD)"
has "the layer keeps the promoted entry" "effort: low" "$PATCHES/bugfix.yml"

# Off a terminal: the grouped help, on stderr, the way it always was.
HELP="$LIVE/help.txt"
"$SPOOLWAY" 2>"$HELP" | cat >/dev/null
has "spoolway | cat still prints the grouped help" "Your work:" "$HELP"

# ------------------------------------------- pick a source folder at the start
# Bare `spoolway` in a main checkout with no `.spoolway/` and no source line,
# while a worktree of the repository holds one, opens a picker of those
# worktrees before any tab. `esc` leaves with nothing written. `enter` writes
# the worktree as the `source` line and opens the screen on it, with one row
# under the strip naming the setup folder it reads. Last in the suite: the
# fixture is a repository of its own, and `new_repo` moves into it.
new_repo "$LIVE/pick-app"
must "a feature worktree of a repository with no setup" \
  git worktree add -q -b feature/adopt "$LIVE/pick-adopt"
ADOPT=$(cd "$LIVE/pick-adopt" && pwd -P)
must "init in the worktree sets it up" env -C "$ADOPT" "$SPOOLWAY" init --yes
must "and its source line is cleared" "$SPOOLWAY" config source --clear
project_home_after_init
# The picker and the row name a folder under home by its `~` form.
case "$ADOPT" in
  "$HOME"/*) ADOPT_SHORT="~/${ADOPT#"$HOME"/}" ;;
  *) ADOPT_SHORT=$ADOPT ;;
esac

PICK_ESC="$LIVE/pick-esc.txt"
works "bare spoolway with nothing to read ends on esc" \
  script -qec "stty cols 100; printf '\033' | '$SPOOLWAY'" "$PICK_ESC"
sed 's/\x1b\[[0-9;]*m//g' "$PICK_ESC" >"$PICK_ESC.plain"
has "it opens the picker" "╭─ read the setup from ─" "$PICK_ESC.plain"
has "listing the worktree that holds a .spoolway/" "│  > $ADOPT_SHORT " "$PICK_ESC.plain"
# The box widens to fit a long path, so the key row is matched unpadded.
has "under the pick-one keys" "│  [enter] confirm   [f] search   [esc] back" \
  "$PICK_ESC.plain"
# The file's own comments name `source`, so the line itself is matched.
works "esc writes no source line" \
  bash -c '! grep -qE "^[[:space:]]*source[[:space:]]*=" "$1"' _ "$SPOOLWAY_PROJECT_HOME/project.toml"

PICK_ENTER="$LIVE/pick-enter.txt"
works "enter picks the worktree and opens the screen" \
  script -qec "stty cols 100; printf '\r' | '$SPOOLWAY'" "$PICK_ENTER"
sed 's/\x1b\[[0-9;]*m//g' "$PICK_ENTER" >"$PICK_ENTER.plain"
has "the pick is written as the source line" "source = \"$ADOPT\"" \
  "$SPOOLWAY_PROJECT_HOME/project.toml"
has "the screen opens on the dispatch tab" "dispatcher stopped" "$PICK_ENTER.plain"
has "with the row naming the setup it reads" "setup  $ADOPT_SHORT/.spoolway" \
  "$PICK_ENTER.plain"
PICK_AGAIN="$LIVE/pick-again.txt"
works "the next start opens the screen straight away" \
  script -qec "stty cols 100; printf '' | '$SPOOLWAY'" "$PICK_AGAIN"
sed 's/\x1b\[[0-9;]*m//g' "$PICK_AGAIN" >"$PICK_AGAIN.plain"
lacks "with no picker" "read the setup from" "$PICK_AGAIN.plain"
has "and the row still there" "setup  $ADOPT_SHORT/.spoolway" "$PICK_AGAIN.plain"

finish
