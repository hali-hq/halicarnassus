//! Layered model pricing catalog for API-equivalent USD estimates.
//!
//! Resolves per-million-token USD rates for providers that do not emit native
//! billing (such as Codex and Antigravity) without hardcoding prices into the
//! binary:
//!
//! 1. Local user overrides: `<data_dir>/pricing-overrides.json` (watched via
//!    [`crate::watcher`] so edits apply immediately without polling).
//! 2. Remote curated overlay: `<HAL_RELEASE_REPO>/main/pricing.json` cached in
//!    `<data_dir>/pricing-cache/curated.json` with ETag revalidation.
//! 3. Bundled offline fallback: `pricing.json` compiled into the binary.
//! 4. Community base catalog: `https://models.dev/api.json` cached in
//!    `<data_dir>/pricing-cache/models-dev.json` with ETag revalidation.
//!
//! Both `turn_usage` SQL reconciliation (`src/store/database.rs`) and the
//! `hal.usage` plugin (`src/plugins/host_api.rs`) read from this single
//! in-memory catalog so SQL totals and Usage panel totals always agree.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        OnceLock, RwLock,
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
    plugins::{
        interests::{self, Change},
        runtime::wit::hal::plugin::host::Topic,
    },
    store,
    turn_usage::{ModelPriceEntry, ModelRate},
    watcher::{self, Scope},
};

/// Bundled curated pricing fallback, used offline or before the first refresh.
const BUNDLED_CURATED_JSON: &str = include_str!("../pricing.json");
const DEFAULT_BASE_URL: &str = "https://models.dev/api.json";
const REPO: &str = env!("HAL_RELEASE_REPO");
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);
const REFRESH_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_BASE_BYTES: usize = 16 * 1024 * 1024;
const MAX_OVERLAY_BYTES: usize = 1024 * 1024;
const OVERRIDES_FILE: &str = "pricing-overrides.json";
const CACHE_DIR: &str = "pricing-cache";
const CURATED_CACHE: &str = "curated.json";
const CURATED_META: &str = "curated.meta.json";
const BASE_CACHE: &str = "models-dev.json";
const BASE_META: &str = "models-dev.meta.json";

/// First-party providers in `models.dev` preferred ahead of resellers/gateways
/// when resolving cross-provider model IDs.
const PREFERRED_PROVIDERS: [&str; 8] =
    ["openai", "anthropic", "google", "google-vertex", "xai", "deepseek", "mistral", "meta"];

#[derive(Clone, Debug)]
struct CatalogEntry {
    provider: Option<String>,
    model: String,
    aliases: Vec<String>,
    effective_from: Option<u64>,
    rate: ModelRate,
    /// Lower rank wins when multiple cross-provider entries share a model ID.
    provider_rank: u8,
}

#[derive(Clone, Debug, Default)]
struct CatalogLayer {
    entries: Vec<CatalogEntry>,
    by_model: HashMap<String, Vec<usize>>,
    wildcards: Vec<usize>,
}

impl CatalogLayer {
    fn push(&mut self, entry: CatalogEntry) {
        if !entry.rate.is_valid() || entry.model.is_empty() {
            return;
        }
        let ix = self.entries.len();
        self.by_model.entry(entry.model.clone()).or_default().push(ix);
        let mut has_wildcard = false;
        for alias in &entry.aliases {
            if alias.ends_with('*') {
                has_wildcard = true;
            } else if !alias.is_empty() {
                self.by_model.entry(alias.clone()).or_default().push(ix);
            }
        }
        if has_wildcard {
            self.wildcards.push(ix);
        }
        self.entries.push(entry);
    }

