//! What a model costs, and how big its window is — resolved, not guessed.
//!
//! `[models]` in `config.toml` is a project's own word on a model, by glob,
//! and it is empty by default: spoolway does not know what you run. Behind
//! it sit two tables nobody has to write — a refreshed copy of litellm's price
//! map under `~/.spoolway/`, then the copy vendored into the binary. Both are
//! distilled to the six numbers [`crate::usage::ModelPrice`] holds, plus one
//! higher tier's rates where litellm prices one. [`resolve`]
//! is the one place that order is applied: a project's own glob first, each
//! price table by exact name after that, and nothing last.
//!
//! The refreshed table is optional user-state: an absent, unreadable, or bad
//! file is ignored. The vendored table is compiled in with [`include_str!`]
//! and parsed once, so that optional layer can never take away a shipped row.
//! [`refresh`] is the only network edge: it shells out to curl, distils the
//! answer completely, and only then atomically replaces one of those tables.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::cli::ModelsRefreshArgs;
use crate::pipeline::{Pipelines, StepKind};
use crate::repo::Repo;
use crate::usage::{ModelPrice, PriceTier, Rates};

/// The sentinel older scaffolds and the annotated generation template use to
/// instruct a person to name a local model.
///
/// Kept recognizable so doctor can diagnose existing files and so pipeline
/// generation can distinguish its illustrative local model from a real one.
/// Fresh bundled pipelines now use explicit blanks instead.
pub const PLACEHOLDER: &str = "your-local-model";

/// litellm's price map, vendored and distilled. See the module docs.
const BUILTIN_JSON: &str = include_str!("../assets/model-prices.json");

/// The price-table file: a short header saying where the numbers came from,
/// then one row per priced chat model. The same shape is read at both layers
/// and written by [`refresh`], so they cannot drift into separate contracts.
#[derive(Deserialize, Serialize)]
struct BuiltinFile {
    source: String,
    license: String,
    generated: Date,
    models: BTreeMap<String, ModelPrice>,
}

const SOURCE_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const SOURCE_PAGE: &str =
    "https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json";
const SOURCE_LICENSE: &str = "MIT";
/// The fetch seam for an offline suite. Production leaves it unset; like
/// `SPOOLWAY_GH` for the stack command, the override changes the external
/// input without giving the command a second implementation.
const SOURCE_URL_ENV: &str = "SPOOLWAY_MODEL_PRICES_URL";
/// The most a rate may be, in USD per million tokens. litellm's highest row
/// today is under $10,000, so a rate past this is a corrupted or hostile
/// value, and pricing a lane with it would bury every real cost beside it.
const MAX_RATE: f64 = 100_000.0;
/// The largest window a row may carry, in tokens. The window decides when a
/// lane resumes a session, so a bad value changes dispatch, not only cost.
/// The largest real window today is about a tenth of this.
const MAX_WINDOW: usize = 100_000_000;
/// The most a built-in-URL fetch may download. The upstream file is about
/// 3 MB, so this stops a swapped or runaway response without touching a real one.
const MAX_FILESIZE: &str = "32M";

/// Distill litellm's raw, provider-wide price map into the rows spoolway uses.
///
/// litellm includes embeddings, image models, and descriptive sample rows in
/// the same map. A chat row without both prices is no price at all, so it is
/// dropped rather than becoming a misleading zero-cost model.
///
/// A row prices itself one of two ways: flat fields beside its name, or a
/// `tiered_pricing` list whose first range starts at zero. The flat fields
/// win where both are present, and the list's next range is the tier only
/// when the row has no `*_above_<N>k_tokens` field to give one.
pub(crate) fn distill(raw: &BTreeMap<String, serde_json::Value>) -> BTreeMap<String, ModelPrice> {
    raw.iter()
        .filter_map(|(name, value)| {
            let row = value.as_object()?;
            if row.get("mode")?.as_str()? != "chat" {
                return None;
            }
            let listed = listed_tiers(row);
            let base = match rates_of(row) {
                Some(rates) => rates,
                None => listed.as_ref()?.0,
            };

            Some((
                name.clone(),
                ModelPrice {
                    context_window: window(row.get("max_input_tokens"))
                        .or_else(|| window(row.get("max_tokens")))
                        .unwrap_or(0),
                    input: base.input,
                    output: base.output,
                    cache_read: base.cache_read,
                    cache_write_5m: base.cache_write_5m,
                    cache_write_1h: base.cache_write_1h,
                    tier: lowest_tier(row).or_else(|| listed.and_then(|(_, tier)| tier)),
                    ..Default::default()
                },
            ))
        })
        .collect()
}

/// The five rates one litellm object names in its unsuffixed fields, in USD
/// per million, or `None` without both an input and an output price.
fn rates_of(fields: &serde_json::Map<String, serde_json::Value>) -> Option<Rates> {
    Some(Rates {
        input: per_million(finite_number(fields.get("input_cost_per_token")?)?),
        output: per_million(finite_number(fields.get("output_cost_per_token")?)?),
        cache_read: optional_rate(fields.get("cache_read_input_token_cost")),
        cache_write_5m: optional_rate(fields.get("cache_creation_input_token_cost")),
        cache_write_1h: optional_rate(fields.get("cache_creation_input_token_cost_above_1hr")),
    })
}

/// A row's `tiered_pricing` list, read as base rates and one higher tier.
///
/// The base is the range that starts at zero, and the tier is the range with
/// the lowest start above it, the one a growing prompt reaches first. A start
/// that is not a whole number of thousands cannot be written as
/// `above_<N>k_tokens`, so that row keeps its base and no tier. `None` when
/// the row has no list, or no range from zero with both prices.
fn listed_tiers(
    row: &serde_json::Map<String, serde_json::Value>,
) -> Option<(Rates, Option<PriceTier>)> {
    let mut ranges: Vec<(f64, Rates)> = row
        .get("tiered_pricing")?
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let entry = entry.as_object()?;
            let start = finite_number(entry.get("range")?.as_array()?.first()?)?;
            Some((start, rates_of(entry)?))
        })
        .collect();
    ranges.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut ranges = ranges.into_iter();
    let (start, base) = ranges.next()?;
    if start != 0.0 {
        return None;
    }
    let tier = ranges.next().and_then(|(start, rates)| {
        let tokens = start as u64;
        (tokens as f64 == start && tokens > 0 && tokens.is_multiple_of(1000)).then_some(PriceTier {
            above_k: tokens / 1000,
            rates,
        })
    });
    Some((base, tier))
}

/// Split distilled rows into the ones spoolway may trust and the names of the
/// ones it refuses: a rate that is negative or above [`MAX_RATE`], or a window
/// above [`MAX_WINDOW`]. A refused row is dropped rather than clamped, because
/// a clamped value would still be a price nobody published.
fn refuse_out_of_range(
    models: BTreeMap<String, ModelPrice>,
) -> (BTreeMap<String, ModelPrice>, Vec<String>) {
    let mut refused = Vec::new();
    let kept = models
        .into_iter()
        .filter(|(name, price)| {
            let in_range = price.context_window <= MAX_WINDOW
                && rates_in_range(&price.rates())
                && price.tier.as_ref().is_none_or(|t| rates_in_range(&t.rates));
            if !in_range {
                refused.push(name.clone());
            }
            in_range
        })
        .collect();
    (kept, refused)
}

fn rates_in_range(rates: &Rates) -> bool {
    [
        rates.input,
        rates.output,
        rates.cache_read,
        rates.cache_write_5m,
        rates.cache_write_1h,
    ]
    .iter()
    .all(|rate| (0.0..=MAX_RATE).contains(rate))
}

/// Which of a tier's [`Rates`] one litellm field fills.
type RateField = fn(&mut Rates) -> &mut f64;

/// litellm's per-token field for each rate, as it is spelled before a tier's
/// `_above_<N>k_tokens` suffix. Batch, priority, fast-mode and regional
/// fields carry further suffixes or other names, so they match none of these
/// and stay unread.
const TIER_FIELDS: [(&str, RateField); 5] = [
    ("input_cost_per_token", |r| &mut r.input),
    ("output_cost_per_token", |r| &mut r.output),
    ("cache_read_input_token_cost", |r| &mut r.cache_read),
    ("cache_creation_input_token_cost", |r| &mut r.cache_write_5m),
    ("cache_creation_input_token_cost_above_1hr", |r| {
        &mut r.cache_write_1h
    }),
];

/// The row's lowest-threshold tier, read from its `*_above_<N>k_tokens`
/// fields and converted to USD per million, or `None` when it has no tier.
///
/// A row with more than one threshold keeps its lowest: spoolway prices one
/// tier per model, and the lowest is the one a growing prompt reaches first.
/// The one-hour field's own `_above_1hr` never reads as a threshold, because
/// [`PriceTier::threshold_in`] takes digits only.
fn lowest_tier(row: &serde_json::Map<String, serde_json::Value>) -> Option<PriceTier> {
    let mut tiers: BTreeMap<u64, Rates> = BTreeMap::new();
    for (key, value) in row {
        let Some(rate) = finite_number(value) else {
            continue;
        };
        for (base, field) in TIER_FIELDS {
            let Some(above_k) = key
                .strip_prefix(base)
                .and_then(|rest| rest.strip_prefix('_'))
                .and_then(PriceTier::threshold_in)
            else {
                continue;
            };
            *field(tiers.entry(above_k).or_default()) = per_million(rate);
        }
    }
    let (above_k, rates) = tiers.into_iter().next()?;
    Some(PriceTier { above_k, rates })
}

/// Fetch and replace the machine-wide or vendored price table.
///
/// Every fallible operation through checking the rows happens before the
/// destination is opened. In particular, a missing curl, an HTTP failure,
/// invalid JSON, or a response that keeps fewer than half the rows of the
/// table it replaces cannot truncate the last usable table.
pub fn refresh(repo: &Repo, args: &ModelsRefreshArgs) -> Result<()> {
    let target = refresh_target(repo, args.vendor)?;
    let override_url = std::env::var(SOURCE_URL_ENV).ok();
    let source_url = override_url.as_deref().unwrap_or(SOURCE_URL);
    // Only the built-in URL is held to HTTPS and a size cap. The override is
    // the offline suite's seam to a `file://` fixture, and whoever can set it
    // can already run code.
    let response = fetch(source_url, override_url.is_none(), args.vendor)?;
    if !args.vendor {
        println!("  fetched  {}", display_url(source_url));
    }

    let raw: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&response)
        .with_context(|| format!("parsing litellm's price response from {source_url}"))?;
    let raw_count = raw.len();
    let (models, refused) = refuse_out_of_range(distill(&raw));
    // The machine-wide layer may not exist yet. In that case the active table
    // it is replacing is the built-in one, so reporting every current model as
    // newly added would hide the small upstream delta a refresh is for.
    let old = existing_models(&target).unwrap_or_else(|| builtin().clone());
    // A truncated or swapped file keeps few rows. Half is far below any real
    // upstream churn, so only a broken response trips it.
    if models.len() * 2 < old.len() {
        bail!(
            "refusing to write: {source_url} kept {} priced rows, fewer than half of the {} in \
             the table it would replace\n{} is unchanged\n\
             check the source (or SPOOLWAY_MODEL_PRICES_URL when it is set); a model can be priced in the \
             meantime with `spoolway config set models.'<model-glob>'.input <usd per 1M>`",
            models.len(),
            old.len(),
            report_path(repo, &target, args.vendor)
        );
    }
    let changes = Changes::between(&old, &models);
    let file = BuiltinFile {
        source: SOURCE_PAGE.to_string(),
        license: SOURCE_LICENSE.to_string(),
        generated: crate::clock::utc_today(),
        models,
    };
    let mut contents = serde_json::to_vec_pretty(&file).context("encoding the distilled table")?;
    contents.push(b'\n');
    crate::task::write_atomic(&target, contents)
        .with_context(|| format!("writing {}", target.display()))?;

    for line in success_lines(
        repo,
        &target,
        args.vendor,
        &file.models,
        raw_count - file.models.len() - refused.len(),
        &refused,
        &changes,
    ) {
        println!("{line}");
    }
    Ok(())
}

