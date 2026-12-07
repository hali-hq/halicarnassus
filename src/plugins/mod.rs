//! The plugin system. Every part of the window is drawn by a WebAssembly
//! plugin; this module hosts them:
//!
//! - `runtime`: wasmtime, the WIT bindings, calling exports with a time limit
//! - `compile_cache`: plugins' native builds, kept between runs and pruned
//! - `host_api`: the functions plugins import (app state in, effects out)
//! - `registry`: loaded plugins, dispatching events, applying effects
//! - `interests`: what each plugin cares about, so a change renders only those
//! - `manager`: finding, building, watching and hot-swapping plugins
//! - `build_info`: where each plugin's source is (git checkout, changes)
//! - `view`: turning a plugin's nodes into GPUI elements
//! - `dividers`: split dividers' geometry (dragging, where they meet)
//! - `inputs`: native text inputs owned by plugins
//! - `by_node`: what the host keeps per plugin node, looked up without allocating
//! - `root`: the window root (layout, modal, modifier hint, native fallbacks)
//! - `hint`: a plugin's panel shown while modifier keys are held
//! - `menus`: the menu bar, from plugins' menus (`set-menus`)
//! - `notifications`: what plugins and `hal notify` tell the user; toasts
//! - `session_store`: per-plugin state that survives reloads and crashes
//! - `config`: the user's layout and disabled-plugin choices
//! - `recent`: where the user went lately (`visit` / `recent`)
//! - `upstream`: merging app updates into the user's copies of built-ins
//! - `skill`: the Claude Code skill that teaches threads to change the app
//! - `cli`: the socket the `hal` command talks to
//! - `hal_rules`: thread permission rules for `hal` commands (the `hal` MCP tool)

mod build_info;
mod by_node;
pub mod channels;
pub mod cli;
mod cli_log;
mod cli_pending;
mod cli_quota;
mod cli_server;
mod cli_thread;
pub(crate) mod compile_cache;
pub mod config;
mod dividers;
pub mod drive;
pub mod fs;
mod glide;
pub mod hal_rules;
mod halo;
mod held;
pub mod hint;
mod host_api;
/// Asking the user about a handover the composer's pick would make (#440).
pub(crate) use host_api::{COMPOSER, ask_handover};
pub mod inputs;
pub mod interests;
pub mod keys;
pub mod kv_writer;
pub mod layout_close;
pub mod manager;
pub mod menus;
pub mod notifications;
mod output;
pub mod provenance;
pub mod quit;
pub mod recent;
pub mod registry;
mod requirements;
pub mod root;
pub mod runtime;
pub mod screen;
pub mod scrolls;
pub mod session_store;
pub mod skill;
mod slider;
pub mod storm;
pub mod toolchain;
pub mod upstream;
pub mod usage_cache;
pub mod vector;
pub mod vector_export;
pub mod view;
pub mod worker;

use gpui::{Action, App, KeyBinding, actions};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::{
    app_state::{self, AppEvent},
    ui::text_input,
};

actions!(
    hal,
    [
        Quit,
        QuitNow,
        ReloadPlugins,
        RestartInPlace,
        Hide,
        HideOthers,
        ShowAll,
        Minimize,
        Zoom,
        ToggleFullScreen
    ]
);

/// A plugin command chosen in the menu bar (`menus::item`): a plain
/// dispatch, never the user's own key. Its keys are bound only in
/// [`MENU_ONLY`], so the menu shows them while the keystroke itself goes to
/// [`RunPluginCommand`]; a command bound only in its plugin's views
/// (`scope-commands`) has none, so the menu shows no shortcut that macOS
/// would fire anywhere.
///
/// `from` is the serial of the built-in menu bar that put a close of the
/// trusted layout's in the bar (`layout_close::menu_closes`): checked
/// again when it's chosen, that one runs as the user's key would.
#[derive(Clone, Deserialize, JsonSchema, Action)]
#[action(namespace = hal)]
pub struct RunMenuCommand {
    pub id: String,
    #[serde(default)]
    pub from: Option<u64>,
}

