#!/usr/bin/env bash
# Does the current binary still read what 0.6.0 wrote?
#
# Every other suite builds its project from a seed written inline — see
# `fixture.sh`'s own header for why that is right for everything else. It is
# wrong for exactly one question: whether `spoolway sync` still carries an
# *actual* old project forward, config values and hand-written prose alike.
# A seed built by today's binary can only ever be current; the only way to
# get something genuinely behind is to have really been that old release
# once. So `scripts/e2e/fixtures/0.6.0/.spoolway/` is not written here — it
# is a `.spoolway/` tree 0.6.0's own `spoolway init` actually scaffolded, at
# 0.6.0's own tag, with `housekeeping.retention_days` then set by that same
# binary's own `config set` and one line of prose hand-added below the
# pipeline file's generated key block, for `spoolway sync` to preserve.
#
# 0.6.0 is the oldest version spoolway upgrades from — see the
# `drop-pre-0-6-migrations` task. A project set up by anything older is set
# up again with `spoolway init`, not carried forward, so there is nothing
# for this suite to stage below that floor and no fixture for it either.
#
# No `covers:` tag of its own, for the same reason `overrides.sh` carries
# none: `housekeeping.retention_days` and the pipeline key block are already
# regular settings with their own coverage: what is being asked here is
# whether *moving* to them across a real upgrade still lands the value,
# which is a question about `spoolway sync`, not about either setting.
#
# Runs in the `pr` and `nightly` tiers. It once ran in `nightly` only, on the
# argument that an ordinary chain never touches `spoolway sync`'s upgrade
# step. That was wrong: a change to what `init` writes made this suite's
# "second init wrote anything at all" check fail, and only `main`'s gate
# saw it, after the merge. The suite takes about a second and a half, so
# a pull request pays almost nothing to learn that its change no longer
# reads what a past release wrote. `nightly` still asks the question daily
# against main, and again from the release workflow before every tag.
set -uo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO=$(cd "$HERE/../../.." && pwd)
# shellcheck source=../lib.sh
source "$HERE/../lib.sh"
# shellcheck source=../fixture.sh
source "$HERE/../fixture.sh"

WORK=${WORK:-$(mktemp -d)}
FIXTURES="$HERE/../fixtures"

# The oldest version this suite still carries a fixture for, and the oldest
# one it ever asks for one below. Below it, a `CHANGELOG.md` section earns no
# note and no check: those releases are not upgraded from any more, and
# `scripts/e2e/fixtures/` below this floor is retired along with the code
# that carried them forward.
FLOOR="0.6.0"

# below_floor <version> — is this version older than `FLOOR`?
#
# `sort -V` rather than a string or numeric compare: every version here is
# `major.minor.patch` and nothing heavier, but a plain string compare reads
# "0.10.0" as older than "0.6.0", and `sort -V` is the one comparison this
# repository already trusts to get that right (see `ci.yml`'s own release
# checks).
below_floor() {
  [ "$1" != "$FLOOR" ] && [ "$(printf '%s\n%s\n' "$1" "$FLOOR" | sort -V | head -1)" = "$1" ]
}