fn refresh_target(repo: &Repo, vendor: bool) -> Result<PathBuf> {
    if !vendor {
        return Ok(crate::mux::home().join(".spoolway/model-prices.json"));
    }
    let path = repo.checkout.join("assets/model-prices.json");
    if !path.is_file() {
        bail!(vendor_missing_message());
    }
    Ok(path)
}

/// The arguments curl runs with. `builtin` is true for the compiled-in URL,
/// which alone is limited to HTTPS (a redirect included) and [`MAX_FILESIZE`].
fn curl_args(source_url: &str, builtin: bool) -> Vec<&str> {
    let mut args = vec!["-fsSL", "--max-time", "30"];
    if builtin {
        args.extend(["--proto", "=https", "--max-filesize", MAX_FILESIZE]);
    }
    args.push(source_url);
    args
}

fn fetch(source_url: &str, builtin: bool, vendor: bool) -> Result<Vec<u8>> {
    let output = match Command::new("curl")
        .args(curl_args(source_url, builtin))
        .output()
    {
        Ok(output) => output,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            bail!(curl_missing_message(vendor))
        }
        Err(err) => return Err(err).context("running curl to fetch litellm's prices"),
    };
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = detail.trim();
        if detail.is_empty() {
            bail!("curl failed fetching {source_url} ({})", output.status);
        }
        bail!("curl failed fetching {source_url}: {detail}");
    }
    Ok(output.stdout)
}

fn curl_missing_message(vendor: bool) -> String {
    let unchanged = if vendor {
        "assets/model-prices.json"
    } else {
        "~/.spoolway/model-prices.json"
    };
    format!("curl is not on PATH; spoolway fetches prices by running it\n{unchanged} is unchanged")
}

fn vendor_missing_message() -> &'static str {
    "--vendor writes assets/model-prices.json, and this project has no such file\nnothing written"
}

fn display_url(url: &str) -> &str {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
}

fn existing_models(path: &Path) -> Option<BTreeMap<String, ModelPrice>> {
    // A malformed optional table is already ignored by resolution. Return no
    // comparison table here too: the caller then compares with the built-in
    // fallback while still letting refresh repair the bad file in one step.
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BuiltinFile>(&bytes).ok())
        .map(|file| file.models)
}

fn report_path(repo: &Repo, target: &Path, vendor: bool) -> String {
    if vendor {
        return target
            .strip_prefix(&repo.checkout)
            .unwrap_or(target)
            .display()
            .to_string();
    }
    let home = crate::mux::home();
    target
        .strip_prefix(&home)
        .map(|path| format!("~/{}", path.display()))
        .unwrap_or_else(|_| target.display().to_string())
}

fn success_lines(
    repo: &Repo,
    target: &Path,
    vendor: bool,
    models: &BTreeMap<String, ModelPrice>,
    dropped_rows: usize,
    refused: &[String],
    changes: &Changes,
) -> Vec<String> {
    let wrote = format!("  wrote    {}", report_path(repo, target, vendor));
    if vendor {
        // Vendoring is deliberately quiet enough to paste into release work:
        // the one path changed is the whole report, plus the refused rows when
        // there are any, because a release should not drop a model unseen.
        let mut lines = vec![wrote];
        if !refused.is_empty() {
            lines.push(refused_line(refused));
        }
        return lines;
    }
    let mut lines = vec![
        wrote,
        format!(
            "  models   {} priced chat rows kept, {dropped_rows} other rows dropped",
            models.len()
        ),
        format!(
            "  changed  {} added, {} repriced, {} unchanged, {} dropped",
            changes.added, changes.repriced, changes.unchanged, changes.dropped
        ),
        format!(
            "  tiered   {} rows carry a higher tier",
            models.values().filter(|price| price.tier.is_some()).count()
        ),
    ];
    if !refused.is_empty() {
        lines.push(refused_line(refused));
    }
    lines
}

fn refused_line(refused: &[String]) -> String {
    format!(
        "  refused  {} rows out of range: {}",
        refused.len(),
        refused.join(", ")
    )
}

#[derive(Default)]
struct Changes {
    added: usize,
    repriced: usize,
    unchanged: usize,
    dropped: usize,
}

impl Changes {
    fn between(old: &BTreeMap<String, ModelPrice>, new: &BTreeMap<String, ModelPrice>) -> Self {
        let mut changes = Self::default();
        for (name, price) in new {
            match old.get(name) {
                None => changes.added += 1,
                Some(old_price) if old_price == price => changes.unchanged += 1,
                Some(_) => changes.repriced += 1,
            }
        }
        changes.dropped = old.keys().filter(|name| !new.contains_key(*name)).count();
        changes
    }
}

fn finite_number(value: &serde_json::Value) -> Option<f64> {
    value.as_f64().filter(|number| number.is_finite())
}

fn window(value: Option<&serde_json::Value>) -> Option<usize> {
    usize::try_from(value?.as_u64()?).ok()
}

fn optional_rate(value: Option<&serde_json::Value>) -> f64 {
    value
        .and_then(finite_number)
        .map(per_million)
        .unwrap_or(0.0)
}

/// Per-million prices are persisted and compared, so round away the binary
/// float noise introduced by scaling a per-token decimal.
fn per_million(per_token: f64) -> f64 {
    (per_token * 1_000_000.0 * 1_000_000.0).round() / 1_000_000.0
}

/// Parsed once. `assets/model-prices.json` is vendored, not user input, so a
/// parse failure here is a build-time mistake, not a runtime one — panicking
/// says so plainly instead of silently pricing nothing.
fn builtin_file() -> &'static BuiltinFile {
    static TABLE: OnceLock<BuiltinFile> = OnceLock::new();
    TABLE.get_or_init(|| {
        serde_json::from_str(BUILTIN_JSON)
            .expect("assets/model-prices.json is vendored and must parse")
    })
}

fn builtin() -> &'static BTreeMap<String, ModelPrice> {
    &builtin_file().models
}

struct RefreshedCache {
    /// What the file looked like when `file` was parsed from it; see
    /// [`file_stamp`].
    stamp: FileStamp,
    /// Whether that stamp was old enough to vouch for the bytes. A stamp
    /// taken while the file was younger cannot: a rewrite of the same length
    /// inside one modified-time tick would leave it looking identical, even
    /// once the file has since aged.
    settled: bool,
    contents: Vec<u8>,
    file: Arc<BuiltinFile>,
}

/// What a stat says about the machine-wide table: the identity the screen's
/// other caches use, plus the permission bits. Read permission can be taken
/// away without moving the modified time or the length, so identity alone
/// would go on serving a table the person can no longer read.
#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    identity: crate::watch::Identity,
    mode: u32,
}

/// The stamp of `path`, and whether it is settled as of `now`: old enough to
/// vouch for the bytes behind it. A file written within
/// [`crate::watch::SETTLE`] may be written again inside the same modified-time
/// tick with the same length. A modified time ahead of `now` is not settled
/// either, since the file can be rewritten at that same time later.
fn file_stamp(path: &Path, now: SystemTime) -> Option<(FileStamp, bool)> {
    let meta = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let mode = std::os::unix::fs::PermissionsExt::mode(&meta.permissions());
    #[cfg(not(unix))]
    let mode = 0;
    let identity = crate::watch::Identity::from_metadata(&meta);
    let settled = identity.settled_at(now);
    Some((FileStamp { identity, mode }, settled))
}

/// The optional machine-wide table, parsed once per change of the file.
///
/// A stat that matches the one taken when the table was parsed, if that one
/// was taken on a file old enough to trust, answers from the cache without
/// reading the file:
/// every lane of every pass asks, and the file is hundreds of kilobytes.
/// Anything else reads first. That order is deliberate: permissions can make
/// an otherwise unchanged file unreadable, and serving its cached row then
/// would defeat the silent built-in fallback promised for that failure, which
/// is why the mode is part of the stamp. Comparing bytes still avoids
/// reparsing a table that was rewritten with the same contents.
fn refreshed_file() -> Option<Arc<BuiltinFile>> {
    refreshed_file_at(SystemTime::now())
}

/// [`refreshed_file`] judging how settled the file is against `now`, so a
/// test can place the clock either side of the file's modified time.
fn refreshed_file_at(now: SystemTime) -> Option<Arc<BuiltinFile>> {
    let path = crate::mux::home().join(".spoolway/model-prices.json");
    let (stamp, settled) = file_stamp(&path, now)?;

    // One slot per path, so a caller that points `HOME` elsewhere (every test
    // does) never evicts the table another is holding.
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, RefreshedCache>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let cached = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(held) = cached.get(&path)
        && held.settled
        && held.stamp == stamp
    {
        return Some(Arc::clone(&held.file));
    }
    drop(cached);

    let contents = fs::read(&path).ok()?;
    let mut cached = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(held) = cached
        .get_mut(&path)
        .filter(|held| held.contents == contents)
    {
        // Same bytes under a new stat (a `touch`, a permission change back):
        // keep the parse, and remember the stat so the next call skips the read.
        held.stamp = stamp;
        held.settled = settled;
        return Some(Arc::clone(&held.file));
    }
    drop(cached);

    let file = Arc::new(serde_json::from_slice::<BuiltinFile>(&contents).ok()?);
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(
            path,
            RefreshedCache {
                stamp,
                settled,
                contents,
                file: Arc::clone(&file),
            },
        );
    Some(file)
}

fn refreshed_price(model: &str) -> Option<ModelPrice> {
    refreshed_file()?.models.get(model).copied()
}

/// The generated date and whole-day age of the table resolution currently
/// prefers. A refreshed file wins only when the complete file parses; an
/// unusable optional file therefore cannot make the footer and model rows
/// describe different layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PriceTableAge {
    pub generated: Date,
    pub days: u64,
}

pub(crate) fn price_table_age() -> PriceTableAge {
    price_table_age_at(crate::clock::utc_today())
}

fn price_table_age_at(today: Date) -> PriceTableAge {
    let generated = refreshed_file()
        .map(|file| file.generated)
        .unwrap_or_else(|| builtin_file().generated);
    // A future date can only come from a hand-written refreshed file or a
    // clock correction. It is not an old table, so report zero rather than a
    // negative age that would read as stale arithmetic.
    let days = today
        .since(generated)
        .map_or(0, |span| span.get_days().max(0)) as u64;
    PriceTableAge { generated, days }
}

