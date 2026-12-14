//! Finding, building, loading and hot-reloading plugins.
//!
//! Built-in plugins live in `plugins/` next to the app's source (or in the
//! bundle's Resources). User plugins live in `<data dir>/plugins/`: crates the
//! app builds itself, or prebuilt `.wasm` files.
//!
//! Changes to a plugin's source are published, not live: saving a file
//! changes nothing that runs, so half-done edits neither load nor toast.
//! Publishing builds the plugin and swaps the build in, state intact: `hal
//! build <id>` (which hands compiler errors back to its caller), Load changes
//! in the Plugins panel, or Reload. Launch builds whatever is on disk. A
//! plugin whose live reload the user turned on (`UiConfig::live_reload`) is
//! rebuilt as soon as its source changes, as every plugin used to be.

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, hash_map},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use anyhow::Context as _;
use futures::{
    StreamExt as _,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    future::{Either, select},
};
use gpui::{App, AppContext as _, AsyncApp, BackgroundExecutor, BorrowAppContext as _, Task};

use super::{
    build_info,
    config::{self, UiConfig},
    registry::{self, LoadedBuild, Origin, PluginEntry, PluginRegistry},
    runtime,
    toolchain::{self, Toolchain},
    upstream::{self, Outcome},
};
use crate::{
    app_state,
    processes::grants::ProjectPlugins,
    store,
    watcher::{self, Scope, WatchId},
};

const WASM_TARGET: &str = "wasm32-wasip2";
/// How soon [`watch`] looks again at what was still settling after a change
/// (a plugin found gone, a `.wasm` too fresh to read, a build under way),
/// and how often it rescans if the file watcher isn't running.
const RECHECK_AFTER: Duration = Duration::from_millis(700);

// ---- Restarting in place (see `crate::handoff`) ------------------------------------

/// Plugins' `save_state` from before a restart in place (see [`collect_states`]).
/// Each is given to the plugin's first build that loads.
#[derive(Default)]
pub struct HandedOverStates {
    /// By plugin source ([`source_key`]), so a built-in and the user's copy
    /// of it, which share a manifest id, each get their own back. `None`:
    /// the build before this one handed them over by id only.
    pub by_source: Option<HashMap<String, String>>,
    /// By manifest id: the state of the plugin serving that id. Builds
    /// before `by_source` hand over (and read) only this.
    pub by_id: HashMap<String, String>,
}

impl HandedOverStates {
    /// What the plugin from `source` with manifest id `id` saved. `hidden`:
    /// it's a built-in the user's copy of it hides, so by id the state is
    /// the copy's, not its own.
    fn take(&mut self, source: &str, id: &str, hidden: bool) -> Option<String> {
        match &mut self.by_source {
            Some(by_source) => {
                if !hidden {
                    self.by_id.remove(id);
                }
                by_source.remove(source)
            }
            None if hidden => None,
            None => self.by_id.remove(id),
        }
    }
}

static HANDED_OVER_STATE: LazyLock<Mutex<HandedOverStates>> = LazyLock::new(Default::default);

pub fn set_handed_over_state(states: HandedOverStates) {
    *HANDED_OVER_STATE.lock().unwrap_or_else(PoisonError::into_inner) = states;
}

/// Discard any handed-over state that no plugin claimed during startup.
fn clear_handed_over_state() {
    *HANDED_OVER_STATE.lock().unwrap_or_else(PoisonError::into_inner) = HandedOverStates::default();
}

/// Names a plugin by where it comes from, for handing its state over
/// (crate keys are unique per origin).
fn source_key(origin: Origin, key: &str) -> String {
    let origin = match origin {
        Origin::Builtin => "builtin",
        Origin::User => "user",
        Origin::Project => "project",
    };
    format!("{origin}/{key}")
}

/// Every running plugin's `save_state`.
pub fn collect_states(cx: &mut App) -> HandedOverStates {
    let registry = cx.global::<PluginRegistry>();
    let config = cx.global::<UiConfig>();
    let instances: Vec<_> = registry
        .entries
        .iter()
        .filter_map(|e| {
            let id = e.id()?.to_owned();
            let serving = registry
                .active(&id, config)
                .is_some_and(|a| a.key == e.key && a.origin == e.origin);
            Some((source_key(e.origin, &e.key), id, serving, e.instance.clone()?))
        })
        .collect();
    let mut by_source = HashMap::new();
    let mut by_id = HashMap::new();
    for (source, id, serving, instance) in instances {
        let Ok(mut instance) = instance.try_borrow_mut() else { continue };
        if instance.poisoned().is_some() {
            continue;
        }
        if let Ok(Some(state)) = instance.call(cx, |p, s| p.call_save_state(s)) {
            // The one serving the id wins (a disabled plugin serves none).
            if serving || !by_id.contains_key(&id) {
                by_id.insert(id, state.clone());
            }
            by_source.insert(source, state);
        }
    }
    // Carry forward any handed-over state that a still-building startup plugin
    // hasn't consumed yet, so a second restart in place doesn't drop it.
    {
        let unconsumed = HANDED_OVER_STATE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pending_by_source) = &unconsumed.by_source {
            for (source, state) in pending_by_source {
                by_source.entry(source.clone()).or_insert_with(|| state.clone());
            }
        }
        for (id, state) in &unconsumed.by_id {
            by_id.entry(id.clone()).or_insert_with(|| state.clone());
        }
    }
    HandedOverStates { by_source: Some(by_source), by_id }
}

// ---- Locations -------------------------------------------------------------------

/// The source tree's `plugins/` dir when running from it: built-ins are then
/// edited in place. Decided once per run (a restart in place decides again).
fn dev_root() -> Option<&'static Path> {
    static DEV_ROOT: std::sync::LazyLock<Option<PathBuf>> = std::sync::LazyLock::new(|| {
        // Testing hook: behave like the installed app (run the bundle with it).
        if std::env::var_os("HAL_AS_INSTALLED").is_some() {
            return None;
        }
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins");
        dir.join("Cargo.toml").exists().then_some(dir)
    });
    DEV_ROOT.as_deref()
}

/// Running from the source tree (built-ins are edited in place there).
pub fn running_from_source() -> bool {
    dev_root().is_some()
}

/// Where the built-in plugins are: the source tree, else what was installed
/// with the app: the bundle's `Contents/Resources/plugins` on macOS,
/// `share/halicarnassus/plugins` beside the release's `bin/` elsewhere.
pub fn builtin_root() -> Option<PathBuf> {
    dev_root().map(Path::to_path_buf).or_else(|| {
        let exe = std::env::current_exe().ok()?;
        let prefix = exe.parent()?.parent()?;
        let dir = if cfg!(target_os = "macos") {
            prefix.join("Resources/plugins")
        } else {
            prefix.join("share/halicarnassus/plugins")
        };
        dir.exists().then_some(dir)
    })
}

pub fn sdk_dir() -> Option<PathBuf> {
    let dir = builtin_root()?.join("sdk");
    dir.exists().then_some(dir)
}

pub fn user_dir() -> PathBuf {
    store::data_dir().join("plugins")
}

pub fn user_target_dir() -> PathBuf {
    store::data_dir().join("plugin-target")
}

fn wasm_path(target: &Path, crate_name: &str) -> PathBuf {
    target.join(WASM_TARGET).join("release").join(format!("{}.wasm", crate_name.replace('-', "_")))
}

/// `name = "…"` from a Cargo.toml's [package] section.
fn crate_name(manifest: &Path) -> Option<String> {
    let text = std::fs::read_to_string(manifest).ok()?;
    let mut in_package = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package
            && let Some(rest) = line.strip_prefix("name")
            && let Some(value) = rest.trim_start().strip_prefix('=')
        {
            return Some(value.trim().trim_matches('"').to_owned());
        }
    }
    None
}

/// (key, origin, source dir, wasm path) of every plugin on disk.
type Found = (String, Origin, Option<PathBuf>, PathBuf);

/// Every plugin there is: built-ins, the user's, and those of `projects`
/// (trusted projects only; see [`project_plugins`]).
fn find_plugins(projects: &[PathBuf]) -> Vec<Found> {
    let mut entries = Vec::new();
    if let Some(root) = builtin_root() {
        for dir in sorted_dirs(&root) {
            let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if name == "sdk" || name == "target" || name.starts_with('.') {
                continue;
            }
            let Some(crate_name) = crate_name(&dir.join("Cargo.toml")) else {
                continue;
            };
            let wasm = wasm_path(&root.join("target"), &crate_name);
            entries.push((crate_name, Origin::Builtin, Some(dir), wasm));
        }
    }
    let user = user_dir();
    for dir in sorted_dirs(&user) {
        if let Some(crate_name) = crate_name(&dir.join("Cargo.toml")) {
            let wasm = wasm_path(&user_target_dir(), &crate_name);
            entries.push((crate_name, Origin::User, Some(dir), wasm));
        }
    }
    if let Ok(files) = std::fs::read_dir(&user) {
        let mut files: Vec<PathBuf> = files
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "wasm"))
            .collect();
        files.sort();
        for wasm in files {
            let key = wasm.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            entries.push((key, Origin::User, None, wasm));
        }
    }
    for root in projects {
        let mut found = false;
        for dir in project_plugin_dirs(root) {
            let Some(crate_name) = crate_name(&dir.join("Cargo.toml")) else { continue };
            // Plugins are keyed by crate name, and a built-in's name means a
            // customized copy of it. Another plugin by that name (a built-in,
            // yours, or another project's) wins.
            if entries.iter().any(|(k, ..)| *k == crate_name) {
                // Discovery runs every tick: say it once.
                static SAID: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
                let first = {
                    let mut said = SAID.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let first = !said.contains(&dir);
                    if first {
                        said.push(dir.clone());
                    }
                    first
                };
                if first {
                    log!(
                        "[plugins] skipping {}: another plugin's crate is named {crate_name}; rename this one",
                        dir.display()
                    );
                }
                continue;
            }
            found = true;
            let wasm = wasm_path(&project_target_dir(root), &crate_name);
            entries.push((crate_name, Origin::Project, Some(dir), wasm));
        }
        if found {
            link_project_sdk_for_editors(root);
        }
    }
    entries
}

// ---- Project plugins -----------------------------------------------------------------
//
// A project can carry plugins in `<project>/.halicarnassus/plugins/<crate>/`,
// checked into its repository. They load once the user trusts the project
// (asked once per folder, the answer kept with capability approvals under
// the project's path), and work only for threads inside that project
// unless their manifest says `app-wide`. The crate's `Cargo.toml` gives
// `hal-sdk` the same relative path on every machine, two folders up to
// `.halicarnassus/sdk`. The app builds it through a tree of its own
// ([`project_build_tree`]) where that path leads to its SDK copy, and links
// `<project>/.halicarnassus/sdk` there too (and gitignores it) for editors.

/// What the user is asked to allow for a project's plugins.
pub const TRUST: &str = "project-plugins";

/// Crate folders in a project's `.halicarnassus/plugins/`.
pub fn project_plugin_dirs(root: &Path) -> Vec<PathBuf> {
    sorted_dirs(&root.join(".halicarnassus/plugins"))
        .into_iter()
        .filter(|dir| dir.join("Cargo.toml").exists())
        .collect()
}

/// A name for a project's folders in the data dir.
fn project_key(root: &Path) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(root, &mut hasher);
    format!("{:016x}", std::hash::Hasher::finish(&hasher))
}

/// Each project's plugins build into their own folder, so crates with the
/// same name in different projects don't overwrite each other.
fn project_target_dir(root: &Path) -> PathBuf {
    store::data_dir().join("project-plugin-target").join(project_key(root))
}

/// Make (or mend) the tree this instance builds a project's plugins from,
/// and return its `plugins` folder: `<data>/project-plugin-tree/<key>/
/// .halicarnassus` holding `plugins`, a link to the project's, and `sdk`, a
/// link to this instance's SDK copy. Cargo resolves `../../sdk` from the
/// manifest's path as given, so a crate built from here gets this
/// instance's SDK whatever the project's own `sdk` link says (another
/// instance, say a test one with a newer WIT, may have made it). Made just
/// before each build, so a tree deleted since discovery doesn't fail it.
/// The error says what couldn't be made, for the build's result.
fn project_build_tree(root: &Path) -> Result<PathBuf, String> {
    let tree = store::data_dir()
        .join("project-plugin-tree")
        .join(project_key(root))
        .join(".halicarnassus");
    std::fs::create_dir_all(&tree)
        .map_err(|err| format!("Couldn't make {}: {err}", tree.display()))?;
    let plugins = tree.join("plugins");
    relink(&plugins, &root.join(".halicarnassus/plugins"))?;
    relink(&tree.join("sdk"), &upstream::standalone_sdk_dir())?;
    Ok(plugins)
}

/// Point `<project>/.halicarnassus/sdk` at the SDK copy, for editors
/// (rust-analyzer resolving `../../sdk`), and keep it out of git. Builds
/// don't use it ([`project_build_tree`]). Only in the app's own data dir: a
/// `HAL_DATA_DIR` test instance would point it at its own copy.
fn link_project_sdk_for_editors(root: &Path) {
    if std::env::var_os("HAL_DATA_DIR").is_some() {
        return;
    }
    let dir = root.join(".halicarnassus");
    if let Err(err) = relink(&dir.join("sdk"), &upstream::standalone_sdk_dir()) {
        log!("[plugins] {err}");
    }
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        let text = "# Made by Halicarnassus: a link to its plugin SDK.\n/sdk\n";
        if let Err(err) = std::fs::write(&ignore, text) {
            log!("[plugins] couldn't write {}: {err}", ignore.display());
        }
    }
}

/// Make `link` a symlink to `target`, unless it is one already.
fn relink(link: &Path, target: &Path) -> Result<(), String> {
    if std::fs::read_link(link).is_ok_and(|t| t == target) {
        return Ok(());
    }
    let _ = std::fs::remove_file(link);
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_dir(target, link);
    linked.map_err(|err| format!("Couldn't link {}: {err}", link.display()))
}

/// Projects the user has trusted to load plugins, and those that have
/// plugins and haven't been asked about yet.
fn project_folders(cx: &App) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let state = crate::app_state::get(cx);
    let paths: Vec<PathBuf> = state.read(cx).projects.iter().map(|p| p.path.clone()).collect();
    let mut trusted = Vec::new();
    let mut unasked = Vec::new();
    for path in paths {
        let folder = path.to_string_lossy();
        match crate::processes::grants::project_trust(&folder, cx) {
            Some(true) => trusted.push(path),
            Some(false) => {}
            // Being asked already: don't read its sources again every tick.
            None if crate::processes::grants::is_project_pending(&folder, cx) => {}
            None => unasked.push(path),
        }
    }
    (trusted, unasked)
}

/// Ask about untrusted projects that have plugins, listing what each plugin
/// will ask for (off the main thread: it reads each project's folder).
async fn ask_about_projects(unasked: Vec<PathBuf>, cx: &mut AsyncApp) {
    if unasked.is_empty() {
        return;
    }
    let with_plugins: Vec<(PathBuf, ProjectPlugins)> = cx
        .background_spawn(async move {
            unasked
                .into_iter()
                .filter_map(|root| {
                    let plugins: ProjectPlugins = project_plugin_dirs(&root)
                        .iter()
                        .filter_map(|dir| {
                            Some((crate_name(&dir.join("Cargo.toml"))?, declared_capabilities(dir)))
                        })
                        .collect();
                    (!plugins.is_empty()).then_some((root, plugins))
                })
                .collect()
        })
        .await;
    cx.update(|cx| {
        for (root, plugins) in with_plugins {
            crate::processes::grants::request_project_trust(&root.to_string_lossy(), plugins, cx);
        }
    });
}

/// The capabilities a plugin's source asks for, read from the
/// `.capability("…")` calls in `<dir>/src` before it's built (building runs
/// its code). Only those the user is asked about ([`grants::ASKED`]), in that
/// order. A guess, so the trust card can list them: one named any other way
/// (a constant, say) is asked about when the plugin first uses it.
///
/// [`grants::ASKED`]: crate::processes::grants::ASKED
pub fn declared_capabilities(dir: &Path) -> Vec<String> {
    let mut found = std::collections::BTreeSet::<String>::new();
    let mut stack = vec![dir.join("src")];
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        // Not following links: a repository may hold a loop.
        for entry in read.flatten() {
            let (path, kind) = (entry.path(), entry.file_type());
            if kind.as_ref().is_ok_and(std::fs::FileType::is_dir) {
                stack.push(path);
            } else if kind.as_ref().is_ok_and(std::fs::FileType::is_file)
                && path.extension().is_some_and(|e| e == "rs")
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                found.extend(capability_literals(&text).map(str::to_owned));
            }
        }
    }
    crate::processes::grants::ASKED
        .iter()
        .filter(|c| found.contains(**c))
        .map(|c| (*c).to_owned())
        .collect()
}

