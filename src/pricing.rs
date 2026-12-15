//! Model prices for turns that report no cost, in USD per million tokens.
//!
//! The host keeps no price list of its own. Each provider announces one
//! (`ProviderInfo::prices`, keyed by the model id a turn records) and the
//! models.dev vendors to look the rest up under (`ProviderInfo::models_dev`).
//! A rate found when a turn ends is saved with it (`TurnRecord::model_prices`),
//! so its cost never changes after that; a turn from before rates were saved
//! is priced from today's sources, and one nothing prices shows no cost.
//!
//! Announced tables are kept in `<data_dir>/provider-prices.json`, so they
//! are there at launch before plugins answer, and for providers that are off
//! or gone. `https://models.dev/api.json` is fetched daily and cached in
//! `<data_dir>/pricing-cache/` with ETag revalidation.
//!
//! A model can have a long-context rate (models.dev's `tiers`, or its
//! `context_over_200k`): a request whose prompt is above the tier's size is
//! priced at it in whole. Rates reach the reconciler per turn and model, so
//! [`Priced::for_requests`] folds a turn's requests into one rate.
//!
//! Both `turn_usage` SQL reconciliation (`src/store/database.rs`) and the
//! `hal.usage` plugin (`src/plugins/host_api.rs`) price through
//! [`thread_prices`], so SQL totals and the Usage panel agree.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use gpui::App;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ureq::{
    Agent,
    config::Config,
    tls::{RootCerts, TlsConfig},
};

use crate::{
    agent::protocol::ModelPrice,
    plugins::{
        interests::{self, Change},
        runtime::wit::hal::plugin::host::Topic,
    },
    store,
    turn_usage::{ModelPriceEntry, ModelRate, Tokens},
};

const DEFAULT_BASE_URL: &str = "https://models.dev/api.json";
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);
const REFRESH_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_BASE_BYTES: usize = 16 * 1024 * 1024;
const TABLES_FILE: &str = "provider-prices.json";
const CACHE_DIR: &str = "pricing-cache";
const BASE_CACHE: &str = "models-dev.json";
const BASE_META: &str = "models-dev.meta.json";

/// Effort levels a recorded model id may end with (`gemini-3.8-flash-low`).
const EFFORTS: [&str; 6] = ["xhigh", "high", "medium", "low", "minimal", "max"];

/// One provider's announced prices.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Table {
    pub prices: Vec<ModelPrice>,
    pub models_dev: Vec<String>,
}

/// A model's rates: the base one, and maybe a long-context one.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Priced {
    base: ModelRate,
    long: Option<LongContext>,
}

/// The rate of a whole request whose prompt (uncached input, cache reads
/// and cache writes) is above `above` tokens. A prompt of exactly `above`
/// tokens gets the base rate.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LongContext {
    above: u64,
    rate: ModelRate,
}

impl Priced {
    /// The rate for a turn's `requests` of this model: the base rate when
    /// none is above the tier (or there's no tier), the long rate when all
    /// are, and otherwise each kind of token's rate weighted by its tokens
    /// in each tier, so the turn's total cost is exact. A kind no request
    /// used keeps the base rate.
    fn for_requests(&self, requests: &[Tokens]) -> ModelRate {
        let Some(long) = self.long else {
            return self.base;
        };
        let (mut short, mut over) = (Tokens::default(), Tokens::default());
        for t in requests {
            let prompt = t.input.saturating_add(t.read).saturating_add(t.w5m).saturating_add(t.w1h);
            if prompt > long.above {
                over.add(t);
            } else {
                short.add(t);
            }
        }
        if over.is_empty() {
            return self.base;
        }
        if short.is_empty() {
            return long.rate;
        }
        let (base, high) = (effective(self.base), effective(long.rate));
        let mix = |kind: usize, short: u64, over: u64| {
            let (short, over) = (short as f64, over as f64);
            if short + over > 0. {
                (base[kind] * short + high[kind] * over) / (short + over)
            } else {
                base[kind]
            }
        };
        ModelRate {
            input_per_m: mix(0, short.input, over.input),
            output_per_m: mix(1, short.output, over.output),
            cache_read_per_m: Some(mix(2, short.read, over.read)),
            cache_write_5m_per_m: Some(mix(3, short.w5m, over.w5m)),
            cache_write_1h_per_m: Some(mix(4, short.w1h, over.w1h)),
        }
    }
}

/// `rate`'s input, output, cache read, 5-minute and 1-hour cache write
/// rates, with `ModelRate`'s fallbacks for missing cache rates applied.
fn effective(rate: ModelRate) -> [f64; 5] {
    let w5m = rate.cache_write_5m_per_m.unwrap_or(rate.input_per_m);
    [
        rate.input_per_m,
        rate.output_per_m,
        rate.cache_read_per_m.unwrap_or(rate.input_per_m),
        w5m,
        rate.cache_write_1h_per_m.unwrap_or(w5m),
    ]
}

/// Every price source: announced tables by provider id, and models.dev's
/// rates by vendor, then by lowercase model id.
#[derive(Clone, Debug, Default)]
struct Catalog {
    tables: BTreeMap<String, Table>,
    models_dev: HashMap<String, HashMap<String, Priced>>,
    /// Fingerprint of the models.dev text the rates came from.
    models_dev_hash: String,
}