    fn match_entries(&self, canon_provider: &str, candidates: &[String]) -> Vec<&CatalogEntry> {
        // 1. Exact candidate match (model name or exact alias): provider-scoped first, then any.
        for cand in candidates {
            if let Some(indices) = self.by_model.get(cand) {
                let scoped: Vec<&CatalogEntry> = indices
                    .iter()
                    .map(|&i| &self.entries[i])
                    .filter(|e| e.provider.as_deref() == Some(canon_provider))
                    .collect();
                if !scoped.is_empty() {
                    return scoped;
                }
                let any: Vec<&CatalogEntry> = indices.iter().map(|&i| &self.entries[i]).collect();
                if !any.is_empty() {
                    return pick_best_provider_rank(any);
                }
            }
        }
        // 2. Prefix glob aliases (`model-*`), longest prefix first.
        for cand in candidates {
            let mut best_scoped: Option<(usize, Vec<&CatalogEntry>)> = None;
            let mut best_any: Option<(usize, Vec<&CatalogEntry>)> = None;
            for &ix in &self.wildcards {
                let entry = &self.entries[ix];
                let Some(prefix_len) = longest_matching_prefix(&entry.aliases, cand) else {
                    continue;
                };
                if entry.provider.as_deref() == Some(canon_provider) {
                    record_best(&mut best_scoped, prefix_len, entry);
                } else if entry.provider.is_none() {
                    record_best(&mut best_any, prefix_len, entry);
                }
            }
            if let Some((_, entries)) = best_scoped {
                return entries;
            }
            if let Some((_, entries)) = best_any {
                return entries;
            }
        }
        Vec::new()
    }
}

fn pick_best_provider_rank(entries: Vec<&CatalogEntry>) -> Vec<&CatalogEntry> {
    let min_rank = entries.iter().map(|e| e.provider_rank).min().unwrap_or(u8::MAX);
    entries.into_iter().filter(|e| e.provider_rank == min_rank).collect()
}

fn longest_matching_prefix(aliases: &[String], candidate: &str) -> Option<usize> {
    aliases
        .iter()
        .filter_map(|alias| alias.strip_suffix('*'))
        .filter(|prefix| !prefix.is_empty() && candidate.starts_with(*prefix))
        .map(str::len)
        .max()
}

fn record_best<'a>(
    slot: &mut Option<(usize, Vec<&'a CatalogEntry>)>,
    prefix_len: usize,
    entry: &'a CatalogEntry,
) {
    match slot {
        Some((best, list)) if prefix_len > *best => *slot = Some((prefix_len, vec![entry])),
        Some((best, list)) if prefix_len == *best => list.push(entry),
        None => *slot = Some((prefix_len, vec![entry])),
        _ => {}
    }
}

/// Complete layered pricing catalog: local overrides > remote curated >
/// bundled curated > `models.dev` base.
#[derive(Clone, Debug, Default)]
pub struct PricingCatalog {
    local_overrides: CatalogLayer,
    remote_curated: CatalogLayer,
    bundled_curated: CatalogLayer,
    models_dev: CatalogLayer,
    fingerprint: String,
}

impl PricingCatalog {
    fn from_sources(
        local_overrides: Option<&str>,
        remote_curated: Option<&str>,
        bundled_curated: &str,
        models_dev: Option<&str>,
    ) -> Self {
        let local_layer = local_overrides
            .and_then(|s| match parse_curated(s) {
                Ok(layer) => Some(layer),
                Err(err) => {
                    log!("[pricing] ignoring invalid {OVERRIDES_FILE}: {err:#}");
                    None
                }
            })
            .unwrap_or_default();
        let remote_layer = remote_curated
            .and_then(|s| match parse_curated(s) {
                Ok(layer) => Some(layer),
                Err(err) => {
                    log!("[pricing] ignoring invalid cached {CURATED_CACHE}: {err:#}");
                    None
                }
            })
            .unwrap_or_default();
        let bundled_layer = parse_curated(bundled_curated).unwrap_or_default();
        let base_layer = models_dev
            .and_then(|s| match parse_models_dev(s) {
                Ok(layer) => Some(layer),
                Err(err) => {
                    log!("[pricing] ignoring invalid cached {BASE_CACHE}: {err:#}");
                    None
                }
            })
            .unwrap_or_default();
        let fingerprint = compute_fingerprint(
            local_overrides.unwrap_or(""),
            remote_curated.unwrap_or(""),
            bundled_curated,
            models_dev.unwrap_or(""),
        );
        Self {
            local_overrides: local_layer,
            remote_curated: remote_layer,
            bundled_curated: bundled_layer,
            models_dev: base_layer,
            fingerprint,
        }
    }