# ------------------------------------------------------- the plan stays honest
#
# A released version at or above `FLOOR`, with no fixture, is a version this
# suite has quietly stopped answering for. Caught here, by name, rather than
# by the suite going on to say nothing about it. A version below `FLOOR` is
# never asked for at all — it predates the upgrade floor, and carries no
# fixture by design.
#
# A fixture is asked for once two things are true of a `CHANGELOG.md` section's
# version: `origin` carries its `v<version>` tag, and `Cargo.toml` has moved
# past it. Either one alone is a check that is false only *while* a version is
# being cut, which is the family `ci.yml`'s dress-rehearsal job exists to
# catch:
#
#   The tag alone would red the publication itself. A fixture is a
#   `.spoolway/` tree that version's own `spoolway init` scaffolded *at that
#   version's own tag* (see this file's header), so it is scaffolded from the
#   published release — the closing step of `docs/releasing.md` — while the
#   release workflow runs this suite again from the tag it has just pushed.
#   Asking there demands something that does not exist yet.
#
#   `Cargo.toml` alone — the rule this carried before — exempts only the one
#   version being cut, which is not the same version in every job that runs
#   this suite. `ci.yml`'s dress-rehearsal bumps `Cargo.toml` to the next
#   minor precisely so these checks run at a version the repo does not have,
#   and inside that job the untagged release commit's own version is no longer
#   the exempt one, so it was asked for a fixture no tag existed to scaffold.
#   That reddened main's daily gate for the whole of 0.4.0's release window,
#   and 0.3.0's rehearsal before it.
#
# Together they ask for exactly the versions that are out and moved past, so
# nothing is retired: a release whose closing fixture was never scaffolded is
# still caught, now by the next dress-rehearsal rather than by the next real
# bump. And the moment an exempt version's fixture does land it is checked like
# any other, so scaffolding one straight after the tag needs no change here.
#
# Read off `origin` rather than off `git tag`: CI checks out a single commit
# without tags, so a local-tag question would answer "nothing needed" for every
# version at once and retire the check altogether. `ls-remote` asks the same
# question from a tagless checkout, needs no credentials against a public
# repository, and fetches nothing. If it cannot be reached at all, this falls
# back to the `Cargo.toml`-only rule, which asks for *more* fixtures rather
# than fewer — an unreachable remote must not be a way to be asked nothing.
RELEASING=$(awk -F'"' '/^version = /{print $2; exit}' "$REPO/Cargo.toml")
if TAGGED=$(GIT_TERMINAL_PROMPT=0 timeout 60 \
    git -C "$REPO" ls-remote --tags --refs origin 'refs/tags/v*' 2>/dev/null); then
  TAGGED=$(awk '{sub(/^refs\/tags\/v/, "", $2); print $2}' <<<"$TAGGED")
else
  TAGGED=
  UNREACHABLE=1
  printf '  \033[33mnote\033[0m  %s\n' \
    "origin was not reachable for the tag list — asking for every fixture but $RELEASING's"
fi

# asked_for <version> — is that version out, and is the repo past it?
asked_for() {
  [ "$1" != "$RELEASING" ] || return 1
  [ -z "${UNREACHABLE:-}" ] || return 0
  grep -qxF -- "$1" <<<"$TAGGED"
}

while read -r version; do
  [ -n "$version" ] || continue
  below_floor "$version" && continue
  if ! asked_for "$version" && [ ! -d "$FIXTURES/$version/.spoolway" ]; then
    if [ "$version" = "$RELEASING" ]; then
      why="Cargo.toml still names $version"
    else
      why="origin carries no v$version tag"
    fi
    printf '  \033[33mnote\033[0m  %s\n' \
      "scripts/e2e/fixtures/$version/ is not asked for while $why — scaffold it from the v$version tag once that tag is out; the first bump past it makes this a check"
    continue
  fi
  works "scripts/e2e/fixtures/$version/ was scaffolded for the $version release" \
    test -d "$FIXTURES/$version/.spoolway"
done < <(grep -oE '^## [0-9]+\.[0-9]+\.[0-9]+$' "$REPO/CHANGELOG.md" | awk '{print $2}')

# byte_range <file> <bytes>
#
# The first `bytes` bytes of `file`, raw. Used for the prose *before* the
# generated block.
byte_range() {
  head -c "$2" "$1"
}

# offset_of <file> <marker-line>
#
# The 0-based byte offset the given whole comment line starts at, or empty if
# it is not there. `-x` matches only a whole line, so a marker string that
# happened to appear embedded in some other, longer line would not be found
# here in its place.
offset_of() {
  grep -abxF -- "$2" "$1" | head -1 | cut -d: -f1
}

# tail_from_marker <file> <marker-line>
#
# Everything in `file` from the byte immediately after `marker-line`'s own
# trailing newline to EOF, raw. Used for the prose *after* the generated
# block: the marker text itself never changes, so both files' copies of this
# range start at the same logical point even though the block between the two
# markers is a different length in each.
tail_from_marker() {
  local off
  off=$(offset_of "$1" "$2") || return 1
  tail -c +"$((off + ${#2} + 2))" "$1"
}