/// Where a resolved answer came from — what `spoolway models` prints in its
/// `SOURCE` column, and what `spoolway eval` and `spoolway doctor` tell apart
/// a project's own word on a model from litellm's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// Matched a glob in this project's own `[models]` table.
    Config,
    /// Not configured, but the refreshed table knows this exact name.
    Refreshed,
    /// Not configured, but the vendored table knows this exact name.
    Builtin,
    /// No config, refreshed, or built-in row. Unpriced — not free, not zero.
    Unknown,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Config => "config",
            Source::Refreshed => "refreshed",
            Source::Builtin => "built-in",
            Source::Unknown => "unknown",
        }
    }
}

/// What `model` resolved to, and where that answer came from.
pub struct Resolved {
    pub price: Option<ModelPrice>,
    pub source: Source,
    /// The `prompt_cache_ttl` that applies to the model, read through
    /// [`ModelPrice::cache_ttl_limit`]. Carried apart from `price` because a
    /// row that sets only a lifetime has no price to give a model no table
    /// knows, yet its lifetime still applies to that model.
    pub lifetime: Option<std::time::Duration>,
}

/// Resolve `model`: this project's own `[models]` table first — see
/// [`matching_rows`] for the full-name-then-suffix order that table is tried
/// in — then the refreshed and vendored tables by exact name, then nothing.
///
/// Matching rows do not replace one another: each value comes from the most
/// literal row that sets it, so a `claude-*` row that sets only a lifetime
/// leaves a `*haiku*` row's `slots` and `compact_ctx` in force.
///
/// Nor do they replace the refreshed or vendored entry for the same name,
/// they sit on top of it: every field the rows leave unset reads from that
/// entry. Without this, a row written only to set `slots` or
/// `prompt_cache_ttl` zeroed the model's window and prices, so its cost read
/// as $0 and `unattended.max_cost_usd` never stopped a run. A model with no
/// entry in either table has nothing to fall back to, so its unset fields
/// stay zero. A row that sets only `prompt_cache_ttl` prices nothing: over a
/// model a table knows it keeps that table as the source, and over a model no
/// table knows it leaves the model unpriced, with just the lifetime in
/// [`Resolved::lifetime`]. One field is an exception to "every unset field":
/// `cache_write_1h`. See [`overlay`] for when it is carried over. A row's
/// higher price tier is merged with the table's rate by rate.
///
/// Exact names in the price files because they hold real model names, not
/// patterns someone wrote to match a family; a project that wants a glob to
/// win writes one in `[models]`, which is checked first for exactly that
/// reason.
pub fn resolve(config_models: &BTreeMap<String, ModelPrice>, model: &str) -> Resolved {
    let resolved = |price: Option<ModelPrice>, source| Resolved {
        lifetime: price.and_then(|price| price.prompt_cache_ttl),
        price,
        source,
    };
    if let Some(row) = merged_row(config_models, model) {
        let refreshed = refreshed_price(model);
        let base = refreshed.or_else(|| builtin().get(model).copied());
        if sets_only_a_lifetime(&row) {
            // A row a person filled in with just a lifetime. It prices nothing, so
            // it must not turn a model the tables know into a "config" price
            // or a model they do not know into a free one: the first keeps
            // the table it came from as its source, and the second stays
            // unknown, with only the lifetime the row chose.
            return match base {
                Some(base) => resolved(
                    Some(overlay(row, base)),
                    if refreshed.is_some() {
                        Source::Refreshed
                    } else {
                        Source::Builtin
                    },
                ),
                None => Resolved {
                    price: None,
                    source: Source::Unknown,
                    lifetime: row.prompt_cache_ttl,
                },
            };
        }
        return resolved(
            Some(base.map_or(row, |base| overlay(row, base))),
            Source::Config,
        );
    }
    if let Some(entry) = refreshed_price(model) {
        return resolved(Some(entry), Source::Refreshed);
    }
    if let Some(entry) = builtin().get(model) {
        return resolved(Some(*entry), Source::Builtin);
    }
    resolved(None, Source::Unknown)
}

/// The rows [`matching_rows`] finds for `model`, laid over one another: each
/// value comes from the most literal row that sets it. `None` when no row
/// matches.
///
/// The same fill [`overlay`] does against a price table, so a row's tier is
/// merged rate by rate here too.
fn merged_row(config_models: &BTreeMap<String, ModelPrice>, model: &str) -> Option<ModelPrice> {
    let rows = matching_rows(config_models, model);
    let (first, rest) = rows.split_first()?;
    Some(rest.iter().fold(config_models[*first], |merged, key| {
        overlay(merged, config_models[*key])
    }))
}

/// Whether `row` sets nothing but `prompt_cache_ttl`, blank or valued. Also
/// what `doctor` asks to leave such a row out of its unrouted-row notes.
pub(crate) fn sets_only_a_lifetime(row: &ModelPrice) -> bool {
    (row.prompt_cache_ttl.is_some() || row.prompt_cache_ttl_blank)
        && ModelPrice {
            prompt_cache_ttl: None,
            prompt_cache_ttl_blank: false,
            ..*row
        } == ModelPrice::default()
}

/// `row` with each field it leaves unset taken from `base`.
///
/// Unset is the field's zero (or `None` for `prompt_cache_ttl`, where an
/// explicit `"0"` is a statement and is kept). A row that sets a five-minute
/// cache-write rate keeps its own hourly rate even at zero: zero there means
/// "price an hour cache like the five-minute one" (see `Rates::apply`), and
/// filling it from the table would charge a config that predates the split
/// at a rate it never wrote. The table's tier comes along: a row that sets
/// only a base price still pays the table's rate for a large request, since
/// dropping the tier banked a 150,000-token turn at the base rates. A row
/// that writes the same `above_<N>k_tokens` table as the base sets only the
/// rates it names, and the rest stay the base's. A tier at another threshold
/// is a different tier, and replaces the base's whole.
///
/// Also lays one `[models]` row over a less literal one, which is why
/// `slots` and `compact_ctx` are filled too: no price table sets either.
fn overlay(row: ModelPrice, base: ModelPrice) -> ModelPrice {
    let or = |set: f64, fallback: f64| if set == 0.0 { fallback } else { set };
    ModelPrice {
        context_window: if row.context_window == 0 {
            base.context_window
        } else {
            row.context_window
        },
        input: or(row.input, base.input),
        output: or(row.output, base.output),
        cache_read: or(row.cache_read, base.cache_read),
        cache_write_5m: or(row.cache_write_5m, base.cache_write_5m),
        cache_write_1h: if row.cache_write_5m != 0.0 {
            row.cache_write_1h
        } else {
            or(row.cache_write_1h, base.cache_write_1h)
        },
        prompt_cache_ttl: row.prompt_cache_ttl.or(base.prompt_cache_ttl),
        slots: if row.slots == 0 {
            base.slots
        } else {
            row.slots
        },
        compact_ctx: if row.compact_ctx == 0 {
            base.compact_ctx
        } else {
            row.compact_ctx
        },
        local: row.local || base.local,
        tier: match (row.tier, base.tier) {
            (Some(own), Some(table)) if own.above_k == table.above_k => Some(PriceTier {
                above_k: own.above_k,
                rates: Rates {
                    input: or(own.rates.input, table.rates.input),
                    output: or(own.rates.output, table.rates.output),
                    cache_read: or(own.rates.cache_read, table.rates.cache_read),
                    cache_write_5m: or(own.rates.cache_write_5m, table.rates.cache_write_5m),
                    // Same exception as the base rates above.
                    cache_write_1h: if own.rates.cache_write_5m != 0.0 {
                        own.rates.cache_write_1h
                    } else {
                        or(own.rates.cache_write_1h, table.rates.cache_write_1h)
                    },
                },
            }),
            (own, table) => own.or(table),
        },
        ..row
    }
}

/// Every `[models]` row that answers `model`, most literal first — the full
/// name checked against the *whole* table before anything falls back to a
/// suffix, so a hosted model whose full name (`vendor/name`) matches nothing
/// never lands on a same-suffixed local row by way of the fallback below; only
/// once the full-name pass has failed everywhere does the part after the last
/// `/` get tried the same way. That second pass is what lets a row be spelled
/// the way a person names the model — `[models."Ornith-1.5-35B-A3B"]` — and
/// still answer both a step's `ornith/Ornith-1.5-35B-A3B` and pi's own bare
/// `Ornith-1.5-35B-A3B`, with no leading `*` required for either.
///
/// All of the rows of the pass that matched, rather than one, because they
/// add up: [`resolve`] takes each value from the first row here that sets
/// it. The two passes do not add up with each other. Once a row matches the
/// full name, a row that matches only the bare name is not consulted, since
/// a hosted `vendor/name` must never pick up a local row's `slots` for having
/// the same suffix. To give a `vendor/*` model a value from a bare-name row,
/// write the value on a row the full name matches.
pub(crate) fn matching_rows<'a>(
    config_models: &'a BTreeMap<String, ModelPrice>,
    model: &str,
) -> Vec<&'a str> {
    let full = crate::usage::matching_keys(config_models, model);
    if !full.is_empty() {
        return full;
    }
    match model.rsplit('/').next().filter(|suffix| *suffix != model) {
        Some(suffix) => crate::usage::matching_keys(config_models, suffix),
        None => Vec::new(),
    }
}

/// The most literal of [`matching_rows`]: the row a person edits, which
/// `doctor` names when a model has no `prompt_cache_ttl`. Pools are named by
/// [`row_setting`] over `slots` instead, since a more literal row may set
/// other values and not the cap.
pub(crate) fn resolved_row<'a>(
    config_models: &'a BTreeMap<String, ModelPrice>,
    model: &str,
) -> Option<&'a str> {
    matching_rows(config_models, model).first().copied()
}

/// The most literal row of [`matching_rows`] for which `sets` holds: the row a
/// merged value actually came from, and so the one a person edits to change it.
pub(crate) fn row_setting<'a>(
    config_models: &'a BTreeMap<String, ModelPrice>,
    model: &str,
    sets: impl Fn(&ModelPrice) -> bool,
) -> Option<&'a str> {
    matching_rows(config_models, model)
        .into_iter()
        .find(|key| sets(&config_models[*key]))
}

