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
    turn_usage::{ModelPriceEntry, ModelRate},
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

/// Every price source: announced tables by provider id, and models.dev's
/// rates by vendor, then by lowercase model id.
#[derive(Clone, Debug, Default)]
struct Catalog {
    tables: BTreeMap<String, Table>,
    models_dev: HashMap<String, HashMap<String, ModelRate>>,
    /// Fingerprint of the models.dev text the rates came from.
    models_dev_hash: String,
}

impl Catalog {
    /// `model`'s rate on `provider`: its table (exact id or variant, then
    /// without a date or effort suffix), then models.dev under its vendors.
    fn rate(&self, provider: &str, model: &str) -> Option<ModelRate> {
        let table = self.tables.get(provider)?;
        let candidates = candidates(model);
        let announced = candidates.iter().find_map(|cand| {
            table.prices.iter().find_map(|p| {
                let hit = p.model.eq_ignore_ascii_case(cand)
                    || p.variants.iter().any(|v| v.eq_ignore_ascii_case(cand));
                hit.then(|| ModelRate::from(p.rate))
            })
        });
        announced
            .or_else(|| {
                table.models_dev.iter().find_map(|vendor| {
                    let rates = self.models_dev.get(&vendor.to_ascii_lowercase())?;
                    candidates.iter().find_map(|cand| rates.get(cand).copied())
                })
            })
            .filter(ModelRate::is_valid)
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

/// `model`'s rate on `provider` now, if anything prices it.
pub fn rate_for(provider: &str, model: &str) -> Option<ModelRate> {
    state().catalog.read().ok().and_then(|c| c.rate(provider, model))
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
    used: impl IntoIterator<Item = (Option<&'a str>, &'a str)>,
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
    used: impl IntoIterator<Item = (Option<&'a str>, &'a str)>,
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
    let mut seen: HashSet<(Option<&str>, String)> = HashSet::new();
    let mut unpriced: HashSet<String> = HashSet::new();
    let mut legacy: Vec<&str> = Vec::new();
    for (turn_id, model) in used {
        if model.is_empty() || !seen.insert((turn_id, model.to_ascii_lowercase())) {
            continue;
        }
        match turn_id.and_then(|id| by_id.get(id)) {
            Some(turn) => {
                if turn.saved.iter().any(|(m, r)| m.eq_ignore_ascii_case(model) && r.is_valid()) {
                    continue;
                }
                match catalog.rate(turn.provider.unwrap_or(default_provider), model) {
                    Some(rate) => out.push(scoped(turn.id, model, rate)),
                    None => {
                        unpriced.insert(model.to_ascii_lowercase());
                    }
                }
            }
            None => legacy.push(model),
        }
    }
    for model in legacy {
        if unpriced.contains(&model.to_ascii_lowercase()) {
            continue;
        }
        if let Some(rate) = catalog.rate(default_provider, model) {
            out.push(ModelPriceEntry {
                turn_id: None,
                model: model.to_owned(),
                effective_from: None,
                rate,
            });
        }
    }
    out
}

type ModelsDev = HashMap<String, HashMap<String, ModelRate>>;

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
                rates.insert(model.to_ascii_lowercase(), rate);
            }
        }
    }
    Ok(out)
}

fn compute_fingerprint(parts: &[&str]) -> String {
    // Two independent 64-bit FNV-1a passes -> 128-bit hex digest (zero deps).
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for part in std::iter::once("pricing-v2").chain(parts.iter().copied()) {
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
        c.rate(provider, model).map(|r| r.input_per_m)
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
            (Some("t1"), "gpt-5.3-codex"),
            (Some("t2"), "gpt-5.3-codex"),
            (Some("t3"), "gpt-5.3-codex"),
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
        let out =
            prices_in(&c, "hal.codex", &[], [(None, "gpt-5.3-codex"), (None, "gpt-4.1-mini")]);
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
            [(Some("t1"), "gpt-5.3-codex"), (None, "gpt-5.3-codex")],
        );
        assert!(out.is_empty(), "{out:?}");
        // Nothing priced at all: nothing, so no cost rather than a wrong one.
        assert!(
            prices_in(&Catalog::default(), "hal.codex", &[], [(None, "gpt-5.3-codex")]).is_empty()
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
}
