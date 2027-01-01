//! `spoolway stack`: hand a task's change over with git and `gh`, no model and
//! no rebase.
//!
//! This is a command step's whole job — see docs/pipelines.md, "Command
//! steps" — so it needs no worker slot and no prompt, and its exit code is
//! already its outcome. The dependent's worktree already sits on its
//! dependency's branch (`Frontmatter::starts_from`, set when the worktree is
//! cut), so there is no rebase left to run here; that ancestry is the
//! previous task's whole reason to exist.
//!
//! The one seam a local test can reach into: every `gh` call runs the
//! program named by `SPOOLWAY_GH`, `gh` absent, so an end-to-end suite with no
//! real forge can point it at a stub script and still exercise everything
//! else — the commit, the squash, the push, the body and its trailer.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::*;
use crate::repo::gh_program;

/// The pull request body's hard ceiling. GitHub's own API refuses a body past
/// this outright rather than truncating it, so `spoolway stack` has to.
const MAX_BODY: usize = 65_536;

/// One labeled line of `spoolway stack`'s own report — `<label>` padded to a
/// fixed column so a run's whole report reads as a table, the way the plan's
/// own mockup draws it.
fn report_line(label: &str, value: impl std::fmt::Display) {
    println!("  {label:<12}{value}");
}

pub fn stack(repo: &Repo, args: &StackArgs) -> Result<()> {
    let id = args
        .task
        .clone()
        .or_else(|| std::env::var(TASK_ENV).ok())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no task given and ${TASK_ENV} is not set — pass the task id explicitly"
            )
        })?;
    let task = repo.task(&id)?;
    // A trial arm's whole comparison is banked in the usage ledger, not in a
    // pull request nobody will read once the trial settles — see
    // `Frontmatter::trial`. `spoolway stack` is the one built-in publishing
    // boundary spoolway owns outright, so trial mode closes it here, before
    // anything below reads a worktree, diffs a branch, or spends a `gh`
    // call: there is no dependent branch to hand a real task's own
    // `handover` a diff against, and nothing here for a custom pipeline
    // command to have to be told to skip.
    if task.front.trial.is_some() {
        println!("{id}\n");
        report_line("publish", "skipped — trial arm, no pull request");
        return Ok(());
    }
    // `title:` is required at queue time (`queue_add::parse_submission`), but
    // an older task file can still carry a blank one — checked here rather
    // than trusted, since this is the one place that value becomes the
    // commit subject and the pull request's title. It is written in the
    // Conventional Commits shape — `feat(queue): add a --dry-run flag` —
    // and used verbatim, so nothing here prefixes the task's id onto it.
    if task.front.title.trim().is_empty() {
        bail!("task `{id}` has no `title:` to make the squashed commit's subject from");
    }

    // The worktree a command step runs in — see docs/pipelines.md — falls
    // back to the current directory so a person can run this by hand from
    // inside one.
    let worktree = match std::env::var("SPOOLWAY_WORKTREE") {
        Ok(path) => PathBuf::from(path),
        Err(_) => std::env::current_dir().context("resolving the current directory")?,
    };
    // Everything below commits, squashes and force-pushes whatever checkout
    // this is, so it must be this task's own: a linked worktree on the
    // task's branch. Anything else — the main checkout, a person's side
    // worktree, or another task's — would have its branch rewritten and
    // pushed over the task's pull request branch. The same check holds
    // whether the worktree came from `SPOOLWAY_WORKTREE` or from the current
    // directory, because every agent lane exports that variable: a
    // `spoolway stack <other-task>` typed in one lane's pane must not squash
    // that lane's branch onto another task. A task's own handover lane sits
    // on its branch, so it passes. A task file with no `branch:` is held to
    // the default branch name, the one the dispatcher cuts its worktree on.
    // The refusal comes before the task's header line is printed so it
    // stands alone.
    let not_own = || {
        anyhow::anyhow!(
            "`stack` hands a task over from the task's own worktree, and this is not \
             one.\n  Nothing was committed or pushed. Run it in {id}'s worktree,\n  or let \
             {id}'s handover step run it."
        )
    };
    if !crate::repo::is_linked_worktree(&worktree) {
        return Err(not_own());
    }
    let own_branch = task
        .front
        .branch
        .clone()
        .unwrap_or_else(|| crate::task::default_branch(&id));
    match crate::repo::current_branch_at(&worktree)? {
        Some(current) if current == own_branch => {}
        // A detached HEAD here may well be the task's own worktree, so "run
        // it in the task's worktree" would point back at this very
        // directory; say what is actually wrong instead.
        None => bail!(
            "`stack` hands a task over from the task's own worktree on `{own_branch}`, and \
             this worktree is on a detached HEAD.\n  Nothing was committed or pushed. \
             Check out `{own_branch}` here first,\n  or let {id}'s handover step run it."
        ),
        Some(_) => return Err(not_own()),
    }
    println!("{id}\n");
    let step = std::env::var(crate::dispatch::ENV_STEP).unwrap_or_else(|_| "stack".to_string());
    // Empty, always: `SPOOLWAY_HEAD` is where a branch stood when an *agent*
    // lane's turn began, and a command step's env carries no such thing —
    // there is no session here for a HEAD to have moved during. Empty reads
    // to `auto_commit` as "I do not know", which sweeps unconditionally, and
    // that is the right call specifically at `handover`: every earlier step
    // already reported, and reporting already ran this same sweep against
    // *that* step's own real `SPOOLWAY_HEAD` — so anything still uncommitted
    // now is either ordinary residue or something an earlier lane's own
    // sweep deliberately left alone because that lane had committed its real
    // work. Left alone here too, it is not spared — it is lost the moment
    // this worktree is torn down at `done`. Handover is the last stop before
    // that, so sweeping it into the pull request is what keeps it at all.
    let started_at = std::env::var("SPOOLWAY_HEAD").unwrap_or_default();
    match auto_commit(repo, &worktree, &started_at, &id, &step).note() {
        Some(note) => report_line("commit", note),
        None => report_line("commit", "nothing uncommitted"),
    }

    let branch = match task.front.branch.clone() {
        Some(branch) => branch,
        None => crate::repo::branch_at(&worktree)?,
    };
    // The branch this pull request is opened against: what the worktree was
    // actually cut from — the dependency's branch under a stack, `base`
    // otherwise. `base` alone is kept only for a checkout old enough to
    // predate the field.
    let starts_from = task
        .front
        .starts_from
        .clone()
        .or_else(|| task.front.base.clone())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "task `{id}` records neither `starts_from` nor `base` — nothing to open a pull \
                 request against"
            )
        })?;

    // A dependent cut before its dependency was closed with nothing to hand
    // over still records that dependency's branch, which was never pushed
    // and never will be. Its pull request opens against where that
    // dependency stood instead, the base a dependent cut afterwards is given
    // at the cut.
    // A dependency whose pull request merged is not followed here: the
    // fall-through below already handles its deleted branch.
    let starts_from = repo
        .retarget_cut_start(&task, &starts_from, false)
        .unwrap_or(starts_from);

    // A dependency's branch was published by its own handover, and this
    // checkout may predate that, so a fetch runs before anything looks at
    // what this branch sits on. Best-effort: a fetch that fails (no remote,
    // offline) is exactly what the diff below will fail loudly on if it
    // actually matters.
    let _ = crate::repo::run(&worktree, "git", &["fetch", "origin", &starts_from]);
    // A `starts_from` that no longer resolves anywhere is the ordinary end of a
    // stack, not a broken task: once the dependency's own pull request lands,
    // its branch is deleted local and remote, and every task still cut from
    // it is left naming a ref nothing can look up. Its commits are in `base`
    // by then, so the three-dot diff against `base` is exactly this branch's
    // own work — the same answer the dependency's branch would have given
    // while it still existed. Without this fall-through, `handover` fails
    // permanently the moment a dependency merges, which is the one thing
    // every stacked task is waiting for. A stale `origin/<starts_from>`
    // tracking ref, or a local branch beside it, does not count as the branch
    // resolving: see `deleted_on_remote`. Only a task stacked on a branch of
    // its own is asked: with no `starts_from`, or one equal to `base`, the
    // branch is the base itself, and how it is picked is not changed here.
    let stacked_on_branch = task
        .front
        .starts_from
        .as_ref()
        .is_some_and(|from| task.front.base.as_ref() != Some(from));
    let direct = if stacked_on_branch && deleted_on_remote(&gh_program(), &worktree, &starts_from) {
        None
    } else {
        resolved_ref(&worktree, &starts_from)
    };
    let (starts_from, cut_ref) = match direct {
        Some(cut_ref) => (starts_from, cut_ref),
        None => {
            let base = task.front.base.clone().filter(|base| base != &starts_from);
            let landed = base.and_then(|base| {
                let _ = crate::repo::run(&worktree, "git", &["fetch", "origin", &base]);
                resolved_ref(&worktree, &base).map(|cut_ref| (base, cut_ref))
            });
            match landed {
                Some((base, cut_ref)) => {
                    report_line(
                        "base",
                        format!("`{starts_from}` has landed — against `{base}`"),
                    );
                    (base, cut_ref)
                }
                // `base:` names nothing this worktree can already see — either
                // it is the same branch as `starts_from` (a chain's first task,
                // per the acceptance criterion this exists for) or it has
                // never resolved either. GitHub still remembers what
                // `starts_from` was for even after the branch itself is gone, so
                // the merged-pull-request lookup below is asked next, before
                // giving up outright.
                None => match head_pr(&gh_program(), &worktree, &starts_from)? {
                    Some(HeadPr::Merged { base, number: _ }) => {
                        let _ = crate::repo::run(&worktree, "git", &["fetch", "origin", &base]);
                        let cut_ref = resolved_ref(&worktree, &base).ok_or_else(|| {
                            anyhow::anyhow!(
                                "task `{id}` is cut from `{starts_from}`, whose pull request \
                                 merged into `{base}` — but `{base}` itself resolves to \
                                 nothing, so there is nothing to diff this branch against"
                            )
                        })?;
                        report_line(
                            "base",
                            format!("`{starts_from}` has landed — against `{base}`"),
                        );
                        (base, cut_ref)
                    }
                    Some(HeadPr::ClosedUnmerged { number }) => bail!(
                        "task `{id}` is cut from `{starts_from}`, which is gone — its pull \
                         request #{number} was closed without merging. Open this pull \
                         request by hand, against the branch you choose."
                    ),
                    None => bail!(
                        "task `{id}` is cut from `{starts_from}`, which resolves to nothing — no \
                         `origin/{starts_from}` and no local branch — and its `base:` does not \
                         resolve either, so there is nothing to diff this branch against"
                    ),
                },
            }
        }
    };

    // `cut_ref` came back from `remote_ref` — inside `resolved_ref` for the
    // direct case, inside the landed-dependency fall-through otherwise — and
    // that function hands back the bare branch name exactly when no
    // `origin/<starts_from>` exists yet. `gh pr create --base` can only name a
    // ref GitHub already knows about, so a base that has never reached the
    // remote is published here, before anything else is pushed, and refused
    // here — before this branch's own force-push below — when it cannot be,
    // so a failed run leaves no published branch behind.
    if cut_ref == starts_from {
        match crate::repo::run(
            &worktree,
            "git",
            &["push", "origin", &format!("{starts_from}:{starts_from}")],
        ) {
            Ok(_) => {
                report_line(
                    "base",
                    format!("{starts_from} → origin   (no remote had it)"),
                );
            }
            Err(_) => {
                report_line("base", format!("{starts_from} — cannot be published"));
                bail!(
                    "refusing to open a pull request against a base no remote can be given. \
                     Nothing was pushed."
                );
            }
        }
    }

    // The three-dot diff: what this branch changed since it diverged from
    // its cut point, ignoring anything the cut point picked up afterwards.
    // `cut_ref..HEAD` would report the cut point's own later commits as
    // deletions the moment it moved out from under this branch.
    let changed = crate::repo::run(
        &worktree,
        "git",
        &["diff", "--name-only", &format!("{cut_ref}...HEAD")],
    )
    .with_context(|| format!("diffing `{branch}` against `{cut_ref}`"))?;
    let changed_files: Vec<String> = changed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    if changed_files.is_empty() {
        bail!(
            "`{branch}` has no changes against `{starts_from}` (three-dot diff is empty) — \
             nothing to open a pull request for"
        );
    }

    // Squash to one commit before anything downstream reasons about this
    // branch's shape: `git merge-tree` is only sound against a single commit,
    // and a two-commit branch can read clean at the tips while a real replay
    // conflicts partway through.
    let subject = task.front.title.trim().to_string();
    let merge_base = crate::repo::run(&worktree, "git", &["merge-base", &cut_ref, "HEAD"])
        .with_context(|| format!("finding the merge base with `{cut_ref}`"))?
        .trim()
        .to_string();
    let commit_count = crate::repo::run(
        &worktree,
        "git",
        &["rev-list", "--count", &format!("{merge_base}..HEAD")],
    )
    .map(|out| out.trim().to_string())
    .unwrap_or_default();
    // Built with `commit-tree`, not `reset --soft` + `commit`: the branch ref
    // moves only once the commit object exists, so a `commit-msg` hook that
    // rejects the subject cannot leave the branch collapsed onto its merge
    // base with the work only in the index and the reflog (review finding
    // 55). `commit-tree` is plumbing and runs no hooks, which is the point —
    // it also does not read `commit.gpgsign`, so a project that signs its
    // commits gets an unsigned squash here; `-S` would restore that if branch
    // protection ever needs it.
    let head_tree = crate::repo::run(&worktree, "git", &["rev-parse", "HEAD^{tree}"])
        .context("reading the tree to squash")?
        .trim()
        .to_string();
    let squashed = crate::repo::run(
        &worktree,
        "git",
        &["commit-tree", &head_tree, "-p", &merge_base, "-m", &subject],
    )
    .context("building the squashed commit")?
    .trim()
    .to_string();
    crate::repo::run(&worktree, "git", &["reset", "--soft", &squashed])
        .context("moving the branch onto the squashed commit")?;
    report_line("squash", format!("{commit_count} commits → 1   {subject}"));

    if let Err(err) = crate::repo::run(
        &worktree,
        "git",
        &[
            "push",
            "--force-with-lease",
            "origin",
            &format!("HEAD:{branch}"),
        ],
    ) {
        let msg = format!("{err:#}");
        // `--force-with-lease` fails two different ways, and only one of them
        // is what it exists to catch: `(stale info)` means the remote moved
        // since this branch was last fetched, which is worth saying plainly
        // rather than as a bare command failure.
        if msg.contains("stale info") {
            report_line("push", format!("! [rejected] {branch} (stale info)"));
            bail!(
                "push refused: the remote moved since this branch was last fetched — fetch and \
                 look at what arrived before trying again ({msg})"
            );
        }
        report_line("push", "! [rejected]");
        bail!("`git push --force-with-lease` failed: {msg}");
    }
    report_line("push", format!("{branch} → origin      --force-with-lease"));

    let conflicts = group_conflicts(repo, &worktree, &task, &id);
    report_line(
        "conflicts",
        match conflicts.is_empty() {
            true => "none open".to_string(),
            false => conflicts.join(", "),
        },
    );

    // Jira's own GitHub app looks for the ticket key at the front of a pull
    // request's title, not its branch — the branch already carries the
    // group's own slug, from `issue_tracking.key_in_names` prefixing
    // `queue add`'s generated `group:`, `branch:` and worktree names with
    // whatever the hook's own `slug=` answer names (`Config::key_in_names`,
    // `src/config.rs`), not from `starts_from` — so only the title needs the
    // ticket key added here. A GitHub `ticket:` is a URL, never a bare key,
    // so this never touches a GitHub-tracked project's title.
    let ticket = task.extra_str("ticket");
    let title = if is_bare_ticket_key(ticket) {
        format!("{ticket} {subject}")
    } else {
        subject.clone()
    };
    let body = compose_body(&task.body);

    let (own_number, url) = open_or_reuse_pr(&worktree, &branch, &starts_from, &title, &body)?;
    report_line("pull req", format!("#{own_number} — {url}"));
    let stacked = register_stack(repo, &worktree, &id, &task.front.depends_on, own_number)?;
    report_line("stack", stacked);

    println!("\ndone. exit 0");
    Ok(())
}

