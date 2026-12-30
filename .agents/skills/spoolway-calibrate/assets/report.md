# Filling the report page

The calibration report is one HTML page. This file says how to fill it. You do not need to open
`report.html` to do that.

## Copy the page

Copy `assets/report.html` with `cp` to `<plans>/<YYYY-MM-DD>-calibrate.html`. `<plans>` is the
folder on the `plans:` line of `spoolway config path`. `<YYYY-MM-DD>` is today.

Never write the page whole. It holds two logos as base64 text, and a whole-file write can break
them. Change it only with Edit, one slot at a time.

Do not touch the stylesheet, the rail, the logos or the script at the foot. The script draws
every chart from the data block. A report is one page per run, so never reuse an old one.

## Find the slots

Every spot you fill is marked `[[like this]]`. List them with their line numbers:

```
grep -n '\[\[' <path>
```

Edit each line the grep names. Never open the page to read it.

Four HTML comments mark what repeats. Copy a whole marked block to add a row or a finding.
Delete a whole block that has nothing to say.

```
grep -n '<!-- /\?\(verdict-row\|change-row\|finding\|kind\)' <path>
```

The comments stay on the finished page.

## The divide rule

Every figure on the page is divided by the task's complexity. That means USD, tokens, turns and
hand fixes are all written per point. Pass rates are weighted by complexity. A count of tasks
stays a count. Never write a raw total of dollars or tokens.

## The head slots

- `<title>` and the rail's slug: the report date, `YYYY-MM-DD`. The title reads "Calibration
  <date>" and the slug is the date alone.
- The path line: the absolute path the page is written to.
- The meta line: where the findings start, where the trends start, and how many tasks were
  counted. It reads like "spoolway · findings from every run since the last report on 2026-12-16
  · trends from every run since 2026-08-21 · 58 tasks, 54 with a complexity, 4 left out". On a
  first run, write "no earlier report" in place of the first date.

The box under the meta line is fixed text. Leave it as it is.

## The data block

The block `<script type="application/json" id="data">` holds all the numbers the charts need.
Replace each `[[slot]]` in it. Keep the result valid JSON: quotes around strings, no trailing
commas, no comments. Numbers are plain numbers, never strings. **R** means the field must be
there. **O** means you may leave it out.

The block has three lists: `tiles`, `expensive` and `pipelines`. A list may be empty. An empty
list draws nothing.

Add two more fields on a new line right after the opening `{`, with Edit. The page script
ignores them. The next run reads them.

- `"made"` (R): today's date as `"YYYY-MM-DD"`. The next report starts its findings here. Add
  it last, as the final edit, once no `[[slot]]` is left. Until then the page is not a report.
- `"applied"` (R): the rows the person applied. It starts as `[]`. Each entry is `{ "row": 4,
  "change": "<the change in one plain sentence>", "date": "YYYY-MM-DD" }`. Add an entry for each
  row you apply, with Edit, when you apply it.

### `tiles`

Four tiles, in this order: USD per point, Tokens per point, Pass rate, Hand fixes per 100
points. Each one has:

- `label` (R): the tile's name, as above.
- `value` (R): the current figure as text, such as `0.21`, `412k` or `81%`.
- `delta` (R): the change as text, starting with `▲` or `▼`, such as `▼ 12% since the last
  report`. Write `no earlier report` on a first run.
- `tone` (R): `good` when the change helps the person, `bad` when it hurts, `muted` when it is
  too small or too new to call. A rise in USD per point is `bad`. A rise in pass rate is `good`.
- `series` (O): the figure over time as numbers, oldest first, one per run window. Fewer than
  two numbers draws a short dashed line instead of a chart.

### `expensive`

Up to five tasks, the most expensive for their complexity. The page sorts them and draws the
bars, so the order you write does not matter. Each one has:

- `task` (R): the task name.
- `pipeline` (R): the pipeline and its version, such as `impl 1.3`.
- `complexity` (R): the task's complexity as a number. Leave out a task that has none.
- `usd_per_point` (R): USD divided by complexity.
- `tokens_per_point` (R): tokens divided by complexity, as a whole number.
- `turns_per_point` (R): turns divided by complexity.