    /// Resolve all effective-dated catalog schedule entries for `(provider, model)`
    /// from the highest-priority layer that matches.
    pub fn schedules_for(&self, provider: &str, model: &str) -> Vec<ModelPriceEntry> {
        let candidates = model_candidates(model);
        if candidates.is_empty() {
            return Vec::new();
        }
        let canon_provider = canonical_provider(provider);
        for layer in
            [&self.local_overrides, &self.remote_curated, &self.bundled_curated, &self.models_dev]
        {
            let matched = layer.match_entries(&canon_provider, &candidates);
            if !matched.is_empty() {
                return matched
                    .into_iter()
                    .map(|e| ModelPriceEntry {
                        turn_id: None,
                        model: model.to_owned(),
                        effective_from: e.effective_from,
                        rate: e.rate,
                    })
                    .collect();
            }
        }
        Vec::new()
    }

    /// Look up the single effective rate for `(provider, model)` at `activity_at`.
    pub fn lookup(
        &self,
        provider: &str,
        model: &str,
        activity_at: Option<u64>,
    ) -> Option<ModelRate> {
        let schedules = self.schedules_for(provider, model);
        pick_effective_rate(&schedules, activity_at)
    }
}

fn pick_effective_rate(entries: &[ModelPriceEntry], activity_at: Option<u64>) -> Option<ModelRate> {
    let mut best_le: Option<(u64, ModelRate)> = None;
    let mut undated: Option<ModelRate> = None;
    let mut earliest: Option<(u64, ModelRate)> = None;
    let mut latest: Option<(u64, ModelRate)> = None;
    for e in entries {
        if !e.rate.is_valid() {
            continue;
        }
        match e.effective_from {
            None => {
                if undated.is_none() {
                    undated = Some(e.rate);
                }
            }
            Some(from) => {
                if earliest.is_none_or(|(cur, _)| from < cur) {
                    earliest = Some((from, e.rate));
                }
                if latest.is_none_or(|(cur, _)| from >= cur) {
                    latest = Some((from, e.rate));
                }
                if let Some(ts) = activity_at
                    && from <= ts
                    && best_le.is_none_or(|(cur, _)| from >= cur)
                {
                    best_le = Some((from, e.rate));
                }
            }
        }
    }
    if activity_at.is_some() {
        best_le.map(|(_, r)| r).or(undated).or_else(|| earliest.map(|(_, r)| r))
    } else {
        latest.map(|(_, r)| r).or(undated)
    }
}

struct GlobalPricing {
    catalog: RwLock<PricingCatalog>,
    revision: AtomicU64,
    data_dir: RwLock<Option<PathBuf>>,
}

static STATE: OnceLock<GlobalPricing> = OnceLock::new();

fn state() -> &'static GlobalPricing {
    STATE.get_or_init(|| GlobalPricing {
        catalog: RwLock::new(PricingCatalog::from_sources(None, None, BUNDLED_CURATED_JSON, None)),
        revision: AtomicU64::new(1),
        data_dir: RwLock::new(None),
    })
}

/// Initialize the pricing catalog synchronously from bundled data plus any
/// cached remote catalogs and local overrides in `dir`.
pub fn init(dir: &Path) {
    if let Ok(mut guard) = state().data_dir.write() {
        *guard = Some(dir.to_path_buf());
    }
    let catalog = load_from_disk(dir);
    replace_catalog(catalog);
}

/// Start background pricing services: initial DB backfill check, live file
/// watch on `<data_dir>/pricing-overrides.json`, and daily ETag-cached remote
/// refresh of `models.dev/api.json` + curated `pricing.json`.
pub fn start(cx: &mut App) {
    let dir = store::data_dir();
    if state().data_dir.read().ok().and_then(|g| g.clone()).is_none() {
        init(&dir);
    }

    // 1. Backfill any missing_price / estimated turns if the loaded catalog is
    //    newer than the database's stored pricing fingerprint.
    spawn_backfill(cx);

    // 2. Watch `<data_dir>/pricing-overrides.json` via FSEvents (zero polling).
    let overrides = dir.join(OVERRIDES_FILE);
    let dir_watch = dir.clone();
    if let Err(err) = watcher::watch(
        &overrides,
        Scope::Path,
        Rc::new(move |event, cx| {
            if let Err(err) = event {
                log!("[pricing] overrides watch failed: {err}");
                return;
            }
            let dir = dir_watch.clone();
            cx.spawn(async move |cx| {
                let changed = cx
                    .background_executor()
                    .spawn(async move {
                        let catalog = load_from_disk(&dir);
                        replace_catalog(catalog)
                    })
                    .await;
                if changed {
                    cx.update(|cx| {
                        interests::bump(Change::topic(Topic::Models), cx);
                        spawn_backfill(cx);
                    });
                }
            })
            .detach();
        }),
        cx,
    ) {
        log!("[pricing] couldn't watch {}: {err}", overrides.display());
    }

    // 3. Daily background refresh of remote catalogs (unless disabled for tests).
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
            let changed = cx.background_executor().spawn(async move { refresh_remote(&dir) }).await;
            if changed {
                cx.update(|cx| {
                    interests::bump(Change::topic(Topic::Models), cx);
                    spawn_backfill(cx);
                });
            }
            cx.background_executor().timer(REFRESH_INTERVAL).await;
        }
    })
    .detach();
}