/// Whether `branch` is gone from the remote though a copy of it survives here.
///
/// The fetch above prunes nothing when its one branch is gone, so a branch
/// deleted on GitHub after its pull request merged leaves a local branch, an
/// `origin/<branch>` tracking ref, or both, that `resolved_ref` would take for
/// a live base. Opening a pull request against it fails, because GitHub no
/// longer has that branch — and `stack` would re-publish a local copy to do it.
///
/// Two signals say the branch was once published, and so is not merely a base
/// nobody has pushed yet, which `stack` publishes on purpose below: the
/// tracking ref, or a merged pull request for that head. Only the second
/// reaches a copy whose tracking ref was already pruned. A remote that cannot
/// be asked (offline, no `origin`) or a lookup that fails reports the branch
/// as not gone, which leaves the old behaviour.
fn deleted_on_remote(gh: &str, worktree: &Path, branch: &str) -> bool {
    let listed = crate::repo::run(
        worktree,
        "git",
        &[
            "ls-remote",
            "--heads",
            "origin",
            &format!("refs/heads/{branch}"),
        ],
    );
    if !listed.is_ok_and(|listed| listed.trim().is_empty()) {
        return false;
    }
    let tracked = crate::repo::run(
        worktree,
        "git",
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/remotes/origin/{branch}"),
        ],
    )
    .is_ok();
    tracked
        || matches!(
            head_pr(gh, worktree, branch),
            Ok(Some(HeadPr::Merged { .. }))
        )
}