/// The string literals passed to `.capability(…)` in `source`.
fn capability_literals(source: &str) -> impl Iterator<Item = &str> {
    source.split(".capability(").skip(1).filter_map(|rest| {
        let (literal, _) = rest.trim_start().strip_prefix('"')?.split_once('"')?;
        Some(literal)
    })
}

fn sorted_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
        .unwrap_or_default();
    dirs.sort();
    dirs
}

fn combine_mtimes(a: Option<SystemTime>, b: Option<SystemTime>) -> Option<SystemTime> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(t), None) | (None, Some(t)) => Some(t),
        (None, None) => None,
    }
}

/// Newest modification time under `dir` (skipping `target` and hidden entries):
/// `(newest_file, newest_file_or_dir)`. Reading directory mtimes in the same
/// walk lets `build_info::Prober` notice deleted files without extra scans,
/// while rebuild staleness still keys on `newest_file`.
pub(super) fn walk_newest_mtime(dir: &Path) -> (Option<SystemTime>, Option<SystemTime>) {
    fn walk(dir: &Path, newest_file: &mut Option<SystemTime>, newest_any: &mut Option<SystemTime>) {
        if let Ok(modified) = std::fs::metadata(dir).and_then(|m| m.modified()) {
            *newest_any = (*newest_any).max(Some(modified));
        }
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if name == "target" || name.to_string_lossy().starts_with('.') {
                continue;
            }
            if path.is_dir() {
                walk(&path, newest_file, newest_any);
            } else if let Ok(modified) = entry.metadata().and_then(|m| m.modified()) {
                *newest_file = (*newest_file).max(Some(modified));
                *newest_any = (*newest_any).max(Some(modified));
            }
        }
    }
    let mut newest_file = None;
    let mut newest_any = None;
    walk(dir, &mut newest_file, &mut newest_any);
    (newest_file, newest_any)
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The SDK a plugin from `origin` builds against. Looks at the disk.
fn sdk_for(origin: Origin) -> Option<PathBuf> {
    match origin {
        Origin::Builtin => sdk_dir(),
        Origin::User => upstream::user_sdk_dir(),
        Origin::Project => Some(upstream::standalone_sdk_dir()),
    }
}

// ---- Build info ------------------------------------------------------------------------

/// How often [`probe_sources`] looks even when nothing woke it: the folders
/// watched don't cover the git state of every plugin's checkout (a user's or
/// a project's plugin), and `Prober` skips `git status` when nothing changed.
const PROBE_BACKSTOP: Duration = Duration::from_secs(60);

/// Keep each plugin's source info (newest file, git checkout) current for
/// `hal status` and the Plugins panel: now, then whenever `wake` says a
/// plugin folder changed or the plugins did. Off the main thread; git runs
/// only when something changed (see `build_info`).
async fn probe_sources(mut wake: UnboundedReceiver<()>, cx: &mut AsyncApp) {
    let mut prober = build_info::Prober::default();
    loop {
        let targets: Vec<(String, Origin, PathBuf)> = cx.update(|cx| {
            cx.global::<PluginRegistry>()
                .entries
                .iter()
                // A bundled built-in's source is the app's, and never changes.
                .filter(|e| !e.bundled())
                .filter_map(|e| Some((e.key.clone(), e.origin, e.source_dir.clone()?)))
                .collect()
        });
        let jobs: Vec<(Origin, PathBuf)> =
            targets.iter().map(|(_, origin, dir)| (*origin, dir.clone())).collect();
        let (back, infos) = cx
            .background_spawn(async move {
                let sources: Vec<build_info::Source> = jobs
                    .into_iter()
                    .map(|(origin, dir)| build_info::Source { dir, sdk: sdk_for(origin) })
                    .collect();
                let infos = prober.probe(&sources, walk_newest_mtime);
                (prober, infos)
            })
            .await;
        prober = back;
        cx.update(|cx| {
            let changed = cx.update_global::<PluginRegistry, _>(|registry, _| {
                let mut changed = false;
                for ((key, origin, _), info) in targets.iter().zip(infos) {
                    if let Some(entry) =
                        registry.entries.iter_mut().find(|e| e.key == *key && e.origin == *origin)
                        && entry.source_info.as_ref() != Some(&info)
                    {
                        entry.source_info = Some(info);
                        changed = true;
                    }
                }
                changed
            });
            if changed {
                registry::bump_epoch(cx);
            }
        });
        if let Woken::Closed = woken(&mut wake, Some(PROBE_BACKSTOP), cx).await {
            return;
        }
    }
}

// ---- Building ----------------------------------------------------------------------

#[derive(Clone)]
struct BuildJob {
    key: String,
    origin: Origin,
    dir: PathBuf,
    wasm: PathBuf,
}

