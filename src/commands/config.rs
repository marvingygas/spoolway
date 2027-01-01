//! `spoolway config`: reading and editing `config.toml` through the same
//! deserialiser that loads it.

use std::path::PathBuf;

use serde::Serialize;

use super::*;

/// What to tell a lane whose `config.toml` is its own branch's copy, or
/// `None` where the file it reads is the dispatcher's.
///
/// The gate is [`Repo::checkout_in_lane_dir`], not [`Repo::in_lane_worktree`]:
/// a home-mode lane, or a lane whose branch has no `.spoolway/`, has a
/// `checkout` that is the dispatcher's own folder. It reads the file the
/// dispatcher runs on, so the note would be untrue there.
fn lane_config_note_text(repo: &Repo) -> Option<&'static str> {
    repo.checkout_in_lane_dir().then_some(
        "note: the dispatcher reads the project's config, not this worktree's. \
         a change to this worktree's config.toml does not reach it; put the \
         setting you wanted in your report, and a person will make the change.",
    )
}

/// Tells a lane that the branch copy of `config.toml` a read command is about
/// to show is not the one the dispatcher runs on.
///
/// The dispatcher loads the main checkout's `config.toml` once. A lane that
/// edits its own worktree's copy and then reads it back here sees its edit
/// pass, commits it, and finds the task refused again, with an unreviewed
/// config change riding in its pull request. The line goes to standard
/// error, so the value `config get` prints, and the JSON `config list` and
/// `doctor` print, stay exactly what a script parsing them expects.
/// Nothing is printed outside a lane's own worktree.
pub(crate) fn lane_config_note(repo: &Repo) {
    if let Some(note) = lane_config_note_text(repo) {
        eprintln!("{note}");
    }
}

/// Reads the checkout's own file — see [`config_get`] for why.
pub fn config_show(repo: &Repo) -> Result<()> {
    if let Some(note) = repo.checkout_note()? {
        note.print(false)?;
    }
    lane_config_note(repo);
    let config = Config::load(&repo.checkout)?;
    print!("{}", toml::to_string_pretty(&config)?);
    Ok(())
}

