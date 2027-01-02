---
name: spoolway-plan
description: Planning for spoolway. Work out what the human wants, settle every question, and write the shape as one self-contained plan page — offered, not assumed. Cuts the task breakdown into the pending directory once approved — nothing is decomposed while the shape is still argued.
disable-model-invocation: true
---

# spoolway-plan

Turn one goal into a decision record a human can approve, published as one self-contained plan
file. **The page is offered, never assumed** — a person who has settled the shape out loud may
go straight to cutting tasks. The breakdown into tasks happens only once approved, and lands
beside the page as tasks rather than on it — see "Cut the tasks" below.

**This is planning, until the human says otherwise.** Nothing here writes code or starts a
dispatcher — writing a task does not queue it. Fixing something is a task for a lane,
not this session.

**`cp` and Edit reach exactly two places: the plan file, and the tasks step 7 writes.**
Not the source you just read to understand it, not the typo you noticed, not this skill. Read
anything; change nothing else — a fix made here is an unreviewed change on whatever branch the
session sits on, landing under a task describing a starting state the code is no longer in. What
you found while reading becomes a decision, a line of context, or a question. Print that question in chat before the cut, and end the turn there.
The person makes it a task or rules it out of scope. It never becomes an edit, and no request lifts this.

## Understand the intent, then settle every question

A person describing a detailed solution is telling you about a problem — take the solution as
evidence, not the specification. Work out what they are trying to **achieve**, and read enough
code to know how the system does that today; plan against the system as it is, not as
described. If their route isn't the best one to that outcome, say so in two sentences and offer
the alternative, then plan whichever they pick.

**The person is in the room now, and will not be later.** Every question is asked in chat
output, never written onto the page. **Do not write the page until every question is settled
out loud.** A comparison is the one exception, below.

**pi has no dialog tool, so a question is printed and the turn ends there.** Number the
questions, letter the options under each, and give every option its own consequence line.
Then stop and write nothing further — the person answers in their next prompt, by letter or
in their own words. Never answer your own question, and never carry on past one on an
assumed answer.

- **Nothing is deferred silently.** Raise every topic you would leave aside, and get a clear
  decision on it. The page never says something will be done later: a thing is decided, or
  the person puts it out of scope explicitly.
- **Never add a requirement.** The plan carries only what the person said, or picked as an answer
  of its own. Any behaviour they did not name is a question, never a line saying it is decided.
  That includes a new marker, a changed key, a rule tightened "while we're here", or a preferred
  default. Print it as a numbered question and end the turn. Read what the codebase settles. Where
  one option is plainly better, take it and say so in a line. Take the better option only for how
  something is built, never for what it does.
- **One requirement per option.** A rule tucked into an option's description is not confirmed by
  picking that option. It is asked on its own as a printed question.
- **Trace before writing.** Check this before the step that asks whether to write the page. Every
  decision and every changed mockup line must trace to the person's words or to a specific answer.
  Anything that traces to neither is asked, or removed.
- **2–3 concrete options per question**, each a real route with its own consequence — "What do
  you think?" is a delay, not a question. **Ask in batches**, up to four per turn.
- **A choice between two shapes gets drawn** — print the two figures in the output, one under
  the option it belongs to.
- **A free-text answer that asks or doubts is not a pick.** When a person types a question, or
  shows uncertainty, instead of choosing an option, never read it as a choice and never jump to a
  conclusion. In the same turn, write a clear, concise explanation of the topic they questioned in
  the session output, then ask that same question again in printed output, ending the turn there,
  with the options revised if the explanation changed them. Answers picked for the other questions
  in that batch stand. A free-text statement that is not a question gets one line saying how you
  read it and what it changes.