/// Run cargo for one crate (or several built-ins at once). Blocking.
pub fn run_cargo(
    toolchain: &Toolchain,
    manifest: &Path,
    target: &Path,
    packages: &[String],
) -> Result<(), String> {
    let mut command = toolchain.command();
    command
        .arg("build")
        .arg("--release")
        .arg("--target")
        .arg(WASM_TARGET)
        .arg("--manifest-path")
        .arg(manifest)
        .arg("--target-dir")
        .arg(target)
        .env_remove("CARGO_TARGET_DIR")
        .env("CARGO_TERM_COLOR", "never");
    for package in packages {
        command.arg("-p").arg(package);
    }
    let output = command
        .output()
        .map_err(|e| format!("Couldn't run cargo ({}): {e}", toolchain.cargo.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("target may not be installed")
        || stderr.contains("can't find crate for `core`")
    {
        return Err(format!(
            "This Rust has no {WASM_TARGET} target. Install Halicarnassus's own toolchain from \
             the Plugins panel, or run: rustup target add {WASM_TARGET}"
        ));
    }
    // Something compiled for the Mac itself: a dependency with a build script
    // or a derive/proc macro. That needs Apple's linker (Xcode tools).
    if stderr.contains("linker `cc` not found")
        || stderr.contains("xcrun: error")
        || stderr.contains("error: linking with")
        || stderr.contains("xcode-select")
    {
        return Err(format!(
            "A dependency of this plugin has a build script or derive macro that needs the system \
             linker. Remove that dependency (the SDK's json/persist! replace serde), or install \
             your system's command-line build tools. If the compiler reports an `xcode-select` \
             error, run `xcode-select --install`.\n\n{}",
            summarize_errors(&stderr)
        ));
    }
    Err(summarize_errors(&stderr))
}

/// The compiler errors, without the progress noise.
fn summarize_errors(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|l| {
            let l = l.trim_start();
            !(l.starts_with("Compiling")
                || l.starts_with("Checking")
                || l.starts_with("Downloaded")
                || l.starts_with("Downloading")
                || l.starts_with("Updating")
                || l.starts_with("Locking")
                || l.starts_with("Adding"))
        })
        .collect();
    let start = lines.iter().position(|l| l.starts_with("error")).unwrap_or(0);
    lines[start..].iter().take(80).copied().collect::<Vec<_>>().join("\n")
}

/// A build job's crate and where it's from, how building it went, and the built
/// `.wasm`'s modification time on success (read off the main thread).
type BuildResult = (String, Origin, Result<Option<SystemTime>, String>);

fn build_non_builtin(toolchain: &Toolchain, job: &BuildJob) -> Result<Option<SystemTime>, String> {
    let built = match (job.origin, job.dir.ancestors().nth(3), job.dir.file_name()) {
        // `<root>/.halicarnassus/plugins/<crate>`, built from this
        // instance's tree for the project, made now (`project_build_tree`).
        (Origin::Project, Some(root), Some(name)) => {
            project_build_tree(root).map(|plugins| (plugins.join(name), project_target_dir(root)))
        }
        _ => Ok((job.dir.clone(), user_target_dir())),
    };
    built
        .and_then(|(dir, target)| run_cargo(toolchain, &dir.join("Cargo.toml"), &target, &[]))
        .map(|()| mtime(&job.wasm))
}

/// Build jobs; returns each crate's result. Built-ins go in one cargo run
/// (falling back to one per crate to pin failures on the right plugin).
fn build_all(toolchain: &Toolchain, jobs: &[BuildJob]) -> Vec<BuildResult> {
    let mut results = Vec::new();
    let builtins: Vec<&BuildJob> = jobs.iter().filter(|j| j.origin == Origin::Builtin).collect();
    if let (false, Some(root)) = (builtins.is_empty(), builtin_root()) {
        let manifest = root.join("Cargo.toml");
        let target = root.join("target");
        let packages: Vec<String> = builtins.iter().map(|j| j.key.clone()).collect();
        match run_cargo(toolchain, &manifest, &target, &packages) {
            Ok(()) => {
                results.extend(
                    builtins
                        .into_iter()
                        .map(|j| (j.key.clone(), Origin::Builtin, Ok(mtime(&j.wasm)))),
                );
            }
            Err(err) if builtins.len() == 1 => {
                results.push((builtins[0].key.clone(), Origin::Builtin, Err(err)));
            }
            Err(_) => {
                for job in builtins {
                    let result =
                        run_cargo(toolchain, &manifest, &target, std::slice::from_ref(&job.key))
                            .map(|()| mtime(&job.wasm));
                    results.push((job.key.clone(), Origin::Builtin, result));
                }
            }
        }
    }
    for job in jobs.iter().filter(|j| j.origin != Origin::Builtin) {
        let result = build_non_builtin(toolchain, job);
        results.push((job.key.clone(), job.origin, result));
    }
    results
}

// ---- Loading -------------------------------------------------------------------------

/// Identifies one plugin entry in [`PluginRegistry::entries`].
type PluginKey = (String, Origin);

/// Whether a stale startup plugin may build in the background after the app
/// becomes interactive: only unrelated user plugins and project plugins.
///
/// Built-ins and customized copies of built-ins build before initial load so
/// manifest ID ownership (`id_holder`), customized-copy shadowing, held init
/// effects, and legacy grant migration (`legacy_grantee`) stay strictly
/// deterministic.
fn can_defer_startup_build_key(key: &str, origin: Origin, keys: &[PluginKey]) -> bool {
    match origin {
        Origin::Builtin => false,
        Origin::User => !keys.iter().any(|(k, o)| *o == Origin::Builtin && k == key),
        Origin::Project => true,
    }
}

/// Partition initial startup load keys into:
/// - `ready`: loaded before `r.ready = true` (all built-ins, all customized
///   copies of built-ins, and any leading non-stale user/project plugins that
///   precede the first deferred build),
/// - `tail`: loaded in exact `entries` order once deferred builds complete.
///
/// Keeping every non-copy entry after the first deferred plugin (including all
/// project plugins and later user plugins) in `tail` preserves deterministic
/// `id_holder` ownership and `load_kv` isolation: a stale user plugin never
/// loses its manifest ID or storage to a plugin that sorts after it.
fn split_startup_keys_from_keys(
    keys: &[PluginKey],
    deferred_builds: &BTreeSet<PluginKey>,
) -> (Vec<PluginKey>, Vec<PluginKey>) {
    let mut ready = Vec::new();
    let mut tail = Vec::new();
    let mut seen_deferred = false;
    for key in keys {
        let is_builtin_or_copy = !can_defer_startup_build_key(&key.0, key.1, keys);
        if is_builtin_or_copy {
            ready.push(key.clone());
        } else if seen_deferred || deferred_builds.contains(key) {
            seen_deferred = true;
            tail.push(key.clone());
        } else {
            ready.push(key.clone());
        }
    }
    (ready, tail)
}

struct StartupPlan {
    blocking: Vec<(BuildJob, Option<SystemTime>)>,
    deferred: Vec<(BuildJob, Option<SystemTime>)>,
    ready_keys: Vec<PluginKey>,
    tail_keys: Vec<PluginKey>,
    precompile_keys: Vec<PluginKey>,
}

/// Pure startup planner: partition stale plugins into blocking vs. deferred,
/// split `all_keys` into `ready_keys` and `tail_keys`, and select the subset of
/// `ready_keys` that can precompile immediately before blocking builds run.
fn plan_startup(all_keys: &[PluginKey], stale: Vec<(BuildJob, Option<SystemTime>)>) -> StartupPlan {
    let (deferred, blocking): (Vec<_>, Vec<_>) = stale
        .into_iter()
        .partition(|(job, _)| can_defer_startup_build_key(&job.key, job.origin, all_keys));
    let deferred_keys: BTreeSet<PluginKey> =
        deferred.iter().map(|(j, _)| (j.key.clone(), j.origin)).collect();
    let blocking_keys: BTreeSet<PluginKey> =
        blocking.iter().map(|(j, _)| (j.key.clone(), j.origin)).collect();
    let (ready_keys, tail_keys) = split_startup_keys_from_keys(all_keys, &deferred_keys);
    let precompile_keys =
        ready_keys.iter().filter(|k| !blocking_keys.contains(*k)).cloned().collect();
    StartupPlan { blocking, deferred, ready_keys, tail_keys, precompile_keys }
}

fn prune_compile_cache(cx: &AsyncApp) {
    // Every plugin has claimed its build's cache entry by now.
    cx.background_spawn(async {
        let (files, bytes) = super::compile_cache::prune(&super::compile_cache::dir());
        if files > 0 {
            log!("[plugins] pruned {files} unused compiled builds ({} MB)", bytes >> 20);
        }
    })
    .detach();
}

fn set_startup_fatal(message: String, cx: &mut AsyncApp) {
    cx.update(|cx| {
        cx.update_global::<PluginRegistry, _>(|r, _| {
            r.fatal = Some(message);
            r.ready = true;
        });
        registry::plugins_changed(cx);
    });
}

type CompileResult = (SystemTime, anyhow::Result<(wasmtime::component::Component, bool)>);

/// Spawn a background task to compile `wasm` with deferred `.cwasm` cache
/// persistence off the critical path.
fn spawn_compile_deferred(
    bg: &BackgroundExecutor,
    wasm: PathBuf,
    wasm_mtime: SystemTime,
) -> Task<CompileResult> {
    let write_bg = bg.clone();
    bg.spawn(async move {
        let compiled = runtime::runtime().and_then(|rt| rt.compile_deferred(&wasm)).map(
            |(component, from_cache, pending)| {
                if let Some(pending) = pending {
                    write_bg.spawn(async move { pending.persist() }).detach();
                }
                (component, from_cache)
            },
        );
        (wasm_mtime, compiled)
    })
}

struct StartupPrepared {
    found: Vec<Found>,
    blocking_stale: Vec<(BuildJob, Option<SystemTime>)>,
    deferred_stale: Vec<(BuildJob, Option<SystemTime>)>,
    ready_keys: Vec<PluginKey>,
    tail_keys: Vec<PluginKey>,
    precompiled: HashMap<PluginKey, (SystemTime, Task<CompileResult>)>,
}

/// Discover plugins, build what's stale, load everything, then keep watching.
pub fn start(cx: &mut App) {
    let bg = cx.background_executor().clone();
    let (projects, unasked) = project_folders(cx);
    let (probe_tx, probe_rx) = unbounded();
    let (pass_tx, pass_rx) = unbounded();
    observe_inputs(&pass_tx, cx);
    // Scan untrusted project folders independently — newly trusted projects are
    // picked up by `watch` once the user approves them.
    if !unasked.is_empty() {
        cx.spawn(async move |cx| ask_about_projects(unasked, cx).await).detach();
    }
    // Kick off the startup pre-commit pipeline synchronously on `bg` BEFORE
    // `cx.spawn`, because `cx.spawn` only enqueues on the main-thread executor
    // and won't be polled until startup's `run` callback returns.
    let projects_for_discover = projects.clone();
    let bg_for_prepare = bg.clone();
    let prepare = bg.spawn(async move {
        let rt_task =
            bg_for_prepare.spawn(async { runtime::runtime().map_err(|err| format!("{err:#}")) });
        prepare_user_plugins();
        let found = find_plugins(&projects_for_discover);
        if found.is_empty() {
            // Preserve runtime init error precedence over "No plugins were found".
            rt_task.await?;
            return Err(
                "No plugins were found (looked in the app's plugins folder and your plugin \
                 folder)."
                    .to_owned(),
            );
        }
        let all_keys: Vec<PluginKey> =
            found.iter().map(|(key, origin, _, _)| (key.clone(), *origin)).collect();

        // At startup every entry has `building == false` and `built_mtime == None`.
        let from_source = running_from_source();
        let candidates: Vec<StaleCandidate> = found
            .iter()
            .filter(|(_, origin, _, _)| !(*origin == Origin::Builtin && !from_source))
            .filter_map(|(key, origin, dir, wasm)| {
                Some(StaleCandidate {
                    key: key.clone(),
                    origin: *origin,
                    dir: dir.clone()?,
                    wasm: wasm.clone(),
                    built: None,
                })
            })
            .collect();
        let stale = find_stale_candidates(candidates);
        let StartupPlan {
            blocking: blocking_stale,
            deferred: deferred_stale,
            ready_keys,
            tail_keys,
            precompile_keys,
        } = plan_startup(&all_keys, stale);

        rt_task.await?;

        let wasm_by_key: HashMap<(&str, Origin), &Path> = found
            .iter()
            .map(|(key, origin, _, wasm)| ((key.as_str(), *origin), wasm.as_path()))
            .collect();
        let mut precompiled = HashMap::new();
        for key in precompile_keys {
            let Some(&wasm) = wasm_by_key.get(&(key.0.as_str(), key.1)) else {
                continue;
            };
            let Some(wasm_mtime) = mtime(wasm) else {
                continue;
            };
            let task = spawn_compile_deferred(&bg_for_prepare, wasm.to_path_buf(), wasm_mtime);
            precompiled.insert(key, (wasm_mtime, task));
        }

        Ok::<_, String>(StartupPrepared {
            found,
            blocking_stale,
            deferred_stale,
            ready_keys,
            tail_keys,
            precompiled,
        })
    });

    cx.spawn(async move |cx| {
        let prepared = prepare.await;

        let StartupPrepared {
            found,
            blocking_stale,
            deferred_stale,
            ready_keys,
            tail_keys,
            mut precompiled,
        } = match prepared {
            Ok(prepared) => prepared,
            Err(err) => {
                set_startup_fatal(err, cx);
                return;
            }
        };
        crate::handoff::mark("plugins prepared");

        let mut entries: Vec<PluginEntry> = found
            .into_iter()
            .map(|(key, origin, dir, wasm)| PluginEntry::new(key, origin, dir, wasm))
            .collect();

        // Record `loaded_mtime` for precompiled entries and claim deferred builds
        // before publishing `entries` to `PluginRegistry`, so `watch`/`publish`
        // can never race against them.
        for (key, (wasm_mtime, _)) in &precompiled {
            if let Some(entry) = entries.iter_mut().find(|e| e.key == key.0 && e.origin == key.1) {
                entry.loaded_mtime = Some(*wasm_mtime);
            }
        }
        let mut deferred_jobs = Vec::with_capacity(deferred_stale.len());
        for (job, newest) in deferred_stale {
            if let Some(entry) =
                entries.iter_mut().find(|e| e.key == job.key && e.origin == job.origin)
                && !entry.building
            {
                entry.building = true;
                if entry.quiet_builds == 0 {
                    entry.quiet_error = None;
                }
                deferred_jobs.push((job, newest));
            }
        }
        cx.update(|cx| {
            cx.update_global::<PluginRegistry, _>(|r, _| r.entries = entries);
            registry::update_active_cwd(cx);
            if !deferred_jobs.is_empty() {
                registry::bump_epoch(cx);
            }
        });
        cx.spawn(async move |cx| probe_sources(probe_rx, cx).await).detach();

        if !blocking_stale.is_empty() {
            let blocking_keys: Vec<PluginKey> =
                blocking_stale.iter().map(|(j, _)| (j.key.clone(), j.origin)).collect();
            run_stale_builds(blocking_stale, cx).await;
            for (key, origin, wasm_mtime, task) in prepare_compile_tasks(blocking_keys, cx).await {
                precompiled.insert((key, origin), (wasm_mtime, task));
            }
        }

        for key in ready_keys {
            if let Some((_, task)) = precompiled.remove(&key) {
                let (wasm_mtime, compiled) = task.await;
                commit_loaded(&key.0, key.1, wasm_mtime, compiled, cx);
            }
        }

        cx.update(|cx| {
            release_held_effects(cx);
            cx.update_global::<PluginRegistry, _>(|r, _| {
                r.startup_pending = tail_keys.iter().cloned().collect();
                r.ready = true;
            });
            if tail_keys.is_empty() {
                crate::processes::grants::drop_legacy(cx);
                clear_handed_over_state();
            }
            registry::plugins_changed(cx);
        });

        if tail_keys.is_empty() {
            prune_compile_cache(cx);
        } else {
            cx.spawn(async move |cx| {
                run_deferred_startup_builds(deferred_jobs, tail_keys, cx).await;
                cx.update(|cx| {
                    cx.update_global::<PluginRegistry, _>(|r, _| r.startup_pending.clear());
                    crate::processes::grants::drop_legacy(cx);
                    clear_handed_over_state();
                    registry::plugins_changed(cx);
                });
                prune_compile_cache(cx);
            })
            .detach();
        }

        check_updates(cx).await;
        let wakes = Wakes { pass: pass_tx, probe: probe_tx };
        watch(projects, pass_rx, wakes, cx).await;
    })
    .detach();
}

/// Which plugins [`rebuild_stale`] looks at.
enum Which {
    /// Every plugin: at launch, and Reload all.
    All,
    /// Those whose live reload is on: the watcher.
    Live,
    /// One plugin, being published.
    One(String, Origin),
}

/// Whether saving `entry`'s source reloads it ([`UiConfig::live_reload`]).
/// A customized copy that hasn't loaded yet goes by its built-in's id.
fn live(entry: &PluginEntry, registry: &PluginRegistry, config: &UiConfig) -> bool {
    entry
        .id()
        .or_else(|| registry.builtin_of(entry).and_then(PluginEntry::id))
        .is_some_and(|id| config.live_reload.contains(id))
}

const MISSING_TOOLCHAIN_ERROR: &str = "There's no Rust toolchain to build this plugin's source \
    with. Open Plugins and click Install toolchain.";

struct StaleCandidate {
    key: String,
    origin: Origin,
    dir: PathBuf,
    wasm: PathBuf,
    built: Option<SystemTime>,
}

fn find_stale_candidates_with_sdk(
    candidates: Vec<StaleCandidate>,
    mut sdk_path_for: impl FnMut(Origin) -> Option<PathBuf>,
) -> Vec<(BuildJob, Option<SystemTime>)> {
    let mut sdk_mtimes: HashMap<Origin, Option<SystemTime>> = HashMap::new();
    candidates
        .into_iter()
        .filter_map(|StaleCandidate { key, origin, dir, wasm, built }| {
            let sdk_mtime = *sdk_mtimes.entry(origin).or_insert_with(|| {
                sdk_path_for(origin).as_deref().and_then(|p| walk_newest_mtime(p).0)
            });
            let newest = combine_mtimes(walk_newest_mtime(&dir).0, sdk_mtime);
            let wasm_time = mtime(&wasm);
            // Never rebuild sources we already tried (a failed
            // first build would otherwise retry on every tick).
            let untried = built.is_none_or(|b| newest.is_some_and(|src| src > b));
            let stale = match (newest, wasm_time) {
                (_, None) => untried,
                (Some(src), Some(bin)) => src > bin && untried,
                (None, Some(_)) => false,
            };
            stale.then_some((BuildJob { key, origin, dir, wasm }, newest))
        })
        .collect()
}

fn find_stale_candidates(candidates: Vec<StaleCandidate>) -> Vec<(BuildJob, Option<SystemTime>)> {
    find_stale_candidates_with_sdk(candidates, sdk_for)
}

async fn find_stale(cx: &mut AsyncApp, which: Which) -> Vec<(BuildJob, Option<SystemTime>)> {
    let candidates: Vec<StaleCandidate> = cx.update(|cx| {
        let registry = cx.global::<PluginRegistry>();
        let config = cx.global::<UiConfig>();
        registry
            .entries
            .iter()
            // A bundled built-in ships built; building would write into the app.
            .filter(|e| !e.building && !e.bundled())
            .filter(|e| match &which {
                Which::All => true,
                Which::Live => live(e, registry, config),
                Which::One(key, origin) => *key == e.key && *origin == e.origin,
            })
            .filter_map(|e| {
                Some(StaleCandidate {
                    key: e.key.clone(),
                    origin: e.origin,
                    dir: e.source_dir.clone()?,
                    wasm: e.wasm_path.clone(),
                    built: e.built_mtime,
                })
            })
            .collect()
    });
    if candidates.is_empty() {
        return Vec::new();
    }
    cx.background_spawn(async move { find_stale_candidates(candidates) }).await
}

/// Record the missing-toolchain error on each entry in `stale`.
///
/// When `owned_building` is `false` (jobs were not claimed yet), entries that
/// another pass has already claimed (`entry.building`) are left untouched.
/// When `owned_building` is `true` (caller holds `entry.building`), `building`
/// stays set until the caller finishes any fallback load and clears it.
fn mark_missing_toolchain(
    stale: &[(BuildJob, Option<SystemTime>)],
    owned_building: bool,
    cx: &mut AsyncApp,
) {
    cx.update(|cx| {
        let changed = cx.update_global::<PluginRegistry, _>(|registry, _| {
            let mut changed = false;
            for (job, _) in stale {
                let Some(entry) = registry
                    .entries
                    .iter_mut()
                    .find(|e| e.key == job.key && e.origin == job.origin)
                else {
                    continue;
                };
                if !owned_building && entry.building {
                    continue;
                }
                if entry.error.as_deref() != Some(MISSING_TOOLCHAIN_ERROR)
                    || !entry.last_build_failed
                {
                    entry.error = Some(MISSING_TOOLCHAIN_ERROR.into());
                    entry.last_build_failed = true;
                    changed = true;
                }
            }
            changed
        });
        if changed {
            registry::bump_epoch(cx);
        }
    });
}

fn clear_building_flags(keys: &[(String, Origin)], cx: &mut AsyncApp) {
    if keys.is_empty() {
        return;
    }
    cx.update(|cx| {
        let changed = cx.update_global::<PluginRegistry, _>(|registry, _| {
            let mut changed = false;
            for (key, origin) in keys {
                if let Some(entry) =
                    registry.entries.iter_mut().find(|e| e.key == *key && e.origin == *origin)
                    && entry.building
                {
                    entry.building = false;
                    changed = true;
                }
            }
            changed
        });
        if changed {
            registry::bump_epoch(cx);
        }
    });
}

/// Claim build jobs in one step: another pass (the watcher, `hal build`) may
/// have started building one of them while we were checking.
fn claim_builds(
    stale: Vec<(BuildJob, Option<SystemTime>)>,
    cx: &mut AsyncApp,
) -> Vec<(BuildJob, Option<SystemTime>)> {
    if stale.is_empty() {
        return Vec::new();
    }
    cx.update(|cx| {
        let claimed = cx.update_global::<PluginRegistry, _>(|registry, _| {
            stale
                .into_iter()
                .filter(|(job, _)| {
                    match registry
                        .entries
                        .iter_mut()
                        .find(|e| e.key == job.key && e.origin == job.origin)
                    {
                        Some(entry) if !entry.building => {
                            entry.building = true;
                            // Not for `hal build`: what this build says is
                            // the user's to see, even if it said it before.
                            if entry.quiet_builds == 0 {
                                entry.quiet_error = None;
                            }
                            true
                        }
                        _ => false,
                    }
                })
                .collect::<Vec<_>>()
        });
        registry::bump_epoch(cx);
        claimed
    })
}

fn apply_build_result(
    registry: &mut PluginRegistry,
    job: &BuildJob,
    newest: Option<SystemTime>,
    result: Option<Result<Option<SystemTime>, String>>,
    clear_building: bool,
) -> bool {
    let Some(entry) =
        registry.entries.iter_mut().find(|e| e.key == job.key && e.origin == job.origin)
    else {
        return false;
    };
    if clear_building {
        entry.building = false;
    }
    entry.built_mtime = newest;
    match result {
        Some(Ok(fresh_mtime)) => {
            entry.error = None;
            entry.last_build_failed = false;
            entry.fresh_mtime = fresh_mtime;
            true
        }
        Some(Err(err)) => {
            entry.error = Some(format!("Build failed:\n{err}"));
            entry.last_build_failed = true;
            false
        }
        None => false,
    }
}

async fn run_stale_builds(
    stale: Vec<(BuildJob, Option<SystemTime>)>,
    cx: &mut AsyncApp,
) -> Vec<(String, Origin)> {
    if stale.is_empty() {
        return Vec::new();
    }
    let Some(toolchain) = toolchain::wait(cx).await else {
        // Nothing to build with: keep running what's there, and say why
        // changes aren't showing up.
        mark_missing_toolchain(&stale, false, cx);
        return Vec::new();
    };
    let stale = claim_builds(stale, cx);
    if stale.is_empty() {
        return Vec::new();
    }
    let jobs: Vec<BuildJob> = stale.iter().map(|(j, _)| j.clone()).collect();
    let names: Vec<&str> = jobs.iter().map(|j| j.key.as_str()).collect();
    log!("[plugins] building {}", names.join(", "));
    let started = std::time::Instant::now();
    let results = cx.background_spawn(async move { build_all(&toolchain, &jobs) }).await;
    for (key, _, result) in &results {
        match result {
            Ok(_) => {
                plugin_log!(key, "[plugins] built {key} in {:.1}s", started.elapsed().as_secs_f32())
            }
            Err(err) => plugin_log!(key, "[plugins] {key} failed to build:\n{err}"),
        }
    }
    let mut built = Vec::new();
    cx.update(|cx| {
        cx.update_global::<PluginRegistry, _>(|registry, _| {
            for (job, newest) in &stale {
                // A built-in and the user's copy of it share a key.
                let result = results
                    .iter()
                    .find(|(k, o, _)| *k == job.key && *o == job.origin)
                    .map(|(.., r)| r.clone());
                if apply_build_result(registry, job, *newest, result, true) {
                    built.push((job.key.clone(), job.origin));
                }
            }
        });
        registry::bump_epoch(cx);
    });
    built
}

struct DeferredBuildOutcome {
    job: BuildJob,
    newest: Option<SystemTime>,
    result: Result<Option<SystemTime>, String>,
    elapsed: Duration,
}

/// Build already-claimed non-copy user/project startup plugins in the
/// background, loading `tail_keys` in exact `entries` order so manifest ID
/// ownership stays deterministic. Keeps `building = true` on each claimed
/// plugin until its `load` completes so concurrent `publish`/`watch` passes
/// cannot double-load it.
async fn run_deferred_startup_builds(
    claimed: Vec<(BuildJob, Option<SystemTime>)>,
    tail_keys: Vec<PluginKey>,
    cx: &mut AsyncApp,
) {
    let claimed_keys: Vec<PluginKey> =
        claimed.iter().map(|(j, _)| (j.key.clone(), j.origin)).collect();
    let Some(toolchain) = toolchain::wait(cx).await else {
        mark_missing_toolchain(&claimed, true, cx);
        load_batch(tail_keys, cx).await;
        clear_building_flags(&claimed_keys, cx);
        return;
    };
    let names: Vec<&str> = claimed.iter().map(|(j, _)| j.key.as_str()).collect();
    log!("[plugins] building {} in background", names.join(", "));
    let deferred_set: BTreeSet<PluginKey> = claimed_keys.iter().cloned().collect();
    let (tx, mut rx) = unbounded();
    cx.background_spawn(async move {
        for (job, newest) in claimed {
            let started = std::time::Instant::now();
            let result = build_non_builtin(&toolchain, &job);
            let elapsed = started.elapsed();
            if tx.unbounded_send(DeferredBuildOutcome { job, newest, result, elapsed }).is_err() {
                break;
            }
        }
    })
    .detach();
    let mut ready_results: HashMap<PluginKey, DeferredBuildOutcome> = HashMap::new();
    let mut pending_fresh: Vec<PluginKey> = Vec::new();
    for key in tail_keys {
        if !deferred_set.contains(&key) {
            pending_fresh.push(key);
            continue;
        }
        if !pending_fresh.is_empty() {
            let batch = std::mem::take(&mut pending_fresh);
            load_batch(batch.clone(), cx).await;
            cx.update(|cx| {
                cx.update_global::<PluginRegistry, _>(|r, _| {
                    for k in &batch {
                        r.startup_pending.remove(k);
                    }
                });
            });
        }
        while !ready_results.contains_key(&key) {
            let Some(item) = rx.next().await else { break };
            let item_key = (item.job.key.clone(), item.job.origin);
            ready_results.insert(item_key, item);
        }
        if let Some(DeferredBuildOutcome { job, newest, result, elapsed }) =
            ready_results.remove(&key)
        {
            match &result {
                Ok(_) => plugin_log!(
                    job.key,
                    "[plugins] built {} in {:.1}s",
                    job.key,
                    elapsed.as_secs_f32()
                ),
                Err(err) => plugin_log!(job.key, "[plugins] {} failed to build:\n{err}", job.key),
            }
            cx.update(|cx| {
                cx.update_global::<PluginRegistry, _>(|registry, _| {
                    // Keep `building = true` until `load` finishes so `publish`
                    // and `watch` don't race to load the same build twice.
                    apply_build_result(registry, &job, newest, Some(result), false);
                });
                registry::bump_epoch(cx);
            });
            load(&job.key, job.origin, cx).await;
        }
        cx.update(|cx| {
            cx.update_global::<PluginRegistry, _>(|registry, _| {
                if let Some(entry) =
                    registry.entries.iter_mut().find(|e| e.key == key.0 && e.origin == key.1)
                {
                    entry.building = false;
                }
                registry.startup_pending.remove(&key);
            });
            registry::bump_epoch(cx);
        });
    }
    if !pending_fresh.is_empty() {
        load_batch(pending_fresh, cx).await;
    }
    // Defensive cleanup in case the background build task ended early.
    clear_building_flags(&claimed_keys, cx);
}

/// Build the plugins `which` names whose sources are newer than their last
/// build. Marks them building meanwhile.
async fn rebuild_stale(cx: &mut AsyncApp, which: Which) -> Vec<(String, Origin)> {
    let stale = find_stale(cx, which).await;
    run_stale_builds(stale, cx).await
}

fn commit_loaded(
    key: &str,
    origin: Origin,
    wasm_mtime: SystemTime,
    compiled: anyhow::Result<(wasmtime::component::Component, bool)>,
    cx: &mut AsyncApp,
) {
    let key = key.to_owned();
    cx.update(|cx| {
        let (component, from_cache) = match compiled {
            Ok(compiled) => compiled,
            Err(err) => {
                set_error(&key, origin, Some(format!("{err:#}")), cx);
                return;
            }
        };
        let fresh = cx
            .global::<PluginRegistry>()
            .entries
            .iter()
            .find(|e| e.key == key && e.origin == origin)
            .is_some_and(|e| e.fresh_mtime == Some(wasm_mtime));
        let build = LoadedBuild { wasm_mtime, fresh, from_cache };
        swap_in(&key, origin, &component, build, cx);
    });
}

/// Resolve `.wasm` paths, read their mtimes off the main thread, record
/// `loaded_mtime` on `PluginRegistry`, and spawn parallel `compile_deferred`
/// tasks.
async fn prepare_compile_tasks(
    keys: Vec<PluginKey>,
    cx: &mut AsyncApp,
) -> Vec<(String, Origin, SystemTime, Task<CompileResult>)> {
    if keys.is_empty() {
        return Vec::new();
    }
    let targets: Vec<(String, Origin, PathBuf)> = cx.update(|cx| {
        let registry = cx.global::<PluginRegistry>();
        keys.into_iter()
            .filter_map(|(key, origin)| {
                let wasm = registry
                    .entries
                    .iter()
                    .find(|e| e.key == key && e.origin == origin)
                    .map(|e| e.wasm_path.clone())?;
                Some((key, origin, wasm))
            })
            .collect()
    });
    if targets.is_empty() {
        return Vec::new();
    }
    // Read mtimes off the main thread, then record `loaded_mtime` BEFORE
    // spawning compiles so concurrent `watch`/`publish` passes don't pick up
    // the same build and run `init` twice.
    let timed: Vec<(String, Origin, PathBuf, SystemTime)> = cx
        .background_spawn(async move {
            targets
                .into_iter()
                .filter_map(|(key, origin, wasm)| {
                    let wasm_mtime = mtime(&wasm)?;
                    Some((key, origin, wasm, wasm_mtime))
                })
                .collect()
        })
        .await;
    if timed.is_empty() {
        return Vec::new();
    }
    cx.update(|cx| {
        cx.update_global::<PluginRegistry, _>(|r, _| {
            for (key, origin, _, wasm_mtime) in &timed {
                if let Some(e) = r.entries.iter_mut().find(|e| e.key == *key && e.origin == *origin)
                {
                    e.loaded_mtime = Some(*wasm_mtime);
                }
            }
        });
    });
    let bg = cx.background_executor().clone();
    timed
        .into_iter()
        .map(|(key, origin, wasm, wasm_mtime)| {
            let task = spawn_compile_deferred(&bg, wasm, wasm_mtime);
            (key, origin, wasm_mtime, task)
        })
        .collect()
}

/// Pre-compile every plugin in `keys` in parallel across background threads,
/// persisting new `.cwasm` cache entries asynchronously off the critical path,
/// then instantiate and `swap_in` on the main thread in exact `keys` order.
async fn load_batch(keys: Vec<(String, Origin)>, cx: &mut AsyncApp) {
    for (key, origin, _, task) in prepare_compile_tasks(keys, cx).await {
        let (wasm_mtime, compiled) = task.await;
        commit_loaded(&key, origin, wasm_mtime, compiled, cx);
    }
}

/// Compile (off the main thread) and swap in the current build of a plugin,
/// carrying its state over from the running instance.
async fn load(key: &str, origin: Origin, cx: &mut AsyncApp) {
    load_batch(vec![(key.to_owned(), origin)], cx).await;
}

fn swap_in(
    key: &str,
    origin: Origin,
    component: &wasmtime::component::Component,
    build: LoadedBuild,
    cx: &mut App,
) {
    let (old, previous_serving_id) = {
        let registry = cx.global::<PluginRegistry>();
        let entry = registry.entries.iter().find(|e| e.key == key && e.origin == origin);
        let previous_serving_id = entry
            .and_then(PluginEntry::id)
            .filter(|id| registry.installed(id).is_some_and(|e| e.key == key && e.origin == origin))
            .map(str::to_owned);
        (entry.and_then(|e| e.instance.clone()), previous_serving_id)
    };
    // Ask the running build for its state (unless it crashed).
    let mut previous = old.as_ref().and_then(|old| {
        let mut old = old.try_borrow_mut().ok()?;
        if old.poisoned().is_some() {
            return None;
        }
        old.call(cx, |p, s| p.call_save_state(s)).ok().flatten()
    });
    // The new build reads the running one's storage from disk below. If
    // that save fails too, it starts from the running one's copy instead
    // (id, storage), so its own saves don't drop what's unsaved.
    let unsaved_kv = old.as_ref().and_then(|old| {
        let mut old = old.try_borrow_mut().ok()?;
        let state = old.state();
        state.save_kv(true);
        state.kv_dirty.then(|| (state.plugin_id.clone(), state.kv.clone()))
    });
    let rt = match runtime::runtime() {
        Ok(rt) => rt,
        Err(err) => return set_error(key, origin, Some(format!("{err:#}")), cx),
    };
    let (mut instance, manifest) = match rt.instantiate(component, Default::default(), cx) {
        Ok(pair) => pair,
        Err(err) => {
            return set_error(key, origin, Some(format!("Couldn't start the plugin: {err:#}")), cx);
        }
    };
    // Before it gets anything kept under its id (storage, grants, saved state).
    if let Err(error) = check_id(&manifest.id) {
        return set_error(key, origin, Some(error), cx);
    }
    if let Some(holder) = cx.global::<PluginRegistry>().id_holder(&manifest.id, origin, key) {
        let error = format!(
            "Another plugin already uses the id {}: {}. Give this one an id of its own in its \
             manifest (`manifest(\"<id>\", …)` in its lib.rs).",
            manifest.id,
            describe_entry(holder)
        );
        return set_error(key, origin, Some(error), cx);
    }
    let carried_kv = match unsaved_kv {
        Some((id, kv)) if id == manifest.id => {
            instance.state().kv_dirty = true;
            Some(kv)
        }
        _ => None,
    };
    let carries_kv = carried_kv.is_some();
    instance.state().kv = carried_kv.unwrap_or_else(|| config::load_kv(&manifest.id));
    instance.state().source = Some((origin, key.to_owned()));
    // Lines about the crate (its build) belong to the plugin.
    crate::log::alias(key, &manifest.id);
    // Grants kept by id in older `ui.json`s, before `init` may need them.
    crate::processes::grants::adopt_legacy(&manifest.id, origin, key, cx);
    // A built-in the user's copy of it hides (they share the id): `Some(true)`
    // once the copy has loaded, `Some(false)` while it hasn't (at launch it
    // loads after the built-in, and it may not load at all).
    let copy_loaded = cx.global::<PluginRegistry>().incoming_copy_loaded(key, origin, &manifest.id);
    if old.is_none() {
        // First load after a restart in place: what the plugin saved before it.
        previous = HANDED_OVER_STATE.lock().unwrap_or_else(PoisonError::into_inner).take(
            &source_key(origin, key),
            &manifest.id,
            copy_loaded.is_some(),
        );
    }
    let mut setup = super::requirements::Setup::for_manifest(&manifest, cx);
    if !setup.ready() {
        setup.previous = previous;
    } else if let Err(err) = instance.call_init(cx, previous) {
        return set_error(key, origin, Some(err), cx);
    }
    // It runs as its plugin from here on: what `kv-set` changes is saved. An
    // instance turned away above is dropped with its storage unsaved.
    instance.state().kv_adopted = true;
    // What `init` committed goes to the writer now it's this plugin's storage.
    if !instance.state().kv_commits.is_empty() {
        instance.state().save_kv(false);
    }
    // Its unsaved storage is this one's to save now; the old build, dropped
    // below, would only save an older copy over it.
    if carries_kv && let Some(Ok(mut old)) = old.as_ref().map(|old| old.try_borrow_mut()) {
        old.state().kv_dirty = false;
    }
    let mut effects = std::mem::take(&mut instance.state().effects);
    let plugin_id = manifest.id.clone();
    // What a hidden built-in's `init` asks for would act for its copy, as
    // effects go by id. Dropped once the copy runs; at launch, held until
    // every plugin has loaded (see `release_held_effects`).
    let mut held = Vec::new();
    match copy_loaded {
        Some(true) => effects.clear(),
        Some(false) if !cx.global::<PluginRegistry>().ready => held = std::mem::take(&mut effects),
        _ => {}
    }
    // It cares about everything until it says otherwise (in `init`, applied
    // below).
    super::interests::forget(&plugin_id, cx);
    let serial = instance.state().serial;
    cx.update_global::<PluginRegistry, _>(|registry, _| {
        if let Some(entry) =
            registry.entries.iter_mut().find(|e| e.key == key && e.origin == origin)
        {
            entry.serial = Some(serial);
            entry.instance = Some(Rc::new(RefCell::new(instance)));
            entry.manifest = Some(manifest);
            entry.setup = setup;
            entry.loaded = Some(build);
            entry.generation += 1;
            // Unless this is the previous build, loaded because building newer
            // source failed (at launch, say): that error still stands.
            if !entry.last_build_failed {
                entry.error = None;
            }
            // The new build sets its own (in `init`, applied below).
            entry.runtime_theme.clear();
            entry.view_keys.clear();
            entry.scoped_commands.clear();
            entry.command_states.clear();
            entry.list_drops.clear();
            entry.watch_drags = None;
            entry.watch_references = None;
            entry.drag_cards.clear();
            entry.glide_nodes.clear();
            entry.divider_clicks.clear();
            entry.sliders.clear();
            entry.mentions.clear();
            entry.extensions.clear();
            entry.menus.clear();
            entry.held_effects = held;
        }
    });
    plugin_log!(plugin_id, "[plugins] loaded {plugin_id} ({key})");
    adopt_publications(previous_serving_id.as_deref(), &plugin_id, copy_loaded == Some(true), cx);
    if !effects.is_empty() {
        registry::apply_effects(&plugin_id, effects, cx);
    }
    if let Some(id) = previous_serving_id.as_deref().filter(|id| *id != plugin_id) {
        reload_resuming_builtin(id, cx);
    }
    if !cx.global::<config::UiConfig>().disabled.contains(&plugin_id)
        && cx.global::<PluginRegistry>().installed(&plugin_id).is_some_and(|e| !e.setup.ready())
    {
        super::requirements::check(&plugin_id, cx);
    }
    if cx.global::<PluginRegistry>().ready {
        registry::plugins_changed(cx);
    }
}

/// Clear the outgoing build's publications before applying the new build's
/// init effects. A hidden built-in leaves its serving copy's publications.
pub(crate) fn adopt_publications(previous: Option<&str>, id: &str, hidden: bool, cx: &mut App) {
    let forget = |id, cx: &mut App| {
        super::screen::forget_plugin(id, cx);
        super::hint::forget(id, cx);
        super::notifications::forget(id, cx);
    };
    // If the serving build changed ids, its old id may now belong to the
    // built-in. That build must publish its own entries and values again.
    if let Some(previous) = previous.filter(|previous| *previous != id) {
        super::channels::adopt_serving(previous, cx);
        forget(previous, cx);
    }
    super::channels::adopt_serving(id, cx);
    if !hidden {
        forget(id, cx);
    }
}

/// Whether a manifest id can name a plugin: commands are "<id>/<name>", and
/// its views' key context is `plugin == <id>`, which GPUI can't parse (and
/// panics binding) when the id is empty.
fn check_id(id: &str) -> Result<(), String> {
    let fix = "Give it one in its manifest (`manifest(\"<id>\", …)` in its lib.rs), like \
               `user.notes`.";
    if id.is_empty() {
        Err(format!("The plugin has no id. {fix}"))
    } else if id.contains('/') || id.chars().any(char::is_whitespace) {
        Err(format!("The plugin's id “{id}” can't have slashes or spaces in it. {fix}"))
    } else if crate::computers::ids::is_remote(id) {
        // What another computer's views go by here (`computers::panels`).
        Err(format!("The plugin's id “{id}” can't start with “remote:”. {fix}"))
    } else {
        Ok(())
    }
}

/// At launch, once every plugin has loaded: what built-ins' `init`s asked for
/// while the user's copies of them were loading goes ahead unless the copy
/// loaded and hides the built-in. A copy that didn't load, or that loaded
/// with an id of its own (so isn't a copy after all), leaves the built-in
/// serving its id.
fn release_held_effects(cx: &mut App) {
    let released = cx.update_global::<PluginRegistry, _>(|registry, _| {
        let serving: Vec<bool> =
            registry.entries.iter().map(|e| !registry.hidden_by_copy(&e.key, e.origin)).collect();
        registry
            .entries
            .iter_mut()
            .zip(serving)
            .filter_map(|(e, serving)| {
                let effects = std::mem::take(&mut e.held_effects);
                if !serving || effects.is_empty() {
                    return None;
                }
                Some((e.id()?.to_owned(), effects))
            })
            .collect::<Vec<_>>()
    });
    for (id, effects) in released {
        registry::apply_effects(&id, effects, cx);
    }
}

/// "the built-in files", "notes in your plugin folder", "tasks from the
/// project “x”": which plugin an entry is, for messages.
fn describe_entry(entry: &PluginEntry) -> String {
    match entry.origin {
        Origin::Builtin => format!("the built-in {}", entry.key),
        Origin::User => format!("{} in your plugin folder", entry.key),
        Origin::Project => match entry.project_root().and_then(Path::file_name) {
            Some(name) => format!("{} from the project “{}”", entry.key, name.to_string_lossy()),
            None => format!("the project plugin {}", entry.key),
        },
    }
}

fn set_error(key: &str, origin: Origin, error: Option<String>, cx: &mut App) {
    cx.update_global::<PluginRegistry, _>(|registry, _| {
        if let Some(entry) =
            registry.entries.iter_mut().find(|e| e.key == key && e.origin == origin)
        {
            if let Some(error) = error.as_ref().filter(|e| entry.error.as_ref() != Some(*e)) {
                plugin_log!(entry.id().unwrap_or(key), "[plugins] {key} didn't load: {error}");
            }
            entry.error = error;
        }
    });
    registry::bump_epoch(cx);
}

/// Where [`watch`] and [`probe_sources`] hear that something changed.
struct Wakes {
    /// [`watch`]'s own: a plugin folder changed, or what decides which
    /// plugins there are ([`observe_inputs`]).
    pass: UnboundedSender<()>,
    /// [`probe_sources`]': a plugin folder changed, or plugins came or went.
    probe: UnboundedSender<()>,
}

/// How a wait in [`woken`] ended.
enum Woken {
    /// Something sent a wake-up, or the timeout passed.
    Go,
    /// Nothing can send one any more.
    Closed,
}

/// Wait for a wake-up, or at most `timeout`. Takes every wake-up queued by
/// then, so a burst makes one pass.
async fn woken(
    wake: &mut UnboundedReceiver<()>,
    timeout: Option<Duration>,
    cx: &AsyncApp,
) -> Woken {
    let got = match timeout {
        None => wake.next().await,
        Some(after) => match select(cx.background_executor().timer(after), wake.next()).await {
            Either::Left(_) => Some(()),
            Either::Right((got, _)) => got,
        },
    };
    if got.is_none() {
        return Woken::Closed;
    }
    while wake.try_recv().is_ok() {}
    Woken::Go
}

/// What decides which plugins there are, other than the disk: the projects
/// (trusted, and not asked about yet) and whose live reload is on.
type Inputs = (Vec<PathBuf>, Vec<PathBuf>, BTreeSet<String>);

fn inputs(cx: &App) -> Inputs {
    let (trusted, unasked) = project_folders(cx);
    let live = cx.try_global::<UiConfig>().map(|c| c.live_reload.clone()).unwrap_or_default();
    (trusted, unasked, live)
}

/// Wake [`watch`] when [`inputs`] change: a project opened or trusted, live
/// reload turned on. They live in the app's state and the UI config, so
/// those are observed (cheap to compare on each change).
fn observe_inputs(wake: &UnboundedSender<()>, cx: &mut App) {
    let last = RefCell::new(inputs(cx));
    let wake = wake.clone();
    let check = Rc::new(move |cx: &mut App| {
        let now = inputs(cx);
        if *last.borrow() != now {
            *last.borrow_mut() = now;
            let _ = wake.unbounded_send(());
        }
    });
    let on_config = check.clone();
    cx.observe_global::<UiConfig>(move |cx| on_config(cx)).detach();
    cx.observe(&app_state::get(cx), move |_, cx| check(cx)).detach();
}

/// The file watches [`watch`] holds, by path.
#[derive(Default)]
struct FolderWatches(HashMap<PathBuf, WatchId>);

impl FolderWatches {
    /// Watch what's `wanted`, and stop watching the rest. False if the file
    /// watcher isn't running, so nothing will say when files change.
    fn sync(&mut self, wanted: Vec<(PathBuf, Scope)>, wakes: &Wakes, cx: &mut App) -> bool {
        self.0.retain(|path, id| {
            let keep = wanted.iter().any(|(p, _)| p == path);
            if !keep {
                watcher::unwatch(*id, cx);
            }
            keep
        });
        let mut running = true;
        for (path, scope) in wanted {
            let hash_map::Entry::Vacant(slot) = self.0.entry(path) else {
                continue;
            };
            let (pass, probe) = (wakes.pass.clone(), wakes.probe.clone());
            let shown = slot.key().display().to_string();
            let handler: watcher::Handler = Rc::new(move |change, _| match change {
                Ok(change) => {
                    // A commit or checkout elsewhere in the repository moves
                    // only what the probe shows (branch, commit).
                    if !change.paths.is_empty() || change.rescan {
                        let _ = pass.unbounded_send(());
                    }
                    let _ = probe.unbounded_send(());
                }
                // Not tried again (it could fail on every pass): changes
                // there show on the next pass something else starts.
                Err(err) => log!("[plugins] can't watch {shown} for changes: {err}"),
            });
            match watcher::watch(slot.key(), scope, handler, cx) {
                Ok(id) => {
                    slot.insert(id);
                }
                Err(_) => running = false,
            }
        }
        running
    }
}

/// What [`watch`] watches: the folders plugins are found in, the SDKs they
/// build against, and the `.wasm` of each plugin that loads unasked when it
/// changes (see [`changed_on_disk`]). `projects`: those whose plugins are
/// listed or may be asked about.
fn wanted_watches(projects: &[PathBuf], cx: &App) -> Vec<(PathBuf, Scope)> {
    let mut wanted = Vec::new();
    // A bundled built-in never changes. In the source tree, a project
    // watch skips what git ignores, so building into `plugins/target`
    // wakes nothing (the SDK is in there too).
    if let Some(root) = dev_root() {
        wanted.push((root.to_owned(), Scope::Project));
    } else if let Some(sdk) = upstream::user_sdk_dir() {
        wanted.push((sdk, Scope::Path));
    }
    let user = user_dir();
    wanted.push((user.clone(), Scope::Path));
    wanted.push((upstream::standalone_sdk_dir(), Scope::Path));
    for root in projects {
        wanted.push((root.join(".halicarnassus/plugins"), Scope::Path));
    }
    let registry = cx.global::<PluginRegistry>();
    let config = cx.global::<UiConfig>();
    for entry in &registry.entries {
        let loads_unasked = entry.source_dir.is_none() || live(entry, registry, config);
        // A prebuilt plugin's `.wasm` is in the user's folder, watched already.
        if loads_unasked && !entry.bundled() && !entry.wasm_path.starts_with(&user) {
            wanted.push((entry.wasm_path.clone(), Scope::Path));
        }
    }
    wanted.sort_by(|a, b| a.0.cmp(&b.0));
    wanted.dedup_by(|a, b| a.0 == b.0);
    wanted
}

/// Keep up with the plugin folders: drop plugins whose files are gone, list
/// new ones, rebuild and reload those with live reload on, and load builds
/// of prebuilt plugins that were replaced. Edits to other plugins wait to be
/// published.
///
/// A pass runs when the file watcher says a plugin folder changed, or when
/// the projects, their trust or live reload do ([`observe_inputs`]). While
/// something is settling it runs again after [`RECHECK_AFTER`].
///
/// `projects_seen`: the trusted projects whose plugins are listed already.
/// Plugins of a project trusted (or opened) after that load: the user just
/// asked for them. New plugin folders elsewhere wait to be published.
async fn watch(
    mut projects_seen: Vec<PathBuf>,
    mut wake: UnboundedReceiver<()>,
    wakes: Wakes,
    cx: &mut AsyncApp,
) {
    // Plugins found gone last pass: removed once they're still gone, so a
    // file being saved or checked out doesn't count.
    let mut missing: Vec<(String, Origin)> = Vec::new();
    let mut watches = FolderWatches::default();
    // A first pass right away: things may have changed while plugins loaded.
    let mut again = Some(Duration::ZERO);
    loop {
        // Watched before looking, so a change made meanwhile wakes us again.
        let watching = cx.update(|cx| {
            let (trusted, unasked) = project_folders(cx);
            let projects: Vec<PathBuf> = trusted.into_iter().chain(unasked).collect();
            watches.sync(wanted_watches(&projects, cx), &wakes, cx)
        });
        let timeout = if watching { again } else { Some(RECHECK_AFTER) };
        if let Woken::Closed = woken(&mut wake, timeout, cx).await {
            return;
        }
        let now_missing = gone_from_disk(cx).await;
        let mut removed = false;
        for (key, origin) in now_missing.iter().filter(|e| missing.contains(e)) {
            cx.update(|cx| remove(key, *origin, cx));
            removed = true;
        }
        missing = now_missing;
        // A project the user stopped trusting: its plugins go now, not at
        // the next launch. Trusting it again lists and loads them afresh.
        for (key, origin) in cx.update(|cx| untrusted_project_plugins(cx)) {
            cx.update(|cx| remove(&key, origin, cx));
            removed = true;
        }
        // New plugin folders (created by hand or by Claude) join in.
        let known: Vec<(String, Origin)> = cx.update(|cx| {
            cx.global::<PluginRegistry>()
                .entries
                .iter()
                .map(|e| (e.key.clone(), e.origin))
                .collect()
        });
        let (projects, unasked) = cx.update(|cx| project_folders(cx));
        ask_about_projects(unasked, cx).await;
        let newly_trusted: Vec<PathBuf> =
            projects.iter().filter(|p| !projects_seen.contains(p)).cloned().collect();
        projects_seen.clone_from(&projects);
        let fresh: Vec<Found> = cx
            .background_spawn(async move {
                find_plugins(&projects)
                    .into_iter()
                    .filter(|(key, origin, ..)| !known.iter().any(|(k, o)| k == key && o == origin))
                    .collect()
            })
            .await;
        let to_build: Vec<(String, Origin)> = fresh
            .iter()
            .filter(|(_, origin, dir, _)| {
                *origin == Origin::Project
                    && dir
                        .as_deref()
                        .and_then(|d| d.ancestors().nth(3))
                        .is_some_and(|root| newly_trusted.iter().any(|p| p == root))
            })
            .map(|(key, origin, ..)| (key.clone(), *origin))
            .collect();
        // A prebuilt `.wasm` dropped in has nothing to publish: it loads.
        let mut to_load: Vec<(String, Origin)> = fresh
            .iter()
            .filter(|(_, _, dir, _)| dir.is_none())
            .map(|(key, origin, ..)| (key.clone(), *origin))
            .collect();
        if removed || !fresh.is_empty() {
            let _ = wakes.probe.unbounded_send(());
        }
        if !fresh.is_empty() {
            cx.update(|cx| {
                cx.update_global::<PluginRegistry, _>(|r, _| {
                    r.entries.extend(
                        fresh.into_iter().map(|(key, origin, dir, wasm)| {
                            PluginEntry::new(key, origin, dir, wasm)
                        }),
                    )
                })
            });
        }
        for (key, origin) in to_build {
            rebuild_stale(cx, Which::One(key.clone(), origin)).await;
            // Loaded even when nothing was built: an earlier run built it.
            to_load.push((key, origin));
        }
        to_load.extend(rebuild_stale(cx, Which::Live).await);
        let (changed, unsettled) = changed_on_disk(cx).await;
        to_load.extend(changed);
        to_load.sort();
        to_load.dedup();
        for (key, origin) in to_load {
            load(&key, origin, cx).await;
        }
        // A build that ends wakes nothing: look again until none is left
        // (plugins building were skipped above).
        let building =
            cx.update(|cx| cx.global::<PluginRegistry>().entries.iter().any(|e| e.building));
        again = (!missing.is_empty() || unsettled || building).then_some(RECHECK_AFTER);
    }
}

/// Plugins whose `.wasm` changed since we loaded it, among those it's safe
/// to load unasked: prebuilt ones (replaced by hand) and those with live
/// reload on (built by another window or a terminal). The `.wasm` of any
/// other plugin with source changes whenever something builds it (`cargo
/// build`, `scripts/bundle.sh`) from whatever edits are on disk, so it
/// waits to be published like the edits themselves. And whether one changed
/// too recently to read yet.
async fn changed_on_disk(cx: &mut AsyncApp) -> (Vec<(String, Origin)>, bool) {
    let candidates: Vec<(String, Origin, PathBuf, Option<SystemTime>)> = cx.update(|cx| {
        let registry = cx.global::<PluginRegistry>();
        let config = cx.global::<UiConfig>();
        registry
            .entries
            .iter()
            .filter(|e| !e.building && e.loaded_mtime.is_some())
            .filter(|e| e.source_dir.is_none() || live(e, registry, config))
            .map(|e| (e.key.clone(), e.origin, e.wasm_path.clone(), e.loaded_mtime))
            .collect()
    });
    cx.background_spawn(async move {
        let mut unsettled = false;
        let changed = candidates
            .into_iter()
            .filter(|(_, _, wasm, loaded)| {
                let Some(m) = mtime(wasm).filter(|m| Some(*m) != *loaded) else {
                    return false;
                };
                // Settled for a moment, so we don't read a half-written file.
                let settled = m.elapsed().is_ok_and(|age| age > Duration::from_millis(400));
                unsettled |= !settled;
                settled
            })
            .map(|(key, origin, ..)| (key, origin))
            .collect();
        (changed, unsettled)
    })
    .await
}

/// Plugins whose folder (or, for a prebuilt plugin, `.wasm`) is no longer
/// on disk. Not those building: they're seen to once the build ends.
async fn gone_from_disk(cx: &mut AsyncApp) -> Vec<(String, Origin)> {
    let candidates: Vec<(String, Origin, PathBuf)> = cx.update(|cx| {
        cx.global::<PluginRegistry>()
            .entries
            .iter()
            .filter(|e| !e.building)
            .map(|e| {
                let marker = e
                    .source_dir
                    .as_ref()
                    .map_or_else(|| e.wasm_path.clone(), |dir| dir.join("Cargo.toml"));
                (e.key.clone(), e.origin, marker)
            })
            .collect()
    });
    cx.background_spawn(async move {
        candidates
            .into_iter()
            .filter(|(.., marker)| !marker.is_file())
            .map(|(key, origin, _)| (key, origin))
            .collect()
    })
    .await
}

/// The plugins of projects the user said not to trust (only those: a
/// project closed or not asked about yet keeps what it loaded).
fn untrusted_project_plugins(cx: &App) -> Vec<(String, Origin)> {
    cx.global::<PluginRegistry>()
        .entries
        .iter()
        .filter(|e| !e.building)
        .filter(|e| {
            e.project_root().is_some_and(|root| {
                crate::processes::grants::project_trust(&root.to_string_lossy(), cx) == Some(false)
            })
        })
        .map(|e| (e.key.clone(), e.origin))
        .collect()
}

/// Drop a plugin whose files were deleted, cleaning up as disabling does:
/// its processes, open files, views' catalogs and session state go; its
/// grants, storage and enabled setting stay, in case it comes back. When
/// it was a customized copy, the built-in it shadowed runs again, as after
/// [`reset`].
fn remove(key: &str, origin: Origin, cx: &mut App) {
    let (plugin_id, shared, was_serving) = remove_entry(key, origin, cx);
    if let Some(id) = &plugin_id {
        // Its values go; a built-in going on under its id takes over.
        super::channels::adopt_serving(id, cx);
        if !shared {
            // Watches go by id: a built-in going on under it keeps them.
            super::fs::unwatch_plugin(id, cx);
            crate::textfiles::close_plugin(id);
            #[cfg(target_os = "macos")]
            crate::ui::webview::close_plugin(id);
        }
        crate::processes::kill_plugin(id);
        crate::http::close_plugin(id);
        super::session_store::clear(id);
        if was_serving {
            reload_resuming_builtin(id, cx);
        }
    }
    registry::plugins_changed(cx);
    registry::bump_epoch(cx);
    plugin_log!(key, "[plugins] removed {key}: its files are gone");
}

/// Remove a registry entry and clear its catalog if it owned the id. A
/// hidden built-in being removed must leave the serving copy's catalog alone.
fn remove_entry(key: &str, origin: Origin, cx: &mut App) -> (Option<String>, bool, bool) {
    let (plugin_id, shared, was_serving) = cx.update_global::<PluginRegistry, _>(|r, _| {
        let plugin_id = r
            .entries
            .iter()
            .find(|e| e.key == key && e.origin == origin)
            .and_then(|e| e.id().map(str::to_owned));
        let was_serving = plugin_id
            .as_deref()
            .and_then(|id| r.installed(id))
            .is_some_and(|e| e.key == key && e.origin == origin);
        r.entries.retain(|e| !(e.key == key && e.origin == origin));
        if origin == Origin::User {
            r.updates.remove(key);
        }
        // A customized copy's built-in goes on under the same id.
        let shared =
            plugin_id.as_deref().is_some_and(|id| r.entries.iter().any(|e| e.id() == Some(id)));
        (plugin_id, shared, was_serving)
    });
    if let Some(id) = &plugin_id
        && (!shared || was_serving)
    {
        super::screen::forget_plugin(id, cx);
    }
    (plugin_id, shared, was_serving)
}

// ---- Commands from the UI --------------------------------------------------------------

/// The entry the plugin `id` names (a manifest id or a crate name; see
/// `PluginRegistry::named`).
fn target_of(id: &str, cx: &App) -> Option<(String, Origin)> {
    cx.global::<PluginRegistry>().named(id).map(|e| (e.key.clone(), e.origin))
}

/// The customized built-in `id` names: its crate key, the user's copy's
/// folder and the built-in's.
fn customized(id: &str, cx: &App) -> Result<(String, PathBuf, PathBuf), String> {
    let registry = cx.global::<PluginRegistry>();
    let entry = registry.named(id).ok_or_else(|| format!("There's no plugin called {id}."))?;
    let pair = match entry.origin {
        Origin::User => registry.builtin_of(entry).map(|builtin| (entry, builtin)),
        Origin::Builtin => registry.copy_of(entry).map(|copy| (copy, entry)),
        Origin::Project => None,
    };
    let (copy, builtin) = pair.ok_or_else(|| format!("{id} isn't a customized built-in."))?;
    match (&copy.source_dir, &builtin.source_dir) {
        (Some(ours), Some(theirs)) => Ok((copy.key.clone(), ours.clone(), theirs.clone())),
        _ => Err(format!("{id} isn't a customized built-in.")),
    }
}

/// Rebuild (if needed) and reload the plugin `id` (its user copy, if any).
pub fn reload_by_id(id: &str, cx: &mut App) {
    if let Some((key, origin)) = target_of(id, cx) {
        reload(key, origin, cx);
    }
}

/// Rebuild (if needed) and reload one registry entry.
pub fn reload_entry(key: &str, origin: Origin, cx: &mut App) {
    reload(key.to_owned(), origin, cx);
}

/// Reload the built-in taking over a previously served id so its `init`
/// publishes on its own behalf now that the copy no longer hides it.
fn reload_resuming_builtin(id: &str, cx: &mut App) {
    let key = cx
        .global::<PluginRegistry>()
        .installed(id)
        .filter(|entry| entry.origin == Origin::Builtin)
        .map(|entry| entry.key.clone());
    if let Some(key) = key {
        reload_entry(&key, Origin::Builtin, cx);
    }
}

/// Publish one plugin for the user (Load changes, Reload): what goes wrong
/// is toasted, even if `hal build` was told about it already.
fn reload(key: String, origin: Origin, cx: &mut App) {
    cx.update_global::<PluginRegistry, _>(|r, _| {
        if let Some(entry) = r.entries.iter_mut().find(|e| e.key == key && e.origin == origin) {
            entry.quiet_error = None;
        }
    });
    cx.spawn(async move |cx| publish(&key, origin, true, cx).await).detach();
}

pub fn reload_all(cx: &mut App) {
    cx.spawn(async move |cx| {
        let keys: Vec<(String, Origin)> = cx.update(|cx| {
            cx.update_global::<PluginRegistry, _>(|r, _| r.fatal = None);
            cx.global::<PluginRegistry>()
                .entries
                .iter()
                .map(|e| (e.key.clone(), e.origin))
                .collect()
        });
        rebuild_stale(cx, Which::All).await;
        load_batch(keys, cx).await;
    })
    .detach();
}

/// Build the plugin `id` now if its source changed, load the result, and say
/// how it went: `Err` carries the compiler (or load, or crash) error. This
/// publishes it for `hal build`: the error goes back to the caller (the
/// editor, usually Claude), so it isn't toasted at the user.
pub async fn rebuild_now(id: &str, cx: &mut AsyncApp) -> Result<(), String> {
    let target = cx.update(|cx| target_of(id, cx));
    let Some((key, origin)) = target else {
        return Err(format!("There's no plugin called {id}."));
    };
    let bundled = cx.update(|cx| {
        cx.global::<PluginRegistry>()
            .entries
            .iter()
            .any(|e| e.key == key && e.origin == origin && e.bundled())
    });
    if bundled {
        return Err(format!(
            "{id} ships built with the app, which doesn't rebuild its own plugins. To change it, \
             `hal customize {id}` makes your own copy of it to edit and build."
        ));
    }
    let set_quiet = |quiet: bool, cx: &mut AsyncApp| {
        cx.update(|cx| {
            cx.update_global::<PluginRegistry, _>(|r, _| {
                if let Some(entry) =
                    r.entries.iter_mut().find(|e| e.key == key && e.origin == origin)
                {
                    if quiet {
                        entry.quiet_builds += 1;
                    } else {
                        entry.quiet_builds = entry.quiet_builds.saturating_sub(1);
                        entry.quiet_error.clone_from(&entry.error);
                    }
                }
            });
            registry::bump_epoch(cx);
        });
    };
    set_quiet(true, cx);
    publish(&key, origin, false, cx).await;
    set_quiet(false, cx);
    let state = cx.update(|cx| {
        cx.global::<PluginRegistry>()
            .entries
            .iter()
            .find(|e| e.key == key && e.origin == origin)
            .map(|e| {
                let crash = e.instance.as_ref().and_then(|i| {
                    i.try_borrow().ok().and_then(|i| i.poisoned().map(str::to_owned))
                });
                (crash.or_else(|| e.error.clone()), e.running())
            })
    });
    match state {
        Some((Some(error), _)) => Err(error),
        Some((None, true)) => Ok(()),
        Some((None, false)) => Err(format!("{id} isn't running.")),
        None => Err(format!("{id} is gone.")),
    }
}

/// Build one plugin if its source changed, and load the result: publishing
/// it. Loads when there's a new build or what runs isn't the build on disk
/// (or crashed); with `reload_current`, also reloads a running build that's
/// current, unless a failed build is what it has to show (reloading would
/// hide that error and change nothing).
async fn publish(key: &str, origin: Origin, reload_current: bool, cx: &mut AsyncApp) {
    let building = |cx: &mut AsyncApp| {
        cx.update(|cx| {
            cx.global::<PluginRegistry>()
                .entries
                .iter()
                .any(|e| e.key == key && e.origin == origin && e.building)
        })
    };
    // Let a build already under way finish, build if still needed, and wait
    // again in case another pass claimed that build.
    while building(cx) {
        cx.background_executor().timer(Duration::from_millis(150)).await;
    }
    let built = !rebuild_stale(cx, Which::One(key.to_owned(), origin)).await.is_empty();
    while building(cx) {
        cx.background_executor().timer(Duration::from_millis(150)).await;
    }
    // Whether the running instance comes from the build on disk, and
    // whether a failed build is the error to keep showing.
    let (current, failed) = cx.update(|cx| {
        cx.global::<PluginRegistry>()
            .entries
            .iter()
            .find(|e| e.key == key && e.origin == origin)
            .map_or((false, false), |e| {
                let current = e.running()
                    && e.loaded_mtime.is_some()
                    && e.loaded_mtime == mtime(&e.wasm_path);
                (current, e.last_build_failed)
            })
    });
    if built || !current || (reload_current && !failed) {
        load(key, origin, cx).await;
    }
}

/// The folder to edit for plugin `id`: the user's copy if there is one; a
/// built-in in place when running from the source tree; otherwise a fresh
/// copy of the built-in in the user's plugin folder (which then replaces it).
/// Returns (plugin id, display name, folder).
pub fn source_for_editing(id: &str, cx: &mut App) -> Result<(String, String, PathBuf), String> {
    let registry = cx.global::<PluginRegistry>();
    let entry = registry.named(id).ok_or_else(|| format!("There's no plugin called {id}."))?;
    let manifest = entry
        .manifest
        .as_ref()
        .or_else(|| registry.builtin_of(entry).and_then(|b| b.manifest.as_ref()));
    let plugin_id = manifest.map_or_else(|| id.to_owned(), |m| m.id.clone());
    let name = manifest.map_or_else(|| entry.key.clone(), |m| m.name.clone());
    let (key, origin, dir) = (entry.key.clone(), entry.origin, entry.source_dir.clone());
    // `named` gives the user's copy of a built-in when there is one.
    if origin != Origin::Builtin {
        let dir = dir
            .ok_or_else(|| format!("{plugin_id} has no source to edit (it's a prebuilt .wasm)."))?;
        return Ok((plugin_id, name, dir));
    }
    let builtin =
        dir.ok_or_else(|| format!("{plugin_id} has no source to edit (it's a prebuilt .wasm)."))?;
    if running_from_source() {
        return Ok((plugin_id, name, builtin));
    }
    // A plugin of the user's with the built-in's crate name but another id
    // is a plugin of its own: don't take its folder for the copy.
    if let Some(other) = registry.entries.iter().find(|e| e.origin == Origin::User && e.key == key)
    {
        let place = other.source_dir.as_ref().unwrap_or(&other.wasm_path);
        return Err(format!(
            "Your plugin folder already has a plugin named {key} ({}), so a copy of {plugin_id} can't go \
             there. Rename that plugin's crate to customize {plugin_id}.",
            place.display()
        ));
    }
    let dir = eject(&key, &builtin)
        .map_err(|e| format!("Couldn't copy {plugin_id} to your plugin folder: {e:#}"))?;
    let wasm = wasm_path(&user_target_dir(), &key);
    cx.update_global::<PluginRegistry, _>(|r, _| {
        r.entries.push(PluginEntry::new(key.clone(), Origin::User, Some(dir.clone()), wasm));
    });
    reload(key, Origin::User, cx);
    Ok((plugin_id, name, dir))
}

/// Open a thread on a plugin's source (see `source_for_editing`).
pub fn customize(id: &str, cx: &mut App) {
    match source_for_editing(id, cx) {
        Ok((plugin_id, name, dir)) => {
            let state = app_state::get(cx);
            state.update(cx, |s, cx| {
                s.open_plugin_thread(&plugin_id, dir, format!("Customize {name}"), None, cx)
            });
        }
        Err(err) => log!("[plugins] {err}"),
    }
}

/// Copy a built-in plugin's source into the user's plugin folder, recording
/// the built-in as the copy's base for future updates.
fn eject(key: &str, source: &Path) -> anyhow::Result<PathBuf> {
    let dest = user_dir().join(key);
    if dest.exists() && !upstream::base_dir(key).exists() {
        anyhow::bail!("{} is already there", dest.display());
    }
    if !dest.exists() {
        let sdk = upstream::user_sdk_dir()
            .ok_or_else(|| anyhow::anyhow!("the plugin SDK isn't available"))?;
        let mut files = upstream::read_files(source);
        if let Some(manifest) = files.get_mut(Path::new("Cargo.toml")) {
            *manifest = upstream::standalone_manifest(&String::from_utf8_lossy(manifest), &sdk)
                .into_bytes();
        }
        std::fs::create_dir_all(&dest)
            .with_context(|| format!("couldn't create {}", dest.display()))?;
        upstream::write_files(&dest, &files)
            .with_context(|| format!("couldn't write {}", dest.display()))?;
        upstream::record_base(key, source)
            .with_context(|| format!("couldn't write {}", upstream::base_dir(key).display()))?;
    }
    Ok(dest)
}

/// Before discovery: refresh the SDK copy user plugins build against, and
/// point every user plugin at it (the app may have moved since).
fn prepare_user_plugins() {
    if let Err(err) = upstream::sync_sdk() {
        log!("[plugins] couldn't refresh the plugin SDK: {err:#}");
    }
    let Some(sdk) = upstream::user_sdk_dir() else { return };
    for dir in sorted_dirs(&user_dir()) {
        let manifest = dir.join("Cargo.toml");
        if !manifest.exists() {
            continue;
        }
        match upstream::repoint_sdk(&manifest, &sdk) {
            Ok(true) => log!("[plugins] pointed {} at {}", dir.display(), sdk.display()),
            Ok(false) => {}
            Err(err) => log!("[plugins] couldn't update {}: {err}", manifest.display()),
        }
    }
}

// ---- Updates to customized built-ins ----------------------------------------------------

/// Merge newer built-ins into the user's copies of them (see `upstream`).
async fn check_updates(cx: &mut AsyncApp) {
    let pairs: Vec<(String, PathBuf, PathBuf)> = cx.update(|cx| {
        let registry = cx.global::<PluginRegistry>();
        registry
            .entries
            .iter()
            .filter_map(|user| {
                let builtin = registry.builtin_of(user)?;
                Some((user.key.clone(), user.source_dir.clone()?, builtin.source_dir.clone()?))
            })
            .collect()
    });
    set_aside_stale_bases(cx).await;
    if pairs.is_empty() {
        return;
    }
    let toolchain = toolchain::wait(cx).await;
    let outcomes: Vec<(String, Outcome)> = cx
        .background_spawn(async move {
            pairs
                .into_iter()
                .map(|(key, ours, builtin)| {
                    let outcome = upstream::check(&key, &ours, &builtin, toolchain.as_ref());
                    (key, outcome)
                })
                .collect()
        })
        .await;
    cx.update(|cx| {
        let applied = cx.update_global::<PluginRegistry, _>(|registry, _| {
            let mut applied = Vec::new();
            for (key, outcome) in outcomes {
                match outcome {
                    Outcome::Pending(update) => {
                        plugin_log!(key, "[plugins] an update to {key} needs merging by hand");
                        registry.updates.insert(key, update);
                    }
                    other => {
                        registry.updates.remove(&key);
                        if other == Outcome::Applied {
                            plugin_log!(
                                key,
                                "[plugins] merged the new built-in {key} into your copy"
                            );
                            applied.push(key);
                        }
                    }
                }
            }
            applied
        });
        registry::bump_epoch(cx);
        // A clean merge was checked to build: publish it.
        for key in applied {
            reload(key, Origin::User, cx);
        }
    });
}

/// Move aside the base recorded for a plugin of the user's that only shares
/// a built-in's crate name (both have loaded, with different ids): older
/// builds took it for a copy of the built-in and recorded one, which would
/// make it look like a copy whenever it doesn't load. Kept in the backups
/// folder rather than deleted: a real copy whose id changed (in an update,
/// or for a moment while being edited) can get it back from there.
async fn set_aside_stale_bases(cx: &mut AsyncApp) {
    let keys: Vec<String> = cx.update(|cx| {
        let registry = cx.global::<PluginRegistry>();
        registry
            .entries
            .iter()
            .filter(|e| e.origin == Origin::User)
            .filter(|user| {
                registry.entries.iter().any(|b| {
                    b.origin == Origin::Builtin
                        && b.key == user.key
                        && b.id().is_some()
                        && user.id().is_some()
                        && b.id() != user.id()
                })
            })
            .map(|e| e.key.clone())
            .collect()
    });
    if keys.is_empty() {
        return;
    }
    cx.background_spawn(async move {
        for key in keys {
            match upstream::set_base_aside(&key) {
                Ok(Some(dest)) => log!(
                    "[plugins] your {key} isn't a copy of the built-in {key} (another id): moved its merge base to {}",
                    dest.display()
                ),
                Ok(None) => {}
                Err(err) => plugin_log!(key, "[plugins] couldn't move the merge base of {key} aside: {err}"),
            }
        }
    })
    .await;
}

/// Check for updates again (e.g. once a toolchain is there to verify merges).
pub fn recheck_updates(cx: &mut App) {
    cx.spawn(async move |cx| check_updates(cx).await).detach();
}

/// *Merge with agent*: write the pending merge into the user's copy (with
/// conflict markers) and open a thread to finish it.
pub fn merge_update(id: &str, cx: &mut App) -> Result<PathBuf, String> {
    let (key, ours, builtin) = customized(id, cx)?;
    let pending = cx.global::<PluginRegistry>().updates.get(&key).cloned();
    let handoff = upstream::hand_off(&key, &ours, &builtin).map_err(|e| format!("{e:#}"))?;
    cx.update_global::<PluginRegistry, _>(|r, _| {
        r.updates.remove(&key);
    });
    registry::bump_epoch(cx);
    let (plugin_id, name) = {
        let entries = &cx.global::<PluginRegistry>().entries;
        let manifest = entries
            .iter()
            .filter(|e| e.key == key && e.origin != Origin::Project)
            .find_map(|e| e.manifest.as_ref());
        (
            manifest.map_or_else(|| id.to_owned(), |m| m.id.clone()),
            manifest.map_or_else(|| key.clone(), |m| m.name.clone()),
        )
    };
    let problem = if handoff.conflicts.is_empty() {
        let error = pending.and_then(|p| p.build_error).unwrap_or_default();
        format!("The merge had no conflicts, but it doesn't build:\n\n```\n{error}\n```")
    } else {
        format!(
            "These files have conflicts, marked diff3-style (`<<<<<<< ours` is the user's version, \
             `||||||| original` the built-in they started from, `>>>>>>> theirs` the new built-in): {}",
            handoff.conflicts.join(", ")
        )
    };
    let message = format!(
        "Halicarnassus was updated, and the built-in version of this plugin changed since it was \
         customized. I've merged the new version into this folder. {problem}\n\nFinish the merge: \
         keep the user's changes while adopting the new version's fixes and API changes, remove \
         every conflict marker, and make it build. For reference, the user's version before the \
         merge is in {backup}/yours, the built-in it was based on in {backup}/old-builtin, and the \
         new built-in in {builtin}.",
        backup = handoff.backup.display(),
        builtin = builtin.display(),
    );
    let state = app_state::get(cx);
    state.update(cx, |s, cx| {
        s.open_plugin_thread(&plugin_id, ours.clone(), format!("Update {name}"), Some(message), cx)
    });
    Ok(ours)
}

/// Stop using the user's copy of a built-in: move it to a backup folder and
/// let the built-in run again. Returns the backup.
pub fn reset(id: &str, cx: &mut App) -> Result<PathBuf, String> {
    let (key, ours, _) = customized(id, cx)?;
    let backup = upstream::retire(&key, &ours)
        .map_err(|e| format!("Couldn't move your copy aside: {e:#}"))?;
    let plugin_ids: Vec<(String, bool, bool)> = cx.update_global::<PluginRegistry, _>(|r, _| {
        #[expect(
            clippy::needless_collect,
            reason = "the ids are taken before `retain` removes their entries"
        )]
        let ids: Vec<_> = r
            .entries
            .iter()
            .filter(|e| e.key == key && e.origin == Origin::User)
            .filter_map(|entry| {
                let id = entry.id()?;
                let was_serving =
                    r.installed(id).is_some_and(|e| e.key == entry.key && e.origin == entry.origin);
                Some((id.to_owned(), was_serving))
            })
            .collect();
        r.entries.retain(|e| !(e.key == key && e.origin == Origin::User));
        r.updates.remove(&key);
        // Whether the built-in goes on under the same id.
        ids.into_iter()
            .map(|(id, was_serving)| {
                let shared = r.entries.iter().any(|e| e.id() == Some(id.as_str()));
                (id, shared, was_serving)
            })
            .collect()
    });
    // The copy's processes and session state go with it, and its file
    // watches unless the built-in has its id (watches go by id; the
    // built-in may have set the same ones).
    for (plugin_id, shared, was_serving) in plugin_ids {
        super::channels::adopt_serving(&plugin_id, cx);
        if was_serving {
            super::screen::forget_plugin(&plugin_id, cx);
        }
        crate::processes::kill_plugin(&plugin_id);
        crate::http::close_plugin(&plugin_id);
        super::session_store::clear(&plugin_id);
        if !shared {
            super::fs::unwatch_plugin(&plugin_id, cx);
        }
        if was_serving {
            reload_resuming_builtin(&plugin_id, cx);
        }
    }
    registry::plugins_changed(cx);
    registry::bump_epoch(cx);
    plugin_log!(key, "[plugins] back to the built-in {key}; your copy is in {}", backup.display());
    Ok(backup)
}

