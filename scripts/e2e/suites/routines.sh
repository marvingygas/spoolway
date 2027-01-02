#!/usr/bin/env bash
# Repeatable tasks under `.spoolway/routines/`, driven end to end
# through bare `spoolway`'s routines tab and the queue tab's save-as-routine panel — the one
# path no unit test can drive, since `run_screen` is exercised headlessly in
# Rust already, but never as the whole binary reading real keystrokes off a
# real pipe, under the pty `on_screen` gives it, against a real, tracked
# `.spoolway/routines/` tree.
#
# Nothing here drives a dispatcher: what is asserted is that `enter` lands
# the right task files in the queue directory, under minted ids, with their
# bodies untouched, that save as routine copies a pending group's documents back
# into the checkout, that delete removes a routine with the jobs that point
# into it, that edit schedule saves a job for a routine to the user store, that
# the details pane draws a routine's job above its tasks, that the
# routine's options menu deactivates, activates and edits that job, that
# activating one beside an active job is refused, and that a job whose
# routine is gone gets a row of its own to point it at a routine from. No
# `new_forge`/`install_agents` needed for the same reason `trials.sh` needs none.
#
# No `covers:` tag of its own — see `commands.sh`'s own queue-screen block:
# the map `coverage.sh` builds only enumerates `config.toml` keys and
# pipeline step keys, and a queue-screen gesture is neither.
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

# A nested `.spoolway/routines/` tree, tracked in the checkout rather than
# under the project's own runtime home: `nightly/` holds two documents
# straight in it, one depending on the other, so queueing the whole folder
# has to remap that `depends_on` onto the ids it actually mints —
# `maintenance/weekly/` is one folder deep besides. A routine is only ever a
# folder directly under `.spoolway/routines/`, so `weekly` is no row of its
# own: its task counts toward `maintenance`, shows under it and queues with
# it.
BODY="$LIVE/body.md"
task_body "$BODY"
mkdir -p .spoolway/routines/nightly .spoolway/routines/maintenance/weekly
task_doc .spoolway/routines/nightly/audit-deps.md audit-deps "$BODY" "group: nightly"
task_doc .spoolway/routines/nightly/audit-docs.md audit-docs "$BODY" \
  "group: nightly" "depends_on: [audit-deps]"
task_doc .spoolway/routines/maintenance/weekly/prune.md prune "$BODY" "group: maintenance"

# `3` moves from the queue tab `on_screen` hands over to the routines tab;
# `j` moves the cursor off `maintenance` (alphabetically first) onto
# `nightly`; `space` ticks it; `enter` queues both its documents as one batch
# — starting a dispatcher is the dispatch tab's `enter`, not this one's; the
# trailing `n` is noise: the popup saying what was queued reads no key, and
# the routines pane beneath it ignores `n`. The pipe running dry ends the
# screen, the same way `trials.sh` does.
on_screen '3j \rn' /dev/null

works "the first task reaches the queue under a minted id" \
  test -f "$SPOOLWAY_PROJECT_HOME/queue/audit-deps-1.md"
works "and the second beside it" \
  test -f "$SPOOLWAY_PROJECT_HOME/queue/audit-docs-1.md"
works "never the tasks' own bare ids" \
  bash -c '[ ! -e "$1/queue/audit-deps.md" ] && [ ! -e "$1/queue/audit-docs.md" ]' \
  _ "$SPOOLWAY_PROJECT_HOME"

has "the minted copy keeps the task's own group" "group: nightly" \
  "$SPOOLWAY_PROJECT_HOME/queue/audit-deps-1.md"
has "and its body, untouched" "Add \`notes/<id>.md\`" \
  "$SPOOLWAY_PROJECT_HOME/queue/audit-deps-1.md"
has "a depends_on naming a sibling in the same batch is remapped to its own minted id" \
  "depends_on:" \
  "$SPOOLWAY_PROJECT_HOME/queue/audit-docs-1.md"
has "— onto audit-deps's own minted id, not its bare one" "audit-deps-1" \
  "$SPOOLWAY_PROJECT_HOME/queue/audit-docs-1.md"

works "the routines tree is left exactly where it was" \
  test -f .spoolway/routines/nightly/audit-deps.md
has "unminted, unmodified" "id: audit-deps" \
  .spoolway/routines/nightly/audit-deps.md