# Both raw byte ranges rather than anything reconstructed line by line: a
# `diff` or `awk` pass over matched lines would print its own trailing
# newline regardless of what the file actually ended on, which is exactly the
# kind of difference — a generated file rewritten one byte short — this
# suite exists to catch. `cmp` on the untouched bytes cannot mask that.
BEGIN_MARKER="# >>> spoolway >>>"
END_MARKER="# <<< spoolway <<<"

# byte_for_byte_outside_block <what> <before> <after>
byte_for_byte_outside_block() {
  local what=$1 before=$2 after=$3
  local before_head after_head
  before_head=$(offset_of "$before" "$BEGIN_MARKER")
  after_head=$(offset_of "$after" "$BEGIN_MARKER")
  works "$what — the prose above the key block" \
    cmp <(byte_range "$before" "$before_head") <(byte_range "$after" "$after_head")
  works "$what — the prose below the key block" \
    cmp <(tail_from_marker "$before" "$END_MARKER") <(tail_from_marker "$after" "$END_MARKER")
}

# snapshot <out>
#
# One `<sha256>  <path>` line per file in the working directory, `.git`
# excluded, sorted by path. Run from the project root.
snapshot() {
  find . -name .git -prune -o -type f -print | LC_ALL=C sort | xargs sha256sum >"$1"
}

# changed_on_disk <before> <after>
#
# The paths whose line differs between two snapshots — changed, added or
# removed — one `./path` per line, sorted.
changed_on_disk() {
  diff "$1" "$2" | awk '/^[<>] /{print $3}' | LC_ALL=C sort -u
}

# stage <version>
#
# A fresh repo with that version's own fixture laid over it, registered
# under a scratch $HOME so `spoolway sync` — which refuses an
# unregistered project — has something to run against. `spoolway init`
# writes only what the fixture does not already have (see its own `place`),
# so this claims the project without touching a byte the fixture carries.
#
# A version-check cache is seeded first, stamped as current and freshly
# checked: unseeded, `release::newer()` finds no cache, decides it is stale,
# and spawns a detached child that shells out to `npm view` — which nothing
# here should ever do, and would run past this suite's own lifetime besides.
# Neither `init` nor `sync` reads the cache today; only the board's header
# does. The seed stays as a guard, so a command that starts reading it again
# cannot reach npm from this suite.
#
# `release::cache_path()` reads `$XDG_STATE_HOME/spoolway/latest.json` in
# preference to `$HOME/.local/state/...` — and an inherited `XDG_STATE_HOME`
# from the machine running this suite would then point the binary at a real,
# unseeded cache outside this fixture's scratch $HOME entirely, npm call and
# all. So `XDG_STATE_HOME` is pinned here to a directory under the same
# scratch $HOME `new_repo` just set, and the cache is written to the exact
# path that pin makes `cache_path()` resolve to.
stage() {
  local version=$1
  local dir="$WORK/$version/proj"
  new_repo "$dir"
  export XDG_STATE_HOME="$HOME/.local/state"
  local cache="$XDG_STATE_HOME/spoolway/latest.json"
  mkdir -p "$(dirname "$cache")"
  printf '{"version":"%s","checked":%s}\n' "$("$SPOOLWAY" --version | awk '{print $2}')" \
    "$(date +%s)" >"$cache"
  cp -a "$FIXTURES/$version/.spoolway" "$dir/.spoolway"
  must "the fixture committed" git -C "$dir" add -A
  must "the fixture committed" git -C "$dir" commit -qm "fixture $version"
  # Captured rather than let straight through: acceptance criterion 3 — a
  # second `init` over a project that already has everything reports `kept`
  # for every file it considered and writes nothing, and this is the one
  # place in the suite that runs `init` a second time over a tree it did
  # not just scaffold itself, so it is the one place that can prove `place`
  # reaches a *real* past release's own files rather than only ones this
  # suite's own fixtures were built by today's binary.
  if "$SPOOLWAY" init --yes >"$WORK/$version/init.out" 2>&1; then
    :
  else
    printf '  \033[31mSETUP\033[0m the project claims its state directory\n' >&2
    sed 's/^/        /' "$WORK/$version/init.out" >&2
    annotate "setup failed: the project claims its state directory"
    exit 2
  fi
}