// ---- Creating plugins -------------------------------------------------------------------

/// Scaffold a new plugin in the user's plugin folder and start building it.
/// With `show`, its panel opens in a pane (showing a placeholder until the
/// first build loads). The files are written off the main thread. Returns
/// its id and folder.
pub async fn create_files(
    name: &str,
    idea: &str,
    show: bool,
    cx: &mut AsyncApp,
) -> Result<(String, PathBuf), String> {
    let (name, idea) = (plugin_name(name).to_owned(), idea.to_owned());
    let (crate_name, dir) =
        cx.background_executor().spawn(async move { scaffold_new(&name, &idea) }).await?;
    let id = format!("user.{crate_name}");
    cx.update(|cx| {
        let wasm = wasm_path(&user_target_dir(), &crate_name);
        cx.update_global::<PluginRegistry, _>(|r, _| {
            r.entries.push(PluginEntry::new(
                crate_name.clone(),
                Origin::User,
                Some(dir.clone()),
                wasm,
            ));
        });
        reload(crate_name, Origin::User, cx);
        if show {
            registry::open(
                format!("panel:{id}/main"),
                super::runtime::t::Placement::Beside,
                "hal",
                cx,
            );
        }
    });
    Ok((id, dir))
}

/// The name a new plugin goes by: `name`, or a stand-in when it's blank.
fn plugin_name(name: &str) -> &str {
    if name.trim().is_empty() { "My plugin" } else { name.trim() }
}

