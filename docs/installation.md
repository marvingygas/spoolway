---
domain: installation
covers: ["src/install.rs", "src/known_copies.rs", "assets/known-copies.txt", "tests/fixtures/known-copies/**", "src/update.rs", "src/sync.rs", "src/release.rs", "src/release_notes.rs", "CHANGELOG.md", "src/assets.rs", "src/ask.rs", "src/gitignore.rs", "npm/**", "scripts/build-npm.mjs", "herdr-plugin.toml", "scripts/fetch-or-build.sh", "scripts/install.sh", "src/memory.rs"]
---

# Installation and setup

How to install spoolway, set up a project, check that it runs, and keep it up to date.

## Installing

```
npm install -g spoolway
```

The npm package is a small wrapper around a prebuilt binary. Nothing is compiled and no Node
program runs underneath.

| Platform | Package | Status |
|---|---|---|
| Linux x64 | `@spoolway/linux-x64` | Supported |
| Linux x64 (musl) | `@spoolway/linux-x64-musl` | Supported |
| Linux arm64 | `@spoolway/linux-arm64` | Supported |
| Linux arm64 (musl) | `@spoolway/linux-arm64-musl` | Supported |
| macOS Apple Silicon | `@spoolway/darwin-arm64` | Supported |
| macOS Intel | `@spoolway/darwin-x64` | Supported |

From source, in a clone of this repository:

```
cargo install --path .
```

As a herdr plugin:

```
herdr plugin install marvingygas/spoolway
```

`herdr-plugin.toml` at the repository root declares spoolway's id, version, minimum herdr
version, description, platforms, one `[[build]]` step and three panes and actions, one pair per
command: `init`, `dispatch` and `doctor`. The `[[build]]` step runs
`scripts/fetch-or-build.sh`, which finds the entry in [`npm/targets.json`](../npm/targets.json)
for the host's operating system and CPU, downloads the release file that entry names and the
release's `SHA256SUMS`, verifies the checksum, and installs the file as `./bin/spoolway` inside
the plugin's own directory. `herdr plugin uninstall` deletes that directory, so nothing the script
writes lands anywhere else, such as `~/.local/bin` or `~/.cargo/bin`. If the host's platform has
no release file, no release matches the manifest's version, or the checksum fails to verify,
the script falls back to `cargo build --release` and copies the result into place instead of
failing the install.

See [The herdr plugin](herdr-plugin.md) for the manifest's panes and actions, what
`spoolway herdr bind`/`unbind` write, and the rehearsal run before the repository is listed
in herdr's marketplace.

`herdr-plugin.toml`'s `version` is kept equal to `Cargo.toml`'s by hand; CI fails the build when
the two disagree. See [Testing](testing.md).

## Homebrew

On macOS or Linux (x64, arm64), install from the project's tap:

```
brew install marvingygas/tap/spoolway
```