/// `origin/<branch>` when it actually exists there, the bare local branch
/// name otherwise — used both for the diff's cut point and for a candidate
/// stack-mate's branch, neither of which this process is guaranteed to have
/// fetched under a name that resolves any other way.
/// The ref to diff against for `branch`, or `None` when it names nothing at
/// all — no `origin/<branch>` and no local branch of that name.
///
/// Separate from [`remote_ref`], which answers a bare branch name when the
/// remote one is missing. That is the right answer for a branch that exists
/// only locally, and the wrong one for a branch that has been deleted
/// everywhere: it hands back a name `git diff` then fails on. This asks the
/// question that has a "nothing" answer.
fn resolved_ref(worktree: &Path, branch: &str) -> Option<String> {
    let candidate = remote_ref(worktree, branch);
    crate::repo::run(
        worktree,
        "git",
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("{candidate}^{{commit}}"),
        ],
    )
    .ok()
    .map(|_| candidate)
}

fn remote_ref(worktree: &Path, branch: &str) -> String {
    let remote = format!("origin/{branch}");
    match crate::repo::run(
        worktree,
        "git",
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/remotes/{remote}"),
        ],
    ) {
        Ok(_) => remote,
        Err(_) => branch.to_string(),
    }
}

/// Every open task of another group — outside this task's own stack — whose
/// branch `git merge-tree --write-tree` predicts a real conflict with this
/// one.
///
/// "This task's own stack" is this task's own bare group, plus every group
/// reached by walking a first task's cross-group `depends_on` edge in either
/// direction — the chain of groups whose pull requests already form one
/// stack, and so can never conflict with each other in the sense this checks:
/// a downstream branch already contains its upstream's changes. Everything
/// else open, with a branch of its own, is fair game — replacing the
/// `parallel: true` filter this once ran, now that fan is no longer a thing a
/// task declares.
///
/// Best-effort throughout: a task with no branch yet, a git old enough to
/// lack `merge-tree --write-tree`, or a queue this process cannot read all
/// fall through to "nothing found" rather than failing the command — this is
/// the trailer's business, not a reason to refuse the pull request.
fn group_conflicts(repo: &Repo, worktree: &Path, task: &Task, id: &str) -> Vec<String> {
    let Ok(tasks) = repo.tasks() else {
        return Vec::new();
    };
    let own_stack = stack_groups(repo, &tasks, task);
    let mut conflicts = Vec::new();
    for other in &tasks {
        if other.id() == id {
            continue;
        }
        let Some(other_group) = super::queue::bare_group(repo, other) else {
            continue;
        };
        if own_stack.contains(&other_group) {
            continue;
        }
        let Some(branch) = other.front.branch.clone() else {
            continue;
        };
        let candidate = remote_ref(worktree, &branch);
        // `git merge-tree --write-tree` exits 1 both for a real conflict and
        // for a ref it cannot even resolve (verified on git 2.53.0: a
        // missing ref prints "not something we can merge" and still exits
        // 1) — so the exit code alone cannot tell the two apart. A branch
        // written at queue time (`branch:`) but never actually cut yet is
        // exactly that missing-ref case, so resolve the candidate first and
        // skip it — silently, this is the trailer's business, not a reason
        // to refuse the pull request — rather than trust the exit code to
        // say why it failed.
        let resolves = crate::repo::run(
            worktree,
            "git",
            &[
                "rev-parse",
                "--verify",
                "-q",
                &format!("{candidate}^{{commit}}"),
            ],
        )
        .is_ok();
        if !resolves {
            continue;
        }
        let Ok(output) = Command::new("git")
            .args(["merge-tree", "--write-tree", "HEAD", &candidate])
            .current_dir(worktree)
            .output()
        else {
            continue;
        };
        if output.status.code() == Some(1) {
            conflicts.push(format!("{} (group {other_group})", other.id()));
        }
    }
    conflicts
}

/// Every bare group reached from `task`'s own, walking a first task's
/// cross-group `depends_on` edge in either direction — see
/// [`group_conflicts`]'s own doc for why this is the set excluded from it.
///
/// A cycle cannot occur here: [`crate::commands::queue::check_dependencies_set`]
/// refuses a group naming more than one other group, and a group's first
/// task is the only place a cross-group edge is ever written, so the "after"
/// relation this walks is a tree, never a loop back onto a group already
/// visited.
fn stack_groups(repo: &Repo, tasks: &[Task], task: &Task) -> std::collections::BTreeSet<String> {
    let Some(mine) = super::queue::bare_group(repo, task) else {
        return std::collections::BTreeSet::new();
    };

    // group -> the one other group its own first task stacks onto, if any.
    let mut after: BTreeMap<String, String> = BTreeMap::new();
    for t in tasks {
        let Some(group) = super::queue::bare_group(repo, t) else {
            continue;
        };
        for dep in &t.front.depends_on {
            let Some(dep_task) = tasks.iter().find(|d| d.id() == dep) else {
                continue;
            };
            let Some(dep_group) = super::queue::bare_group(repo, dep_task) else {
                continue;
            };
            if dep_group != group {
                after.insert(group.clone(), dep_group);
                break;
            }
        }
    }

    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    queue.push_back(mine);
    while let Some(group) = queue.pop_front() {
        if !seen.insert(group.clone()) {
            continue;
        }
        if let Some(target) = after.get(&group) {
            queue.push_back(target.clone());
        }
        for (from, to) in &after {
            if to == &group {
                queue.push_back(from.clone());
            }
        }
    }
    seen
}

/// The pull request's body, with the co-authorship tag below it, cut to fit
/// GitHub's body limit.
///
/// The body is everything after the task file's frontmatter fence, verbatim
/// — the only mode `spoolway stack` has now that its optional model summary
/// turn is gone — except that `## Status Log`, `## Handoff`, `## Blocker`
/// and `## Hook error` are lifted out into one closed `<details>` fold just
/// above the tag; see `extract_run_history` below.
///
/// Which open task of another group this branch is predicted to conflict
/// with is reported on the console by `spoolway stack` as it runs; it is
/// not repeated in the pull request a reviewer opens.
fn compose_body(task_body: &str) -> String {
    let mut body = String::new();
    body.push_str(task_body.trim_end());
    body.push('\n');

    // Lift the run's own sections out before anything else, so the size
    // budget below sees only the plan the reviewer opens on.
    let fold = extract_run_history(&mut body);
    body = body.trim_end().to_string();
    body.push('\n');

    // The tag is the whole trailer and a fixed width, so what it leaves the
    // body is one subtraction: its own line, and the blank line above it.
    let budget = MAX_BODY.saturating_sub(CO_AUTHOR.len() + 2);
    if body.len() > budget {
        // Cut at the last section boundary — a line opening `## ` — that
        // still fits, so a reader never lands mid-heading. A body with no
        // heading at all inside the budget falls back to a hard cut.
        let candidate = char_boundary_floor(&body, budget);
        let window = &body[..candidate];
        let cut = window.rfind("\n## ").unwrap_or(candidate);
        body.truncate(cut);
        body.push('\n');
    }

    // The plan sections claimed the budget first; the fold gets whatever is
    // left over, whole or not at all — never split by the cut above, since a
    // `<details>` with no `</details>` breaks the rest of the page.
    if let Some(fold) = fold {
        let remaining = MAX_BODY.saturating_sub(body.len() + CO_AUTHOR.len() + 2);
        if fold.len() < remaining {
            body.push('\n');
            body.push_str(&fold);
        }
    }

    body.push('\n');
    body.push_str(CO_AUTHOR);
    body.push('\n');
    body
}

/// The four sections `extract_run_history` folds, if present. This says
/// only which headings fold — the order they end up in the fold is the
/// order the task file has them, decided by sorting on where each one is
/// found, not by this list's own order. `## Hook error` joins the other
/// three so a failed hook's own last output never lands loose in a pull
/// request body.
const RUN_HISTORY_HEADINGS: [&str; 4] =
    ["## Status Log", "## Handoff", "## Blocker", "## Hook error"];

/// Pull `## Status Log`, `## Handoff`, `## Blocker` and `## Hook error` out
/// of `body` in place and hand back a closed `<details>` fold holding them,
/// in the order the file had them — or `None` if the body has none of the
/// four, so a task with no run yet gets no fold at all.
///
/// GitHub only renders markdown inside `<details>` when a blank line
/// follows `</summary>`; without it the headings and list items show up as
/// raw text.
fn extract_run_history(body: &mut String) -> Option<String> {
    let mut ranges: Vec<(usize, usize)> = RUN_HISTORY_HEADINGS
        .iter()
        .filter_map(|heading| section_range(body, heading))
        .collect();
    if ranges.is_empty() {
        return None;
    }
    ranges.sort_by_key(|&(start, _)| start);

    let sections: Vec<String> = ranges
        .iter()
        .map(|&(start, end)| body[start..end].trim_end().to_string())
        .collect();

    // Remove the furthest-back range first so an earlier range's offsets
    // stay valid as later ones are cut away. Each range runs from a
    // heading through to the byte before whatever follows it (the next
    // heading, or the end of the body), so removing it can only rejoin
    // the blank line already above the heading to what already followed
    // the section — never a new run of blank lines, and never a touch on
    // text outside the four sections, such as a fenced code block
    // elsewhere in the plan.
    for &(start, end) in ranges.iter().rev() {
        body.replace_range(start..end, "");
    }

    let mut fold = String::from("<details>\n<summary>Run history</summary>\n\n");
    for (i, section) in sections.iter().enumerate() {
        if i > 0 {
            fold.push('\n');
        }
        fold.push_str(section);
        fold.push('\n');
    }
    fold.push_str("</details>\n");
    Some(fold)
}