impl Catalog {
    /// `model`'s rate on `provider`: its table (exact id or variant, then
    /// without a date or effort suffix), then models.dev under its vendors.
    fn rate(&self, provider: &str, model: &str) -> Option<Priced> {
        let table = self.tables.get(provider)?;
        let candidates = candidates(model);
        let announced = candidates.iter().find_map(|cand| {
            table.prices.iter().find_map(|p| {
                let hit = p.model.eq_ignore_ascii_case(cand)
                    || p.variants.iter().any(|v| v.eq_ignore_ascii_case(cand));
                hit.then(|| Priced { base: ModelRate::from(p.rate), long: None })
            })
        });
        announced
            .or_else(|| {
                table.models_dev.iter().find_map(|vendor| {
                    let rates = self.models_dev.get(&vendor.to_ascii_lowercase())?;
                    candidates.iter().find_map(|cand| rates.get(cand).copied())
                })
            })
            .filter(|p| p.base.is_valid())
    }

    fn fingerprint(&self) -> String {
        let tables = serde_json::to_string(&self.tables).unwrap_or_default();
        compute_fingerprint(&[&tables, &self.models_dev_hash])
    }
}

/// `model` lowercased, then without a recognized suffix: an effort level,
/// a date (`-20260514`, `-2026-05-14`), or both. Never any other hyphen:
/// `gpt-4.1-mini` must not get `gpt-4.1`'s rate.
fn candidates(model: &str) -> Vec<String> {
    let base = model.trim().to_ascii_lowercase();
    if base.is_empty() {
        return Vec::new();
    }
    let mut out = vec![base.clone()];
    let mut push = |cand: &str| {
        if !cand.is_empty() && !out.iter().any(|c| c == cand) {
            out.push(cand.to_owned());
        }
    };
    if let Some(rest) = strip_effort(&base) {
        push(rest);
        if let Some(rest) = strip_date(rest) {
            push(rest);
        }
    }
    if let Some(rest) = strip_date(&base) {
        push(rest);
        if let Some(rest) = strip_effort(rest) {
            push(rest);
        }
    }
    out
}

fn strip_effort(model: &str) -> Option<&str> {
    EFFORTS.iter().find_map(|e| {
        model.strip_suffix(e).and_then(|rest| rest.strip_suffix('-')).filter(|r| !r.is_empty())
    })
}

fn strip_date(model: &str) -> Option<&str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    // -YYYYMMDD
    if let Some((rest, date)) = model.rsplit_once('-')
        && date.len() == 8
        && digits(date)
        && !rest.is_empty()
    {
        return Some(rest);
    }
    // -YYYY-MM-DD
    let mut parts = model.rsplitn(4, '-');
    let (day, month, year, rest) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    (day.len() == 2
        && month.len() == 2
        && year.len() == 4
        && digits(day)
        && digits(month)
        && digits(year)
        && !rest.is_empty())
    .then_some(rest)
}

struct GlobalPricing {
    catalog: RwLock<Catalog>,
    revision: AtomicU64,
    /// The fingerprint [`settle`] last acted on.
    settled: RwLock<String>,
    data_dir: RwLock<Option<PathBuf>>,
}

static STATE: OnceLock<GlobalPricing> = OnceLock::new();

/// Held over each read and write of [`TABLES_FILE`], with the snapshot
/// taken under it: the last write is always of the newest tables.
static TABLES_FILE_LOCK: Mutex<()> = Mutex::new(());

fn state() -> &'static GlobalPricing {
    STATE.get_or_init(|| GlobalPricing {
        catalog: RwLock::new(Catalog::default()),
        revision: AtomicU64::new(1),
        settled: RwLock::new(String::new()),
        data_dir: RwLock::new(None),
    })
}

/// Load the cached announced tables and models.dev rates from `dir`.
pub fn init(dir: &Path) {
    if let Ok(mut guard) = state().data_dir.write() {
        *guard = Some(dir.to_path_buf());
    }
    let catalog = load(dir);
    let fingerprint = catalog.fingerprint();
    if let Ok(mut guard) = state().catalog.write() {
        *guard = catalog;
    }
    if let Ok(mut guard) = state().settled.write() {
        *guard = fingerprint;
    }
}

/// The price sources saved in `dir`: what providers last announced, and
/// the cached models.dev list.
fn load(dir: &Path) -> Catalog {
    let guard = TABLES_FILE_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let tables: BTreeMap<String, Table> = read_opt_file(&dir.join(TABLES_FILE), MAX_BASE_BYTES)
        .and_then(|text| match serde_json::from_str(&text) {
            Ok(tables) => Some(tables),
            Err(err) => {
                log!("[pricing] ignoring invalid {TABLES_FILE}: {err}");
                None
            }
        })
        .unwrap_or_default();
    drop(guard);
    let (models_dev, models_dev_hash) = load_models_dev(dir);
    Catalog { tables, models_dev, models_dev_hash }
}

