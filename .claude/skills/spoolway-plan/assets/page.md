# Page mechanics

The markup mechanics for a plan page: how to get the skeleton onto disk, what each `[[slot]]`
takes, how a record's and a mockup's markup is built, and the proof block. `SKILL.md`'s step 4
opens this at the point it fills a page; step 5 opens it again for a revision. Nothing here is
judgement — what a decision says, how a mockup is drawn, how a task is sized — that is
`SKILL.md`'s, argued once and not repeated here.

**The page carries no tasks.** It ends at the Mockup, and nothing on it is left for later. A
breakdown is a set of tasks written beside the page, into the pending
directory — see `SKILL.md`'s step 7 — never markup appended here.

## Copy the skeleton

`cp assets/template.html` to the plan file — by default
`<plans>/<YYYY-MM-DD>-<slug>.html`, where `<YYYY-MM-DD>` is the day the plan is cut, and
`<slug>` folds the goal to lowercase, digits and hyphens.

**`<plans>` is the folder on the `plans:` line of `spoolway config path`, and never a path built
from the repo's name.** A folder named after the repo alone is one no lane can read, so every task
cut from the page would have to copy it in first. That line names the right folder in repo
mode and in home mode.

**The date belongs to the filename alone.** The slug is what is left once it comes off —
`e2e-runtime`, never `2026-09-19-e2e-runtime`. That is the string the page carries and the string
the breakdown's `group:` takes, so a plan cut twice in a week is one name, not two.

**Never write a plan into the checkout.** Nothing resolves this path — it is a convention this
skill holds, so it holds only as long as you follow it. A page under the repo's own
`.spoolway/` is untracked, sits in everybody's `git status`, and rides along in a clone that was
never meant to carry it. A person who wants it somewhere else says so, and you copy there
instead; the repo is not that somewhere.

**Never Write a plan page whole**, to create it or to fill it. The two lockups are about 3,900
characters of base64 between them, and a whole-file Write re-emits every one of those characters
through a model. `cp` makes them identical by construction; a Write makes them identical only as
long as nothing slips, and eventually something does — a run of `A`s swallows four real
characters, the zlib stream stops inflating, and the page paints the word "spoolway" where the
logo goes.

## The palette: what is re-pitchable

**One thing in the `<style>` block is meant to be re-pitched: the ten values under "SUBJECT" in
`:root`** — `--paper`, `--surface`, `--ink`, `--rule`, `--accent`, each in a light and a dark
value. A plan is read once, by one person, about one subject, so take its accent and neutrals
from that subject's own world — change them there and nowhere else; a hex typed anywhere else on
the page is a colour the theme toggle throws away.

**Everything else in the `<style>` block is already decided and is not yours to edit** — the
rail, the card and figure styles, the whole of it. Restyling a plan is a wrong idea, not a
missing setting: a plan is read once and archived, and a page arguing in a house style of its
own is a page a reader has to re-learn. The two lockups are inlined as data URIs and are not
slots either — leave the `<img>` tags exactly as they are.

**Optional: `--ui-brand` and `--ui-ground`**, when the page carries a `.frame.raw` screen —
the other product's own brand colour and page ground, declared in the same `:root` block. Take
both from that product's real chrome; they are the only two colours a raw figure needs named,
and everything else it paints inline. They sit outside the theme deliberately, because a
screenshot of somebody else's UI has no dark mode.

**Optional: one hue per part**, `--l-<part>: #......;`, when a plan has a natural set of parts
and the colour should mean the same thing in every drawing it appears in. Declare each one in the
same `:root` block as the ten, named for the part. If a token needs lifting on the dark ground
the way the ten are, add its own guard beside the ten's two, since the rest of the stylesheet has
never heard of it. Skip this entirely and every figure uses the accent.

## Fill from the slot list, never from a read

Every fillable spot is marked `[[like this]]`. Find them all, with their line numbers, in one
command — never open the page to read it:

```
grep -n '\[\[' <path>
```

Edit each line the grep names, in place, with **Edit**. The stylesheet and the two lockups carry
no marker and are never touched.

**A page needing more records than the skeleton has copies a block, never improvises one.** Four
HTML comments mark what repeats — `<!-- dec -->…<!-- /dec -->` around a decision, `<!-- step
-->…<!-- /step -->` around a mockup step, and `<!-- rail-dec -->` / `<!-- rail-step -->` over
the rail line each one needs. Find them the same way, and copy or delete whole marked blocks:

```
grep -n '<!-- /\?\(dec\|step\|rail-\)' <path>
```

The skeleton ships two decisions and three steps. Three decisions and two steps is a copy and a
delete between markers — not a reason to open the file and read it.

**The markers stay on the finished page.** They are HTML comments, they reach no reader, and a
revision at step 5 adds a record the same way the first fill did. Stripping them is a pass over
the page that buys nothing.

## What each slot takes

- `<title>` and `.slug` — the plan's own slug, the same string twice. The file's stem is not
  it: the leading `<YYYY-MM-DD>-` comes off first.
- The rail's nested lists — one `<li>` per decision and mockup step, added or removed to
  match what the page actually has, each `href`/`id` pair using the same slug. The index
  scrolls on its own once it outgrows the viewport, so a long one costs the reader nothing
  and is never a reason to trim the page down to fit.
- `<h1>` — when step 1 read a tracker item, the item's ref and then its title, both from
  `spoolway issue show`, such as `KAN-15 Standalone download`. A ref that is a bare number is
  written `#<n>`, such as `#57 Standalone download`. A plan with no tracker item keeps its slug
  as the heading.
- `.tagline` — what is being built, in five words.
- `.where` — the absolute path this page is written to; a fact you already have, never a
  question for the person. Its second line, `.source`, takes the `url` from `spoolway issue
  show` as both the `href` and the link text. Delete the whole line when step 1 read no item
  through `spoolway issue show`.
- Context's `.standfirst` — one block of at most three sentences. It opens on the outcome this
  plan means to produce, in a sentence a person can approve or reject. Then it says what is true
  today and the pressure on it. It is the page's lead, and nothing stands above Context but the
  name, the tagline and the path.
- Context's `.tree` block — every path the plan touches, drawn once as a folder tree. Draw it
  with `├──`, `└──` and `│`, the way the `tree` command prints it. Sort each
  folder's entries as `tree` does. Write each folder once. A folder that holds only one folder
  is joined with it on one line, such as `.github/workflows/`. The repo gets no top line. Each
  file keeps its note on the same line, in a `<span class="note">`. Pad the file names with
  spaces so every note in the block starts in one column, across folders and trees. A file
  outside the checkout goes in a second tree below the first, headed by its folder written from
  `~`, such as `~/.spoolway/`. The block scrolls sideways and never wraps. Records carry no tree
  of their own.
- Each decision's `<h3>` — the decision stated as a decision, not a component.
- The decision's paragraph — at most four sentences: why this is a choice at all, and what to
  look at in the figure.
- The decision's figure — drawn or mocked, per "The record's figure" below. It has no caption,
  and no paragraph follows it.
- `.change` — the record's last line, painted highlighted: one plain sentence stating the
  change that will now happen. The slot takes the sentence alone; a CSS `::before` rule paints
  "After implementation: " ahead of it — never type the prefix yourself.
- Each mockup step's `<h3>` — two or three words naming the moment — and its figure. Nothing
  else: no caption, no note under a panel.

## The drawing vocabulary

Every class an inline `<svg>` may use, so that a figure is written without opening the skeleton.
Nothing outside this list is themed, and a hex typed into a themed drawing is a colour the toggle
throws away.

| Class | On | Paints |
|---|---|---|
| `.node` | `rect`, `circle` | a box: surface fill, rule stroke |
| `.edge` | `path`, `line` | a connector: faint stroke, no fill |
| `.mark` | any | the chosen one: accent stroke, no fill |
| `.tip` | `polygon` | an arrowhead: faint fill, no stroke |
| `.sub` | `text` | a sub-label under a node: mono, 10.5px, faint, letterspaced — set it in caps |
| `.lead` | `path` | a thin leader from a label to the thing it names |
| `.grid` | `path`, `line` | a separator or axis: rule stroke |
| `.wait` | `path` | a gap, a delay, a route being dropped: dashed and faint |
| `.tick`, `.dur` | `text` | mono 10px tabular figures for a timeline; `.dur.end` right-anchors |
| `.who` | `text` | a lane or actor label: mono 11px |