# assert_init_reused_everything <version>
#
# Review finding 1: `stage`'s own `spoolway init` runs a second time over a
# tree that release's own `init` already scaffolded in full, so every file
# it considers is already there — this asserts the transcript `stage`
# captured reads `kept` for it rather than `wrote`. A fixture carries only
# its `.spoolway/`, never the skills a release's `init` installed beside it,
# so this run installs them for the first time — and since the
# `home-mode-messages` task, a run that wrote skills closes on the install
# report alone, never also on `nothing to install.` beside it. Every
# fixture under `scripts/e2e/fixtures/` ships with `issue_tracking.hook`
# blank, so there is no
# `.spoolway/hooks/` row to expect here either — that
# half of acceptance criterion 3 (a `wrote` row for something a fixture
# actually lacks) is `tests/init_output.rs`'s own job, against a project
# this binary controls the shape of rather than a fixture frozen at a past
# release.
assert_init_reused_everything() {
  local version=$1 out="$WORK/$1/init.out"
  # The one file a fixture lacks is the `create-pr` prompt, which no release
  # before the shipped pipelines ended at that step ever scaffolded. `init`
  # writes it into an older project and nothing else.
  local others
  others=$(grep "^  wrote" "$out" | grep -vF ".spoolway/prompts/create-pr/PROMPT.md" || true)
  has "the $version fixture's second init wrote the create-pr prompt it lacks" \
    "  wrote    .spoolway/prompts/create-pr/PROMPT.md" "$out"
  if [ -z "$others" ]; then ok "and wrote nothing else"
  else bad "and wrote nothing else (also wrote: $others)"; fi
  has "and reported every file it considered kept instead" \
    "  kept     .spoolway/config.toml" "$out"
  has "and installed the skills the fixture never carried" \
    "Skills installed successfully, into .claude/skills." "$out"
  lacks "without also claiming there was nothing to install" \
    "nothing to install." "$out"
}

# assert_dispatch_keys_written <version>
#
# `sync` writes every `[dispatch]` key with its value, a default included, so
# a project that predates a key finds it in the file after the sync instead of
# only in the reference comments. The section is cut out first: a key of the
# same name under another table would otherwise pass for it.
assert_dispatch_keys_written() {
  local version=$1 key section
  section="$WORK/$version/dispatch-section.toml"
  awk '/^\[/{in_dispatch = ($0 == "[dispatch]")} in_dispatch' \
    .spoolway/config.toml >"$section"
  for key in priority lane_child_ceiling visible_lanes hide_commands lane_layout; do
    works "the $version project's [dispatch] holds $key after its sync" \
      grep -q "^$key = " "$section"
  done
}

# assert_unattended_enabled_dropped <version>
#
# Every released config spells `unattended.enabled` out, in the reference
# header and as the first line of `[unattended]`. The key is retired, so the
# sync names it among the retired settings it dropped and leaves neither
# behind. The section is cut out first: `[shared]` has an `enabled` of its
# own, which stays.
assert_unattended_enabled_dropped() {
  local version=$1 section="$WORK/$1/unattended-section.toml"
  # One line holding both: an older fixture also drops other retired keys, and
  # the load note on stderr names `unattended.enabled` too, so two separate
  # matches would pass without the dropped line naming it.
  works "the $version sync reports unattended.enabled among the retired settings it dropped" \
    grep -Eq 'retired setting\(s\) dropped:.*unattended\.enabled' "$WORK/$version/real.out"
  lacks "the $version config's reference header lost the unattended.enabled row" \
    "unattended.enabled" .spoolway/config.toml
  awk '/^\[/{in_unattended = ($0 == "[unattended]")} in_unattended' \
    .spoolway/config.toml >"$section"
  has "the $version project's [unattended] table is still there" \
    "max_output_tokens = " "$section"
  lacks "and holds no enabled line" "enabled" "$section"
}