/// The crate name for a new plugin called `name`: its letters and digits in
/// lower case, the rest made hyphens.
fn plugin_slug(name: &str) -> String {
    let s: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if s.is_empty() { "plugin".to_owned() } else { s }
}

/// Write a new plugin called `name` into the first free folder of the
/// user's plugin folder named after it ([`plugin_slug`], then `-2`, `-3`..).
/// Returns its crate name and folder. Touches the disk: not on the main
/// thread.
fn scaffold_new(name: &str, idea: &str) -> Result<(String, PathBuf), String> {
    let slug = plugin_slug(name);
    let dir = claim_folder(&user_dir(), &slug)
        .map_err(|e| format!("Couldn't create the plugin: {e:#}"))?;
    let crate_name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let id = format!("user.{crate_name}");
    if let Err(err) = scaffold(&dir, &crate_name, &id, name, idea) {
        // The folder is new (`claim_folder` made it), so nothing else is in
        // it: gone, the next try gets the same name.
        if let Err(cleanup) = std::fs::remove_dir_all(&dir) {
            log!("[plugins] couldn't remove {}: {cleanup}", dir.display());
        }
        return Err(format!("Couldn't create the plugin: {err:#}"));
    }
    Ok((crate_name, dir))
}

/// Make the first of `<parent>/<slug>`, `<slug>-2`, `<slug>-3`.. that isn't
/// there yet. Made, not just looked for, so two plugins created at once
/// each get a folder of their own.
fn claim_folder(parent: &Path, slug: &str) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(parent)
        .with_context(|| format!("couldn't create {}", parent.display()))?;
    let mut dir = parent.join(slug);
    let mut n = 2;
    loop {
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                dir = parent.join(format!("{slug}-{n}"));
                n += 1;
            }
            Err(err) => {
                return Err(err).with_context(|| format!("couldn't create {}", dir.display()));
            }
        }
    }
}