- **Only when the person asks to compare several scenarios or mockups, the page comes first.** Write
  it before you ask, with every scenario drawn from the blocks the page already has, laid out
  however fits. Open it and say step 6's line. Print the questions and the pick, then end the turn,
  in place of step 6's question. Step 3's *Write the plan page?* is not asked. The pick is a
  revision, so it goes through step 5. Step 6's question returns once the pick is applied. Once the
  pick is confirmed, nothing is moved or deleted. Tag each scenario figure's bar `picked` or `not
  picked`, and say the same in its heading in the plan block.
- **The page is the output; the session is not.** Once it exists, chat output is one line plus
  step 6's question — a chat copy goes stale the moment the page is revised.

## A plan is a decision record

Every plan is written on the same spine, in this order:

| Section | What goes in it |
|---|---|
| **Context** | One block of at most three sentences. It opens on the outcome this plan means to produce, in a sentence a person can approve or reject. Then it says what is true today and the pressure on it. Below it, a folder tree of every path the plan touches. It is the page's lead, with nothing above it but the name, the tagline and the path. |
| **Decisions** | One record per decision: a heading, one paragraph, one figure and a change line. The paragraph says why this is a choice and what to look at in the figure, in at most four sentences. The change line is one highlighted sentence, prefixed "After implementation:", stating the change that will now happen. |
| **Mockup** | The finished thing, drawn: the walkthrough, or the run end to end. One heading and figure per step, no prose. |
**The page ends at the Mockup.** The breakdown is not on it: a task is written into
the pending directory at step 7, and the page argues the shape those tasks were cut from.
Same headings, order and words on every plan.

**A record names a choice, not a component.** "Rename the module" is not a decision.
"Ownership moves to the run, not the task" is. The markup mechanics of a record live in
`assets/page.md`, not here.

## Draw first, then write the paragraph

**The reader is an architect, not a compiler**, approving a shape rather than reviewing a
patch, with no source in their head — argue in drawings and the artifacts a person opens, never
in prose about functions and line edits.

- **Every record has a figure.** Show code freely as supporting material under it, never first,
  never alone.
- **A decision that changes how the system behaves today is drawn before and after**:
  today's artifact in the `was` panel, the proposed one under it. A new feature has no before,
  so it takes the after panel or a drawing alone — never an invented before.
- **A figure is drawn from the vocabulary in `assets/page.md`**, which names every class and the
  three grounds — themed, lit, and `.raw` for a figure that is somebody else's product screen.
  A screen goes in `.raw` and paints its own colours; a diagram never does.
- **One paragraph per record, before the figure.** It says why this is a choice and what to look
  at in the figure, in at most four sentences. The figure has no caption, and no paragraph follows
  it.
- **Every record ends on one highlighted sentence stating the change that will now happen** —
  what is different once it lands, never a restatement of the choice.
- **The mockup section carries headings and figures, nothing else** — a two-or-three-word `h3`
  per step over the figure that shows it; a figure needing a sentence to land is not drawn yet.
- **Draw in the medium the thing actually lives in.** Work out what the person builds on
  before drawing anything: a screen belongs in that product's own chrome, a command in a
  terminal, a document as the document, an endpoint as the call and its answer. A terminal
  panel for something that never reaches a terminal is the wrong drawing, however true its
  contents. A product screen goes in `.frame.raw`, drawn as that product — its own layout,
  chrome and colours, not a generic box with the right words in it.
- **A mockup starts from the thing's own captured output** — a screenshot, a real command's
  real output — never redrawn from memory. A panel may quote a command that runs today, never
  one that doesn't. **Writing or running anything to produce a panel's contents is refused** —
  a scratch script, a prototype, a measurement is implementation, and this session does not do
  that. Something that does not run yet has no output to capture, so its bar names the bound it
  was drawn to hold — and the task that builds it carries proving that bound as a criterion.
- **A refusal or error drawn in a mockup is drawn whole**, with what to do instead. The spec
  review holds a change to every word a mockup draws, so a remedy left out gets cut from the code.

**Write in plain English.** One thing per sentence, in the shortest words that carry it.
No story, no build-up, no buzzwords, and no reaching verbs — "reads", "writes", "moves", never
"orchestrates", "leverages", "unlocks". A paragraph a tired reader gets on one pass.

Catch the paragraph that defends a decision instead of stating it ("this matters because…") in
your own draft, and draw the mechanism rather than narrating it. Verbosity's home is the
task written later, not this page: terse here, complete in the task.

**Reference, never restate.** A paragraph explaining how the system works today is stale the
day it changes; a path stays true. Name the file that already holds the ground needed, in the
path tree under Context. Every path the plan touches is drawn there once. No record has a
tree of its own.

## Procedure

1. **Understand the goal**, per above. When the goal names an issue — a ref, a link, "issue
   57" — run `spoolway issue show <ref>` first and read its title, body, labels and comments
   before anything else: a correction or a scope cut often lives in a comment, and planning
   off the body alone plans off a stale draft. Then read the relevant code yourself before
   proposing anything. Where that survey is genuinely large, spawn **one to three read-only
   research subagents** without asking: use one by default, and add a second or third only for
   independent areas that can be researched in parallel. Give each a distinct, bounded question;
   never delegate a survey small enough to read directly.

2. **Settle everything, before a single line of the page is written.** List every open question
   and put them to the person as printed questions, batched, then end the turn.

3. **Ask whether the page is wanted.** Once the shape is settled, put it to them with
   a printed question — *Write the plan page?* — two answers: **Write it** (step 4), or **Cut
   the tasks now** (step 7, no page written). A shape settled out loud is enough to cut from.
   The page is for a decision somebody has to approve, or come back to months later.

4. **New plan: copy the page, then fill it.** The skeleton at `assets/template.html`, beside
   this skill, decides what a plan looks like. **`assets/page.md`, beside it, is the mechanics
   reference: the default path, what every `[[slot]]` takes, how a record's and mockup's markup
   is built, and the proof block to run before you say a word. Open it now.**

   **Neither file is read whole, and the skeleton is never opened at all.** `page.md` carries
   the slot list, the drawing vocabulary and the markers, which is everything the markup needs;
   opening `template.html` to find out what a class paints spends thousands of tokens relearning
   what is already written down. Fill every slot from a line-numbered grep for its marker, plus
   your own edits:

   ```
   grep -n '\[\[' <path>
   ```

   Fill only Context, Decisions and Mockup. The page never carries tasks at all — not before
   approval, not after.

   **Last act of the fill: the plan block.** `assets/page.md`'s "The machine copy" section
   covers it — the `<script type="text/markdown" id="plan">` block at the page's foot, written
   in one pass once the rest of the page is done, never mirrored slot by slot as you go.

5. **Revising an existing plan is a proposal, not an edit.** Read the file first, then, before
   touching it: **summarise the change**, section by section, two or three lines each, not a
   diff; **ask whatever it raises**, in printed output; and **wait for the person to
   confirm** — "Apply it" or equivalent authorises the edit. `assets/page.md`'s "Revising a
   plan" has the rest: Edits only, the proof block re-run, and what to say when a breakdown has
   already been cut from the shape being revised. Rewrite the plan block too, the same pass, per
   "The machine copy". A new plan's first copy skips all of this.

6. **Open it, say one line, and ask.** After a new plan's first fill, open the page. Use
   `open` on macOS, `wslview` on WSL, and `xdg-open` on other Linux. You are on WSL when
   `/proc/sys/kernel/osrelease` contains `microsoft`. Do not take the first of them that
   exists. On Debian and Ubuntu, `open` is `openvt`. Then the path and nothing else:
   `Plan is ready: /abs/path/to/page`.

   **Then put the approval to them, printed, in the same turn** — never skipped,
   never replaced by an inviting sentence: a session that publishes and stops has handed
   somebody a plan with no tasks and no sign a step is outstanding. One question — *Cut the
   tasks for this plan?* — three answers: **Cut them now** (step 7, this session), **Revise it
   first** (step 5, question returns once landed), or **Leave it for now** (nothing cut).

   **A revision opens nothing.** Every open command makes a new browser tab. Say
   `Plan is revised, reload its tab: /abs/path/to/page` instead, and ask the same question
   in the same turn. If they say the tab is closed, or ask to see the page, open it again.

7. **Cut the tasks — only once approved**, step 6's question coming back *cut them now*, or
   step 3's answer skipping the page — never assumed from the page simply existing.

   Invoke the **spoolway-tasks** skill to do it: the shape it cuts into tasks is the
   page's Decisions and Mockup, or — where no page was written — what step 2 settled. Every
   task gets `plan:` set to the page's own absolute path, whenever a page exists. Where step 1
   read an issue, a pull request or a Jira item, its URL is the `source:` each task gets. The
   page links the same URL on its SOURCE line, but only for an item read through
   `spoolway issue show`. A
   page's path never goes into `source:`. Neither key is set when neither exists.
   `spoolway-tasks` decomposes, offers the shape, settles the pipeline,
   reads the skeleton, writes the tasks, verifies the chain and proves the set with
   `spoolway task contract` — the whole of the procedure and its guardrails live there now, so
   that a second caller cutting a breakdown shares it rather than drifting from it.

   The closing line of `spoolway-tasks` is the session's last word. Add nothing before it or
   after it: no plan summary, no decision, no summary of the tasks, no finding.