# ---------------------------------------------------------- 0.6.0: the floor
#
# The oldest release this binary still upgrades from. Its own `spoolway
# init` wrote `dispatch.worktree_root` and `issue_tracking.on_fail` blank —
# neither was retired yet — and its own `config set` put
# `housekeeping.retention_days` at 45, against the shipped default of 30.
# The pipeline file's key block and the config's reference table are 0.6.0's
# own too. Both are older copies this binary lists as known, so `sync` brings
# them forward instead of refusing them as a newer spoolway's or a hand edit.
# The one line of hand-added prose riding below the fence stays unchanged.
stage 0.6.0
assert_init_reused_everything 0.6.0
PIPELINE=".spoolway/pipelines/default.yml"
cp "$PIPELINE" "$WORK/0.6.0/before-default.yml"

# 0.6.0's own `init` wrote `dispatch.herdr_mode = "split"`. The key is retired
# now that every task runs in a herdr workspace of its own, so the file must
# still load, say so once, and lose the key on `sync`.
"$SPOOLWAY" pipeline check >"$WORK/0.6.0/check-before.out" 2>&1 || true
has "the 0.6.0 fixture's retired herdr_mode still loads, with a note naming it" \
  "note: dispatch.herdr_mode in" "$WORK/0.6.0/check-before.out"
has "and the note says every task now runs in a workspace of its own" \
  "a herdr workspace of its own" "$WORK/0.6.0/check-before.out"
HERDR_NOTES=$(grep -c "dispatch.herdr_mode" "$WORK/0.6.0/check-before.out" || true)
if [ "$HERDR_NOTES" = "1" ]; then
  ok "and it says so exactly once"
else
  bad "and it says so exactly once (said it $HERDR_NOTES times)"
fi

# 0.6.0's command step carries `headless: true`, a key this release stopped
# loading. Before the sync the pipelines are refused by name, with both ways out;
# the sync below renames it and says so. The wording is `Pipeline`'s own, which
# `headless_message` in `src/pipeline.rs` keeps in step with this.
has "the 0.6.0 fixture's headless: key is refused by name before the sync" \
  "default.yml: step \`handover\` declares \`headless:\` — the key is now \`hide:\`; run \`spoolway sync\` to rename it, or write \`hide: true\` in place of \`headless: true\` and delete \`headless: false\`." \
  "$WORK/0.6.0/check-before.out"

# The dry run first, then the real run, each against a snapshot of every file in
# the project. Nothing here is mocked: the project is the one 0.6.0 itself
# scaffolded, so this is where the dry run's list is held against the files a
# real run changes, and where a run that writes nothing is shown to have
# written nothing.
snapshot "$WORK/0.6.0/before.sums"
must "spoolway sync --dry-run runs against the 0.6.0 project" \
  bash -c '"$1" sync --dry-run >"$2"' _ "$SPOOLWAY" "$WORK/0.6.0/dry.out"
snapshot "$WORK/0.6.0/after-dry.sums"
works "a dry run changes no file in the 0.6.0 project" \
  cmp "$WORK/0.6.0/before.sums" "$WORK/0.6.0/after-dry.sums"

must "spoolway sync runs against the 0.6.0 project" \
  bash -c '"$1" sync >"$2"' _ "$SPOOLWAY" "$WORK/0.6.0/real.out"
snapshot "$WORK/0.6.0/after.sums"
has "the 0.6.0 sync names dispatch.lane_layout among the settings it added" \
  "dispatch.lane_layout" "$WORK/0.6.0/real.out"
has "and the dry run names it too, under would write" \
  "dispatch.lane_layout" "$WORK/0.6.0/dry.out"

# What the dry run says it would change, what the real run says it did, and
# what actually differs on disk: one list, three times over. Paths under `~`
# are the agent's user folder, outside the project, which the snapshot cannot
# see.
changed_on_disk "$WORK/0.6.0/before.sums" "$WORK/0.6.0/after.sums" >"$WORK/0.6.0/disk.list"
awk '/^would (write|remove) /{print "./" $3}' "$WORK/0.6.0/dry.out" | grep -v '^\./~' \
  | sort -u >"$WORK/0.6.0/dry.list"