/// By command alone: GPUI finds an item's shortcut by comparing its action
/// with the bound ones, which don't carry `from`.
impl PartialEq for RunMenuCommand {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

/// A context no element has: bindings in it never match a keystroke, but
/// the menu bar still shows them as an item's shortcut.
pub(crate) const MENU_ONLY: &str = "HalMenuOnly";

/// Run a plugin command ("<plugin-id>/<name>") on the user's key; bound to
/// commands' keys, and only to them.
#[derive(Clone, PartialEq, Deserialize, JsonSchema, Action)]
#[action(namespace = hal)]
pub struct RunPluginCommand {
    pub id: String,
}

/// A command chosen in the menu bar: run as any plugin's would be, with no
/// authority of the user's own key, but for the built-in menu bar's closes
/// (`layout_close::run_menu_item`).
pub fn run_menu_command(action: &RunMenuCommand, cx: &mut App) {
    layout_close::run_menu_item(&action.id, action.from, cx);
}

pub fn bind_base_keys(cx: &mut App) {
    text_input::bind_keys(cx);
    // Copies the selection of whichever plugin view has focus.
    cx.bind_keys([KeyBinding::new("cmd-c", text_input::Copy, Some("PluginView"))]);
    // The app's own keys, as the user bound them (Settings → Keybindings).
    let config = cx.try_global::<config::UiConfig>().cloned().unwrap_or_default();
    let mut bindings = Vec::new();
    for (id, _, default) in keys::HOST_KEYS {
        for k in keys::effective(id, &[default.to_owned()], &config) {
            let k = registry::intern(&k);
            if k.split_whitespace().any(|s| gpui::Keystroke::parse(s).is_err()) {
                continue;
            }
            if id == "hal/quit" {
                // The menu's Quit quits at once; the key asks twice (see
                // quit.rs). The menu shows the key all the same.
                bindings.push(KeyBinding::new(k, QuitNow, Some(MENU_ONLY)));
            }
            bindings.push(match id {
                "hal/quit" => KeyBinding::new(k, Quit, None),
                "hal/reload-plugins" => KeyBinding::new(k, ReloadPlugins, None),
                "hal/hide" => KeyBinding::new(k, Hide, None),
                "hal/hide-others" => KeyBinding::new(k, HideOthers, None),
                "hal/minimize" => KeyBinding::new(k, Minimize, None),
                "hal/fullscreen" => KeyBinding::new(k, ToggleFullScreen, None),
                "hal/restart" => KeyBinding::new(k, RestartInPlace, None),
                other => {
                    log!("[plugins] no action for the app's key {other}");
                    continue;
                }
            });
        }
    }
    cx.bind_keys(bindings);
}

/// Set up the plugin host and start loading plugins. Call after the app
/// state exists.
pub fn init(cx: &mut App) {
    // After a restart in place: what plugins kept, before any of them loads.
    crate::handoff::restore_plugin_state();
    cx.set_global(config::load());
    cx.set_global(registry::RenderEpoch(0));
    cx.set_global(registry::PluginRegistry::default());
    cx.set_global(inputs::Inputs::default());

    // The quit key asks twice (see quit.rs); the menu's Quit doesn't.
    cx.on_action(|_: &Quit, cx| quit::pressed(cx));
    cx.on_action(|_: &QuitNow, cx| cx.quit());
    cx.on_action(|_: &ReloadPlugins, cx| manager::reload_all(cx));
    cx.on_action(|_: &RestartInPlace, cx| {
        if let Err(err) = crate::handoff::restart(cx) {
            log!("[handoff] {err}");
        }
    });
    cx.on_action(|action: &RunPluginCommand, cx| layout_close::run_key_command(&action.id, cx));
    cx.on_action(run_menu_command);
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    // Keys and menu items run these while the window is being updated:
    // deferred, so it can be borrowed.
    let on_window = |f: fn(&mut gpui::Window)| {
        move |cx: &mut App| {
            provenance::defer(cx, move |cx| inputs::with_window(cx, |window, _| f(window)))
        }
    };
    let minimize = on_window(|w| w.minimize_window());
    let zoom = on_window(|w| w.zoom_window());
    let fullscreen = on_window(|w| w.toggle_fullscreen());
    cx.on_action(move |_: &Minimize, cx| minimize(cx));
    cx.on_action(move |_: &Zoom, cx| zoom(cx));
    cx.on_action(move |_: &ToggleFullScreen, cx| fullscreen(cx));
    bind_base_keys(cx);
    menus::refresh(cx);

    // Inputs can claim keys (enter/up/down while a popup is open) before
    // key bindings see them.
    cx.intercept_keystrokes(|event, window, cx| {
        let keys = event.keystroke.unparse(gpui::OperatingSystem::Mac);
        // A key ends a modifier hint; the key itself goes on as usual.
        hint::interrupted(event.keystroke.modifiers, cx);
        screen::note_user_input(Some(&event.keystroke), cx);
        let taken = take_key(&keys, window, cx);
        cx.set_global(KeyTaken(taken));
        if taken {
            cx.stop_propagation();
        }
    })
    .detach();

    let state = app_state::get(cx);
    cx.observe(&state, |state, cx| {
        let changes = state.update(cx, |s, _| s.take_changes());
        crate::remote::state_changed(&changes, cx);
        crate::worktree_status::state_changed(&changes, cx);
        state_changed(changes, cx);
    })
    .detach();
    cx.subscribe(&state, |_, event: &AppEvent, cx| {
        use runtime::t::HostEvent as H;
        let event = match event.clone() {
            AppEvent::ActiveThreadChanged(id) => H::ActiveThreadChanged(id),
            AppEvent::TurnStarted(id) => H::TurnStarted(id),
            AppEvent::TurnFinished(id) => H::TurnFinished(id),
            AppEvent::ThreadCreated(id) => H::ThreadCreated(id),
            AppEvent::ThreadDeleted(id) => H::ThreadDeleted(id),
            AppEvent::ThreadInput(change) => H::ThreadInput(runtime::t::ThreadInputEvent {
                thread: change.thread,
                tool_id: change.tool_id,
                item: change.item,
                question: change.question,
                pending: change.pending,
            }),
            AppEvent::StatusChanged { thread, status, needs_input, .. } => {
                H::ThreadStatusChanged(runtime::t::ThreadStatusEvent {
                    thread,
                    status: host_api::status(&status),
                    needs_input,
                })
            }
            AppEvent::ItemsChanged(thread, count) => return items_changed(thread, count, cx),
        };
        // Threads are in the catalog, and the active thread's project
        // decides which project plugins are in scope.
        let scope_changed =
            matches!(event, H::ActiveThreadChanged(_)) && registry::update_active_cwd(cx);
        let catalog = scope_changed || matches!(event, H::ThreadCreated(_) | H::ThreadDeleted(_));
        let visited = match &event {
            H::ActiveThreadChanged(Some(id)) => Some(format!("thread:{id}")),
            _ => None,
        };
        // A turn that ended while the user was elsewhere waits to be seen.
        let unseen = match &event {
            H::TurnFinished(id) if !screen::in_thread(id, cx) => Some(id.clone()),
            _ => None,
        };
        // Not mid-update of the app state: plugins may read it.
        provenance::defer_local(cx, move |cx| {
            if scope_changed {
                registry::rebind_keys(cx);
                // Project plugins' commands came or went (`commands`).
                use runtime::wit::hal::plugin::host::Topic;
                let topics = interests::Topics::of(Topic::Plugins).with(Topic::Keybindings);
                interests::bump(interests::Change::topics(topics), cx);
            }
            if let Some(visited) = visited {
                recent::visit(&visited, cx);
            }
            if let Some(thread) = unseen {
                app_state::get(cx).update(cx, |s, cx| s.mark_unseen(&thread, cx));
            }
            registry::broadcast(event, cx);
            if catalog {
                registry::broadcast(H::CatalogChanged, cx);
            }
        });
    })
    .detach();

    // Nothing drops the plugins on the way out: write the storage that's
    // queued, or whose last save failed.
    cx.on_app_quit(|cx| {
        registry::save_all_kv(cx);
        crate::remote::flush_on_exit(cx);
        async {}
    })
    .detach();

    recent::init(cx);
    crate::processes::init(cx);
    worker::init(cx);
    crate::http::init(cx);
    kv_writer::init(cx);
    toolchain::init(cx);
    skill::write(cx);
    cli::start(cx);
    crate::remote::init(cx);
    crate::computers::init(cx);
    manager::start(cx);
}

/// App-wide settings or status changed: views that show them draw again.
pub fn settings_changed(cx: &mut App) {
    use runtime::wit::hal::plugin::host::Topic;
    interests::bump(interests::Change::topic(Topic::Settings), cx);
}

/// What each thread looked like to plugins when it last changed
/// ([`host_api::thread_signature`]).
#[derive(Default)]
struct ThreadSignatures {
    /// By thread id.
    known: std::collections::HashMap<String, u64>,
    /// Threads that changed since they were last compared.
    pending: std::collections::BTreeSet<String>,
    /// A comparison is due ([`settle_threads`]).
    settling: bool,
}

impl gpui::Global for ThreadSignatures {}

/// The app state changed: tell the plugins it concerns (see `interests`).
/// A thread streaming a reply changes its items many times a second, and
/// what else it shows (its status, its cost) only now and then: whether it
/// did is worked out a frame later, once for the whole burst
/// ([`settle_threads`]).
fn state_changed(changes: app_state::StateChanges, cx: &mut App) {
    use interests::{Change, Topics};
    use runtime::wit::hal::plugin::host::Topic;

    for (id, items) in changes.threads {
        let topics = if items { Topics::of(Topic::ThreadItems) } else { Topics::default() };
        // Even with no topic: plugins that never declared render on every
        // change, as they always did.
        interests::bump(Change { topics, thread: Some(id.clone()), ..Change::default() }, cx);
        let signatures = cx.default_global::<ThreadSignatures>();
        signatures.pending.insert(id);
        if !std::mem::replace(&mut signatures.settling, true) {
            let provenance = provenance::capture_host_event();
            cx.spawn(async move |cx| {
                provenance
                    .within(async move {
                        cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                        cx.update(settle_threads);
                    })
                    .await
            })
            .detach();
        }
    }
    if changes.list {
        // Forget threads that are gone.
        let state = app_state::get(cx);
        let ids: std::collections::HashSet<String> =
            state.read(cx).all_threads().map(|t| t.read(cx).id.clone()).collect();
        cx.default_global::<ThreadSignatures>().known.retain(|id, _| ids.contains(id));
        interests::bump(Change::topics(Topics::of(Topic::Threads).with(Topic::Catalog)), cx);
    }
}

/// The threads that changed lately: which of them now look different to
/// plugins, apart from their items ([`host_api::thread_signature`]).
fn settle_threads(cx: &mut App) {
    use interests::{Change, Topics};
    use runtime::wit::hal::plugin::host::Topic;

    let pending = {
        let signatures = cx.default_global::<ThreadSignatures>();
        signatures.settling = false;
        std::mem::take(&mut signatures.pending)
    };
    let state = app_state::get(cx);
    for id in pending {
        let Some(thread) = state.read(cx).thread(&id, cx) else {
            continue;
        };
        let signature = host_api::thread_signature(thread.read(cx), cx);
        let before = cx.default_global::<ThreadSignatures>().known.insert(id.clone(), signature);
        if before != Some(signature) {
            // The catalog lists threads with their titles and status marks.
            let topics = Topics::of(Topic::Threads).with(Topic::Catalog);
            interests::bump(Change { topics, thread: Some(id), ..Change::default() }, cx);
        }
    }
}

/// What `threads` show of their worktrees changed
/// ([`crate::worktree_status`]), and nothing else did: plugins reading
/// them in the `threads` topic draw again. Nothing about the catalog
/// changed, so it isn't bumped.
pub fn threads_restated(threads: &[String], cx: &mut App) {
    use interests::{Change, Topics};
    use runtime::wit::hal::plugin::host::Topic;

    let state = app_state::get(cx);
    for id in threads {
        let Some(thread) = state.read(cx).thread(id, cx) else { continue };
        let signature = host_api::thread_signature(thread.read(cx), cx);
        let signatures = cx.default_global::<ThreadSignatures>();
        // Changed otherwise too, and not compared yet: leave it to
        // `settle_threads`, which owes the catalog a bump for that.
        if !signatures.pending.contains(id) {
            signatures.known.insert(id.clone(), signature);
        }
        let change = Change {
            topics: Topics::of(Topic::Threads),
            thread: Some(id.clone()),
            ..Change::default()
        };
        interests::bump(change, cx);
    }
}

/// Writing the log to disk was turned on or off: tell those who show it
/// (`log-to-disk`), now and when the time it was turned on for runs out.
pub fn log_to_disk_changed(cx: &mut App) {
    use runtime::wit::hal::plugin::host::Topic;
    interests::bump(interests::Change::topic(Topic::Settings), cx);
    let Some(until) = crate::log::disk_until() else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    // A moment after, so it has run out when they read it.
    let wait = std::time::Duration::from_millis(until.saturating_sub(now) + 500);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        cx.update(|cx| {
            // Turned on again for longer meanwhile: that one's timer tells.
            if crate::log::disk_until().is_none_or(|now| now <= until) {
                interests::bump(interests::Change::topic(Topic::Settings), cx);
            }
        });
    })
    .detach();
}