# The whole of `maintenance`, with the cursor already on it (it sorts
# first) once `3` reaches the routines tab: `space` ticks it and `enter`
# queues it, which takes in `prune` from its nested `weekly/` too — there is
# no `weekly` row to tick on its own. The trailing `n` is noise the
# routines pane beneath the popup ignores, and the pipe running dry ends the
# screen.
on_screen '3 \rn' /dev/null

works "a nested task queues with its top-level routine" \
  test -f "$SPOOLWAY_PROJECT_HOME/queue/prune-1.md"
has "still carrying that routine's group" "group: maintenance" \
  "$SPOOLWAY_PROJECT_HOME/queue/prune-1.md"

# A second run of `maintenance`, ticked from its details rather than the
# list: `3` reaches the routines tab, `→` moves into the details pane, `j`
# moves the task cursor off the first task, and `space` still ticks the
# routine those details belong to, not that one task; `enter` from there
# queues the whole routine. `sweep`, added beside the nested `prune` first,
# is what shows the whole routine went: it depends on `prune`, since a group
# is one chain. `prune-1` is taken by the batch above, so this one mints the
# next number.
#
# `prune-1` lands first, the way a finished run leaves it: a group is one
# chain, and `maintenance` still holding `prune-1` in the queue would make a
# second run of the same routine a second root of it, which `queue add`
# refuses. Archived, the routine's name is free for the next run, and minting
# still skips `prune-1`, since it reads the archive as well as the queue.
sed -i 's/^stage: .*/stage: done/' "$SPOOLWAY_PROJECT_HOME/queue/prune-1.md"
mkdir -p "$SPOOLWAY_PROJECT_HOME/archive"
must "prune-1 lands, as a finished run would" \
  mv "$SPOOLWAY_PROJECT_HOME/queue/prune-1.md" "$SPOOLWAY_PROJECT_HOME/archive/prune-1.md"
task_doc .spoolway/routines/maintenance/sweep.md sweep "$BODY" \
  "group: maintenance" "depends_on: [prune]"

on_screen '3\x1b[Cj \rn' /dev/null

works "space on a routine's details ticks it, and enter there queues its nested task" \
  test -f "$SPOOLWAY_PROJECT_HOME/queue/prune-2.md"
works "and every other task in the routine with it" \
  test -f "$SPOOLWAY_PROJECT_HOME/queue/sweep-1.md"
has "— chained onto the nested task's minted id" "prune-2" \
  "$SPOOLWAY_PROJECT_HOME/queue/sweep-1.md"

# `sweep-1` is unqueued first: it depends on `prune-2` and has not started,
# so the unqueue of `prune-2` below is refused while it is still queued.
# `sweep.md` goes too, so later steps find `maintenance` holding `prune` alone,
# as it did before this check.
must "the sweep copy unqueues" "$SPOOLWAY" queue unqueue sweep-1
must "and its routine file goes, leaving maintenance as it was" \
  rm .spoolway/routines/maintenance/sweep.md

# Unqueuing that copy deletes it. The routine is still in the checkout for the
# routines tab to queue again, so a draft in pending would only be a duplicate
# of it on the queue tab.
UNQUEUE_COPY="$LIVE/routine-unqueue.out"
must "unqueuing a routine copy succeeds" \
  bash -c '"$1" queue unqueue prune-2 >"$2" 2>&1' _ "$SPOOLWAY" "$UNQUEUE_COPY"
has "and says the copy was deleted" "deleted \`prune-2\`" "$UNQUEUE_COPY"
has "naming the routine file" ".spoolway/routines/maintenance/weekly/prune.md" "$UNQUEUE_COPY"
works "the copy's queue file is gone" test ! -e "$SPOOLWAY_PROJECT_HOME/queue/prune-2.md"
works "nothing was written to pending for it" \
  bash -c '! ls "$1"/pending/prune* >/dev/null 2>&1' _ "$SPOOLWAY_PROJECT_HOME"
works "and the routine file is untouched" \
  test -f .spoolway/routines/maintenance/weekly/prune.md

# A pending group, saved as a routine: `o`, down, `enter` opens the panel over `release`,
# already named after the group; `enter` accepts that name and copies its
# one document into `.spoolway/routines/release/`, unchanged; the screen
# then ends as the pipe drains.
pending_doc release-notes "$BODY" "group: release"
on_screen 'o\x1b[B\r\r' /dev/null

works "the saved routine landed in the checkout" \
  test -f .spoolway/routines/release/release-notes.md
has "under its own bare id, untouched" "id: release-notes" \
  .spoolway/routines/release/release-notes.md
has "and its own group" "group: release" \
  .spoolway/routines/release/release-notes.md

