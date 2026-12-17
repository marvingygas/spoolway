# Changelog

This file is spoolway's durable, offline release record. Release sections use
the following contract so the binary can parse and replay them:

- A section starts with `## X.Y.Z`, using canonical ASCII digits with no
  prefix, suffix, plus sign, or leading zero in a multi-digit component. The
  heading carries the version and nothing else.
- `### Highlights` comes first, with three to five `- ` bullets.
- `### Breaking changes and migration` follows only when migration work exists;
  every migration is a `- ` bullet and the section must not be empty.
- Other `###` sections may follow and are replayed in their written order.
- The last line is `Release: https://github.com/marvingygas/spoolway/releases/tag/vX.Y.Z`.
- Versions are unique. File order is not significant; commands sort releases by
  version and print ranges oldest first.
- Changes that have no version yet collect in a `## Unreleased` section above
  the newest release, with `### Changed` and `### Removed` bullets. The binary
  skips it, and the release commit renames it to the new `## X.Y.Z` and fits it
  to this contract.

The highlights, migrations, and release URL are public copy. Keep internal task
bookkeeping out of them and describe user-visible outcomes.

## 0.21.0

### Highlights
- A team can pool its spend in one folder. Set `[shared] dir` and every host writes its whole ledger as one CSV at `<dir>/<person>/<hostname>-<id>/<repo>.csv`, with the project's finished task files and problem log beside it. `spoolway publish` does it at once, a running dispatcher does it every `publish_every`, and the eval tab's `[p]` does it from the screen. When the folder is a git clone, the publish commits this host's files, pulls and pushes. (#1628, #1631, #1640, #1642, #1673, #1674, #1675, #1692)
- The problem log is one tagged line per problem. Each line reads `<time>  <kind>  v=<version> <fields>  <sentence>`, with its kind from a fixed list that `docs/problem-log.md` describes, so a team can count kinds across many logs. A lasting problem writes one line when it starts and one `cleared` line when it ends, where it wrote a copy every pass. (#1693, #1694)
- Far more problems reach the log: usage limits, lanes that never reported, stuck and crashed lanes, launch retries, stalled prompts, trust dialogs, spent loops, failed fetches, refused lane commands, broken config, failed publishes and updates, board errors, and a `dispatcher.started` line naming the herdr and agent versions. (#1697, #1698, #1699, #1701, #1702)
- A Claude lane that opens on Claude Code's trust dialog waits for you. The dispatcher keeps its pane, holds the opening prompt until the dialog is answered, and the board's NEXT reads ``trust <folder>: press Yes in pane `<task> · <step>` ``, where the launch failed, closed the pane and spent a launch strike. (#1648, #1649, #1650)
- The screen answers sooner. It draws its first frame before the retention sweep, opens the dispatch and eval tabs on their last reading, keeps each tab's search, filters, sort, cursor and view until you quit, rereads only the files that changed, and gives up on a slow `herdr agent list` after two seconds. (#1626, #1627, #1629, #1630, #1632, #1635, #1636, #1637, #1639, #1641, #1651)

### Breaking changes and migration
- `spoolway sync` adds a `[shared]` table to `config.toml`, with `dir = ""`, `publish_every = "1h"`, `person = ""`, `enabled = true` and `retention_days = 180`, and their five lines in the settings reference. `spoolway doctor` reports the file as behind until it runs. A blank `dir` publishes nothing, so a project runs as it did. Run `spoolway sync` in each project and commit what it writes. (#1628, #1640, #1692, #1695)
- Every problem log line has a new shape, `<time>  <kind>  v=<version> <fields>  <sentence>`. Task ids, step names and pids moved out of the sentence into `task=`, `step=` and `pid=` fields, and a lasting problem writes one line and a `cleared` line, not one per pass. A script that reads the log matches the kind and the fields, which the 0.20.0 to 0.21.0 section of `docs/migrations.md` describes. (#1693, #1694)
- The problem log is trimmed at the start of every command and once a day in a running dispatcher, and the trim drops a timed line with the untimed lines under it. 0.20.0 trimmed it only when a dispatcher started. `housekeeping.retention_days = 0` now draws a note in `spoolway doctor` and in the warnings gate before a start. (#1695)
- A home-mode clone writes its problem log and its kept command logs to `<workspace>/logs/`, where it wrote `<workspace>/dispatchers/logs/`. Nothing reads the old folder. Delete it once you no longer need its lines. (#1702)
- `queue add` and `task contract` refuse a task key spelt in camelCase, such as `gateAt:` or `startsFrom:`, and name the key it means. 0.20.0 passed it as the project's own metadata, so the field had no effect. Spell the key as `gate_at:`. (#1712)
- A plain `spoolway resume` of a task held at cleanup, and an unblocker's plain pass from one, send it to `done`, where they ran its last step again. The board's NEXT names `done` for it. To run a step again, resume with `--stage <step>`. (#1715)
- In an unattended run, a task held at cleanup a second time for the same reason parks on `paused`, where it went back to `blocked` and started a new unblocker every lap. Put the work back on the branch, or get it committed, and resume the task. (#1714)
- Every tab keeps its search, filters, sort, cursor and view until spoolway quits, and the eval tab rereads the ledger only on its first visit, on `[r]` or on a filter. 0.20.0 opened each visit fresh and the eval tab on totals. The loading spool waits 300 ms before it shows, up from 200 ms, and goes as soon as the work ends. A pty script that expected a fresh tab, or waited for the spool on short work, waits for the tab's rows instead. (#1638, #1641, #1651)

### Features
- `spoolway publish` flattens nested ledger fields into columns such as `tokens_input`, and leads each row with `person`, `host` and `project`. It writes through a temporary file and a rename under a per-host lock, so a reader never sees half a file. A project with no `origin` is refused with the reason. (#1628)
- A publish into a git clone commits only this host's CSV and `<repo>/` folder, skips the commit when nothing changed, retries a refused push once, aborts a pull that conflicts, never waits for a password, and strips a `user:password@` from anything it prints. (#1631, #1673)
- The publish copies each finished task file into `<repo>/tasks/` only when it is new or changed, and keeps both records when a later task reuses an id, renaming the older one `<id>.<date>.md`. It appends only new problem log lines to `<repo>/problems.log`, and drops shared lines older than `[shared] retention_days`. (#1673, #1674, #1675, #1695)
- A second checkout of one repository on one host is refused before it writes, so two checkouts cannot replace each other's rows. `~/.spoolway/shared-claims.json` records which checkout owns each CSV. (#1696)
- `spoolway doctor` and the eval tab say when the last publish failed, with its cause and fix, from `shared-publish.json` in the project home. The eval tab's two failure lines end `then press [p].` and clear on the next good publish. (#1640, #1642)

### Fixes
- A command step's `timeout:` leaves out time the dispatcher was not running, such as a laptop asleep, where a build that ran across a suspend was killed on wake. (#1718)
- A lane's teardown deletes only branches the lane made in its scratch space. A person's own branch that was there before, such as a local `main`, is kept. (#1717)
- `queue unqueue` gives back the `starts_from:` a person queued the task with, so the redo is cut from the same branch. (#1716)
- `spoolway report --pass --stage` from `blocked` may name the step the task is blocked at, even when it never launched, so an unblocker no longer skips a step whose launch failed three times. (#1713)
- Two waiters that judge the same crashed holder's lock stale no longer both take it. (#1679)
- Text boxes read a multi-byte character such as `ä`, `€` or `🙂` as one key, and Delete, Home and End no longer read as `esc` and a typed character. (#1677, #1678)
- `spoolway models refresh` keeps a model litellm prices only through a `tiered_pricing` list, such as `dashscope/qwen-plus`, with its base rates and its higher tier, where it dropped the model as unpriced. (#1721)
- The dispatch tab says `dispatcher is not running` on a queued row of a stopped board, where it told you to wait for a slot that would never free. (#1625)

### Platform and packaging
- The bundled model price table was refreshed from litellm.
- spoolway builds against `serde_json` 1.0.157, which fixes RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659, and against `jiff` 1.1.1, `clap` 4.6.10, `toml` 1.2.3, `toml_edit` 0.25.21, `sysinfo` 0.40.5, `dialoguer` 0.12.1, `serde` 1.0.230 and `anyhow` 1.0.105. (#1633, #1670, #1672, #1700)
- The upgrade suite runs a project the released 0.20.0 binary wrote through the new binary. (#1603)

### Upgrading
- Install or update with `npm install -g spoolway@0.21.0`, run it without installing via `npx spoolway@0.21.0`, install it with `brew install marvingygas/tap/spoolway`, or download it with `curl -fsSL https://github.com/marvingygas/spoolway/releases/download/v0.21.0/install.sh | sh`.
- The `spoolway` wrapper package selects one of six platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, linux-arm64-musl, darwin-arm64 and darwin-x64; the GitHub release carries four bare executables, `install.sh` and `SHA256SUMS`.
- Run `spoolway sync` in each project and commit what it writes, update scripts that read the problem log, delete a home-mode clone's `dispatchers/logs/` once you no longer need it, respell camelCase task keys, resume a cleanup hold with `--stage <step>` to run a step again, update pty scripts that expect a fresh tab on each visit or the spool on short work, and restart the dispatcher. The 0.20.0 to 0.21.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.21.0

## 0.20.0

### Highlights
- A project can read its setup from another folder. `spoolway config source <folder>` points a main checkout with no `.spoolway/` of its own at a folder that has one, and `--clear` removes it. `init` in a linked worktree sets that worktree up and records it as the source while the main checkout has none, bare `spoolway` offers a picker of the worktrees that hold a setup, a dim `setup` row under the strip names the source, and a lane with no setup of its own reads the one its dispatcher runs on. (#1554, #1555, #1565, #1566, #1567, #1568)
- Lanes can be given extra folders. `dispatch.add_dirs` in `config.toml`, and `add_dirs:` on a pipeline or an agent step, hand every `claude` and `codex` lane one `--add-dir` per folder, the project's first, then the pipeline's, then the step's. A folder that does not exist is left out and the lane still starts. (#1587, #1589)
- The board's `focus` has its own key. `[f] focus` sits on the footer between `[r] resume` and `[o] options`, on rows where it would act, so a task's session is one key press away where it took three. (#1563)
- Issue hook failures read in plain English. `spoolway doctor`, the popup before dispatching and the dispatcher say what did not happen to the issue, quote the hook's own first line of output, and for a stopped task name `spoolway resume <task>` and the log. (#1597, #1598)
- Three more waits turn the loading spool in place of a box of their own: the config reload on the dispatch tab's `u`, the issue hook after the issue question's `enter`, and the eval tab's read of the ledger. (#1562, #1588, #1590)

### Breaking changes and migration
- `spoolway sync` adds `dispatch.add_dirs = []` to `config.toml`, rewords the `housekeeping.archive_retention_days` line of its settings reference, and adds the `add_dirs` rows to the key block of each shipped pipeline file. `spoolway doctor` reports the files as behind until it runs. Run `spoolway sync` in each project and commit what it writes. (#1576, #1577, #1587, #1589)
- `focus` is no longer in the board's options menu. A pty script that opened the menu with `o` and picked `focus` presses `f` on the row instead, and one that matched a whole footer expects `[f] focus` on a row where focus would act. (#1563)
- The dispatch tab's `u` no longer opens the `updating config…` popup. It turns the loading spool and then shows `successfully loaded` in a three-row `update config` box. A pty script that waited for `updating config…` waits for `successfully loaded`. A refused or failed reload still opens the popup it did. (#1562)
- The issue question's `enter` closes the question and runs the hook under the loading spool, and the `issue tracking` popup with its `progress:` bar is gone. Every key typed while the hook runs is thrown away, even when the spool never showed. A pty script that matched the bar, or typed while the hook ran, waits for the `queued` popup. (#1588)
- The eval tab no longer draws a `loading…` box while it reads the ledger. A pty script that waited for that box to clear waits for the tab's tables. (#1590)
- Issue hook failures are worded anew in `spoolway doctor`, the popup before dispatching and the dispatcher's lines. Their label reads `issue tracker`, where it read `issue_tracking hooks`, and a task stopped on `hook_failed` carries the hook's own first line of output as its reason, or `no output, exit <code>`, where it carried `issue_tracking hook exited N`. A script that matched the old label, lines or reason matches the new ones, which the 0.19.0 to 0.20.0 section of `docs/migrations.md` quotes. (#1597, #1598)
- The board's restart panel ends on `the current session is removed, a new one will be started`, `the running command is stopped and started again.` or `the command is started again.`, where it spoke of lanes, briefs and the previous log. A pty script that matched the old sentence matches the new one. (#1596)
- With `housekeeping.archive_retention_days` above 0, the archive sweep deletes a plan page, and a mockup folder directly under `plans/`, once it removes the last task that names or links it. 0.19.0 kept both forever. Copy any plan you want to keep out of `plans/`, or set `archive_retention_days = 0`. (#1576, #1577)
- `spoolway init` in a linked worktree writes `.spoolway/` into that worktree, and records it as the project's source, while the main checkout has none. 0.19.0 always wrote the main checkout. To set up the main checkout, run `init` there or pass `-C <main checkout>`. (#1567)
- Bare `spoolway` in a main checkout with no `.spoolway/`, no workspace and no source opens a picker when another worktree of the repository holds a `.spoolway/`, where it refused. `esc` leaves it without writing anything. A pty script that expected the refusal presses `esc`. (#1568)

### Features
- `spoolway config source <folder>` stores the folder as an absolute path in `project.toml`'s new `source` line. While it is in use, `config set`, `override promote` and `sync` in the main checkout write the source folder's files, and `config path` and the `checkout:` line name it. A source in another repository is refused. The first command that finds a `.spoolway/` in the main checkout deletes the line and says so. (#1555, #1566)
- A linked worktree that holds the only `.spoolway/` supplies the whole setup while the main checkout has none, where spoolway refused to read it. The queue and the project's record stay with the main checkout. (#1554)
- A lane whose worktree and main checkout both lack a `.spoolway/` reads the setup its dispatcher found, so `spoolway report` works there and the task moves on. (#1565)
- The overrides layer's pipeline patch accepts `add_dirs:` at its top level and on a step, and the overrides tab shows and edits a step's `add_dirs`. `pipeline check` refuses `add_dirs:` on a `pi` step, and the unblocker gets only the project's folders. (#1589)

### Fixes
- A hook's reason is cleaned before it reaches the task file and the board: colour codes and control characters are removed, tabs become spaces, and a reason over 200 characters is cut. A hook that hits its time limit or is interrupted three times gets a plain reason too. (#1598)
- The answer to the dispatch tab's `u` shows as soon as it lands, where the tab looked for it once a second. (#1562)
- `spoolway herdr bind --help` says it writes three key blocks, where it said four. (#1543)

### Platform and packaging
- The bundled model price table was refreshed from litellm.
- spoolway reads and writes dates with `jiff` 1.0 in place of the unmaintained `chrono`. Ledger timestamps keep the text form they had, and rows written by 0.19.0 still load. (#1564, #1572, #1586)
- spoolway builds against `url` 2.5.9, which fixes RUSTSEC-2026-0592, and against `toml` 1.2.1, `toml_edit` 0.25.19, `sysinfo` 0.40.4, `clap` 4.6.8 and `regex` 1.13.2. (#1544, #1569, #1570)
- The upgrade suite runs a project the released 0.19.0 binary wrote through the new binary. (#1542)

### Upgrading
- Install or update with `npm install -g spoolway@0.20.0`, run it without installing via `npx spoolway@0.20.0`, install it with `brew install marvingygas/tap/spoolway`, or download it with `curl -fsSL https://github.com/marvingygas/spoolway/releases/download/v0.20.0/install.sh | sh`.
- The `spoolway` wrapper package selects one of six platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, linux-arm64-musl, darwin-arm64 and darwin-x64; the GitHub release carries four bare executables, `install.sh` and `SHA256SUMS`.
- Run `spoolway sync` in each project and commit what it writes, copy any plan you want to keep out of `plans/` when the archive sweep is on, run `init` in the main checkout or pass `-C` to set up the main checkout from a worktree, update pty scripts that pick `focus` from the options menu, wait for `updating config…`, the issue hook's `progress:` bar or the eval tab's `loading…` box, expect the refusal from bare `spoolway` where it now opens a picker, or match the restart panel's closing sentence, update scripts that match the old hook failure label, lines or reason, and restart the dispatcher. The 0.19.0 to 0.20.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.20.0

## 0.19.0

### Highlights
- The dispatch tab ends on a tip. One tip at a time sits on the box's last row, after its section's label in dim grey, and changes every 30 seconds. The 115 tips are dealt from a shuffled deck, so each one shows once a round, and `dispatch.tips = false` turns the row off. (#1508, #1509, #1510, #1517, #1526)
- A loading spool shows when a key's work runs longer than 200 ms. The spoolway mark turns in bright white over the dimmed tab on the queue tab's and routines tab's `enter`, the board's `o`, `r` and `k`, every options menu, picker save and confirm, the overrides tab's writes, the eval tab's export and every tab switch, where the tab froze before. (#1527, #1530, #1531, #1537)
- A popup is the one bright thing on screen. The tab behind it is drawn dim, its border and title are grey teal, its `[enter]` keys light mint and its `[esc]` keys dusty pink. A clean `queued` popup closes on its own after 2 seconds, and keys reach the screen beneath it meanwhile. (#1498, #1500, #1507, #1538)
- `queue add`, the queue screen and routines refuse a task whose `task/<id>` branch `origin` still has, before it runs, where the whole task ran and then failed at its push. The refusal names the branch and its open pull request and gives the commands that drop or keep it. A batch asks `origin` once, so it waits at most one 10-second limit however many tasks it holds. (#1484, #1528, #1529)
- A task whose pipeline was renamed or deleted no longer stops the dispatcher from starting. That one task is held with a line that says how to fix its `pipeline:`, and every other task runs. (#1483)

### Breaking changes and migration
- `spoolway sync` adds `dispatch.tips` and `issue_tracking.ask_to_deactivate` to `config.toml`, both `true`, and `spoolway doctor` reports the file as behind until it runs. Run `spoolway sync` in each project and commit what it writes. Nothing else changes in a project 0.18.1 wrote. (#1510, #1525)
- `spoolway pipeline check` fails a prompt that tells its lane to run a command spoolway refuses in a lane, such as `spoolway restart`, `spoolway queue add --from`, `spoolway config set` or `spoolway resume` on any step but `blocked`. A prompt that names one only to forbid it fails too. Describe the action in words instead, such as "do not restart the step". The 0.18.1 to 0.19.0 section of `docs/migrations.md` lists every command. (#1480)
- A lane in home mode is refused `spoolway config set`, `config override --set`, `pipeline copy` and `override drop`, as a repo-mode lane already was, and so is a repo-mode lane that borrows the main checkout. Run those commands from your own checkout. (#1482)
- `spoolway queue add`, the queue screen and routines refuse a task whose `task/<id>` branch `origin` still has. Drop the branch with `git push origin --delete task/<id>`, which also closes its pull request, or keep its commits under another name with the `git fetch` and `git push` pair the refusal prints, then queue the task again. (#1484)
- A clean `queued` popup has no key row and closes on its own after 2 seconds, and every key pressed while it is up acts on the screen beneath it. A pty script that pressed `enter` to close it waits for it to close instead, and one that matched `[enter] confirm` on it no longer finds that pair. The popup that lists left-out tasks and both `not queued` popups still close on `enter`. (#1500)
- Popups are drawn in colour and the screen behind an open popup is drawn dim, so a popup's text arrives split by colour codes. A pty script that matched popup or board text in raw output strips the colour codes first. (#1498, #1507, #1538)
- The dispatch tab's box ends on a tip row under one blank row, so RECENT has one row fewer. A pty script that read the box's last rows expects the tip row, or sets `dispatch.tips = false` to draw the board as before. (#1509, #1510, #1526)
- The tab strip puts four columns between labels when they do not all fit at eight, and breaks onto more rows between labels when one row still does not fit. Every extra strip row comes off each tab's body. A pty script narrower than the strip at an eight-column gap matches the closer spacing, or widens its pty. (#1499)
- Once the loading spool has shown, every key typed while the work ran is thrown away. A pty script that typed ahead of slow work waits for the next screen before it types. (#1527, #1530, #1531)
- A task that names a pipeline that does not exist reads `held` on the board and in `spoolway queue list`, where it read `unknown`, and NEXT reads ``<name> is gone: set `pipeline:` in the task file (board: open task) to one that exists, then resume it. Branch and commits kept``. A script that matched the old state or line matches the new one. (#1483)

### Features
- `issue_tracking.ask_to_deactivate = false` switches off the queue screen's question about which groups to leave untracked. `enter` on the pending screen or the routines tab then opens every group's tickets, and `tracking: off` and `queue add --no-tracking` still leave a group untracked. (#1525)
- The board's `focus` switches herdr to the task's workspace and tab before it zooms the pane, where it zoomed the pane in a tab you could not see. A refused herdr call is named in the popup. (#1497)
- The tip list holds 115 tips under 12 labelled sections, each naming what a feature does. (#1517, #1526)

### Fixes
- A `post-checkout` git hook that fails now fails the cut and removes the checkout and branch the cut made, so the next attempt runs the hook again. The task used to carry on as if cut, and the hook never ran again. (#1478)
- A task paused at its own `gate_at:` keeps that `gate_at:` when it is unqueued, so its redo pauses at the same step. (#1479)
- Cleanup keeps a finished task's branch while a pending task names it in `depends_on`, where only queued tasks counted. (#1481)
- A dependent of a task whose pull request merged is cut from the branch the work landed in, following a chain of merges, where it was cut from a branch GitHub had deleted. (#1485)
- The tab strip never splits a label across two rows, and a wrapped strip no longer pushes a tab's frame past the bottom of the pane. (#1499)

### Platform and packaging
- The bundled model price table was refreshed from litellm.
- spoolway builds against `toml` 1.2.0, `toml_edit` 0.25.18 and `sysinfo` 0.40.1. (#1486)
- The upgrade suite runs a project the released 0.18.1 binary wrote through the new binary. (#1477)

### Upgrading
- Install or update with `npm install -g spoolway@0.19.0`, run it without installing via `npx spoolway@0.19.0`, install it with `brew install marvingygas/tap/spoolway`, or download it with `curl -fsSL https://github.com/marvingygas/spoolway/releases/download/v0.19.0/install.sh | sh`.
- The `spoolway` wrapper package selects one of six platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, linux-arm64-musl, darwin-arm64 and darwin-x64; the GitHub release carries four bare executables, `install.sh` and `SHA256SUMS`.
- Run `spoolway sync` in each project and commit what it writes, rewrite any prompt that names a command spoolway refuses in a lane, drop or rename a leftover `task/<id>` branch on `origin` before queueing its task again, update pty scripts that close the clean `queued` popup with `enter`, match colour-free popup text, read the dispatch tab's last rows, match the strip on a narrow pty, type ahead of slow work, or match `unknown` for a task on a missing pipeline, and restart the dispatcher. The 0.18.1 to 0.19.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.19.0

## 0.18.1

### Highlights
- A chain whose tasks walk past their `last:` step keeps every task's work in its one pull request. A dependent is cut from its parent's branch whenever the parent has commits and opened no pull request, where it was cut from the chain's base and the chain's pull request dropped the parent's work. Only a parent that ended `done` with an empty patch, or never set up a checkout, hands on where it stood instead. (#1473)
- `spoolway stack` opens a dependent's pull request on its own against the parent's starting branch when the parent did its work and opened no pull request, and prints ``none — dependency `<dep>` opened no pull request, so `<task>` stands on `<base>` ``. It failed the handover there before. When `gh` cannot say whether the parent has a pull request, it still refuses. (#1474)
- A task that was already cut without the commits of a parent that opened no pull request stops on `blocked` before its next step, with a reason that names the branch to merge into its own. Merge that branch in the task's worktree and resume it on the board. The dispatcher never merges it itself, and pull requests merged before this release are not repaired. (#1475)

### Fixes
- The block lands once, in attended and unattended runs alike, and the task file records the parent's tip as `parent_work_tip:` once the dispatcher finds it inside the task, so a branch squashed at handover is not blocked again. The check skips a step a lane or a foreground command is working, and an unattended task whose unblocker passes without merging parks on `paused`. (#1475)

### Platform and packaging
- The bundled model price table was refreshed from litellm.
- spoolway builds against `sysinfo` 0.40. (#1468, #1472)
- Release verification retries the real `npm install` until the installed wrapper runs, where a platform package npm could not fetch yet passed unnoticed. (#1466)
- The upgrade suite runs a project the released 0.18.0 binary wrote through the new binary. (#1467)

### Upgrading
- Install or update with `npm install -g spoolway@0.18.1`, run it without installing via `npx spoolway@0.18.1`, install it with `brew install marvingygas/tap/spoolway`, or download it with `curl -fsSL https://github.com/marvingygas/spoolway/releases/download/v0.18.1/install.sh | sh`.
- The `spoolway` wrapper package selects one of six platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, linux-arm64-musl, darwin-arm64 and darwin-x64; the GitHub release carries four bare executables, `install.sh` and `SHA256SUMS`.
- No project changes are needed from 0.18.0. Restart the dispatcher to take the fixes, and merge the named branch into any task it blocks.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.18.1

## 0.18.0

### Highlights
- Tabs open with number keys. The strip reads `[1] DISPATCH` to `[5] EVAL` and dims every tab but the open one, and `←` and `→` now move between a tab's sections and panes, where `tab` did. (#1438, #1445)
- `unqueue` takes any stopped task, from the board or the command line. The board offers it on every `paused`, `blocked` or `hook_failed` row with nothing running, and `spoolway queue unqueue <task>` follows the same rules. Both tear the task down the way done-cleanup does, so it can be queued again at once, and move every task after it in its group back to pending. (#1460, #1461, #1462)
- A pending task's options menu edits its chain in place. `edit pipeline` moves the task to another pipeline, and on a chain head `edit lands in` picks the branch its group lands in and `edit depends on` stacks the group onto another task or unstacks it. (#1448, #1452, #1459)
- `spoolway init` offers a third setup, `workspace only`, which gives a checkout its local workspace and writes nothing in it. It is highlighted on a checkout whose `.spoolway/` is already committed, so a teammate joins a project with one `enter`. (#1414, #1416, #1417)
- Key lines name a key only while pressing it would act, and the queue and routines tabs bracket the title of the pane that has focus. (#1433, #1449, #1453)

### Breaking changes and migration
- `spoolway queue unqueue <task>` loses `--force` and `--all`, and passing either is an unknown-argument error. A stopped task is unqueued with no flag, together with every task after it in its group, and a started one has its worktree and local `task/<id>` branch deleted first. A running task is refused with `spoolway queue pause <task>` named as the step to take first. The output names what was deleted and prints one `unqueued` line per task moved, where it printed `removed worktree` or `kept worktree`. Replace `unqueue <task> --force` with `queue pause <task>` then `queue unqueue <task>`, and `unqueue --all` with one `queue unqueue <task>` per task. (#1460, #1462)
- Digits switch tabs, and `←` and `→` no longer do. The strip shows `[1] DISPATCH` to `[5] EVAL`, or `[4] EVAL` in a home-mode project, with no arrows at its ends, and every label but the open tab's is dimmed, where the open tab was bracketed. A pty script that pressed `←` or `→` to switch tabs presses the tab's digit, and one that matched `[QUEUE]` matches `[2] QUEUE`. (#1438)
- `←` and `→` move between sections and panes on the queue, routines, overrides and eval tabs, wrapping at either end, and `tab` does nothing. No key line names `[tab]`. A pty script that pressed `tab` presses `→`, and one that matched a `[tab]` pair on a key line matches the line without it. (#1445)
- `space` on the routines tab's details pane ticks the routine shown, where it queued the highlighted task alone, and `enter` queues the ticked routines from either pane. No key queues one routine task alone any more. (#1447)
- The shipped `create-pr` prompt puts the task's issue in front of the pull request title, as `#<number>`, `owner/repo#<number>` or a bare key such as `KAN-11`, and fixes the title of an already open pull request that does not lead with it. `spoolway sync` keeps a project's own prompt, so run `spoolway sync --replace .spoolway/prompts/create-pr/PROMPT.md` and re-apply your edits from the `.bak` file it saves. (#1437, #1439)
- `spoolway init` at a terminal, on a checkout with a committed `.spoolway/` that no workspace lists, opens the setup menu on `workspace only`, where it ran the repo-mode repeat. Run `spoolway init --setup repo` to restore missing shipped files, which is the command `doctor`, `sync` and the missing-prompt messages now name. With no terminal, `init` behaves as before. (#1416)
- The queue and routines tabs draw the focused pane's title in square brackets, such as `─ [groups] ─ tasks`. A pty script that matched a plain pane title accepts the bracketed spelling. (#1433)
- A key line leaves out a key that would do nothing, such as `[enter] queue` with nothing ticked, `[o] options` with no row under the cursor, or every eval key but `[q] quit` under a popup. A pty script that matched a whole key line expects those keys to be missing. The 0.17.0 to 0.18.0 section of `docs/migrations.md` lists every case. (#1449, #1453)
- The overrides step picker keeps the section names on its border, where it read `select steps for <field>`, and the field list's key reads `[enter] select`, where it read `[enter] select steps`. The picker opens with `not set` steps hidden behind `h`, unless no step sets the field, and `a` selects only the steps on screen. A pty script that selected a `not set` step presses `h` first or searches for it. (#1422, #1423, #1424)

### Features
- The board's `focus` reaches a `paused`, `blocked` or `hook_failed` task's pane, zooming the newest one the task still has open. (#1458)
- The board's unqueue popup says plainly when a task's branch and worktree will be deleted for good, and names any `last:` step the tasks left behind walk past. `spoolway queue unqueue` prints the same warning. (#1461, #1462)
- A search in the overrides step picker lists the hidden `not set` steps it matches, and clearing the search hides and deselects them again. (#1424)
- The promote branch picker fetches `origin` when it opens. It lists at once on a `fetching origin…` row, `esc` closes it while the fetch runs, and a failed fetch lists the branches from the last fetch with git's reason. `edit lands in` uses the same picker. (#1446, #1452)
- `edit depends on` offers the last task of every other pending group, every queued group, and each done group whose pull request is still open, and refuses a pick that would split a stack. (#1459)
- A `workspace only` pick is refused before anything is written when `--provider`, `--examples`, `--no-examples`, `--tracker`, `--project-key` or `--force` was given, and the message names each flag. (#1417)
- The shipped `spoolway-plan` skill shows a plan page's source issue as a link under FILE, and draws the plan's paths as a folder tree. Run `spoolway sync` to take it. (#1411, #1413)

### Platform and packaging
- The bundled model price table was refreshed from litellm.
- The upgrade suite runs a project the released 0.17.0 binary wrote through the new binary. (#1400)
- The README's images live in `docs/screenshots/readme/`, and this repository's own task captures go to `docs/screenshots/test/`, so a capture never replaces a README image. (#1412, #1415)

### Upgrading
- Install or update with `npm install -g spoolway@0.18.0`, run it without installing via `npx spoolway@0.18.0`, install it with `brew install marvingygas/tap/spoolway`, or download it with `curl -fsSL https://github.com/marvingygas/spoolway/releases/download/v0.18.0/install.sh | sh`.
- The `spoolway` wrapper package selects one of six platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, linux-arm64-musl, darwin-arm64 and darwin-x64; the GitHub release carries four bare executables, `install.sh` and `SHA256SUMS`.
- Run `spoolway sync` in each project and commit what it writes, run `spoolway sync --replace .spoolway/prompts/create-pr/PROMPT.md` to take the new `create-pr` prompt, replace `unqueue --force` and `unqueue --all` in scripts, update pty scripts that switch tabs with the arrows, press `tab`, match pane titles or whole key lines, or pick `not set` steps, and restart the dispatcher. The 0.17.0 to 0.18.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.18.0

## 0.17.0

### Highlights
- The overrides tab's pipeline section offers every step key but `id`, under three headers: `all steps`, `agent steps` and `command steps`. A route, a description, `first`, `last`, `loop`, `slot`, `gate`, `background` or `serial` can now be set on many steps across pipelines in one write, the way `model` could. (#1396)
- The overrides step picker lists every pipeline's steps under its row, all the time. Nothing opens or closes, so one `space` selects one step, and a pipeline's row shows only its box and its name. (#1394)
- Every empty table on the eval screen shows the one line `no data.`, whatever left it empty, where each table named a cause that could be wrong. (#1390)
- The shipped `spoolway-plan` skill no longer adds requirements nobody asked for. A plan carries only what the person said or picked, asks about any behaviour they did not name, and traces every decision to their words before it is written. (#1389)

### Breaking changes and migration
- The overrides pipeline section opens with the `all steps` header, and its cursor starts on `description`, where it started on `model`. `model` is now six rows down and `effort` seven, and the list holds 19 fields under three headers. A pty script that pressed `↓` to reach a field must count the new rows, or search for the field with `f`. (#1396)
- The overrides step picker draws every pipeline's steps under its row, and a pipeline row no longer shows `N steps` or `N of M selected`. `space` on a pipeline row and `a` select or clear steps but no longer open or close anything. A pty script that opened a pipeline before moving to its steps, or matched the counts, must follow the new rows. (#1394)
- The eval screen's empty tables read `no data.` where they read `nothing to compare in this window.`, `nothing outside the lanes in this window.`, `no sessions outside the lanes in that window.` and `no trials in this window.`. `spoolway eval --csv` still prints `Nothing to compare in <scope> yet.`. Update pty scripts that match the old lines. (#1390)

### Features
- A field under `all steps` lists agent steps and command steps together in the step picker, and saving writes the typed value into each selected step's patch. The `N overridden` count and `delete override` work for every key. A route to a step a pipeline does not have is still written, and `spoolway override list` reports that entry as ignored while the pipeline keeps loading. (#1396)
- The step picker keeps the cursor on its row after `space` and `a`. (#1394)

### Platform and packaging
- The bundled model price table was refreshed from litellm.
- The upgrade suite runs a project the released 0.16.0 binary wrote through the new binary. (#1384)
- A release deletes its own scratch branches from origin once it ships. A branch is deleted only when its name carries the released tag, no pull request from it is open, and every commit on it is on `main`. (#1395)

### Upgrading
- Install or update with `npm install -g spoolway@0.17.0`, run it without installing via `npx spoolway@0.17.0`, install it with `brew install marvingygas/tap/spoolway`, or download it with `curl -fsSL https://github.com/marvingygas/spoolway/releases/download/v0.17.0/install.sh | sh`.
- The `spoolway` wrapper package selects one of six platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, linux-arm64-musl, darwin-arm64 and darwin-x64; the GitHub release carries four bare executables, `install.sh` and `SHA256SUMS`.
- Run `spoolway sync` in each project and commit what it writes, update pty scripts that walk the overrides pipeline section, its step picker or the eval screen's empty tables, and restart the dispatcher. The 0.16.0 to 0.17.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.17.0

## 0.16.0

### Highlights
- An `OVERRIDES` tab sits between `ROUTINES` and `EVAL`, and edits the private overrides layer without opening a file. Its config section sets any listed key and dims the ones no file sets. Its pipeline section sets one step field, such as `model`, on many steps across pipelines in one write. Its prompts section copies a prompt into the layer, `w` opens the overrides folder, and its active section edits, deletes or promotes what the layer holds onto a branch you pick. A home-mode project has no overrides tab. (#1329, #1330, #1331, #1332, #1333, #1334, #1370, #1375, #1380, #1381)
- The overrides layer has command-line forms to match: `spoolway config override --set <key>=<value>` writes one checked config key, and `spoolway override drop <target> <key>` removes one key from a patch. `override promote` keeps the entry in the layer, so the dispatcher keeps the new values until the branch that carries them merges. (#1328, #1333)
- The dispatcher no longer pulls a pane to the front on its own. A new `dispatch.autofocus_panes` setting, off by default, brings it back, and the board's options menu gains `focus`, which brings a running step's herdr pane forward and zooms it. (#1367, #1371, #1379)
- A failed command step's log outlives its task. When a command step fails and sends its task anywhere but `done`, its log is copied beside the problem log in `~/.spoolway/logs/<project>/`, and the task's status line names that copy. `housekeeping.retention_days` now decides how long both the copies and the problem log's lines are kept. (#1349, #1372)
- The board holds still while it works. Bare `spoolway` opens on the dispatch tab, the STATE cell shows the state word alone, and the STATE column is always 13 characters wide, so a row changing state no longer moves the columns beside it. (#1348, #1364, #1374)

### Breaking changes and migration
- `dispatch.autofocus_panes` is `false` by default, so a task paused at a gate, a task waiting on `blocked` or `hook_failed`, and a lane given up on keep their pane open and still notify you, but no longer take focus. 0.15.0 always focused them. `spoolway sync` adds `autofocus_panes = false` under `[dispatch]`. Set it to `true` to keep the 0.15.0 behaviour. (#1371)
- `spoolway override promote` keeps the entry in the layer, where 0.15.0 cleared it, and its last line reads `kept <file> in the layer until you drop it` where it read `cleared <file> from the layer`. Once the branch that carries the promote has merged, run `spoolway override drop <target>`, or the layer keeps shadowing the tracked file. Update scripts that match the old line. (#1328)
- Bare `spoolway` opens on the `DISPATCH` tab, where 0.15.0 opened on `QUEUE`, and the tab strip is `DISPATCH`, `QUEUE`, `ROUTINES`, `OVERRIDES`, `EVAL` outside home mode. A pty or tmux script that drove the queue tab from the start must press `→` first, and one that counts tabs must count the new one. (#1330, #1374)
- The STATE cell is the state word alone. A silent lane reads `● silent` where it read `● silent · <time>`, and a command step with no pane reads `● running` where it read `● running 9m 12s`. `spoolway queue list` no longer prints a run time for that step, because it has no TIME column. The board's TIME column still shows it. Update scripts that read the age from STATE. (#1348)
- A popup with exactly one answer draws no answer row and ends on `[enter] confirm   [esc] close`, and `enter` runs that answer. This covers the routine, pending task and plan delete popups, the issue tracking gate, and the restart, skip hook, unqueue and command-step pause popups. The queue tab's find is now search: the row reads `search:`, the key reads `[f] search`, and every search footer reads `[enter] search   [esc] cancel`. Update pty scripts that pick an answer row or match `find`. (#1329, #1376)
- The problem log keeps as many days as `housekeeping.retention_days` says, where it always kept 30. A project that sets `0` now keeps every line, and one that sets fewer days trims it sooner. A project that leaves the key out still keeps 30 days. (#1372)
- A failed command step's status line names its copy's absolute path under `~/.spoolway/logs/<project>/`, where it named the `commands/` path that archiving deletes. A lane given up on at the kill ceiling still names the `commands/` path. Update scripts that read the log path from the status line. (#1349)
- The eval tab's top border names its sections on the left, as `[eval]   directories   trials`, with the open one in brackets, where it read `eval · by pipeline · totals`. The grouping and view move to the right side, and the key line reads `[tab] section`. Update pty scripts that match the old title. (#1377)

### Features
- The overrides config section lists every config key under its table, with search and scrolling, and writes a typed value as its TOML type, so `5m` and `010` keep their text. A key no file sets is dimmed and reads `not set`, a key set to an empty value reads `empty`, and a key the list does not show is set with `w` or `config override --set`. (#1330, #1370, #1381)
- The overrides pipeline section lists agent and command fields under their own headers, with `N overridden` where the layer already sets a field. Its step picker opens the pipelines that already override the field, `[a] select all` selects every visible step, and every patch is built before any file is written. (#1331, #1375)
- The overrides active section lists every overridden file with its keys and why an ignored key is ignored. `o` offers `edit` first on every row, which opens a key's value field or a file in your editor, then `promote selected` and `delete selected`. Each delete and promote names every file and key in one confirm popup first. A promote writes into the checkout that holds the picked branch, or makes a worktree beside the checkout when none does. (#1333, #1334, #1380)
- `w` on the overrides tab opens the overrides folder in Finder, `explorer.exe` on WSL or `xdg-open`, and splits the board's herdr pane into the folder when no opener can start. (#1332)
- `config set` names one `override drop config.toml <key>` for each layer entry that shadows the value it just set, and `override drop <pipeline> description` and `task_template` now work. (#1328, #1333)
- The eval tab's right border label drops whole ` · ` parts behind `…` in a narrow terminal, keeping the grouping to the last. (#1378)
- A failed command step keeps one copy per failed run, named `<task> · <step> · <YYYY-MM-DDTHH-MM>.log`, and a second failure in the same minute adds ` · 2`. A copy that cannot be made is reported to the problem log, and the task still routes. (#1349)
- The shipped `spoolway-calibrate` skill reports one table per kind of fix, with evidence, risk and reward on each row, reads the problem log and the failed command logs, and no longer proposes permission changes. `spoolway-tasks` ends a cut on one fixed line and asks about a finding no task covers before it cuts. `spoolway-config` points agents at `config override --set`. Run `spoolway sync` to take them. (#1328, #1347, #1373)

### Fixes
- Leaving the Eval tab gives its memory back on glibc 2.39, where its load could leave about 30 MB resident in one arena. spoolway now holds glibc's mmap and trim thresholds at their starting values. (#1335)

### Platform and packaging
- The bundled model price table was refreshed from litellm.
- The upgrade suite runs a project the released 0.15.0 binary wrote through the new binary. (#1319)
- The nightly command-steps suite holds its last command step open until it has read the step's log, where archiving could delete the log first. (#1346)

### Upgrading
- Install or update with `npm install -g spoolway@0.16.0`, run it without installing via `npx spoolway@0.16.0`, install it with `brew install marvingygas/tap/spoolway`, or download it with `curl -fsSL https://github.com/marvingygas/spoolway/releases/download/v0.16.0/install.sh | sh`.
- The `spoolway` wrapper package selects one of six platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, linux-arm64-musl, darwin-arm64 and darwin-x64; the GitHub release carries four bare executables, `install.sh` and `SHA256SUMS`.
- Run `spoolway sync` in each project and commit what it writes, set `dispatch.autofocus_panes = true` if panes should still come forward, drop each promoted override once its branch merges, update pty scripts that drive the opening tab, one-answer popups, search or the eval title, and scripts that read STATE ages or the failed log path, and restart the dispatcher. The 0.15.0 to 0.16.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.16.0

## 0.15.0

### Highlights
- A running dispatcher takes pipeline and `config.toml` edits without a restart. `spoolway dispatch reload` or `u` on the dispatch tab asks it to load them between passes, and it refuses, changing nothing, when a task sits on a step the new files lack or a file does not load. The board draws a `Config changed:` line and offers `[u] update config` only while there is something to load, and a reload sets attended or unattended from `unattended.enabled`. (#1232, #1233, #1234, #1235, #1296, #1304)
- A gate names the outcome it holds: `gate:` takes `on_pass`, `on_fail` or `always`, and is allowed only on an agent step. A report a gate holds must carry a `--handoff`, which the held pane prints for the person who answers it. (#1280, #1281, #1284)
- The routines tab is where jobs live now, and the jobs tab is gone. A routine holds at most one job, which always runs the whole routine, and the tab's details pane shows that job's schedule, next and last firing above the routine's tasks. Its options menu offers `edit schedule`, `activate job` or `deactivate job`, and `delete routine`. (#1211, #1215, #1217, #1218, #1270, #1273, #1274, #1305)
- spoolway installs without npm: each release carries four static executables and a one-line `install.sh`, and a Homebrew tap installs it with `brew install marvingygas/tap/spoolway`. `spoolway update` upgrades a Homebrew copy through `brew upgrade`, and a binary npm did not install no longer checks npm for updates. (#1246, #1258, #1259, #1260, #1261, #1288, #1290)
- `dispatch.priority = "reserve"` keeps one slot for each group that has started away from groups that have never run, until the group's last task is archived, so its chain runs to the end without waiting for a lane to free up. The board footer counts the held slots, and NEXT names the group holding one. (#1206, #1214, #1216)

### Breaking changes and migration
- `dispatch.backend` is retired, and every run uses herdr. A `config.toml` that still sets it loads without a note, and `spoolway sync` drops the line. `spoolway config get` and `config set` refuse the key. A script that ran `spoolway config set dispatch.backend headless` must export `SPOOLWAY_TEST_BACKEND=headless` instead. (#1231)
- A step's `gate:` is `on_pass`, `on_fail` or `always`. `gate: true` still loads as `on_pass` and `gate: false` as no gate, and any other value is refused when the pipeline loads. `spoolway sync` rewrites `gate: true` to `gate: on_pass` in the tracked pipelines, the private pipelines and the override patches, and deletes `gate: false` outside an override patch. spoolway 0.14.1 and older refuse the new values, so once a repo is synced every machine and CI job that runs it needs this release. (#1280)
- A `gate:` on a step with `run:` is refused when the pipeline loads, by `spoolway pipeline check`, by `spoolway sync`, which leaves the file as it is, and by `pipeline override --set`. Delete the `gate:`, or move it to the agent step after the command. `spoolway queue add` and `spoolway task contract` refuse a `gate_at:` that names a command step. For a task already queued with one, `pipeline check` and `doctor` fail, the dispatcher parks a queued one on `paused`, and a running one carries on with the command's exit not held. The board's pause panel offers `pause when <step> finishes` only on a running agent step. (#1281)
- `spoolway queue route --json` and `spoolway pipeline show --json` print a step's `gate` as `"on_pass"`, `"on_fail"`, `"always"` or `null`, where 0.14.1 printed `true` or `false`. Update scripts that test it as a boolean. (#1280)
- A report a gate would hold is refused with exit 2 unless it carries at least one non-empty `--handoff`, and nothing is committed or recorded. Lanes are told this in their report contract. A script or stand-in agent that reports on a gated step must pass `--handoff "<what the person needs>"`. (#1284)
- spoolway no longer reads `~/.spoolway/editor.toml`. Every item that opens a task file in the terminal screens, and `spoolway config edit` and `config override`, run `$VISUAL`, else `$EDITOR`, else `vim`, where `config edit` fell back to `vi`. A program whose first word ends in `.exe` opens in its own window with Windows paths, which replaces the file's `window` key. Move your editor into `VISUAL` or `EDITOR` in your shell profile and delete `editor.toml`. (#1223, #1224)
- A job must name one whole top-level routine folder, and a routine may hold only one active job. A job that names a single task file, a subfolder or a missing routine never fires, and two active jobs on one routine both stop firing. The dispatcher names each once per matching minute, and `spoolway doctor` fails `routine is a whole routine folder` or `is the only job on its routine` with the fix. `spoolway jobs list` still shows such a job with its next firing time, so run `spoolway doctor` after upgrading and point each failing job at its routine folder. (#1211)
- The jobs tab is gone, so the tab strip is `DISPATCH`, `QUEUE`, `ROUTINES`, `EVAL`. A routine's options menu edits its job with `edit schedule`, switches it with `activate job` or `deactivate job`, where 0.14.1 said `pause` and `resume`, and deletes it only with `delete routine`. `activate job` is refused while another job on the routine is active. A job whose routine is gone gets its own row at the bottom of the routines list. `spoolway jobs list` writes `inactive` in NEXT and ends `<n> jobs, <m> active.` Update pty scripts that drive the jobs tab or match the old words. (#1218, #1270, #1273, #1305)
- In home mode, plan pages live in the workspace's `plans/` folder, which `spoolway config path` prints on a new `plans:` line, and a page left in a clone's `dispatchers/<name>/plans/` no longer shows on any screen. Run `spoolway sync` in each home-mode clone. It moves the clone's pages, rewrites `plan:` in its pending and queued tasks, and never overwrites a page already in the workspace. (#1187, #1193, #1213)
- A resume onto a step that does not declare `session: true` opens a fresh conversation with that step's prompt and a notice that the worktree is not clean, where 0.14.1 continued the old session. This covers a gate, a block and a park. Set `session: true` on a step whose conversation should carry on. (#1207)
- The terminal screens write their own text in lowercase, and so do the messages they share with CLI commands: `queue add` and resume refusals, lock errors, reload answers, dispatcher warnings and the `doctor` and `pipeline check` rows. `spoolway eval` ends on `total` or `average` where it printed `Total` or `Average`. Update scripts that match spoolway's messages by case. (#1305, #1306, #1307, #1308)
- The GitHub release carries four bare executables, `spoolway-linux-x64`, `spoolway-linux-arm64`, `spoolway-macos-arm64` and `spoolway-macos-x64`, with `install.sh` and `SHA256SUMS`, where 0.14.1 carried a `.tar.gz` per target. The Linux files are static and run on any distribution. A download from the release has no executable bit, so run `chmod +x` on it. Update scripts that fetch the archives by name. (#1258, #1259)
- A binary that npm did not install, such as one from `cargo install` or the standalone download, never checks for a newer release, and `spoolway update` on it prints its version and the install line and exits 0. Update such a copy by running its install line again. (#1246)

### Features
- `spoolway dispatch reload` exits 0 on `successfully loaded`, prints the whole refusal and exits 1 when the dispatcher refuses, and exits 1 with no request written when no dispatcher runs. A reload that turns unattended on restarts the spend window and is refused when `unattended.blocked_model` is blank, and `--attended` or `--unattended` hold only until the next reload. (#1232, #1233, #1234)
- A held report prints its held line and then each `--handoff` in order, and the held lane's contract says what holds it and how its handoffs are read. The report forms say what `--pass`, `--fail` and `--block` each claim. (#1282, #1284)
- A routine's details pane reads `schedule: none` without a job, and lists every job and what the dispatcher does with them when two share the routine. A job store that does not load shows its error in the pane and no longer keeps the tab from opening, and the stores reload while the tab sits idle. (#1215, #1270)
- `install.sh` downloads the file for the host from the release that stamped it, checks it against `SHA256SUMS`, and installs it to `~/.local/bin/spoolway` or `$SPOOLWAY_INSTALL_DIR`, leaving an existing copy untouched on any failure. (#1259)
- A Homebrew install is its own update channel: the daily check asks `brew info` and never runs `npm`, and `spoolway update` runs `brew update` under a 30-second bound, then `brew upgrade marvingygas/tap/spoolway`, and hands over to the new binary. (#1260, #1261)
- Pressing `enter` on the dispatch tab with tasks queued and no step running asks before it stops the dispatcher. Every exit of the board's dispatcher writes one line to the problem log, with the exit status and the last lines of its stderr when the board did not ask it to stop. (#1188, #1191)
- A running command step with no pane shows how long it has run in its STATE cell, such as `● running 9m 12s`. (#1209)
- Lanes are granted the plans folder with the new `{plans_dir}` placeholder, so they read their plan page and mockups without a permission prompt. In home mode a plan page stays on every clone's queue screen until a task in any clone names it. (#1193, #1205)
- `open plan` moves from a task's options menu to its group's, and opens every distinct plan page the group's tasks name. (#1289)
- The shipped `spoolway-plan` skill writes its pages where `config path`'s `plans:` line points, opens a page once and tells a revision to reload its tab, adds a `Reload` button, and heads a plan cut from a tracker item with its key and title. `spoolway-tasks` redraws a split no ballot drew instead of asking a confirm ballot, and `spoolway-config` writes the routine before the job. Run `spoolway sync` to take them. (#1208, #1212, #1253, #1254, #1255, #1256, #1257)
- The settings table at the top of `config.toml` lists key, values and meaning in plain English, without a default column, and `spoolway sync` rewrites it. (#1271, #1272)

### Fixes
- A chain-base mismatch holds only the task it concerns, where it stopped a fresh dispatcher from starting, and the check compares every dependency still in the queue and skips one that is done. (#1186, #1190)
- An idle lane kept from an earlier visit reads `queued` on the board and takes no slot in the footer, and the stop popup and `pause` no longer interrupt its task. (#1189)
- Resuming a task past a gate closes the idle lane on the step it goes to, so the dispatcher starts a fresh lane there instead of waiting on the old one. (#1192)
- A command run's pid file records its start time on macOS too, so a reused pid is no longer taken for the run and signalled. (#1194)

### Platform and packaging
- The bundled model price table was refreshed from litellm.
- A new npm package, `@spoolway/linux-arm64-musl`, joins the platform packages, and every Linux release file is checked to be statically linked before anything is published. (#1258)
- Each release writes `Formula/spoolway.rb` to the `marvingygas/homebrew-tap` repository and proves it with `brew install`, `brew test` and `brew audit --strict`, and the release check installs it with `brew` where `brew` is present. (#1288, #1290, #1295)
- The README lists every install route in one table, with an `Updating` table for `update`, `sync` and `whats-new`. (#1262, #1283, #1297)

### Upgrading
- Install or update with `npm install -g spoolway@0.15.0`, run it without installing via `npx spoolway@0.15.0`, install it with `brew install marvingygas/tap/spoolway`, or download it with `curl -fsSL https://github.com/marvingygas/spoolway/releases/download/v0.15.0/install.sh | sh`.
- The `spoolway` wrapper package selects one of six platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, linux-arm64-musl, darwin-arm64 and darwin-x64; the GitHub release carries four bare executables, `install.sh` and `SHA256SUMS`.
- Run `spoolway sync` in each project and each home-mode clone and commit what it writes, upgrade every machine and CI job that runs a synced repo, move each `gate:` off a command step, set `VISUAL` or `EDITOR` in place of `editor.toml`, clear what `spoolway doctor` fails for your jobs, update scripts that read `gate` in JSON, drive the jobs tab, match messages by case or fetch release archives, and restart the dispatcher. The 0.14.1 to 0.15.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.15.0

## 0.14.1

### Highlights
- The `Starting dispatcher` popup closes once the dispatcher's first pass is over, whatever that pass did. In 0.14.0 a first pass that started only a command step, or found nothing to claim, left the popup over the board. The dispatcher now writes its pid to a `first-pass` file in the project's home when that pass returns, failed or not, and a file left by an earlier run does not close a new popup. (#1161)
- A command step reads `◌ starting` on the board, with the step it is starting in STEP, from the moment the dispatcher decides to start it. In 0.14.0 it read `○ queued` and "waiting for a worker slot to free up" while its worktree was cut and its run began, because only an agent lane was marked as starting. That mark now also closes the `Starting dispatcher` popup, as an agent lane's does. (#1162)
- Leaving the Eval tab while its table is still loading gives that memory back to the system. In 0.14.0 the table was freed after both trims had run, so a tab left mid-load kept the whole table resident. (#1163)

### Platform and packaging
- The bundled model price table was refreshed from litellm.
- The nightly memory-budget suite leaves Eval only once a whole frame shows the load is over, where it counted three new frames that another tab's redraw could supply and failed at random on a slow runner. (#1163)

### Upgrading
- Install or update with `npm install -g spoolway@0.14.1`, or run it without installing via `npx spoolway@0.14.1`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64; the GitHub release carries one archive per platform and `SHA256SUMS`.
- No project changes are needed from 0.14.0. Restart the dispatcher to take the fixes.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.14.1

## 0.14.0

### Highlights
- A command step's `headless:` key is now `hide:`, which overrides `dispatch.hide_commands` in both directions, and a new project shows command steps in panes and keeps three of a task's lanes open. A task's herdr workspace opens only at its first shown step, so a hidden command no longer leaves an empty shell beside the lanes. (#1134, #1135, #1136, #1137, #1138, #1140)
- One slow hook no longer freezes every task in the project: a worktree cut and a job's `open` hook run beside the dispatcher's pass, a restarted dispatcher adopts the run already going, and `spoolway queue list` and the board show `cutting worktree` and `opening ticket` while they run. Tasks are cut from `origin`'s base branch, so unpushed commits on a local `main` stay out of every pull request. (#1154, #1157, #1158)
- spoolway no longer loses work around a lane: a lane never runs in the main checkout, teardown holds a task whose worktree is off its branch instead of committing there, an unmerged branch survives teardown in a repo with no remote, `spoolway stack` refuses to run outside its task's worktree, and every lane and command step runs the dispatcher's own `spoolway`. (#1108, #1141, #1142, #1143, #1145, #1148)
- A plan page no task names yet shows up: it is a row in the queue screen's groups pane that opens or deletes the page, and `spoolway group list` prints it as `<name>  0 open — plan <path>`. (#1106, #1111, #1112, #1114)
- The screen and the dispatcher do less work while nothing changes: usage is kept as running totals, a lane's transcript is read from where the last read stopped, an idle tick or pass reads no file and makes at most one herdr call, and freed memory goes back to the system on Linux. `spoolway eval` adds TURNS to every view and an experimental COMPLEXITY under `--by task`. (#1088, #1089, #1103, #1109, #1113, #1115, #1116, #1117)

### Breaking changes and migration
- A step's `headless:` key no longer loads, whatever its value. The pipeline is refused by name with ``step `<id>` declares `headless:` — the key is now `hide:` ``. `spoolway sync` renames `headless: true` to `hide: true` in the checkout's pipelines, the private pipelines and the override patches, and deletes `headless: false`, because `hide: false` forces a pane where `headless: false` only followed `dispatch.hide_commands`. A step that carries both keys, or a `headless:` written in flow style, is refused and left as it is. Where an override patch's `headless: false` overrode a tracked `headless: true`, the tracked `hide: true` now wins; set `hide: false` in the patch to keep the pane. `pipeline override --set <step>.headless=…` and `override promote` refuse the old key. Run `spoolway sync` and commit what it writes. (#1134, #1135, #1140)
- spoolway 0.13.0 and older refuse `hide:`, so once a repo is synced every machine and CI job that runs it needs this release, or its pipelines will not load. (#1134, #1135)
- A new project keeps three of a task's lanes open and shows its command steps in panes, where 0.13.0 kept five and ran commands with no pane. A project 0.13.0 set up or synced already has `visible_lanes = 5` and `hide_commands = true` written in `config.toml`, keeps them, and `sync` changes neither. Run `spoolway config set dispatch.visible_lanes 3` and `spoolway config set dispatch.hide_commands false` to take the new defaults. (#1137, #1138)
- `housekeeping.price_max_age_days` is retired, and `spoolway doctor` no longer notes an old price table. `spoolway sync` drops the key and names it among the retired settings it dropped. `spoolway config get` and `config set` refuse it as an unknown key, with a hint that `spoolway models` shows the table's age. Drop it from scripts that set it. (#1130)
- A task whose start point is its own `base:` is cut from `origin/<base>` after one fetch, where 0.13.0 cut it from the local branch. Push the commits a task should start from before you queue it. With no `origin`, or no base branch on it, the task is still cut from the local branch, and the startup warnings say so. A dependent task still starts from its parent's local `task/<id>` branch. (#1154)
- A lane never runs in the main checkout. When the main checkout has a task's branch out, the task's start fails with a message naming the branch and the checkout, where 0.13.0 ran the lane there and could commit your unsaved edits. Switch that checkout to another branch and resume the task. A task with no `worktree_path` on record is retried and then blocked, with a message saying to remove `workspace_id` from the task file. (#1108)
- Matching `[models]` rows combine value by value, where 0.13.0 let the most literal row hide every other. A row that sets one tier rate fills only that rate and keeps the price table's other tier rates, where 0.13.0 read them as $0. A bare model name matches a `vendor/name` form only when no row matches the full name, and a slot pool is keyed by the row that sets `slots`. Costs, `unattended.max_cost_usd`, slot caps and `compact_ctx` can change. Read the new `rows:` line in `spoolway models` and set a value on the row you mean it for. (#1147)
- Every `spoolway eval` lane view draws a TURNS column after BLOCKS, or TURNS/TASK under `--per-task`, and `--by task` draws an experimental COMPLEXITY column after WHEN. `--csv` and `--json` carry `turns` or `turns_per_task`, and `complexity` sits between `when` and `tasks` under `--by task`. CSV whole numbers now round a tie away from zero, so a value on .5 can differ by one. Update scripts that read an export by column position. (#1116, #1117)
- `spoolway queue list --json` lists an `opening ticket` row under `tasks` while a routine's `open` hook runs, for an id that has no task file yet. A script that reads `tasks` as task files should skip it. (#1157)
- `spoolway pipeline check` exits 1 and `spoolway doctor` fails a row when a queued task's `gate_at:` names a step its pipeline lacks, and the dispatcher parks such a task on `paused` before its first step, where 0.13.0 ran it past the gate to `done`. Both also fail two routine files that hold one task `id:`, which 0.13.0 ran as one routine and skipped one of their jobs. Change the `gate_at:` or give one routine an `id:` of its own. (#1152, #1156)
- `spoolway stack` exits 1 unless it runs in its task's own linked worktree on the task's `branch:`, read from `SPOOLWAY_WORKTREE` when that is set, where 0.13.0 rewrote and force-pushed whatever branch it ran on. Run it from the task's worktree, or move the step to `create-pr`. (#1145)
- Inside a lane's worktree, `override drop`, `pipeline override`, `prompt override`, `config override`, `pipeline copy` and `prompt copy` refuse and write nothing, where 0.13.0 let `override drop` delete the whole private layer. `sync` in a lane leaves the private layer alone. A lane refused by `config set`, `pipeline promote` or `override promote` is told to write the setting into its report, and no longer gets a `spoolway -C <main checkout>` line to run. Make those changes outside the lane. (#1110, #1148)

### Features
- A command step's `hide: false` gives it a pane while `dispatch.hide_commands` hides commands, and `hide: true` keeps it detached while they are shown; without `hide:` it follows the setting. `pipeline show` prints `hide=true` or `hide=false` for each command step. (#1134)
- `spoolway pipeline rename <old> <new>` renames a private pipeline and its skeleton and moves the queued, paused, blocked, hook-failed and done tasks, drafts and user jobs that name `<old>`. A private pipeline that shares a name with a tracked one now holds only the tasks queued on that name, where every task stopped; the board, `queue list` and `pipeline list` say how to settle it. (#1153)
- A dependent of a task closed with `resume --stage done` and no pull request is cut from, and opens against, the base the closed task started from, and `queue list` names the closed task that handed it on. (#1150)
- In an unattended run, the unblocker's prompt says clearing the block is its own job, and `--block` says an unblocker lane picks it up next instead of asking for a person. Attended runs keep the old text. `spoolway prompt contract` renders the mode `unattended.enabled` sets. (#1087)
- The popup shown while the issue hook runs reads `issue tracking` with a progress bar that fills as each task's ticket is created. (#1105)
- `spoolway models` prints a `rows:` line, and `--json` a `rows` key, when two or more `[models]` rows supply a model's values. (#1147)
- A task may carry `complexity`, a whole number from 1 to 100, as an experimental estimate. It is written onto every ledger row for the task, and `eval --by task --sort complexity` orders by it. (#1116)
- The shipped `spoolway-tasks` skill asks one confirm ballot with the whole breakdown before it writes tasks you picked away from the recommendation, and a note on that ballot such as `2 to impl` moves a task to another pipeline. `spoolway-calibrate` reads turns, versions and cost per complexity point, and the shipped skills name only commands the CLI has. Run `spoolway sync` to take them. (#1104, #1107, #1118, #1119)

### Fixes
- The unattended lap count sits on the command that keeps failing, and a passing command clears only its own count, so an unblocker can no longer loop a failing command for ever by stopping at another step. The status log names the lap, such as ``unblocker lap 2 of 3 on `build` ``. (#1144)
- A held unblocker pass resumes on the step it named with `--stage`, where it went to the origin step's `on_pass`, and a second unblocker is told the step the task really stopped at. (#1146)
- A task blocked on a step its pipeline no longer defines parks on `paused` and names the step, where its unblocker could only send it back to the entry and rerun every passed step. `spoolway restart` refuses it with the `resume --stage` line to use. (#1149)
- `spoolway pipeline check` run in a task's own worktree judges that branch's pipelines, so a live task on a pipeline the branch does not have yet is a warning and no longer fails the task's gate. The prompt lint reads `spoolway report.` at the end of a sentence as `spoolway report`. (#1155)
- `spoolway install` writes the skill folders of the checkout it runs in, where it always wrote the main checkout's, even from a linked worktree. (#1129)
- Trial arm ids skip a number held only by a fetched remote branch, so a new arm no longer blocks on an earlier arm's pushed branch, and the docs say a trial arm runs every step you leave in, `create-pr` included. (#1151)
- A plan page's `plan:` is kept in the archive index, so a finished plan is not listed as task-less. (#1106)
- The refusal for a retired `headless: false` names deleting it, where it said to write `hide: true` and would have hidden a command that ran in a pane. (#1159)

### Platform and packaging
- The bundled model price table was refreshed from litellm.
- On Linux with glibc, spoolway caps the number of memory pools at four and hands freed memory back to the system after an Eval load and a slow board reading. macOS and the musl build are unchanged. (#1103)
- A nightly end-to-end suite holds the screen and the dispatcher to a memory budget per lane and counts the processes an idle pass starts, so a change whose cost grows with history rather than lanes fails before release. (#1115)

### Upgrading
- Install or update with `npm install -g spoolway@0.14.0`, or run it without installing via `npx spoolway@0.14.0`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64; the GitHub release carries one archive per platform and `SHA256SUMS`.
- Run `spoolway sync` in each project and commit what it writes, upgrade every machine and CI job that runs a synced repo, set `visible_lanes` and `hide_commands` if you want the new defaults, push a task's base before queueing it, review `spoolway models` for merged rows, update scripts that read `eval` exports or `queue list --json`, clear what `spoolway doctor` fails, and restart the dispatcher. The 0.13.0 to 0.14.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.14.0

## 0.13.0

### Highlights
- The shipped pipelines end at a `create-pr` agent step, which pushes the branch and opens or updates one pull request with a plain-English summary of the diff. `spoolway stack` is deprecated, and `spoolway doctor` and `spoolway sync` name every step that still runs it. (#1037, #1043, #1047)
- A failing issue hook stops its task on a `hook_failed` stage of its own, with the hook's last output in `spoolway queue route`. `[r]` on the board reruns the hook, and `[k]` or `spoolway resume <task> --skip-hook` carries the task on without it. (#1038, #1048, #1051)
- A task cut from a plan page opens that page from the board: the `o` menu's new `open plan` item opens `plan:` in the default browser, chosen per platform, and the shipped planning skills write `plan:` whenever a page exists. (#1029, #1030, #1034, #1054, #1056)
- The queue screen's options menu deletes a pending task or group, along with every pending task that depends on it, and unqueuing a routine copy deletes the copy instead of leaving a draft behind. The board names a routine copy by its routine. (#1032, #1055, #1059, #1061, #1065, #1067)
- `spoolway eval` reads per task instead of per run, draws context as one average, exports exactly the table it draws, and counts only skills that really loaded. (#1033, #1039, #1058, #1063, #1068, #1069)

### Breaking changes and migration
- The shipped `default` and `bugfix` pipelines end at a `create-pr` agent step on the new `create-pr` prompt, where 0.12.0 ended at a `handover` command step running `spoolway stack`. `spoolway stack` still works but is deprecated and may be removed in a future release. `spoolway doctor`, `spoolway sync` and `sync --dry-run` note ``Still run by: <pipeline> · <step>`` for every step that runs it. `sync` changes no pipeline step, so an existing project keeps its `handover` step until you change it. Run `spoolway init` to add the missing `create-pr` prompt, then replace each `handover` step with an agent step on `prompt: create-pr` and give it a model. The new step spends an agent turn where `handover` ran without a model. (#1037, #1043, #1047)
- A failing `queued`, `started` or `done` issue hook moves its task to the new `hook_failed` stage, where 0.12.0 paused it. `spoolway queue list --json` writes `state: "hook_failed"` for such a task, not `"paused"`, and moving there sets off no `paused` hook event. A script that finds held tasks should match `hook_failed` too. A task 0.12.0 paused on a hook is read as `hook_failed`. `spoolway resume <task>` reruns the hook as before. (#1038)
- The shipped `github.sh` and `jira.sh` hooks close a task's ticket at `done` when its branch has no pull request, where 0.12.0's failed and stopped the task. `github.sh` comments and closes the issue, and the group issue on the group's last task. `jira.sh` moves the Sub-task, and the Story on the group's last task, to a new `status_done` status, `Done` by default. `spoolway sync` does not rewrite hooks. Run `spoolway sync --replace .spoolway/hooks/github.sh` or `.spoolway/hooks/jira.sh`, re-apply your own edits from the `.bak` file it saves, and set `status_done` to your Jira workflow's name. (#1031, #1041)
- `spoolway eval --per-run` is now `--per-task`, and the old flag exits 2 naming the new one. The lanes table counts `TASKS` and `X/TASK` where 0.12.0 counted `RUNS` and `X/RUN`. In `--csv`, `--json` and `--sort`, `runs` is `tasks` and every `*_per_run` key is `*_per_task`. `CTX PEAK AVG` is now `CTX AVG`, and `ctx_peak_avg_tokens` and `ctx_peak_avg_pct` are `ctx_avg_tokens` and `ctx_avg_pct`. `CTX PEAK` is drawn only under `--by task`. The command steps table keeps `RUNS`. Rename the flag and keys in scripts and spreadsheets, and run `spoolway sync` so the shipped `spoolway-calibrate` skill stops calling `--per-run`. (#1058, #1063, #1068)
- `spoolway eval --csv` and `--json` export only the columns the chosen view draws, in drawn order, where 0.12.0 exported totals and per-run figures together. Every row starts with `project`, and a `run` column follows it under `--by task`. `by`, `lanes`, `unpriced` and undrawn columns are dropped, and the closing row is labelled `total` or `average`. Add `--per-task` to export the per-task figures. `--sort by` is refused. The screen's `[e]` writes `eval-by-<by>-<view>-<stamp>.csv`, where 0.12.0 wrote `eval-by-<by>-<stamp>.csv`. Update anything that reads an export or matches its file name. (#1069)
- Unqueuing a routine copy deletes it, where 0.12.0 turned it into a pending draft such as `nightly-3.md`. The routine itself stays, ready to queue again. This holds for the board's `unqueue`, `spoolway queue unqueue <id>`, `--all` and `--force` on a started copy, and the command prints ``deleted `<id>`, a copy of the routine in <path>`` in place of ``unqueued `<id>` → <path>``. A copy whose routine file is gone still goes to pending. Update scripts that expect the draft or parse the old line. (#1059, #1061, #1067)
- `spoolway init` and `spoolway sync` write every `[dispatch]` key into `config.toml`, defaults included, where 0.12.0 left a key out while it held its default. The first `sync` adds `priority`, `lane_child_ceiling`, `visible_lanes`, `hide_commands` and `lane_layout` and names each one it adds. No value changes. Commit what `sync` writes. (#1036, #1045)

### Features
- The shipped `create-pr` prompt commits anything left, pushes the branch as it is, titles the pull request after the task with its ticket key in front, and updates a pull request already open for the branch instead of opening a second. It never squashes, rebases, force-pushes or merges. `spoolway doctor` checks `gh` for a `create-pr` step as it does for `spoolway stack`. (#1037)
- A `hook_failed` row on the board reads `● hook failed` with `[r] rerun hook  [k] skip hook`, and `k` asks before it skips. Skipping a `done` hook archives the task and leaves its ticket as it was; skipping a `queued` or `started` hook starts the task on its entry step. `spoolway queue route` prints the hook's last output and both ways on, and `queue route --json` carries it in a `hook` field. (#1038, #1048, #1051)
- The `o` menu's `open` item is now `open task` on the board and the queue screen, and `open plan` sits under it when the task names a `plan:`. It opens the page with `open` on macOS, `wslview` or `explorer.exe` on WSL and `xdg-open` on other Linux, and names the tool to install when none is there. The shipped planning skills pick the opener the same way. (#1029, #1030, #1034)
- The shipped `spoolway-plan` and `spoolway-tasks` skills write `source:` only for a tracker URL and `plan:` for the plan page's path, with or without an issue, and the task skeleton and field help say the same. A task that already holds a page path in `source:` still loads. (#1029, #1054, #1056)
- `delete` on the queue screen's options menu removes a pending task, or a group's pending tasks, together with every pending task that depends on one of them in any group. The popup lists them first, and nothing is deleted when the pending tasks changed after it opened. (#1055, #1065)
- The board's RECENT and its popup titles name a routine copy by its routine, such as `release-spoolway` for `release-spoolway-8`, and RECENT keeps one line per routine. The unqueue panel says a routine copy is deleted and where its routine stays. (#1032, #1067)
- `spoolway sync` and `sync --dry-run` name each setting a `config.toml` rewrite adds, and the update panel shows them under the `config.toml` row. (#1045)
- `spoolway eval --per-task` works beside `--csv` and `--json`, and the shipped `spoolway-calibrate` skill reads `--by step --per-task` and a task's own peak under `--by task`. (#1068, #1069)

### Fixes
- `spoolway eval`'s `SKILL` column and `skill` filter count a skill only when it loaded from a folder, so built-in commands, bundled Claude Code skills, Skill calls that never loaded, and skill names quoted in tool output no longer appear. (#1033, #1039)
- The queue screen's key line keeps one order when `tab` switches between the tasks and groups panes. (#1060)
- A missing `wslpath` is reported as not on `PATH`, with the fix, when spoolway opens a file on WSL. (#1030)

### Platform and packaging
- The bundled model price table was refreshed from litellm.

### Upgrading
- Install or update with `npm install -g spoolway@0.13.0`, or run it without installing via `npx spoolway@0.13.0`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64; the GitHub release carries one archive per platform and `SHA256SUMS`.
- Run `spoolway sync` in each project and commit what it writes, run `spoolway sync --replace` on a tracker hook you use, replace each `handover` step with a `create-pr` agent step, update scripts that read `eval` exports, `--per-run` or held tasks' `state`, work through the breaking changes above, and restart the dispatcher. The 0.12.0 to 0.13.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.13.0

## 0.12.0

### Highlights
- A task's lanes are easier to follow in herdr: every agent lane is named after its step and a short task tag, such as `review-spec-5f2`, a task keeps only its five newest lanes open, command steps run without a pane, and `dispatch.lane_layout = "tabs"` opens each step in a tab of its own. `dispatch.visible_lanes` and `dispatch.hide_commands` set the first two. (#986, #992, #994, #995, #997)
- A stuck task is quicker to move by hand: `spoolway restart` and the board's `restart` work on a task standing on a command step, `restart --step <step>` restarts only the step you looked at, the resume popup ends with a `done` row that closes a blocked or paused task, and resuming after a gate caught a `--fail` goes down `on_fail`. (#981, #987, #1003, #1013)
- Issue tracking stops hanging and stops failing late: a hook's `# spoolway-login:` line lets `spoolway doctor` check the tracker login and lets queueing offer to go on without tracking when the login has lapsed, and every issue hook and every git hook spoolway sets off is stopped at a fixed time limit. (#978, #983, #1010)
- `first:` and `last:` work on agent steps, `last:` still runs once in a chain that mixes pipelines, and `serial: true` holds one run of a command step at a time across every pipeline. (#970, #971, #1023)
- More mistakes are caught before they cost a run: `queue add` refuses misspelt contract keys, unfilled skeleton placeholders, ids already in use, ids with a leftover worktree or branch, and a `gate_at:` on a step the task walks past, and `spoolway doctor` fails hook scripts with CRLF line endings or no exec bit, prompt paths that leave the prompts directory, and missing task templates. (#1000, #1007, #1012, #1015, #1021, #1023)

### Breaking changes and migration
- A model with no `prompt_cache_ttl` has no age limit on resuming a session, where 0.11.0 held every model not marked `local` to five minutes. A hosted lane now resumes a session however cold its prompt cache is. `spoolway doctor` and the warnings before dispatching note ``models.'claude-*'.prompt_cache_ttl is not set; set it to your provider's cache TTL (highly recommended)``, and `spoolway sync` writes a commented `[models."claude-*"]` or `[models."gpt-*"]` example into `config.toml`. Run `spoolway config set 'models."claude-*".prompt_cache_ttl' 5m` to keep 0.11.0's limit, or set your provider's own. `local` no longer changes the limit, and `prompt_cache_ttl = ""` loads as unset. (#982, #989, #991, #1001)
- A task keeps its five newest lanes open, and each new agent step closes the oldest finished ones, where 0.11.0 kept every finished lane until the task was done. `dispatch.keep_finished_lanes` is retired: a value in the file loads as `dispatch.visible_lanes` with a note naming `spoolway sync`, which rewrites it, and `spoolway config get` and `set` refuse the old key. Run `spoolway config set dispatch.visible_lanes all` to keep every lane. (#986)
- A command step runs without a pane, where 0.11.0 gave each run a pane of its own that closed when it exited. Its output is still written to `commands/<task> · <step>.log` in the project home. `spoolway config set dispatch.hide_commands false` gives every command a pane again, kept open after it exits and counted against `visible_lanes`. Update any script that looks for a command step's pane. (#992)
- An agent lane's herdr name is `<step>-<tag>`, where 0.11.0 used `<task>__<step>`, or an `l<hex>` alias when that was too long. The tag is three hex characters of a hash of the task id, or of the routine name, and grows to four or five when a live agent holds the name. Lanes started by 0.11.0 are still found. A `lane_aliases.json` that does not parse is now an error naming the file, where 0.11.0 ignored it. Update scripts that call `herdr agent` with a lane's old name. (#997)
- A pipeline step id may be at most 26 characters, where 0.11.0 allowed 64. A lane's herdr name is its step plus a short task tag, and herdr refuses a name past 32 characters. `spoolway pipeline check`, `spoolway doctor` and the dispatcher refuse a longer one with ``step id `<id>` is <n> characters long, and the limit is 26``. Rename every step id longer than 26 characters; the shipped pipelines' longest is 15. (#996)
- Resuming a task whose gate caught an agent step's `--fail` sends it down that step's `on_fail`, or to `blocked` when it has none, where 0.11.0 sent it on down `on_pass` as if it had passed. On the board, `r` then `enter` on a failed `review` now goes back to `implement`; the `on_pass` step is still in the resume popup, one key down. A plain `spoolway resume <task>` follows the same route. A caught pass and a caught block resume as before. (#1013)
- Every issue hook and every git hook spoolway sets off has a fixed time limit, where 0.11.0 waited for ever: 1 minute for `fetch` and `open`, 10 minutes for the lifecycle events, and 10 minutes for a `post-checkout` hook during a worktree cut and the commit hooks on the leftover-work commit at `done`. A hook past its limit is stopped with its whole process group: a lifecycle event pauses its task, `open` fails the `queue add` and queues nothing, and a hung `post-checkout` fails the cut. No key changes the limits; make a slow hook return sooner. (#1010)
- Once a hook declares `# spoolway-login:`, a queue add with no terminal, as a job firing is, queues a batch whose login has lapsed with `tracking: off`, where 0.11.0's failing `open` hook refused the whole batch. The shipped `jira.sh` and `github.sh` declare it, but `spoolway sync` does not rewrite a project's hooks, so `spoolway doctor` notes a hook that declares `# spoolway-requires:` tools and no login line. Add the line by hand, or run `spoolway sync --replace .spoolway/hooks/<hook>.sh`. (#978, #983)
- `spoolway queue add`, the queue screen, `spoolway task contract --from` and trials refuse more task files, where 0.11.0 queued them: a key that differs from a contract key only by case or `-`, such as `gate-at:` or `Stage:`, which 0.11.0 kept as metadata and ignored; a section that still holds the skeleton's `[[…]]` placeholder text; an id another queue file holds, or the name of a routine; an id whose `task/<id>` branch or worktree is still on disk; and a `gate_at:` on a step the task will walk past. Each refusal names its fix. A duplicate queue file is skipped by the dispatcher, and a queue file whose id is already archived is skipped. (#1000, #1007, #1012, #1021, #1023)
- `spoolway queue show`, `spoolway prompt show`, `spoolway whats-new` and `spoolway queue add --from` refuse `--json` and exit 1 with `` `spoolway <command>` has no JSON form, so `--json` cannot apply to it ``, where 0.11.0 printed its text and exited 0. Drop `--json` from scripts that call them. (#1021)
- On a paused row, or a blocked row no unblocker is working, `spoolway queue list` and the board name the step the task stopped at, and `queue list --json` writes that step in `stage`, where 0.11.0 wrote `paused` or `blocked`. A script that finds paused or blocked tasks should match `state`, not `stage`. A task naming a missing pipeline gets an `unknown` row, and `queue list` exits 0 where 0.11.0 exited 1. (#973, #1020)
- A dispatcher stops at its next pass once `dispatch.pid` is deleted or names another dispatcher, where 0.11.0 carried on beside a second one. With a `jobs.toml` that does not parse, `spoolway dispatch` keeps running and names the error every pass, where 0.11.0 exited 3 on an empty queue. In a home-mode workspace a project job fires once per workspace, not once per clone. (#999, #1016)
- A worktree deleted while a step runs blocks the task, and a `--pass` or `--fail` from that lane is read as `--block`, where 0.11.0 cut a fresh worktree and routed the lost result. When spoolway cannot remove a worktree, its advice is now a `chmod`, `rm` and `git worktree prune` line in place of `git worktree remove --force --force <path>`. (#1019)
- Inside a linked worktree with its own `.spoolway/` on a branch, `spoolway config set`, `spoolway override promote` and `spoolway pipeline promote` write that worktree's files, where 0.11.0 refused in every linked worktree. The main checkout and the dispatcher keep their own copy until the branch merges, so a promoted override or pipeline stops applying there at once. (#974, #979)
- `spoolway config set dispatch.lane_child_ceiling 0` and `dispatch.lane_quiet 0` exit 1 and write nothing, where 0.11.0 saved `0s`. Zero does not mean off for either: a ceiling of 0 s escalates a lane at the first pass that sees a child process. A zero already in the file now fails `spoolway doctor`. Set a duration such as `1h` for the ceiling or `15m` for the quiet time. (#1014)
- 0.11.0's `spoolway config set 'models."<glob>".<key>'` wrote a table named with the quote marks, such as `[models.'"claude-*"']`, which matches no model. This release writes and reads `[models."claude-*"]`, and leaves such a table as it is, so its values still apply to nothing. Rename every `[models.'"<glob>"']` table in `config.toml` to `[models."<glob>"]`. (#1014)
- `spoolway doctor` fails more settings that will break a run: a hand-written `compact_ctx` outside 1 to 100, an `agents.<kind>.permission_mode` the agent does not accept, a zero `lane_child_ceiling` or `lane_quiet`, a hook script with CRLF line endings or no exec bit, a step `prompt:` that starts with `/` or holds `..`, a missing `task_template:`, a queued task named like a routine, duplicate queue ids, a job whose routine cannot be queued, and a deleted task's leftover worktree or branch. The dispatcher refuses a step with a bad `compact_ctx` or permission mode, where 0.11.0 started its lane. (#1000, #1005, #1014, #1015, #1016, #1021)
- A `[models]` row that sets its own base rates keeps the price table's `above_<N>k_tokens` tier unless it writes its own, where 0.11.0 billed large turns at the base rate, so `spoolway eval`, cost totals and `unattended.max_cost_usd` read higher. A lane on a model with no `compact_ctx` no longer inherits a `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` exported in the dispatcher's shell; set `compact_ctx` on the model instead. (#1005, #1017)
- In a chain that mixes pipelines, a `last:` step is skipped only when an open task above it runs its own `last:` step, where 0.11.0 skipped it for the whole chain. A suite such as a final test run may now run once where it did not before. (#1023)

### Features
- `first:` and `last:` work on agent steps: only a chain's root, or its top, starts a lane there, and the rest walk past to `on_pass`. A task is never walked past a step while its own lane or command is still working there. (#971)
- `serial: true` holds one run of a command step at a time across every pipeline that has a step of that id, and the board and `spoolway queue list` show `serial: after <task>` while a task waits. (#970)
- `spoolway restart <task>` restarts a task running, paused on or blocked off a command step: it stops the command's process group and runs the step again from the start. The board's options menu offers `restart` on those rows. `spoolway restart <task> --step <step>` restarts nothing when the task has moved on, and names the step it is on now. (#981, #987, #1003)
- A stuck task can be closed by hand: the board's resume popup ends with a `done` row for a blocked or paused task, and `spoolway resume <task> --stage done` does the same. The task goes to `done`, the output and the Status Log name every step it skipped, with `-m` as the log line's Note, and a lane still working on it is stopped first. It is then torn down and archived, and the tasks that depend on it go on. An unblocker lane cannot close a task. (#1013)
- `dispatch.lane_layout = "tabs"` opens each agent step, and each shown command step, in a background tab of the task's workspace named after the step. A new workspace's first pane goes to the first step that shows one, so no empty shell is left beside the lanes. (#994, #995)
- A hook's `# spoolway-login: <command>` line lets `spoolway doctor` run that command with a 15-second limit and fail a lapsed login with the command that logs in again. Queueing runs it too, and offers `queue anyway, without issue tracking` when it fails. (#978, #983)
- The shipped task skeletons carry a `## Risks` section, the `spoolway-tasks` skill writes each task's risks with a mitigation, and the shipped implementer and reviewer prompts treat a listed mitigation as part of the work. Run `spoolway sync` to take the skills; prompts and skeletons change only with `spoolway sync --replace <path>`. (#972, #975, #977)
- The board's wordmark spool turns whenever a dispatcher is running. (#985)

### Fixes
- An unattended unblocker that answers `--pass --stage <step>` can no longer loop a failing command for ever: the lap count watches the command, so the task parks on `paused` after the third lap whatever route the unblocker took back to it. (#1002)
- A plain `spoolway restart` of a task held on `blocked` keeps the step it stopped at, where it fell back to the pipeline's entry step and ran passed steps again. (#1003)
- `spoolway config set` changes only the value it is given: a file saved with CRLF line endings stays CRLF and one line changes, a comment trailing the line survives, a value set to what it already holds is left as written, and a key of an inline `[models]` row is updated inside the row. A hand-written `compact_ctx` out of range no longer makes every other `config set` fail. (#1005, #1014)
- `spoolway sync`, `spoolway override promote` and `spoolway init --tracker` take the same edit lock as `config set`, so two edits at once no longer lose one, and an override that sets `session_reuse_ctx` and `session_blocked_ctx` as a valid pair applies both. (#1009)
- `spoolway doctor` and `spoolway pipeline check` judge the `blocked` step's compaction pairing and unblocker prompt only while unattended runs are on, so an attended project is no longer failed for a step nothing staffs. `spoolway config set` warns when an unattended pairing blocks before it compacts or its prompt is missing. (#1017)
- A pipeline file or override patch that starts with a UTF-8 byte order mark loads, `queue add --from <dir>` skips editor dotfiles and broken links, and `spoolway task edit --section` keeps a `##` line inside a code fence in its section and refuses a fence that never closes. (#1012)
- A job fires once per window even when `jobs.state.json` cannot be written, and a failed firing is recorded for its minute instead of opening tickets again every pass. (#1016)
- A lane sent back by a failing command step is told which command failed and where its log is, and an unblocker is told whether the step blocked, failed or never reported. A headless step revisited while its old lane finishes a turn waits for it instead of failing to launch. (#1018)
- Teardown makes read-only folders writable before it deletes a worktree, so a read-only build cache no longer holds a task on `done`, and the stop line counts only live lanes. (#1019)
- `spoolway queue list` names a `depends_on` id that is not a task, and the dispatcher says so every pass, where the task waited on it for ever. A failed command step waiting for a slot shows where its failure goes. (#1020)
- `spoolway prompt contract --task <id>` works for a queued or paused task without `--step`, and a failed `open` hook no longer writes `ticket:` into files outside `pending/`. (#1021)
- `unattended.max_cost_usd` and `unattended.max_output_tokens` count lanes that finished earlier in the same pass, so the pass that crosses a ceiling starts no more lanes. (#1022)
- A step whose kind changed across a dispatcher restart no longer runs twice. (#1023)

### Platform and packaging
- The bundled model price table was refreshed from litellm.

### Upgrading
- Install or update with `npm install -g spoolway@0.12.0`, or run it without installing via `npx spoolway@0.12.0`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64; the GitHub release carries one archive per platform and `SHA256SUMS`.
- Run `spoolway sync` in each project and commit what it writes, set `prompt_cache_ttl` for your hosted models, rename any step id past 26 characters and any `[models.'"<glob>"']` table, read the notes and failures `spoolway doctor` prints, work through the breaking changes above, and restart the dispatcher. The 0.11.0 to 0.12.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.12.0

## 0.11.0

### Highlights
- A routine runs one copy at a time and reads by its own name: queueing it while a copy is still in the queue is refused with the step that copy is at, a job skips its window instead, and the board, the `queued` popup, the lane, its herdr workspace and `spoolway eval --by task` all show the routine's name where they showed a numbered id. (#929, #934, #942, #945)
- Issue tracking can be turned off per group: on the queue screen and the routines tab, `enter` opens a checklist of the batch's groups, and a ticked group queues with `tracking: off` while every other group opens its tickets. `spoolway queue add --no-tracking <group>` does the same from a shell, and a task that sets `tracking: off` never reaches the `open` hook. (#930, #939, #941, #943)
- A `background: true` command step is a sidecar with no verdict: its exit never moves the task, a task reaching `done` archives without waiting for it, and a run that exits non-zero or hits its `timeout:` leaves one line in the task's `## Status Log`. (#957, #958)
- An older spoolway can no longer downgrade what a newer one wrote, file by file: `sync`, `init` and `install` keep a file equal to this spoolway's copy, rewrite one equal to an older shipped copy, and refuse one that matches no shipped copy, naming the `spoolway sync --replace <path>` that takes this spoolway's copy. (#954, #962, #965)
- The board's `open` runs the editor you name once per machine in `~/.spoolway/editor.toml`: a Windows `.exe` editor on WSL gets the Windows form of the path and opens in its own window, a refusal shows in a popup with the fix, and `spoolway doctor -v` names the editor `open` will run. (#955, #960, #964)

### Breaking changes and migration
- A `background: true` step that declares `on_fail` no longer loads, where 0.10.0 sent the task there on a late failure and held it on `done` until the check ended. `spoolway pipeline check`, `spoolway doctor`, the dispatcher and `spoolway sync` refuse it with ``step `<id>` runs in the background but declares `on_fail` ``, and name both fixes: delete `on_fail:` to keep the step a sidecar, or delete `background:` to make it a check the task waits for. A task no longer waits on `done` for a background run, the NEXT reason `waiting on background <step>` and the recent move `failed <step> in the background, moved to <step>` are gone, and a run still going is stopped when its task is cleaned up. (#957, #958)
- `spoolway sync` no longer overwrites a skill file, a pipeline key block or a `config.toml` settings reference that matches no copy spoolway has shipped. 0.10.0 replaced a hand-edited key block and always rewrote skill files; such a file is now refused, left as it is, and listed by `spoolway doctor` on a line of its own. `init` and `install` write no skill file when any of them is refused, `--force` included, and `init` then writes none of its scaffold either. Run `spoolway sync --replace <path>` for each refused file, which now also takes a project or user-level skill file, a pipeline file, whose key block alone is swapped, and `config.toml`, whose values are kept. (#954, #962)
- The version marker is retired. `spoolway sync`, `init` and `install` delete `.spoolway/spoolway-version`, and `.spoolway-version` in each user skills folder, and list each as `removed`. Commit the deletion. 0.10.0 refuses to write over newer files only by that marker, so once it is gone a 0.10.0 binary overwrites skill files this release wrote and writes the marker again. Upgrade every machine and CI job that runs `sync`, `init` or `install`. (#965)
- When issue tracking is on, the queue screen's and the routines tab's question is a checklist of groups headed `Deactivate issue tracking for selected groups:`, with nothing ticked. The `create and queue` and `queue only` rows are gone: `enter` alone opens every ticket, and `a` then `enter` queues the whole batch with `tracking: off`. While the hook runs the popup reads `running the hook: <n> of <total> tasks`, and the `queued` popup opens on `Hook executed successfully`, in place of the `opening issues` and `issues created` popups and their per-ticket rows. Update any pty or tmux script that answers or reads these popups. (#939, #941)
- `spoolway queue add` calls no `open` hook for a task that sets `tracking: off`, where 0.10.0 called it and refused the whole batch when it failed. A group whose tasks all set `tracking: off` needs no `group_description:`, and gets no `issue_tracking.key_in_names` prefix, so its branches read `task/<id>`. (#930, #939)
- A routine runs one copy at a time. Queueing a routine from the routines tab is refused while any task in the queue, paused and blocked ones included, carries its name in `routine:` or as its id, and a job skips its window with ``job <name> · due now · skipped, <routine> is still in the queue, at step <step>``. Let the copy finish, or resume, restart or unqueue it, before you queue the routine again. A routine is also refused while any file in the queue does not parse. (#934)
- `routine:` is set by spoolway on every queued copy of a routine, so `spoolway queue add` refuses a task file that sets it with ``sets `routine:`, which spoolway sets on every task itself — remove it from the task``. Rename the key in task files that used it for their own metadata. (#929)
- A copy of a routine is shown by the routine's name on the board and in the `queued` popup, and the board draws only a routine group's live copies. Its lane is named `<routine> · <step>`, its herdr workspace `spoolway/<routine>`, its tab `<routine>`, and its system prompt file `system-prompts/<routine> · <step>.md`. `spoolway lane` takes either name while the copy is in the queue, and `spoolway queue list` still prints the numbered id. Update scripts that find a routine copy's pane, workspace or system prompt by its numbered id. (#929, #942)
- `spoolway eval --by task` labels each run of a routine copy by its routine, sorts rows newest start first, and writes WHEN as the run's start, `YYYY-MM-DD HH:MM` in local time, where 0.10.0 wrote the date alone. `--json` and `--csv` carry the same label in `task` and the same time in `when`, and `--task` still matches the task id. `usage.jsonl` lines for a routine copy gain a `routine` key. Update scripts that parse `when` as a date. (#945)
- The board's `open` reads `~/.spoolway/editor.toml` before `$VISUAL` and `$EDITOR`, and with none of them set it runs `vim`, where 0.10.0 ran `vi`. `spoolway config edit` and `spoolway config override` keep `$VISUAL`, `$EDITOR`, then `vi`, and ignore `editor.toml`. (#955, #960)

### Features
- `spoolway doctor` lists each file `sync` refuses on a line of its own and leaves it out of the count of files that are behind; under `-v` an `editor` row names the program `open` runs, where it came from, and whether it opens its own window. (#962, #964)
- The shipped `spoolway-config` skill edits a pipeline, prompt or setting in place on a private setup, in home mode or under `local/`, instead of making an override of it. Run `spoolway sync` to install it. (#951)

### Fixes
- A worktree cut whose `git fetch` hangs on its transport gives up within its bound and stops the fetch, and unrelated tasks start in the meantime. Each question to `origin` about a remote-only base gives up after 10 seconds: `spoolway dispatch` then starts and holds only that task, saying `origin` could not be asked, where 0.10.0 hung on a hung `origin` and refused an offline one as if the branch did not exist. (#933)
- An unblocker lane that was mid-turn when a resume was refused can still report, and its report moves the task on instead of leaving it on `blocked`. (#944)
- The eval tab's cursor stops at the table's last row, and keys typed faster than it draws are applied in order in one frame, so holding `↓` no longer keeps it moving after you let go. (#936)
- The eval tab opens and rereads faster: it walks the claude and pi transcript stores once per read, prices every model once, and rebuilds the table only when its data changes. (#928, #931)

### Platform and packaging
- The bundled model price table was refreshed from litellm.

### Upgrading
- Install or update with `npm install -g spoolway@0.11.0`, or run it without installing via `npx spoolway@0.11.0`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64; the GitHub release carries one archive per platform and `SHA256SUMS`.
- Upgrade every machine and CI job that reads the project, then run `spoolway sync` in each project and commit the deleted `.spoolway/spoolway-version`. Fix every background step with `on_fail`, run `spoolway sync --replace` for each file it refuses, read the notes and failures `spoolway doctor` prints, work through the breaking changes above, and restart the dispatcher. The 0.10.0 to 0.11.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.11.0

## 0.10.0

### Highlights
- Every screen asks the same way: a row's actions sit behind `o`, in a menu that lists only what that row can do right now, on the board, the queue screen, the routines tab and the jobs screen, and every question popup lists its answers as rows you pick with `↑`, `↓` and `enter`, with `esc` to close. The key lines keep only screen-wide keys. (#912, #913, #915, #916)
- A crash, a kill or `wsl --shutdown` leaves less behind: a worktree cut or removal a killed dispatcher left half done is finished on restart instead of being committed as thousands of deletions, lanes and the dispatcher keep running on the last good config when `config.toml` breaks or goes missing, a command step's processes never run twice side by side or outlive their task, and a slow `git fetch` no longer freezes a dispatcher pass. (#859, #861, #879, #892, #904)
- Unattended runs wait on a person less and loop less: a lane that goes silent after a reminder, as at a usage limit, is reminded again and shown on the board as `● silent · <time>` instead of being escalated, the unblocker pauses only for a cause outside spoolway, a gated command step runs again after the unblocker passes it, and a command that fails after three unblocker passes parks on `paused` instead of going round for ever. (#857, #874, #901, #908, #909, #910)
- `spoolway eval` counts command steps: every gate and suite run, with its timeouts and kills, lands in a `Command steps` table with `RUNS`, `PASS`, `BLOCKS` and `TIME`, short lanes no longer read `0s`, a headless lane keeps its verdict, and `--all` keeps projects with a shared name apart. (#858, #868, #876, #883)
- An older spoolway no longer silently downgrades what a newer one wrote: `sync`, `init` and `install` stamp their version in the project and each user skills folder, and an older binary refuses to write over them and names the version to install. (#878)

### Breaking changes and migration
- The row keys moved into the options menu. On the board, `o` then `open`, `pause`, `restart` or `unqueue` replaces `o`, `p`, `s` and `u`, `U` is gone in favour of `spoolway queue unqueue --all`, and `r` works only on a resumable row. On the queue screen, `open` and `gate` replace `o` and `g` in the tasks pane, and `trial` and `save as routine` replace `t` and `s` in the groups pane only. On the routines tab, `new job` and `delete` replace `n` and `x`. On the jobs screen, `edit`, `pause` or `resume`, and `delete` replace `e`, `space` and `x`. Popups no longer take letter answers, so `s`, `i`, `x`, `n` and `g` do nothing there, and `space` no longer sets a gate. A script that drives these screens through a pty or tmux, such as one that answers `spoolway dispatch`'s start gate with `x`, must pick the row instead. `spoolway queue pause` on a running command step now ends its refusal with ``or pick `pause` from the board's options menu to choose interactively``. (#912, #913, #915, #916)
- A job whose routine tasks set no `base:` no longer fires, where 0.9.0 cut them from whatever branch the main checkout had out. Each due minute the dispatcher says ``job <name>: `<task>` sets no `base:`, and the job has no `base` key.`` and queues nothing. Add `base = "<branch>"` to every `[jobs.<name>]` table, or `base:` to every routine task. `spoolway doctor` fails a `base` that names no branch. 0.9.0 refuses a job table with `base`, so upgrade every machine that runs a dispatcher on the project before you add it to `.spoolway/jobs.toml`. (#906)
- `spoolway sync`, `init` and `install` write `.spoolway/spoolway-version`, and `.spoolway-version` in each user skills folder, and a binary older than the version named there refuses to write that folder, `--force` included. Commit `.spoolway/spoolway-version` with the rest of `.spoolway/`. 0.9.0 does not read the marker and still overwrites newer files, so upgrade every machine and CI job that runs `sync` or `init`. Delete the marker to take an older binary's copies on purpose. (#878)
- A task id over 100 characters, or a step id over 64, is refused with ``task id `<id>` is <n> characters long, and the limit is 100``. The check runs whenever a task file or pipeline is read, so a queued task with a longer id no longer loads and a pipeline with a longer step id is refused whole. Finish or unqueue such tasks before upgrading, queue them again under a shorter id, and rename long step ids. (#873)
- `--json` now always prints one JSON value, and a command with no JSON form refuses the flag with ``has no JSON form, so `--json` cannot apply to it``: `pipeline check`, `pipeline override`, `prompt contract`, `prompt list`, `prompt override`, `config show`, `config get`, `config contract`, `config override`, `template contract`, `hook contract`, `override contract`, `group list`, `sync`, and `queue add` without `--from`. Drop `--json` from those calls; run `spoolway sync </dev/null` to skip its panel at a terminal. In a linked worktree, the checkout line under `--json` goes to stderr. (#898)
- `spoolway pipeline check` reads the live queue and exits non-zero when a queued task names a pipeline or a step that no longer exists, so a CI or pre-commit check can fail where 0.9.0 passed. A plain `spoolway resume` of such a task is refused and asks for `--stage <step>`, where 0.9.0 sent it back to the first step. While a dispatcher runs, `queue route` and `queue list` show the pipelines that dispatcher loaded, not the edited files, so restart it before you check an edit with them. (#860, #903)
- `spoolway resume` and `spoolway queue resume` on an archived task now exit non-zero with ``task `<id>` is archived``, where 0.9.0 reported success and ran nothing; queue a new task to run the work again. Resuming a `blocked` task whose unblocker lane is live is refused until you run `spoolway queue pause <id>`. (#902)
- A lane that writes nothing after a reminder is no longer escalated to `paused` or `blocked`; it stays on its step and is reminded again every `dispatch.lane_quiet`. A lane that will never answer, such as a dead pane, now waits there for a person: restart it from the board's options menu. `spoolway queue list --json` can report `"state": "silent"` for such a lane, so a script that counts running lanes must accept it. (#909, #910)
- Three failed starts of an agent lane, or of anything but a command step's own process, now send the task to `blocked` instead of the step's `on_fail`. In an unattended run, an unblocker lane that cannot start parks the task on `paused`. (#857)
- In an unattended run, a `gate: true` command step such as a deploy runs again at once after the unblocker passes it, where 0.9.0 waited on `paused` and then took `on_pass` without the command ever exiting 0. Have the unblocker `--pause` instead if a person must look first, and check tasks 0.9.0 left on `paused` this way before resuming them. A command step that fails again after three unblocker passes now parks on `paused`, where 0.9.0 cycled until a cost or token ceiling stopped the run. (#874, #901)
- A task stays on `done` while a `background: true` command step with `on_fail` is still running, so its `done` hook and its dependents wait for the check, up to its `timeout:`; 0.9.0 killed the check and archived. A task whose worktree cannot be removed also stays on `done` and names the `git worktree remove --force --force <path>` that clears it. A script that waits for a task to reach `archive/` must allow for both. (#859, #899)
- A blocking `run:` line's background processes, such as `(server &) ; true`, are now stopped at the step's next arrival, at cleanup and by `queue unqueue --force`. Start long-lived services outside spoolway. The command pid file gains a `started` line, so keep reading only its first line. (#892)
- `spoolway eval --json` gains a `commands` key, and `usage.jsonl` holds command step lines that carry a `command` object and no model, tokens or cost; a script that reads the ledger directly must skip them. With `--json` or `--csv`, an empty result is data, an empty `rows` or a header and total row, where 0.9.0 printed `Nothing to compare in <scope> yet.` `--csv` exports lanes only and says so when only command steps match. Update scripts that matched ``no lanes ran step `<step>` in that window``, which now reads ``no lane or command step ran step `<step>` in that window``. (#858, #883)
- A `[models]` glob now matches past the first occurrence of its literal, so `*-5` matches `claude-sonnet-5-5` as well as `claude-opus-5`, and those models take that row's prices, window, `compact_ctx` and `slots`. Run `spoolway models` to check which row each model resolves to. (#866)
- A task requeued after `spoolway queue unqueue` fires its `queued` and `started` hooks again, and unqueueing stops a hook run still going. Make those hooks safe to run twice. (#887)
- `spoolway dispatch` no longer stops when the queue holds only task files that do not parse; it names them every pass. A routine folder holding any `*.md` that does not parse, a `README.md` with no frontmatter included, is refused whole and its job queues nothing. Fix such files or move them out of `queue/` and routine folders. (#896)
- `spoolway doctor` now fails, and exits non-zero, for `dispatch.backend = "headless"`, an `[agents.<profile>]` whose `kind` spoolway cannot launch, and an out-of-range or reversed `session_reuse_ctx`/`session_blocked_ctx` or invalid `permission_mode` in the tracked `config.toml`. `spoolway config edit` exits non-zero on the last. Such a profile is now kept instead of dropped on the next save, and `pipeline check` refuses its steps. Switch back with `spoolway config set dispatch.backend herdr`, and correct or delete the rest. (#882, #885, #890)
- `spoolway config set` refuses a negative, `inf` or `NaN` rate or `unattended.max_cost_usd`; 0.9.0 saved it and read a negative limit as none. Set `0` for no limit. (#889)
- `config set`, `sync` and `init --force` now write through a symlinked `.spoolway/config.toml` into the file it points at, where 0.9.0 replaced the link. A config shared by symlink now takes every project's edits; replace the link with a copy to keep settings apart. (#894)
- A `git fetch origin <base>` for a base only `origin` has is stopped after 10 seconds, and the cut names the fetch. If remote-only bases take longer to fetch, run `git fetch origin <base>` yourself and resume the task. (#904)

### Features
- On the dispatch tab, `enter` over a running dispatcher stops it at once when no step is running, and asks only while one is. (#856)
- An archived task keeps its pull request and predicted conflicts in a `## Handover` section, and archiving a headless task removes its codex session homes. (#863)
- The shipped `spoolway-tasks` skill gives a known sibling defect a task of its own, `spoolway-calibrate` counts gate and suite failures and collects lanes' follow-ups, and the bugfix template's non-goal is bounded by the acceptance criteria rather than the repro. Run `spoolway sync` to install them. (#854)

### Fixes
- Codex lanes can commit in a task's linked worktree again under codex-cli 0.157.1, which made the worktree's git directory read-only. (#862)
- Resuming a paused command step runs the command again in full, instead of routing on the exit code of a run that ended before the pause. (#869)
- A report filed in a lane's first second counts as that lane's report. (#880)
- `housekeeping.retention_days` keeps the `commands/` and `tracking/` files of tasks still in the queue, so a long rest on `paused` or `blocked` no longer reruns a finished command or fires a hook twice. (#879)
- Parallel `spoolway config set` and `pipeline override --set` calls take turns and each keeps its value. (#881)
- With an active overrides layer, `config set` edits the tracked file against tracked values and says when the override still decides the key; a key it creates lands where `sync` would put it, so `doctor` no longer asks for a sync that only moves it. (#897, #907)
- One bad cross-field value in `config.toml` no longer disables the whole overrides layer, an overrides file that does not parse can be dropped, and `override promote config.toml` writes every key or none. (#890, #900)
- A `gate_at: blocked` task resumes where its unblocker's pass would have gone, instead of starting a second unblocker lane. (#891)
- An unblocker's `--stage` is bounded by the gate on the task's route, not by the order of the pipeline file. (#884)
- `spoolway stack` reads owner and repo from an `origin` behind an SSH host alias such as `git@github.com-work:o/r.git`. (#871)
- A cron job whose issue hook lacks a tool queues its tasks with `tracking: off` and names the tool, instead of stopping a dispatcher at a prompt. (#905)
- `queue unqueue --force` and cleanup no longer report keeping a branch that was never created. (#895)
- A task file that starts with a byte order mark parses, and the queue screen and `spoolway queue list` name every task file that does not, with `--json` listing them under `unparseable`. (#896)
- A missing prompt that `spoolway init` does not ship is no longer met with advice to run `init`. (#882)

### Platform and packaging
- The bundled model price table was refreshed from litellm.

### Upgrading
- Install or update with `npm install -g spoolway@0.10.0`, or run it without installing via `npx spoolway@0.10.0`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64; the GitHub release carries one archive per platform and `SHA256SUMS`.
- Upgrade every machine and CI job that reads the project, then run `spoolway sync` in each project and commit `.spoolway/spoolway-version`. Add a `base` to every job, read the notes and failures `spoolway doctor` prints, work through the breaking changes above, and restart the dispatcher. The 0.9.0 to 0.10.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.10.0

## 0.9.0

### Highlights
- A config key one binary does not know no longer stops it: an unknown key in any table, `[models]` rows included, and a misspelt table such as `[unatended]` load with a note that names them, `spoolway doctor` lists them, and `spoolway config set` and `spoolway sync` keep them with their comments. A running dispatcher now re-reads `config.toml` and the config override on every pass, so raising `agents.claude.concurrency` takes effect without a restart. (#811, #824)
- Costs read closer to the bill: a lane's line counts its subagents, every claude session is banked at no less than Claude Code's own `cost-state` total, a `[models]` row that sets only `slots`, `context_window` or `prompt_cache_ttl` keeps the price table's rates and window instead of zeroing them, and `slots` caps every model name that resolves to one row. (#799, #803, #816, #820)
- `models."<glob>".compact_ctx` sets the percentage of a model's window at which claude and codex lanes compact, and `spoolway doctor` and the dispatcher refuse a step whose `session_blocked_ctx` would stop the lane before it ever compacts. (#846, #847)
- The dispatcher loses fewer tasks to races and leftovers: a dependent starts only once its dependency is archived, a worktree deleted by hand is cut again, a killed tracking hook runs again, a foreground command whose task moved on is stopped, a recycled pid is never killed, an unqueue or a duplicate `queue add` racing a pass no longer runs work twice or loses it, and an unattended run sends a lane that ended without reporting to the unblocker instead of stalling. (#796, #800, #801, #805, #813, #819, #821, #825)
- The board tells you more and prints nothing over the screen: a full task table scrolls under the cursor, the header shows a newer published version, an empty board lists the jobs a running dispatcher will fire, failing hooks and config notes appear in the popup before dispatching and in `spoolway doctor`, bare `spoolway` prints no notes, and every box has rounded corners. (#789, #798, #833, #840, #843, #844, #849, #850)

### Breaking changes and migration
- A `[jobs.<name>]` table may hold only `schedule`, `pipeline`, `routine` and `enabled`, matched case by case, and a table with any other key never fires, where 0.8.0 dropped the key and fired the job. The dispatcher, `spoolway jobs list` and `spoolway doctor` say ``job `<name>` has unknown key `<key>` in <file> — it will not fire until it is removed or corrected``. Correct or remove the key; a misspelt `enable = false` meant to pause a job is now the one that stops it. (#802)
- A task's first cut never reuses an existing `task/<id>` branch, where 0.8.0 silently ran the new task on it. Such a task blocks with ``<id>: the branch `task/<id>` already exists and this task has no checkout on record.``, followed by the `git branch -m` and `git branch -D` commands that clear it. Rename or delete leftover `task/<id>` branches before queueing a task with an earlier task's id, including one sent again after `spoolway queue unqueue --force` kept its branch, and stop creating them in scripts. (#807, #842)
- Nothing tells you about a release or an unrun sync any more: the `Run spoolway sync to apply the last update.` and `Update available: …` lines and the update popups are gone, and the board header's `(<version> available)` is the one notice. `spoolway update` ends with `Run spoolway sync in each project to apply the update.` Run `spoolway sync` in each project after every upgrade; `spoolway doctor` still notes a project that is behind. Nothing reads `~/.spoolway/<label>-<id>/sync-stamp` now, so delete it. (#789, #795)
- Hook failures are no longer shown on the board. Each failing task hook is a `FAIL` row labelled `issue_tracking hooks` in `spoolway doctor` and in the popup before dispatching, so `spoolway doctor` now exits non-zero while a hook run has failed. A script that gates on `doctor` must expect it; resume the task to clear a `queued`, `started` or `done` hook, and the others clear once the task is archived. (#849)
- A `[models]` row that sets some fields now takes the rest from the price table, where 0.8.0 read them as 0. A row such as 0.8.0's own `prompt_cache_ttl = "1h"` on `claude-*`, or a `slots`-only row, therefore costs real money in `spoolway eval` and against `unattended.max_cost_usd`, and gets a context window, so `session_reuse_ctx` and `session_blocked_ctx` now apply to it. Review `max_cost_usd` and `session_blocked_ctx` for those models. (#799)
- `slots` now caps every model name that resolves to one `[models]` row together, so `[models."claude-*"] slots = 2` allows two lanes across every matching model, not two per model, and the wait line reads ``<task>: waiting for a `claude-*` slot (2/2)``. Write one row per model to keep separate caps. (#803)
- Recorded costs rise for the same work: a lane's line includes its subagents, and a claude session is banked at no less than Claude Code's own total, which counts side calls such as the auto-mode classifier and WebSearch. `unattended.max_cost_usd` can trip sooner, a ledger line gains `reported_usd`, and costs before and after the upgrade cannot be compared. (#816, #820)
- A `spoolway pipeline override <pipeline> --set blocked.<key>=…` that 0.8.0 reported active but never applied now takes effect, so an unblocker may switch model after the upgrade. Read `spoolway override list` and drop what you do not want with `spoolway override drop <pipeline>`. `blocked.description`, and `blocked.session=false` while `unattended.blocked_session` is true, are refused with exit 1. (#818)
- A config edit now reaches a running dispatcher on its next pass, so a mid-run edit takes effect mid-run; `dispatch.backend`, `unattended.enabled` and the `unattended.blocked_*` keys still need a restart, and pipeline files and pipeline overrides still load only when the dispatcher starts. A config that stops parsing keeps the last good one with ``config did not reload, still running on the last good one: <error> (fix the file; the next pass picks it up)``. `spoolway pipeline override` now ends with `a running dispatcher uses it once restarted, as with an edit to the pipeline file.`; update any script that matched `active on the next dispatcher pass.` (#824)
- A misspelt key that 0.8.0 refused now loads with a note and does nothing, so read the notes `spoolway doctor` prints after upgrading. Upgrade every machine and CI job that reads the project before anyone sets `compact_ctx` or writes a TOML 1.1 form such as a multi-line inline table, because 0.8.0 refuses the whole `config.toml` over either, and over any unknown key 0.9.0 keeps. (#783, #784, #811, #846)
- In an `--unattended` run, a lane that ended without reporting, held a child past `lane_child_ceiling` or crossed `session_blocked_ctx` now sends its task to `blocked`, reading `stopped on <step>, moved to blocked (escalated)`, where 0.8.0 parked it on `paused`. Expect unblocker lanes to run on these tasks. Attended runs still park on `paused`. (#819)
- A dependent now starts only once its dependency is done, cleaned up and archived, so a dependency held on `blocked` or `paused` by a failed `done` hook or cleanup holds every dependent until a person resumes it. `spoolway resume --stage` on such a dependent is refused, naming the dependency. (#796)
- A walk-past by `skip:`, `first:` or `last:` now spends an arrival at each skipped step that has a `loop:`, so a cycle bounded only there blocks at the limit instead of looping forever. A custom pipeline that walks past a `loop:` step more often than its limit now blocks there; raise that `loop:` if it should not. (#812)
- Job windows that passed while no dispatcher ran, or while a job was disabled, no longer fire when one starts or the job is enabled again; only a window between two passes of one running dispatcher is caught up, up to an hour back. (#797)
- An issue-tracking hook run killed without an exit code, by a reboot or `wsl --shutdown`, is now run again, up to three times in a row before the task pauses. Make `queued`, `started` and `done` hooks safe to run twice, because the killed run may already have opened a ticket. (#801)
- A hook `slug=` longer than 64 characters is ignored with a note and the task is queued without it, where 0.8.0 used it in the branch name. Keep hook slugs to 64 lowercase letters, digits and hyphens. (#810)
- Command-step pid files under `commands/*.pid` now hold the process start time on a second line. A script that reads them must take the first line only, for example with `head -n1`. (#813)
- spoolway never types more than 512 bytes into a herdr pane, and refuses with ``refusing to type <n> bytes into pane <pane>; a pane takes 512 intact``. A command step's `run:` line is no longer typed at all, so only a very long project path, task id or `$EDITOR` behind `o` can reach the limit. (#790)
- The bundled price table no longer has `openrouter/` models, because litellm removed them and lets OpenRouter report its own cost. A step on an `openrouter/<vendor>/<model>` model keeps the cost its agent reports, but has no context window, so a `session: true` step opens a fresh session every time and `session_blocked_ctx` never stops it. Set `context_window` under `[models."openrouter/<vendor>/<model>"]`, with rates if the agent reports no cost.

### Features
- `spoolway doctor` notes project homes under `~/.spoolway/` whose checkout is gone, with each path, and deletes nothing. (#831)
- `spoolway sync` lists every retired setting it drops and every unknown setting it keeps. (#811)
- The unblocker's briefing hands it the exact `spoolway report --pass --stage <step>` line for a task whose cause it cleared, and keeps `--pause` for a cause only a person can clear, so fewer tasks wait on a person. (#788)
- The `spoolway-tasks` skill offers a recommended group count and the counts below it, drawing each option's groups with what they hold and touch; the `spoolway-plan` skill explains a question asked in a free-text answer before asking again, and its page has a copy button beside the plan name. Run `spoolway sync` to install them. (#830, #832, #834)
- Every command that puts a task back appends a `Cleared` line under `## Blocker`, so later lanes know the entries above it are past. (#837)

### Fixes
- `housekeeping.archive_retention_days` keeps an archived task that a queued task depends on, so the dependent no longer waits forever. (#792)
- A task paused twice keeps the step it stopped on, so `spoolway resume` returns it there. (#815)
- A worktree cut that fails holds only its own task instead of stopping the whole pass. (#810)
- `spoolway stack` treats a base branch deleted on the remote as landed even when a stale local or `origin/` ref survives, and opens against the base it landed in. (#839)
- A `[models]` row no step routes to is still named by `spoolway doctor` but no longer opens the warnings popup before a run. (#836)
- An unattended run no longer goes round for ever when a command step fails every time and the unblocker keeps passing it. Leaving `blocked` resets every `loop:` count, so no `loop:` could stop the cycle, and only `unattended.max_output_tokens` and `max_cost_usd`, which default to no ceiling, did. After three unblocker passes that send the task back onto the same command step, the fourth unblocker pass parks the task on `paused` and its Status Log names the step and the laps. This covers a gate that fails back to an agent step too. A pass onto an agent step is unchanged, and the ceilings and their defaults are unchanged.

### Platform and packaging
- macOS works for command steps and stops: the command wrapper runs from a file instead of being typed into the pane, process and group checks ask the kernel instead of `/proc`, and an interrupted run no longer records exit 0. Every pull request now runs the tests and the command-steps suite on macOS. (#790, #793, #826)
- `config.toml`, overrides, jobs and workspace files accept TOML 1.1, such as multi-line inline tables, and nothing 0.8.0 accepted is refused. (#783, #784)
- Security reports go through GitHub's private vulnerability reporting, described in `SECURITY.md`, and the release workflow pins third-party actions to commit SHAs. (#776, #781)
- The bundled model price table was refreshed from litellm.

### Upgrading
- Install or update with `npm install -g spoolway@0.9.0`, or run it without installing via `npx spoolway@0.9.0`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64; the GitHub release carries one archive per platform and `SHA256SUMS`.
- After upgrading, run `spoolway sync` in each project, since nothing reminds you any more, then read the notes `spoolway doctor` prints and work through the breaking changes above; restart the dispatcher once so it loads the synced pipelines. The 0.8.0 to 0.9.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.9.0

## 0.8.0

### Highlights
- A step that has gone wrong can be started over without leaving the board: `spoolway restart <task>`, or `s` on its row, ends the step's lane and briefs the same step from scratch in a fresh session, telling it that the earlier attempt's changes are still in the worktree. `r` on a held row now opens a picker of the task's steps with the natural next one preselected, so `r` `enter` resumes as before and any other step reroutes the task there; `R` is gone. (#718, #722, #727, #730, #736)
- Every step a task has run keeps its own pane, still typeable, until the task is done, and every task runs in a herdr workspace of its own; set `dispatch.keep_finished_lanes = false` to go back to one agent pane per task. A lane left behind on a step its task has moved past no longer takes a `concurrency` or `slots` place. (#729, #731, #733, #748)
- A session is continued only while its prompt cache is likely still warm: `models.<glob>.prompt_cache_ttl`, renamed from `session_reuse_idle`, defaults to five minutes on every model not marked `local = true`, age is read from the session's last reply, and the same check now applies when a task resumes from `blocked` or a park. Every profile also ships `session_reuse_ctx = 20` and `session_blocked_ctx = 40`, so a large carried session opens fresh and a lane that fills 40% of its model's window is stopped. (#711, #715, #719, #767)
- Costs read closer to the bill: a model priced higher above a prompt size, such as `claude-haiku-5-5` above 100k tokens, is priced turn by turn at the rate each turn reached, `spoolway eval` shows a USD column beside every token column in the lanes and directory tables, `CTX PEAK` shows the lane that came closest to its own window, and `spoolway models refresh` checks a download before it writes it. (#734, #737, #766, #769, #770, #772, #773)
- The board says plainly what happened and what comes next: RECENT lines are plain sentences, newest first, with the cause of every pause and block in brackets; steps a task walks past are left out of NEXT, RECENT, the resume picker, `spoolway queue route` and the queue screen's `g` picker; and an empty board shows a greeting and `Nothing queued`. (#749, #750, #752, #755, #756, #758, #759, #760, #762)

### Breaking changes and migration
- A step with `end: true` is refused with ``step `X` sets end: true, which is gone — use on_pass: done``, and a step with `on_pass: blocked` with ``step `X` has on_pass: blocked — use gate: true to stop for a person``; the pipeline does not load. Delete the ending step and point the `on_pass:` that reached it at `done`, and replace `on_pass: blocked` with `gate: true` plus the `on_pass:` the step should take once a person resumes it. `spoolway sync` and `spoolway pipeline check` name each file and step; a private pipeline under `~/.spoolway/<label>-<id>/local/pipelines/` is outside sync's reach. (#726)
- `models.<glob>.session_reuse_idle` and its alias `cache_ttl` are renamed `prompt_cache_ttl`. Both old names still load, are written back as `prompt_cache_ttl` on the next save, and `spoolway doctor` notes them. A model not marked `local = true`, including one with no `[models]` entry, now stops continuing a session five minutes after its last reply, where 0.7.1 had no limit unless you set one: set `prompt_cache_ttl = "1h"` on `claude-*` if your lanes write the one-hour cache, or `"0"` for no limit. `spoolway resume` from `blocked` or a park past the limit now opens a fresh session at the same step. (#711, #715)
- `agents.<profile>.session_reuse_ctx` now defaults to `20` and `session_blocked_ctx` to `40`, where both were `0` (off), and a profile that leaves them out gets the new values. A `session: true` step opens a fresh session when the earlier one's last turn passed 20% of the model's `context_window`, or when neither `[models]` nor the price table gives the model a window; a running lane whose last turn passes 40% is stopped and its task blocked. Set `context_window` under `[models."<glob>"]` for a model the price table does not know, or set either key to `0` on the profile to keep the 0.7.1 behaviour. (#767)
- `R` on the board is gone and does nothing. Resume each held task with `r`, which opens the step picker; `r` `enter` resumes where `R` would have. (#718)
- `dispatch.herdr_mode` is retired. A config that names it still loads with ``note: dispatch.herdr_mode in <file> is no longer read — every task now runs in a herdr workspace of its own. Run `spoolway sync` to drop the key.``, and `spoolway sync` drops it. The shared `spoolway-dispatcher` herdr workspace is no longer used, and a task whose pane still sits there moves to its own workspace on its next step. Nothing reads `~/.spoolway/.dispatcher/` any more; remove it once no 0.7.1 dispatcher is running. (#729)
- `models.<glob>.exclusive` is retired and does nothing; `spoolway sync` drops it without a note. To keep one set of weights loaded at a time, size the model's `slots` and the profile's `concurrency` yourself. (#768)
- A finished step's agent now stays running, idle, in its own pane until the task is done, so a task holds one idle agent process for every agent step it has run. Set `dispatch.keep_finished_lanes = false` with `spoolway config set dispatch.keep_finished_lanes false` to have each new agent step close the last one's pane instead. (#733, #748)
- `loop:` now limits every move onto a step, whether a lane's report, a command step's exit, a resume, a cleared block or a walk-past, and a task over the limit lands on `blocked` with the step and the count named. A task 0.7.1 let return more often may now block; raise that step's `loop:` if it should. (#720)
- A command step now runs its command on every arrival rather than reusing an old exit code left on disk, and a run killed three times in a row blocks the task, naming the run's log. (#712)
- While a dispatcher runs, `spoolway report`, `spoolway resume` and `spoolway queue add` route on the pipelines it loaded when it started, so an edited pipeline file takes effect only after the dispatcher restarts. `queue add` refuses a task whose pipeline the running dispatcher did not load and says to restart the dispatcher, and the dispatch tab footer and `spoolway pipeline check` name each pipeline file changed since it started. Restart the dispatcher after editing a pipeline. (#735)
- A task is never written onto a step it walks past by `skip:`, `first:` or `last:`, and its Status Log names each step it passed over and why. `spoolway resume <task> --stage <step>` naming such a step moves nothing and says, for example, ``` `suite` does not run for `fix-cart-rounding`: it is not last in its chain. Nothing was resumed. ``` (#755)
- A `.spoolway/` below the top of the repository is refused with ``<folder> is not at the top of the repo.``, naming where a project's setup lives; move it to the top or remove it. A linked worktree on a branch with no `.spoolway/` now reads the main checkout's setup, and `spoolway sync` refuses to write a setup into such a worktree. (#740)
- Every home spoolway reads or writes is named for the clone's id, and a checkout whose id is missing is refused, naming what is missing and the command that fixes it, where 0.7.1 fell back to a home named for the folder. (#739)
- `spoolway config set` now runs `spoolway doctor`'s checks on the value it saves. A value that can never be right, such as an unknown `dispatch.backend`, is refused with the values that are allowed, and a value naming something not set up yet, such as a missing agent, is saved with a warning that `doctor` fails until it is added. A script that set such a value must handle the refusal. (#741)
- The rows `spoolway queue add --from` prints, and the queue screen's issue popups, read `group issue` and `task issue` where 0.7.1 wrote `epic` and `ticket`. Update any script that reads them. (#728)
- `spoolway eval` adds `IN USD`, `OUT USD`, `CACHE R USD` and `CACHE W USD` after the token columns, with `in_usd`, `out_usd`, `cache_read_usd` and `cache_write_usd` and their `_per_run` twins in `--csv` and `--json`, and `CTX PEAK` now reads the highest share of a lane's own window rather than the largest raw reading. A lane with turns over a model's price threshold banks a `tier_tokens` field and a `USD` that includes the higher rate, so tiered models' costs before and after the upgrade cannot be compared. Tooling that reads eval columns by position should expect the new ones. (#734, #737, #766, #770, #772)
- `spoolway models refresh` writes nothing when the new table keeps fewer than half the rows of the one it replaces, and drops a row with an out-of-range rate or window, naming it on a `refused` line. The built-in URL is fetched over HTTPS only and capped at 32 MB; a URL set through `SPOOLWAY_MODEL_PRICES_URL` is not held to HTTPS. A script that refreshes from a small hand-made table must expect the refusal. (#773)

### Features
- A price entry can carry one higher tier as `[models."<glob>".above_<N>k_tokens]`, with the same five rates, and `spoolway config set models.'<glob>'.above_100k_tokens.input <usd>` writes it. `spoolway models` draws a tiered model's higher rates on an indented `above 100k tokens` row, and a refresh fills the tier from litellm. (#769)
- A task can carry `restart: <step>` to open a genuinely fresh session on that step whatever its `session:` says, and `spoolway prompt contract` shows the `restart` state. (#727)
- `spoolway agent verify --live` says whether it read a session's age from its last reply or from the file's modified time. (#715)
- The tab strip reads `DISPATCH`, `QUEUE`, `ROUTINES`, `JOBS` and `EVAL`, each two-pane tab keeps fixed titles such as `groups` and `tasks`, and the board's header sits in its top-right corner. (#758, #762)
- `spoolway prompt contract` and `spoolway pipeline contract` state that a pipeline runs without spoolway: no prompt or `run:` line reads a lane's variables or calls `spoolway report`, with `spoolway stack` on a handover step as the one exception. (#717)

### Fixes
- `spoolway sync` works out and checks every write before making the first, so a failed sync either changed nothing or lists every file it changed, and `--dry-run` lists the same files as the real run. (#742)
- In a home-mode project, `spoolway sync --replace .spoolway/<path>` and the templates step write into the workspace's `config/`, never into the checkout. (#713)
- `spoolway init` stamps the clone's id and creates its home together after the last question, so a cancelled `init` leaves `.git` and `~/.spoolway` as they were, parallel first commands on a fresh clone agree on one home, and a moved checkout finds its queue. (#739)
- `spoolway init` in a `--separate-git-dir` checkout writes into the checkout it ran in, and a trailing space in the repository path is kept. (#740)
- The board's NEXT column and every lane briefing point at `r` and the picker, never at a `spoolway resume --stage` command. (#722)

### Platform and packaging
- The bundled model price table was refreshed from litellm.

### Upgrading
- Install or update with `npm install -g spoolway@0.8.0`, or run it without installing via `npx spoolway@0.8.0`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64; the GitHub release carries one archive per platform and `SHA256SUMS`.
- After upgrading, run `spoolway sync` to drop retired keys and refresh installed skills, restart the dispatcher so it loads the synced pipelines, then work through the breaking changes above; `spoolway doctor` lists what is still behind, and `spoolway pipeline check` names any pipeline that no longer loads. The 0.7.1 to 0.8.0 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.8.0

## 0.7.1

### Highlights
- A pipeline that could never run is now refused when it loads, with the edit that fixes it, instead of failing later on the board: a first step of `blocked`, a task's `gate_at:` that names no step, and `loop: 0` are all refused, a step no route reaches gets a warning, and `spoolway sync` stops reporting success over a pipeline file that will not load. See the migration bullets below for `loop: 0` and `blocked`. (#689, #703)
- A command step can now hold a task for a person: `gate: true` on a foreground command step pauses the task when it exits cleanly, a task's `gate_at:` may name a command step, and `spoolway resume` sends a held pass down `on_pass` and a held failing exit down `on_fail`. `gate: true` is refused, with the edit named, on a background step and on a step that ends the task. (#705, #706)
- `spoolway resume` and `spoolway report` no longer let a task be pushed somewhere it cannot go: resuming a queued or running task is refused with the command that does what you meant, `--stage` is refused while a `depends_on` task is not done, a blocked row's `[r]` names the step resume really goes to, and leaving `blocked` by any road now resets every step's `loop:` count so a spent loop no longer parks the task again. (#687, #690, #700)
- Setting up and syncing a project loses fewer ways to damage your files: every new clone gets its own home under a real `~/.spoolway`, no command deletes a workspace folder any more, `spoolway init --force` keeps your provider and tracker, `spoolway sync --replace` never overwrites an earlier `.bak`, and the sync report lists the files it refused and the values it set itself. (#691, #692, #693, #695, #696)
- Two tasks building the same Rust crate no longer overwrite each other's debug test binaries, because each worktree now builds into its own `target/` instead of a shared `target/debug` link; and a `run:` line now runs in a child `sh -c`, so a line that ends in `exec` records its exit code and a command a late background failure pulls its task off is stopped. (#684, #697)

### Breaking changes and migration
- `loop: 0`, which 0.7.0 read as no limit, is refused: the pipeline does not load, and every command says ``step `X` has loop: 0 — a loop is 1 or more; delete `loop:` for no limit``. Delete the `loop:` line from that step; a step with no `loop:` has no limit, as before, and `loop: 1` is not the same because it blocks on the second arrival. `spoolway sync` refuses a tracked pipeline file that carries it, writes nothing to the file and keeps the project behind until you fix it; a private pipeline under `~/.spoolway/<label>-<id>/local/pipelines/` is outside sync's reach, so sync reports success there while every other command names the file and the edit. (#689, #703)
- `spoolway jobs run` is removed and exits 2 with ``error: `spoolway jobs run` is gone. A job only fires on its schedule; to queue its routine now, open bare `spoolway`'s routines tab, tick the routine and press enter.`` Drop it from scripts; the `r` key on the jobs tab does nothing now. `spoolway sync` removes the matching line from each installed `spoolway-config` skill. (#699)
- A pipeline whose first step is `blocked` is refused with ``pipeline `default`: `blocked` is the first step — a task would start blocked; put a working step first``. Put a working step first. (#689)
- A step that no route reaches now prints ``warning: pipeline default: step `orphan` is reached by no route`` and the command still exits 0. Route the step or delete it. (#689)
- `spoolway queue add` and `spoolway task contract` refuse a task whose `gate_at:` names no step of its pipeline, listing the steps it may name, and exit 1. A task already queued by 0.7.0 with such a `gate_at:` is not flagged by `queue list`, `queue route` or `doctor`, and still runs with the checkpoint dropped. Check each `gate_at:` in `~/.spoolway/<label>-<id>/queue/*.md` against `spoolway queue route <id>`, then unqueue and re-add any that is wrong; `task contract --from` refuses queue files, so it cannot do this check. (#689)
- An unset or empty `HOME` is refused with ``spoolway: HOME is not set (or is empty); spoolway keeps its state under ~/.spoolway. Set HOME to your home directory and run it again`` and exit 1, where 0.7.0 looked under `/tmp/.spoolway`. Set `HOME` in any CI job that runs spoolway. `spoolway init` in a symlinked home folder now refuses as it does in a plain one, new project labels are cut to 64 characters while existing ones are kept, and `spoolway sync` refuses a copied checkout. (#691)
- `spoolway resume <id>`, with or without `--stage`, exits 1 on a queued task (``task `X` is queued, not stopped — it starts on its own when the dispatcher reaches it, so there is nothing to resume.``) and on a running task, where the message names `spoolway queue pause <task>`. `--stage` is also refused while a `depends_on` task is not done, a lane on `blocked` cannot resume its own task, and `spoolway queue unqueue --force` refuses a started task that a queued task depends on. A script that resumed any of these must now handle exit 1. (#687)
- Rust projects with a root `Cargo.toml`: 0.7.0 linked every worktree's `target/debug` into `~/.spoolway/<label>-<id>/.cargo-target/debug`. Each worktree now builds into its own `target/`, and `.cargo-target` is never removed for you, so disk use grows per worktree. Once every task cut before the upgrade has finished, run `rm -rf ~/.spoolway/<label>-<id>/.cargo-target`; deleting it earlier makes cargo fail with `File exists (os error 17)` in those worktrees until you also remove their `target/debug` link. (#697)
- A task whose `gate_at:` names a command step, for example `handover`, now pauses when that command exits, pass or fail; 0.7.0 ignored it. A task queued by 0.7.0 with such a `gate_at:` therefore pauses after the upgrade. Resume it with `spoolway resume <id>`, which sends a held pass down `on_pass` and a held failing exit down `on_fail`. (#705)
- `gate: true` on a foreground command step, which 0.7.0 refused, now loads and holds a passing exit on `paused`. Nothing a 0.7.0 project could contain changes meaning, so no edit is needed; it is refused on a `background: true` step and on a step that ends the task, and the message names the line to delete. (#705, #706)
- Leaving `blocked` by any road, whether an unblocker's report, a person's resume or the board's, now resets every step's `loop:` arrival count to zero, and an unblocker's `--pass` after a spent loop goes on to the step instead of parking on `paused`. The same `loop: n` therefore allows more arrivals than it did on 0.7.0; lower it if you relied on the old stop. (#700)
- `spoolway eval` counts a lane whose `--pass` or `--fail` a spent loop sent to `blocked` in the `BLOCKS` column, in every `--by`, `--csv` and `--json`. Ledger lines already written are unchanged, so `BLOCKS` before and after the upgrade cannot be compared. (#698)
- No command deletes a workspace folder any more. When the last checkout leaves a workspace, spoolway prints ``Workspace `<name>` lists no checkout now. Its folder is kept: ~/.spoolway/<name>`` and `spoolway doctor` notes it, so remove the folder yourself once nothing in it is needed. A bad `dispatcher` value now stops only that workspace's checkouts, and two clone entries naming one dispatcher folder, or joining another repository's workspace, are refused. (#692)
- `spoolway init --force` keeps the project's provider, tracker and project key, where 0.7.0 switched to `claude` and blanked the tracker; it still resets models and config values. `spoolway init --setup home` refuses while the repo-mode home still holds queued tasks. (#693)
- `spoolway sync --replace <file>` never overwrites a backup: it writes `<file>.bak.1`, then `.bak.2`, prints the path and keeps the file's mode. (#696)
- The `spoolway sync` report lists refused files first and adds `(migrated: … replaced; edits are not kept)` and `(set issue_tracking.key_in_names = true, the default)` lines. A missing or unreadable stamp now counts as behind, so the `Run spoolway sync to apply the last update.` notice shows until `sync` has run. A script that parses the report should expect the new lines. (#695)
- `spoolway config set`, `spoolway init --tracker` and `spoolway override promote` now work on a 0.6.0 config that has not been synced, including past keys 0.7 retired inside inline tables. No action is needed. (#694)
- A `run:` line now runs in a child `sh -c`, so `exec` records its exit code, and a command stopped by a late background failure is stopped on the step that failure pulls the task off. Check any step whose `run:` line relied on `exec` hiding its exit code. (#684)
- A blocked row's `[r]` and `spoolway queue list --json` now name the step `spoolway resume` really goes to, and a task on a stage its pipeline lacks reads as `unknown` rather than `blocked`. Tooling that reads the `--json` step name or state should expect this. (#690)
- A step with `skills:` now sends each skill as its own message and then the briefing once, rather than the briefing once per skill. No action is needed. (#704)

### Features
- The dispatch tab checks the pipelines on disk before it dispatches and shows a load error in a popup, instead of using the copy it took at startup. (#686)
- `spoolway init` detects the repository's default branch, refuses with a message that names the fix when a repo-mode setup cannot create `.spoolway/`, and stamps only the files it wrote. (#693, #695)
- `spoolway sync` and `spoolway doctor` find a queued task still working under a `~/` `dispatch.worktree_root`, including one set only in the private overrides layer, and name it. (#696)
- Resuming a held failing command exit takes the step's `on_fail`, and the pipeline check warns ``handover gates but declares no `on_fail`, so a failing exit there parks the task on `blocked` `` when a gated command step has none. (#705, #706)

### Fixes
- A blank folder name now makes the project label `project`, a lost project stamp is refused with a message that says what to do, and a bad workspace file no longer stops every checkout, only its own. (#691, #692)
- The dispatcher deletes a half-written queue file instead of listing it as a task, and a `spoolway report` from a queued or paused task is refused. (#690)
- The sync notice stays while a pipeline file is refused or the stamp is missing, rather than clearing after one run. (#695)

### Upgrading
- Install or update with `npm install -g spoolway@0.7.1`, or run it without installing via `npx spoolway@0.7.1`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64; the GitHub release carries one archive per platform and `SHA256SUMS`.
- After upgrading, run `spoolway sync` to refresh installed skills, then work through the breaking changes above; `spoolway doctor` lists what is still behind, and `spoolway pipeline check` names any pipeline that no longer loads. The 0.7.0 to 0.7.1 section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.7.1

## 0.7.0

### Highlights
- Everything you do day to day now lives behind one command: bare `spoolway` opens a single screen with `queue`, `routines`, `jobs`, `eval` and `dispatch` tabs, and the `dispatch` tab starts and stops the dispatcher, with `enter` on a running dispatcher asking whether to let steps finish or interrupt them. `spoolway dispatch`, `queue`, `jobs` and `eval` become plain commands, and only one `spoolway` runs per project at a time. (#437, #438, #440, #443, #480, #546)
- A project's setup no longer has to be committed to the repository: `spoolway init` asks whether it lives in the repo or in a shared workspace under `~/.spoolway/`, so several clones can share one setup, and `spoolway pipeline copy`, `spoolway prompt copy` and `spoolway pipeline promote` let you try a pipeline or prompt privately under `local/` before moving it into `.spoolway/`. (#569, #576, #577, #578, #625)
- Issue tracking is rebuilt around the ticket: the shipped `jira.sh` opens one Story per group with a Sub-task per task, tasks can carry `labels:` that both hooks apply, a new `started` hook event fires once a task leaves `queued`, and a failing hook now always pauses its task instead of being recorded and ignored. The hooks are your own files, so existing projects must refresh them; see the migration bullets below. (#549, #550, #552, #553, #622, #623)
- `spoolway eval` shows what a run cost at a glance: row totals (`IN`, `OUT`, `CACHE R`, `CACHE W`, `USD`, `TIME`) and a pinned `Total` line are now the default, any column sorts with `--sort <column>[:asc|:desc]`, sessions you run by hand inside a project's worktrees are counted, and the eval tab gains a trials table for the group trials the queue screen queues, one copy of the group per ticked pipeline. (#520, #612, #613, #617, #665, #669)
- A task says plainly where it starts and where it lands: `starts_from:` (renamed from `cut_from:`) can be set by hand, a start branch that exists nowhere pauses the task or refuses the batch with the one line that fixes it, and the new `spoolway queue route <task>` prints the pipeline in step order with where `pass` and `fail` lead and where resuming sends the task. (#668, #671, #674)

### Breaking changes and migration
- Jira-tracked projects: the 0.6.0 `.spoolway/hooks/jira.sh` stops working. `spoolway sync` does not refresh hook scripts and the binary no longer sets `SPOOLWAY_EPIC_BODY` or `SPOOLWAY_TICKET_BODY`, so every `spoolway queue add` ends with `ticket FAILED — <group>` and `the open hook exited 1`, after the Story was already created, leaving one orphan Story per attempt. Run `spoolway sync --replace .spoolway/hooks/jira.sh` (your old copy is saved beside it with a `.bak` suffix; re-apply local edits from it), delete any orphan Stories, and upgrade `acli` to 1.3.39 or newer; the hook now also needs `gh` 2.97.0 or newer, `jq` 1.6 or newer and bash 3.2 or newer. (#553, #570, #622, #623, #650)
- GitHub-tracked projects: the 0.6.0 `.spoolway/hooks/github.sh` still opens issues, but it logs `cat: '': No such file or directory` and drops the `Mirrors task …` lines from issue bodies. Run `spoolway sync --replace .spoolway/hooks/github.sh` and re-apply local edits from the `.bak`. The new hook marks an issue in progress on `started` instead of `queued`, applies `labels:`, and on `done` comments `Ready for review in <PR URL>` on the issue instead of posting a marker on the pull request. (#550, #552, #622, #623, #650)
- `spoolway init` no longer writes `.github/workflows/spoolway-issues.yml`, and once `github.sh` is replaced nothing posts the `<!-- spoolway-issue: URL -->` marker that workflow reads, so a copy left from 0.6.0 silently stops closing issues. Delete `.github/workflows/spoolway-issues.yml` and wire closing on merge as `docs/configuration.md` describes under "Closing tickets on merge". (#567, #623, #630)
- `issue_tracking.key_in_names` now defaults to `true`, so the tracker's key leads group, branch and worktree names (`task/gh-123-…`). A project set up by 0.6.0 keeps the `key_in_names = false` that `init` wrote and behaves as before; run `spoolway config set issue_tracking.key_in_names true` to adopt it, which merge automation that reads the key from the branch name needs. (#623)
- `issue_tracking.on_fail` is retired: a failing `queued`, `started` or `done` hook now always pauses its task, where 0.6.0's default `on_fail = ""` only recorded the failure and carried on. Every 0.6.0 config carries the key, so every command prints a `note:` until `spoolway sync` drops it and moves `[issue_tracking]` under `[watch]`; make a hook exit 0 for failures that should not stop work, queue the task with `tracking: off`, and run `spoolway resume` to re-run a hook that paused a task. (#541, #549, #632)
- `dispatch.worktree_root` is retired: every worktree now lands under `~/.spoolway/<label>-<id>/worktrees`, and `spoolway config get dispatch.worktree_root` and `config set` fail as an unknown key. `spoolway sync` drops the key and, when it was set, names the old directory and any queued task still working there; remove old worktrees yourself once no queued task uses them. (#608, #632)
- `.spoolway/templates/tracking/epic.md` and `ticket.md` are retired: `spoolway sync` deletes both whatever they hold, printing `(the issue body is the hook's own)`, and the empty `templates/tracking/` folder stays. Copy any wording you kept there into your `open` hook before running `sync`. (#650, #652)
- Finished tasks in `archive/` are no longer pruned by `housekeeping.retention_days`; they are kept forever (about 25 KB each) until you set the new `housekeeping.archive_retention_days`, which `sync` adds as `0`. To keep 0.6.0's behaviour run `spoolway config set housekeeping.archive_retention_days 30`; headless lane logs move to `headless/logs/` on their own. (#664)
- Once `sync` writes `archive_retention_days`, a 0.6.x binary refuses the project's `config.toml` with `unknown field`. Upgrade every machine and CI job that reads the project before you commit what `sync` wrote. (#664)
- `spoolway dispatch --plain` and `--force` are removed, and so is exit code 5. `spoolway dispatch` prints one line per pass and never draws the board; drop both flags, use bare `spoolway` for the board, and match exit 4 (`Dispatcher already running`), which now also means a bare `spoolway` screen holds the project. (#440, #443)
- `spoolway queue` and `spoolway jobs` with no subcommand print usage instead of opening a screen, and `spoolway eval` always prints its table; open bare `spoolway` for the screens. (#443)
- `spoolway init --take-over`, `--adopt` and `--new-id` are removed and exit 2 naming their replacement. Drop `--take-over`, which already did nothing; for `--adopt` run `spoolway init --workspace <name>` from the checkout that replaces it, otherwise `spoolway init`; for `--new-id` delete `.git/spoolway-id` and the old home's `~/.spoolway/<label>-<id>/project.toml`, then run `spoolway init` again (the old home's tasks stay on disk). `spoolway init --yes` still works in scripts. (#626, #678, #679)
- `spoolway init` writes `.spoolway/hooks/` only when a tracker is chosen (the default `--tracker none` writes none), and at a terminal it asks `Install the example setup?` (`--examples` or `--no-examples`) and no longer asks `Set up this project?`. A script that expects the hooks folder after a plain `init` must pass `--tracker github` or `--tracker jira`. (#567, #667)
- `spoolway queue conflicts` is removed with no replacement, and the task `touches:` key is no longer read or listed by `spoolway task contract` (a task that still sets it loads). Order tasks with `depends_on`. (#436)
- Task front matter `parallel:` is removed and `spoolway queue add` and `spoolway task contract` refuse it. Every group must be one chain, and a fan or a join is refused: drop `parallel:`, chain tasks with `depends_on`, and put independent work in a group of its own; a group's first task may `depends_on` another group's last task to stack. `spoolway stack` prints `conflicts` where it printed `siblings`. (#571)
- Task front matter `cut_from:` is renamed `starts_from:`; the old spelling is still read, so only tooling that reads task files needs to change. `spoolway queue add` now refuses a whole batch when a task's start branch exists nowhere, naming the task; set `starts_from:` on it and requeue. (#668, #674)
- `spoolway sync` migrates only from 0.6.0. A project never brought to 0.6 is not migrated any more: run `spoolway init --force`, or remove its `.spoolway/` and run `spoolway init`. (#629)
- Nothing applies updates implicitly any more: a command run in a checkout behind the binary prints `Run spoolway sync to apply the last update.` on stderr at a terminal and carries on, bare `spoolway` shows it in a popup, and an interactive `spoolway sync` lists its changes and waits for `enter`. `spoolway sync` and `sync --dry-run` now exit non-zero naming `config.toml` when it cannot be read or parsed, where 0.6.0 exited 0, so a CI check that ran `sync --dry-run` now fails on a broken config. (#482, #484, #601)
- `spoolway config path` no longer prints the one `config.toml` path; it prints `setup:`, `local:` and `overrides:` folder lines. Scripts should read `spoolway config path --json` and append `config.toml` to `setup`. (#579, #648)
- `spoolway eval` shows row totals by default, so a script scraping the old `IN/RUN`, `OUT/RUN`, `CACHE R/RUN`, `CACHE W/RUN`, `USD/RUN` and `TIME/RUN` columns must pass `--per-run` (or read `--csv` or `--json`, which carry both sets). A clean `spoolway doctor` now ends `N checks passed.` without `Everything checks out.`, and its live pane check runs only inside the herdr session; pass `spoolway doctor --live` to force it elsewhere. (#570, #611, #665)
- The shipped prompts and the `default` and `bugfix` task skeletons changed, but `sync` keeps your 0.6.0 copies and the old ones still load and run. To take the new ones run `spoolway sync --replace .spoolway/prompts/<name>/PROMPT.md` and `spoolway sync --replace .spoolway/templates/tasks/<name>.md`. Installed skills are always rewritten to the shipped copy, so keep edits to a shipped skill under a name of your own. (#503, #635, #651)
- If you ran `spoolway herdr bind` on 0.6.0, you still have `prefix+alt+d` running `spoolway dispatch` and `prefix+alt+q` running `spoolway queue`, and neither `sync` nor `doctor` mentions them. Run `spoolway herdr bind` once: it removes both and binds `prefix+alt+d` to bare `spoolway`, leaving `prefix+alt+q` free; or run `spoolway herdr unbind` to remove all four. (#443, #680)
- The built-in model price table was refreshed: 78 models added, including `claude-sonnet-5-5`, 1 removed, and 100 with changed prices or context windows, so `spoolway eval` costs and context-window session thresholds follow the new figures. Your own `[models.*]` entries still win. (#638)

### Features
- Tasks may carry `labels:`, a list of plain words that `queue add` refuses if one holds whitespace or a comma; every hook event receives them comma-joined in `SPOOLWAY_LABELS`. (#552)
- Declining issue creation from the queue screen or `jobs run` writes `tracking: off` into each task, which fires no issue-tracking hook event and never holds the task, and with tracking on the queue screen asks before opening tickets. (#442, #541)
- The routines tab lists one row per top-level folder under `.spoolway/routines/`, makes a job for the highlighted routine with `n`, and deletes a routine with its jobs with `x`; `spoolway jobs contract` prints both job store paths, every `[jobs.<name>]` key, the cron grammar and a sample table. (#544, #546, #559, #566, #647)
- `spoolway config path` also reports the setup `mode` (`repo` or `home`), the routines folder, both job stores and the workspaces, and now exits 0 in a checkout no project claims. (#648)
- `spoolway stack` prefixes a pull request title with a bare ticket key (`KAN-11 feat(...)`), folds the status log, handoff and blocker into one collapsed "Run history" section at the foot, and opens a pull request against the branch a merged base went into once the base branch is gone. (#474, #511, #553)
- A `base:` that exists only on `origin` is accepted by the queue screen, `spoolway queue add` and `spoolway task contract --from`. (#472)
- When a dispatcher pass claims several slots, the claimed lanes' agents boot concurrently instead of one after another, and a lane shows `◌ starting` until its agent is up. (#483, #486)
- The shipped `spoolway-plan`, `spoolway-tasks`, `spoolway-config` and `spoolway-calibrate` skills are rewritten: plans carry one Context section and a risk and mitigation table per decision, tasks link their plan steps and mockups instead of copying them, groups split by subject first and are always one chain, and `spoolway-calibrate` proposes fixes wherever they land and changes nothing until you pick rows. (#502, #531, #574, #621, #634, #644, #645, #655)
- Every lane's briefing now tells its agent to do what a person asks in its pane, to write that change into the task file for later steps, and to say where resuming sends the task. (#672)

### Fixes
- A stale override that names a missing pipeline, step, prompt or config key is skipped with one `spoolway: override ignored — …` line instead of making every command refuse to load, and `spoolway override list` and `spoolway doctor` mark it. (#470)
- An unblocker's `--pass` from `blocked` on a task stuck at a `gate: true` step now lands on `paused` at that gate instead of skipping it. (#471)
- A step with `skills:` now sends its lane `/a /b Read <task> before anything else.`, so Claude Code expands each skill as a command instead of receiving a pasted block. (#532)
- A task parked with Escape in a lane's pane, or with `p` on the board, now gets back to its step on `r` or `spoolway resume` and accepts its lane's `spoolway report`, instead of being parked again. (#640)
- On Linux, the dispatch tab can start the dispatcher again after the `spoolway` binary was replaced while the screen was open. (#587)
- `spoolway eval` counts a skill whether it was typed as `/name` or run through the Skill tool, and folds a subagent's tokens, cost and skills into its parent session. (#519)
- The shipped plan, tasks and calibrate skills take the project home from `spoolway task contract`'s `output.dir`, so plans land where lanes read them. (#557)
- `spoolway init` run from a linked worktree acts on the main checkout, or refuses naming `-C <main checkout>`, instead of setting up the worktree. (#598)
- `spoolway pipeline contract` and `spoolway prompt contract` work in a project with no pipelines, and `spoolway init` with no terminal and no `--yes` says nothing was written and names `--yes`. (#602)
- A repeat `spoolway init` keeps the project's existing `issue_tracking.project_key` and provider instead of blanking the key and falling back to `claude`, and `init --provider pi` is accepted. (#603)

### Reliability and performance
- The dispatch board, queue tab and routines tab read the project on a background thread and re-parse a task file only when its bytes changed, so keys draw without waiting on `git`, `herdr` or a full re-parse. (#639, #641, #646, #654)
- Every archived task gets one line in `archive/index.jsonl`, rebuilt automatically when missing or stale, and the board, queue tab and `queue add`'s `depends_on` check read it instead of parsing every archived file. (#660, #661)
- The eval tab locates and reads each session transcript once per load and rereads only transcripts whose size or modification time changed on a reload. (#592, #594)
- Every redrawing screen paints through one synchronized frame writer and bare `spoolway` draws on the terminal's alternate screen, so scrolling a herdr pane shows no stale frames and no frame flickers. (#517, #547)

### Platform and packaging
- `cargo install` on macOS no longer prints a dead-code warning, and CI now runs clippy for `aarch64-apple-darwin`. (#505)

### Upgrading
- Install or update with `npm install -g spoolway@0.7.0`, or run it without installing via `npx spoolway@0.7.0`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64; the GitHub release carries one archive per platform and `SHA256SUMS`.
- After upgrading, run `spoolway sync` to migrate `config.toml` and refresh installed skills, then work through the breaking changes above; `spoolway doctor` lists what is still behind. The 0.6.x to 0.7.x section of `docs/migrations.md` gives the same steps.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.7.0

## 0.6.0

### Highlights
- spoolway now runs its own releases end to end: queue `release-spoolway`, approve or override the recommended version at the one planned stop, and every other step — repair, review, merge, changelog, rehearsal, tag, publish and verification — runs unattended from there. This 0.6.0 release is the first one cut by that pipeline. (#336)
- Command steps can now be scoped with two new pipeline keys: `first: true` runs a step only on a chain's undeclared-dependency root, and `serial: true` lets only one task's run of that step go at a time, with the board and `spoolway queue list` showing a waiting task as `○ waiting … serial: after <task>`. (#370, #372, #391)
- Upgrading a project is now closer to automatic: `spoolway sync` (or just opening spoolway once a project falls behind) migrates every pipeline shape a release retires and names each change it made, and installed skills are rewritten whenever they differ from the shipped copy. (#404, #405)
- `spoolway eval` now groups by an explicit pipeline `version:` a person raises, rather than an automatic fingerprint: `--by version` lists every version newest first, and `--pipeline-version X.Y` filters to lanes that ran under one. (#392, #394)
- The dispatcher board's header now names the running dispatcher's own version next to its pid, and adds `(restart to use latest installed version)` once a newer `spoolway` binary sits on `PATH`. (#374)

### Breaking changes and migration
- `spoolway spend` is removed; running it now fails as an unknown command, with no retirement hint. Use `spoolway eval` instead: `--by task`, `--by group` and `--by step` cover the matching old `spend` cuts, but `--by model`, `--by project`, `--by month` and `--by lane` have no direct replacement — `--since`/`--until` still take a `YYYY-MM` month to bound the window, just not to group by it. (#395)
- `spoolway eval` drops `--runs`, `--limit` and `--month`. `--by` is now always applied (default `pipeline`), taking `group`, `task`, `pipeline`, `step` or `version`, and `--pipeline-version X.Y` is new. Replace `spoolway eval --runs` with `spoolway eval --by task`, and `spoolway eval --month 2026-08` with `spoolway eval --since 2026-08 --until 2026-08`. (#392, #394)
- A pipeline's `loop:` written as a map, keyed by the step a failure is sent back from, is now refused at parse, naming the step that should carry the limit instead; `on_loop_max:` is refused the same way, since a spent loop always parks on `blocked` now. Run `spoolway sync` to fold every map form into a bare `loop:` on the step it named — set to one plus the sum of its entries — and to delete every `on_loop_max:` key. (#352, #393)
- A step whose `on_fail:` names its own id is now refused by `spoolway pipeline check`, naming the step and the key, and the shipped pipelines' `checks` step is dropped entirely. Run `spoolway sync` to strip a self-routing `on_fail:` from an existing pipeline file; the step then waits on `blocked` for a person instead of retrying. (#337, #338)
- `/spoolway-doctor` is retired. Use `/spoolway-config` instead, which now diagnoses and repairs a project as well as changing it. (#405)

### Features
- Any command run against a checkout that has fallen behind now says `Open spoolway to apply them.` instead of naming `spoolway sync` directly, so the fix always routes through the board. (#407)
- Every provider's `spoolway-plan` skill now requires a clear decision on anything that would otherwise be left aside — a plan can no longer say something will be handled later, and "out of scope" is the person's own call. (#342)

### Reliability
- A group's banked totals on the board no longer double-count a step's arrivals against its own loop budget, and only count the slots the dispatcher actually enforces. (#333, #384)
- The usage ledger banks only the time a lane was actually busy, and counts each lane once. (#389)
- The shared Cargo target directory is now linked only into a Cargo worktree, not into every worktree spoolway creates. (#350)
- `spoolway sync` keeps a hook script it replaces executable, instead of dropping its permission bit. (#334)
- `spoolway sync` now prints `Nothing updating.` when a run writes or removes nothing, instead of claiming files were overwritten. (#335)
- A task id is no longer capped to fit inside Herdr's agent-name length; the full id is used everywhere, including in Herdr panes and tabs. (#369)
- Herdr tab and pane labels now name the task and the step running in them. (#371)
- The prompt contract check now reads the pipelines in the task's own checkout, not the project root's, so a worktree with its own pipeline files is checked against the right ones. (#408)

### Upgrading
- Install or update with `npm install -g spoolway@0.6.0`, or run it without installing via `npx spoolway@0.6.0`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64.
- After upgrading, open spoolway (or run `spoolway sync`) to migrate any retired pipeline shapes and refresh installed skills, per the breaking changes above.
- Run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.6.0

## 0.5.0

### Highlights
- GitHub issue tracking now closes itself: `spoolway init` installs `.github/workflows/spoolway-issues.yml`, and once a task's pull request merges, the workflow closes that task's issue and, once every task in a group has closed, the group's own epic too — the shipped hook itself only leaves a `<!-- spoolway-issue: URL -->` marker comment at `done`, since nothing has actually shipped before the merge. (#157, #194, #195, #199)
- A required tool below its version floor, or missing from `PATH`, now stops a ticket from opening instead of failing partway through it: `spoolway doctor` reads each hook script's own `# spoolway-requires: <tool> >= <version>` lines, and every submit route — the queue screen's `enter`, `queue add --from`, and a routine — checks the same lines and gates the submission on them. (#172, #176)
- spoolway is now installable as a herdr plugin: `herdr plugin install marvingygas/spoolway` downloads the matching release binary and falls back to a source build on any miss, and `spoolway herdr bind`/`unbind` write or remove its four keybindings straight into herdr's own `config.toml`. `init` run from a herdr popup now prints the project directory it resolved and waits for confirmation before writing anything. (#283, #284, #287)
- `spoolway sync` takes over the file-bringing-forward half of `update`: it rewrites `config.toml`'s values in place while keeping every comment, refreshes each pipeline file's generated key-reference block without touching the prose around it, and refreshes installed skills. `--dry-run` previews the change and `--replace <path>` takes a shipped file back wholesale, saving your version beside it as `.bak`; everything it writes is tracked in git, so `git diff` is the review. (#193)

### Breaking changes and migration
- `dispatch.interval` is retired: the dispatcher now polls at one fixed rate and there is nothing to configure. `spoolway config get dispatch.interval` and `spoolway config set dispatch.interval <value>` now fail with a retirement hint instead of resolving it. Delete any `dispatch.interval = ...` line from `.spoolway/config.toml`; a config that still sets it loads with a note and drops the key on the next save. (#251)
- The tmux backend is deleted along with `dispatch.tmux_mode`. `dispatch.backend = "tmux"` now loads as `herdr` with a migration note, and both the rewritten `backend` value and the dropped `tmux_mode` key are written back on the next save. Run `spoolway config set dispatch.backend herdr` (or `headless`) to make the switch explicit. (#250)
- `dispatch.default_pipeline` is gone, and `spoolway dispatch` no longer falls back to it: every task document must set its own `pipeline:` naming one of the project's pipelines, and the dispatcher's start preflight refuses the whole run if one is missing. Add `pipeline: <name>` to any task document that relied on the old default. (#174)
- A task no longer inherits `base:` from the checkout's currently-checked-out branch. It must be set on the task document, or with `queue add --base <branch>`; a submission giving neither is refused, naming the document. Set one of the two explicitly on any task that relied on the old fallback. (#143)
- `spoolway pipeline gen` and the `[pipeline_gen]` config table it read are removed, along with the fallback that answered a missing `.spoolway/pipelines/` directory from the pipelines built into the binary — a missing directory now reports the same `no pipelines defined` error an empty one already gave, and the `spoolway-tasks` skill no longer offers to generate a pipeline for a plan. Run `spoolway init --provider <name>` to install the two shipped pipelines into a project that has none. (#267, #272)
- `spoolway update` no longer brings a project's files forward — it only checks npm for a newer release and reinstalls the binary. Use `spoolway sync` (`--dry-run` to preview first) for `config.toml`, tracked pipeline docs and installed skills. (#193)
- The last release to publish a Windows binary is 0.4.x; `npm/targets.json` no longer builds `win32-x64` and the release workflow no longer publishes it. Run the Linux build under WSL: `wsl npm install -g spoolway`. (#153, #154, #156)

### Features
- `spoolway queue unqueue <task>` (and the board's `u`/`U`) carries a not-started task's document back to the pending directory, with `--force` able to tear down and unqueue a task that already started; `queue add --from` takes the result back unchanged. (#130, #139)
- Before a run starts, the queue screen now runs `doctor`'s cheap checks and shows a warnings screen — naming a `config.toml` behind this binary's own version, or a missing prompt — and waits for a key instead of starting straight into a run that might fail immediately. (#197, #240, #246)

### Reliability
- The board cursor no longer points at nothing when its row leaves the board, such as its group finishing — it falls back to the first row instead. (#280)
- The wait between dispatcher passes now redraws the board once a second on every platform, not only when the Linux-only directory watch is active, and a slow pass keeps redrawing on the same cadence instead of freezing until it finishes. (#317)
- A group's spend total on the board now counts only work that has actually finished, instead of also adding a running lane's own unbanked spend on top. (#317)
- A task routed back to the step it just left now waits out the full poll interval before its next try, so a bounded self-route's attempts land spread apart instead of firing inside the same second. (#313)

### Documentation
- Docs now publish to a GitHub Pages site at https://marvingygas.github.io/spoolway/, built by `.github/workflows/pages.yml` from `docs/`. (#309)

### Upgrading
- Install or update with `npm install -g spoolway@0.5.0`, or run it without installing via `npx spoolway@0.5.0`.
- The `spoolway` wrapper package now selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64. `@spoolway/win32-x64` stops at 0.4.0 and is not published for this release.
- After upgrading, run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.5.0

## 0.4.0

### Highlights
- `/spoolway-plan` now writes a machine-readable copy of the approved plan into a `<script type="text/markdown" id="plan">` block at the foot of the page, and `/spoolway-tasks` reads that block instead of parsing the rendered page; a plan revision only needs the block rewritten in the same pass as the rest of the page. (#134)
- `spoolway update` now writes the checkout it is run in (`repo.checkout`) rather than always the project root (`repo.root`), so running it inside a linked worktree updates that worktree's own tracked files, config and `.gitignore` instead of the main checkout's; it prints a `checkout:` line first, the same way `pipeline`, `config` and `doctor` already do. (#132)
- Status Log entries are now stamped with a readable local `YYYY-MM-DD HH:MM` wall clock instead of a UTC RFC 3339 timestamp, so a task's own history reads the way a person on the board would say it. (#133)

### Breaking changes and migration
- A `--pass` out of a staffed `blocked` step now carries the task to that step's `on_pass` (or back to itself for a command step) instead of always advancing past it, and a `--pause`, `--fail` or `--block` from that lane now hands the task back to the step it blocked on via `spoolway resume` — before, all three outcomes advanced the task past the blocked step. The `unattended.skip_blocked_lane` config key that used to control this is retired: `spoolway config get unattended.skip_blocked_lane` and `spoolway config set unattended.skip_blocked_lane <value>` now fail with `no config key` instead of resolving it. Delete any `unattended.skip_blocked_lane = ...` line from `.spoolway/config.toml`; a config that still names it loads with a note that the key is no longer read and drops it on the next save. (#147)
- `spoolway template contract` now lists three template shapes instead of four. `.spoolway/templates/task-log.md` (and the shipped `assets/task-log.md` fallback) is retired — the Status Log/Handoff/Blocker wording a lane is told to write is fixed and built into the binary rather than project-overridable. Delete any project-local `.spoolway/templates/task-log.md`; it is no longer read. (#135)
- `spoolway pipeline gen` is retired, along with the `[pipeline_gen]` config table it read (a project still carrying one loads it and drops it on the next save). A missing `.spoolway/pipelines/` directory is no longer answered from the pipelines built into the binary — it now reports the same `no pipelines defined` error an empty directory already gave. The `spoolway-tasks` skill no longer offers to generate a pipeline for a plan; where a project has none, it installs the two shipped pipelines with `spoolway init --provider` instead. Run `spoolway init` to restore the shipped pipelines and prompts on a project that has neither. (#261)

### Removed
- **Windows support.** The last release carrying a Windows binary is 0.3.x. Windows was always marked experimental and never had a headless backend. Run the Linux build under WSL: `wsl npm install -g spoolway`. `@spoolway/win32-x64` is deprecated on npm; published versions still install.

### Reliability
- A Windows process that lost the race to migrate a project's legacy state directory (the `~/.spoolway/<name>/` → `~/.spoolway/<label>-<id>/` move from 0.3.0) could surface a bare "Access is denied" error out of a migration that had in fact just succeeded beside it — Windows reports a losing racer's rename as `ERROR_ACCESS_DENIED`, not the `ENOENT` spoolway checked for. The race is now read off the outcome (the legacy home gone, the id-keyed home standing as a directory) rather than off one errno, and a rename Windows is refusing over a held handle is retried for up to 500ms before it is treated as a real failure. (#149)
- The same legacy-home migration had a second, platform-independent race one step further on: a process finishing an interrupted migration could hold a stale parse error over `project.toml` after a competing migration finished upgrading that same record in the window between the two, surfacing a raw `missing field id` out of a migration that had already succeeded. The record is now judged off a fresh read taken at the point of failure, not off the read that produced the now-stale error. (#151)
- The anchor-tab sweep no longer targets tabs opened on the project checkout itself, only tabs on a task's own worktree, fixing a bug where a person's own workspace on the checkout — or the dispatcher's own tab — could be swept as if it were a stale task tab. (#131)

### Upgrading
- Install or update with `npm install -g spoolway@0.4.0`, or run it without installing via `npx spoolway@0.4.0`.
- The `spoolway` wrapper package selects one of five platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64 and darwin-x64.
- After upgrading, run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.4.0

## 0.3.0

### Highlights
- Spend now reaches outside the dispatcher: naming a directory in `[watch] dirs` (`spoolway config set watch.dirs ~/notes`) banks its own agent sessions — planning, skill runs, anything run by hand — as the project's own spend, alongside the lanes rather than invisible to them. (#112, #115)
- `spoolway eval` gains two ledger views for that directory spend, `dirs` (one row per watched directory) and `sessions` (one row per session outside the lanes), reachable with `tab` beside `pipelines`, `steps` and `runs`. (#120)
- `spoolway spend` can now group by `project` and `month` and take `--all`/`--project`, so a monthly bill or a cross-project split no longer needs external scripting. (#115)
- A pause on the board can wait for the step it would interrupt: `s` on a pause panel schedules the pause instead of cutting the running step short. (#110)
- `spoolway update` now asks npm for the actual latest version when it runs, on a short bounded lookup, instead of trusting a cache that has not caught up yet; it still falls back to that cache if npm cannot be reached in time. (#100, #101)

### Breaking changes and migration
- A project's own state directory has moved from `~/.spoolway/<checkout name>/` to an id-keyed `~/.spoolway/<label>-<id>/`, where `<id>` is stamped once into the project's `.git` directory and shared by every branch and worktree of that clone. The first `spoolway` command run against an already-initialised project after upgrading migrates its existing `~/.spoolway/<name>/` home onto the new location automatically; nothing manual is needed for a project claimed for the first time on this version. The move refuses to run while a dispatcher still holds the old home's lock, or while one of its worktrees is checked out and in use, to avoid moving the ground out from under live work — let the run finish or stop it, then run any `spoolway` command once to complete the migration. (#106, #108, #118)

### Reliability
- A pane that reported busy for a moment — a Windows quirk under load — could park a task that was never actually stuck; a busy pane is now retried instead of treated as a dead end. (#119)
- Windows resolves the same directory three different ways — an 8.3 short form, git's own long form, and `canonicalize`'s verbatim `\\?\` form — and half of spoolway compared paths without normalising first, so a checkout could read as a different checkout from its own recorded root, or a scratch worktree as outside the scratch directory holding it. Every path spoolway compares or hands to git now goes through one spelling. (#124)
- A tmux client connecting while the last session's server is still shutting down hears `server exited unexpectedly`, not `no server running`; spoolway recognised only the latter and could surface a shutting-down server as a real error. Both messages, and every other way tmux reports no server, now read the same. (#125)
- A workspace now reuses the tab it already has instead of opening a new one, and leftover anchor tabs from earlier runs are swept up rather than left behind. (#117)
- A command step's pane now closes once the command is over, wherever the task has gone since — it no longer lingers if the task moved on to a different step or lane in the meantime. (#113)

### Upgrading
- Install or update with `npm install -g spoolway@0.3.0`, or run it without installing via `npx spoolway@0.3.0`.
- The `spoolway` wrapper package selects one of six platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64, darwin-x64 and win32-x64.
- After upgrading, run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.3.0

## 0.2.0

### Highlights
- Cron jobs run a routine on a schedule, with a `spoolway jobs` screen to write one from and a catch-up pass so a window between two dispatcher passes is never missed. (#17, #20, #86)
- Stopping a run no longer takes anything down: lanes, worktrees and branches stay exactly where they are, so a stop is a pause rather than a teardown. (#68)
- Everything that holds a task for a person — a gate, a question, a park, a lane that went quiet — now reads as `paused` and resumes with one key. (#50, #51, #63, #77)
- `spoolway doctor` refuses to start a run that cannot succeed, naming the missing piece and the command that supplies it, and opens a real pane instead of leaving the check to fail silently later. (#69)
- Model prices come from a layered table refreshed straight from litellm, with `spoolway models refresh` and an age report, so spend is priced against current rates rather than whatever shipped. (#36, #38, #42)

### Breaking changes and migration
- A project must be claimed by `spoolway init` before any other command will run in it. Earlier versions created the project's state directory silently on first use, which let a checkout on the wrong branch quietly adopt a directory belonging to something else. Run `spoolway init` once in each checkout you use; projects already initialised need nothing.
- `spoolway handover` and `spoolway adopt` are gone. The work they did is carried by `spoolway stack` and the ordinary pipeline steps; remove any script that calls the retired verbs.
- `spoolway queue list --json` reports `"state": "paused"` where 0.1.0 reported `waiting_on_you`. Update any script matching on the old value; the `next` field still says which kind of hold it is.
- Retired settings are now dropped rather than refused: a config carrying `tear_lanes_on_stop` (or its older spelling `cleanup_on_stop`), or a pipeline step carrying `cleanup:`, still parses, loads with a note that the key is no longer read, and is removed on the next save.

### Commands
- `spoolway override` reads a patch layer from outside the checkout and applies it to pipelines, prompts and config at dispatch time, stamped and confirmed before it runs; `spoolway override promote` and `drop` manage what's active. (#76, #78, #82)
- `spoolway template` and `spoolway hook` print the pipeline and step conventions that skills previously had to hardcode, so a skill reads them from the binary instead of guessing. (#74)
- `spoolway whats-new` prints the changelog record for the version currently installed, or a chosen range with `--since`. (#37)

### Queueing
- A task document may name its own `base:`, so one checkout can queue work against several long-lived branches. A document that leaves it out is still based on the branch the checkout has out.
- `spoolway queue remove <task>` takes a task out of the queue and carries its document back to pending, refusing anything with a lane, a command step or a worktree still in flight.
- `spoolway queue add --dry-run` validates a batch and prints the project, home directory and base it resolved without writing anything.

### Reliability
- A command step's exit file could be read while the wrapper was still writing it, and empty content was treated as exit code 1, so a step that had actually succeeded could be routed down `on_fail` at random. Reading now waits for a real answer instead of guessing at a half-written file. (#97)
- Deleting a finished run's leftover status files could silently fail on Windows, because a just-exited wrapper's handle can still hold them; a step re-run at the same key could then be routed on the previous attempt's exit code without having run at all. Those files are now emptied when they cannot be deleted, which a stale read can no longer mistake for an answer. (#98)
- On Windows, re-running a command step could also lose the previous run's log to the same lingering-handle problem; the rename that rolls it aside is now retried for up to two seconds before giving up. (#97)
- Stopping an already-finished run could signal the wrong process on Windows, because a recycled process id can belong to something else by the time the stop reaches it. Stopping now checks that the run is still actually running before it signals, on Windows only; Unix's process-group signal is unchanged, since it is still correct to reach a group whose leader has already exited. (#99)

### Fixes
- On Windows, a job whose `routine` began with a leading `/` escaped `.spoolway/routines/` and resolved against the drive root instead. Such a path is now refused on every platform, as it already was elsewhere.

### Upgrading
- Install or update with `npm install -g spoolway@0.2.0`, or run it without installing via `npx spoolway@0.2.0`.
- The `spoolway` wrapper package selects one of six platform packages at install time: linux-x64-gnu, linux-arm64-gnu, linux-x64-musl, darwin-arm64, darwin-x64 and win32-x64.
- After upgrading, run `spoolway whats-new` to read this record back from the installed binary.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.2.0

## 0.1.0

### Highlights
- A model-free dispatcher moves tasks through declared pipeline steps without spending an LLM call on orchestration.
- Each task runs in its own git worktree, so concurrent agents do not overwrite one another's changes.
- Claude, Codex, and Pi agents can share a pipeline, with tmux and herdr providing interactive lane control.
- Stacked pull requests, unattended runs, repeatable routines, and a built-in spend ledger keep longer workflows reviewable.
- Prebuilt npm packages cover Linux, macOS, and Windows, while source installation remains available through Cargo.

### Packaging
- Publishing can safely resume after a partial npm release by skipping platform packages whose exact version already exists.

Release: https://github.com/marvingygas/spoolway/releases/tag/v0.1.0