/// Start background pricing work: reprice turns still missing a price if
/// the sources changed since the database last looked, and refresh
/// models.dev daily.
pub fn start(cx: &mut App) {
    let dir = store::data_dir();
    if state().data_dir.read().ok().and_then(|g| g.clone()).is_none() {
        init(&dir);
    }
    spawn_backfill(false, cx);

    if std::env::var("HAL_PRICING_REFRESH").ok().as_deref() == Some("0") {
        return;
    }
    let first_delay = std::env::var("HAL_PRICING_FIRST_CHECK_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(FIRST_CHECK_DELAY);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(first_delay).await;
        loop {
            let dir = dir.clone();
            let fetched =
                cx.background_executor().spawn(async move { refresh_models_dev(&dir) }).await;
            if let Some((rates, hash)) = fetched {
                if let Ok(mut guard) = state().catalog.write() {
                    guard.models_dev = rates;
                    guard.models_dev_hash = hash;
                }
                cx.update(settle);
            }
            cx.background_executor().timer(REFRESH_INTERVAL).await;
        }
    })
    .detach();
}

/// `provider` announced `table`: keep it (an empty one drops the
/// provider's). Call [`settle`] afterwards, on the main thread.
pub fn announce(provider: &str, table: Table) {
    let Ok(mut guard) = state().catalog.write() else {
        return;
    };
    if table == Table::default() {
        guard.tables.remove(provider);
    } else {
        guard.tables.insert(provider.to_owned(), table);
    }
}

/// Act on any change of the price sources since the last time: bump the
/// revision and the models topic, save the announced tables, and reprice
/// turns still missing a price, off the main thread.
pub fn settle(cx: &mut App) {
    let fingerprint = state().catalog.read().map(|c| c.fingerprint()).unwrap_or_default();
    {
        let Ok(mut settled) = state().settled.write() else {
            return;
        };
        if *settled == fingerprint {
            return;
        }
        *settled = fingerprint;
    }
    state().revision.fetch_add(1, Ordering::Relaxed);
    interests::bump(Change::topic(Topic::Models), cx);
    spawn_backfill(true, cx);
}

fn spawn_backfill(save_tables: bool, cx: &mut App) {
    let dir = state().data_dir.read().ok().and_then(|g| g.clone());
    cx.spawn(async move |cx| {
        let updated = cx
            .background_executor()
            .spawn(async move {
                if save_tables && let Some(dir) = dir {
                    let _guard =
                        TABLES_FILE_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let tables =
                        state().catalog.read().map(|c| c.tables.clone()).unwrap_or_default();
                    if let Err(err) = write_json_atomic(&dir.join(TABLES_FILE), &tables) {
                        log!("[pricing] couldn't save {TABLES_FILE}: {err:#}");
                    }
                }
                store::database::backfill_pricing()
            })
            .await;
        match updated {
            Ok(0) => {}
            Ok(n) => {
                log!("[pricing] repriced {n} thread(s)");
                cx.update(|cx| {
                    interests::bump(Change::topic(Topic::Models), cx);
                    crate::plugins::usage_cache::notify_if_changed(cx);
                });
            }
            Err(err) => log!("[pricing] backfill failed: {err:#}"),
        }
    })
    .detach();
}

/// Changes whenever the price sources do. Cheap.
pub fn revision() -> u64 {
    state().revision.load(Ordering::Relaxed)
}

/// Fingerprint of the current price sources.
pub fn fingerprint() -> String {
    state().catalog.read().map(|c| c.fingerprint()).unwrap_or_default()
}

/// `model`'s rate on `provider` now for a turn whose requests of it used
/// `requests` (see [`Priced::for_requests`]), if anything prices it.
pub fn rate_for(provider: &str, model: &str, requests: &[Tokens]) -> Option<ModelRate> {
    state()
        .catalog
        .read()
        .ok()
        .and_then(|c| c.rate(provider, model))
        .map(|p| p.for_requests(requests))
}

/// A model a thread used: its turn, the model, and the tokens of one
/// request (`None` for a turn summary, whose request sizes aren't known).
pub type Used<'a> = (Option<&'a str>, &'a str, Option<Tokens>);

/// Add models.dev's rates in `text` to the process-wide catalog, for
/// tests: vendors it names replace earlier ones.
#[cfg(test)]
pub fn add_models_dev(text: &str) {
    let rates = parse_models_dev(text).expect("valid models.dev JSON");
    if let Ok(mut guard) = state().catalog.write() {
        guard.models_dev.extend(rates);
    }
}

/// A recorded turn, for [`thread_prices`].
pub struct TurnPrices<'a> {
    pub id: &'a str,
    /// The provider it ran on (`None`: from before turns named one).
    pub provider: Option<&'a str>,
    /// The rates saved with it, by model.
    pub saved: Vec<(&'a str, ModelRate)>,
}

/// The rates to price a thread's usage with: each recorded turn's saved
/// rates, then today's rate for each model a recorded turn used without
/// one (from the turn's own provider), all scoped to their turn. Usage
/// outside recorded turns gets unscoped rates from `default_provider`,
/// except for a model some recorded turn found no rate for: an unscoped
/// rate would price that turn too.
pub fn thread_prices<'a>(
    default_provider: &str,
    turns: &[TurnPrices<'a>],
    used: impl IntoIterator<Item = Used<'a>>,
) -> Vec<ModelPriceEntry> {
    let Ok(catalog) = state().catalog.read() else {
        return Vec::new();
    };
    prices_in(&catalog, default_provider, turns, used)
}