# A group whose one document lives only in the archive — the shape a task
# already run once through a pipeline has, carrying every key spoolway
# stamped on that run. `list_groups` lists it from `archive/index.jsonl`,
# rebuilt here because the file was dropped in by hand, and save as routine then opens
# the one `archive/<id>.md` by name and saves it verbatim, so this is save as routine
# over exactly what a finished task looks like, not a fresh producer's
# document. Not `queue/`: the queue tab never lists a
# queued group, and its filter never reaches one. `f` narrows the picker to
# it by name, which reaches a done group without `h`.
#
# The query is `archived-` rather than the whole group name — narrower than
# it needs to be, but it still matches only this group, and every letter of
# it reaches the filter as ordinary text: `s` no longer fires anything
# mid-query the way it once did, so nothing here has to dodge a letter to
# keep from triggering an action early.
# It carries the sections the earlier run appended, which the routine must
# not inherit.
ARCHIVED_BODY="$LIVE/archived-body.md"
{
  cat "$BODY"
  printf '\n## Status Log\n- earlier run: opened the PR\n\n## Handoff\n- earlier run: handoff\n'
} >"$ARCHIVED_BODY"
mkdir -p "$SPOOLWAY_PROJECT_HOME/archive"
task_doc "$SPOOLWAY_PROJECT_HOME/archive/archived-reuse.md" archived-reuse "$ARCHIVED_BODY" \
  "group: archived-reuse" \
  "stage: done" \
  "run: r00000000000000ar" \
  "branch: task/archived-reuse" \
  "base: main" \
  "starts_from: main" \
  "base_commit: 0000000000000000000000000000000000000000" \
  "worktree_path: /nonexistent/archived-reuse" \
  "workspace_id: wZZ" \
  "pane_id: wZZ:p1" \
  "tab_id: wZZ:t1" \
  "attempts: 3" \
  "epic: https://example.invalid/epic/9" \
  "ticket: https://example.invalid/ticket/9"

on_screen 'farchived-\ro\x1b[B\r\r' /dev/null

works "a task an earlier run already stamped still saves as a routine" \
  test -f .spoolway/routines/archived-reuse/archived-reuse.md
has "the author's own group survives the reset" "group: archived-reuse" \
  .spoolway/routines/archived-reuse/archived-reuse.md
has "the group's planned base survives, not the checkout's branch" \
  "base: main" .spoolway/routines/archived-reuse/archived-reuse.md
lacks "stage: is dropped, not copied verbatim" "stage:" \
  .spoolway/routines/archived-reuse/archived-reuse.md
lacks "so is the run id the earlier run minted" "run:" \
  .spoolway/routines/archived-reuse/archived-reuse.md
lacks "and the ticket that earlier run's own hook opened" "ticket:" \
  .spoolway/routines/archived-reuse/archived-reuse.md
lacks "and the epic a fresh run must not inherit" "epic:" \
  .spoolway/routines/archived-reuse/archived-reuse.md
lacks "the earlier run's Status Log is not copied" "## Status Log" \
  .spoolway/routines/archived-reuse/archived-reuse.md
lacks "nor its Handoff" "## Handoff" \
  .spoolway/routines/archived-reuse/archived-reuse.md

# The routines tab reads its folders fresh on the `3` that reaches it, so
# the routine just saved is listed, and it opens with the list's first
# entry under the cursor. `archived-reuse` sorts before every routine folder
# this suite wrote earlier, so `space` ticks it and `enter` queues it
# straight from there, the same `n`-declines-the-dispatcher shape every
# other queueing keystroke here uses.
on_screen '3 \rn' /dev/null

works "the saved routine queues back, past the refusal a stamped copy would hit" \
  test -f "$SPOOLWAY_PROJECT_HOME/queue/archived-reuse-1.md"
has "under a freshly minted id" "id: archived-reuse-1" \
  "$SPOOLWAY_PROJECT_HOME/queue/archived-reuse-1.md"
works "never the earlier run's own bare id" \
  bash -c '! grep -qxF "id: archived-reuse" "$1"' \
  _ "$SPOOLWAY_PROJECT_HOME/queue/archived-reuse-1.md"