### `pipelines`

One entry for each pipeline that ran. Each one has:

- `name` (R): the pipeline's name.
- `value` (R): the latest USD per point as text, then `▲` or `▼`, such as `0.21 ▼`. Use `·`
  when there is no trend.
- `tone` (R): `good`, `bad` or `muted`, as for tiles. A `bad` pipeline gets a red border.
- `series` (O): USD per point over time, oldest first, one number per run window. Fewer than
  two numbers draws a short dashed line and the words "not enough runs yet".
- `versions` (O): the pipeline's versions, one per shaded band. Each has `label` (R), such as
  `1.3`, and `from` and `to` (R), which are positions in `series`, counting from 0. A pipeline
  with one version has one entry that spans the whole series.
- `commits` (O): the positions in `series` where you committed to the pipeline, as numbers.

## The Verdicts section

Every pipeline, step, model and effort level gets one verdict. The first slot is the row of
chips. The first chip says how many were checked. Then add one chip for each verdict kind that
has rows: drop, lower, merge and keep. Use the class `drop` for Drop, `change` for Lower and
Merge, and `keep` for Keep.

Then write one `verdict-row` for each verdict that is not Keep. Also write one for a Keep that
needs explaining, such as a pipeline that ran too few times to judge. Each row has:

- Pipeline: its name.
- Step: the step's name. For a verdict on a whole pipeline, write `<span class="muted">all
  steps</span>`.
- Model and effort: such as `Sonnet, medium`. For a whole pipeline, write `<span
  class="muted">none</span>`.
- Verdict: a chip with the class and words from the chips row. The words are `Drop`, `Lower to
  <model>`, `Merge into <step>` or `Keep`.
- Why: one or two plain sentences with the numbers, divided by complexity.

The last row says how many more rows were all Keep, such as "30 more rows, all Keep". Delete it
when every row is already shown.

## The Last changes section

This section covers what the person applied after the previous report. In the heading sentence,
write the previous report's date. Take the rows from `"applied"` in that report's data block.

Write one `change-row` for each finding that was applied. Each row has:

- The number the change had in the old report.
- The change, in one plain sentence that stands alone. The reader does not remember the old
  report.
- The date it was applied, `YYYY-MM-DD`.
- What happened since. This is a chip and a sentence. The chip says `It worked` with the class
  `keep`, `It did not work` with the class `drop`, or `Too early to tell` with no class. The
  sentence gives the numbers since the change, divided by complexity. It also says what the next
  report should check.

On a first run there is no earlier report. Delete the heading sentence and the table, and write
one sentence in their place: "No earlier report." When there was an earlier report but nothing
was applied, keep the heading sentence, delete the table, and write "Nothing from the last
report was applied."

## The Findings section

Number the findings from 1. Do not restart the numbers for each kind of fix. Group them under
one `<h3>` for each kind, in this order: Pipeline, Prompt, Config, Template, Skill, Script,
Test, Source, Docs. Leave out a kind that has no finding. Inside a kind, the finding that saves
the most comes first.

The `<h4>` of a finding is the change, as an instruction, such as "Remove the e2e step from
impl". The five parts below it are all required. A reader who does not remember the last report
must be able to act on the finding without opening anything else.

- What it is: say what the pipeline, step, prompt or file is and what it does. One or two
  sentences.
- What we saw: the numbers, divided by complexity, and the runs they come from. Name the window.
- Why it matters: what this costs the person, in USD per point, turns or send-backs. One
  sentence.
- What to change: the exact edit. Put each file path, key and value in a `<code>` tag. When
  there are two ways to do it, give both and say which to take.
- Tasks: the names of the tasks the finding rests on. Name up to three, then write "and N
  more". For a prompt or template finding, quote the lane's own words after the task name.

The page has no Risk, Reward, Saves, Seen in or Check column. Do not add one. The order of the findings shows which saves most, and each finding's words say the rest.

## Never

- Never leave a `[[slot]]` on the finished page. Fill it or delete its block.
- Never type a colour. Every colour on the page is a token that follows the theme.
- Never add a chart of your own. The script draws only what the data block lists.
- Never write a figure that is not divided by complexity.