fn prices_in<'a>(
    catalog: &Catalog,
    default_provider: &str,
    turns: &[TurnPrices<'a>],
    used: impl IntoIterator<Item = Used<'a>>,
) -> Vec<ModelPriceEntry> {
    let scoped = |turn: &str, model: &str, rate: ModelRate| ModelPriceEntry {
        turn_id: Some(turn.to_owned()),
        model: model.to_owned(),
        effective_from: None,
        rate,
    };
    let mut out = Vec::new();
    for turn in turns {
        for (model, rate) in &turn.saved {
            if rate.is_valid() {
                out.push(scoped(turn.id, model, *rate));
            }
        }
    }
    let by_id: HashMap<&str, &TurnPrices<'_>> = turns.iter().map(|t| (t.id, t)).collect();
    // Each model's requests per recorded turn, and outside recorded turns,
    // in the order first used.
    type Group<'a> = (Option<&'a str>, &'a str, Vec<Tokens>);
    let mut groups: Vec<Group<'a>> = Vec::new();
    let mut index: HashMap<(Option<&str>, String), usize> = HashMap::new();
    for (turn_id, model, tokens) in used {
        if model.is_empty() {
            continue;
        }
        let turn_id = turn_id.filter(|id| by_id.contains_key(id));
        let ix = *index.entry((turn_id, model.to_ascii_lowercase())).or_insert_with(|| {
            groups.push((turn_id, model, Vec::new()));
            groups.len() - 1
        });
        if let Some(tokens) = tokens
            && let Some(group) = groups.get_mut(ix)
        {
            group.2.push(tokens);
        }
    }
    let mut unpriced: HashSet<String> = HashSet::new();
    let mut legacy: Vec<&Group<'a>> = Vec::new();
    for group in &groups {
        let (turn_id, model, requests) = group;
        let Some(turn) = turn_id.and_then(|id| by_id.get(id)) else {
            legacy.push(group);
            continue;
        };
        if turn.saved.iter().any(|(m, r)| m.eq_ignore_ascii_case(model) && r.is_valid()) {
            continue;
        }
        match catalog.rate(turn.provider.unwrap_or(default_provider), model) {
            Some(priced) => out.push(scoped(turn.id, model, priced.for_requests(requests))),
            None => {
                unpriced.insert(model.to_ascii_lowercase());
            }
        }
    }
    for (_, model, requests) in legacy {
        if unpriced.contains(&model.to_ascii_lowercase()) {
            continue;
        }
        if let Some(priced) = catalog.rate(default_provider, model) {
            out.push(ModelPriceEntry {
                turn_id: None,
                model: (*model).to_owned(),
                effective_from: None,
                rate: priced.for_requests(requests),
            });
        }
    }
    out
}

type ModelsDev = HashMap<String, HashMap<String, Priced>>;

fn load_models_dev(dir: &Path) -> (ModelsDev, String) {
    let Some(text) = read_opt_file(&dir.join(CACHE_DIR).join(BASE_CACHE), MAX_BASE_BYTES) else {
        return (HashMap::new(), String::new());
    };
    match parse_models_dev(&text) {
        Ok(rates) => (rates, compute_fingerprint(&[&text])),
        Err(err) => {
            log!("[pricing] ignoring invalid cached {BASE_CACHE}: {err:#}");
            (HashMap::new(), String::new())
        }
    }
}

/// Fetch models.dev if the cached copy is a day old: its rates and
/// fingerprint when they changed.
fn refresh_models_dev(dir: &Path) -> Option<(ModelsDev, String)> {
    let cache_dir = dir.join(CACHE_DIR);
    let url = std::env::var("HAL_PRICING_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned());
    match fetch_cached(
        &url,
        &cache_dir.join(BASE_CACHE),
        &cache_dir.join(BASE_META),
        MAX_BASE_BYTES,
        |text| parse_models_dev(text).map(|_| ()),
    ) {
        Ok(true) => Some(load_models_dev(dir)),
        Ok(false) => None,
        Err(err) => {
            log!("[pricing] models.dev refresh skipped: {err:#}");
            None
        }
    }
}

fn read_opt_file(path: &Path, max_bytes: usize) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    fs::read_to_string(path).ok()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CacheMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(default)]
    fetched_at: u64,
}

fn fetch_cached(
    url: &str,
    data_path: &Path,
    meta_path: &Path,
    max_bytes: usize,
    validate: impl Fn(&str) -> Result<()>,
) -> Result<bool> {
    let now = store::now_unix();
    let meta: CacheMeta = fs::read_to_string(meta_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let force_now = std::env::var("HAL_PRICING_BASE_URL").is_ok();
    if !force_now
        && data_path.is_file()
        && now.saturating_sub(meta.fetched_at) < REFRESH_INTERVAL.as_secs()
    {
        return Ok(false);
    }

    let agent = Agent::new_with_config(
        Config::builder()
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false)
            .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
            .build(),
    );
    let mut req = agent.get(url).header("User-Agent", "Halicarnassus");
    if let Some(etag) = meta.etag.as_deref().filter(|_| data_path.is_file()) {
        req = req.header("If-None-Match", etag);
    }
    let mut resp = req.call().with_context(|| format!("fetching {url}"))?;
    let status = resp.status().as_u16();
    if status == 304 {
        if let Err(err) =
            write_json_atomic(meta_path, &CacheMeta { etag: meta.etag, fetched_at: now })
        {
            log!("[pricing] cache meta write failed: {err:#}");
        }
        return Ok(false);
    }
    if !(200..300).contains(&status) {
        bail!("HTTP {status} from {url}");
    }
    let etag =
        resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_owned).or(meta.etag);
    let mut buf = Vec::new();
    let mut reader = resp.body_mut().as_reader().take((max_bytes as u64).saturating_add(1));
    reader.read_to_end(&mut buf).with_context(|| format!("reading the response from {url}"))?;
    if buf.len() > max_bytes {
        bail!("response from {url} exceeded {max_bytes} bytes");
    }
    let text = String::from_utf8(buf).context("pricing payload is not UTF-8")?;
    validate(&text).with_context(|| format!("validating pricing payload from {url}"))?;
    write_bytes_atomic(data_path, text.as_bytes())?;
    if let Err(err) = write_json_atomic(meta_path, &CacheMeta { etag, fetched_at: now }) {
        log!("[pricing] cache meta write failed: {err:#}");
    }
    Ok(true)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    write_bytes_atomic(path, &bytes)
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("pricing");
    let tmp = path.with_file_name(format!("{name}.tmp.{}", std::process::id()));
    fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("renaming {} to {}", tmp.display(), path.display()))?;
    Ok(())
}