# Delete routine deletes a routine and every job that points into it: a user job on the
# whole `nightly` folder, a second, inactive project job on the same folder
# (the clash a hand edit can make), and a user job on `maintenance` that has
# to survive. The folders sort `archived-reuse`, `maintenance`, `nightly`,
# `release`, so `jj` puts the cursor on `nightly`. Its two jobs put activate
# job or deactivate job for each of them on its menu, by name, above delete
# routine, so `o`, down, down, `enter` picks delete routine.
USER_STORE="$SPOOLWAY_PROJECT_HOME/jobs.toml"
PROJECT_STORE=.spoolway/jobs.toml
cat >"$USER_STORE" <<'EOF'
[jobs.nightly-audit]
schedule = "0 3 * * 1-5"
pipeline = "bugfix"
routine = "nightly"

[jobs.weekly-prune]
schedule = "0 4 * * 1"
pipeline = "bugfix"
routine = "maintenance"
EOF
cat >"$PROJECT_STORE" <<'EOF'
[jobs.audit-docs]
schedule = "0 5 * * *"
pipeline = "bugfix"
routine = "nightly"
enabled = false
EOF

# Delete asks, esc keeps everything.
DELETE="$LIVE/routine-delete.txt"
LAST="$LIVE/routine-delete-popup.txt"
on_screen '3jjo\x1b[B\x1b[B\r\x1b' "$DELETE"
works "delete then esc keeps the routine" test -d .spoolway/routines/nightly
has "and its whole-folder job" "[jobs.nightly-audit]" "$USER_STORE"
has "and its second job" "[jobs.audit-docs]" "$PROJECT_STORE"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } /delete this routine/ { last = $0 } END { print last }' \
  "$DELETE" | sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "delete opens the delete popup" "delete this routine" "$LAST"
has "naming the routine and its task count" "nightly · 2 tasks" "$LAST"
has "the whole-folder job beside its store" "nightly-audit   user" "$LAST"
has "the second job beside its store" "audit-docs      project" "$LAST"
lacks "never a job on another routine" "weekly-prune" "$LAST"
lacks "no answer row for its one answer" "> delete" "$LAST"
has "under the shared key row" "[enter] confirm   [esc] close" "$LAST"

# The menu that led there names each job, offering to switch it.
MENU="$LIVE/routine-two-jobs-menu.txt"
on_screen '3jjo' "$MENU"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$MENU" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "a routine with two jobs offers to activate the inactive one" "> activate job audit-docs" "$LAST"
has "or to deactivate the active one" "deactivate job nightly-audit" "$LAST"
has "then delete routine" "delete routine" "$LAST"
lacks "and never edit schedule" "edit schedule" "$LAST"
lacks "nor delete job" "delete job" "$LAST"

# Activate job beside an active job on the same routine (`o`, `enter`)
# writes nothing and says why in a popup.
REFUSED="$LIVE/routine-activate-refused.txt"
on_screen '3jjo\r' "$REFUSED"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } /also runs/ { last = $0 } END { print last }' \
  "$REFUSED" | sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "activate job beside an active job opens a popup" "─ activate job " "$LAST"
has "naming the active job and the routine" "nightly-audit also runs nightly" "$LAST"
# The sentence wraps inside the popup, so its two halves are matched apart.
has "and what to do instead" "and is active. deactivate it" "$LAST"
has "before activating this one" "then activate this one." "$LAST"
has "activate job writes nothing" "enabled = false" "$PROJECT_STORE"

# Delete asks, enter deletes the jobs and then the folder.
on_screen '3jjo\x1b[B\x1b[B\r\r' /dev/null
works "delete then enter removes the routine folder" \
  test ! -e .spoolway/routines/nightly
lacks "and its whole-folder job from the user store" "[jobs.nightly-audit]" "$USER_STORE"
lacks "and its second job from the project store" "[jobs.audit-docs]" "$PROJECT_STORE"
has "a job on another routine is left alone" "[jobs.weekly-prune]" "$USER_STORE"
works "the other routines stay" test -d .spoolway/routines/maintenance
works "nothing is staged" \
  bash -c '[ -z "$(git diff --cached --name-only -- .spoolway/routines .spoolway/jobs.toml)" ]'

# A routine with no job offers edit schedule first, and neither new job nor
# edit job. The folders now sort `archived-reuse`, `maintenance`, `release`,
# so `jj` puts the cursor on `release`, which has no job yet.
MENU="$LIVE/routine-no-job-menu.txt"
LAST="$LIVE/routine-no-job-menu-last.txt"
on_screen '3jjo' "$MENU"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$MENU" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "a routine with no job offers edit schedule first" "> edit schedule" "$LAST"
has "then delete routine" "delete routine" "$LAST"
lacks "and no new job" "new job" "$LAST"
lacks "nor edit job" "edit job" "$LAST"