/// Why a step's model cannot be handed a compaction threshold, if it cannot.
///
/// Three configs are refused, each because the lane would otherwise run
/// without the behaviour the model's `compact_ctx` promises:
///
/// - the profile's `session_blocked_ctx` is nonzero and at or below
///   `compact_ctx`, so the lane is blocked before it ever compacts;
/// - the profile's kind has no per-run compaction setting (pi), so the
///   percentage would be silently dropped;
/// - the kind takes a token count (codex) and the model resolves no
///   `context_window`, so the percentage cannot become tokens.
///
/// Block lives on the profile and compaction on the model, so only a pipeline
/// step pairs them; `confkv::set` cannot check the order. Doctor and the
/// dispatcher both call this so they print the same words. The answer starts
/// after the "pipeline `p` step `s`" prefix, which each caller adds. A model
/// with no `compact_ctx` is never refused. A profile with
/// `session_blocked_ctx = 0` skips only the order check: a pi step or a codex
/// model with no window is still refused.
pub fn compaction_problem(
    config_models: &BTreeMap<String, ModelPrice>,
    agent: &str,
    profile: &crate::config::AgentProfile,
    model: &str,
) -> Option<String> {
    let price = resolve(config_models, model).price?;
    // A value over 100 is `confkv::value_problems`' to report, as a wrong
    // hand-written value, and the dispatcher refuses the step on those words.
    // Saying it a second time here, as an order problem, would fail the same
    // line twice.
    if price.compact_ctx == 0 || price.compact_ctx > 100 {
        return None;
    }
    let compact = price.compact_ctx;
    // Named by the glob the project wrote when there is one, since that is the
    // key a person edits; a built-in row they cannot edit falls back to the
    // model's own name, which `config set models.<name>.…` creates a row for.
    let key = row_setting(config_models, model, |row| row.compact_ctx != 0).unwrap_or(model);
    let adapter = crate::agent::adapter(&profile.kind)?;
    let Some(row) = adapter.compaction.as_ref() else {
        return Some(format!(
            "models.\"{key}\".compact_ctx = {compact}, but agents.{agent} runs kind `{}`, which \
             takes no per-run compaction setting, so the threshold would be ignored. Remove \
             models.\"{key}\".compact_ctx, or run this step on a claude or codex agent.",
            profile.kind
        ));
    };
    if matches!(row, crate::agent::Compaction::TokensArgs(_)) && price.context_window == 0 {
        return Some(format!(
            "models.\"{key}\".compact_ctx = {compact}, but `{model}` resolves to no \
             context_window, and kind `{}` takes a token count, not a percentage. Set \
             models.\"{key}\".context_window, or remove models.\"{key}\".compact_ctx.",
            profile.kind
        ));
    }
    let block = profile.session_blocked_ctx;
    if block != 0 && u32::from(block) <= compact {
        return Some(format!(
            "agents.{agent}.session_blocked_ctx = {block} is at or below \
             models.\"{key}\".compact_ctx = {compact}, so the lane is blocked before it ever \
             compacts. Lower models.\"{key}\".compact_ctx below {block}, or raise \
             agents.{agent}.session_blocked_ctx above {compact}. Setting session_blocked_ctx = 0 \
             also clears it, but leaves no brake if compaction fails."
        ));
    }
    None
}

/// Every model an agent step of this project's pipelines names, and which
/// step ids name it. A model absent here is a model no lane will ever run —
/// [`resolve`] is only worth asking about one that is.
pub fn named(pipelines: &Pipelines) -> BTreeMap<&str, Vec<&str>> {
    let mut map: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for pipeline in pipelines.pipelines.values() {
        for step in &pipeline.steps {
            if step.kind() != StepKind::Agent {
                continue;
            }
            let Some(model) = step.model.as_deref().filter(|m| !m.trim().is_empty()) else {
                continue;
            };
            let steps = map.entry(model).or_default();
            if !steps.contains(&step.id.as_str()) {
                steps.push(&step.id);
            }
        }
    }
    map
}

/// Every `[models]` row that no agent step in `pipelines` reaches, in the
/// table's own order — a row a rename left behind, the way commit `49a4221`
/// left `[models."*Qwen3.6-35B-A3B"]` pointing at nothing, and that
/// [`named`] alone would never surface since it only walks pipelines
/// outward, never `config_models` back.
pub fn unrouted<'a>(
    pipelines: &Pipelines,
    config_models: &'a BTreeMap<String, ModelPrice>,
) -> Vec<&'a str> {
    let named = named(pipelines);
    config_models
        .keys()
        .filter(|key| {
            !named
                .keys()
                .any(|model| matching_rows(config_models, model).contains(&key.as_str()))
        })
        .map(|key| key.as_str())
        .collect()
}

#[derive(Serialize)]
struct Row<'a> {
    model: &'a str,
    window: Option<usize>,
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
    cache_write_5m: Option<f64>,
    cache_write_1h: Option<f64>,
    slots: Option<u32>,
    source: &'static str,
    steps: &'a [&'a str],
    /// Left out for an untiered model, so its JSON reads as it always has.
    #[serde(skip_serializing_if = "Option::is_none")]
    tier: Option<TierRow>,
    /// Which `[models]` rows the values came from, when more than one matches.
    /// Left out otherwise, so the JSON of a model with one row reads as ever.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rows: Vec<RowSource>,
}

/// One `[models]` row that answers a model, and the values it supplies: those
/// it sets that no more literal row does.
#[derive(Serialize)]
struct RowSource {
    row: String,
    sets: Vec<&'static str>,
}

/// A tiered model's higher rates, drawn on an indented row under it.
#[derive(Serialize)]
struct TierRow {
    above_tokens: u64,
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write_5m: f64,
    cache_write_1h: f64,
}

impl TierRow {
    fn label(&self) -> String {
        format!("  above {}k tokens", self.above_tokens / 1000)
    }
}

/// The rows [`matching_rows`] finds for `model`, each with the values it
/// supplies, least literal first: the order the rows lay over one another.
///
/// The prices and the tier are not listed. The table above the `rows:` line
/// already shows them, so naming a row for them only adds a row that, beside
/// the others, explains nothing the table does not. A row supplying nothing
/// else, or nothing because more literal rows set all it does, is left out.
/// Empty unless two or more rows remain, since a single row supplying
/// everything says nothing the table does not.
fn row_sources(config_models: &BTreeMap<String, ModelPrice>, model: &str) -> Vec<RowSource> {
    let keys = matching_rows(config_models, model);
    let mut taken: Vec<&'static str> = Vec::new();
    let mut sources = Vec::new();
    for key in keys {
        let row = config_models[key];
        let fields: [(&'static str, bool); 5] = [
            ("window", row.context_window != 0),
            ("slots", row.slots != 0),
            ("compact_ctx", row.compact_ctx != 0),
            ("prompt_cache_ttl", row.prompt_cache_ttl.is_some()),
            ("local", row.local),
        ];
        let sets: Vec<&'static str> = fields
            .iter()
            .filter(|(name, set)| *set && !taken.contains(name))
            .map(|(name, _)| *name)
            .collect();
        taken.extend(&sets);
        if !sets.is_empty() {
            sources.push(RowSource {
                row: key.to_string(),
                sets,
            });
        }
    }
    if sources.len() < 2 {
        return Vec::new();
    }
    sources.reverse();
    sources
}

/// `spoolway models`: every model this project's pipelines name, with what it
/// costs, how big its window is, and where that answer came from.
pub fn run(repo: &Repo, pipelines: &Pipelines, json: bool) -> Result<()> {
    let named = named(pipelines);

    let rows: Vec<Row> = named
        .iter()
        .map(|(model, steps)| {
            let resolved = resolve(&repo.config.models, model);
            Row {
                model,
                window: resolved.price.map(|p| p.context_window),
                input: resolved.price.map(|p| p.input),
                output: resolved.price.map(|p| p.output),
                cache_read: resolved.price.map(|p| p.cache_read),
                cache_write_5m: resolved.price.map(|p| p.cache_write_5m),
                cache_write_1h: resolved.price.map(|p| p.cache_write_1h),
                slots: resolved
                    .price
                    .and_then(|p| (p.slots > 0).then_some(p.slots)),
                source: resolved.source.label(),
                steps,
                rows: row_sources(&repo.config.models, model),
                tier: resolved.price.and_then(|p| p.tier).map(|tier| TierRow {
                    above_tokens: tier.above_k * 1000,
                    input: tier.rates.input,
                    output: tier.rates.output,
                    cache_read: tier.rates.cache_read,
                    cache_write_5m: tier.rates.cache_write_5m,
                    cache_write_1h: tier.rates.cache_write_1h,
                }),
            }
        })
        .collect();

    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }

    if rows.is_empty() {
        println!("No agent step in this project's pipelines names a model.");
        println!("\n{}", price_table_footer(price_table_age()));
        return Ok(());
    }

    // A tier's label spans the model and window columns, which stay blank
    // under it, so a table of short model names widens to fit the label.
    const WINDOW_SPAN: usize = 2 + 9;
    let width = rows
        .iter()
        .map(|r| r.model.len())
        .chain(
            rows.iter()
                .filter_map(|r| r.tier.as_ref())
                .map(|tier| tier.label().len().saturating_sub(WINDOW_SPAN)),
        )
        .max()
        .unwrap_or(5)
        .max("MODEL".len());

    println!(
        "{:<width$}  {:>9}  {:>8}  {:>8}  {:>8}  {:>9}  {:>9}  {:>5}  {:<9}  STEPS",
        "MODEL", "WINDOW", "IN", "OUT", "CACHE R", "CACHE W5M", "CACHE W1H", "SLOTS", "SOURCE"
    );
    for row in &rows {
        println!(
            "{:<width$}  {:>9}  {:>8}  {:>8}  {:>8}  {:>9}  {:>9}  {:>5}  {:<9}  {}",
            row.model,
            row.window
                .map(|w| crate::fmt::tokens_human(w as u64))
                .unwrap_or_else(|| "—".into()),
            crate::fmt::money(row.input),
            crate::fmt::money(row.output),
            crate::fmt::money(row.cache_read),
            crate::fmt::money(row.cache_write_5m),
            crate::fmt::money(row.cache_write_1h),
            row.slots
                .map(|s| s.to_string())
                .unwrap_or_else(|| "—".into()),
            row.source,
            row.steps.join(", "),
        );
        if let Some(tier) = &row.tier {
            println!(
                "{:<span$}  {:>8}  {:>8}  {:>8}  {:>9}  {:>9}",
                tier.label(),
                crate::fmt::money(Some(tier.input)),
                crate::fmt::money(Some(tier.output)),
                crate::fmt::money(Some(tier.cache_read)),
                crate::fmt::money(Some(tier.cache_write_5m)),
                crate::fmt::money(Some(tier.cache_write_1h)),
                span = width + WINDOW_SPAN,
            );
        }
        if !row.rows.is_empty() {
            let rows: Vec<String> = row
                .rows
                .iter()
                .map(|source| format!("{} ({})", source.row, source.sets.join(", ")))
                .collect();
            println!("  rows: {}", rows.join(" · "));
        }
    }

    let unknown: Vec<&str> = rows
        .iter()
        .filter(|r| r.source == Source::Unknown.label())
        .map(|r| r.model)
        .collect();
    if !unknown.is_empty() {
        println!(
            "\nUnpriced and unsized — not in litellm's table, and nothing in [models] prices it: {}",
            unknown.join(", ")
        );
        println!("Add one with `spoolway config set models.'<model-glob>'.input <usd per 1M>`.");
    }

    println!("\n{}", price_table_footer(price_table_age()));

    Ok(())
}