fn parse_models_dev(text: &str) -> Result<ModelsDev> {
    let root: Value = serde_json::from_str(text).context("parsing models.dev JSON")?;
    let vendors = root
        .get("providers")
        .and_then(Value::as_object)
        .or_else(|| root.as_object())
        .context("expected object in models.dev JSON")?;
    let mut out: ModelsDev = HashMap::new();
    for (vendor, val) in vendors {
        let Some(models) = val.get("models").and_then(Value::as_object) else {
            continue;
        };
        let rates = out.entry(vendor.to_ascii_lowercase()).or_default();
        for (model, val) in models {
            let Some(cost) = val.get("cost").and_then(Value::as_object) else {
                continue;
            };
            let (Some(input_per_m), Some(output_per_m)) = (
                cost.get("input").and_then(Value::as_f64),
                cost.get("output").and_then(Value::as_f64),
            ) else {
                continue;
            };
            let rate = ModelRate {
                input_per_m,
                output_per_m,
                cache_read_per_m: cost.get("cache_read").and_then(Value::as_f64),
                cache_write_5m_per_m: cost.get("cache_write").and_then(Value::as_f64),
                cache_write_1h_per_m: cost.get("cache_write_1h").and_then(Value::as_f64),
            };
            if rate.is_valid() && !model.is_empty() {
                let long = long_context(cost, &rate);
                rates.insert(model.to_ascii_lowercase(), Priced { base: rate, long });
            }
        }
    }
    Ok(out)
}

/// A models.dev `cost`'s long-context rate: the smallest valid `context`
/// entry in `tiers`, else `context_over_200k` (above 200K tokens). An entry
/// without input and output rates, or with a bad size, is skipped. A cache
/// rate the tier doesn't name is the base rate's.
fn long_context(cost: &serde_json::Map<String, Value>, base: &ModelRate) -> Option<LongContext> {
    let tier_rate = |tier: &Value| {
        let rate = |key: &str| tier.get(key).and_then(Value::as_f64);
        let rate = ModelRate {
            input_per_m: rate("input")?,
            output_per_m: rate("output")?,
            cache_read_per_m: rate("cache_read").or(base.cache_read_per_m),
            cache_write_5m_per_m: rate("cache_write").or(base.cache_write_5m_per_m),
            cache_write_1h_per_m: rate("cache_write_1h").or(base.cache_write_1h_per_m),
        };
        rate.is_valid().then_some(rate)
    };
    let tiered = cost
        .get("tiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let tier = entry.get("tier")?;
            if tier.get("type").and_then(Value::as_str) != Some("context") {
                return None;
            }
            let above = tier.get("size").and_then(Value::as_u64).filter(|s| *s > 0)?;
            Some(LongContext { above, rate: tier_rate(entry)? })
        })
        .min_by_key(|tier| tier.above);
    tiered.or_else(|| {
        let rate = tier_rate(cost.get("context_over_200k")?)?;
        Some(LongContext { above: 200_000, rate })
    })
}