# Edit schedule (`o`, `enter`) makes a job of the highlighted routine: a
# schedule, a pipeline found by typing, `enter` — and the job is in the user
# store under the routine's own name.
NEW_JOB="$LIVE/routine-new-job.txt"
LAST="$LIVE/routine-new-job-saved.txt"
on_screen '3jjo\r0 3 * * 1-5\rbug\r' "$NEW_JOB"
has "edit schedule saves the job to the user store" "[jobs.release]" "$USER_STORE"
has "with the routine it was made on" 'routine = "release"' "$USER_STORE"
has "with the schedule typed" 'schedule = "0 3 * * 1-5"' "$USER_STORE"
has "with the pipeline picked" 'pipeline = "bugfix"' "$USER_STORE"
lacks "never in the project store" "[jobs.release]" "$PROJECT_STORE"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } /job saved/ { last = $0 } END { print last }' \
  "$NEW_JOB" | sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "and says so in a popup" "release runs at 03:00, Monday to Friday, on bugfix." "$LAST"
has "with its next firing" "next: " "$LAST"
has "and where to change it" "edit or deactivate it with o on its routine." "$LAST"

# A routine with a job offers no second one: its menu is the job's own,
# edit schedule, deactivate job, then delete routine.
MENU="$LIVE/routine-one-job-menu.txt"
on_screen '3jjo' "$MENU"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$MENU" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "a routine with a job offers edit schedule first" "> edit schedule" "$LAST"
has "then deactivate job" "deactivate job" "$LAST"
has "then delete routine" "delete routine" "$LAST"
lacks "and no new job" "new job" "$LAST"
lacks "nor edit job" "edit job" "$LAST"
lacks "nor delete job" "delete job" "$LAST"

# The right pane is titled details and draws the highlighted routine's job
# above its tasks. `archived-reuse`, first under the cursor, has no job, so
# its schedule reads none; `jj` reaches `release`, whose job was saved above.
DETAILS="$LIVE/routine-details.txt"
LAST="$LIVE/routine-details-last.txt"
on_screen '3' "$DETAILS"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$DETAILS" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "the routines tab's right pane is titled details" "─ details ─" "$LAST"
has "beside the focused list's bracketed title" "─ [routines] ─" "$LAST"
has "a routine with no job says its schedule is none" "schedule:    none" "$LAST"
has "and the list's key line names no tab, nor enter with nothing ticked" \
  "[space] select   [o] routine options   [q] quit" "$LAST"
lacks "nor any tab pair" "[tab]" "$LAST"
lacks "a routine row carries no task count" "1 task" "$LAST"
on_screen '3jj' "$DETAILS"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$DETAILS" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "a routine with a job draws the job's schedule" "schedule:    0 3 * * 1-5" "$LAST"
has "and names the job" "job:         release" "$LAST"

# `→` moves focus, and the brackets with it, onto the details pane, and `←`
# from the list wraps round to it too. The key line's `o` pair then names the
# task under the details pane's cursor.
on_screen '3\x1b[C' "$DETAILS"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$DETAILS" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "→ brackets the details pane's title" "─ [details] ─" "$LAST"
has "and leaves the list's plain" "─ routines ─" "$LAST"
has "under a key line naming the task's options and no tab" \
  "[space] select   [o] task options   [q] quit" "$LAST"
on_screen '3\x1b[D' "$DETAILS"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$DETAILS" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "← wraps round to the details pane too" "─ [details] ─" "$LAST"

# Deactivate job (`o`, down, `enter`) writes the job back disabled, to the
# user store it lives in and nowhere else, and the details pane says it is
# inactive; the same keys again are activate job, which drops the key.
on_screen '3jjo\x1b[B\r' "$DETAILS"
has "deactivate job writes the job disabled" "enabled = false" "$USER_STORE"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$DETAILS" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "and the details pane says the job is inactive" "next:        inactive" "$LAST"
lacks "never into the project store" "[jobs.release]" "$PROJECT_STORE"
on_screen '3jjo' "$MENU"
awk 'BEGIN { RS = "\033\\[\\?2026h\033\\[H" } { last = $0 } END { print last }' "$MENU" |
  sed 's/\x1b\[[0-9;]*m//g' >"$LAST"
has "an inactive job offers activate job" "│    activate job" "$LAST"
lacks "in place of deactivate job" "deactivate job" "$LAST"
on_screen '3jjo\x1b[B\r' /dev/null
lacks "activate job writes the job enabled again" "enabled" "$USER_STORE"
has "and keeps it" "[jobs.release]" "$USER_STORE"