fn price_table_footer(age: PriceTableAge) -> String {
    format!(
        "Prices generated {}, {} days ago. Refresh with `spoolway models refresh`.",
        age.generated, age.days
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_home(name: &str) -> crate::scratch::ScratchRoot {
        let home = crate::scratch::root(name);
        fs::create_dir_all(home.join(".spoolway")).unwrap();
        home
    }

    fn write_refreshed(home: &std::path::Path, models: serde_json::Value) {
        write_refreshed_generated(home, "2026-09-09", models);
    }

    fn write_refreshed_generated(
        home: &std::path::Path,
        generated: &str,
        models: serde_json::Value,
    ) {
        let table = serde_json::json!({
            "source": "fixture",
            "license": "MIT",
            "generated": generated,
            "models": models,
        });
        fs::write(
            home.join(".spoolway/model-prices.json"),
            serde_json::to_vec(&table).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn litellm_rows_are_filtered_scaled_and_rounded() {
        let raw: BTreeMap<String, serde_json::Value> = serde_json::from_value(serde_json::json!({
            "kept": {
                "mode": "chat",
                "max_input_tokens": 123456,
                "max_tokens": 9,
                "input_cost_per_token": 0.000004999999999999,
                "output_cost_per_token": 0.000025,
                "cache_read_input_token_cost": 0.000000499999999999,
                "cache_creation_input_token_cost": 0.00000625,
                "cache_creation_input_token_cost_above_1hr": 0.00001
            },
            "fallback-window": {
                "mode": "chat",
                "max_input_tokens": "not a number",
                "max_tokens": 8192,
                "input_cost_per_token": 0.000001,
                "output_cost_per_token": 0.000002
            },
            "no-window": {
                "mode": "chat",
                "input_cost_per_token": 0.000001,
                "output_cost_per_token": 0.000002
            },
            "embedding": {
                "mode": "embedding",
                "input_cost_per_token": 0.000001,
                "output_cost_per_token": 0.000002
            },
            "missing-output": {
                "mode": "chat",
                "input_cost_per_token": 0.000001
            },
            "wrong-input-type": {
                "mode": "chat",
                "input_cost_per_token": "0.000001",
                "output_cost_per_token": 0.000002
            }
        }))
        .unwrap();

        let table = distill(&raw);
        assert_eq!(table.len(), 3);
        assert_eq!(
            table["kept"],
            ModelPrice {
                context_window: 123456,
                input: 5.0,
                output: 25.0,
                cache_read: 0.5,
                cache_write_5m: 6.25,
                cache_write_1h: 10.0,
                ..Default::default()
            }
        );
        assert_eq!(table["fallback-window"].context_window, 8192);
        assert_eq!(table["fallback-window"].cache_read, 0.0);
        assert_eq!(table["no-window"].context_window, 0);
    }

    #[test]
    fn refresh_changes_compare_names_and_complete_prices() {
        let old = BTreeMap::from([
            (
                "same".to_string(),
                ModelPrice {
                    input: 1.0,
                    ..Default::default()
                },
            ),
            (
                "repriced".to_string(),
                ModelPrice {
                    input: 2.0,
                    ..Default::default()
                },
            ),
            ("gone".to_string(), ModelPrice::default()),
        ]);
        let new = BTreeMap::from([
            (
                "same".to_string(),
                ModelPrice {
                    input: 1.0,
                    ..Default::default()
                },
            ),
            (
                "repriced".to_string(),
                ModelPrice {
                    input: 3.0,
                    ..Default::default()
                },
            ),
            ("new".to_string(), ModelPrice::default()),
        ]);

        let changes = Changes::between(&old, &new);
        assert_eq!(changes.added, 1);
        assert_eq!(changes.repriced, 1);
        assert_eq!(changes.unchanged, 1);
        assert_eq!(changes.dropped, 1);
    }

    fn priced(input: f64, window: usize) -> ModelPrice {
        ModelPrice {
            context_window: window,
            input,
            ..Default::default()
        }
    }

    #[test]
    fn out_of_range_rows_are_refused_and_named() {
        let tier = |output| {
            Some(PriceTier {
                above_k: 200,
                rates: Rates {
                    output,
                    ..Default::default()
                },
            })
        };
        let models = BTreeMap::from([
            ("fine".to_string(), priced(100_000.0, 100_000_000)),
            ("negative".to_string(), priced(-0.5, 0)),
            ("pricey".to_string(), priced(100_000.01, 0)),
            ("wide".to_string(), priced(1.0, 100_000_001)),
            (
                "tier-pricey".to_string(),
                ModelPrice {
                    tier: tier(200_000.0),
                    ..Default::default()
                },
            ),
            (
                "tier-fine".to_string(),
                ModelPrice {
                    tier: tier(5.0),
                    ..Default::default()
                },
            ),
        ]);

        let (kept, refused) = refuse_out_of_range(models);

        assert_eq!(kept.keys().collect::<Vec<_>>(), ["fine", "tier-fine"]);
        assert_eq!(refused, ["negative", "pricey", "tier-pricey", "wide"]);
    }

    #[test]
    fn only_the_builtin_url_is_held_to_https_and_a_size_cap() {
        let builtin = curl_args(SOURCE_URL, true);
        assert!(builtin.windows(2).any(|w| w == ["--proto", "=https"]));
        assert!(builtin.windows(2).any(|w| w == ["--max-filesize", "32M"]));
        let overridden = curl_args("file:///tmp/prices.json", false);
        assert!(!overridden.contains(&"--proto"));
        assert!(!overridden.contains(&"--max-filesize"));
        assert_eq!(overridden.last(), Some(&"file:///tmp/prices.json"));
    }

    #[test]
    fn success_names_tiered_and_refused_rows() {
        let checkout = crate::scratch::root("models-refresh-report");
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            root: checkout.to_path_buf(),
            checkout: checkout.to_path_buf(),
            config: Default::default(),
            home: checkout.join("state"),
        };
        let tiered = ModelPrice {
            tier: Some(PriceTier {
                above_k: 100,
                rates: Rates::default(),
            }),
            ..Default::default()
        };
        let models = BTreeMap::from([
            ("a".to_string(), tiered),
            ("b".to_string(), ModelPrice::default()),
        ]);
        let refused = ["x".to_string(), "y".to_string()];
        let lines = success_lines(
            &repo,
            &checkout.join("out.json"),
            false,
            &models,
            3,
            &refused,
            &Changes::default(),
        );

        assert_eq!(lines[3], "  tiered   1 rows carry a higher tier");
        assert_eq!(lines[4], "  refused  2 rows out of range: x, y");
    }

    #[test]
    fn vendor_success_reports_only_the_written_path() {
        let checkout = crate::scratch::root("models-vendor-report");
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            root: checkout.to_path_buf(),
            checkout: checkout.to_path_buf(),
            config: Default::default(),
            home: checkout.join("state"),
        };
        let lines = success_lines(
            &repo,
            &checkout.join("assets/model-prices.json"),
            true,
            &BTreeMap::new(),
            3,
            &[],
            &Changes {
                added: 1,
                repriced: 2,
                unchanged: 9,
                dropped: 4,
            },
        );

        assert_eq!(lines, ["  wrote    assets/model-prices.json"]);
    }

    #[test]
    fn vendor_success_names_refused_rows() {
        let checkout = crate::scratch::root("models-vendor-refused");
        let repo = Repo {
            borrowed: false,
            started_in_lane: false,
            lane_env: false,
            root: checkout.to_path_buf(),
            checkout: checkout.to_path_buf(),
            config: Default::default(),
            home: checkout.join("state"),
        };
        let refused = ["x".to_string(), "y".to_string()];
        let lines = success_lines(
            &repo,
            &checkout.join("assets/model-prices.json"),
            true,
            &BTreeMap::new(),
            0,
            &refused,
            &Changes::default(),
        );

        assert_eq!(
            lines,
            [
                "  wrote    assets/model-prices.json",
                "  refused  2 rows out of range: x, y"
            ]
        );
    }

    #[test]
    fn no_write_failures_match_the_two_line_command_report() {
        assert_eq!(
            curl_missing_message(false),
            "curl is not on PATH; spoolway fetches prices by running it\n\
             ~/.spoolway/model-prices.json is unchanged"
        );
        assert_eq!(
            vendor_missing_message(),
            "--vendor writes assets/model-prices.json, and this project has no such file\n\
             nothing written"
        );
    }

    /// The vendored table is real data, not a fixture — this is the one test
    /// that would catch it failing to parse at all.
    #[test]
    fn the_builtin_table_parses_and_is_not_empty() {
        assert!(!builtin().is_empty());
    }

    #[test]
    fn table_age_uses_the_refreshed_date_and_falls_back_as_a_whole_file() {
        use jiff::ToSpan;

        let home = fixture_home("models-table-age");
        crate::platform::test_home::with_home(&home, || {
            // Read off the vendored table rather than written in: that file
            // is refreshed on release days, and a date spelled out here
            // would fail every time it was — the behaviour under test is the
            // fallback, not which day the fallback happens to name.
            let vendored = builtin_file().generated;
            let today = vendored + 32.days();
            assert_eq!(
                price_table_age_at(today),
                PriceTableAge {
                    generated: vendored,
                    days: 32,
                }
            );

            let refreshed = today - 9.days();
            write_refreshed_generated(&home, &refreshed.to_string(), serde_json::json!({}));
            assert_eq!(
                price_table_age_at(today),
                PriceTableAge {
                    generated: refreshed,
                    days: 9,
                }
            );

            // An invalid header makes the optional file unusable, just like
            // an invalid model row: both model lookup and age fall back to
            // the complete vendored table rather than mixing the layers.
            write_refreshed_generated(&home, "not-a-date", serde_json::json!({}));
            assert_eq!(price_table_age_at(today).days, 32);
        });
    }

    #[test]
    fn table_footer_names_the_date_age_and_explicit_refresh() {
        let age = PriceTableAge {
            generated: jiff::civil::date(2026, 8, 9),
            days: 31,
        };
        assert_eq!(
            price_table_footer(age),
            "Prices generated 2026-08-09, 31 days ago. Refresh with `spoolway models refresh`."
        );
    }

    /// The three models this project's own steps run (see
    /// `.spoolway/pipelines/*.yml`) are exactly the ones the plan's
    /// references promised litellm's data carries.
    #[test]
    fn the_anthropic_models_this_project_runs_are_in_the_builtin_table() {
        for model in [
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-4-5-20251001",
        ] {
            assert!(
                builtin().contains_key(model),
                "{model} is missing from the built-in table"
            );
        }
    }

    // covers: models — a rate written in config is what is billed, over the table shipped in the binary

    #[test]
    fn config_wins_over_the_builtin_table() {
        let mut config = BTreeMap::new();
        config.insert(
            "claude-opus-5".to_string(),
            ModelPrice {
                input: 1.0,
                ..Default::default()
            },
        );
        let resolved = resolve(&config, "claude-opus-5");
        assert_eq!(resolved.source, Source::Config);
        assert_eq!(resolved.price.unwrap().input, 1.0);
    }

    /// A `[models]` row that sets only a slot count, a window or a cache
    /// lifetime on a model the built-in table knows still reads the built-in
    /// price and window for every field it leaves out.
    #[test]
    fn a_row_that_sets_only_slots_keeps_the_builtin_price_and_window() {
        let home = fixture_home("models-row-keeps-builtin");
        crate::platform::test_home::with_home(&home, || {
            let builtin_row = builtin()["claude-haiku-5-5"];
            let config = BTreeMap::from([(
                "claude-haiku-5-5".to_string(),
                ModelPrice {
                    slots: 1,
                    ..Default::default()
                },
            )]);
            let resolved = resolve(&config, "claude-haiku-5-5");
            assert_eq!(resolved.source, Source::Config);
            let price = resolved.price.unwrap();
            assert_eq!(price.slots, 1);
            assert_eq!(price.context_window, builtin_row.context_window);
            assert_eq!(price.input, builtin_row.input);
            assert_eq!(price.output, builtin_row.output);
            assert_eq!(price.tier.map(|tier| tier.above_k), Some(100));
        });
    }

    #[test]
    fn a_row_that_sets_a_rate_keeps_the_tables_tier() {
        let home = fixture_home("models-row-keeps-tier");
        crate::platform::test_home::with_home(&home, || {
            let config = BTreeMap::from([(
                "claude-haiku-5-5".to_string(),
                ModelPrice {
                    input: 0.2,
                    ..Default::default()
                },
            )]);
            let price = resolve(&config, "claude-haiku-5-5").price.unwrap();
            assert_eq!(price.input, 0.2);
            assert_eq!(price.tier, builtin()["claude-haiku-5-5"].tier);
            assert_eq!(price.tier.map(|tier| tier.above_k), Some(100));

            // A row that writes its own tier is priced by it, not the table's.
            let own = crate::usage::PriceTier {
                above_k: 50,
                rates: crate::usage::Rates {
                    input: 0.9,
                    ..Default::default()
                },
            };
            let config = BTreeMap::from([(
                "claude-haiku-5-5".to_string(),
                ModelPrice {
                    input: 0.2,
                    tier: Some(own),
                    ..Default::default()
                },
            )]);
            let price = resolve(&config, "claude-haiku-5-5").price.unwrap();
            assert_eq!(price.tier, Some(own));
        });
    }

    /// A `claude-*` row that sets only a lifetime no longer hides a `*haiku*`
    /// row's window, compaction and slots: each value comes from the most
    /// literal row that sets it. Before, the longer `claude-` prefix won the
    /// whole row and the three values read as unset.
    #[test]
    fn matching_rows_merge_value_by_value() {
        let home = fixture_home("models-rows-merge");
        crate::platform::test_home::with_home(&home, || {
            let config = BTreeMap::from([
                (
                    "*haiku*".to_string(),
                    ModelPrice {
                        context_window: 500_000,
                        compact_ctx: 9,
                        slots: 1,
                        ..Default::default()
                    },
                ),
                (
                    "claude-*".to_string(),
                    ModelPrice {
                        prompt_cache_ttl: Some(std::time::Duration::from_secs(3600)),
                        // The more literal row's window beats `*haiku*`'s.
                        context_window: 200_000,
                        ..Default::default()
                    },
                ),
            ]);
            assert_eq!(
                matching_rows(&config, "claude-haiku-5-5"),
                ["claude-*", "*haiku*"]
            );
            let resolved = resolve(&config, "claude-haiku-5-5");
            let price = resolved.price.unwrap();
            assert_eq!(price.compact_ctx, 9);
            assert_eq!(price.slots, 1);
            assert_eq!(price.context_window, 200_000);
            assert_eq!(price.input, builtin()["claude-haiku-5-5"].input);
            assert_eq!(
                resolved.lifetime,
                Some(std::time::Duration::from_secs(3600))
            );
            assert_eq!(resolved.source, Source::Config);
            let sources = row_sources(&config, "claude-haiku-5-5");
            let shown: Vec<(&str, &[&str])> = sources
                .iter()
                .map(|source| (source.row.as_str(), source.sets.as_slice()))
                .collect();
            assert_eq!(
                shown,
                [
                    ("*haiku*", &["slots", "compact_ctx"][..]),
                    ("claude-*", &["window", "prompt_cache_ttl"][..]),
                ]
            );
        });
    }

    /// A row matching the full `vendor/name` ends the search: a bare-name row
    /// is not merged in beneath it. Keeps a hosted model from taking a local
    /// row's `slots` for sharing its suffix. A name no row matches in full
    /// still reaches the bare-name rows, all of them merged.
    #[test]
    fn the_suffix_pass_runs_only_when_no_row_matches_the_full_name() {
        let slotted = ModelPrice {
            slots: 2,
            ..Default::default()
        };
        let config = BTreeMap::from([
            (
                "openrouter/*".to_string(),
                ModelPrice {
                    input: 1.0,
                    ..Default::default()
                },
            ),
            ("qwen3".to_string(), slotted),
            ("qwen*".to_string(), ModelPrice::default()),
        ]);
        assert_eq!(matching_rows(&config, "openrouter/qwen3"), ["openrouter/*"]);
        assert_eq!(matching_rows(&config, "local/qwen3"), ["qwen3", "qwen*"]);
    }

    /// The `rows:` line of `spoolway models` names the rows that supply
    /// scalar values, least literal first, and leaves out a row that only
    /// sets the tier or prices the table above it already shows.
    #[test]
    fn the_rows_line_leaves_out_a_row_that_only_sets_a_tier() {
        let tier = crate::usage::PriceTier {
            above_k: 100,
            rates: crate::usage::Rates {
                input: 0.6,
                ..Default::default()
            },
        };
        let config = BTreeMap::from([
            (
                "*haiku*".to_string(),
                ModelPrice {
                    context_window: 1_000_000,
                    compact_ctx: 9,
                    slots: 1,
                    ..Default::default()
                },
            ),
            (
                "claude-*".to_string(),
                ModelPrice {
                    prompt_cache_ttl: Some(std::time::Duration::from_secs(3600)),
                    ..Default::default()
                },
            ),
            (
                "claude-haiku-5-5".to_string(),
                ModelPrice {
                    tier: Some(tier),
                    ..Default::default()
                },
            ),
        ]);
        let shown: Vec<(String, Vec<&str>)> = row_sources(&config, "claude-haiku-5-5")
            .into_iter()
            .map(|source| (source.row, source.sets))
            .collect();
        assert_eq!(
            shown,
            [
                (
                    "*haiku*".to_string(),
                    vec!["window", "slots", "compact_ctx"]
                ),
                ("claude-*".to_string(), vec!["prompt_cache_ttl"]),
            ]
        );
    }

    /// Setting one tier rate leaves the other four at the table's values, so a
    /// cost total for a request above the threshold is not priced at $0 for
    /// the rates the row never named.
    #[test]
    fn a_row_that_sets_one_tier_rate_keeps_the_tables_other_four() {
        let home = fixture_home("models-row-merges-tier");
        crate::platform::test_home::with_home(&home, || {
            let table = builtin()["claude-haiku-5-5"].tier.unwrap();
            let config = BTreeMap::from([(
                "claude-haiku-5-5".to_string(),
                ModelPrice {
                    tier: Some(crate::usage::PriceTier {
                        above_k: table.above_k,
                        rates: crate::usage::Rates {
                            input: 0.6,
                            ..Default::default()
                        },
                    }),
                    ..Default::default()
                },
            )]);
            let tier = resolve(&config, "claude-haiku-5-5")
                .price
                .unwrap()
                .tier
                .unwrap();
            assert_eq!(tier.above_k, table.above_k);
            assert_eq!(tier.rates.input, 0.6);
            assert_eq!(tier.rates.output, table.rates.output);
            assert_eq!(tier.rates.cache_read, table.rates.cache_read);
            assert_eq!(tier.rates.cache_write_5m, table.rates.cache_write_5m);
            assert_eq!(tier.rates.cache_write_1h, table.rates.cache_write_1h);
            assert!(table.rates.output > 0.0, "the check is vacuous at zero");
        });
    }

    #[test]
    fn a_row_with_a_five_minute_write_rate_does_not_fill_the_hourly_one() {
        let home = fixture_home("models-row-keeps-hourly-zero");
        crate::platform::test_home::with_home(&home, || {
            assert!(builtin()["claude-opus-5"].cache_write_1h > 0.0);
            let config = BTreeMap::from([(
                "claude-opus-5".to_string(),
                ModelPrice {
                    cache_write_5m: 6.25,
                    ..Default::default()
                },
            )]);
            let price = resolve(&config, "claude-opus-5").price.unwrap();
            assert_eq!(price.cache_write_1h, 0.0);
        });
    }

    #[test]
    fn a_row_falls_back_to_the_refreshed_entry_before_the_builtin_one() {
        let home = fixture_home("models-row-keeps-refreshed");
        write_refreshed(
            &home,
            serde_json::json!({ "claude-opus-5": { "input": 2.0 } }),
        );
        crate::platform::test_home::with_home(&home, || {
            let config = BTreeMap::from([(
                "claude-opus-5".to_string(),
                ModelPrice {
                    slots: 1,
                    ..Default::default()
                },
            )]);
            let resolved = resolve(&config, "claude-opus-5");
            assert_eq!(resolved.source, Source::Config);
            let price = resolved.price.unwrap();
            assert_eq!(price.slots, 1);
            assert_eq!(price.input, 2.0);
        });
    }

    #[test]
    fn a_row_that_sets_only_the_window_or_the_ttl_keeps_the_builtin_rates() {
        let home = fixture_home("models-row-keeps-rates");
        crate::platform::test_home::with_home(&home, || {
            let builtin_row = builtin()["claude-haiku-5-5"];
            let config = BTreeMap::from([(
                "claude-haiku-5-5".to_string(),
                ModelPrice {
                    context_window: 200_000,
                    prompt_cache_ttl: Some(std::time::Duration::from_secs(3600)),
                    ..Default::default()
                },
            )]);
            let price = resolve(&config, "claude-haiku-5-5").price.unwrap();
            assert_eq!(price.context_window, 200_000);
            assert_eq!(
                price.prompt_cache_ttl,
                Some(std::time::Duration::from_secs(3600))
            );
            assert_eq!(price.input, builtin_row.input);
            assert_eq!(price.output, builtin_row.output);
            assert_eq!(price.cache_read, builtin_row.cache_read);
        });
    }

    #[test]
    fn a_row_for_a_model_with_no_entry_reads_unset_fields_as_zero() {
        let home = fixture_home("models-row-local");
        crate::platform::test_home::with_home(&home, || {
            let config = BTreeMap::from([(
                "my-local-model".to_string(),
                ModelPrice {
                    slots: 2,
                    ..Default::default()
                },
            )]);
            let price = resolve(&config, "my-local-model").price.unwrap();
            assert_eq!(price.slots, 2);
            assert_eq!(price.context_window, 0);
            assert_eq!(price.input, 0.0);
        });
    }

    #[test]
    fn the_builtin_table_answers_a_model_config_does_not_name() {
        let home = fixture_home("models-builtin-fallback");
        crate::platform::test_home::with_home(&home, || {
            let resolved = resolve(&BTreeMap::new(), "claude-opus-5");
            assert_eq!(resolved.source, Source::Builtin);
            assert!(resolved.price.unwrap().input > 0.0);
        });
    }

    #[test]
    fn a_model_in_neither_resolves_to_nothing() {
        let home = fixture_home("models-unknown");
        crate::platform::test_home::with_home(&home, || {
            let resolved = resolve(&BTreeMap::new(), "not-a-real-model");
            assert_eq!(resolved.source, Source::Unknown);
            assert!(resolved.price.is_none());
        });
    }

    /// A row holding only a blank lifetime, as earlier releases wrote one over
    /// `claude-*` or `gpt-*`, is no price: a model the tables know keeps their
    /// source and prices, and one they do not know stays unknown instead of
    /// becoming a free "config" one.
    #[test]
    fn a_blank_lifetime_row_neither_prices_nor_hides_an_unknown_model() {
        let home = fixture_home("models-blank-lifetime-row");
        crate::platform::test_home::with_home(&home, || {
            let config = BTreeMap::from([(
                "claude-*".to_string(),
                ModelPrice {
                    prompt_cache_ttl_blank: true,
                    ..Default::default()
                },
            )]);
            let unknown = resolve(&config, "claude-made-up-9");
            assert_eq!(unknown.source, Source::Unknown);
            assert!(unknown.price.is_none());

            let known = resolve(&config, "claude-opus-5");
            assert_eq!(known.source, Source::Builtin);
            assert_eq!(known.price.unwrap().input, builtin()["claude-opus-5"].input);
        });
    }

    /// A lifetime a person chose reaches every claude model through
    /// `lifetime`, while a model the tables do not know stays unpriced, so its
    /// cost is still unknown rather than $0, and a known one keeps its table
    /// as the source.
    #[test]
    fn a_valued_lifetime_row_sets_the_lifetime_without_pricing() {
        let home = fixture_home("models-valued-lifetime-row");
        crate::platform::test_home::with_home(&home, || {
            let ttl = std::time::Duration::from_secs(3600);
            let config = BTreeMap::from([(
                "claude-*".to_string(),
                ModelPrice {
                    prompt_cache_ttl: Some(ttl),
                    ..Default::default()
                },
            )]);
            let unknown = resolve(&config, "claude-made-up-9");
            assert_eq!(unknown.source, Source::Unknown);
            assert!(unknown.price.is_none());
            assert_eq!(unknown.lifetime, Some(ttl));

            let known = resolve(&config, "claude-opus-5");
            assert_eq!(known.source, Source::Builtin);
            assert_eq!(known.lifetime, Some(ttl));
            assert_eq!(known.price.unwrap().input, builtin()["claude-opus-5"].input);
        });
    }

    #[test]
    fn config_then_refreshed_then_builtin_are_checked_per_model() {
        let home = fixture_home("models-resolution-layers");
        write_refreshed(
            &home,
            serde_json::json!({
                "claude-opus-5": { "input": 2.0 },
                "refreshed-only": { "input": 3.0 },
                "looks-*": { "input": 4.0 }
            }),
        );
        let config = BTreeMap::from([(
            "claude-*".to_string(),
            ModelPrice {
                input: 1.0,
                ..Default::default()
            },
        )]);

        crate::platform::test_home::with_home(&home, || {
            let configured = resolve(&config, "claude-opus-5");
            assert_eq!(configured.source, Source::Config);
            assert_eq!(configured.price.unwrap().input, 1.0);

            let refreshed = resolve(&config, "refreshed-only");
            assert_eq!(refreshed.source, Source::Refreshed);
            assert_eq!(refreshed.price.unwrap().input, 3.0);

            let exact_only = resolve(&config, "looks-like-a-glob");
            assert_eq!(exact_only.source, Source::Unknown);

            // This row is deliberately absent from the refreshed fixture: a
            // newer partial table must not erase what the binary still knows.
            let vendored = resolve(&config, "gpt-5.6-sol");
            assert_eq!(vendored.source, Source::Builtin);
        });
    }

    #[test]
    fn unusable_refreshed_files_are_silent_fallbacks() {
        for (name, contents) in [
            ("missing", None),
            ("malformed", Some(b"not json".as_slice())),
        ] {
            let home = fixture_home(&format!("models-refreshed-{name}"));
            if let Some(contents) = contents {
                fs::write(home.join(".spoolway/model-prices.json"), contents).unwrap();
            }
            crate::platform::test_home::with_home(&home, || {
                assert_eq!(
                    resolve(&BTreeMap::new(), "claude-opus-5").source,
                    Source::Builtin
                );
            });
        }

        let home = fixture_home("models-refreshed-unreadable");
        fs::create_dir(home.join(".spoolway/model-prices.json")).unwrap();
        crate::platform::test_home::with_home(&home, || {
            assert_eq!(
                resolve(&BTreeMap::new(), "claude-opus-5").source,
                Source::Builtin
            );
        });
    }

    /// Losing read permission changes neither a file's contents nor the
    /// modification timestamp used by the old cache. Resolution still has to
    /// notice that the optional layer is no longer readable and fall back.
    #[test]
    fn a_cached_refreshed_file_that_becomes_unreadable_is_not_served() {
        use std::os::unix::fs::PermissionsExt;

        let home = fixture_home("models-refreshed-cached-unreadable");
        write_refreshed(
            &home,
            serde_json::json!({ "claude-opus-5": { "input": 2.0 } }),
        );
        let path = home.join(".spoolway/model-prices.json");
        // Old enough to be served from the stat alone. A file written this
        // second is read on every call, which would pass without the mode.
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
            .unwrap();

        crate::platform::test_home::with_home(&home, || {
            assert_eq!(
                resolve(&BTreeMap::new(), "claude-opus-5").source,
                Source::Refreshed
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
            assert_eq!(
                resolve(&BTreeMap::new(), "claude-opus-5").source,
                Source::Builtin
            );
        });
    }

    /// A table whose stat has not moved is not read again: the bytes are
    /// swapped for others of the same length with the old modified time put
    /// back, so only a read could notice. A moved modified time reads it.
    #[test]
    fn a_refreshed_file_with_an_unchanged_stat_is_served_without_a_read() {
        let home = fixture_home("models-refreshed-stat-only");
        let path = home.join(".spoolway/model-prices.json");
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let set_mtime = |at: std::time::SystemTime| {
            fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(at)
                .unwrap();
        };
        write_refreshed(
            &home,
            serde_json::json!({ "claude-opus-5": { "input": 2.0 } }),
        );
        set_mtime(long_ago);

        crate::platform::test_home::with_home(&home, || {
            let input = || {
                resolve(&BTreeMap::new(), "claude-opus-5")
                    .price
                    .unwrap()
                    .input
            };
            assert_eq!(input(), 2.0);

            write_refreshed(
                &home,
                serde_json::json!({ "claude-opus-5": { "input": 3.0 } }),
            );
            set_mtime(long_ago);
            assert_eq!(input(), 2.0, "a stat that matches must not cost a read");

            set_mtime(long_ago + std::time::Duration::from_secs(5));
            assert_eq!(input(), 3.0, "a moved modified time reads the file");
        });
    }

    /// Rewrite the fixture table in place with `input` as the one price and
    /// put its modified time back to `at`, so the stat looks as it did before
    /// the rewrite: same length, same time.
    fn rewrite_in_place(home: &std::path::Path, input: f64, at: SystemTime) {
        write_refreshed(
            home,
            serde_json::json!({ "claude-opus-5": { "input": input } }),
        );
        fs::OpenOptions::new()
            .write(true)
            .open(home.join(".spoolway/model-prices.json"))
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    fn cached_input(now: SystemTime) -> f64 {
        refreshed_file_at(now).unwrap().models["claude-opus-5"].input
    }

    /// A stat taken while the file was still young cannot vouch for it once
    /// the file has aged: a rewrite of the same length inside one
    /// modified-time tick looks identical, and the cache must read it anyway.
    #[test]
    fn a_stat_cached_while_the_file_was_young_is_not_trusted_once_it_ages() {
        let home = fixture_home("models-refreshed-young-stat");
        let written = SystemTime::now();
        rewrite_in_place(&home, 2.0, written);

        crate::platform::test_home::with_home(&home, || {
            let young = written + crate::watch::SETTLE / 2;
            assert_eq!(cached_input(young), 2.0);

            rewrite_in_place(&home, 3.0, written);
            let aged = written + crate::watch::SETTLE * 10;
            assert_eq!(
                cached_input(aged),
                3.0,
                "a young stamp vouched for an aged file"
            );
        });
    }

    /// A modified time ahead of the clock (skew, a copied file) is not
    /// settled: the file can be rewritten at that same time later, so the
    /// cache must keep reading it rather than trust the stamp.
    #[test]
    fn a_stat_with_a_modified_time_in_the_future_is_not_trusted() {
        let home = fixture_home("models-refreshed-future-stat");
        let written = SystemTime::now() + std::time::Duration::from_secs(3600);
        rewrite_in_place(&home, 2.0, written);

        crate::platform::test_home::with_home(&home, || {
            let now = SystemTime::now();
            assert_eq!(cached_input(now), 2.0);

            rewrite_in_place(&home, 3.0, written);
            assert_eq!(
                cached_input(now),
                3.0,
                "a future stamp vouched for the file"
            );
        });
    }

    /// A `[models]` row spelled the way a person names the model — no
    /// leading `*` — answers both spellings a real run ever hands `resolve`:
    /// a step's own `vendor/Name`, and pi's transcript reporting the bare
    /// `Name` with the vendor in its own field.
    #[test]
    fn a_plain_named_row_resolves_both_the_qualified_and_bare_spelling() {
        let mut config = BTreeMap::new();
        config.insert(
            "Ornith-1.5-35B-A3B".to_string(),
            ModelPrice {
                context_window: 100_096,
                slots: 3,
                local: true,
                ..Default::default()
            },
        );

        let qualified = resolve(&config, "ornith/Ornith-1.5-35B-A3B");
        assert_eq!(qualified.source, Source::Config);
        assert_eq!(qualified.price.unwrap().context_window, 100_096);

        let bare = resolve(&config, "Ornith-1.5-35B-A3B");
        assert_eq!(bare.source, Source::Config);
        assert_eq!(bare.price.unwrap().context_window, 100_096);
    }

    /// The full name is tried across the whole table before any suffix
    /// fallback: a hosted model whose qualified name a project has priced
    /// directly must resolve to that row, not to an unrelated local row that
    /// merely shares its suffix.
    #[test]
    fn a_full_name_match_wins_over_a_same_suffixed_row() {
        let mut config = BTreeMap::new();
        config.insert(
            "hosted/Name".to_string(),
            ModelPrice {
                input: 5.0,
                ..Default::default()
            },
        );
        config.insert(
            "Name".to_string(),
            ModelPrice {
                local: true,
                ..Default::default()
            },
        );

        let resolved = resolve(&config, "hosted/Name");
        let price = resolved.price.expect("the full-name row answers");
        assert_eq!(price.input, 5.0, "not the same-suffixed local row");
        assert!(!price.local);
    }

    /// `unrouted` names a configured row nothing reaches, and stays silent
    /// once a step is pointed at it — the note `spoolway doctor` prints for
    /// the row `49a4221` left behind.
    #[test]
    fn unrouted_names_a_row_no_step_reaches() {
        let mut config = BTreeMap::new();
        config.insert("Ornith-1.5-35B-A3B".to_string(), ModelPrice::default());
        config.insert("Qwen3.6-35B-A3B".to_string(), ModelPrice::default());

        let raw = "steps:\n  - id: build\n    agent: pi\n    model: ornith/Ornith-1.5-35B-A3B\n";
        let pipeline: crate::pipeline::Pipeline = serde_norway::from_str(raw).unwrap();
        let mut pipelines = BTreeMap::new();
        pipelines.insert("default".to_string(), pipeline);
        let pipelines = Pipelines {
            pipelines,
            ignored_overrides: Vec::new(),
            clashes: Default::default(),
        };

        assert_eq!(unrouted(&pipelines, &config), vec!["Qwen3.6-35B-A3B"]);
    }

    /// Shipped pipeline text makes no model choice. Its explicit blanks stay
    /// visible for a person to fill before dispatch. A text-level check
    /// rather than a parsed one, kept beside `resolve`'s own model-pricing
    /// tests; `crate::assets::tests::bundled_pipelines_parse_and_stay_agent_neutral`
    /// asserts the same blanks off the parsed, assembled pipeline instead,
    /// alongside its structural and `pi`-neutrality checks.
    #[test]
    fn shipped_pipelines_name_no_model() {
        for (name, body) in crate::pipeline::BUILTIN_PIPELINES {
            let mut agent_steps = 0;
            let mut blank_models = 0;
            let mut blank_efforts = 0;
            for line in body.lines().map(str::trim) {
                match line {
                    line if line.starts_with("agent:") => agent_steps += 1,
                    "model: \"\"" => blank_models += 1,
                    "effort: \"\"" => blank_efforts += 1,
                    _ => {}
                }
            }
            assert_eq!(blank_models, agent_steps, "pipeline `{name}`");
            assert_eq!(blank_efforts, agent_steps, "pipeline `{name}`");
        }
    }

    /// A model name that cannot be priced or sized fails silently until
    /// someone happens to read `spoolway doctor`. So a real model name
    /// carried by a shipped pipeline has to resolve to both a price and a
    /// window, against no project config at all.
    ///
    /// Today there are no such names to check, and that is deliberate rather
    /// than missed: every shipped agent step leaves `model: ""` blank for a
    /// person to fill, which `shipped_pipelines_name_no_model` above pins.
    /// `named` skips those blanks, and the shipped local steps carry the
    /// literal placeholder `your-local-model`, whose price nobody — not
    /// litellm, not spoolway — can know ahead of a real name replacing it.
    /// So this check guards a name that arrives later rather than one that is
    /// here now.
    #[test]
    fn every_real_model_the_shipped_pipelines_name_resolves() {
        let pipelines = Pipelines::builtin();
        let no_config = BTreeMap::new();
        let home = fixture_home("models-shipped-pipelines");

        let real_models: Vec<&str> = named(&pipelines)
            .into_keys()
            .filter(|model| *model != PLACEHOLDER)
            .collect();

        crate::platform::test_home::with_home(&home, || {
            for model in real_models {
                let resolved = resolve(&no_config, model);
                let price = resolved.price.unwrap_or_else(|| {
                    panic!("`{model}`, named by a shipped pipeline step, resolves to nothing")
                });
                assert!(
                    price.context_window > 0,
                    "`{model}`, named by a shipped pipeline step, resolves to a price with no window"
                );
            }
        });
    }

    #[test]
    fn litellm_tier_fields_become_one_tier_at_the_lowest_threshold() {
        let raw: BTreeMap<String, serde_json::Value> = serde_json::from_value(serde_json::json!({
            "tiered": {
                "mode": "chat",
                "input_cost_per_token": 0.0000001,
                "output_cost_per_token": 0.0000005,
                "input_cost_per_token_above_100k_tokens": 0.0000005,
                "output_cost_per_token_above_100k_tokens": 0.0000025,
                "cache_read_input_token_cost_above_100k_tokens": 0.00000005,
                "cache_creation_input_token_cost_above_100k_tokens": 0.000000625,
                "cache_creation_input_token_cost_above_1hr_above_100k_tokens": 0.000001,
                "input_cost_per_token_above_100k_tokens_priority": 0.000009,
                "input_cost_per_token_batches": 0.000009
            },
            "two-thresholds": {
                "mode": "chat",
                "input_cost_per_token": 0.000001,
                "output_cost_per_token": 0.000002,
                "input_cost_per_token_above_256k_tokens": 0.000004,
                "input_cost_per_token_above_128k_tokens": 0.000003,
                "output_cost_per_token_above_128k_tokens": 0.000006
            },
            "untiered": {
                "mode": "chat",
                "input_cost_per_token": 0.000001,
                "output_cost_per_token": 0.000002,
                "cache_creation_input_token_cost_above_1hr": 0.000002
            }
        }))
        .unwrap();

        let table = distill(&raw);
        assert_eq!(
            table["tiered"].tier,
            Some(PriceTier {
                above_k: 100,
                rates: Rates {
                    input: 0.5,
                    output: 2.5,
                    cache_read: 0.05,
                    cache_write_5m: 0.625,
                    cache_write_1h: 1.0,
                },
            })
        );
        assert_eq!(
            table["two-thresholds"].tier,
            Some(PriceTier {
                above_k: 128,
                rates: Rates {
                    input: 3.0,
                    output: 6.0,
                    ..Rates::default()
                },
            })
        );
        assert_eq!(table["untiered"].tier, None);
    }

    /// litellm prices some rows only through a `tiered_pricing` list. Those
    /// rows were dropped as unpriced, which took `qwen-plus` out of the
    /// vendored table, so this fails before the list is read.
    #[test]
    fn a_tiered_pricing_list_prices_the_row_and_gives_its_tier() {
        let raw: BTreeMap<String, serde_json::Value> = serde_json::from_value(serde_json::json!({
            "listed": {
                "mode": "chat",
                "max_input_tokens": 997952,
                "tiered_pricing": [
                    {
                        "range": [256000.0, 1000000.0],
                        "input_cost_per_token": 0.0000024,
                        "output_cost_per_token": 0.0000048
                    },
                    {
                        "range": [0, 32000.0],
                        "input_cost_per_token": 0.0000004,
                        "output_cost_per_token": 0.0000012,
                        "cache_read_input_token_cost": 0.00000008,
                        "cache_creation_input_token_cost": 0.0000005,
                        "output_cost_per_reasoning_token": 0.000004
                    },
                    {
                        "range": [32000.0, 256000.0],
                        "input_cost_per_token": 0.0000012,
                        "output_cost_per_token": 0.0000036,
                        "cache_read_input_token_cost": 0.00000024
                    }
                ]
            },
            "flat-and-listed": {
                "mode": "chat",
                "input_cost_per_token": 0.0000001,
                "output_cost_per_token": 0.0000005,
                "tiered_pricing": [
                    {"range": [0, 100000], "input_cost_per_token": 0.0000009, "output_cost_per_token": 0.0000009},
                    {"range": [100000, 1000000], "input_cost_per_token": 0.0000005, "output_cost_per_token": 0.0000025}
                ]
            },
            "odd-start": {
                "mode": "chat",
                "tiered_pricing": [
                    {"range": [0, 32768], "input_cost_per_token": 0.000001, "output_cost_per_token": 0.000002},
                    {"range": [32768, 131072], "input_cost_per_token": 0.000003, "output_cost_per_token": 0.000004}
                ]
            },
            "no-zero-range": {
                "mode": "chat",
                "tiered_pricing": [
                    {"range": [32000, 128000], "input_cost_per_token": 0.000001, "output_cost_per_token": 0.000002}
                ]
            }
        }))
        .unwrap();

        let table = distill(&raw);
        assert_eq!(
            table["listed"],
            ModelPrice {
                context_window: 997952,
                input: 0.4,
                output: 1.2,
                cache_read: 0.08,
                cache_write_5m: 0.5,
                tier: Some(PriceTier {
                    above_k: 32,
                    rates: Rates {
                        input: 1.2,
                        output: 3.6,
                        cache_read: 0.24,
                        ..Rates::default()
                    },
                }),
                ..Default::default()
            }
        );
        assert_eq!(table["flat-and-listed"].input, 0.1);
        assert_eq!(
            table["flat-and-listed"]
                .tier
                .map(|tier| (tier.above_k, tier.rates.output)),
            Some((100, 2.5))
        );
        assert_eq!(table["odd-start"].input, 1.0);
        assert_eq!(table["odd-start"].tier, None);
        assert!(!table.contains_key("no-zero-range"));
    }

    /// The vendored table carries Haiku 5.5's tier, so a build prices it
    /// without a refresh.
    #[test]
    fn the_vendored_table_carries_haiku_5_5_with_its_tier() {
        let haiku = builtin()["claude-haiku-5-5"];
        assert_eq!(haiku.tier.map(|tier| tier.above_k), Some(100));
    }

    /// The profile and model pair the compaction check reads, built from the
    /// default config's three agents.
    fn compaction_case(
        agent: &str,
        block: u8,
        price: ModelPrice,
    ) -> (
        String,
        crate::config::AgentProfile,
        BTreeMap<String, ModelPrice>,
    ) {
        let mut profile = crate::config::Config::default().agents[agent].clone();
        profile.session_blocked_ctx = block;
        (
            agent.to_string(),
            profile,
            BTreeMap::from([("my-model".to_string(), price)]),
        )
    }

    /// Block at or below compaction is refused, naming both keys, and block
    /// above it, block 0 and an unset `compact_ctx` are not. Fails before the
    /// check exists, which refuses nothing.
    // covers: agents.<profile>.session_blocked_ctx — compaction must sit below block
    #[test]
    fn a_block_at_or_below_the_compaction_threshold_is_refused() {
        let priced = |compact_ctx| ModelPrice {
            compact_ctx,
            context_window: 1000,
            ..Default::default()
        };
        for (block, compact, refused) in [
            (40, 50, true),
            (40, 40, true),
            (40, 30, false),
            (0, 50, false),
            (40, 0, false),
        ] {
            let (agent, profile, models) = compaction_case("claude", block, priced(compact));
            let problem = compaction_problem(&models, &agent, &profile, "my-model");
            assert_eq!(problem.is_some(), refused, "{block}/{compact}: {problem:?}");
            if let Some(problem) = problem {
                for want in [
                    format!("agents.claude.session_blocked_ctx = {block}"),
                    format!("models.\"my-model\".compact_ctx = {compact}"),
                    "Lower".to_string(),
                    "also clears it".to_string(),
                ] {
                    assert!(problem.contains(&want), "{want}: {problem}");
                }
            }
        }
    }

    /// pi has no per-run compaction setting, and codex needs a window to turn
    /// a percentage into tokens. Claude needs neither. Fails before the check
    /// exists, where both are launched with the threshold silently dropped.
    // covers: models.<glob>.compact_ctx — a kind that cannot take it refuses it
    #[test]
    fn a_kind_that_cannot_take_a_compaction_threshold_refuses_it() {
        let price = |context_window| ModelPrice {
            compact_ctx: 30,
            context_window,
            ..Default::default()
        };
        let (agent, profile, models) = compaction_case("pi", 0, price(1000));
        let problem = compaction_problem(&models, &agent, &profile, "my-model").unwrap();
        assert!(problem.contains("takes no per-run compaction"), "{problem}");

        let (agent, profile, models) = compaction_case("codex", 0, price(0));
        let problem = compaction_problem(&models, &agent, &profile, "my-model").unwrap();
        assert!(problem.contains("context_window"), "{problem}");

        let (agent, profile, models) = compaction_case("codex", 0, price(1000));
        assert_eq!(
            compaction_problem(&models, &agent, &profile, "my-model"),
            None
        );
        let (agent, profile, models) = compaction_case("claude", 0, price(0));
        assert_eq!(
            compaction_problem(&models, &agent, &profile, "my-model"),
            None
        );
    }
}