fn spawn_backfill(cx: &mut App) {
    cx.spawn(async move |cx| {
        let updated = cx
            .background_executor()
            .spawn(async move { store::database::backfill_pricing() })
            .await;
        match updated {
            Ok(0) => {}
            Ok(n) => {
                log!("[pricing] backfilled {n} thread(s) with updated pricing");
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

fn replace_catalog(catalog: PricingCatalog) -> bool {
    let Ok(mut guard) = state().catalog.write() else {
        return false;
    };
    if guard.fingerprint == catalog.fingerprint {
        return false;
    }
    *guard = catalog;
    drop(guard);
    state().revision.fetch_add(1, Ordering::Relaxed);
    true
}

/// Current monotonic pricing revision (increments whenever remote catalogs or
/// local overrides change).
pub fn revision() -> u64 {
    state().revision.load(Ordering::Relaxed)
}

/// Fingerprint of the active merged pricing catalog.
pub fn fingerprint() -> String {
    state().catalog.read().map(|c| c.fingerprint.clone()).unwrap_or_default()
}

/// Look up the single effective rate for `(provider, model)` at `activity_at`.
pub fn lookup(provider: &str, model: &str, activity_at: Option<u64>) -> Option<ModelRate> {
    state().catalog.read().ok().and_then(|c| c.lookup(provider, model, activity_at))
}

/// Resolve all catalog schedules for the unique `models` referenced by a thread.
pub fn catalog_entries_for<'a>(
    provider: &str,
    models: impl IntoIterator<Item = &'a str>,
) -> Vec<ModelPriceEntry> {
    let Ok(catalog) = state().catalog.read() else {
        return Vec::new();
    };
    let mut seen: HashSet<&'a str> = HashSet::new();
    let mut out = Vec::new();
    for model in models {
        if model.is_empty() || !seen.insert(model) {
            continue;
        }
        out.extend(catalog.schedules_for(provider, model));
    }
    out
}

fn load_from_disk(dir: &Path) -> PricingCatalog {
    let cache = dir.join(CACHE_DIR);
    let local_overrides = read_opt_file(&dir.join(OVERRIDES_FILE), MAX_OVERLAY_BYTES);
    let remote_curated = read_opt_file(&cache.join(CURATED_CACHE), MAX_OVERLAY_BYTES);
    let models_dev = read_opt_file(&cache.join(BASE_CACHE), MAX_BASE_BYTES);
    PricingCatalog::from_sources(
        local_overrides.as_deref(),
        remote_curated.as_deref(),
        BUNDLED_CURATED_JSON,
        models_dev.as_deref(),
    )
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

fn refresh_remote(dir: &Path) -> bool {
    let cache_dir = dir.join(CACHE_DIR);
    let base_url = std::env::var("HAL_PRICING_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned());
    let overlay_url = std::env::var("HAL_PRICING_OVERLAY_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("https://raw.githubusercontent.com/{REPO}/main/pricing.json"));

    let mut any_updated = false;
    match fetch_cached(
        &base_url,
        &cache_dir.join(BASE_CACHE),
        &cache_dir.join(BASE_META),
        MAX_BASE_BYTES,
        |text| parse_models_dev(text).map(|_| ()),
    ) {
        Ok(updated) => any_updated |= updated,
        Err(err) => log!("[pricing] models.dev refresh skipped: {err:#}"),
    }
    match fetch_cached(
        &overlay_url,
        &cache_dir.join(CURATED_CACHE),
        &cache_dir.join(CURATED_META),
        MAX_OVERLAY_BYTES,
        |text| parse_curated(text).map(|_| ()),
    ) {
        Ok(updated) => any_updated |= updated,
        Err(err) => log!("[pricing] curated overlay refresh skipped: {err:#}"),
    }
    if any_updated {
        let catalog = load_from_disk(dir);
        return replace_catalog(catalog);
    }
    false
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
    let force_now = std::env::var("HAL_PRICING_BASE_URL").is_ok()
        || std::env::var("HAL_PRICING_OVERLAY_URL").is_ok();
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
    if url.starts_with("https://raw.githubusercontent.com/")
        && let Some(token) = github_env_token()
    {
        req = req.header("Authorization", &format!("Bearer {token}"));
    }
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
    reader.read_to_end(&mut buf)?;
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

fn github_env_token() -> Option<String> {
    std::env::var("GH_TOKEN")
        .or_else(|_| std::env::var("GITHUB_TOKEN"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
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

#[derive(Deserialize)]
struct CuratedFile {
    #[serde(default)]
    models: Vec<CuratedEntry>,
}

#[derive(Deserialize)]
struct CuratedEntry {
    #[serde(default)]
    provider: Option<String>,
    model: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    effective_from: Option<String>,
    #[serde(alias = "input")]
    input_per_m: f64,
    #[serde(alias = "output")]
    output_per_m: f64,
    #[serde(default, alias = "cache_read")]
    cache_read_per_m: Option<f64>,
    #[serde(default, alias = "cache_write")]
    cache_write_5m_per_m: Option<f64>,
    #[serde(default)]
    cache_write_1h_per_m: Option<f64>,
}

fn parse_curated(text: &str) -> Result<CatalogLayer> {
    let parsed: CuratedFile = serde_json::from_str(text).context("parsing curated pricing JSON")?;
    let mut layer = CatalogLayer::default();
    for item in parsed.models {
        let model = normalize_model_id(&item.model);
        if model.is_empty() {
            continue;
        }
        let rate = ModelRate {
            input_per_m: item.input_per_m,
            output_per_m: item.output_per_m,
            cache_read_per_m: item.cache_read_per_m,
            cache_write_5m_per_m: item.cache_write_5m_per_m,
            cache_write_1h_per_m: item.cache_write_1h_per_m,
        };
        if !rate.is_valid() {
            continue;
        }
        let effective_from = item.effective_from.as_deref().and_then(parse_ymd_utc);
        let provider = item.provider.as_deref().map(canonical_provider).filter(|p| !p.is_empty());
        let aliases =
            item.aliases.iter().map(|a| normalize_model_id(a)).filter(|a| !a.is_empty()).collect();
        layer.push(CatalogEntry {
            provider,
            model,
            aliases,
            effective_from,
            rate,
            provider_rank: 0,
        });
    }
    Ok(layer)
}

fn parse_models_dev(text: &str) -> Result<CatalogLayer> {
    let root: Value = serde_json::from_str(text).context("parsing models.dev JSON")?;
    let providers = root
        .get("providers")
        .and_then(Value::as_object)
        .or_else(|| root.as_object())
        .context("expected object in models.dev JSON")?;
    let mut layer = CatalogLayer::default();
    for (prov_key, prov_val) in providers {
        let Some(models) = prov_val.get("models").and_then(Value::as_object) else {
            continue;
        };
        let canon_prov = canonical_provider(prov_key);
        let rank = provider_rank(&canon_prov);
        for (model_key, model_val) in models {
            let Some(cost) = model_val.get("cost").and_then(Value::as_object) else {
                continue;
            };
            let Some(input_per_m) = cost.get("input").and_then(Value::as_f64) else {
                continue;
            };
            let Some(output_per_m) = cost.get("output").and_then(Value::as_f64) else {
                continue;
            };
            let rate = ModelRate {
                input_per_m,
                output_per_m,
                cache_read_per_m: cost.get("cache_read").and_then(Value::as_f64),
                cache_write_5m_per_m: cost.get("cache_write").and_then(Value::as_f64),
                cache_write_1h_per_m: cost.get("cache_write_1h").and_then(Value::as_f64),
            };
            if !rate.is_valid() {
                continue;
            }
            let model = normalize_model_id(model_key);
            if model.is_empty() {
                continue;
            }
            layer.push(CatalogEntry {
                provider: Some(canon_prov.clone()),
                model,
                aliases: Vec::new(),
                effective_from: None,
                rate,
                provider_rank: rank,
            });
        }
    }
    Ok(layer)
}

fn provider_rank(canon_provider: &str) -> u8 {
    PREFERRED_PROVIDERS
        .iter()
        .position(|&p| p == canon_provider)
        .map_or(u8::MAX, |ix| u8::try_from(ix).unwrap_or(u8::MAX))
}

fn canonical_provider(provider: &str) -> String {
    match provider.trim().to_ascii_lowercase().as_str() {
        "hal.codex" | "openai" | "codex" => "openai".into(),
        "hal.antigravity" | "google" | "google-vertex" | "gemini" | "antigravity" => {
            "google".into()
        }
        "hal.claude" | "anthropic" | "claude" => "anthropic".into(),
        "hal.local" | "local" | "ollama" | "lmstudio" => "local".into(),
        other => other.to_owned(),
    }
}

fn normalize_model_id(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    for prefix in [
        "hal.codex:",
        "hal.antigravity:",
        "hal.claude:",
        "hal.local:",
        "openai/",
        "anthropic/",
        "google/",
        "google-vertex/",
        "models/",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_owned();
        }
    }
    s
}

fn model_candidates(raw: &str) -> Vec<String> {
    let base = normalize_model_id(raw);
    if base.is_empty() {
        return Vec::new();
    }
    let mut out = vec![base.clone()];
    let mut push_unique = |cand: String| {
        if !cand.is_empty() && !out.contains(&cand) {
            out.push(cand);
        }
    };
    if let Some(no_effort) = strip_effort_suffix(&base) {
        push_unique(no_effort.to_owned());
        if let Some(no_date) = strip_date_or_tag_suffix(no_effort) {
            push_unique(no_date.to_owned());
        }
    }
    if let Some(no_date) = strip_date_or_tag_suffix(&base) {
        push_unique(no_date.to_owned());
        if let Some(no_effort) = strip_effort_suffix(no_date) {
            push_unique(no_effort.to_owned());
        }
    }
    out
}

fn strip_effort_suffix(model: &str) -> Option<&str> {
    for suffix in ["-xhigh", "-high", "-medium", "-low", "-minimal", "-max"] {
        if let Some(rest) = model.strip_suffix(suffix)
            && !rest.is_empty()
        {
            return Some(rest);
        }
    }
    None
}

fn strip_date_or_tag_suffix(model: &str) -> Option<&str> {
    for suffix in ["-latest", "-preview"] {
        if let Some(rest) = model.strip_suffix(suffix)
            && !rest.is_empty()
        {
            return Some(rest);
        }
    }
    let bytes = model.as_bytes();
    // -YYYYMMDD
    if bytes.len() > 9
        && bytes[bytes.len() - 9] == b'-'
        && bytes[bytes.len() - 8..].iter().all(u8::is_ascii_digit)
    {
        return model.get(..bytes.len() - 9);
    }
    // -YYYY-MM-DD
    if bytes.len() > 11
        && bytes[bytes.len() - 11] == b'-'
        && bytes[bytes.len() - 6] == b'-'
        && bytes[bytes.len() - 3] == b'-'
        && bytes[bytes.len() - 10..bytes.len() - 6].iter().all(u8::is_ascii_digit)
        && bytes[bytes.len() - 5..bytes.len() - 3].iter().all(u8::is_ascii_digit)
        && bytes[bytes.len() - 2..].iter().all(u8::is_ascii_digit)
    {
        return model.get(..bytes.len() - 11);
    }
    None
}

fn parse_ascii_u32(bytes: &[u8]) -> Option<u32> {
    let mut val = 0u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(val)
}

/// Parse `YYYY-MM-DD` to UTC midnight Unix seconds (Howard Hinnant algorithm).
pub fn parse_ymd_utc(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y = i64::from(parse_ascii_u32(&b[0..4])?);
    let m = parse_ascii_u32(&b[5..7])?;
    let d = parse_ascii_u32(&b[8..10])?;
    if y < 1970 || !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let mp = u64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + i64::try_from(doe).ok()? - 719_468;
    u64::try_from(days).ok()?.checked_mul(86_400)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

fn compute_fingerprint(a: &str, b: &str, c: &str, d: &str) -> String {
    // Two independent 64-bit FNV-1a passes -> 128-bit hex digest (zero deps).
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for part in ["pricing-v1", a, b, c, d] {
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

    #[test]
    fn bundled_pricing_json_parses_and_resolves_codex_and_gemini() {
        let cat = PricingCatalog::from_sources(None, None, BUNDLED_CURATED_JSON, None);
        let codex = cat.lookup("hal.codex", "gpt-5.3-codex", parse_ymd_utc("2026-06-01")).unwrap();
        assert!((codex.input_per_m - 1.75).abs() < 1e-9);
        assert!((codex.output_per_m - 14.0).abs() < 1e-9);
        assert_eq!(codex.cache_read_per_m, Some(0.175));

        let gemini = cat
            .lookup("hal.antigravity", "gemini-2.5-pro-high", parse_ymd_utc("2026-06-01"))
            .unwrap();
        assert!((gemini.input_per_m - 1.25).abs() < 1e-9);
        assert!((gemini.output_per_m - 10.0).abs() < 1e-9);

        // Antigravity running a Claude model resolves cross-provider.
        let claude_on_ag = cat
            .lookup("hal.antigravity", "claude-opus-4-6-20260514", parse_ymd_utc("2026-06-01"))
            .unwrap();
        assert!((claude_on_ag.input_per_m - 5.0).abs() < 1e-9);
        assert_eq!(claude_on_ag.cache_write_1h_per_m, Some(10.0));
    }

    #[test]
    fn layer_priority_effective_dates_and_models_dev_merge() {
        let models_dev = r#"{
            "openrouter": {
                "models": {
                    "gpt-6-demo": {"cost": {"input": 99.0, "output": 99.0}}
                }
            },
            "openai": {
                "models": {
                    "gpt-6-demo": {"cost": {"input": 2.0, "output": 8.0, "cache_read": 0.2}}
                }
            }
        }"#;
        let curated = r#"{
            "version": 1,
            "models": [
                {"provider": "hal.codex", "model": "gpt-6-dated", "effective_from": "2026-01-01", "input_per_m": 4.0, "output_per_m": 16.0},
                {"provider": "hal.codex", "model": "gpt-6-dated", "effective_from": "2026-06-01", "input_per_m": 2.0, "output_per_m": 8.0}
            ]
        }"#;
        let overrides = r#"{
            "models": [
                {"model": "gpt-6-demo", "input_per_m": 1.5, "output_per_m": 6.0, "cache_read_per_m": 0.15}
            ]
        }"#;

        // Without overrides, first-party openai beats openrouter in models.dev.
        let base_only = PricingCatalog::from_sources(None, Some(curated), "{}", Some(models_dev));
        let demo = base_only.lookup("hal.codex", "gpt-6-demo", None).unwrap();
        assert!((demo.input_per_m - 2.0).abs() < 1e-9);

        // Effective dates select the right historical schedule.
        let mar =
            base_only.lookup("hal.codex", "gpt-6-dated", parse_ymd_utc("2026-03-15")).unwrap();
        assert!((mar.input_per_m - 4.0).abs() < 1e-9);
        let jul =
            base_only.lookup("hal.codex", "gpt-6-dated", parse_ymd_utc("2026-07-15")).unwrap();
        assert!((jul.input_per_m - 2.0).abs() < 1e-9);

        // Local overrides beat everything.
        let with_override =
            PricingCatalog::from_sources(Some(overrides), Some(curated), "{}", Some(models_dev));
        let overridden = with_override.lookup("hal.codex", "gpt-6-demo", None).unwrap();
        assert!((overridden.input_per_m - 1.5).abs() < 1e-9);
    }

    #[test]
    fn parses_civil_dates_and_rejects_invalid_inputs() {
        assert_eq!(parse_ymd_utc("1970-01-01"), Some(0));
        assert_eq!(parse_ymd_utc("2026-01-01"), Some(1_767_225_600));
        assert_eq!(parse_ymd_utc("2024-02-29"), Some(1_709_164_800));
        assert_eq!(parse_ymd_utc("2025-02-29"), None);
        assert_eq!(parse_ymd_utc("2026-13-01"), None);
        assert_eq!(parse_ymd_utc("bad"), None);
    }
}