/// `body` without the four sections spoolway itself appends as a task runs.
///
/// For a task being copied into a new run, where the earlier run's log and
/// handoff would be read by the new run's lanes as their own. Every other
/// section, whoever wrote it, is left as it was.
pub(crate) fn without_run_history(body: &str) -> String {
    let mut body = body.to_string();
    // The fold it returns is only wanted by the pull request body.
    extract_run_history(&mut body);
    body
}

/// The byte range of a section — its heading line through its content, up
/// to the next heading of the same or higher level, or the end of `body`.
///
/// Mirrors `Task::find_section` in `src/task.rs`, which returns only the
/// content, not the heading line a caller here needs to move too.
fn section_range(body: &str, heading: &str) -> Option<(usize, usize)> {
    let level = heading.chars().take_while(|c| *c == '#').count();
    let mut start = None;
    let mut offset = 0usize;

    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_end();
        match start {
            None => {
                if trimmed.eq_ignore_ascii_case(heading) {
                    start = Some(offset);
                }
            }
            Some(s) => {
                let this_level = trimmed.chars().take_while(|c| *c == '#').count();
                if this_level > 0 && this_level <= level {
                    return Some((s, offset));
                }
            }
        }
        offset += line.len();
    }

    start.map(|s| (s, body.len()))
}