/// Threads whose items changed since plugins last heard: thread → item
/// count. Flushed a frame after the first change, so a streaming message
/// costs plugins one `thread-items-changed` per frame, not one per delta.
#[derive(Default)]
struct PendingItems(Option<std::collections::BTreeMap<String, u64>>);

impl gpui::Global for PendingItems {}

pub(crate) fn items_changed(thread: String, count: u64, cx: &mut App) {
    let pending = cx.default_global::<PendingItems>();
    if let Some(waiting) = &mut pending.0 {
        waiting.insert(thread, count);
        return;
    }
    pending.0 = Some(std::collections::BTreeMap::from([(thread, count)]));
    let provenance = provenance::capture_host_event();
    cx.spawn(async move |cx| {
        provenance
            .within(async move {
                cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                cx.update(|cx| {
                    let changed = cx.default_global::<PendingItems>().0.take().unwrap_or_default();
                    for (thread, count) in changed {
                        registry::broadcast(
                            runtime::t::HostEvent::ThreadItemsChanged((thread, count)),
                            cx,
                        );
                    }
                });
            })
            .await
    })
    .detach();
}

/// Whether the app's keystroke interceptor took the keystroke being
/// dispatched now. GPUI runs every interceptor even after one stops the
/// event, so the ones registered later (a terminal's) check this before
/// acting on it too.
#[derive(Default)]
struct KeyTaken(bool);