/// Scaffold a new plugin, open its panel in a pane, and ask the agent to build it.
pub fn create(name: &str, idea: &str, cx: &mut App) {
    let (name, idea) = (name.to_owned(), idea.to_owned());
    cx.spawn(async move |cx| {
        let (id, dir) = match create_files(&name, &idea, true, cx).await {
            Ok(created) => created,
            Err(err) => {
                log!("[plugins] {err}");
                return;
            }
        };
        let message = format!(
            "Build this plugin: {idea}\n\n(This folder has a skeleton that already builds and \
             is showing in the app as the panel “{id}/main”, in a pane of its own.)"
        );
        let title = plugin_name(&name).to_owned();
        cx.update(|cx| {
            let state = app_state::get(cx);
            state.update(cx, |s, cx| s.open_plugin_thread(&id, dir, title, Some(message), cx));
        });
    })
    .detach();
}

fn scaffold(dir: &Path, crate_name: &str, id: &str, name: &str, idea: &str) -> anyhow::Result<()> {
    let sdk = upstream::user_sdk_dir()
        .ok_or_else(|| anyhow::anyhow!("the plugin SDK isn't available"))?;
    let src = dir.join("src");
    std::fs::create_dir_all(&src).with_context(|| format!("couldn't create {}", src.display()))?;
    let manifest = dir.join("Cargo.toml");
    std::fs::write(
        &manifest,
        format!(
            r#"[package]
name = "{crate_name}"
version = "0.1.0"
edition = "2024"
publish = false

[lib]
crate-type = ["cdylib"]

[dependencies]
hal-sdk = {{ path = {sdk:?} }}

[workspace]

[profile.release]
opt-level = "s"
codegen-units = 16
strip = true
panic = "abort"
"#,
            sdk = sdk.display().to_string()
        ),
    )
    .with_context(|| format!("couldn't write {}", manifest.display()))?;
    let doc = idea.lines().fold(String::new(), |mut doc, l| {
        doc.push_str("//! ");
        doc.push_str(l);
        doc.push('\n');
        doc
    });
    let lib = src.join("lib.rs");
    std::fs::write(
        &lib,
        format!(
            r#"//! {name}
//!
{doc}//!
//! Saving doesn't change the running app: publish edits with `hal build {id}`.

use hal_sdk::*;

#[derive(Default)]
struct Plugin_ {{}}

impl Plugin for Plugin_ {{
    fn manifest(&self) -> Manifest {{
        manifest({id:?}, {name:?})
            .description({idea_short:?})
            .panel("main", {name:?})
            .build()
    }}

    fn render(&mut self, _view: &ViewInfo) -> El {{
        div()
            .size_full()
            .p(16.)
            .flex_col()
            .gap(8.)
            .child(text({name:?}).semibold())
            .child(text("Building this plugin…").text_sm().text_color("text-muted"))
    }}
}}

export_plugin!(Plugin_);
"#,
            idea_short = idea.lines().next().unwrap_or_default(),
        ),
    )
    .with_context(|| format!("couldn't write {}", lib.display()))?;
    Ok(())
}