/// Every scalar setting as `key = value`, one per line — the same keys
/// [`config_get`] and [`config_set`] resolve, so a person can see what is
/// there to change without paging through [`config_show`]'s TOML. Reads
/// `repo.checkout` for the same reason [`config_get`] does.
///
/// The list is [`crate::confkv::all_settings`], not `entries`: it also names
/// the keys the file omits — every profile's `concurrency` and every
/// `[models]` field of a glob the config already carries — so nothing that
/// resolves to a value today is missing from it. A `[models]` glob nobody has named yet
/// is settable but unlistable, since that keyspace has no bound.
///
/// The rows come out in key order, so a setting is where a person looks for
/// it rather than wherever the file happened to put it.
pub fn config_list(repo: &Repo, json: bool) -> Result<()> {
    if let Some(note) = repo.checkout_note()? {
        note.print(json)?;
    }
    lane_config_note(repo);
    let config = Config::load(&repo.checkout)?;
    let entries = crate::confkv::all_settings(&config)?;

    if json {
        let rows: Vec<serde_json::Value> = entries
            .iter()
            .map(|e| serde_json::json!({ "key": e.key, "value": e.value }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }

    print!("{}", render_config_list(&entries));
    Ok(())
}

/// The `key = value` block [`config_list`] prints, built as a string so a
/// test can assert on it — one row per setting, the `=` aligned in a column.
fn render_config_list(entries: &[crate::confkv::Entry]) -> String {
    let width = entries.iter().map(|e| e.key.len()).max().unwrap_or(0);
    let mut out = String::new();
    for entry in entries {
        out.push_str(&format!("{:<width$} = {}\n", entry.key, entry.value));
    }
    out
}

/// Reads `repo.checkout`, not `repo.root`: a lane standing in a linked
/// worktree is asking about the file beside it, and `repo.config` (loaded
/// from `Repo::setup_source` once, in `Repo::discover`) would answer for a file that is not
/// the one in front of the command. In the main checkout the two are the same
/// directory, so this changes nothing there. In a lane's worktree the value
/// is the worktree's, so [`lane_config_note`] says on standard error that the
/// dispatcher does not run on it.
pub fn config_get(repo: &Repo, key: &str) -> Result<()> {
    if let Some(note) = repo.checkout_note()? {
        note.print(false)?;
    }
    lane_config_note(repo);
    let config = Config::load(&repo.checkout)?;
    println!("{}", crate::confkv::get(&config, key)?);
    Ok(())
}

/// Write one key into the setup's own config.
///
/// [`Repo::source_write_root`] decides where. The main checkout writes its
/// own file, or the `source` folder's while its setup is read from one, and
/// the note after the write names that folder. A worktree on its own branch
/// writes the worktree's copy, so the change can ride that branch into a pull
/// request; the dispatcher keeps reading the main checkout's until the branch
/// merges. A worktree that
/// borrows the main checkout's setup, or that is on a detached HEAD, is
/// refused with the `-C` invocation that lands in the file the dispatcher
/// reads. A dispatcher lane's worktree is refused too, but without that
/// line: the lane is told to put the setting in its report instead.
pub fn config_set(repo: &Repo, key: &str, value: &str) -> Result<()> {
    let write = repo.source_write_root(
        &crate::commands::refusal::CONFIG_SET,
        "config",
        &format!("config set {key} {value}"),
    )?;
    let write_root: &Path = &write.root;
    crate::confkv::check_typed(key, value)?;
    // Held from the load to the save: a config loaded before the lock was
    // taken is the one a parallel `config set` has since changed, and saving
    // from it either drops that call's key or is refused by `save_key`.
    let _lock = crate::lock::EditLock::acquire(&repo.edit_lock_path())?;
    // Built from the tracked file alone. `repo.config` has the override
    // layer merged in, so saving a key out of it checks the tracked text
    // against values it never held and refuses every key but the overridden
    // one — or writes the layer's value into the tracked file.
    let tracked = Config::load_tracked(write_root)?;
    let updated = crate::confkv::set(&tracked, key, value)?;
    updated.save_key(write_root, key)?;
    println!("{key} = {}", crate::confkv::get(&updated, key)?);
    if let Some(note) = write.note() {
        println!("{note}");
    }
    for line in follow_up_lines(repo, write_root, key, &updated)? {
        eprintln!("{line}");
    }
    Ok(())
}

/// Every line `config set` prints on stderr after the save, read from the
/// config `write_root` now runs on rather than from `updated`.
///
/// `doctor` and the dispatcher judge the override-merged config, so the
/// warnings and file checks must too: judged on the tracked file alone, a set
/// that breaks a check only because a layer key enables it would pass in
/// silence, and a layer key that already repairs it would draw a warning
/// `doctor` never raises. The checks are warnings, never refusals: a script
/// sets keys in sequence, and the next command may be the one that makes a
/// check pass.
fn follow_up_lines(
    repo: &Repo,
    write_root: &Path,
    key: &str,
    updated: &Config,
) -> Result<Vec<String>> {
    // The file just written, not `repo.root`'s: in a worktree of its own the
    // value was saved there, and the main checkout's copy would read as the
    // layer shadowing it.
    let merged = Config::load(write_root)?;
    let mut lines = Vec::new();
    lines.extend(shadow_note(write_root, key, updated, &merged)?);
    for warning in crate::confkv::warnings(&merged, key) {
        lines.push(format!("warning: {warning}"));
    }
    for failure in super::doctor::failures_after_set(repo, &merged, key) {
        lines.push(format!("warning: {failure}"));
    }
    Ok(lines)
}

/// The note `config set` prints when the value in effect for `key` once the
/// set is saved is not the one just set, or `None` when it is. It blames the
/// override layer only when `overrides/config.toml` exists and holds `key`.
///
/// Compares the `merged` config with `updated` to decide whether to speak,
/// rather than reading which keys `overrides/config.toml` carries: a layer
/// value that fails to apply (a cross-field pair it breaks, for one) is
/// dropped on load, so a key the file names can still take the value just
/// set. The file's keys only choose the wording. The advice starts with the
/// one-key route, `override drop config.toml <key>`, spelled as the layer
/// file holds it, once for each leaf that sets the key: a layer can hold the
/// retired and the current spelling together. The whole-layer forms come after it because they act on
/// every key: `drop` deletes every key in a file that lives outside git, and
/// `promote` writes all of them into the tracked file, overwriting the value
/// just set with the layer's.
fn shadow_note(
    root: &Path,
    key: &str,
    updated: &Config,
    merged: &Config,
) -> Result<Option<String>> {
    let effective = crate::confkv::get(merged, key)?;
    if effective == crate::confkv::get(updated, key)? {
        return Ok(None);
    }
    let overrides = crate::overrides::dir_if_identified(root)?;
    // The mismatch has a second possible cause: a write that landed after
    // this one and replaced it. Naming a layer file that is not there, or
    // does not hold the key, sends the person to fix the wrong place.
    let layer_file = match overrides {
        Some(dir) => {
            let leaves = crate::overrides::config_patch_leaves_for(&dir, key)?;
            (!leaves.is_empty()).then(|| (crate::overrides::config_patch_path(&dir), leaves))
        }
        None => None,
    };
    let Some((path, leaves)) = layer_file else {
        return Ok(Some(format!(
            "note: the value in effect for `{key}` is {effective}, not the value just set, \
             and no override sets it. another change to the config landed after this one; \
             run `spoolway config get {key}` to see what it holds, and set it again if \
             that is not what you want."
        )));
    };
    // A layer can set one key through its retired spelling and its current
    // one at once. Each leaf needs its own drop, and naming one as enough
    // would leave the value just set shadowed by the other.
    let drops = leaves
        .iter()
        .map(|leaf| format!("`spoolway override drop config.toml {leaf}`"))
        .collect::<Vec<_>>();
    let one_key_route = match drops.as_slice() {
        [only] => format!("{only} removes just that key and lets the value just set apply."),
        _ => format!(
            "{} each remove one of the keys that set it; the value just set applies once \
             every one is gone.",
            drops.join(" and ")
        ),
    };
    Ok(Some(format!(
        "note: {} still sets `{key}`, so the value in effect is {effective}.\n  \
         {one_key_route} `spoolway override drop config.toml` clears the whole \
         config layer, and \
         `spoolway override promote config.toml` writes all of its keys, this one \
         included, into the tracked file.",
        path.display()
    )))
}

/// `spoolway config source <folder>` and `config source --clear`: set, change
/// or remove the `source` line of the project `cwd` belongs to.
///
/// Takes the working directory, not a `Repo`: a `Repo` cannot be discovered
/// while the source is missing or holds no `.spoolway/`, and that refusal is
/// what sends a person to this command.
pub fn config_source(cwd: &Path, folder: Option<&Path>, in_lane: bool) -> Result<()> {
    // `in_lane` is read from `SPOOLWAY_TASK` at the CLI boundary. A lane's
    // refusal is logged here, where a `Repo` can be had: the project is read
    // leniently, and the refusal stands where it cannot be read.
    let change = crate::repo::change_source(
        cwd,
        folder,
        &crate::commands::refusal::CONFIG_SOURCE,
        in_lane,
    )
    .inspect_err(|err| {
        if err.is::<crate::repo::SourceRefusedInLane>()
            && let Ok((repo, _, _)) = Repo::discover_lenient(cwd)
        {
            crate::commands::note_lane_refused(
                &repo,
                &crate::commands::refusal::CONFIG_SOURCE.spoken(),
                crate::repo::SourceRefusedInLane::WHY,
                None,
                None,
            );
        }
    })?;
    match change {
        crate::repo::SourceChange::Set(folder) => println!(
            "  spoolway uses {} as its setup",
            crate::repo::shorten_home(&folder)
        ),
        crate::repo::SourceChange::Cleared(old) => {
            println!("  cleared the source {}", crate::repo::shorten_home(&old))
        }
        crate::repo::SourceChange::NothingSet => println!("  no source is set, so nothing changed"),
    }
    Ok(())
}

/// `spoolway config path`: every place this project's own setup lives — the
/// setup folder (`.spoolway/` in repo mode, a workspace's `config/` in home
/// mode), the plans folder, the private layer's `local/` (repo mode only —
/// home mode has none, since the whole setup is already private), the
/// override layer's `overrides/`, the routines folder and both cron-job
/// stores — plus this checkout's own workspace and every workspace on the
/// machine, so the skill can propose `spoolway init --workspace <name>`
/// without building a path by hand.
///
/// This is what `spoolway-config`'s "never reach past" rule names, and the
/// skill reads every path from here instead of building them itself, so a
/// project laid out differently from the skill's own assumptions still
/// routes correctly. See [`config_path_anywhere`] for the checkout-no-one-
/// claims case, which this never sees — it is handed an already-discovered
/// `Repo`.
pub fn config_path(repo: &Repo, json: bool) -> Result<()> {
    if let Some(note) = repo.checkout_note()? {
        note.print(json)?;
    }
    print_config_paths(&ConfigPaths::for_repo(repo), json)
}

/// [`config_path`]'s own entry point from `main`, for a checkout
/// `Repo::discover` may or may not recognise as a project at all —
/// `config path` is the one command the skill needs to still answer in a
/// checkout nothing claims yet, with `mode: null` and the workspace list,
/// since that is exactly the information `spoolway init --workspace <name>`
/// needs next. [`Repo::is_unclaimed`] covers both shapes that refusal takes
/// — nothing anywhere names this checkout, or a broken workspace file
/// elsewhere leaves that undecided — and in the second shape the broken
/// file still turns up in the workspace list, with its own `error` field,
/// rather than taking down the whole command. Every other refusal
/// `Repo::discover` can give — a `.spoolway/` left on another branch, a
/// workspace listing a clone whose folder is gone, two workspaces both
/// claiming this root — still names an actual owner with an actual problem,
/// so those propagate exactly as `Repo::discover` reported them.
pub fn config_path_anywhere(cwd: &Path, json: bool) -> Result<()> {
    match Repo::discover(cwd) {
        Ok(repo) => config_path(&repo, json),
        Err(err) if Repo::is_unclaimed(&err) => print_config_paths(&ConfigPaths::unclaimed(), json),
        Err(err) => Err(err),
    }
}

/// [`ConfigPaths`]'s text form — one row per field, the same order `--json`
/// lists them in, and the same wording whether or not a project was found.
fn print_config_paths(paths: &ConfigPaths, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(paths)?);
        return Ok(());
    }

    println!("mode:      {}", paths.mode.unwrap_or("-"));
    println!("setup:     {}", display_opt(paths.setup.as_deref()));
    println!("plans:     {}", display_opt(paths.plans.as_deref()));
    if let Some(local) = &paths.local {
        println!("local:     {}", local.display());
    }
    println!("overrides: {}", display_opt(paths.overrides.as_deref()));
    println!("routines:  {}", display_opt(paths.routines.as_deref()));
    match &paths.jobs {
        Some(jobs) => {
            println!("jobs.user:    {}", jobs.user.display());
            println!("jobs.project: {}", jobs.project.display());
        }
        None => println!("jobs:      -"),
    }
    println!("workspace: {}", paths.workspace.as_deref().unwrap_or("-"));
    if paths.workspaces.is_empty() {
        println!("workspaces: -");
    } else {
        for place in &paths.workspaces {
            match &place.error {
                Some(error) => println!("workspaces: {} — {error}", place.name),
                None => println!(
                    "workspaces: {} {} (clones: {})",
                    place.name,
                    place.config.display(),
                    place.clones
                ),
            }
        }
    }
    Ok(())
}