awk '/^(wrote|removed) /{print "./" $2}' "$WORK/0.6.0/real.out" | grep -v '^\./~' \
  | sort -u >"$WORK/0.6.0/real.list"
works "the 0.6.0 sync has something to change, so the lists below mean something" \
  test -s "$WORK/0.6.0/dry.list"
works "the dry run listed the files the real run reported, file for file" \
  cmp "$WORK/0.6.0/dry.list" "$WORK/0.6.0/real.list"
works "and the real run changed on disk exactly the files it reported" \
  cmp "$WORK/0.6.0/real.list" "$WORK/0.6.0/disk.list"

lacks "sync refused no file of the 0.6.0 project as a copy it does not know" \
  "refused " "$WORK/0.6.0/real.out"

# Both of 0.6.0's pipelines end in `spoolway stack`, so sync names the step to
# change, and the note adds no file to the lists compared above. Only the real
# run can: the note is read from the loaded pipelines, and 0.6.0's `headless:`
# keeps them from loading until the sync has renamed it. A dry run writes
# nothing, so it reports the rename instead, and says nothing about the stack.
has "the 0.6.0 dry run reports the headless: rename it would make" \
  "(migrated: default: \`headless:\` renamed to \`hide:\` on step handover)" \
  "$WORK/0.6.0/dry.out"
has "and the real run names the deprecated spoolway stack" \
  "\`spoolway stack\` is deprecated" "$WORK/0.6.0/real.out"
has "naming the step that still runs it, pipeline first" \
  "still run by: bugfix · handover, default · handover." "$WORK/0.6.0/real.out"
lacks "sync dropped the retired herdr_mode key, and its header row with it" \
  "herdr_mode" .spoolway/config.toml
lacks "sync dropped the retired backend line the 0.6.0 fixture carried" \
  "backend = " .spoolway/config.toml
lacks "and its row in the reference header" \
  "dispatch.backend" .spoolway/config.toml

has "the housekeeping value the 0.6.0 fixture set survives the sync" \
  "retention_days = 45" .spoolway/config.toml
assert_dispatch_keys_written 0.6.0
assert_unattended_enabled_dropped 0.6.0

# The fixture's project has a `claude` profile and no `[models]` row, so the
# sync writes the cache-lifetime example as a comment. A row holding a blank
# `prompt_cache_ttl` is refused by every release before this one, so none may
# be written.
has "sync wrote the claude-* cache-lifetime example as a comment" \
  '# [models."claude-*"]' .spoolway/config.toml
works "and wrote no claude-* row of its own" \
  bash -c '! grep -q "^\[models\.\"claude-\*\"\]" .spoolway/config.toml'
lacks "and wrote no blank prompt_cache_ttl" \
  'prompt_cache_ttl = ""' .spoolway/config.toml

# Every release through 0.6.0 had `init` write `key_in_names = false`, its
# default then. The default is `true` now, but a project that spelled `false`
# keeps it until its owner flips it: `sync` refreshes the reference header
# and leaves the value itself alone.
has "the 0.6.0 fixture's own key_in_names = false survives the default flip" \
  "key_in_names = false" .spoolway/config.toml
lacks "and sync did not flip it on behind the project's back" \
  "key_in_names = true" .spoolway/config.toml
# 0.6.0's own `init` seeded `templates/tracking/epic.md` and `ticket.md`, and
# this fixture's copies hold that release's own text. Nothing reads either
# file now — the `open` hook builds the issue body itself — so `sync` deletes
# both whatever they hold, and this is the one place a pair a real past
# release wrote, rather than one a unit test made up, is put to that.
works "sync removed the 0.6.0 fixture's tracking epic template" \
  test ! -e .spoolway/templates/tracking/epic.md
works "and its tracking ticket template, text and all" \
  test ! -e .spoolway/templates/tracking/ticket.md