`text` with no class takes the sans face and the ink colour, and `font-size` is yours as a plain
attribute. Three grounds hold these: **`.frame`** follows the theme and is the default;
**`.frame.lit`** pins a light ground for a drawing whose own colours carry meaning; and
**`.frame.raw`** is for a figure that *is* somebody else's product screen.

**Inside `.frame.raw` there is no vocabulary at all** — the stylesheet does not reach in, so it
is plain SVG with plain attributes and what you write is what paints. Draw it the way you would
draw a screen asked for on its own, with no page around it. `--ui-ground` sets the frame behind
it; never put `.raw` and `.lit` on the same frame.

## The record's figure

A figure argues the decision; the prose around it only says what to look at.

- **A drawing** — `<div class="frame">` around an inline `<svg>` — for a decision about how parts
  connect. Use the `.node` / `.edge` / `.mark` classes so it follows the theme; add `.lit` to the
  frame only when the drawing's own colours carry meaning.
- **A mock** — `<div class="mocks">` — for a decision that lands in a file, a command's output,
  or a screen. `.mock.was` holds the artifact as it is today, marked with `<span class="gone">`;
  the next `.mock` holds it as proposed, marked with `<span class="new">`, and a `<span
  class="tag">proposed</span>` in its bar. Drop the `was` panel only for something that does not
  exist yet. A command's output takes the three-dot bar — `<span class="dots">` — with the
  command itself as the bar's text.
- **Never two figures, and never two panels of one figure, side by side.** Every panel and every
  drawing takes the column's full width, one per row; half a column clips the line that carries
  the change. `.mocks` already stacks its panels — do not fight it with a grid.
- **Where a panel's contents come from is `SKILL.md`'s rule, not this file's** — read it there.
  The markup half is only this: a thing that does not run yet names the bound it was drawn to
  hold in a `<span class="tag">` in the panel's bar, where a real artifact would have carried
  its path.
- **A scenario figure, once the pick is confirmed, is tagged, never moved or deleted.** Its bar
  holds `<span class="tag">picked</span>` or `<span class="tag">not picked</span>`. The same
  word goes in the scenario's heading in the plan block.
- Source is welcome as supporting material under a figure that has already said what the code is
  for — a `<pre>` inside the same `.mock`, or beside it — never as the first thing in a record.

## The machine copy

The `<script type="text/markdown" id="plan">` block at the foot of the page, above the page's
script, carries the plan's own words a second time, for a reader that opens the file rather than
a browser — `spoolway-tasks` reads it by name and learns nothing about the markup around it.

**Fill it last, in one pass once the rest of the page is done** — never mirrored slot by slot as
each section above it is written; the block is prose written once, not markup kept in step with
markup. It carries every heading, every paragraph, every mock panel and every decision's
`change` line, from Context through Mockup, in the page's own order. The
change line starts with "After implementation: " written out in full. A figure that has no Markdown form of its own appears as `[figure] `
followed by that figure's `aria-label`. A revision rewrites the whole block, the same pass it
rewrites the prose and figures it followed.

## The proof block

Run before you say a word, after every fill and every revision:

```
grep -c '\[\[' <path>                          # must be 0
grep -c 'class="change">After implementation' <path>   # must be 0
diff <(grep -o 'iVBORw0KGgo[A-Za-z0-9+/=]*' <path>) \
     <(grep -o 'iVBORw0KGgo[A-Za-z0-9+/=]*' <skeleton>)   # must print nothing
```

`<skeleton>` is `assets/template.html` beside this file — the same one the `cp` came from. A slot
left behind reaches the reader as gibberish; a non-zero second count means the prefix was typed
by hand, so it now paints twice; a non-empty diff means a lockup did not survive the copy and the
rail will paint the word "spoolway" where the logo goes. Fix whichever of these fires and re-run
until the block is clean — never mention the loop to the human.

## Revising a plan

Edits to the sections that change, never a Write of the whole file: the lockups on a page that
already exists are correct, and re-emitting them is how they stop being. Re-run the proof block
above when done.

A page whose tasks have already been cut is still just a page — there is nothing on it to freeze
or to stamp. The tasks are what carry the breakdown, and revising the page above them does
not revise them. Say so to the human: whatever is still pending, or already in the queue,
describes a shape this revision has moved past, and re-cutting is step 7's decision, not a side
effect of an edit here.