/// `-` for a path `config path`'s text form has nothing to show — a checkout
/// no project claims, where [`ConfigPaths::unclaimed`] leaves every project
/// path `None`.
fn display_opt(path: Option<&Path>) -> String {
    path.map(|p| p.display().to_string())
        .unwrap_or_else(|| "-".to_string())
}

/// Both job stores [`config_path`] prints: the user-scoped one in this
/// machine's project home, and the one tracked in the checkout — see
/// [`Repo::user_jobs_file`] and [`Repo::jobs_file`].
#[derive(Debug, PartialEq, Serialize)]
struct JobPaths {
    user: PathBuf,
    project: PathBuf,
}

/// Everything [`config_path`] and [`config_path_anywhere`] print — a plain
/// struct so a test can build one and assert its fields directly, the same
/// way [`render_config_contract`] lets a test assert a string without
/// capturing stdout.
///
/// Every field but `mode` and `workspaces` is `None`/empty only in
/// [`ConfigPaths::unclaimed`]: an ordinary project, repo mode or home mode,
/// fills in all of them, so a project keeps every value `config path`
/// printed for it before — only an unclaimed checkout sees the `null`s.
#[derive(Debug, PartialEq, Serialize)]
struct ConfigPaths {
    mode: Option<&'static str>,
    setup: Option<PathBuf>,
    /// Where plan pages are written and listed: the workspace's `plans/` in
    /// home mode, the project home's in repo mode — see [`Repo::plans_dir`].
    /// The planning skills read it here instead of building the path.
    plans: Option<PathBuf>,
    /// `None` in home mode or when unclaimed: home mode's whole setup is
    /// already private, so there is no second private layer to report — see
    /// [`crate::local::is_repo_mode`].
    local: Option<PathBuf>,
    overrides: Option<PathBuf>,
    routines: Option<PathBuf>,
    jobs: Option<JobPaths>,
    /// This checkout's own workspace name, home mode only.
    workspace: Option<String>,
    /// Every workspace on the machine, whatever this checkout's own mode —
    /// the skill reads it to propose `spoolway init --workspace <name>`.
    workspaces: Vec<crate::repo::WorkspacePlace>,
}