# The rename of `headless:` to `hide:` is the one change outside the block, so
# the expected file is the old one with that key renamed and nothing else.
sed 's/^    headless:/    hide:/' "$WORK/0.6.0/before-default.yml" \
  >"$WORK/0.6.0/expected-default.yml"
byte_for_byte_outside_block \
  "the prose around the key block came back byte for byte, bar the renamed headless: key" \
  "$WORK/0.6.0/expected-default.yml" "$PIPELINE"
has "the 0.6.0 sync says it renamed headless: to hide:, naming the step" \
  "(migrated: default: \`headless:\` renamed to \`hide:\` on step handover)" \
  "$WORK/0.6.0/real.out"
lacks "and the renamed 0.6.0 pipeline no longer carries headless:" \
  "    headless:" "$PIPELINE"

# The project loads clean, with nothing left for `pipeline check` to refuse —
# the fixture configures no agents, so the one thing left to say is the same
# missing-model complaint every other fixture in this suite draws, proof the
# pipelines loaded far enough for the per-step checks to run at all.
says "the 0.6.0 project's pipelines load clean after the sync" \
  "names no model" \
  "$SPOOLWAY" pipeline check

# A project whose own pipeline still ends a step with `end: true` — a shape this
# release stopped loading — is named by `sync`, by file and step, with the line
# that replaces it. `sync` never edits a step, so the file is left as written
# and removed here, before the queue below needs every pipeline to load.
printf 'steps:\n  - id: a\n    run: "true"\n    on_pass: halt\n  - id: halt\n    end: true\n' \
  > .spoolway/pipelines/retired.yml
says "sync names a pipeline file that still uses end:" \
  "retired.yml" \
  "$SPOOLWAY" sync
says "and the step in it, with on_pass: done as the replacement" \
  "step \`halt\` sets end: true, which is gone — use on_pass: done" \
  "$SPOOLWAY" sync
must "the retired pipeline is removed again" rm .spoolway/pipelines/retired.yml

# A write that cannot be made stops the sync before the first one. The tracking
# templates sit in a directory nothing can be removed from, and `config.toml`
# is behind, so a sync that wrote as it went would rewrite the config and
# then fail on the template. Skipped as root, which can remove from a
# read-only directory and so has no failure to provoke.
if [ "$(id -u)" -eq 0 ]; then
  printf '  \033[33mnote\033[0m  %s\n' \
    "running as root, which ignores directory permissions — the unwritable-file case is skipped"
else
  TRACKING=".spoolway/templates/tracking"
  mkdir -p "$TRACKING"
  : >"$TRACKING/epic.md"
  # Back to the config 0.6.0 itself scaffolded: an older copy of the table,
  # which `sync` brings forward, so this file is behind. (Deleting a line of
  # the table instead would make it a table no release shipped, which `sync`
  # refuses and so never writes.)
  cp "$FIXTURES/0.6.0/.spoolway/config.toml" .spoolway/config.toml
  chmod 555 "$TRACKING"
  snapshot "$WORK/0.6.0/before-locked.sums"
  refuses "sync refuses when a file it must remove cannot be removed" \
    "cannot remove $TRACKING/epic.md" \
    "$SPOOLWAY" sync
  says "and says nothing was written" \
    "nothing was written" \
    "$SPOOLWAY" sync
  snapshot "$WORK/0.6.0/after-locked.sums"
  works "and wrote nothing, config.toml included" \
    cmp "$WORK/0.6.0/before-locked.sums" "$WORK/0.6.0/after-locked.sums"
  chmod 755 "$TRACKING"
  must "the unwritable template is cleared again" rm -r "$TRACKING"
  must "and the config is brought forward again" "$SPOOLWAY" sync
fi