# Edit schedule (`o`, `enter`) opens the schedule popup on the job's own
# schedule: eleven backspaces clear `0 3 * * 1-5`, a new one is typed, and
# `enter` on the pipeline popup keeps the job's own pipeline. The job keeps
# its name, its routine and its store.
on_screen "3jjo\r$(printf '\\x7f%.0s' {1..11})0 4 * * *\r\r" /dev/null
has "edit schedule saves the new schedule" 'schedule = "0 4 * * *"' "$USER_STORE"
lacks "in place of the old one" 'schedule = "0 3 * * 1-5"' "$USER_STORE"
has "under the job's own name" "[jobs.release]" "$USER_STORE"
has "keeping its routine" 'routine = "release"' "$USER_STORE"
has "and its pipeline" 'pipeline = "bugfix"' "$USER_STORE"
lacks "never copied into the project store" "[jobs.release]" "$PROJECT_STORE"

# A job whose routine is gone gets a row of its own under the routines, after
# a blank line: `nightly` was deleted above, so a job still naming it is
# missing. The folders sort `archived-reuse`, `maintenance`, `release`, so
# `jjj` puts the cursor on the job's row, whose details say why it never
# fires and whose key line is `o` and `q` alone.
cat >>"$USER_STORE" <<'EOF'

[jobs.nightly-old]
schedule = "0 3 * * 1-5"
pipeline = "bugfix"
routine = "nightly"
EOF
ORPHAN="$LIVE/routine-orphan.txt"
on_screen '3jjj' "$ORPHAN"
sed 's/\x1b\[[0-9;]*m//g' "$ORPHAN" >"$ORPHAN.plain"
has "a job without a routine gets a row named after its routine" "> nightly    " "$ORPHAN.plain"
# On the row itself: the details' `next:` line says "missing" too, so the
# bare word would pass with no mark drawn.
works "marked missing at the row's edge" grep -qE '> nightly +missing' "$ORPHAN.plain"
has "its details say it never fires" "never, its routine is missing" "$ORPHAN.plain"
# The two sentences under them wrap on a narrow pane, so only their
# openings are matched.
has "and why" "no routine nightly" "$ORPHAN.plain"
has "and what to do" "press o to point" "$ORPHAN.plain"
has "its key line is job options and quit" "[o] job options   [q] quit" "$ORPHAN.plain"

# The row takes no tick and queues nothing: `space` ticks `archived-reuse`,
# `jjj` moves onto the job's row, and `space` and `enter` there do nothing,
# so the ticked routine is not queued unseen.
QUEUED_BEFORE=$(find "$SPOOLWAY_PROJECT_HOME/queue" -name '*.md' | wc -l)
on_screen '3 jjj \r' /dev/null
works "space and enter on the job's row queue nothing" \
  test "$(find "$SPOOLWAY_PROJECT_HOME/queue" -name '*.md' | wc -l)" -eq "$QUEUED_BEFORE"

# Its menu offers edit schedule alone, and nothing a routine offers.
MENU="$LIVE/routine-orphan-menu.txt"
on_screen '3jjjo' "$MENU"
sed 's/\x1b\[[0-9;]*m//g' "$MENU" >"$MENU.plain"
has "the job's row offers edit schedule" "> edit schedule" "$MENU.plain"
lacks "and no delete job" "delete job" "$MENU.plain"
lacks "and never delete routine" "delete routine" "$MENU.plain"

# A routine folder holding a file that will not parse is refused whole, and
# the refusal names the file: queueing it any other way would leave the
# routine a task short without a word. `zz-broken` sorts after every other
# folder here, so three `j` put the cursor on it.
mkdir -p .spoolway/routines/zz-broken
task_doc .spoolway/routines/zz-broken/fine.md zz-fine "$BODY" "group: zz-broken"
printf 'no frontmatter fence here\n' >.spoolway/routines/zz-broken/torn.md
BROKEN="$LIVE/routine-unparseable.txt"
on_screen '3jjj \r' "$BROKEN"
has "queueing a routine folder with an unparseable file is refused" "queue refused" "$BROKEN"
has "naming the file" "torn.md" "$BROKEN"
works "and none of the folder's other tasks was queued" \
  bash -c '! ls "$1"/queue/zz-fine-* >/dev/null 2>&1' _ "$SPOOLWAY_PROJECT_HOME"

finish