/// Appended to the system prompt of threads working on a plugin's source.
/// The know-how itself is in the `halicarnassus:ui-plugins` skill (see
/// `skill`), which every thread can load when it's needed.
pub fn plugin_thread_prompt(plugin_id: &str, dir: &Path) -> String {
    format!(
        "This thread works on the Halicarnassus plugin `{plugin_id}`, whose source is this folder \
         ({dir}). It is running in the app window the user is looking at. Saving doesn't change \
         what runs: when a round of edits is done, publish it with `hal build {plugin_id}`, which \
         loads it into the window or prints the compiler errors for you to fix. Before changing \
         anything, read the `{skill}` skill at {skill_path}.",
        skill_path = super::skill::plugin_dir().join("skills/ui-plugins/SKILL.md").display(),
        dir = dir.display(),
        skill = super::skill::SKILL,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog_entry(reference: &str, resolves_in_place: bool) -> runtime::t::CatalogEntry {
        runtime::t::CatalogEntry {
            reference: reference.into(),
            title: "New viewer".into(),
            icon: None,
            detail: None,
            busy: false,
            status: None,
            keywords: Vec::new(),
            resolves_in_place,
        }
    }

    fn catalog_instance(cx: &mut App) -> Rc<RefCell<runtime::Instance>> {
        let rt = runtime::runtime().unwrap();
        let component = fixture_component(include_bytes!("fixtures/compat_probe.wasm"));
        let (instance, _) = rt.instantiate(&component, Default::default(), cx).unwrap();
        Rc::new(RefCell::new(instance))
    }

    fn fixture_component(wasm: &[u8]) -> wasmtime::component::Component {
        wasmtime::component::Component::new(runtime::runtime().unwrap().engine(), wasm).unwrap()
    }

    fn fixture_build() -> LoadedBuild {
        LoadedBuild { wasm_mtime: SystemTime::UNIX_EPOCH, fresh: false, from_cache: false }
    }

    #[test]
    fn removing_a_customized_copy_clears_its_publications_for_the_shared_id() {
        use crate::plugins::{registry::tests::entry, screen};

        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            let instance = catalog_instance(cx);
            let key = "viewer";
            let id = "test.viewer";
            let loaded_entry = |origin| {
                let mut entry = entry(key, origin, id);
                entry.instance = Some(instance.clone());
                entry
            };
            cx.set_global(registry::tests::registry(vec![
                loaded_entry(Origin::Builtin),
                loaded_entry(Origin::User),
            ]));
            screen::publish(id, vec![catalog_entry("x:new", true)], cx);
            remove_entry(key, Origin::Builtin, cx);
            assert_eq!(screen::published(cx)[0].1.reference, "x:new");
            cx.global_mut::<PluginRegistry>().entries.push(loaded_entry(Origin::Builtin));
            remove_entry(key, Origin::User, cx);
            assert_eq!(
                cx.global::<PluginRegistry>().installed(id).unwrap().origin,
                Origin::Builtin
            );
            assert!(screen::published(cx).is_empty());
        });
    }

    const COPY_ID: &str = "test.copy";
    const CATALOG_PROBE_ID: &str = "test.catalog-probe";
    const CATALOG_PROBE: &[u8] = include_bytes!("fixtures/catalog_probe.wasm");

    fn catalog_after_builtin_rename(outgoing: &str, copy_id: &str) -> Vec<(String, bool)> {
        use crate::plugins::{
            registry::tests::{bare_app, entry},
            screen,
        };

        let app = bare_app();
        app.update(|cx| {
            let instance = catalog_instance(cx);
            let key = "viewer";
            let mut builtin = entry(key, Origin::Builtin, outgoing);
            builtin.instance = Some(instance.clone());
            let mut copy = entry(key, Origin::User, copy_id);
            copy.instance = Some(instance);
            cx.set_global(registry::tests::registry(vec![builtin, copy]));
            screen::publish(copy_id, vec![catalog_entry("x:new", false)], cx);
            let component = fixture_component(CATALOG_PROBE);
            swap_in(key, Origin::Builtin, &component, fixture_build(), cx);
            assert_eq!(cx.global::<PluginRegistry>().entries[0].id(), Some(CATALOG_PROBE_ID));
            let mut published: Vec<_> = screen::published(cx)
                .into_iter()
                .map(|(id, entry)| (id, entry.resolves_in_place))
                .collect();
            published.sort();
            published
        })
    }

    #[test]
    fn a_builtin_renamed_to_its_copys_id_preserves_the_copys_publications() {
        assert_eq!(
            catalog_after_builtin_rename("test.previous", CATALOG_PROBE_ID),
            [(CATALOG_PROBE_ID.into(), false)]
        );
    }

    #[test]
    fn a_builtin_renamed_away_from_its_copys_id_applies_its_init_publications() {
        assert_eq!(
            catalog_after_builtin_rename(COPY_ID, COPY_ID),
            [(CATALOG_PROBE_ID.into(), true), (COPY_ID.into(), false)]
        );
    }

    fn assert_resuming_builtin_republishes(change: impl FnOnce(&str, &mut App)) {
        use crate::plugins::{
            registry::tests::{bare_app, entry},
            screen,
        };

        let app = bare_app();
        let key = format!("catalog-{}", uuid::Uuid::new_v4());
        let dir = crate::store::data_dir().join(&key);
        let builtin_dir = dir.join("builtin");
        let user_dir = dir.join("copy");
        std::fs::create_dir_all(&builtin_dir).unwrap();
        std::fs::create_dir_all(&user_dir).unwrap();
        let wasm = dir.join("catalog-probe.wasm");
        std::fs::write(&wasm, CATALOG_PROBE).unwrap();

        app.update(|cx| {
            let mut builtin = entry(&key, Origin::Builtin, CATALOG_PROBE_ID);
            builtin.source_dir = Some(builtin_dir);
            builtin.wasm_path = wasm;
            let mut copy = entry(&key, Origin::User, CATALOG_PROBE_ID);
            copy.source_dir = Some(user_dir);
            copy.instance = Some(catalog_instance(cx));
            cx.set_global(registry::tests::registry(vec![builtin, copy]));
            swap_in(&key, Origin::Builtin, &fixture_component(CATALOG_PROBE), fixture_build(), cx);
            assert!(screen::published(cx).is_empty(), "the hidden init was suppressed");
            screen::publish(CATALOG_PROBE_ID, vec![catalog_entry("x:new", false)], cx);
            assert_eq!(screen::published(cx)[0].1.title, "New viewer");
            change(&key, cx);
            assert!(screen::published(cx).is_empty(), "the copy's offer is already gone");
        });
        app.run_until_parked();
        let published = app.update(|cx| {
            screen::published(cx)
                .into_iter()
                .map(|(id, entry)| (id, entry.title, entry.resolves_in_place))
                .collect::<Vec<_>>()
        });
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(published, [(CATALOG_PROBE_ID.into(), "Built-in launcher".into(), true)]);
    }

    #[test]
    fn resetting_a_copy_reloads_the_builtin_to_republish_its_catalog() {
        let mut backup = None;
        assert_resuming_builtin_republishes(|_, cx| {
            backup = Some(reset(CATALOG_PROBE_ID, cx).unwrap());
        });
        std::fs::remove_dir_all(backup.unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn removing_a_copy_reloads_the_builtin_to_republish_its_catalog() {
        assert_resuming_builtin_republishes(|key, cx| remove(key, Origin::User, cx));
    }

    #[test]
    fn renaming_a_copy_reloads_the_builtin_to_republish_its_catalog() {
        assert_resuming_builtin_republishes(|key, cx| {
            let component = fixture_component(include_bytes!("fixtures/compat_probe.wasm"));
            swap_in(key, Origin::User, &component, fixture_build(), cx);
            assert_eq!(cx.global::<PluginRegistry>().entries[1].id(), Some("test.compat-probe"));
        });
    }

    /// A plugin icon is drawn from the instance serving its plugin: a new
    /// build shows only what its `init` registered, and a disabled plugin's
    /// icons hide until it's enabled again.
    #[test]
    fn plugin_icons_follow_the_instance_serving_the_plugin() {
        use crate::plugins::registry::tests::{entry, registry};
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            let id = "test.icons";
            let old = catalog_instance(cx);
            old.borrow_mut().state().icons.insert("ring".into(), b"<svg/>".as_slice().into());
            let mut serving = entry("icons", Origin::Builtin, id);
            serving.instance = Some(old);
            cx.set_global(registry(vec![serving]));
            assert_eq!(
                registry::icon("test.icons/ring", cx).as_deref(),
                Some(b"<svg/>".as_slice())
            );
            assert_eq!(registry::icon("test.icons/other", cx), None);
            assert_eq!(registry::icon("test.other/ring", cx), None, "another plugin's name");
            assert_eq!(registry::icon("ring", cx), None, "not qualified");

            let mut config = UiConfig::default();
            config.disabled.insert(id.into());
            cx.set_global(config);
            assert_eq!(registry::icon("test.icons/ring", cx), None, "disabled: hidden");
            cx.set_global(UiConfig::default());
            assert!(registry::icon("test.icons/ring", cx).is_some(), "enabled: back");

            // Its deferred `init` failed: blocked, so not serving.
            cx.global_mut::<PluginRegistry>().entries[0].setup.set_blocked(true);
            assert_eq!(registry::icon("test.icons/ring", cx), None, "blocked: hidden");
            cx.global_mut::<PluginRegistry>().entries[0].setup.set_blocked(false);

            // A new build: its `init` starts with none and registers none here.
            let new = catalog_instance(cx);
            new.borrow_mut().state().icons.insert("ring".into(), b"stale".as_slice().into());
            new.borrow_mut().call_init(cx, None).unwrap();
            assert!(new.borrow_mut().state().icons.is_empty(), "init starts over");
            assert!(!new.borrow_mut().state().in_init);
            cx.global_mut::<PluginRegistry>().entries[0].instance = Some(new);
            assert_eq!(registry::icon("test.icons/ring", cx), None, "dropped by the new build");
        });
    }

    #[test]
    fn a_new_plugin_is_named_for_its_folder() {
        assert_eq!(plugin_name("  "), "My plugin");
        assert_eq!(plugin_name(" Clock "), "Clock");
        assert_eq!(plugin_slug("My plugin"), "my-plugin");
        assert_eq!(plugin_slug("Git — log!  2"), "git-log-2");
        assert_eq!(plugin_slug("✨"), "plugin");
    }

    #[test]
    fn a_new_plugin_gets_a_folder_of_its_own() {
        let parent = std::env::temp_dir().join(format!("hal-claim-{}", uuid::Uuid::new_v4()));
        assert_eq!(claim_folder(&parent, "clock").unwrap(), parent.join("clock"));
        assert_eq!(claim_folder(&parent, "clock").unwrap(), parent.join("clock-2"));
        std::fs::write(parent.join("clock-3"), "").unwrap();
        assert_eq!(claim_folder(&parent, "clock").unwrap(), parent.join("clock-4"));
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn only_a_project_said_no_to_loses_its_plugins() {
        use crate::plugins::registry::tests::{entry, registry};
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(registry(vec![
                entry("files", Origin::Builtin, "hal.files"),
                entry("tasks", Origin::Project, "hal.tasks"),
            ]));
            cx.set_global(UiConfig::default());
            assert!(untrusted_project_plugins(cx).is_empty(), "not asked: it keeps what loaded");
            // Not `config::update`: that saves to the real data dir.
            let answer = |trusted: bool, cx: &mut App| {
                let mut config = UiConfig::default();
                config.capabilities.insert("/repo".into(), [(TRUST.to_owned(), trusted)].into());
                cx.set_global(config);
            };
            answer(true, cx);
            assert!(untrusted_project_plugins(cx).is_empty());
            answer(false, cx);
            assert_eq!(untrusted_project_plugins(cx), [("tasks".to_owned(), Origin::Project)]);
        });
    }

    #[test]
    fn handed_over_state_goes_to_its_own_plugin() {
        let map = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
        };
        let builtin = source_key(Origin::Builtin, "sidebar");
        let copy = source_key(Origin::User, "sidebar");
        assert_ne!(builtin, copy);

        // This build's handoff: by source, so the hidden built-in (which loads
        // first) doesn't take its copy's state.
        let mut states = HandedOverStates {
            by_source: Some(map(&[("builtin/sidebar", "hidden"), ("user/sidebar", "mine")])),
            by_id: map(&[("hal.sidebar", "mine")]),
        };
        assert_eq!(states.take(&builtin, "hal.sidebar", true).as_deref(), Some("hidden"));
        assert_eq!(states.take(&copy, "hal.sidebar", false).as_deref(), Some("mine"));
        assert_eq!(states.take(&copy, "hal.sidebar", false), None, "given once");

        // An older build's: by id only, and it's the copy's.
        let mut states =
            HandedOverStates { by_source: None, by_id: map(&[("hal.sidebar", "mine")]) };
        assert_eq!(states.take(&builtin, "hal.sidebar", true), None);
        assert_eq!(states.take(&copy, "hal.sidebar", false).as_deref(), Some("mine"));
        let mut states = HandedOverStates { by_source: None, by_id: map(&[("hal.files", "x")]) };
        assert_eq!(states.take("builtin/files", "hal.files", false).as_deref(), Some("x"));
    }

    #[cfg(unix)]
    #[test]
    fn reads_capabilities_from_a_plugins_source() {
        let source = r#"
            Manifest::builder("x")
                .capability("write-files")
                .capability( "read-files")
                .capability(MINE)
                .capability("importer");
            let _ = host::capability("process");
        "#;
        assert_eq!(
            capability_literals(source).collect::<Vec<_>>(),
            ["write-files", "read-files", "importer"],
            "literals only; `host::capability` asks, it doesn't declare"
        );

        let dir = std::env::temp_dir().join(format!("hal-test-caps-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src/view")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), source).unwrap();
        std::fs::write(dir.join("src/view/mod.rs"), r#".capability("threads")"#).unwrap();
        std::fs::write(dir.join("src/notes.txt"), r#".capability("process")"#).unwrap();
        // A loop doesn't hang it.
        std::os::unix::fs::symlink(dir.join("src"), dir.join("src/view/again")).unwrap();
        assert_eq!(
            declared_capabilities(&dir),
            ["read-files", "write-files", "threads"],
            "only what the user is asked about, in the card's order, from .rs files"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_crate_name_from_package_section() {
        let dir = std::env::temp_dir().join(format!("hal-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = dir.join("Cargo.toml");
        std::fs::write(
            &manifest,
            "[workspace]\nname = \"nope\"\n\n[package]\nname = \"cost-tracker\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        assert_eq!(crate_name(&manifest).as_deref(), Some("cost-tracker"));
        assert!(
            wasm_path(Path::new("/t"), "cost-tracker")
                .ends_with("wasm32-wasip2/release/cost_tracker.wasm")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn keeps_only_compiler_errors() {
        let stderr = "   Compiling hal-sdk v0.1.0\n   Compiling sidebar v0.1.0\nerror[E0425]: cannot find value `x`\n --> src/lib.rs:3:5\nerror: could not compile `sidebar`\n";
        let summary = summarize_errors(stderr);
        assert!(summary.starts_with("error[E0425]"));
        assert!(!summary.contains("Compiling"));
    }

    #[test]
    fn manifest_ids_must_be_usable() {
        for ok in ["hal.sidebar", "user.notes", "halicarnassus.tasks", "x"] {
            assert!(check_id(ok).is_ok(), "{ok}");
        }
        for bad in ["", "a/b", "user notes", "user.notes\n"] {
            assert!(check_id(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_non_copy_user_and_project_plugins_defer_startup_build() {
        let keys: Vec<PluginKey> = vec![
            ("sidebar".into(), Origin::Builtin),
            ("sidebar".into(), Origin::User),
            ("custom-tool".into(), Origin::User),
            ("repo-helper".into(), Origin::Project),
        ];

        assert!(
            !can_defer_startup_build_key(&keys[0].0, keys[0].1, &keys),
            "built-ins must build before initial load"
        );
        assert!(
            !can_defer_startup_build_key(&keys[1].0, keys[1].1, &keys),
            "customized copies of built-ins must build before initial load"
        );
        assert!(
            can_defer_startup_build_key(&keys[2].0, keys[2].1, &keys),
            "unrelated user plugins may defer startup builds"
        );
        assert!(
            can_defer_startup_build_key(&keys[3].0, keys[3].1, &keys),
            "project plugins may defer startup builds"
        );
    }

    #[test]
    fn collect_states_preserves_unconsumed_handed_over_state() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(PluginRegistry::default());
            cx.set_global(UiConfig::default());
            set_handed_over_state(HandedOverStates {
                by_source: Some(HashMap::from([(
                    "user/custom-tool".into(),
                    "pending-state".into(),
                )])),
                by_id: HashMap::from([("user.custom-tool".into(), "pending-state".into())]),
            });

            let collected = collect_states(cx);
            assert_eq!(
                collected
                    .by_source
                    .as_ref()
                    .and_then(|m| m.get("user/custom-tool"))
                    .map(String::as_str),
                Some("pending-state"),
                "unconsumed state for a still-building plugin survives a second restart"
            );
            assert_eq!(
                collected.by_id.get("user.custom-tool").map(String::as_str),
                Some("pending-state")
            );

            clear_handed_over_state();
            let after_clear = collect_states(cx);
            assert!(after_clear.by_id.is_empty());
            assert!(after_clear.by_source.as_ref().is_none_or(HashMap::is_empty));
        });
    }

    #[test]
    fn split_startup_keys_preserves_order_and_keeps_copies_in_first_batch() {
        let keys: Vec<PluginKey> = vec![
            ("about".into(), Origin::Builtin),
            ("sidebar".into(), Origin::Builtin),
            ("alpha-user".into(), Origin::User), // fresh user before deferred
            ("beta-user".into(), Origin::User),  // deferred stale user
            ("sidebar".into(), Origin::User),    // customized copy sorting after deferred
            ("zeta-user".into(), Origin::User),  // fresh user sorting after deferred
            ("repo-tool".into(), Origin::Project), // fresh project sorting after deferred
        ];
        let deferred = BTreeSet::from([("beta-user".into(), Origin::User)]);

        let (ready, tail) = split_startup_keys_from_keys(&keys, &deferred);
        assert_eq!(
            ready,
            vec![
                ("about".into(), Origin::Builtin),
                ("sidebar".into(), Origin::Builtin),
                ("alpha-user".into(), Origin::User),
                ("sidebar".into(), Origin::User),
            ],
            "built-ins, customized copies, and leading fresh user plugins load before ready"
        );
        assert_eq!(
            tail,
            vec![
                ("beta-user".into(), Origin::User),
                ("zeta-user".into(), Origin::User),
                ("repo-tool".into(), Origin::Project),
            ],
            "everything after the first deferred user plugin waits in exact entry order"
        );
    }

    #[test]
    fn plugins_ready_waits_for_startup_pending_to_drain() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let registry = PluginRegistry {
                ready: true,
                startup_pending: BTreeSet::from([("custom-tool".into(), Origin::User)]),
                ..Default::default()
            };
            cx.set_global(registry);

            assert!(
                !registry::plugins_ready(cx),
                "plugins_ready stays false while deferred startup plugins are still pending"
            );

            cx.global_mut::<PluginRegistry>().startup_pending.clear();
            assert!(registry::plugins_ready(cx));
        });
    }

    #[test]
    fn handed_over_state_take_clears_by_id_for_loaded_plugin() {
        let mut states = HandedOverStates {
            by_source: Some(HashMap::from([
                ("builtin/sidebar".into(), "builtin-state".into()),
                ("user/custom".into(), "custom-state".into()),
            ])),
            by_id: HashMap::from([
                ("hal.sidebar".into(), "copy-state".into()),
                ("user.custom".into(), "custom-state".into()),
            ]),
        };

        // Hidden built-in keeps the copy's `by_id` entry untouched.
        assert_eq!(
            states.take("builtin/sidebar", "hal.sidebar", true).as_deref(),
            Some("builtin-state")
        );
        assert!(states.by_id.contains_key("hal.sidebar"));

        // Non-hidden plugin clears its own `by_id` entry too.
        assert_eq!(
            states.take("user/custom", "user.custom", false).as_deref(),
            Some("custom-state")
        );
        assert!(!states.by_id.contains_key("user.custom"));
    }

    #[gpui::test]
    async fn missing_toolchain_respects_building_ownership_and_marks_failed(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let mut claimed_elsewhere = PluginEntry::new(
                "other-tool".into(),
                Origin::User,
                Some(PathBuf::from("/src/other-tool")),
                PathBuf::from("/wasm/other_tool.wasm"),
            );
            claimed_elsewhere.building = true;
            let mut owned = PluginEntry::new(
                "custom-tool".into(),
                Origin::User,
                Some(PathBuf::from("/src/custom-tool")),
                PathBuf::from("/wasm/custom_tool.wasm"),
            );
            owned.building = true;
            let mut registry = PluginRegistry::default();
            registry.entries.push(claimed_elsewhere);
            registry.entries.push(owned);
            cx.set_global(registry);
        });

        let other_job = BuildJob {
            key: "other-tool".into(),
            origin: Origin::User,
            dir: PathBuf::from("/src/other-tool"),
            wasm: PathBuf::from("/wasm/other_tool.wasm"),
        };
        let owned_job = BuildJob {
            key: "custom-tool".into(),
            origin: Origin::User,
            dir: PathBuf::from("/src/custom-tool"),
            wasm: PathBuf::from("/wasm/custom_tool.wasm"),
        };

        // Unclaimed pass (`owned_building = false`) must not clobber another pass's `building`.
        cx.spawn(async move |mut cx| mark_missing_toolchain(&[(other_job, None)], false, &mut cx))
            .await;
        // Owned pass (`owned_building = true`) records the error while keeping `building = true`
        // until the caller clears it after any fallback load.
        cx.spawn(async move |mut cx| mark_missing_toolchain(&[(owned_job, None)], true, &mut cx))
            .await;

        cx.update(|cx| {
            let entries = &cx.global::<PluginRegistry>().entries;
            assert!(entries[0].building, "unclaimed pass must leave another pass's building flag");
            assert!(entries[0].error.is_none());

            assert!(entries[1].building, "owned pass keeps building=true until fallback load ends");
            assert!(entries[1].last_build_failed);
            assert_eq!(entries[1].error.as_deref(), Some(MISSING_TOOLCHAIN_ERROR));
        });

        cx.spawn(async move |mut cx| {
            clear_building_flags(&[("custom-tool".into(), Origin::User)], &mut cx);
        })
        .await;

        cx.update(|cx| {
            assert!(!cx.global::<PluginRegistry>().entries[1].building);
        });
    }

    #[test]
    fn find_stale_candidates_caches_sdk_per_origin_and_classifies_cases() {
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                drop(std::fs::remove_dir_all(&self.0));
            }
        }

        let root =
            TempDir(std::env::temp_dir().join(format!("hal-stale-test-{}", uuid::Uuid::new_v4())));
        let touch = |path: &Path, time: SystemTime| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::File::create(path).unwrap().set_modified(time).unwrap();
        };

        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let t_old = base;
        let t_mid = base + Duration::from_secs(60);
        let t_new = base + Duration::from_secs(120);
        let t_newest = base + Duration::from_secs(180);

        let builtin_sdk = root.0.join("sdk-builtin");
        touch(&builtin_sdk.join("src/lib.rs"), t_old);
        let user_sdk = root.0.join("sdk-user");
        touch(&user_sdk.join("src/lib.rs"), t_new);

        let make = |key: &str,
                    origin: Origin,
                    src_t: SystemTime,
                    wasm_t: Option<SystemTime>,
                    built: Option<SystemTime>| {
            let dir = root.0.join(format!("{origin:?}-{key}"));
            let wasm = root.0.join(format!("wasm/{origin:?}-{key}.wasm"));
            touch(&dir.join("src/lib.rs"), src_t);
            if let Some(t) = wasm_t {
                touch(&wasm, t);
            }
            StaleCandidate { key: key.into(), origin, dir, wasm, built }
        };

        let candidates = vec![
            make("fresh", Origin::Builtin, t_old, Some(t_mid), None),
            make("stale-src", Origin::Builtin, t_new, Some(t_mid), None),
            make("tried", Origin::Builtin, t_new, Some(t_mid), Some(t_new)),
            make("missing", Origin::Builtin, t_old, None, None),
            make("sdk-stale", Origin::User, t_old, Some(t_mid), None),
            make("user-fresh", Origin::User, t_old, Some(t_newest), None),
        ];

        let mut sdk_lookups: HashMap<Origin, usize> = HashMap::new();
        let stale = find_stale_candidates_with_sdk(candidates, |origin| {
            *sdk_lookups.entry(origin).or_default() += 1;
            match origin {
                Origin::Builtin => Some(builtin_sdk.clone()),
                Origin::User => Some(user_sdk.clone()),
                Origin::Project => None,
            }
        });

        // SDK mtime must be looked up at most once per Origin present in candidates.
        assert_eq!(sdk_lookups.get(&Origin::Builtin), Some(&1));
        assert_eq!(sdk_lookups.get(&Origin::User), Some(&1));
        assert_eq!(sdk_lookups.get(&Origin::Project), None);

        let keys: Vec<(&str, Origin)> =
            stale.iter().map(|(job, _)| (job.key.as_str(), job.origin)).collect();
        assert_eq!(
            keys,
            vec![
                ("stale-src", Origin::Builtin),
                ("missing", Origin::Builtin),
                ("sdk-stale", Origin::User),
            ]
        );
        assert_eq!(stale[0].1, Some(t_new));
        assert_eq!(stale[1].1, Some(t_old));
        assert_eq!(stale[2].1, Some(t_new));
    }

    #[test]
    fn startup_partition_and_split_when_blocking_and_deferred_stale_coexist() {
        let all_keys: Vec<PluginKey> = vec![
            ("about".into(), Origin::Builtin),     // fresh built-in
            ("sidebar".into(), Origin::Builtin),   // blocking stale built-in
            ("alpha-user".into(), Origin::User),   // fresh user before deferred
            ("beta-user".into(), Origin::User),    // deferred stale user
            ("sidebar".into(), Origin::User),      // blocking stale customized copy of built-in
            ("gamma-user".into(), Origin::User),   // fresh user after deferred
            ("repo-tool".into(), Origin::Project), // deferred stale project
        ];
        let job = |key: &str, origin: Origin| {
            (
                BuildJob {
                    key: key.into(),
                    origin,
                    dir: PathBuf::from(format!("/src/{key}")),
                    wasm: PathBuf::from(format!("/wasm/{key}.wasm")),
                },
                None,
            )
        };
        let stale = vec![
            job("sidebar", Origin::Builtin),
            job("beta-user", Origin::User),
            job("sidebar", Origin::User),
            job("repo-tool", Origin::Project),
        ];

        let plan = plan_startup(&all_keys, stale);

        let blocking_keys: Vec<PluginKey> =
            plan.blocking.iter().map(|(j, _)| (j.key.clone(), j.origin)).collect();
        let deferred_keys: Vec<PluginKey> =
            plan.deferred.iter().map(|(j, _)| (j.key.clone(), j.origin)).collect();
        assert_eq!(
            blocking_keys,
            vec![("sidebar".into(), Origin::Builtin), ("sidebar".into(), Origin::User)]
        );
        assert_eq!(
            deferred_keys,
            vec![("beta-user".into(), Origin::User), ("repo-tool".into(), Origin::Project)]
        );
        assert_eq!(
            plan.ready_keys,
            vec![
                ("about".into(), Origin::Builtin),
                ("sidebar".into(), Origin::Builtin),
                ("alpha-user".into(), Origin::User),
                ("sidebar".into(), Origin::User),
            ]
        );
        assert_eq!(
            plan.tail_keys,
            vec![
                ("beta-user".into(), Origin::User),
                ("gamma-user".into(), Origin::User),
                ("repo-tool".into(), Origin::Project),
            ]
        );
        // Only non-blocking `ready_keys` are eligible for immediate precompilation
        // before `run_stale_builds`.
        assert_eq!(
            plan.precompile_keys,
            vec![("about".into(), Origin::Builtin), ("alpha-user".into(), Origin::User)]
        );
    }
}