# And the queue itself still runs: a task queues against the upgraded
# project's own `default` pipeline, and the queue screen finds it there —
# the one piece of this suite that is not about `sync` or `config.toml` at
# all, but about the upgraded project actually being able to do its job
# afterward. A plan branch first, the same as every other suite's
# `configure_project` ends on, now that the sync and `pipeline check`
# assertions above — which do not care which branch they run on — are done
# with `main`.
must "a plan branch for the queued task" git checkout -q -b plan/upgrade
BODY="$WORK/0.6.0/body.md"
task_body "$BODY"
task_doc "$WORK/0.6.0/queued.md" upgrade-queued "$BODY" "group: upgrade"
must "a task queues against the upgraded project" \
  "$SPOOLWAY" queue add --from "$WORK/0.6.0/queued.md"
says "and the queue screen finds it there" \
  "upgrade-queued" \
  "$SPOOLWAY" queue list

# --------------------------------------------- every fixture comes forward
#
# `sync` refuses a file that is no copy any release shipped, so a fixture is
# the way to learn that the list of known copies has a gap: each one carries
# only its `.spoolway/`, which makes its pipeline key block and config
# reference table the older copies of that release, and `init` writes its
# skills fresh. None of them may come back refused, and a second sync has
# nothing left to do. 0.6.0 is checked above, beside the rest of what its
# sync did.
for fixture_dir in "$FIXTURES"/*/; do
  version=$(basename "$fixture_dir")
  [ "$version" = "0.6.0" ] && continue
  [ -d "$fixture_dir/.spoolway" ] || continue
  stage "$version"
  # 0.10.0 recorded the spoolway version in a tracked file of the setup folder.
  # Nothing reads it now, so the `init` that `stage` ran over the fixture
  # deleted it, said so, and left none behind.
  if [ -f "$fixture_dir/.spoolway/spoolway-version" ]; then
    has "the $version fixture's second init reported its version file removed" \
      "  removed  .spoolway/spoolway-version" "$WORK/$version/init.out"
    if [ -e "$WORK/$version/proj/.spoolway/spoolway-version" ]; then
      bad "and left no version file behind in the $version project"
    else
      ok "and left no version file behind in the $version project"
    fi
  fi
  must "spoolway sync runs against the $version project" \
    bash -c '"$1" sync >"$2" 2>&1' _ "$SPOOLWAY" "$WORK/$version/real.out"
  lacks "sync refused no file of the $version project as a copy it does not know" \
    "refused " "$WORK/$version/real.out"
  # A fixture from 0.13.0 on already holds every `[dispatch]` key, so its sync
  # adds none and names none.
  if grep -q '^lane_layout = ' "$fixture_dir/.spoolway/config.toml"; then
    lacks "the $version sync adds no dispatch.lane_layout, which it already holds" \
      "dispatch.lane_layout" "$WORK/$version/real.out"
  else
    has "the $version sync names dispatch.lane_layout among the settings it added" \
      "dispatch.lane_layout" "$WORK/$version/real.out"
  fi
  assert_dispatch_keys_written "$version"
  assert_unattended_enabled_dropped "$version"
  # Every fixture's shipped command step carried `headless: true`, so the sync
  # renames it, once per file it was in, and the project's pipelines load.
  if grep -rq '^    headless:' "$fixture_dir/.spoolway/pipelines"; then
    has "the $version sync renames headless: to hide:" \
      "\`headless:\` renamed to \`hide:\` on step" "$WORK/$version/real.out"
    for renamed in .spoolway/pipelines/*.yml; do
      lacks "and $renamed of the $version project carries no headless: step afterwards" \
        "    headless:" "$renamed"
    done
  fi
  silent_about "and the $version project's pipelines are not refused for headless:" \
    "declares \`headless:\`" "$SPOOLWAY" pipeline check
  # Only a pipeline that still runs `spoolway stack` earns the warning.
  if grep -rq 'spoolway stack' "$fixture_dir/.spoolway/pipelines"; then
    has "sync names the deprecated spoolway stack in the $version project" \
      "\`spoolway stack\` is deprecated" "$WORK/$version/real.out"
  else
    lacks "sync names no deprecated spoolway stack in the $version project, whose pipelines never run it" \
      "\`spoolway stack\` is deprecated" "$WORK/$version/real.out"
  fi
  says "and a second sync of the $version project has nothing left to do" \
    "Nothing updating." \
    "$SPOOLWAY" sync
done

finish
