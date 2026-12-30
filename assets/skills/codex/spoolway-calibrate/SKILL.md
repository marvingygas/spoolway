---
name: spoolway-calibrate
description: Read every spoolway run since the last report and write a cost report as one HTML page. It gives a verdict for every pipeline, step, model and effort level. It lists numbered findings. Then apply the rows the person picks. Use when someone wants to learn from finished work and tune how spoolway runs.
disable-model-invocation: true
---

# spoolway-calibrate

This skill finds where spoolway wastes money or time. It writes the findings as a report page.
Then it applies the changes the person picks.

## 1. Find where to start

1. Run `spoolway config path`. The `plans:` line is the plans folder.
2. Take the newest `*-calibrate.html` file there whose data block has `"made"`. Skip any file
   without it, because that report was never finished. Its `"made"` date is the start.
3. With no report, the start is the first run.

## 2. Read the runs

Read every run since the start for findings and verdicts. Use real records and not memory.
The charts, the tile figures and every before and after figure need older runs too. Read them
with the same commands and no `--since`.

- `spoolway eval --by task --json --since <start>` lists the runs. Use `--by step` and
  `--by version` for steps and versions. `docs/eval.md` explains each column.
  The `--by task` output is large. Write each command's output to a file in a temporary folder
  outside the project, such as one `mktemp -d` makes. Then read only the columns you need with
  `jq` or a short script. Never print it whole.
- Archived task files are in the project home's `archive/`. The home is the folder above the
  `output.dir` that `spoolway task contract` prints. Read `## Status Log`, `## Handoff` and
  `## Blocker` in each. They say why work went back, blocked or looped.
- `spoolway eval` still has the figures of archived tasks whose files were deleted. Use its
  figures for those tasks.
- The problem log is `~/.spoolway/logs/<label>-<id>.log`. Failed command logs are in the folder
  beside it. If they are missing, go on without them.
- Read the pipelines, prompts, templates, settings and skills those runs used. Read the scripts
  and tests the lanes tripped over.
- Read the person's own work as evidence:
  - Hand fixes on a run.
  - The tasks they wrote. Compare them with what lanes had to find out alone.
  - Their commits to `.spoolway/`. Compare cost before and after each commit.
- A fact that lanes found alone in two or more tasks is a template finding. Name the section or
  line the task template should ask for.

## 3. Divide by complexity

Divide every cost, token, turn, block and hand-fix figure by the run's `complexity`. Weight
pass rates by it. Do not divide a count of tasks. Count the runs with no complexity. Leave them out
of every figure. Never write a raw total.

## 4. Give verdicts

Give one verdict, with one line of evidence, to each of these:

- Every pipeline: keep, merge or drop.
- Every step: keep, merge or drop.
- Every agent step's model and effort: keep, lower or raise.

Say so when a pipeline ran too few times to judge. Compare a version with an earlier one on
tasks of the same complexity. A cheaper version may only have run simpler tasks.

## 5. Write findings

Each finding has What it is, What we saw, Why it matters, What to change and Tasks. Write it
so a reader who does not remember the last report can act on it. Every verdict other than keep also
becomes a finding.

- Trace each finding from the task record to its cause. Say which part is evidence and which
  part is a guess.
- Never propose a change to permission mode, allow lists or sandbox settings.
- Never add knowledge to the prompt of the step that does the main work. Move the fix to a
  cheaper step, a gate or a skill.
- A review that sends work back is normal. It is a finding only if another file could remove
  the cause.
- Keep prompt fixes exact and short. Name stale text and the reason to remove it.
- If a fix is too large to make here, such as a refactor, say so. The person then picks a direct
  edit or a queued task.

## 6. Write the page

Read `assets/report.md` beside this skill. It says how to copy `assets/report.html` and fill each
slot. It also says how to write Last changes and how to mark the data block. Never write the
whole page at once.

Write the page and the chat text in plain English. Use short common words and one idea per
sentence. Use no semicolons and no jargon. Follow ISO 24495-1.

After the page is written, print these two lines and nothing else:

```
Report is ready: <absolute path of the page>
Name the rows to apply, such as 2, 5, 9.
```

## 7. Apply rows

Change nothing until the person names rows. Then apply exactly those rows.

- For a prompt, pipeline, template or config, read its contract from the spoolway binary first.
  Use an override for a trial and a tracked edit for a change that should stay. Then run
  `spoolway pipeline check`.
- For a skill, script, test or source file, make a tracked edit in the style of the code around
  it. Run the project's own checks for what you touched.
- Never edit archived task records.

Mark each applied row in the report's data block, in `"applied"`, as `report.md` says. Then
print these four things:

- A table of `# | Changed | File`.
- The result of the checks.
- The line `Rows <n> are marked as applied in <page name>.`
- One `Undo:` line with the `git checkout` command.