The first install adds the tap `marvingygas/tap`. Every release updates its formula, and
`spoolway update` upgrades the copy through `brew upgrade`. See
[Keeping spoolway current](#keeping-spoolway-current). Homebrew does not run on musl
Linux, so a musl system installs through npm or the standalone download instead.

## Standalone download

One file, nothing else to install. It never updates itself: run the install line again to get the
latest release.

```
curl -fsSL https://github.com/marvingygas/spoolway/releases/latest/download/install.sh | sh
```

It downloads the file for your platform from the same release as the script and checks it against
`SHA256SUMS`. It then writes `~/.local/bin/spoolway`. Set `SPOOLWAY_INSTALL_DIR` to put it somewhere
else. When the directory is not on your `PATH`, the script prints the line to add to your shell
profile. It does not edit the profile.

When it replaces an older copy, it prints `Run spoolway sync in each project to apply the update.`

The script refuses and exits 1, leaving the install directory unchanged, when the checksum does not
match, when the platform has no release file, or when a directory already sits at the target path.
It needs `sh`, `uname`, `curl` or `wget`, and `sha256sum` or `shasum`.

By hand: download your platform's file from the latest release, then make it executable.

| Platform | File |
|---|---|
| Linux x64 (any) | `spoolway-linux-x64` |
| Linux arm64 (any) | `spoolway-linux-arm64` |
| macOS Apple Silicon | `spoolway-macos-arm64` |
| macOS Intel | `spoolway-macos-x64` |

```
chmod +x spoolway-linux-x64
```

On macOS, a file downloaded in a browser is blocked with "the developer cannot be verified". Clear
the block once:

```
xattr -d com.apple.quarantine spoolway-macos-arm64
```

Windows has no build. Run spoolway inside WSL with the Linux file.

## What spoolway needs

| Requirement | What it means |
|---|---|
| A multiplexer | `herdr`. |
| Agent binaries | `claude`, `codex` or `pi`, whichever your pipeline steps name. |
| `git` | Always. Plus `gh` if your pipeline opens pull requests. |

Nothing is checked at install time. `spoolway doctor` checks all of it against your configured
pipeline.

## Scaffolding a project

Run this inside a git repository:

```
spoolway init
```

It opens by printing the project directory it resolved — check the path is the one you meant,
especially when `init` was reached from a keybinding rather than typed where you were standing.
At a terminal it then goes straight to its first open question. Press Ctrl-C there to stop a
wrong run: nothing is written until every question is answered. That includes the id in `.git`
and the home under `~/.spoolway/`. A run whose flags answer every
question writes right after printing the path. Without a terminal, `init` writes
nothing and exits 0 unless you pass `--yes`, so a script or CI runner passes `--yes`.

At a terminal, it asks these questions. Each one has a flag, and a given flag skips its
question. Without a terminal, the defaults apply: a tracked `.spoolway/` in the checkout,
`claude`, the example setup, and no tracker.

| Question | Flag | Default |
|---|---|---|
| Where should this project's setup live? | `--setup repo\|home` | `repo`. At a terminal, `workspace only` is highlighted on a checkout with a tracked `.spoolway/` that no workspace lists |
| The workspace menu (home mode, when a workspace already exists) | `--workspace <name>\|new` | starts a new workspace |
| The coding agent you plan in | `--provider claude\|codex\|pi` | `claude` |
| Install the example setup? (skipped when joining or moving into an existing workspace) | `--examples`/`--no-examples` | yes |
| The issue tracker (skipped when joining or moving into an existing workspace) | `--tracker github\|jira\|none` | `none` |
| The tracker's project | `--project-key <KEY>` | none |

At a terminal the setup question always offers three entries, each with a note saying when to
use it. `repo` is highlighted on a fresh checkout. `workspace only` is highlighted on a checkout
with a tracked `.spoolway/` that no workspace lists, such as a teammate's clone.

```
Where should this project's setup live?:
> repo            add config to this directory, use when working with the team
  home            add config to a local workspace, use when running spoolway without changing the repo
  workspace only  only the workspace, use when .spoolway/ is already in the repo
```

On a teammate's clone, the picks mean this:

| Pick | What happens |
|---|---|
| `workspace only` | Gives the checkout its local workspace and changes nothing in the checkout. |
| `repo` | Repeats the repo-mode setup. |
| `home` | Is refused with nothing written, because `init` does not move a repo-mode project into a home workspace. |

`workspace only` is a menu entry only: `--setup` still takes `repo` or `home`. The pick stamps
`.git/spoolway-id` and writes the local workspace under `~/.spoolway/`. It writes no config,
installs no skills and asks nothing more. It prints the stamp, the workspace folder and
`Workspace initialized successfully.`

`--provider`, `--examples`, `--no-examples`, `--tracker`, `--project-key` and `--force` have
nothing to apply after that pick. Given any of them, `init` stops right after the pick, writes
nothing and names each one given. Run it again without them, or pick `repo` or `home`.

With no terminal, or with `--setup repo`, the question is not asked and `init` repeats the
repo-mode setup.

The tracker's project is a free-text question. It prints the question, then a line that asks you to
type the answer. An empty answer keeps the project's existing key, or leaves it blank on a new project.

```
Which project does it file into?
  > Please enter owner/repo for github, project key for jira:
```

`--provider` becomes the project's one agent profile. Every pipeline step runs on it. Model
and effort are left blank on every step, and so is `unattended.blocked_model`. Fill them in before
dispatching. With `claude`,
`config.toml` also gets a commented `[models."claude-*"]` example with `prompt_cache_ttl = "1h"`.
With `codex`, it gets the same comment for `[models."gpt-*"]`. With `pi`, it gets no example.

An established project keeps its own provider: a repeat `init` run with `--provider` left off
takes the project's already-chosen provider rather than falling back to `claude`, whether run
without a terminal or answered at the menu, whose own default is pre-selected to it. Naming
a different `--provider` on an established project adds that provider's skills. The project's
own profile and pipelines stay as they are. `spoolway init --force` rewrites the files and keeps
the project's provider, tracker and project key, unless you pass `--provider` or `--tracker`.

Answering yes to the example setup writes the shipped pipelines, prompts and task templates.
Answering no writes `config.toml` and empty `pipelines/`, `prompts/`
and `templates/` folders instead, for the `spoolway-config` skill to fill. An established
project is not asked again: it keeps whatever its own files already show, and a repeat run
restores any of its example files that went missing. An example pipeline whose name a private
pipeline already uses is skipped instead: `init` prints a line naming the private file, and
renaming that private pipeline lets the example come back on the next run.

A project set up without the examples still needs the prompt its `blocked` step runs. A repeat
`init` writes that one prompt, `unblocker` by default, when no prompt of that name exists yet. It
prints `wrote .spoolway/prompts/unblocker/PROMPT.md`. It writes no pipeline, no other prompt and
no template. `spoolway init --setup repo` is the command `spoolway doctor` names for a missing
`unblocker` prompt. `--examples` installs the full example setup.

```mermaid
flowchart LR
  I[spoolway init] --> C[.spoolway/config.toml]
  I --> P[.spoolway/pipelines/*.yml]
  I --> R[.spoolway/prompts/&lt;name&gt;/PROMPT.md]
  I --> T[.spoolway/templates/]
  I --> H[.spoolway/hooks/]
  I --> S[provider skills directory]
  I --> N[~/.spoolway/&lt;project&gt;/project.toml]
```

| Path | What it is |
|---|---|
| `.spoolway/config.toml` | Every setting, with defaults and comments. |
| `.spoolway/pipelines/` | The two sample pipelines, with the example setup. Edit or replace them. |
| `.spoolway/prompts/<name>/PROMPT.md` | The six sample prompts, with the example setup. Updates never touch them. |
| `.spoolway/prompts/archivist/assets/` | The document skeletons the archivist fills, with the example setup. |
| `.spoolway/templates/tasks/` | One task skeleton per shipped pipeline, with the example setup. |
| `.spoolway/hooks/` | `github.sh` and `jira.sh`, written only when a tracker is chosen. See [`[issue_tracking]`](configuration.md#issue_tracking--a-hook-fired-on-task-events). |
| `~/.spoolway/<label>-<id>/project.toml` | Records the id and the checkout this home belongs to. |
| The provider's skills directory | The four pipeline skills. See [The pipeline skills](#the-pipeline-skills). |

Existing files are kept. `--force` overwrites them. A skill file is the exception. `init` and
`install` keep a skill file equal to the shipped copy and rewrite one that matches an older
shipped copy, `--force` or not. A skill file that matches no shipped copy is refused. See
[Files spoolway refuses](#files-spoolway-refuses).

Running `init` again in a set-up project installs skills, restores any example file that went
missing, and otherwise changes nothing. To change settings later, use `spoolway config set`.

Everything spoolway writes while it runs lives outside the checkout, at
`~/.spoolway/<label>-<id>/`: the queue, the archive, plans, lane records and the usage ledger.
The `<id>` is a short id stamped into the project's `.git` directory, which every branch and
worktree of one clone shares. The `<label>` is a cleaned-up form of the checkout's name.

The home records that id and this checkout's path in the `project.toml` listed above. Every
command checks the two against each other. A checkout nothing has recorded stamps itself and
writes the record on its first command, so a fresh clone works without running `init`. Where the
two disagree, the command refuses and names both files by absolute path.

Delete the directory to forget every task, plan and lane. The next command refuses, because the
checkout still carries a stamp no home holds. Delete `.git/spoolway-id` too and run `spoolway
init` again to mint a fresh id and a fresh home. See [Runtime
state](configuration.md#runtime-state).

Run in a linked worktree while the main checkout has no `.spoolway/`, `init` writes the setup
into that worktree and records the worktree as the project's source folder. Commit the setup on
the worktree's branch. See [`init`](cli-reference.md#spoolway-init) and
[The source folder](configuration.md#the-source-folder).

`init` does not write to `.gitignore`. `spoolway sync` removes the marked block an older
version wrote there, outside home mode. A home-mode checkout keeps its `.gitignore`
untouched, matching home mode's own promise to write nothing into the checkout.

### Home mode

`--setup home` puts the setup in a workspace under `~/.spoolway/` instead of the checkout, and
`init` writes nothing into the checkout or its `.git`. With no workspace yet, or with
`--workspace new`, it creates `~/.spoolway/<label>-<id>/`: a `dispatchers/<name>/` for this
clone, a `project.toml` listing it, and a `config/` scaffolded the same way the table above
scaffolds a repo-mode checkout's `.spoolway/`. `<label>` and `<id>` take the same shape a
repo-mode home's own folder does.

With workspaces already there, `init` asks the workspace menu instead: "Select the spoolway
workspace for this checkout. Pick an existing workspace or create a new one." A checkout no
workspace lists yet sees the workspaces it may join, those of this repository marked `same
repository` and listed first, and `Create a new workspace` last as the default, so pressing Enter without
reading the menu starts a fresh workspace. A checkout a workspace already lists sees that
workspace first, marked `current` and still the default, then every other workspace of this
repository, then `Create a new workspace`.

Joining a workspace, or moving into one that already exists, keeps its `config/` exactly as it
is, skips the example and tracker questions, and adds this clone to its `project.toml` with a
dispatcher folder of its own — the clone's directory name, with `-2` added when that name is
taken. The run ends with one line naming where the checkout went: `Joined workspace <name>.`,
`Moved to workspace <name>.`, or `Joined workspace <name>, taking over the entry for <old path>`
and a note that its queue, archive and worktrees carry on here. The workspace's setup is already
settled. Moving into a new
workspace scaffolds its `config/` from scratch instead, asking the usual questions, with the
same closing line added to say where the checkout went.

With nobody to ask and no `--workspace`, an unlisted checkout starts a new workspace, the same
default the menu above takes. When a workspace already holds a clone of this repository, `init`
prints a note naming it and the `--workspace` that joins it instead, then still starts the new
workspace. A listed checkout with nobody to ask stays where it is.

Skills install into the coding agent's user folder instead of the project's own, since a
project skill folder sits inside a checkout that home mode promises to leave untouched. See [The
pipeline skills](#the-pipeline-skills).

Moving a project between the two modes is refused in these cases:

- `--setup repo` on a checkout a workspace already lists.
- `--setup home` or `--workspace` on a checkout with a tracked `.spoolway/`.
- `--setup home` on a repository where a branch tracks a `.spoolway/` of its own. `init` finds
  the default branch from `origin/HEAD`, then `init.defaultBranch`, then `main` or `master`. When
  none of these names a branch, any local branch that tracks `.spoolway/` is refused.
- `--setup home` on a checkout whose repo-mode home still holds queued tasks. The refusal names
  the tasks.

Each refusal names the steps to take instead. See [Home mode](concepts.md#home-mode).

Joining a workspace, or moving into one, whose `config/` has gone missing is refused too, naming
the missing path.

Picking another workspace in the menu, or passing `--workspace <other>`, moves a listed checkout
there, carrying its queue, archive and worktrees along. The move is refused, with nothing
written, while any of its tasks holds a worktree, naming each one, and for a workspace of another
repository, with no flag to force it. Joining a workspace of another repository is refused the
same way. A workspace the move leaves with no checkout listed is kept, and the move prints its
folder and says to remove it by hand.

```
$ spoolway init --setup home --workspace new --provider claude --examples --tracker none --yes
...
  wrote  ~/.spoolway/api-k7f2q9/config/config.toml
  wrote  ~/.spoolway/api-k7f2q9/config/pipelines/default.yml
  ...
  bound  /home/you/work/api  ->  ~/.spoolway/api-k7f2q9/dispatchers/api/
Skills installed successfully, into ~/.claude/skills.
Project initialized successfully.
```

A second clone joining that workspace keeps its `config/` and ends with the workspace it joined:

```
$ spoolway init --setup home --workspace api-k7f2q9 --provider claude --yes
...
Skills already installed, in ~/.claude/skills.
Joined workspace api-k7f2q9.
```

Picking another workspace moves a checkout already listed in one, and says where it went:

```
$ spoolway init --workspace other-h4m1xs --provider claude --yes
...
Skills already installed, in ~/.claude/skills.
Moved to workspace other-h4m1xs.
Workspace api-k7f2q9 lists no checkout now. Its folder is kept:
  ~/.spoolway/api-k7f2q9
Remove it yourself once nothing in it is needed.
```

### The pipeline skills

`init` installs the skills. Run this to add another provider or to take newer skills:

```
spoolway install codex
```

| Skill | What it does |
|---|---|
| `spoolway-plan` | Turns one goal into a plan page. After you approve it, it cuts the tasks into the pending directory. |
| `spoolway-tasks` | Cuts an agreed shape into tasks: pipeline, size, ids, globs, dependency order. |
| `spoolway-config` | Changes pipelines, prompts, `config.toml`, templates, hooks, jobs and routines, as an override or as an edit. Also sets a repo up, joins a workspace, tries a pipeline privately, proposes a shared skill, and repairs a project that is broken, refused or behind. |
| `spoolway-calibrate` | Compares archived tasks, step-level evaluation results and spend data against the prompts, pipelines, scripts and code that produced them. Reports every finding in tables, one per kind of fix, each row with its evidence, risk and reward, then applies the rows you pick. |

Each skill is one directory holding a `SKILL.md`. All three providers read that layout.

| Provider | Skills go in |
|---|---|
| `claude` | `.claude/skills/` |
| `codex` | `.agents/skills/` |
| `pi` | `.pi/skills/`. pi loads them once the project is trusted, so answer its trust prompt or start it with `--approve`. |

`install` writes the skill folders of the checkout it runs in. Run inside a linked worktree, it
writes that worktree's folders and leaves the main checkout's files as they were.

Start a fresh agent session after installing so it picks the skills up.

`spoolway install <provider> --user` installs into the agent's user folder instead, which it
loads in every project. It needs no project and writes nothing into any checkout. A home-mode
project's plain `init` and `install` both use the user folder too, since a project skill
folder sits inside a checkout that home mode promises to leave untouched.

| Provider | User folder |
|---|---|
| `claude` | `~/.claude/skills/` |
| `codex` | `~/.agents/skills/` |
| `pi` | `~/.pi/agent/skills/`. pi also reads `~/.agents/skills/`, so installing both codex and pi at user level shows pi each skill twice. |

pi's trust note is not printed for a user-level install, since a user folder loads without
being asked. `spoolway sync` keeps current any user folder holding one of the four shipped
skills: `spoolway-plan`, `spoolway-tasks`, `spoolway-config`, `spoolway-calibrate`. Those
names belong to spoolway, so a hand-made folder sharing one of them is checked like any other
skill file. A file in it that matches no shipped copy is refused.
`sync` never removes a retired skill name from a user folder.

### Checking the setup

```
spoolway doctor
```

`doctor` checks that the configured pipeline would run on this machine:

- the config parses and the pipelines validate against it
- the task dependency graph has no cycle
- you are on a real branch, not a detached HEAD
- each base branch the queue names can be pushed
- each agent binary is on `PATH`, has a model set, and accepts the configured permission mode
- every prompt a step names exists and passes its checks
- each pipeline's `task_template:` names a file that exists
- the configured issue-tracking hook has Unix line endings and an executable bit
- herdr is available to start lanes

When a step runs the deprecated stack command, `doctor` prints one `note` line. It says
the command is deprecated and names each `pipeline · step` that runs it. It also says to run
`spoolway init --setup repo` to add the `create-pr` prompt and replace each such step with an
agent step on it. On a checkout a workspace lists, it says `spoolway init`. It prints nothing
when no step does. The shipped pipelines run no such step.

Problems set a non-zero exit code. Notes do not. The `spoolway-config` skill's repair section
reads both.

`doctor` still runs when the config or a pipeline file does not parse. It reports the parse
error with its line and runs every check that does not need that file. It does the same when the
project's stamped home cannot be resolved, reporting that as one failed check. Flags are in the
[CLI reference](cli-reference.md).

## Keeping spoolway current

```
spoolway update
```

If npm or Homebrew installed this binary and a newer release is out, `update` upgrades it and
hands over to the new binary. At a terminal it then prints the old and new versions, the
highlights, every migration that applies, and links to the full notes. `update` installs the
binary only. It runs from any directory, project or not, and writes no project file. After a
successful install its last line tells you to run `spoolway sync` in each project. A run that
installs nothing does not print it.

| Installed by | Newer release found by | Upgrade command |
|---|---|---|
| npm | `npm view` | `npm install -g spoolway@<version> --ignore-scripts` |
| Homebrew | `brew update`, then `brew info --json=v2 marvingygas/tap/spoolway` | `brew upgrade marvingygas/tap/spoolway` |

`update` asks the tool each time it runs. The wait is bounded: 3 seconds for npm and 30 seconds
for Homebrew. If the tool does not answer in time, `update` says so and uses the last known
version. A Homebrew install stops `brew update` and its fetches shortly before the 30 seconds
end. Ctrl-C during the wait stops them too.

On a Homebrew install, `brew upgrade` writes straight to the terminal:

```
Checking Homebrew for a newer spoolway...
Installing spoolway 0.15.0
  brew upgrade marvingygas/tap/spoolway

==> Upgrading marvingygas/tap/spoolway
```

When `brew upgrade` fails, `update` prints brew's error and then these lines. It exits with
brew's own exit code.

```
brew upgrade did not finish, so spoolway 0.14.1 is still installed.
Run it yourself to see the whole error:

  brew upgrade marvingygas/tap/spoolway
```

After the upgrade, `update` runs the `spoolway` first on `PATH` and checks that it reports the
new version. If it reports another version, such as an npm copy that comes before the Homebrew
folder on `PATH`, `update` runs nothing and exits non-zero. It names that copy and the folder to
put first on `PATH`.

A binary that neither npm nor Homebrew installed never starts either tool. This covers a
downloaded release file, a `cargo install` build, a Nix build, a copied file and a build under
`target/`. `update` on such a binary prints its own version and the install line, starts no
process and exits 0:

```
This spoolway (0.15.0) was not installed by npm, so it does not
update itself. To get the latest release, run the install line again:

  curl -fsSL https://github.com/marvingygas/spoolway/releases/latest/download/install.sh | sh
```

The release notes are compiled into the binary:

```
spoolway whats-new                 # this release
spoolway whats-new --since 0.1.0   # every later release, oldest first
```

The source is [`CHANGELOG.md`](https://github.com/marvingygas/spoolway/blob/main/CHANGELOG.md).
Its contract is written at the top of the file. See the [Migration guide](migrations.md) for
the actions required between released versions.

Two things stop the binary update:

| What stops it | What happens |
|---|---|
| Neither npm nor Homebrew installed this binary | `update` prints the install line and installs nothing. |
| A dispatcher is running | The binary is left alone until the run ends. `update` prints the refusal below. |

```
spoolway 0.15.0 is out, and a dispatcher is running (pid 4242), so the
binary was left alone — replacing it would kill the run mid-pass.
Stop the dispatcher, then run spoolway update again.
```

On an npm install or a Homebrew install, the dispatcher header shows a newer published release
in yellow, beside its own version. An npm install asks npm. The header of a Homebrew install
asks `brew info` and never runs `brew update`. Any other binary shows only its own version. No other
command and no popup announces a release. Turn the header's version off with
`housekeeping.update_check = false` in the config, or with `SPOOLWAY_SKIP_VERSION_CHECK=1` for
one machine.

## Keeping a project's files current

```
spoolway sync --dry-run     # print what would change
spoolway sync               # apply it
```

`sync` brings a project's own files forward. It needs a project, and lands its writes on the
checkout it runs in. In a linked worktree that is the worktree's own tracked files, and the
[`checkout:` line](cli-reference.md#the-checkout-line) names it first. A linked worktree whose
branch has no `.spoolway/` reads the main checkout's setup, so `sync` refuses there and names
the main checkout. In the main checkout of a project that reads a [source
folder](configuration.md#the-source-folder), `sync` writes the source folder's files, and the
`checkout:` line names the folder.

What `sync` replaces, file by file:

| File | What is replaced |
|---|---|
| `config.toml` | The comments and the settings reference. Your values stay. A reference table that matches no shipped copy is refused. A setting the file never names, `issue_tracking.key_in_names`, is added at its default and reported. The `[dispatch]` keys `priority`, `lane_child_ceiling`, `visible_lanes`, `hide_commands`, `autofocus_panes`, `lane_layout` and `tips` are added at their defaults when the file lacks them. A `claude` or `codex` profile with no `[models]` row for its glob gets a commented `prompt_cache_ttl` example. A row holding only `prompt_cache_ttl = ""` is dropped. |
| Pipeline file | The key reference between `# >>> spoolway >>>` and `# <<< spoolway <<<`, when it matches an older shipped copy. A key reference that matches no shipped copy is refused. A file without the markers is left alone. A file with the opening marker and no closing marker is refused. |
| `.gitignore` | Only the old marked block, removed once. Left alone in home mode. |
| Skills | Every installed provider's skill file that matches an older shipped copy, in a project's own folder and in any user folder holding one of the four shipped skills. A skill file that matches no shipped copy is refused. The project's own folder is skipped in home mode; only the user folder is refreshed there. |
| Prompts | Nothing. |
| Document skeletons | Nothing. |
| Task skeletons | Nothing. |
| A retired template | Removed, with the reason it is gone. |

In home mode, this leaves the checkout untouched: nothing under it is read, written or
removed. See [Home mode](concepts.md#home-mode).

When `config.toml` is a symlink, `sync` and `init --force` write into the file the link points at
and leave the link in place.

A `config.toml` that `sync` cannot read fails the whole command, naming the file and pointing
at `spoolway doctor`. One it cannot parse as TOML does the same, pointing at `spoolway config
edit` instead.

`sync` works out every write and removal first. It then checks that it can make each one, and
only then writes. If any check fails, it writes nothing. It prints one line for each file it
cannot change, then says nothing was written:

```
cannot remove .spoolway/templates/tracking/epic.md: Permission denied
nothing was written — fix what each line names and run sync again
```

If a write fails after the first file is changed, `sync` stops. It names the file that failed
and lists every file it had already changed. It does not undo those changes.

```
could not write .spoolway/pipelines/default.yml: <the operating system's error>
already changed, and not undone:
  .spoolway/config.toml
```

`--dry-run` prints the list a real run would act on, file for file.

`sync` never merges. It replaces a skill file, a key block or a settings reference that
matches an older shipped copy. It refuses one that matches no shipped copy. See [Files spoolway
refuses](#files-spoolway-refuses).

`spoolway sync --replace <path>` writes the shipped file over yours and saves your version
beside it as `.bak`, with the same file mode. If that name is taken, it writes `.bak.1`, then
`.bak.2`, and prints the path it used. That is also how to take a newer default prompt or
skeleton on purpose. Replacing a hook script under `.spoolway/hooks/` also leaves it executable
on Unix, whether or not its text changed.

| Path | What `--replace` writes |
|---|---|
| A prompt, task skeleton, document skeleton or hook script | The shipped file, whole. |
| A project skill file, such as `.claude/skills/spoolway-plan/SKILL.md` | The shipped file, whole. |
| A user-level skill file, such as `~/.claude/skills/spoolway-plan/SKILL.md` | The shipped file, whole. The path may start with `~` or be absolute. |
| A pipeline file | The shipped key block, `hide: true` in place of any step's `headless: true`, and no `headless: false`. Every other line stays. |
| `.spoolway/config.toml` | The file as `sync` rewrites it. Your values stay. |

`spoolway doctor` reports files that are behind, and lists each refused file on its own line.
`spoolway pipeline check` reports a prompt that names a command or flag this binary does not have,
or a command a lane is refused.

A relative path that starts with `.spoolway/` names the project's setup folder. In home mode that
folder is the workspace's `config/`, so the file is written there and its `.bak` sits beside it.
The report names the file by its `~` path, and `sync` does not print the line that points at
`git diff`, because workspace files are not in the project's git repository.

```
$ spoolway sync --replace .spoolway/prompts/implementer/PROMPT.md
  wrote   ~/.spoolway/api/config/prompts/implementer/PROMPT.md
          (whole file, discarding your changes)
```

At a terminal, with something to write or remove, `sync` lists it and waits before writing
anything:

```
╭─ new version installed, apply updates ───────────────────────╮
│                                                                │
│  write   .spoolway/config.toml                                │
│          (added 1 setting(s): dispatch.lane_layout)           │
│  remove  .spoolway/templates/task-log.md                      │
│          (no longer written to a task file)                   │
│                                                                │
│  Your config values, prompts and task skeletons are kept.     │
│                                                                │
│  [enter] apply   [esc] cancel                                  │
╰─────────────────────────────────────────────────────────────╯
```

A file `sync` refuses is listed first in the panel, with the reason and what to do about it.
A pipeline file carrying a step shape this release no longer loads, such as `loop: 0` or a
`background: true` step with `on_fail`, is refused too, naming the step and the edit. `sync` never edits a step for you, with one exception. A step's `headless:` key is the old name of `hide:`. In the checkout's pipeline files, the private override patches and the private pipelines under `local/pipelines/`, `sync` renames `headless: true` to `hide: true` and deletes `headless: false`, and names each file it changed and the steps in it. A step carrying both `headless:` and `hide:` is refused, and its file is left as it is. A `headless:` that `sync` cannot fix, such as one in a flow-style step, with a quoted key or as its step's only key, is refused with a note to write `hide:` by hand or delete the key if it is `false`. See [Background and headless](pipelines.md#background-and-headless).

Enter writes the files and prints the report `sync` always prints. Esc, ctrl-c, or the terminal
going away mid-question writes nothing and prints "Nothing was changed." With no terminal to
answer, inside a lane, with `--dry-run`, with `--replace`, or with nothing to
write, `sync` writes straight away and draws no panel.

The report lists every refused file first, then every file written or removed, then one line
for each replaced key block, each value `sync` set on its own, each group of unknown settings
it kept, each group of settings it added, and each group of retired settings it dropped:

```
refused .spoolway/pipelines/bugfix.yml — spoolway's key reference starts with `# >>> spoolway >>>` and never ends — restore the `# <<< spoolway <<<` marker, or delete the block and run this again
wrote   .spoolway/config.toml
wrote   .spoolway/pipelines/default.yml
removed .spoolway/templates/task-log.md

(set issue_tracking.key_in_names = true, the default)
(kept 1 setting(s) this spoolway does not know, with their comments: unatended — a newer spoolway may read them, otherwise they are typos)
(1 setting(s) this spoolway has and the file did not: dispatch.lane_layout)
(1 retired setting(s) dropped: sandbox.enabled)

Files were overwritten; your config values, prompts and task skeletons were kept.
```

With `--dry-run`, the words read `would write` and `would remove`, and the same notes print under them. When `sync` refused a file
and wrote nothing else, the last line is `Nothing else updating; the refused files above were left
as they are.`

`sync` also deletes a leftover per-skill-file stamp, if it finds one. `spoolway doctor` notes a
project that `sync` would change. Only `spoolway sync` writes the files.

When a step runs the deprecated stack command, `sync` and `sync --dry-run` print the same
deprecation note as `doctor`. It comes after the file lines, under the word `note`, and above
the closing line. It writes no file and does not change the exit code.

### Files spoolway refuses

`sync`, `init` and `install` compare each skill file, each pipeline key block and each
`config.toml` settings reference with the copies spoolway has shipped. The comparison has three
results:

| The file is | What happens |
|---|---|
| Equal to this spoolway's copy | It is kept. |
| Equal to a copy an older spoolway shipped | It is rewritten. |
| Equal to no shipped copy | It is refused. A newer spoolway or a hand edit wrote it. |

A refused file is left as it is. The refusal names the file and the command that takes this
spoolway's copy:

```
refused .claude/skills/spoolway-plan/SKILL.md — not a copy this spoolway knows: a newer spoolway or a hand edit wrote it. Nothing here was rewritten. Run `spoolway sync --replace .claude/skills/spoolway-plan/SKILL.md` to take this spoolway's copy (yours is kept as a .bak).
```

`sync` refuses one file and still writes the others. `init` and `install` write no skill file
when any skill file they would write is refused, and `init` writes none of its scaffold either.
`--force` does not change this. A `config.toml` with no reference table at the top is not
refused. `sync` adds the table.

`spoolway doctor` lists each refused file on its own line, with the reason. It leaves those
files out of the count of files that are behind.

### The retired version marker

spoolway 0.10.0 leaves a file named `.spoolway/spoolway-version` in the project, and a file
named `.spoolway-version` in each user-level skills folder. spoolway 0.11.0 and later do not read
these files. A
skill file written by a newer spoolway is caught by the comparison in [Files spoolway
refuses](#files-spoolway-refuses).

`sync`, `init` and `install` delete the marker files they find. In home mode the project's marker
sits in the workspace's `config/`. Each deleted file is listed as `removed`, and `sync --dry-run`
lists it as `would remove`.

| Command | Markers it deletes |
|---|---|
| `sync` | The project's marker and all three user-level markers |
| `init` | The project's marker. In home mode, also the user-level marker of the agent it installs for |
| `install` | The project's marker |
| `install --user` | The user-level marker of the agent it installs for |

## Platform notes

### Linux

The reference platform.

On the glibc builds, spoolway limits glibc to four memory pools when it starts. It returns freed
memory to the system after each of these:

- An Eval load finishes.
- The Eval tab replaces its table or is left.
- The board or the queue screen finishes a reading that took 250 ms or more.

After a large read, spoolway's resident memory falls back toward its earlier level. The musl
build and macOS do not run these calls.

### macOS

The same as Linux, without the memory calls.

### Windows

Not supported. The last release carrying a Windows binary is 0.4.x. Under WSL you get the
Linux build.