impl gpui::Global for KeyTaken {}

/// See [`KeyTaken`]. Only meaningful inside a keystroke interceptor
/// registered after this module's (the app's runs first).
pub fn key_taken(cx: &App) -> bool {
    cx.try_global::<KeyTaken>().is_some_and(|t| t.0)
}

/// The app's own keys, before key bindings: whether `keys` was taken.
fn take_key(keys: &str, window: &mut gpui::Window, cx: &mut App) -> bool {
    // Settings recording a shortcut gets the keystroke first; it then
    // does nothing else.
    // An approval card covers everything: its keys come first.
    // Esc gives up a drag (a pane, a tab, a thread from the sidebar):
    // nothing lands, and what it previewed goes back. Before anything
    // else that takes Esc, as the drag is what the user is doing.
    if keys == "escape" && view::cancel_drag(window, cx) {
        return true;
    }
    if root::approval_key(keys, cx)
        || keys::captured(keys, cx)
        || inputs::intercept(keys, window, cx)
        || registry::intercept_view_key(keys, window, cx)
    {
        return true;
    }
    if keys == "escape" && screen::close_top_popup(cx) {
        // Esc closes the topmost popup (a menu, the drawer…), as a click
        // outside it would, before the modal or any binding sees it.
        return true;
    }
    if keys == "escape" && root::modal_open(cx) {
        // Esc closes the modal (Plugins, ⌘K…) before any plugin's
        // binding sees it: it shouldn't interrupt the thread behind.
        root::close_modal(cx);
        return true;
    }
    false
}