/// The largest byte offset at or before `at` that lands on a UTF-8 character
/// boundary, so a cut through a multi-byte character never panics.
fn char_boundary_floor(s: &str, at: usize) -> usize {
    let mut at = at.min(s.len());
    while at > 0 && !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The tag every pull request closes with, and the whole of its trailer.
///
/// No address beside the name, deliberately. A trailer here names no email —
/// not the person who ran the task, and not one for the model either.
const CO_AUTHOR: &str = "Co-Authored-By: Claude Code";

/// Whether `ticket` is a bare tracker key such as `KAN-11`, rather than a
/// GitHub `ticket:` URL — what decides whether `spoolway stack` prefixes the
/// pull request's title with it. Blank when the task named no ticket at all.
fn is_bare_ticket_key(ticket: &str) -> bool {
    let ticket = ticket.trim();
    !ticket.is_empty() && !ticket.starts_with("http://") && !ticket.starts_with("https://")
}

/// The pull request already open on `branch`, or a freshly opened one.
///
/// `gh pr view` first, always: a branch may already have one — reused rather
/// than refused, since a second pull request for one branch is not a thing
/// `gh pr create` allows anyway.
fn open_or_reuse_pr(
    worktree: &Path,
    branch: &str,
    base: &str,
    title: &str,
    body: &str,
) -> Result<(u64, String)> {
    let gh = gh_program();
    if let Some(existing) = pr_view(&gh, worktree, branch)?.filter(Pr::is_open) {
        println!("reusing the pull request already open on `{branch}`");
        return Ok((existing.number, existing.url));
    }

    let body_path = write_temp_body(worktree, body)?;
    let create = Command::new(&gh)
        .args([
            "pr", "create", "--base", base, "--head", branch, "--title", title,
        ])
        .arg("--body-file")
        .arg(&body_path)
        .current_dir(worktree)
        .output()
        .with_context(|| format!("running `{gh} pr create`"))?;
    let _ = std::fs::remove_file(&body_path);
    if !create.status.success() {
        bail!(
            "`gh pr create` failed: {}",
            first_line(&String::from_utf8_lossy(&create.stderr))
        );
    }

    let opened = pr_view(&gh, worktree, branch)?.ok_or_else(|| {
        anyhow::anyhow!("opened the pull request but `gh pr view` cannot find it")
    })?;
    Ok((opened.number, opened.url))
}

/// One pull request, as `gh pr view` reports it.
struct Pr {
    number: u64,
    url: String,
    /// `OPEN`, `MERGED` or `CLOSED`. A branch keeps its pull request after it
    /// lands, so the state is the only thing separating a live stack-mate
    /// from one that has already been merged out from under this branch.
    state: String,
}

impl Pr {
    fn is_open(&self) -> bool {
        self.state == "OPEN"
    }
}

/// `gh pr view <branch>`'s pull request, whatever state it is in, or `None`
/// when that branch has none at all — the one outcome that is not a failure
/// here. Callers that need a live pull request check `is_open` themselves.
fn pr_view(gh: &str, worktree: &Path, branch: &str) -> Result<Option<Pr>> {
    Ok(pr_view_or_refusal(gh, worktree, branch)?.unwrap_or(None))
}

/// `gh pr view <branch>` as [`pr_view`] runs it, but with a refusal kept as
/// the inner `Err`, holding what `gh` printed on stderr. `pr_view` reads
/// every refusal as no pull request; [`pr_is_open`] has to tell a branch
/// with none from a `gh` that could not ask at all.
fn pr_view_or_refusal(
    gh: &str,
    worktree: &Path,
    branch: &str,
) -> Result<std::result::Result<Option<Pr>, String>> {
    let view = Command::new(gh)
        .args(["pr", "view", branch, "--json", "number,url,state"])
        .current_dir(worktree)
        .output()
        .with_context(|| format!("running `{gh} pr view {branch}`"))?;
    if !view.status.success() {
        return Ok(Err(String::from_utf8_lossy(&view.stderr).into_owned()));
    }
    parse_pr_view(&view.stdout).map(Ok)
}

/// Whether `branch` has a pull request still open, asked of `gh` in `dir`:
/// `false` for a merged or closed one, and for a branch that never had one.
/// An error, with `gh`'s own first line of stderr, when `gh` could not
/// answer: not logged in, offline, or not installed. The queue tab's edit
/// depends on picker asks this of each done group's last task, and leaves
/// every done group out when it cannot be answered.
pub(crate) fn pr_is_open(gh: &str, dir: &Path, branch: &str) -> Result<bool> {
    match pr_view_or_refusal(gh, dir, branch)? {
        Ok(pr) => Ok(pr.is_some_and(|pr| pr.is_open())),
        // What `gh pr view` prints for a branch that has no pull request,
        // the one refusal that is an answer rather than a failure.
        Err(stderr) if stderr.contains("no pull requests found") => Ok(false),
        Err(stderr) => match crate::fmt::first_line(&stderr) {
            "" => bail!("`{gh} pr view {branch}` failed and printed nothing"),
            line => bail!("{line}"),
        },
    }
}

/// A stand-in `gh` written into `dir`, for tests of [`pr_is_open`] and its
/// callers. It answers `gh pr view <branch>` with an open pull request for
/// a branch in `open`, a merged one for a branch in `merged`, and none for
/// any other. With a file named `logged-out` beside it, it refuses every
/// call the way a `gh` with no login does. Each branch it is asked about is
/// appended to `asked` beside it.
#[cfg(test)]
pub(crate) fn stand_in_gh(dir: &Path, open: &[&str], merged: &[&str]) -> PathBuf {
    let path = dir.join("gh");
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("open"), open.join("\n") + "\n").unwrap();
    std::fs::write(dir.join("merged"), merged.join("\n") + "\n").unwrap();
    std::fs::write(
        &path,
        r#"#!/bin/sh
here=$(dirname "$0")
echo "$3" >>"$here/asked"
if [ -f "$here/logged-out" ]; then
  echo "To get started with GitHub CLI, please run:  gh auth login" >&2
  exit 4
fi
if grep -qx "$3" "$here/open"; then
  echo '{"number":1,"url":"https://example.invalid/1","state":"OPEN"}'
elif grep -qx "$3" "$here/merged"; then
  echo '{"number":2,"url":"https://example.invalid/2","state":"MERGED"}'
else
  echo "no pull requests found for branch \"$3\"" >&2
  exit 1
fi
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

/// The parsing half of `pr_view`, split out so it can be tested without `gh`.
fn parse_pr_view(stdout: &[u8]) -> Result<Option<Pr>> {
    let json: serde_json::Value =
        serde_json::from_slice(stdout).context("parsing `gh pr view` output")?;
    let number = json
        .get("number")
        .and_then(serde_json::Value::as_u64)
        .context("`gh pr view` printed no `number`")?;
    let url = json
        .get("url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let state = json
        .get("state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok(Some(Pr { number, url, state }))
}

/// What became of the pull request that once had `branch` for a head — asked
/// by name (`gh pr list --head`) rather than by ref, since a deleted branch
/// still names the pull request GitHub opened for it. Asked once `branch`
/// resolves nowhere, and also of a local copy that survives the remote
/// branch's deletion, to tell it from a base nobody has published yet.
#[derive(Debug, PartialEq, Eq)]
enum HeadPr {
    /// The branch it merged into — where `stack` should open against instead.
    Merged { base: String, number: u64 },
    /// Closed with nothing landed. Following it would carry no work forward,
    /// so the caller stops and names it rather than guessing a base.
    ClosedUnmerged { number: u64 },
}

/// `gh pr list --head <branch> --state all`'s answer for a branch that is
/// gone from the remote, or `None` when that branch never had a pull request
/// at all. A merged pull request outranks a closed one for the same
/// head — the shape of a branch whose first attempt was closed and a later
/// one landed.
fn head_pr(gh: &str, worktree: &Path, branch: &str) -> Result<Option<HeadPr>> {
    match crate::repo::head_pull_requests(gh, worktree, branch)? {
        Some(list) => parse_head_pr(&list),
        None => Ok(None),
    }
}

/// The parsing half of `head_pr`, split out so it can be tested without `gh`.
fn parse_head_pr(stdout: &[u8]) -> Result<Option<HeadPr>> {
    let entries: Vec<serde_json::Value> =
        serde_json::from_slice(stdout).context("parsing `gh pr list` output")?;
    let str_field = |v: &serde_json::Value, key: &str| {
        v.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let number_of = |v: &serde_json::Value| {
        v.get("number")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default()
    };

    if let Some(merged) = entries.iter().find(|e| str_field(e, "state") == "MERGED") {
        return Ok(Some(HeadPr::Merged {
            base: str_field(merged, "baseRefName"),
            number: number_of(merged),
        }));
    }
    if let Some(closed) = entries.iter().find(|e| str_field(e, "state") == "CLOSED") {
        return Ok(Some(HeadPr::ClosedUnmerged {
            number: number_of(closed),
        }));
    }
    Ok(None)
}

/// A file holding the pull request body, for `gh pr create --body-file`.
///
/// Written inside the worktree's own git directory, not `temp_dir()`: on a
/// shared host another user can pre-create a predictable
/// `spoolway-stack-body-<pid>.md` under the world-writable temp directory as
/// a symlink and redirect this write anywhere (review finding 52). The git
/// directory is private to this checkout and on the same filesystem, and
/// `create_new` refuses to follow a symlink planted there even so.
fn write_temp_body(worktree: &Path, body: &str) -> Result<PathBuf> {
    let git_dir = crate::repo::run(worktree, "git", &["rev-parse", "--git-dir"])
        .context("locating the worktree's git directory for the pull request body")?
        .trim()
        .to_string();
    let path = worktree.join(git_dir).join("spoolway-stack-body.md");
    let _ = std::fs::remove_file(&path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("creating {}", path.display()))?;
    file.write_all(body.as_bytes())
        .context("writing the pull request body")?;
    Ok(path)
}

/// Register this task's pull request in the GitHub stack: read both pull
/// requests' `.stack`, then join, create, or do nothing — no judgement
/// call in it, just bookkeeping. Returns what happened, for the `stack`
/// line of the run's own report.
fn register_stack(
    repo: &Repo,
    worktree: &Path,
    id: &str,
    depends_on: &[String],
    own_number: u64,
) -> Result<String> {
    // The foot of the stack makes no stack of its own — the task above it
    // does, from the two of them together.
    let Some(dep_id) = depends_on.first() else {
        return Ok("none — foot of stack".to_string());
    };
    // A dependency closed with nothing to hand over has no pull request and
    // never will, so there is nothing to stack onto. This pull request opens
    // against that dependency's own base, and stands alone.
    if let Some(base) = repo.closed_dependency_base(dep_id) {
        return Ok(format!(
            "none — dependency `{dep_id}` closed without a pull request, so `{id}` stands on \
             `{base}`"
        ));
    }
    let gh = gh_program();

    // The dependency's real branch, read from its task file rather than
    // rebuilt as `task/<dep_id>` — the name its pull request was opened on,
    // and the one `gh pr view` is asked for below. An unresolvable
    // dependency fails by name here.
    let dep_branch = repo.dependency_own_branch(dep_id)?;
    let Some(dep) = pr_view(&gh, worktree, &dep_branch)? else {
        // A dependency that did its work and walked past the handover step
        // opened no pull request: its commits reach the base through this
        // one, cut from its branch. Only a lookup that says so counts —
        // `pr_view` reads every `gh` refusal as no pull request, and a
        // `gh` that could not answer must not pass the handover on a
        // lookup nobody made. The start is the dependency's own branch unless
        // it hands something else on, so equal means nothing was found.
        if repo.has_pull_request(&gh, &dep_branch) == Some(false)
            && let Ok(start) = repo.dependency_start(dep_id)
            && start != dep_branch
        {
            return Ok(format!(
                "none — dependency `{dep_id}` opened no pull request, so `{id}` stands on \
                 `{start}`"
            ));
        }
        bail!("dependency `{dep_id}` has no pull request on `{dep_branch}` to stack onto")
    };
    // Asked after the no-pull-request path above, which needs no github.com
    // remote: it registers nothing.
    let (owner, repo_name) = owner_repo(worktree)?;
    // A stack joins two pull requests that are both still open. Once the
    // dependency lands, its change is in the base branch and this one stands
    // on its own — asking GitHub to stack onto it is refused, and rightly so.
    if !dep.is_open() {
        return Ok(format!(
            "none — dependency `{dep_id}`'s pull request #{} is {}",
            dep.number,
            dep.state.to_lowercase()
        ));
    }
    let dep_number = dep.number;

    if pr_stack_number(&gh, worktree, &owner, &repo_name, own_number)?.is_some() {
        return Ok(format!("`{id}`'s pull request is already in a stack"));
    }

    match pr_stack_number(&gh, worktree, &owner, &repo_name, dep_number)? {
        Some(stack_number) => {
            // A GitHub stack is one linear chain: each pull request's base has
            // to be the previous one's head. Two tasks depending on the same
            // task are siblings, and only one of them can hold the slot above
            // it — `gh api .../stacks/{n}/add` refuses the second with HTTP
            // 422 rather than forking the chain. The other sibling is not
            // broken and its pull request is not wrong; there is simply no
            // position for it, so this is said plainly instead of failing
            // `handover` over a shape GitHub cannot represent.
            let top = stack_top_head(&gh, worktree, &owner, &repo_name, stack_number)?;
            if let Some((top_number, top_ref)) = &top
                && top_ref != &dep_branch
            {
                return Ok(format!(
                    "none — `{id}` is a sibling of #{top_number} on #{dep_number}, outside \
                     stack #{stack_number}"
                ));
            }
            gh_api_post(
                &gh,
                worktree,
                &format!("repos/{owner}/{repo_name}/stacks/{stack_number}/add"),
                &format!(r#"{{"pull_requests":[{own_number}]}}"#),
            )
            .context("adding to the GitHub stack")?;
            Ok(format!("#{stack_number} — added #{own_number} to it"))
        }
        None => {
            gh_api_post(
                &gh,
                worktree,
                &format!("repos/{owner}/{repo_name}/stacks"),
                &format!(r#"{{"pull_requests":[{dep_number},{own_number}]}}"#),
            )
            .context("creating the GitHub stack")?;
            Ok(format!("created, bottom #{dep_number}, top #{own_number}"))
        }
    }
}

/// `gh api <path> -X POST --input -`, with `body` sent as real JSON through
/// stdin — `-f` sends strings, and the stack endpoints refuse those where an
/// integer is required.
fn gh_api_post(gh: &str, worktree: &Path, path: &str, body: &str) -> Result<()> {
    let mut child = Command::new(gh)
        .args(["api", path, "-X", "POST", "--input", "-"])
        .current_dir(worktree)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running `{gh} api {path}`"))?;
    child
        .stdin
        .take()
        .expect("stdin was piped")
        .write_all(body.as_bytes())
        .with_context(|| format!("writing to `{gh} api {path}`"))?;
    let output = child
        .wait_with_output()
        .with_context(|| format!("waiting for `{gh} api {path}`"))?;
    if !output.status.success() {
        bail!("{}", first_line(&String::from_utf8_lossy(&output.stderr)));
    }
    Ok(())
}

/// The `.stack.number` a pull request already belongs to, or `None` when it
/// is in no stack — including when `gh api` itself refuses, since a pull
/// request that cannot be asked is treated the same as one with no stack
/// rather than failing the whole command over a read.
fn pr_stack_number(
    gh: &str,
    worktree: &Path,
    owner: &str,
    repo_name: &str,
    number: u64,
) -> Result<Option<u64>> {
    let out = Command::new(gh)
        .args([
            "api",
            &format!("repos/{owner}/{repo_name}/pulls/{number}"),
            "-q",
            ".stack.number",
        ])
        .current_dir(worktree)
        .output()
        .with_context(|| "reading a pull request's stack")?;
    if !out.status.success() {
        return Ok(None);
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .ok())
}

/// The pull request currently on top of a stack — its number and its head
/// ref — or `None` when the read fails, in the same "cannot be asked reads as
/// unknown" spirit as `pr_stack_number`. `register_stack` uses this to tell a
/// sibling task from the next real link: if the top's head ref is not the
/// dependency's own branch, something else already holds the slot above it.
fn stack_top_head(
    gh: &str,
    worktree: &Path,
    owner: &str,
    repo_name: &str,
    stack_number: u64,
) -> Result<Option<(u64, String)>> {
    let out = Command::new(gh)
        .args([
            "api",
            &format!("repos/{owner}/{repo_name}/stacks/{stack_number}"),
            "-q",
            ".pull_requests[-1] | .number, .head.ref",
        ])
        .current_dir(worktree)
        .output()
        .with_context(|| "reading a stack's own top")?;
    if !out.status.success() {
        return Ok(None);
    }
    let mut lines = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>()
        .into_iter();
    let number = lines
        .next()
        .and_then(|line| line.trim().parse::<u64>().ok());
    let head_ref = lines.next().map(|line| line.trim().to_string());
    Ok(number.zip(head_ref))
}

fn owner_repo(worktree: &Path) -> Result<(String, String)> {
    // `git config`, not `git remote get-url`: the latter expands
    // `url.<base>.insteadOf` rewrites, which name what a push or fetch
    // actually reaches rather than what the remote is *of* — a project
    // routing its pushes through a mirror would have this read the mirror's
    // host instead of GitHub's.
    let url = crate::repo::run(worktree, "git", &["config", "--get", "remote.origin.url"])
        .context("reading the `origin` remote")?;
    parse_owner_repo(url.trim()).ok_or_else(|| {
        anyhow::anyhow!(
            "`origin` ({}) is not a github.com remote `gh` can register a stack against",
            url.trim()
        )
    })
}

/// `owner/repo` out of an `origin` remote, whether it is spelled
/// `git@github.com:owner/repo.git`, `https://github.com/owner/repo` or through
/// an SSH host alias such as `git@github.com-work:owner/repo.git`.
fn parse_owner_repo(url: &str) -> Option<(String, String)> {
    let stripped = url.trim().trim_end_matches(".git");
    let (_, after) = stripped.split_once("github.com")?;
    // An alias (`github.com-work`, the usual way to hold two GitHub accounts)
    // keeps going after `github.com` until the `:` or `/` that opens the path;
    // skipping it keeps the alias out of the owner.
    let after = &after[after.find([':', '/'])?..];
    let after = after.trim_start_matches([':', '/']);
    let (owner, repo) = after.split_once('/')?;
    Some((owner.to_string(), repo.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bare tracker key such as `KAN-11` is what gets prefixed onto a
    /// pull request's title; a GitHub `ticket:` — always an absolute URL —
    /// and a task with no ticket at all are both left alone.
    #[test]
    fn is_bare_ticket_key_only_true_for_a_bare_key() {
        assert!(is_bare_ticket_key("KAN-11"));
        assert!(!is_bare_ticket_key(""));
        assert!(!is_bare_ticket_key("https://github.com/acme/app/issues/43"));
        assert!(!is_bare_ticket_key("http://example.com/browse/KAN-11"));
    }

    /// The change that fixes a dependent's handover under `stack` when its
    /// dependency was closed with nothing to hand over: there is no pull
    /// request to stack onto, so `register_stack` says so and returns before
    /// it asks `gh` anything. An archived dependency with an empty patch
    /// reaches it with no `gh` at all.
    #[test]
    fn register_stack_stands_alone_on_a_dependency_closed_without_a_pull_request() {
        let (repo, _root_guard) = crate::commands::testutil::fixture("stack-closed-dependency");
        let doc = "---\nid: a-noop\nstage: done\nbranch: task/a-noop\nbase: main\n\
                   patch:\n  files: 0\n  insertions: 0\n  deletions: 0\n---\n## Goal\nok\n";
        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        std::fs::write(repo.archive_dir().join("a-noop.md"), doc).unwrap();
        // Not a git worktree: anything past the early return would fail
        // reading its remote.
        let not_a_worktree = crate::scratch::root("stack-closed-dependency-worktree");
        std::fs::create_dir_all(&not_a_worktree).unwrap();

        let said =
            register_stack(&repo, &not_a_worktree, "b-dep", &["a-noop".to_string()], 7).unwrap();

        assert!(
            said.contains("closed without a pull request") && said.contains("`main`"),
            "{said}"
        );
    }

    /// A dependency that did its work and opened no pull request, because its
    /// chain went on past the handover step, has nothing to stack onto. Its
    /// dependent's pull request stands alone against the dependency's own
    /// start, and `register_stack` says so rather than failing the handover
    /// for want of a pull request on the dependency's branch. It registers no
    /// stack, so `gh api` is never called.
    #[cfg(unix)]
    #[test]
    fn a_dependent_of_a_parent_with_commits_and_no_pull_request_stands_on_the_parent_s_start() {
        use std::os::unix::fs::PermissionsExt;
        let (repo, _root_guard) = crate::commands::testutil::fixture("stack-parent-no-pr");
        crate::repo::run(
            &repo.root,
            "git",
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/owner/project.git",
            ],
        )
        .unwrap();
        let doc = "---\nid: b\nstage: done\nbranch: task/b\nbase: main\nrun: run-b\n\
                   starts_from: release/sprint-5\n\
                   patch:\n  files: 2\n  insertions: 3\n  deletions: 1\n---\n## Goal\nok\n";
        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        std::fs::write(repo.archive_dir().join("b.md"), doc).unwrap();
        // GitHub knows no pull request for any branch, and refuses a stack.
        let gh = repo.root.join("gh-no-pull-requests");
        std::fs::write(
            &gh,
            "#!/bin/sh\n\
             case \"$1\" in\n\
               pr) if [ \"$2\" = list ]; then echo '[]'; exit 0; fi\n\
                   echo 'no pull requests found for branch' >&2; exit 1;;\n\
             esac\n\
             echo \"unexpected gh $*\" >&2; exit 2\n",
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _gh = crate::platform::GhOverride::new(&gh);

        let said = register_stack(&repo, &repo.root, "c", &["b".to_string()], 7).unwrap();

        assert_eq!(
            said,
            "none — dependency `b` opened no pull request, so `c` stands on `release/sprint-5`"
        );
    }

    /// A `gh` that cannot say whether the dependency has a pull request —
    /// logged out, offline — is no answer that there is none, so the handover
    /// keeps its refusal rather than claiming the dependent stands on the
    /// dependency's start for a branch nobody checked.
    #[cfg(unix)]
    #[test]
    fn a_dependent_keeps_the_refusal_when_gh_cannot_say_whether_its_parent_opened_a_pull_request() {
        use std::os::unix::fs::PermissionsExt;
        let (repo, _root_guard) = crate::commands::testutil::fixture("stack-parent-gh-silent");
        crate::repo::run(
            &repo.root,
            "git",
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/owner/project.git",
            ],
        )
        .unwrap();
        let doc = "---\nid: b\nstage: done\nbranch: task/b\nbase: main\nrun: run-b\n\
                   starts_from: release/sprint-5\n\
                   patch:\n  files: 2\n  insertions: 3\n  deletions: 1\n---\n## Goal\nok\n";
        std::fs::create_dir_all(repo.archive_dir()).unwrap();
        std::fs::write(repo.archive_dir().join("b.md"), doc).unwrap();
        let gh = repo.root.join("gh-logged-out");
        std::fs::write(&gh, "#!/bin/sh\necho 'gh: not logged in' >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _gh = crate::platform::GhOverride::new(&gh);

        let err = register_stack(&repo, &repo.root, "c", &["b".to_string()], 7).unwrap_err();

        assert!(
            err.to_string()
                .contains("dependency `b` has no pull request on `task/b` to stack onto"),
            "{err}"
        );
    }

    /// Taken by every test in this module that sets `SPOOLWAY_WORKTREE` —
    /// the same reasoning as `usage::lane_env::AMBIENT_ENV`: the environment is
    /// the process's, not the test's, so two tests setting and restoring it
    /// at once race each other rather than themselves.
    static AMBIENT_ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Acceptance criterion: trial dispatch closes the one publishing
    /// boundary spoolway owns outright — `spoolway stack`'s own push and
    /// pull request — so a trial arm's `stack` step must never reach either.
    ///
    /// `SPOOLWAY_WORKTREE` is pointed at a directory that is not a git
    /// worktree at all, standing in for whatever a trial arm's own worktree
    /// happens to be: if the no-op check below were ever skipped, the
    /// function would still fail long before any push, since every git
    /// command afterwards runs inside a directory with no `.git`.  Reaching
    /// `Ok(())` is therefore only possible because the trial check returned
    /// before any of that ran.
    #[test]
    fn a_trial_arm_s_stack_step_never_pushes_or_opens_a_pull_request() {
        let _guard = AMBIENT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, _root_guard) = crate::commands::testutil::fixture("stack-trial-noop");
        crate::commands::testutil::add(&repo, "demo", &[]);
        let mut task = repo.task("demo").unwrap();
        task.front.trial = Some("t1".into());
        task.save().unwrap();

        let not_a_worktree = crate::scratch::root("stack-trial-noop-worktree");
        let _ = std::fs::remove_dir_all(&not_a_worktree);
        std::fs::create_dir_all(&not_a_worktree).unwrap();
        // SAFETY: serialized on `AMBIENT_ENV` above, restored before it is
        // released.
        unsafe {
            std::env::set_var("SPOOLWAY_WORKTREE", &not_a_worktree);
        }
        let result = stack(
            &repo,
            &StackArgs {
                task: Some("demo".to_string()),
            },
        );
        unsafe {
            std::env::remove_var("SPOOLWAY_WORKTREE");
        }
        std::fs::remove_dir_all(&not_a_worktree).ok();

        assert!(
            result.is_ok(),
            "a trial arm's stack step must be a no-op, not fail: {result:?}"
        );
    }

    /// The question `handover` asks of its `starts_from` once a dependency has
    /// landed: a branch that exists answers with a ref to diff against, and
    /// one that has been deleted everywhere answers with nothing rather than
    /// with its own name. `remote_ref` hands back the bare name in both
    /// cases, which is what made `git diff` fail with `ambiguous argument`
    /// instead of falling through to `base`.
    #[test]
    fn a_cut_from_deleted_everywhere_resolves_to_nothing_rather_than_its_own_name() {
        let (repo, _root_guard) = crate::commands::testutil::fixture("stack-resolved-ref");
        std::fs::write(repo.root.join("file.txt"), "one\n").unwrap();
        crate::repo::run(&repo.root, "git", &["add", "-A"]).unwrap();
        crate::repo::run(&repo.root, "git", &["commit", "-q", "-m", "seed"]).unwrap();
        crate::repo::run(&repo.root, "git", &["branch", "task/dep"]).unwrap();

        let live = resolved_ref(&repo.root, "task/dep");
        assert_eq!(
            live,
            Some("task/dep".to_string()),
            "a branch that exists resolves to itself"
        );

        crate::repo::run(&repo.root, "git", &["branch", "-D", "task/dep"]).unwrap();
        assert_eq!(
            resolved_ref(&repo.root, "task/dep"),
            None,
            "a landed-and-deleted dependency must resolve to nothing, so the caller can \
             fall through to `base`"
        );
        assert_eq!(
            remote_ref(&repo.root, "task/dep"),
            "task/dep".to_string(),
            "remote_ref still answers the bare name — that is the behaviour this is not"
        );
    }

    /// A branch keeps its pull request after it lands, so `gh pr view` still
    /// answers for one that is merged. Reading the state is what separates a
    /// live stack-mate from a dependency that has already gone in.
    #[test]
    fn a_merged_pull_request_is_read_back_as_not_open() {
        let merged =
            parse_pr_view(br#"{"number":92,"url":"https://example.invalid/92","state":"MERGED"}"#)
                .unwrap()
                .expect("gh answered, so there is a pull request");
        assert_eq!(merged.number, 92);
        assert!(!merged.is_open());

        let open =
            parse_pr_view(br#"{"number":104,"url":"https://example.invalid/104","state":"OPEN"}"#)
                .unwrap()
                .expect("gh answered, so there is a pull request");
        assert!(open.is_open());
    }

    /// `pr_is_open` reads an open pull request as open, and a merged one
    /// and a branch with none as not, but a `gh` that cannot ask at all is
    /// an error carrying what `gh` said, not a branch with no pull request.
    #[test]
    fn pr_is_open_tells_a_branch_with_none_from_a_gh_that_cannot_ask() {
        let dir = crate::scratch::root("stack-pr-is-open");
        let gh = stand_in_gh(&dir, &["task/open-1"], &["task/merged-1"])
            .display()
            .to_string();
        assert!(pr_is_open(&gh, &dir, "task/open-1").unwrap());
        assert!(!pr_is_open(&gh, &dir, "task/merged-1").unwrap());
        assert!(!pr_is_open(&gh, &dir, "task/never").unwrap());

        std::fs::write(dir.join("logged-out"), "").unwrap();
        let err = pr_is_open(&gh, &dir, "task/open-1").unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "To get started with GitHub CLI, please run:  gh auth login"
        );
        // `pr_view` itself still reads the refusal as no pull request, as
        // `spoolway stack` always has.
        assert!(pr_view(&gh, &dir, "task/open-1").unwrap().is_none());
    }

    /// A pull request `gh` reports without a state is not treated as open —
    /// stacking onto something unreadable is the failure this guards.
    #[test]
    fn a_pull_request_with_no_state_is_not_open() {
        let pr = parse_pr_view(br#"{"number":7,"url":"https://example.invalid/7"}"#)
            .unwrap()
            .expect("gh answered, so there is a pull request");
        assert!(!pr.is_open());
    }

    /// A merged pull request found for a deleted `starts_from` names the branch
    /// it went into — the base `stack` should now open the dependent's own
    /// pull request against, in place of the `base:` fallback that needs a
    /// still-resolving branch of its own.
    #[test]
    fn a_merged_pull_request_names_its_own_base() {
        let found = parse_head_pr(br#"[{"number":412,"state":"MERGED","baseRefName":"main"}]"#)
            .unwrap()
            .expect("gh listed a pull request for this head");
        assert_eq!(
            found,
            HeadPr::Merged {
                base: "main".to_string(),
                number: 412,
            }
        );
    }

    /// A pull request closed without merging carries nothing forward — named
    /// so `stack` can say so rather than silently having nowhere to open
    /// against.
    #[test]
    fn a_closed_unmerged_pull_request_is_named_rather_than_followed() {
        let found = parse_head_pr(br#"[{"number":412,"state":"CLOSED","baseRefName":"main"}]"#)
            .unwrap()
            .expect("gh listed a pull request for this head");
        assert_eq!(found, HeadPr::ClosedUnmerged { number: 412 });
    }

    /// A merged pull request outranks a closed one for the same head — the
    /// real shape once a first attempt was closed and a later one landed.
    #[test]
    fn a_merged_pull_request_is_preferred_over_a_closed_one_for_the_same_head() {
        let found = parse_head_pr(
            br#"[
                {"number":410,"state":"CLOSED","baseRefName":"main"},
                {"number":412,"state":"MERGED","baseRefName":"main"}
            ]"#,
        )
        .unwrap()
        .expect("gh listed pull requests for this head");
        assert_eq!(
            found,
            HeadPr::Merged {
                base: "main".to_string(),
                number: 412,
            }
        );
    }

    /// No pull request at all for the head reads as `None` — the caller's cue
    /// to fall back to today's "resolves to nothing" message.
    #[test]
    fn no_pull_request_for_the_head_is_none() {
        assert_eq!(parse_head_pr(b"[]").unwrap(), None);
    }

    #[test]
    fn owner_repo_reads_both_url_shapes() {
        assert_eq!(
            parse_owner_repo("git@github.com:marvingygas/spoolway.git"),
            Some(("marvingygas".to_string(), "spoolway".to_string()))
        );
        assert_eq!(
            parse_owner_repo("https://github.com/marvingygas/spoolway"),
            Some(("marvingygas".to_string(), "spoolway".to_string()))
        );
        assert_eq!(parse_owner_repo("https://gitlab.com/a/b"), None);
    }

    /// An `origin` spelled through an SSH host alias such as
    /// `github.com-work` (the usual way to hold two GitHub accounts) names
    /// the owner and repo in the path after the alias host, so the owner
    /// is `o` and the repo is `r`.
    #[test]
    fn owner_repo_reads_the_path_after_an_ssh_host_alias() {
        assert_eq!(
            parse_owner_repo("git@github.com-work:o/r.git"),
            Some(("o".to_string(), "r".to_string()))
        );
    }

    /// An open task of another group whose `branch:` was stamped at queue
    /// time but never actually cut is not a conflict — it is a ref `git
    /// merge-tree` cannot even resolve, and that failure exits 1 the same
    /// way a real conflict does, so `group_conflicts` must not trust the
    /// exit code alone. `queue_add` stamps a `branch:` on every task —
    /// `task/<id>`, or `task/<slug>-<id>` under `issue_tracking.key_in_names`;
    /// this one is simply never cut.
    #[test]
    fn a_queued_task_with_no_branch_yet_is_not_a_predicted_conflict() {
        let (repo, _root_guard) = crate::commands::testutil::fixture("group-conflicts-no-ref");
        std::fs::write(repo.root.join("file.txt"), "one\n").unwrap();
        crate::repo::run(&repo.root, "git", &["add", "-A"]).unwrap();
        crate::repo::run(&repo.root, "git", &["commit", "-q", "-m", "seed"]).unwrap();

        let doc = "---\nid: other\ntitle: other, done\ngroup: demo\n\
                   pipeline: default\n---\n## Goal\n\nDo the thing.\n";
        let path = repo.root.join(".other-doc.md");
        std::fs::write(&path, doc).unwrap();
        queue_add(
            &repo,
            &Pipelines::builtin(),
            &QueueAddArgs {
                from: vec![path.display().to_string()],
                base: Some("plan/demo".to_string()),
                dry_run: false,
                no_tracking: Vec::new(),
            },
            &repo.root,
            false,
        )
        .unwrap();

        let this = Task::parse(
            std::path::PathBuf::from("self.md"),
            "---\nid: self\ngroup: mine\nstage: implement\npipeline: default\n---\n## Goal\n",
        )
        .unwrap();
        let conflicts = group_conflicts(&repo, &repo.root, &this, "self");
        assert!(
            conflicts.is_empty(),
            "an unresolvable branch must not be reported as a conflict: {conflicts:?}"
        );
    }

    /// `stack_groups` walks the "after" edge in both directions: a group's
    /// own stack is itself, plus whatever it stacks onto, plus whatever
    /// stacks onto it — `auth-ui` stacks onto `auth-api`, so asking from
    /// either group's own task returns both, and an unrelated `billing`
    /// group is never pulled in.
    #[test]
    fn stack_groups_walks_the_after_edge_both_ways_and_leaves_unrelated_groups_out() {
        let (repo, _root_guard) = crate::commands::testutil::fixture("stack-groups-walk");
        let parse = |yaml: &str| Task::parse(PathBuf::from("t.md"), yaml).unwrap();

        let auth_login = parse(
            "---\nid: auth-login\ngroup: auth-api\nstage: implement\npipeline: default\n---\n",
        );
        let auth_sessions = parse(
            "---\nid: auth-sessions\ngroup: auth-api\ndepends_on: [auth-login]\nstage: implement\n\
             pipeline: default\n---\n",
        );
        // Its own group's first task, stacking onto `auth-api`'s own last
        // task — the one shape `check_dependencies_set` accepts.
        let auth_form = parse(
            "---\nid: auth-form\ngroup: auth-ui\ndepends_on: [auth-sessions]\nstage: implement\n\
             pipeline: default\n---\n",
        );
        let billing =
            parse("---\nid: billing\ngroup: billing\nstage: implement\npipeline: default\n---\n");
        let tasks = vec![auth_login, auth_sessions, auth_form, billing];

        let from_login = stack_groups(&repo, &tasks, &tasks[0]);
        assert_eq!(
            from_login,
            ["auth-api", "auth-ui"]
                .map(String::from)
                .into_iter()
                .collect(),
            "the base group's own stack reaches forward to what stacks onto it"
        );

        let from_form = stack_groups(&repo, &tasks, &tasks[2]);
        assert_eq!(
            from_form,
            ["auth-api", "auth-ui"]
                .map(String::from)
                .into_iter()
                .collect(),
            "the stacking group's own stack reaches back to what it stacks onto"
        );

        let from_billing = stack_groups(&repo, &tasks, &tasks[3]);
        assert_eq!(
            from_billing,
            ["billing"].map(String::from).into_iter().collect(),
            "an unrelated group's stack is itself alone"
        );
    }

    /// The body is the task file and the tag under it, and nothing else: no
    /// rule set above it, no undeclared-file list, no conflict warning, and no
    /// trace of who ran the task — an address in a trailer is what this shape
    /// dropped.
    #[test]
    fn compose_body_is_the_task_body_and_the_tag_alone() {
        let body = compose_body("## Goal\n\nDo the thing.\n");
        assert_eq!(
            body,
            "## Goal\n\nDo the thing.\n\nCo-Authored-By: Claude Code\n"
        );
        assert!(!body.contains('─'), "no rule opens the trailer");
        assert!(!body.contains('@'), "a trailer names no address");
    }

    /// Over the limit, the cut lands on a section boundary — never a hard cut
    /// mid-sentence when a heading was available to cut at instead — and the
    /// tag still closes whatever body survives.
    #[test]
    fn compose_body_cuts_at_a_section_boundary_past_the_limit() {
        let mut long_body = String::new();
        for i in 0..2000 {
            long_body.push_str(&format!(
                "## Section {i}\n\nSome text about section {i}.\n\n"
            ));
        }
        let body = compose_body(&long_body);
        assert!(body.len() <= MAX_BODY, "{} bytes", body.len());
        assert!(body.trim_end().ends_with(CO_AUTHOR));
        // The cut happened right at a section boundary: what is left ends on
        // a paragraph, never mid-heading or mid-sentence.
        let before_tag = body.trim_end().strip_suffix(CO_AUTHOR).unwrap();
        assert!(before_tag.trim_end().ends_with('.'));
    }

    /// `## Status Log` and `## Handoff` move into one closed fold, in the
    /// order the task file had them, with the blank line after `</summary>`
    /// GitHub needs to render the markdown inside rather than show it raw.
    #[test]
    fn compose_body_folds_status_log_and_handoff() {
        let body = compose_body(
            "## Context\n- a thing\n\n\
             ## Status Log\n- 2026-09-27 14:02 implement: pass\n\n\
             ## Handoff\n- review: check the thing\n",
        );
        assert_eq!(
            body,
            "## Context\n- a thing\n\n\
             <details>\n<summary>Run history</summary>\n\n\
             ## Status Log\n- 2026-09-27 14:02 implement: pass\n\n\
             ## Handoff\n- review: check the thing\n\
             </details>\n\n\
             Co-Authored-By: Claude Code\n"
        );
    }

    /// A section that sits between two plan sections in the task file still
    /// moves whole into the fold — its position in the body does not decide
    /// whether it folds, only its heading does.
    #[test]
    fn compose_body_folds_a_section_from_the_middle_of_the_body() {
        let body = compose_body(
            "## Context\n- a thing\n\n\
             ## Handoff\n- review: check the thing\n\n\
             ## Acceptance criteria\n- it works\n",
        );
        assert_eq!(
            body,
            "## Context\n- a thing\n\n\
             ## Acceptance criteria\n- it works\n\n\
             <details>\n<summary>Run history</summary>\n\n\
             ## Handoff\n- review: check the thing\n\
             </details>\n\n\
             Co-Authored-By: Claude Code\n"
        );
    }

    /// The fold's order is where each heading sits in the file, not
    /// `RUN_HISTORY_HEADINGS`'s own order: `## Handoff` comes before
    /// `## Blocker` and `## Status Log` here, the reverse of that constant,
    /// and each is pulled out of the middle of the plan.
    #[test]
    fn compose_body_folds_in_file_order_not_constant_order() {
        let body = compose_body(
            "## Context\n- a thing\n\n\
             ## Handoff\n- review: check the thing\n\n\
             ## Acceptance criteria\n- it works\n\n\
             ## Blocker\n- stuck on x\n\n\
             ## Non-goals\n- out of scope\n\n\
             ## Status Log\n- did stuff\n",
        );
        assert_eq!(
            body,
            "## Context\n- a thing\n\n\
             ## Acceptance criteria\n- it works\n\n\
             ## Non-goals\n- out of scope\n\n\
             <details>\n<summary>Run history</summary>\n\n\
             ## Handoff\n- review: check the thing\n\n\
             ## Blocker\n- stuck on x\n\n\
             ## Status Log\n- did stuff\n\
             </details>\n\n\
             Co-Authored-By: Claude Code\n"
        );
    }

    /// `## Hook error` is the fourth section that folds, alongside the
    /// three a command step's own failure already writes — a failed hook's
    /// own last output must never land loose in a pull request body.
    #[test]
    fn compose_body_folds_hook_error_too() {
        let body = compose_body(
            "## Context\n- a thing\n\n\
             ## Status Log\n- paused\n\n\
             ## Hook error\n  Last output:\n\n      it broke\n\n\
             ## Acceptance criteria\n- it works\n",
        );
        assert_eq!(
            body,
            "## Context\n- a thing\n\n\
             ## Acceptance criteria\n- it works\n\n\
             <details>\n<summary>Run history</summary>\n\n\
             ## Status Log\n- paused\n\n\
             ## Hook error\n  Last output:\n\n      it broke\n\
             </details>\n\n\
             Co-Authored-By: Claude Code\n"
        );
    }

    /// Extraction only ever removes the four named sections' own ranges —
    /// plan text elsewhere, including a blank-line run inside a fenced code
    /// block, comes through byte for byte rather than being swept up by a
    /// global normalizing pass.
    #[test]
    fn compose_body_leaves_plan_text_outside_the_fold_untouched() {
        let body = compose_body("## Context\n```\nline a\n\n\nline b\n```\n\n## Status Log\n- x\n");
        assert!(
            body.contains("line a\n\n\nline b"),
            "a code block's own blank lines are not the fold's to collapse: {body:?}"
        );
    }

    /// A body with none of the four sections gets no fold at all — the
    /// body is the task body and the tag, same as before this change.
    #[test]
    fn compose_body_has_no_fold_when_no_run_history_sections_exist() {
        let body = compose_body("## Context\n- a thing\n\n## Acceptance criteria\n- it works\n");
        assert!(!body.contains("<details>"));
        assert!(!body.contains("Run history"));
        assert_eq!(
            body,
            "## Context\n- a thing\n\n## Acceptance criteria\n- it works\n\n\
             Co-Authored-By: Claude Code\n"
        );
    }

    /// Once the plan sections alone are too long for the fold to fit
    /// alongside them, the fold is dropped whole rather than split by the
    /// cut — no output ever has a `<details>` without its `</details>`.
    #[test]
    fn compose_body_never_splits_the_fold_when_the_cut_drops_it() {
        let mut long_body = String::new();
        for i in 0..2000 {
            long_body.push_str(&format!(
                "## Section {i}\n\nSome text about section {i}.\n\n"
            ));
        }
        long_body.push_str("## Status Log\n- 2026-09-27 14:02 implement: pass\n");

        let body = compose_body(&long_body);
        assert!(body.len() <= MAX_BODY, "{} bytes", body.len());
        assert!(body.trim_end().ends_with(CO_AUTHOR));
        assert!(
            !body.contains("<details>"),
            "the fold has no room left once the plan sections alone fill the budget"
        );
        assert!(!body.contains("</details>"));
    }
}