fn compute_fingerprint(parts: &[&str]) -> String {
    // Two independent 64-bit FNV-1a passes -> 128-bit hex digest (zero deps).
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for part in std::iter::once("pricing-v3").chain(parts.iter().copied()) {
        for &byte in part.as_bytes() {
            h1 ^= u64::from(byte);
            h1 = h1.wrapping_mul(PRIME);
            h2 = h2.wrapping_mul(PRIME) ^ u64::from(byte);
        }
        h1 ^= 0xff;
        h1 = h1.wrapping_mul(PRIME);
        h2 = h2.wrapping_mul(PRIME) ^ 0xff;
    }
    format!("{h1:016x}{h2:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::protocol::{ProviderInfo, Rate};

    fn price(model: &str, variants: &[&str], input: f64) -> ModelPrice {
        ModelPrice {
            model: model.into(),
            rate: Rate { input_per_m: input, output_per_m: input * 4., ..Default::default() },
            variants: variants.iter().map(|v| (*v).to_owned()).collect(),
        }
    }

    fn catalog(tables: &[(&str, Table)], models_dev: Option<&str>) -> Catalog {
        Catalog {
            tables: tables.iter().map(|(id, t)| ((*id).to_owned(), t.clone())).collect(),
            models_dev: models_dev.map(|s| parse_models_dev(s).unwrap()).unwrap_or_default(),
            models_dev_hash: String::new(),
        }
    }

    fn codex() -> Table {
        Table {
            prices: vec![
                price("gpt-5.3-codex", &[], 1.75),
                price("gpt-5.1-codex", &["gpt-5.1"], 1.25),
                price("gpt-4.1", &[], 2.0),
            ],
            models_dev: vec!["openai".into()],
        }
    }

    const MODELS_DEV: &str = r#"{
        "openai": {"models": {"gpt-4.1-mini": {"cost": {"input": 0.4, "output": 1.6, "cache_read": 0.1}}}},
        "anthropic": {"models": {"claude-opus-9": {"cost": {"input": 9.0, "output": 45.0}}}}
    }"#;

    fn input(c: &Catalog, provider: &str, model: &str) -> Option<f64> {
        c.rate(provider, model).map(|r| r.base.input_per_m)
    }

    #[test]
    fn matches_exact_ids_variants_and_recognized_suffixes_only() {
        let c = catalog(&[("hal.codex", codex())], None);
        assert_eq!(input(&c, "hal.codex", "gpt-5.3-codex"), Some(1.75));
        assert_eq!(input(&c, "hal.codex", "GPT-5.3-Codex"), Some(1.75));
        assert_eq!(input(&c, "hal.codex", "gpt-5.1"), Some(1.25));
        // A date, an effort level, or both.
        assert_eq!(input(&c, "hal.codex", "gpt-5.3-codex-20260514"), Some(1.75));
        assert_eq!(input(&c, "hal.codex", "gpt-5.3-codex-2026-05-14"), Some(1.75));
        assert_eq!(input(&c, "hal.codex", "gpt-5.3-codex-high"), Some(1.75));
        assert_eq!(input(&c, "hal.codex", "gpt-5.3-codex-20260514-low"), Some(1.75));
        // A sibling isn't a suffix: no rate rather than a wrong one.
        assert_eq!(input(&c, "hal.codex", "gpt-4.1-mini"), None);
        assert_eq!(input(&c, "hal.codex", "gpt-5.3-codex-spark"), None);
        // Another provider, or one that announced nothing, prices nothing.
        assert_eq!(input(&c, "hal.antigravity", "gpt-5.3-codex"), None);
        assert_eq!(input(&c, "hal.codex", ""), None);
    }

    #[test]
    fn models_dev_fills_in_only_under_the_providers_vendors() {
        let claude = Table { prices: Vec::new(), models_dev: vec!["anthropic".into()] };
        let c = catalog(&[("hal.codex", codex()), ("hal.claude", claude)], Some(MODELS_DEV));
        assert_eq!(input(&c, "hal.codex", "gpt-4.1-mini"), Some(0.4));
        assert_eq!(input(&c, "hal.claude", "claude-opus-9-20261101"), Some(9.0));
        // Not under its vendors: OpenAI's model isn't Claude's.
        assert_eq!(input(&c, "hal.claude", "gpt-4.1-mini"), None);
        // The announced price wins over models.dev.
        let mut cheap = codex();
        cheap.prices.push(price("gpt-4.1-mini", &[], 0.2));
        let c = catalog(&[("hal.codex", cheap)], Some(MODELS_DEV));
        assert_eq!(input(&c, "hal.codex", "gpt-4.1-mini"), Some(0.2));
    }

    fn saved(input: f64) -> ModelRate {
        ModelRate { input_per_m: input, output_per_m: 1., ..Default::default() }
    }

    #[test]
    fn saved_rates_win_and_turns_price_by_their_own_provider() {
        let c = catalog(&[("hal.codex", codex()), ("hal.other", Table::default())], None);
        let turns = [
            TurnPrices {
                id: "t1",
                provider: Some("hal.codex"),
                saved: vec![("gpt-5.3-codex", saved(0.5))],
            },
            TurnPrices { id: "t2", provider: Some("hal.codex"), saved: Vec::new() },
            // Handed over: same model, a provider without a price.
            TurnPrices { id: "t3", provider: Some("hal.other"), saved: Vec::new() },
        ];
        let used = [
            (Some("t1"), "gpt-5.3-codex", None),
            (Some("t2"), "gpt-5.3-codex", None),
            (Some("t3"), "gpt-5.3-codex", None),
        ];
        let out = prices_in(&c, "hal.other", &turns, used);
        let of = |turn: &str| {
            out.iter().find(|e| e.turn_id.as_deref() == Some(turn)).map(|e| e.rate.input_per_m)
        };
        assert_eq!(of("t1"), Some(0.5), "saved, not today's 1.75");
        assert_eq!(of("t2"), Some(1.75), "no saved rate: today's, from its provider");
        assert_eq!(of("t3"), None);
        assert_eq!(out.len(), 2, "{out:?}");
    }

    #[test]
    fn usage_outside_recorded_turns_is_priced_unscoped_without_leaking() {
        let c = catalog(&[("hal.codex", codex()), ("hal.other", Table::default())], None);
        // Legacy usage (no recorded turn) on the thread's provider.
        let out = prices_in(
            &c,
            "hal.codex",
            &[],
            [(None, "gpt-5.3-codex", None), (None, "gpt-4.1-mini", None)],
        );
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].turn_id, None);
        assert_eq!(out[0].model, "gpt-5.3-codex");
        // A recorded turn found no rate for the model: no unscoped rate for it,
        // which the reconciler would apply to that turn too.
        let turns = [TurnPrices { id: "t1", provider: Some("hal.other"), saved: Vec::new() }];
        let out = prices_in(
            &c,
            "hal.codex",
            &turns,
            [(Some("t1"), "gpt-5.3-codex", None), (None, "gpt-5.3-codex", None)],
        );
        assert!(out.is_empty(), "{out:?}");
        // Nothing priced at all: nothing, so no cost rather than a wrong one.
        assert!(
            prices_in(&Catalog::default(), "hal.codex", &[], [(None, "gpt-5.3-codex", None)])
                .is_empty()
        );
    }

    #[test]
    fn a_provider_that_announces_no_prices_still_parses() {
        let old: ProviderInfo = serde_json::from_str(r#"{"name": "Old", "models": []}"#).unwrap();
        assert!(old.prices.is_empty() && old.models_dev.is_empty());
        // The SDK writes missing cache rates and variants as null and [].
        let sdk: ProviderInfo = serde_json::from_str(
            r#"{"name": "New", "models_dev": ["openai"], "prices": [{"model": "m", "variants": [],
                "rate": {"input_per_m": 1.0, "output_per_m": 2.0, "cache_read_per_m": null,
                         "cache_write_5m_per_m": null, "cache_write_1h_per_m": 0.5}}]}"#,
        )
        .unwrap();
        assert_eq!(sdk.prices[0].rate.cache_write_1h_per_m, Some(0.5));
        assert_eq!(sdk.prices[0].rate.cache_read_per_m, None);
    }

    #[test]
    fn a_cold_launch_prices_from_the_saved_tables_alone() {
        let dir = std::env::temp_dir().join(format!("hal-pricing-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join(CACHE_DIR)).unwrap();
        // Neither a saved table nor models.dev: nothing is priced.
        assert_eq!(input(&load(&dir), "hal.codex", "gpt-5.3-codex"), None);
        // Saved by an earlier launch; the plugin is off or not loaded yet.
        let tables = BTreeMap::from([("hal.codex".to_owned(), codex())]);
        write_json_atomic(&dir.join(TABLES_FILE), &tables).unwrap();
        fs::write(dir.join(CACHE_DIR).join(BASE_CACHE), MODELS_DEV).unwrap();
        let c = load(&dir);
        assert_eq!(input(&c, "hal.codex", "gpt-5.3-codex"), Some(1.75));
        assert_eq!(input(&c, "hal.codex", "gpt-4.1-mini"), Some(0.4));
        // A broken file is ignored, not fatal.
        fs::write(dir.join(TABLES_FILE), "not json").unwrap();
        assert_eq!(input(&load(&dir), "hal.codex", "gpt-5.3-codex"), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_fingerprint_follows_tables_and_models_dev() {
        let a = catalog(&[("hal.codex", codex())], None);
        let mut b = a.clone();
        assert_eq!(a.fingerprint(), b.fingerprint());
        b.tables.get_mut("hal.codex").unwrap().prices[0].rate.input_per_m = 9.;
        assert_ne!(a.fingerprint(), b.fingerprint());
        let mut c = a.clone();
        c.models_dev_hash = "x".into();
        assert_ne!(a.fingerprint(), c.fingerprint());
    }

    const TIERED: &str = r#"{"openai": {"models": {
        "gpt-long": {"cost": {"input": 2, "output": 10, "cache_read": 0.2, "cache_write": 2.5,
            "tiers": [{"input": 4, "output": 15, "cache_read": 0.4, "cache_write": 5,
                       "tier": {"type": "context", "size": 1000}}],
            "context_over_200k": {"input": 9, "output": 99}}},
        "gpt-over200k": {"cost": {"input": 1, "output": 2,
            "context_over_200k": {"input": 3, "output": 4}}},
        "gpt-no-cache-tier": {"cost": {"input": 2, "output": 10, "cache_read": 0.2,
            "tiers": [{"input": 4, "output": 15, "tier": {"type": "context", "size": 1000}}]}},
        "gpt-bad-tiers": {"cost": {"input": 2, "output": 10, "tiers": [
            {"output": 15, "tier": {"type": "context", "size": 1000}},
            {"input": 4, "output": 15, "tier": {"type": "context", "size": "big"}},
            {"input": 4, "output": 15, "tier": {"type": "batch", "size": 10}},
            {"input": -4, "output": 15, "tier": {"type": "context", "size": 10}},
            "junk",
            {"input": 6, "output": 18, "tier": {"type": "context", "size": 5000}}]}},
        "gpt-tiers-not-a-list": {"cost": {"input": 2, "output": 10, "tiers": {"size": 3}}},
        "gpt-flat": {"cost": {"input": 2, "output": 10}}
    }}}"#;

    fn tiered() -> Catalog {
        let table = Table { prices: Vec::new(), models_dev: vec!["openai".into()] };
        catalog(&[("hal.codex", table)], Some(TIERED))
    }

    /// One request whose prompt is `prompt` tokens (`read` of them cached).
    fn req(prompt: u64, read: u64, output: u64) -> Tokens {
        Tokens { input: prompt - read, read, output, ..Default::default() }
    }

    fn cost(rate: ModelRate, requests: &[Tokens]) -> f64 {
        requests.iter().map(|t| rate.cost(t)).sum()
    }

    #[test]
    fn a_request_above_the_tier_is_priced_at_the_long_rate_in_whole() {
        let c = tiered();
        let p = c.rate("hal.codex", "gpt-long").unwrap();
        let long = p.long.expect("the tiers entry, not context_over_200k");
        assert_eq!(long.above, 1000);
        assert_eq!((long.rate.input_per_m, long.rate.cache_read_per_m), (4., Some(0.4)));
        // Just below and at the size: the base rate, unchanged.
        assert_eq!(p.for_requests(&[req(999, 500, 10)]), p.base);
        assert_eq!(p.for_requests(&[req(1000, 500, 10)]), p.base);
        // Just above: every token of the request at the long rate.
        assert_eq!(p.for_requests(&[req(1001, 500, 10)]), long.rate);
        // Cache writes count toward the prompt.
        let writes = Tokens { input: 600, w5m: 401, ..Default::default() };
        assert_eq!(p.for_requests(&[writes]), long.rate);
        // No requests (a summary-only turn): the base rate.
        assert_eq!(p.for_requests(&[]), p.base);
    }

    #[test]
    fn a_turn_with_requests_on_both_sides_costs_their_exact_sum() {
        let p = tiered().rate("hal.codex", "gpt-long").unwrap();
        let long = p.long.unwrap().rate;
        let requests = [req(600, 0, 10), req(1500, 1000, 20), req(900, 800, 5)];
        let rate = p.for_requests(&requests);
        let exact = p.base.cost(&requests[0]) + long.cost(&requests[1]) + p.base.cost(&requests[2]);
        let mut total = Tokens::default();
        requests.iter().for_each(|t| total.add(t));
        assert!((rate.cost(&total) - exact).abs() < 1e-12, "{} vs {exact}", rate.cost(&total));
        assert!((cost(rate, &requests) - exact).abs() < 1e-12);
        assert!(rate.is_valid());
    }

    #[test]
    fn a_model_without_tiers_prices_as_before() {
        let c = tiered();
        let flat = c.rate("hal.codex", "gpt-flat").unwrap();
        assert_eq!(flat.long, None);
        assert_eq!(flat.for_requests(&[req(5_000_000, 0, 1)]), flat.base);
        // An announced price has no tier.
        let c = catalog(&[("hal.codex", codex())], None);
        let p = c.rate("hal.codex", "gpt-5.3-codex").unwrap();
        assert_eq!(p.for_requests(&[req(5_000_000, 0, 1)]), p.base);
    }

    #[test]
    fn tier_gaps_and_malformed_tiers_fall_back() {
        let c = tiered();
        // Only context_over_200k: above 200K.
        let p = c.rate("hal.codex", "gpt-over200k").unwrap().long.unwrap();
        assert_eq!((p.above, p.rate.input_per_m, p.rate.output_per_m), (200_000, 3., 4.));
        // A cache rate the tier doesn't name is the base's.
        let p = c.rate("hal.codex", "gpt-no-cache-tier").unwrap().long.unwrap();
        assert_eq!(p.rate.cache_read_per_m, Some(0.2));
        // Broken entries are skipped; the one valid tier is used.
        let p = c.rate("hal.codex", "gpt-bad-tiers").unwrap().long.unwrap();
        assert_eq!((p.above, p.rate.input_per_m), (5000, 6.));
        // Tiers that aren't a list: the model still prices, without a tier.
        let p = c.rate("hal.codex", "gpt-tiers-not-a-list").unwrap();
        assert_eq!((p.base.input_per_m, p.long), (2., None));
    }

    #[test]
    fn turns_get_their_own_requests_tier_and_summaries_the_base() {
        let c = tiered();
        let turns = [
            TurnPrices { id: "short", provider: Some("hal.codex"), saved: Vec::new() },
            TurnPrices { id: "long", provider: Some("hal.codex"), saved: Vec::new() },
            TurnPrices { id: "summary", provider: Some("hal.codex"), saved: Vec::new() },
        ];
        let used = [
            (Some("short"), "gpt-long", Some(req(800, 0, 1))),
            (Some("long"), "gpt-long", Some(req(800, 0, 1))),
            (Some("long"), "GPT-Long", Some(req(2000, 0, 1))),
            (Some("summary"), "gpt-long", None),
            // Outside recorded turns: one unscoped rate over all of them.
            (None, "gpt-long", Some(req(2000, 0, 1))),
            (Some("gone"), "gpt-long", Some(req(2000, 0, 1))),
        ];
        let out = prices_in(&c, "hal.codex", &turns, used);
        let of = |turn: Option<&str>| {
            out.iter().find(|e| e.turn_id.as_deref() == turn).map(|e| e.rate.input_per_m)
        };
        assert_eq!(of(Some("short")), Some(2.));
        let blended = of(Some("long")).unwrap();
        assert!((blended - (800. * 2. + 2000. * 4.) / 2800.).abs() < 1e-12, "{blended}");
        assert_eq!(of(Some("summary")), Some(2.));
        assert_eq!(of(None), Some(4.));
        assert_eq!(out.len(), 4, "{out:?}");
    }
}