impl ConfigPaths {
    fn for_repo(repo: &Repo) -> Self {
        // A tracked `.spoolway/` always wins — the same precedence
        // `crate::local::is_repo_mode` gives it — so a project that has one
        // is unambiguously repo mode without ever consulting the workspace
        // registry, which a stray `project.toml` elsewhere on the machine
        // naming this same root by mistake could otherwise contradict.
        let home_clone = (!crate::config::tracked_setup_dir_in(&repo.checkout).is_dir())
            .then(|| crate::repo::workspace_clone(&repo.checkout))
            .flatten();
        let mode = Some(if home_clone.is_some() { "home" } else { "repo" });
        let workspace = home_clone.and_then(|clone| {
            clone
                .workspace
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
        ConfigPaths {
            mode,
            setup: Some(repo.setup_dir()),
            plans: Some(repo.plans_dir()),
            local: crate::local::is_repo_mode(&repo.checkout).then(|| repo.local_dir()),
            overrides: Some(repo.overrides_dir()),
            routines: Some(repo.routines_dir()),
            jobs: Some(JobPaths {
                user: repo.user_jobs_file(),
                project: repo.jobs_file(),
            }),
            workspace,
            workspaces: crate::repo::workspace_places(),
        }
    }

    /// What `config path` answers when `Repo::discover` found nothing
    /// claiming this checkout — every project path `None`, but still the
    /// workspace list, since that is what the skill needs before offering
    /// `spoolway init --workspace <name>`.
    fn unclaimed() -> Self {
        ConfigPaths {
            mode: None,
            setup: None,
            plans: None,
            local: None,
            overrides: None,
            routines: None,
            jobs: None,
            workspace: None,
            workspaces: crate::repo::workspace_places(),
        }
    }
}

/// `spoolway config contract`: every setting `config.toml` may carry, its
/// values and one sentence about it — rendered from
/// [`crate::confkv::reference_table`], the same register the file's own
/// header table is written from, so a setting is documented once rather than
/// copied a second time into this command's own prose.
pub fn config_contract(repo: &Repo) -> Result<()> {
    if let Some(note) = repo.checkout_note()? {
        note.print(false)?;
    }
    print!("{}", render_config_contract());
    Ok(())
}

/// [`config_contract`]'s body, built as a string so a test can assert it
/// against [`crate::confkv::reference_table`] directly rather than capturing
/// stdout.
fn render_config_contract() -> String {
    let commands: &[(&str, &str)] = &[
        ("spoolway config get <key>", "read one value"),
        (
            "spoolway config set <key> <value>",
            "write one, validated the same way loading the file does",
        ),
        ("spoolway config list", "every settable key, one per line"),
        ("spoolway config show", "the whole file"),
        (
            "spoolway config path",
            "every place the setup lives, and every workspace",
        ),
        (
            "spoolway config edit",
            "open it in $VISUAL, $EDITOR or vim, re-validated on save",
        ),
        (
            "spoolway config override",
            "patch it without touching the tracked file — see `spoolway override contract`",
        ),
    ];
    let width = commands.iter().map(|(cmd, _)| cmd.len()).max().unwrap_or(0);

    let mut out = String::new();
    out.push_str("THE CONFIG CONTRACT\n");
    out.push_str("====================\n\n");
    out.push_str(&crate::confkv::reference_table());
    for (cmd, note) in commands {
        out.push_str(&format!("{cmd:width$}  {note}\n"));
    }
    out
}

/// Open the config file in the user's editor, then re-validate it.
///
/// Runs on a lenient discovery, because a config that no longer parses is
/// exactly when you want to open it. The validation afterwards uses the same
/// deserialiser every command loads through, so what this accepts is what the
/// next command will. It then reports the values that load but that `doctor`
/// fails, which loading alone does not catch.
///
/// Takes `checkout`, not `root`, and deliberately never refuses the way
/// `config_set` does: opening the file in front of you is the point, and a
/// worktree changing this file — a task renaming a table, say — has to be
/// able to validate its own copy without reaching for `-C`.
pub fn config_edit(checkout: &Path) -> Result<()> {
    let path = Config::path_in(checkout);
    open_in_editor(&path)?;

    match Config::load(checkout) {
        Ok(_) => {
            // Loading skips the range and cross-field checks `config set`
            // makes, so "parses" alone would approve a line that `doctor`
            // fails. Read without the override layer: a layer key that
            // corrects a bad value would hide it while this file still
            // holds it.
            let problems = crate::confkv::value_problems(&Config::load_tracked(checkout)?);
            if !problems.is_empty() {
                let all: Vec<String> = problems.iter().map(|p| p.named()).collect();
                bail!(
                    "{} parses, but holds {} value(s) spoolway cannot run on: {} — reopen it \
                     with `spoolway config edit`",
                    path.display(),
                    problems.len(),
                    all.join("; ")
                );
            }
            println!("{} — parses", path.display());
            Ok(())
        }
        Err(err) => Err(err.context(format!(
            "{} no longer parses — reopen it with `spoolway config edit`",
            path.display()
        ))),
    }
}

/// Open `path` in the editor the board would pick and wait for it, refusing on
/// a nonzero exit. Only [`config_edit`] calls it. `commands::config_override`
/// writes a placeholder file first, so it calls [`editor_line`] before the
/// write and [`run_editor_line`] after it, and a refused editor leaves nothing
/// behind.
///
/// The choice reads only the environment and `PATH`, never the config, so a
/// `config.toml` that no longer parses can still be opened to repair it. The
/// path is quoted through the platform's own escaper, which escapes an
/// embedded `'`: a plain `format!("… '{}'")` would break on a checkout path
/// that contains one, and the editor would exit on a syntax error (finding 71).
pub(super) fn open_in_editor(path: &Path) -> Result<()> {
    run_editor_line(&editor_line(path)?)
}

/// The shell line that opens `path` in the editor the board would pick, or the
/// board's refusal when that editor cannot run.
pub(super) fn editor_line(path: &Path) -> Result<String> {
    Ok(crate::editor::plan(&crate::editor::live_inputs(), path)?.line)
}

/// Run `line` in a shell and wait, so the file is checked only once the
/// editor has exited, even for a Windows `.exe` that draws its own window.
pub(super) fn run_editor_line(line: &str) -> Result<()> {
    let status = crate::platform::shell_command(line)
        .status()
        .with_context(|| format!("could not start `{line}`"))?;
    if !status.success() {
        bail!("`{line}` exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::platform::PathExt;

    /// `config contract` renders from [`crate::confkv::reference_table`]
    /// verbatim rather than a second copy of it — the criterion is that the
    /// two texts agree, and rendering one straight into the other is what
    /// makes that hold by construction rather than by two authors staying in
    /// sync.
    #[test]
    fn config_contract_renders_the_same_reference_table_config_toml_writes() {
        let text = render_config_contract();
        assert!(
            text.contains(&crate::confkv::reference_table()),
            "config contract does not carry config.toml's own header table verbatim"
        );
        assert!(text.contains("dispatch.lane_quiet"));
        assert!(text.contains("spoolway config set"));
        assert!(text.contains("spoolway config override"));
    }

    #[test]
    fn the_editor_line_quotes_a_path_with_a_single_quote() {
        let _pin = crate::editor::pin_editor("sh");
        let line = editor_line(Path::new("/home/u/it's/proj/.spoolway/config.toml")).unwrap();
        // The `'` inside the path is escaped, not left to close the quoting.
        assert!(
            line.contains(r"it'\''s") || line.contains("it''s"),
            "unescaped quote in {line:?}"
        );
        // The editor is still its own unquoted token.
        assert!(line.starts_with("sh "));
    }

    /// `config edit` repairs a broken `config.toml`, so choosing the editor
    /// must not read it, and the check after the editor exits must still run
    /// and report the file as unparsable.
    #[test]
    fn config_edit_opens_an_unparsable_config_and_then_reports_it() {
        let (_repo, checkout, _dir) = worktree_fixture("edit-broken");
        let path = Config::path_in(&checkout);
        std::fs::write(&path, "this is = = not toml\n").unwrap();
        // `true` exits at once, so the broken file is still broken afterwards.
        let _pin = crate::editor::pin_editor("true");
        let err = format!("{:#}", config_edit(&checkout).unwrap_err());
        assert!(err.contains("no longer parses"), "{err}");
    }

    /// A program that is not on `PATH` is refused with the board's remedy
    /// before anything starts, and the file is left as it was.
    #[test]
    fn a_missing_editor_is_refused_with_the_remedy_and_leaves_the_file() {
        let (_repo, checkout, _dir) = worktree_fixture("edit-missing");
        let path = Config::path_in(&checkout);
        let before = std::fs::read_to_string(&path).unwrap();
        let _pin = crate::editor::pin_editor("no-such-editor-for-spoolway");
        let err = format!("{:#}", config_edit(&checkout).unwrap_err());
        assert!(err.contains("$VISUAL") && err.contains("$EDITOR"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    /// The CLI waits for the editor: the line must have finished running when
    /// `run_editor_line` returns.
    #[test]
    fn the_editor_line_is_waited_on() {
        let (_repo, checkout, _dir) = worktree_fixture("edit-wait");
        let marker = checkout.join("waited");
        run_editor_line(&format!("sleep 0.3; touch '{}'", marker.display())).unwrap();
        assert!(marker.exists());
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        crate::repo::run(dir, "git", args)
            .unwrap_or_else(|e| panic!("git {args:?} in {dir:?}: {e:#}"))
    }

    /// A project on its own branch, plus a linked worktree of it — real git,
    /// like `repo::tests::fixture` — so `checkout` and `root` genuinely land
    /// in two different directories, which is the one thing a fixture built
    /// by hand (`testutil::fixture`) can never give this test.
    ///
    /// Both `.spoolway/config.toml` files are written with a value the other
    /// one does not have, so a test reading the wrong file is caught by a
    /// wrong answer rather than by both files agreeing.
    fn worktree_fixture(name: &str) -> (Repo, PathBuf, crate::scratch::ScratchRoot) {
        // A base directory unique to this call, holding both the project and
        // its worktree — mirroring `repo::tests::fixture` — so two `cargo
        // test` processes running this test at once never share a directory.
        // See `scratch`'s module doc for why that matters.
        let base = crate::scratch::root(&format!("config-checkout-{name}"));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "plan/demo"]);
        git(&root, &["config", "user.email", "t@example.com"]);
        git(&root, &["config", "user.name", "t"]);

        let state = root.join(crate::config::STATE_DIR);
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(
            state.join("config.toml"),
            "[unattended]\nblocked_agent = \"from-root\"\n",
        )
        .unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "root"]);

        let wt = base.join("worktree");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/x",
                wt.to_str().unwrap(),
            ],
        );
        std::fs::write(
            wt.join(crate::config::STATE_DIR).join("config.toml"),
            "[unattended]\nblocked_agent = \"from-worktree\"\n",
        )
        .unwrap();

        // Discovery binds a project to its home on its own now, under a
        // scratch home of its own — never under the real `~/.spoolway/`.
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let home = home.canonical().unwrap();
        let repo =
            crate::platform::test_home::with_home(&home, || crate::repo::Repo::discover(&wt))
                .unwrap();
        assert_ne!(
            repo.checkout, repo.root,
            "the fixture is only useful if it actually lands in a linked worktree"
        );
        (repo, root, base)
    }

    #[test]
    fn config_get_answers_for_the_checkout_not_the_root() {
        let (repo, _root, _base_guard) = worktree_fixture("get");
        config_get(&repo, "unattended.blocked_agent").unwrap();
        // `config_get` prints to stdout, which a unit test cannot capture
        // cheaply — so this also asserts the lower-level read it goes
        // through, which is the part that actually decides the answer.
        let config = Config::load(&repo.checkout).unwrap();
        assert_eq!(config.unattended.blocked_agent, "from-worktree");
    }

    #[test]
    fn config_path_names_the_worktrees_own_setup_folder() {
        let (repo, _root, _base_guard) = worktree_fixture("path");
        assert_eq!(repo.setup_dir(), repo.checkout.join(".spoolway"));
    }

    /// `spoolway-config`'s "never reach past" rule names the setup folder,
    /// `local/` and `overrides/` — this is the command it reads all three
    /// from, so the payload it serialises has to actually carry them, and
    /// `local` has to be present in the ordinary repo-mode case.
    #[test]
    fn config_path_reports_setup_local_and_overrides_in_repo_mode() {
        let (repo, _root_guard) = crate::commands::testutil::fixture("config-path-json");
        // `config_path` itself only prints — exercised here too, so a panic
        // in its own printing path still fails this test — but the
        // assertions below are against [`ConfigPaths`], the payload it
        // serialises, since that is what a caller of `--json` actually reads.
        config_path(&repo, false).unwrap();
        config_path(&repo, true).unwrap();

        assert!(crate::local::is_repo_mode(&repo.checkout));
        let paths = ConfigPaths::for_repo(&repo);
        assert_eq!(paths.mode, Some("repo"));
        assert_eq!(paths.setup, Some(repo.checkout.join(".spoolway")));
        assert_eq!(paths.plans, Some(repo.home.join("plans")));
        assert_eq!(paths.overrides, Some(repo.home.join("overrides")));
        assert_eq!(paths.local, Some(repo.home.join("local")));
        assert_eq!(paths.routines, Some(repo.routines_dir()));
        assert_eq!(
            paths.jobs.as_ref().map(|j| &j.user),
            Some(&repo.user_jobs_file())
        );
        assert_eq!(
            paths.jobs.as_ref().map(|j| &j.project),
            Some(&repo.jobs_file())
        );
        assert_eq!(paths.workspace, None);

        let json = serde_json::to_value(&paths).unwrap();
        assert_eq!(json["mode"], "repo");
        assert_eq!(json["setup"], repo.setup_dir().display().to_string());
        assert_eq!(json["plans"], repo.plans_dir().display().to_string());
        assert_eq!(
            json["overrides"],
            repo.overrides_dir().display().to_string()
        );
        assert_eq!(json["local"], repo.local_dir().display().to_string());
        assert_eq!(json["routines"], repo.routines_dir().display().to_string());
        assert_eq!(
            json["jobs"]["user"],
            repo.user_jobs_file().display().to_string()
        );
        assert_eq!(
            json["jobs"]["project"],
            repo.jobs_file().display().to_string()
        );
        assert!(json["workspace"].is_null());
        assert!(json["workspaces"].is_array());
    }

    /// Home mode's whole setup is already private, so there is no second
    /// private layer for `config path` to report — `local` has to come back
    /// `null`, not the ordinary directory a repo-mode reader would expect.
    #[test]
    fn config_path_reports_no_local_folder_in_home_mode() {
        let root = crate::scratch::root("config-path-home-mode");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "main"]);
        let fake_home = root.parent().unwrap().join(format!(
            "{}-realhome",
            root.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&fake_home);

        crate::platform::test_home::with_home(&fake_home, || {
            let clone = crate::repo::create_workspace(&root).unwrap();
            std::fs::create_dir_all(clone.config_dir()).unwrap();
            let home = crate::mux::project_home(&root).unwrap();
            let repo = Repo {
                borrowed: false,
                started_in_lane: false,
                lane_env: false,
                checkout: root.to_path_buf(),
                root: root.to_path_buf(),
                config: Config::default(),
                home,
            };

            assert!(!crate::local::is_repo_mode(&repo.checkout));
            config_path(&repo, true).unwrap();
            let paths = ConfigPaths::for_repo(&repo);
            assert_eq!(paths.mode, Some("home"));
            assert_eq!(paths.setup, Some(clone.config_dir()));
            assert_eq!(paths.plans, Some(clone.workspace.join("plans")));
            assert_eq!(paths.local, None);
            assert_eq!(
                paths.workspace.as_deref(),
                clone.workspace.file_name().and_then(|n| n.to_str())
            );

            let json = serde_json::to_value(&paths).unwrap();
            assert_eq!(json["mode"], "home");
            assert!(json["local"].is_null());
            assert_eq!(json["workspace"], paths.workspace.clone().unwrap());
        });

        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&fake_home).ok();
    }

    /// In a worktree of its own, `config set` loads, saves and checks the
    /// worktree's `config.toml` and leaves the main checkout's alone.
    #[test]
    fn config_set_in_a_worktree_of_its_own_writes_the_worktrees_file() {
        let (repo, root, _base_guard) = worktree_fixture("set-own");
        let before_root = std::fs::read_to_string(Config::path_in(&root)).unwrap();

        config_set(&repo, "unattended.blocked_agent", "changed").unwrap();

        let wt = Config::load(&repo.checkout).unwrap();
        assert_eq!(wt.unattended.blocked_agent, "changed");
        assert_eq!(
            std::fs::read_to_string(Config::path_in(&root)).unwrap(),
            before_root,
            "the main checkout's file must be byte-identical"
        );
        assert_eq!(
            repo.tracked_write_root(
                &crate::commands::refusal::CONFIG_SET,
                "config",
                "config set k v"
            )
            .unwrap()
            .note()
            .as_deref(),
            Some("  the main checkout keeps its own copy until task/x merges")
        );
    }

    /// A borrowed worktree is refused for having no setup of its own, and
    /// neither config file is touched.
    #[test]
    fn config_set_refuses_a_borrowed_worktree_and_writes_nothing() {
        let (repo, root, _base_guard) = worktree_fixture("set-borrowed");
        let mut borrowed = repo.clone();
        borrowed.checkout = repo.root.clone();
        borrowed.borrowed = true;
        let before_root = std::fs::read_to_string(Config::path_in(&root)).unwrap();
        let before_wt = std::fs::read_to_string(Config::path_in(&repo.checkout)).unwrap();

        let err = config_set(&borrowed, "unattended.blocked_agent", "changed").unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            format!(
                "this worktree's branch has no .spoolway/ of its own, so there is no setup \
                 here to write.\n  spoolway -C {} config set unattended.blocked_agent changed",
                repo.root.display()
            )
        );
        assert_eq!(
            std::fs::read_to_string(Config::path_in(&root)).unwrap(),
            before_root
        );
        assert_eq!(
            std::fs::read_to_string(Config::path_in(&repo.checkout)).unwrap(),
            before_wt
        );
    }

    /// The note is for a lane that reads its own branch's copy of the file.
    /// A home-mode lane has `checkout == root`, the dispatcher's folder, and
    /// is told nothing. Fails if the gate is `in_lane_worktree`, which counts
    /// that lane by where it started.
    #[test]
    fn the_lane_config_note_is_only_for_a_lanes_own_branch_copy() {
        let root = crate::scratch::root("config-lane-note");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let person = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            home: root.join(".home"),
            checkout: root.to_path_buf(),
            root: root.to_path_buf(),
            config: Config::default(),
        };
        assert!(lane_config_note_text(&person).is_none());

        let home_mode_lane = Repo {
            started_in_lane: true,
            ..person.clone()
        };
        assert!(home_mode_lane.in_lane_worktree());
        assert!(lane_config_note_text(&home_mode_lane).is_none());

        let branch_lane = Repo {
            checkout: person.worktree_root().join("task-x"),
            ..person.clone()
        };
        assert!(
            lane_config_note_text(&branch_lane)
                .unwrap()
                .contains("the dispatcher reads the project's config, not this worktree's")
        );
    }

    /// A worktree on a detached HEAD is refused before the save, so the
    /// value is not written and then reported as a failure.
    #[test]
    fn config_set_refuses_a_detached_worktree_and_writes_nothing() {
        let (repo, _root, _base_guard) = worktree_fixture("set-detached");
        git(&repo.checkout, &["checkout", "-q", "--detach"]);
        let before = std::fs::read_to_string(Config::path_in(&repo.checkout)).unwrap();

        let err = config_set(&repo, "unattended.blocked_agent", "changed").unwrap_err();
        assert!(
            format!("{err:#}").contains("detached HEAD"),
            "unexpected message: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(Config::path_in(&repo.checkout)).unwrap(),
            before
        );
    }

    /// A dispatcher lane's worktree is told to report the setting, not handed
    /// a `-C` command, and no config file is touched — not the lane's own,
    /// not the main checkout's.
    #[test]
    fn config_set_refuses_a_lane_worktree_and_writes_nothing() {
        let (repo, root, _base_guard) = worktree_fixture("set-lane");
        let lane_dir = repo.worktree_root().join("lane");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/lane",
                lane_dir.to_str().unwrap(),
            ],
        );
        let mut lane = repo.clone();
        lane.checkout = lane_dir;
        let before_root = std::fs::read_to_string(Config::path_in(&root)).unwrap();
        let before_lane = std::fs::read_to_string(Config::path_in(&lane.checkout)).unwrap();

        let err = config_set(&lane, "unattended.blocked_agent", "changed").unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "the dispatcher reads the project's config, not this worktree's.\n  \
             a lane does not change the project's setup. write the\n  \
             setting you wanted into your report, and a person\n  \
             will make the change."
        );
        assert_eq!(
            std::fs::read_to_string(Config::path_in(&root)).unwrap(),
            before_root
        );
        assert_eq!(
            std::fs::read_to_string(Config::path_in(&lane.checkout)).unwrap(),
            before_lane
        );
    }

    #[test]
    fn config_set_in_the_main_checkout_writes_exactly_where_it_writes_today() {
        let (repo, _root_guard) = crate::commands::testutil::fixture("config-set-main");
        config_set(&repo, "unattended.blocked_agent", "changed").unwrap();
        let config = Config::load(&repo.root).unwrap();
        assert_eq!(config.unattended.blocked_agent, "changed");
    }

    /// `config set issue_tracking.ask_to_deactivate false` writes the key
    /// into `config.toml`, and the project loads with the question off.
    #[test]
    fn config_set_writes_ask_to_deactivate() {
        let (repo, _root_guard) =
            crate::commands::testutil::fixture("config-set-ask-to-deactivate");
        config_set(&repo, "issue_tracking.ask_to_deactivate", "false").unwrap();
        let text = std::fs::read_to_string(Config::path_in(&repo.root)).unwrap();
        assert!(text.contains("ask_to_deactivate = false"), "{text}");
        let config = Config::load(&repo.root).unwrap();
        assert!(!config.issue_tracking.ask_to_deactivate);
    }

    /// `config list` runs both ways, prints `key = value` rows, and names
    /// every scalar key that resolves to a value today —
    /// `issue_tracking.key_in_names` (the criterion the feature has to meet),
    /// a profile's omitted `concurrency`, and a `[models]` glob's omitted
    /// fields — all of it in key order.
    #[test]
    fn config_list_prints_every_settable_key_as_key_equals_value() {
        let (repo, _root_guard) = crate::commands::testutil::fixture("config-list");
        config_list(&repo, false).unwrap();
        config_list(&repo, true).unwrap();

        let config = Config::load(&repo.checkout).unwrap();
        // A glob nothing has named, given one field, so its other fields are
        // the per-entry omissions `config list` now has to carry.
        let config = crate::confkv::set(&config, "models.demo-model-*.input", "3.0").unwrap();
        let entries = crate::confkv::all_settings(&config).unwrap();
        let text = render_config_list(&entries);

        assert!(
            text.lines()
                .any(|l| l.starts_with("issue_tracking.key_in_names ") && l.ends_with(" = true")),
            "key_in_names row missing or not `key = value`:\n{text}"
        );
        // The `=` delimiter the help promises, not a bare column gap — and a
        // single-token key to the left of it.
        for line in text.lines() {
            let (key, _value) = line
                .split_once(" = ")
                .unwrap_or_else(|| panic!("row is not `key = value`: {line}"));
            let key = key.trim_end();
            assert!(
                !key.is_empty() && !key.contains(' '),
                "bad key in row: {line}"
            );
        }
        // Every omitted key `get`/`set` accepts is listed too.
        let expected = [
            // A profile that omits `concurrency` — `pi` among the shipped
            // ones — and an omitted `[models]` field of the glob above.
            "agents.pi.concurrency".to_string(),
            "models.demo-model-*.output".to_string(),
            "models.demo-model-*.context_window".to_string(),
        ];
        for key in expected {
            assert!(
                entries.iter().any(|e| e.key == key),
                "`{key}` is settable but missing from `config list`"
            );
            // And it still resolves through `get`, i.e. the value shown is real.
            assert!(crate::confkv::get(&config, &key).is_ok());
        }
        // The field that *was* set is a plain listed row, not duplicated.
        assert_eq!(
            entries
                .iter()
                .filter(|e| e.key == "models.demo-model-*.input")
                .count(),
            1
        );
        // The omitted keys are found after the file's own, so without a sort
        // they trail the whole list. `agents.pi.concurrency` has to read
        // beside the rest of `agents.pi`, not at the bottom under `update.`.
        let keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        assert_eq!(keys, sorted, "`config list` is not in key order:\n{text}");
    }

    /// Helper for a bare checkout — git-initialised, no `.spoolway/` ever
    /// written into it — the shape of the `config-path-places` acceptance
    /// criterion "a checkout no project claims".
    fn bare_checkout(name: &str) -> crate::scratch::ScratchRoot {
        let root = crate::scratch::root(name);
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        crate::scratch::git_init(&root, &["-b", "main"]);
        crate::repo::run(
            &root,
            "git",
            &["commit", "-q", "--allow-empty", "-m", "seed"],
        )
        .unwrap();
        root
    }

    /// `Repo::discover` refuses a checkout nothing claims — the one refusal
    /// `config_path_anywhere` treats as an answer rather than a hard
    /// failure, so this is the case the acceptance criterion means by "a
    /// checkout no project claims".
    #[test]
    fn config_path_anywhere_exits_ok_for_a_checkout_no_project_claims() {
        let root = bare_checkout("config-path-anywhere-unclaimed");
        let fake_home = root.parent().unwrap().join(format!(
            "{}-realhome",
            root.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&fake_home);

        crate::platform::test_home::with_home(&fake_home, || {
            let err = Repo::discover(&root).unwrap_err();
            assert!(
                Repo::is_unclaimed(&err),
                "the fixture is only useful if the checkout is genuinely unclaimed: {err:#}"
            );

            // A workspace elsewhere on the machine, unrelated to this
            // checkout — still part of the answer, since the skill needs
            // the whole list before proposing `spoolway init --workspace
            // <name>`.
            let other = bare_checkout("config-path-anywhere-other");
            crate::repo::create_workspace(&other).unwrap();

            config_path_anywhere(&root, false).unwrap();
            config_path_anywhere(&root, true).unwrap();

            let places = crate::repo::workspace_places();
            assert_eq!(places.len(), 1, "{places:?}");
            assert!(places[0].error.is_none());
            assert_eq!(places[0].clones, 1);
        });

        std::fs::remove_dir_all(&fake_home).ok();
    }

    /// Review finding on round 1: an unclaimed checkout sitting beside a
    /// workspace whose `project.toml` cannot even be parsed used to make
    /// `Repo::root` bail with "this checkout is in no workspace spoolway can
    /// read, and … does not parse" — a different message from the "no
    /// spoolway project found" [`Repo::is_unclaimed`] originally matched, so
    /// `config_path_anywhere` propagated it as a hard failure instead of
    /// answering `mode: null` with the broken workspace listed. This
    /// reproduces exactly that shape: nothing claims `root`, and the only
    /// thing standing between it and the ordinary "nothing found" refusal is
    /// one broken `project.toml` elsewhere on the machine.
    #[test]
    fn config_path_anywhere_exits_ok_beside_a_broken_workspace_elsewhere() {
        let root = bare_checkout("config-path-anywhere-unclaimed-broken-elsewhere");
        let fake_home = root.parent().unwrap().join(format!(
            "{}-realhome",
            root.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&fake_home);

        crate::platform::test_home::with_home(&fake_home, || {
            let state = crate::mux::state_root();
            let broken = state.join("broken-ws");
            std::fs::create_dir_all(broken.join("config")).unwrap();
            std::fs::write(broken.join(crate::repo::BINDING_FILE), "clones = [\n").unwrap();

            // The exact refusal this used to be, and the one
            // `Repo::is_unclaimed` now has to recognise too.
            let err = Repo::discover(&root).unwrap_err();
            assert!(
                format!("{err:#}").contains("does not parse"),
                "the fixture is only useful if the broken file is what `Repo::root` trips on: \
                 {err:#}"
            );
            assert!(
                Repo::is_unclaimed(&err),
                "a broken workspace file elsewhere must not turn an unclaimed checkout into a \
                 hard failure: {err:#}"
            );

            config_path_anywhere(&root, false).unwrap();
            config_path_anywhere(&root, true).unwrap();

            let places = crate::repo::workspace_places();
            assert_eq!(places.len(), 1, "{places:?}");
            assert_eq!(places[0].name, "broken-ws");
            assert!(places[0].error.is_some());
        });

        std::fs::remove_dir_all(&fake_home).ok();
    }

    /// Everything [`ConfigPaths::unclaimed`] is for: `mode: null`, no
    /// project path, but still the workspace list.
    #[test]
    fn config_paths_unclaimed_has_null_mode_and_no_project_paths() {
        let paths = ConfigPaths::unclaimed();
        assert_eq!(paths.mode, None);
        assert_eq!(paths.setup, None);
        assert_eq!(paths.local, None);
        assert_eq!(paths.overrides, None);
        assert_eq!(paths.routines, None);
        assert!(paths.jobs.is_none());
        assert_eq!(paths.workspace, None);

        let json = serde_json::to_value(&paths).unwrap();
        assert!(json["mode"].is_null());
        assert!(json["setup"].is_null());
        assert!(json["overrides"].is_null());
        assert!(json["routines"].is_null());
        assert!(json["jobs"].is_null());
        assert!(json["workspace"].is_null());
        assert!(json["workspaces"].is_array());
    }

    /// Acceptance criterion: an unreadable `project.toml` gives its own
    /// `workspaces` entry an `error` field, and the rest of the list still
    /// prints rather than the whole command failing.
    #[test]
    fn workspace_places_reports_an_error_for_an_unreadable_project_toml() {
        let fake_home = crate::scratch::root("config-path-workspace-places-broken");
        let _ = std::fs::remove_dir_all(&fake_home);
        std::fs::create_dir_all(&fake_home).unwrap();

        crate::platform::test_home::with_home(&fake_home, || {
            let good = bare_checkout("config-path-workspace-places-good");
            crate::repo::create_workspace(&good).unwrap();

            let state = crate::mux::state_root();
            let broken = state.join("broken-ws");
            std::fs::create_dir_all(broken.join("config")).unwrap();
            // Not valid TOML at all, so it fails to parse as a
            // `WorkspaceToml` — the unreadable case this entry's `error`
            // field exists for.
            std::fs::write(broken.join(crate::repo::BINDING_FILE), "clones = [\n").unwrap();

            let places = crate::repo::workspace_places();
            assert_eq!(places.len(), 2, "{places:?}");
            // `create_workspace` names the folder after `good`'s own
            // basename plus a fresh id, never `good`'s path verbatim — so
            // the readable one is told apart from `broken-ws` by having no
            // `error`, not by its exact name.
            assert!(
                places
                    .iter()
                    .any(|p| p.name != "broken-ws" && p.error.is_none()),
                "the readable workspace is still listed: {places:?}"
            );
            let broken_entry = places
                .iter()
                .find(|p| p.name == "broken-ws")
                .unwrap_or_else(|| panic!("the broken workspace is still listed: {places:?}"));
            assert!(broken_entry.error.is_some());
        });

        std::fs::remove_dir_all(&fake_home).ok();
    }

    /// `config set` edits the tracked `config.toml` against the tracked
    /// values, so an `overrides/config.toml` layer never makes it refuse an
    /// unrelated key and never leaks its own values into the tracked file.
    #[test]
    fn config_set_beside_an_active_override_changes_only_its_own_key_in_the_tracked_file() {
        let base = crate::scratch::root("config-set-beside-override");
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        std::fs::create_dir_all(root.join(crate::config::STATE_DIR)).unwrap();
        git(&root, &["init", "-q", "-b", "plan/demo"]);
        git(&root, &["config", "user.email", "t@example.com"]);
        git(&root, &["config", "user.name", "t"]);
        std::fs::write(
            Config::path_in(&root),
            "[dispatch]\nauto_commit = true\nlane_quiet = \"10m\"\n",
        )
        .unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "seed"]);
        crate::scratch::stamped(&root);

        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let home = home.canonical().unwrap();
        crate::platform::test_home::with_home(&home, || {
            let overrides = crate::overrides::dir_for(&root).unwrap();
            std::fs::create_dir_all(&overrides).unwrap();
            std::fs::write(
                overrides.join(crate::config::CONFIG_FILE),
                "[dispatch]\nlane_quiet = \"5m\"\n",
            )
            .unwrap();
            let repo = Repo {
                borrowed: false,
                started_in_lane: false,
                lane_env: false,
                checkout: root.clone(),
                root: root.clone(),
                config: Config::load(&root).unwrap(),
                home: home.clone(),
            };
            assert_eq!(
                crate::confkv::get(&repo.config, "dispatch.lane_quiet").unwrap(),
                "5m"
            );

            config_set(&repo, "dispatch.auto_commit", "false")
                .expect("an unrelated key must be settable beside an override");
            let tracked = Config::load_tracked(&root).unwrap();
            assert!(!tracked.dispatch.auto_commit);
            assert_eq!(
                crate::confkv::get(&tracked, "dispatch.lane_quiet").unwrap(),
                "10m",
                "the override's 5m must never be written into the tracked file"
            );

            config_set(&repo, "dispatch.lane_quiet", "20m").unwrap();
            let tracked = Config::load_tracked(&root).unwrap();
            assert_eq!(
                crate::confkv::get(&tracked, "dispatch.lane_quiet").unwrap(),
                "20m"
            );
            assert!(!tracked.dispatch.auto_commit);
        });
    }

    /// Runs `body` over a project whose tracked `config.toml` holds `tracked`
    /// and whose `overrides/config.toml` holds `layer`.
    fn with_layer(name: &str, tracked: &str, layer: &str, body: impl FnOnce(&Path)) {
        let base = crate::scratch::root(name);
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        std::fs::create_dir_all(root.join(crate::config::STATE_DIR)).unwrap();
        git(&root, &["init", "-q", "-b", "plan/demo"]);
        std::fs::write(Config::path_in(&root), tracked).unwrap();
        crate::scratch::stamped(&root);
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let home = home.canonical().unwrap();
        crate::platform::test_home::with_home(&home, || {
            let overrides = crate::overrides::dir_for(&root).unwrap();
            std::fs::create_dir_all(&overrides).unwrap();
            std::fs::write(overrides.join(crate::config::CONFIG_FILE), layer).unwrap();
            body(&root);
        });
    }

    /// A layer value that applies decides the value in effect, so setting the
    /// same key in the tracked file gets a note naming that value.
    #[test]
    fn shadow_note_names_the_value_a_layer_key_keeps_in_effect() {
        with_layer(
            "shadow-note-applies",
            "[dispatch]\nlane_quiet = \"10m\"\n",
            "[dispatch]\nlane_quiet = \"5m\"\n",
            |root| {
                let tracked = Config::load_tracked(root).unwrap();
                let updated = crate::confkv::set(&tracked, "dispatch.lane_quiet", "20m").unwrap();
                updated.save_key(root, "dispatch.lane_quiet").unwrap();
                let merged = Config::load(root).unwrap();
                let note = shadow_note(root, "dispatch.lane_quiet", &updated, &merged)
                    .unwrap()
                    .expect("the layer's 5m outranks the 20m just set");
                assert!(note.contains("value in effect is 5m"), "{note}");
                assert!(
                    note.contains("`spoolway override drop config.toml dispatch.lane_quiet`"),
                    "{note}"
                );
            },
        );
    }

    /// A layer value dropped on load (here a `session_blocked_ctx` at or under
    /// `session_reuse_ctx`) decides nothing, so the set takes effect and no
    /// note claims otherwise.
    #[test]
    fn shadow_note_is_silent_for_a_layer_key_that_does_not_apply() {
        with_layer(
            "shadow-note-ignored",
            "[agents.claude]\nkind = \"claude\"\nsession_reuse_ctx = 20\nsession_blocked_ctx = 40\n",
            "[agents.claude]\nsession_blocked_ctx = 15\n",
            |root| {
                let tracked = Config::load_tracked(root).unwrap();
                let updated =
                    crate::confkv::set(&tracked, "agents.claude.session_blocked_ctx", "50")
                        .unwrap();
                updated
                    .save_key(root, "agents.claude.session_blocked_ctx")
                    .unwrap();
                let merged = Config::load(root).unwrap();
                assert_eq!(
                    shadow_note(root, "agents.claude.session_blocked_ctx", &updated, &merged)
                        .unwrap(),
                    None
                );
            },
        );
    }

    /// A value that differs from what was just set, with no layer file at all,
    /// is not the layer's doing: the note must not name `overrides/config.toml`.
    /// Here the tracked file is changed behind the set, as a lost write is.
    #[test]
    fn shadow_note_does_not_name_an_overrides_file_that_is_not_there() {
        with_layer(
            "shadow-note-no-file",
            "[dispatch]\nlane_quiet = \"5m\"\n",
            "",
            |root| {
                let overrides = crate::overrides::dir_if_identified(root).unwrap().unwrap();
                std::fs::remove_file(crate::overrides::config_patch_path(&overrides)).unwrap();
                let tracked = Config::load_tracked(root).unwrap();
                let updated = crate::confkv::set(&tracked, "dispatch.lane_quiet", "20m").unwrap();
                // Not saved: the file still says 5m, as after a lost write.
                let merged = Config::load(root).unwrap();
                let note = shadow_note(root, "dispatch.lane_quiet", &updated, &merged)
                    .unwrap()
                    .expect("5m is in effect, not the 20m just set");
                assert!(!note.contains("overrides"), "{note}");
                assert!(
                    note.contains("value in effect for `dispatch.lane_quiet` is 5m"),
                    "{note}"
                );
            },
        );
    }

    /// A layer written for an older release sets `visible_lanes` through the
    /// retired `keep_finished_lanes`: that is still the layer's doing, so the
    /// note names the file rather than blaming another change.
    #[test]
    fn shadow_note_names_a_layer_that_sets_the_key_by_its_retired_spelling() {
        with_layer(
            "shadow-note-retired",
            "[dispatch]\nvisible_lanes = 5\n",
            "[dispatch]\nkeep_finished_lanes = false\n",
            |root| {
                let tracked = Config::load_tracked(root).unwrap();
                let updated = crate::confkv::set(&tracked, "dispatch.visible_lanes", "3").unwrap();
                let merged = Config::load(root).unwrap();
                let note = shadow_note(root, "dispatch.visible_lanes", &updated, &merged)
                    .unwrap()
                    .expect("the layer's 1 is in effect, not the 3 just set");
                assert!(
                    note.contains("still sets `dispatch.visible_lanes`"),
                    "{note}"
                );
                assert!(
                    note.contains(
                        "`spoolway override drop config.toml dispatch.keep_finished_lanes`"
                    ),
                    "the note must name the one-key removal, spelled as the file holds it: {note}"
                );
            },
        );
    }

    /// A layer can set one key twice, once by its retired spelling and once by
    /// the current one, and the current one is applied last. Dropping only the
    /// retired leaf would leave the value just set shadowed, so the note has to
    /// name a drop for each leaf and must not call either one enough.
    #[test]
    fn shadow_note_names_every_layer_leaf_that_sets_the_key() {
        with_layer(
            "shadow-note-two-leaves",
            "[dispatch]\nvisible_lanes = 5\n",
            "[dispatch]\nkeep_finished_lanes = true\nvisible_lanes = 3\n",
            |root| {
                let tracked = Config::load_tracked(root).unwrap();
                let updated = crate::confkv::set(&tracked, "dispatch.visible_lanes", "7").unwrap();
                let merged = Config::load(root).unwrap();
                let note = shadow_note(root, "dispatch.visible_lanes", &updated, &merged)
                    .unwrap()
                    .expect("the layer's 3 is in effect, not the 7 just set");
                assert!(
                    note.contains(
                        "`spoolway override drop config.toml dispatch.keep_finished_lanes`"
                    ),
                    "{note}"
                );
                assert!(
                    note.contains("`spoolway override drop config.toml dispatch.visible_lanes`"),
                    "{note}"
                );
                assert!(
                    !note.contains("removes just that key"),
                    "one drop is not enough when two keys set it: {note}"
                );
            },
        );
    }

    /// A layer file that exists but holds other keys is not named either.
    #[test]
    fn shadow_note_does_not_name_a_layer_file_that_lacks_the_key() {
        with_layer(
            "shadow-note-other-key",
            "[dispatch]\nlane_quiet = \"5m\"\n",
            "[dispatch]\nauto_commit = false\n",
            |root| {
                let tracked = Config::load_tracked(root).unwrap();
                let updated = crate::confkv::set(&tracked, "dispatch.lane_quiet", "20m").unwrap();
                let merged = Config::load(root).unwrap();
                let note = shadow_note(root, "dispatch.lane_quiet", &updated, &merged)
                    .unwrap()
                    .expect("5m is in effect, not the 20m just set");
                assert!(!note.contains("config.toml"), "{note}");
            },
        );
    }

    /// The checks after a set judge the merged config, as `doctor` does: a
    /// layer that sets `blocked_model` means blanking the tracked one is no
    /// failure, though the tracked file alone would report one.
    #[test]
    fn follow_up_lines_judge_the_config_the_layer_is_merged_into() {
        with_layer(
            "follow-up-merged",
            "[unattended]\nblocked_model = \"opus\"\n",
            "[unattended]\nblocked_model = \"layered\"\n",
            |root| {
                let tracked = Config::load_tracked(root).unwrap();
                let updated = crate::confkv::set(&tracked, "unattended.blocked_model", "").unwrap();
                updated.save_key(root, "unattended.blocked_model").unwrap();
                let repo = Repo {
                    borrowed: false,
                    started_in_lane: false,
                    lane_env: false,
                    checkout: root.to_path_buf(),
                    root: root.to_path_buf(),
                    config: Config::load(root).unwrap(),
                    home: root.join(".home"),
                };
                let lines =
                    follow_up_lines(&repo, &repo.root, "unattended.blocked_model", &updated)
                        .unwrap();
                assert!(
                    !lines.iter().any(|l| l.contains("blocked_model is blank")),
                    "{lines:?}"
                );
            },
        );
    }
}
