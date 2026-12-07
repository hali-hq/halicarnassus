//! # Writing Halicarnassus plugins
//!
//! Every part of the Halicarnassus window — the layout, the sidebar, the
//! conversation, the composer — is a plugin: a WebAssembly component built
//! from a small Rust crate. Saving a plugin's source changes nothing that
//! runs: publishing it (`hal build <id>`, or Load changes in Settings ›
//! Plugins) builds it and hot-swaps it into the open window, keeping its
//! state. A failed build leaves the previous version running. The user can
//! turn on live reload for a plugin, which publishes it on every save.
//!
//! A plugin:
//! - describes itself in a [`Manifest`]: the **panels** and **layouts** it
//!   provides, **commands** (with optional keybindings), and **theme** colors;
//! - **renders** each mounted panel/layout into an [`El`] tree built from
//!   native primitives (boxes, text, markdown, icons, inputs, virtual lists,
//!   slots that mount other panels, floating overlays) and shared [`ui`]
//!   components (filterable menus, plain menus, dropdown triggers, toggles,
//!   chips, badges, empty states);
//! - **handles** events: clicks (as action strings you chose), input edits,
//!   commands, timers;
//! - reads app state and acts through the [`host`] module;
//! - with the user's approval, runs programs and terminals ([`process`]);
//! - does heavy work off the main thread in [`worker`]s.
//!
//! ```ignore
//! use hal_sdk::*;
//!
//! #[derive(Default)]
//! struct Counter { n: u32 }
//!
//! impl Plugin for Counter {
//!     fn manifest(&self) -> Manifest {
//!         manifest("me.counter", "Counter").panel("main", "Counter").build()
//!     }
//!     fn render(&mut self, _view: &ViewInfo) -> El {
//!         div().p(16.).gap(8.).flex_row().items_center()
//!             .child(text(format!("Clicked {} times", self.n)))
//!             .child(button("Click").on_click("inc"))
//!     }
//!     fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
//!         if let UiEvent::Action(a) = event && a == "inc" { self.n += 1 }
//!     }
//! }
//!
//! export_plugin!(Counter);
//! ```
//!
//! After `handle` returns the host re-renders your views, so just mutate state.
//! Views also re-render whenever app state changes (a thread streams, etc.):
//! say which changes you care about with [`interests::subscribe`], and they
//! render again only for those.

//! ## Building anywhere
//!
//! The SDK depends only on crates in its own folder (`hal-call`), which have
//! none themselves, and has no build scripts and no proc macros, so a
//! plugin builds with nothing but Rust and its `wasm32-wasip2` target — no
//! Xcode, no Docker. Keep it that way in your plugin: avoid crates with build
//! scripts or derive macros (serde included). Use [`json`] and
//! [`persist!`] for state instead.

//! ## Keeping state
//!
//! Three places, from shortest-lived to longest:
//! - [`Plugin::save_state`] → [`Plugin::init`]: handed over on a clean hot
//!   reload. A plugin that crashed can't run it, so its state is lost.
//! - [`session`]: kept by the host in memory per plugin. Survives hot reloads
//!   **and crashes** (write as you go, read back in `init`), but not quitting
//!   the app. Use it for drafts, selections, open tabs, scroll positions.
//!   `session::get`/`set` for strings, `session::load`/`save` for any
//!   [`json::Persist`] type.
//! - [`host::kv_get`]/[`host::kv_set`]: written to disk; survives restarts.
//!   Use it for settings. Storage the host couldn't read at load comes back
//!   empty but for [`KV_UNREADABLE`].
//!   It's written soon after, off the main thread. When something you're
//!   about to do can't be undone (spending a credit), call `kv_set`, then
//!   [`host::kv_commit`]`("saved:<attempt>")` (one action per commit), and
//!   do it only once `UiEvent::Action("saved:<attempt>")` arrives and
//!   [`host::kv_commit_result`] says `Some(Ok(()))`: synced to disk. An
//!   `Err` means it isn't. Answers are kept in memory only, so `None` for a
//!   commit made before a restart stays `None`: commit again.

//! ## Records you hand the host
//!
//! The contract grows by adding fields to its records. Build the ones you
//! pass in ([`NotificationSpec`], [`SendOptions`], [`CatalogEntry`],
//! [`CommandState`], [`BackdropSpec`], [`MentionSource`], [`Mentionable`],
//! [`SpawnOptions`], [`WorkspaceContext`], [`ThreadOptions`], [`UsageQuery`]) with
//! `..Default::default()`, so a new field doesn't stop your plugin building:
//!
//! ```ignore
//! host::notify(&NotificationSpec {
//!     title: "Build failed".into(),
//!     level: NotificationLevel::Error,
//!     ..Default::default()
//! })?;
//! ```

#![warn(missing_docs)]

// The bindings `wit_bindgen::generate!` would produce, pre-generated (see
// gen/) so plugins don't need the proc macro.
#[doc(hidden)]
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    dead_code,
    unused_imports,
    missing_docs,
    rustdoc::invalid_html_tags,
    reason = "generated code"
)]
#[rustfmt::skip]
#[path = "bindings.rs"]
pub mod bindings;

pub mod remote;
#[doc(hidden)]
pub mod rt;
pub mod scopes;

pub mod accounts;
pub mod agent;
pub mod allowance;
pub mod channels;
mod el;
/// How a call of the `hal` tool reads in a transcript row (shared with the
/// phone apps).
pub use hal_call;
pub mod http;
pub mod import;
pub mod interests;
pub mod json;
pub mod keys;
pub mod mention;
pub mod models;
pub mod panes;
pub mod pending;
pub mod process;
mod reference;
mod sender;
pub mod session;
pub mod setup;
pub mod subagent;
pub mod token_setting;
pub mod ui;
pub mod usage;
pub mod util;
pub mod utility;
mod vector;
pub mod worker;
pub mod workspace;
pub mod worktree;

pub use bindings::hal::plugin::host;
pub use bindings::hal::plugin::types::*;
pub use el::*;
pub use reference::Ref;
pub use remote::is_remote;
pub use vector::{expand_vector_action, vector};
pub use worker::Worker;

/// The key [`host::kv_get`] answers (with the reason) when this plugin's
/// storage was there at load but couldn't be read: nothing else of it is
/// in the map (the host set a copy of the file aside), so it isn't a fresh
/// install. It's never saved: the next load says how that one went. What
/// you set meanwhile isn't written over a file that couldn't be read (it
/// stays in memory), and one that won't parse is kept aside before your
/// first save replaces it.
pub const KV_UNREADABLE: &str = "hal.storage-unreadable";

/// Implement this for your plugin type (which must also be `Default`) and
/// register it with [`export_plugin!`].
pub trait Plugin: Default + 'static {
    /// What the plugin provides (see [`manifest`]). Asked once per load.
    fn manifest(&self) -> Manifest;

    /// Called once after loading. `previous` is what [`Plugin::save_state`]
    /// returned before a hot reload.
    fn init(&mut self, previous: Option<String>) {
        let _ = previous;
    }

    /// Render a mounted panel or layout (`view.surface` says which).
    fn render(&mut self, view: &ViewInfo) -> El;

    /// Render one row of a [`list`] node. Rows are cached by key.
    fn render_item(&mut self, view: &ViewInfo, list: &str, key: &str) -> El {
        let _ = (view, list, key);
        div()
    }

    /// A click/input/command/timer event. `view` is the view it came from
    /// (`None` for timers, and for commands run on the Mac; a command run
    /// from a panel's menu in the mobile app has that view).
    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        let _ = (view, event);
    }

    /// App state changed (threads, plugins, settings…): see [`HostEvent`].
    /// Your views re-render after it either way.
    fn on_host_event(&mut self, event: HostEvent) {
        let _ = event;
    }

    /// State to carry over a hot reload (see [`util::save`]/[`util::restore`]).
    fn save_state(&self) -> Option<String> {
        None
    }

    /// `hal call <your-id> <method> [args…]`, usually run by Claude after
    /// reading your [`ManifestBuilder::skill`]. Return the text to print:
    /// `Ok` for success, `Err` and `hal` exits non-zero. Work that outlives
    /// the call can answer [`pending::line`], and `hal call` waits for it.
    ///
    /// Every plugin answers `help`: when yours returns `Err` for a bare `help`
    /// (no arguments; this default does), that error is dropped and the
    /// answer is your skills' text, so agents can learn your methods without
    /// guessing. Answer `help` yourself to say more.
    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        let _ = (args, caller);
        Err(format!("This plugin has no method \"{method}\"."))
    }
}

/// Export a [`Plugin`] type as this component's implementation, and its
/// [`Worker`] type if it has one: `export_plugin!(MyPlugin, worker: MyWorker)`.
#[macro_export]
macro_rules! export_plugin {
    ($ty:ty) => {
        $crate::export_plugin!($ty, worker: $crate::worker::NoWorker);
    };
    ($ty:ty, worker: $worker:ty) => {
        struct __HalGuest;

        impl $crate::bindings::Guest for __HalGuest {
            fn manifest() -> $crate::Manifest {
                let mut manifest = $crate::__glue::with::<$ty, _>(|p| $crate::Plugin::manifest(p));
                // Expanded in the plugin's crate: its own Cargo.toml version.
                if manifest.version.is_empty() {
                    manifest.version = env!("CARGO_PKG_VERSION").into();
                }
                manifest
            }
            fn init(previous: Option<String>) {
                $crate::__glue::with::<$ty, _>(|p| $crate::Plugin::init(p, previous))
            }
            fn render(view: $crate::ViewInfo) -> Vec<$crate::Node> {
                $crate::__glue::with::<$ty, _>(|p| $crate::Plugin::render(p, &view)).into_nodes()
            }
            fn render_item(view: $crate::ViewInfo, list: String, key: String) -> Vec<$crate::Node> {
                $crate::__glue::with::<$ty, _>(|p| $crate::Plugin::render_item(p, &view, &list, &key))
                    .into_nodes()
            }
            fn handle(view: Option<$crate::ViewInfo>, event: $crate::UiEvent) {
                $crate::__glue::with::<$ty, _>(|p| $crate::Plugin::handle(p, view.as_ref(), event))
            }
            fn on_host_event(event: $crate::HostEvent) {
                $crate::__glue::with::<$ty, _>(|p| $crate::Plugin::on_host_event(p, event))
            }
            fn save_state() -> Option<String> {
                $crate::__glue::with::<$ty, _>(|p| $crate::Plugin::save_state(p))
            }
            fn call(method: String, args: Vec<String>, caller: $crate::Caller) -> Result<String, String> {
                let bare_help = method == "help" && args.is_empty();
                $crate::__glue::with::<$ty, _>(|p| match $crate::Plugin::call(p, &method, args, &caller) {
                    Err(_) if bare_help => Ok($crate::__glue::help(&$crate::Plugin::manifest(p))),
                    answer => answer,
                })
            }
            fn worker(name: String, message: String) {
                $crate::__glue::with_worker::<$worker, _>(|w| $crate::Worker::message(w, &name, message))
            }
        }

        $crate::bindings::__export_plugin_world!(__HalGuest with_types_in $crate::bindings);
    };
}

#[doc(hidden)]
pub mod __glue {
    use std::{any::Any, cell::RefCell};

    thread_local! {
        static INSTANCE: RefCell<Option<Box<dyn Any>>> = const { RefCell::new(None) };
        /// In a worker instance: the [`crate::Worker`] (the plugin itself is
        /// never made there).
        static WORKER: RefCell<Option<Box<dyn Any>>> = const { RefCell::new(None) };
    }

    pub fn with<P: crate::Plugin, R>(f: impl FnOnce(&mut P) -> R) -> R {
        INSTANCE.with(|cell| {
            let mut slot = cell.borrow_mut();
            let plugin = slot
                .get_or_insert_with(|| Box::new(P::default()))
                .downcast_mut::<P>()
                .expect("plugin type");
            f(plugin)
        })
    }

    /// The answer to `hal call <id> help` for a plugin that doesn't give its
    /// own: its description and skills, or a line saying it documents none.
    pub fn help(manifest: &crate::Manifest) -> String {
        use std::fmt::Write;
        let mut text = format!("# {} (`{}`)\n", manifest.name, manifest.id);
        if !manifest.description.is_empty() {
            let _ = write!(text, "\n{}\n", manifest.description);
        }
        if manifest.skills.is_empty() {
            text.push_str("\nIt documents no `hal call` methods.\n");
        }
        for skill in &manifest.skills {
            let _ = write!(
                text,
                "\n## {}\n\n{}\n\n{}\n",
                skill.name,
                skill.description,
                skill.body.trim_end()
            );
        }
        text
    }

    pub fn with_worker<W: crate::Worker, R>(f: impl FnOnce(&mut W) -> R) -> R {
        WORKER.with(|cell| {
            let mut slot = cell.borrow_mut();
            let worker = slot
                .get_or_insert_with(|| Box::new(W::default()))
                .downcast_mut::<W>()
                .expect("worker type");
            f(worker)
        })
    }
}

// ---- Manifest builder ------------------------------------------------------

/// Start a [`Manifest`]: `manifest("me.thing", "Thing").panel(...).build()`.
pub fn manifest(id: &str, name: &str) -> ManifestBuilder {
    ManifestBuilder(Manifest {
        requirements: Vec::new(),
        id: id.into(),
        name: name.into(),
        // Filled in by `export_plugin!` from the crate's Cargo.toml.
        version: String::new(),
        description: String::new(),
        panels: Vec::new(),
        layouts: Vec::new(),
        commands: Vec::new(),
        theme: Vec::new(),
        capabilities: Vec::new(),
        viewers: Vec::new(),
        settings: Vec::new(),
        skills: Vec::new(),
        app_wide: false,
        keys: Vec::new(),
        fences: Vec::new(),
        links: Vec::new(),
    })
}

/// Builds a [`Manifest`]; start with [`manifest`], finish with
/// [`ManifestBuilder::build`].
pub struct ManifestBuilder(Manifest);

impl ManifestBuilder {
    /// A prerequisite, checked in declaration order before enabling the plugin.
    pub fn requirement(mut self, probe: RequirementProbe, title: &str, instructions: &str) -> Self {
        self.0.requirements.push(Requirement {
            probe,
            title: title.into(),
            instructions: instructions.into(),
        });
        self
    }

    /// Defaults to the plugin crate's Cargo.toml version.
    pub fn version(mut self, version: &str) -> Self {
        self.0.version = version.into();
        self
    }
    /// One line on what the plugin does, shown in Settings › Plugins.
    pub fn description(mut self, description: &str) -> Self {
        self.0.description = description.into();
        self
    }
    /// A panel other layouts can mount in a slot as `"<plugin-id>/<name>"`.
    pub fn panel(mut self, name: &str, title: &str) -> Self {
        self.0.panels.push(SurfaceInfo {
            name: name.into(),
            title: title.into(),
            description: String::new(),
            window: None,
            form_factors: Vec::new(),
            phone_scope: PanelScope::Project,
            icon: None,
            desktop: true,
            computers: true,
            listed: true,
        });
        self
    }
    /// Your panel `panel` (declared with [`Self::panel`] before this) has a
    /// phone layout for a project: [`Self::on_phone_in`] with
    /// [`PanelScope::Project`], as Tasks has.
    pub fn on_phone(self, panel: &str) -> Self {
        self.on_phone_in(panel, PanelScope::Project)
    }
    /// Your panel `panel` (declared with [`Self::panel`] before this) has a
    /// phone layout, for `scope`: the mobile app lists it there and may mount
    /// it, with `view.form_factor` [`FormFactor::Phone`] (draw one column,
    /// touch targets at least 44 px, nothing that needs hover or keys).
    /// [`PanelScope::App`]: in the drawer, opened full screen, with
    /// `view.project` and `view.thread` none. [`PanelScope::Project`]: beside
    /// a conversation, with `view.project` the project it's shown for (a
    /// scoped project plugin's panel only in its own project).
    /// [`PanelScope::Thread`]: beside a conversation, after the project's,
    /// with `view.thread` the thread and `view.project` its project. Panels
    /// without it stay on the Mac. Ignored for windows and for panels not
    /// declared yet; called again, the last scope wins.
    pub fn on_phone_in(mut self, panel: &str, scope: PanelScope) -> Self {
        if let Some(p) = self.0.panels.iter_mut().find(|p| p.name == panel && p.window.is_none()) {
            if !p.form_factors.contains(&FormFactor::Phone) {
                p.form_factors.push(FormFactor::Phone);
            }
            p.phone_scope = scope;
        }
        self
    }
    /// Your panel `panel` (declared with [`Self::panel`] before this) has a
    /// phone layout, but the mobile app doesn't list it: it's shown there
    /// only inside another phone panel that mounts it (`mount(..)`), with
    /// `view.form_factor` the phone's and that panel's `view.project` and
    /// `view.thread`. [`Self::on_phone_in`] with [`PanelScope::Nested`]. A
    /// phone's slot shows only panels with a phone layout; others show why
    /// not. Ignored for windows and for panels not declared yet.
    pub fn phone_layout(self, panel: &str) -> Self {
        self.on_phone_in(panel, PanelScope::Nested)
    }
    /// Your panel `panel` (declared with [`Self::panel`] before this) is
    /// for the phone only, for a project: [`Self::phone_only_in`] with
    /// [`PanelScope::Project`].
    pub fn phone_only(self, panel: &str) -> Self {
        self.phone_only_in(panel, PanelScope::Project)
    }
    /// Your panel `panel` (declared with [`Self::panel`] before this) is
    /// for the phone only: [`Self::on_phone_in`] with `scope`, and the Mac
    /// doesn't offer it (⌘K, pane pickers, `host::surfaces` and `hal panels`
    /// leave it out, and opening `panel:<plugin-id>/<name>` there shows why
    /// not). For a panel with nothing to show on the Mac, such as a phone
    /// summary of a Mac panel. Ignored for windows and for panels not
    /// declared yet. A later [`Self::on_phone_in`] changes only its scope:
    /// it stays phone-only.
    pub fn phone_only_in(mut self, panel: &str, scope: PanelScope) -> Self {
        self = self.on_phone_in(panel, scope);
        if let Some(p) = self.0.panels.iter_mut().find(|p| p.name == panel && p.window.is_none()) {
            p.desktop = false;
        }
        self
    }
    /// Your panel `panel` (declared with [`Self::panel`] before this) isn't
    /// offered to a paired computer that may use this Mac's panels. Every
    /// other panel the Mac's window offers is, drawn here with its desktop
    /// layout for that computer: `view.form_factor` is
    /// [`FormFactor::Desktop`], `view.project` and `view.thread` are what
    /// it's shown for there, and `workspace_here` and `active_thread`
    /// answer from them while it renders or handles an event. Use this for
    /// a panel that can't work that way (one that only makes sense beside
    /// this Mac's own window). Ignored for panels not declared yet.
    pub fn not_on_computers(mut self, panel: &str) -> Self {
        if let Some(p) = self.0.panels.iter_mut().find(|p| p.name == panel) {
            p.computers = false;
        }
        self
    }
    /// Your panel `panel` (declared with [`Self::panel`] before this) is
    /// only drawn where another panel mounts it (a card in Settings, a cost
    /// line in a drawer), so ⌘K and the pane pickers don't offer it as a
    /// pane of its own. It still mounts in a slot and opens by reference.
    /// An extension's summary needs no call: it's never offered as a pane.
    /// The phone's panel list doesn't read it: [`Self::on_phone_in`]'s scope
    /// decides there.
    /// Ignored for panels not declared yet.
    pub fn embedded(mut self, panel: &str) -> Self {
        if let Some(p) = self.0.panels.iter_mut().find(|p| p.name == panel) {
            p.listed = false;
        }
        self
    }
    /// The built-in icon (a name as [`NodeKind::Icon`] takes) to list your
    /// panel `panel` with, declared before this: the phone's drawer and a
    /// paired computer's sidebar show it beside the title. Without it, the
    /// app picks its own.
    pub fn panel_icon(mut self, panel: &str, icon: &str) -> Self {
        if let Some(p) = self.0.panels.iter_mut().find(|p| p.name == panel) {
            p.icon = Some(icon.into());
        }
        self
    }
    /// Where other devices list your panel `panel` (declared with
    /// [`Self::panel`] before this), without adding a phone layout.
    /// [`PanelScope::App`] marks an app-wide panel (Token usage, Schedules,
    /// Notification history): a paired computer lists it under this
    /// computer's sidebar section and mounts it with no project or thread.
    /// Ignored for windows and for panels not declared yet.
    pub fn panel_scope(mut self, panel: &str, scope: PanelScope) -> Self {
        if let Some(p) = self.0.panels.iter_mut().find(|p| p.name == panel && p.window.is_none()) {
            p.phone_scope = scope;
        }
        self
    }
    /// A panel that opens as a window over the app instead of in a pane:
    /// `host::open(panel:<plugin-id>/<name>)` (and ⌘K, which lists it)
    /// shows it in a frame the host draws, sized by `size`; Esc, a click
    /// outside or `host::close_modal` closes it. Pass props with
    /// `host::open_modal`.
    pub fn window(mut self, name: &str, title: &str, size: WindowSize) -> Self {
        self.0.panels.push(SurfaceInfo {
            name: name.into(),
            title: title.into(),
            description: String::new(),
            window: Some(size),
            form_factors: Vec::new(),
            phone_scope: PanelScope::Project,
            icon: None,
            desktop: true,
            computers: true,
            listed: true,
        });
        self
    }
    /// Your panel `panel` shows references of `kind` (e.g. "thread", "file",
    /// or your own `"<plugin-id>"` kind). Wherever one is opened or mounted,
    /// that panel is mounted with `view.reference` set (read it with
    /// [`Ref::of`]).
    pub fn viewer(mut self, kind: &str, panel: &str) -> Self {
        self.0.viewers.push(ViewerInfo { kind: kind.into(), panel: panel.into() });
        self
    }
    /// A section of Settings: your panel `panel` (declared by this call if
    /// it isn't yet), listed as `title` with `icon`. It's mounted beside the
    /// section list when picked, and isn't offered to panes. Open Settings
    /// at it with [`open_settings`].
    pub fn settings(mut self, panel: &str, title: &str, icon: &str) -> Self {
        if !self.0.panels.iter().any(|p| p.name == panel) {
            self = self.panel(panel, title);
        }
        self.0.settings.push(SettingsInfo {
            panel: panel.into(),
            title: title.into(),
            icon: icon.into(),
            items: Vec::new(),
        });
        self
    }
    /// A setting in the section declared last with [`Self::settings`], so
    /// Settings' search finds it by `title` or `keywords`. Picking it opens
    /// the section with `{"setting": "<id>"}` in its props (see
    /// [`highlighted_setting`]).
    pub fn setting(mut self, id: &str, title: &str, keywords: &str) -> Self {
        if let Some(section) = self.0.settings.last_mut() {
            section.items.push(SettingsItem {
                id: id.into(),
                title: title.into(),
                keywords: keywords.into(),
            });
        }
        self
    }
    /// A whole-window layout the user can switch to.
    pub fn layout(mut self, name: &str, title: &str, description: &str) -> Self {
        self.0.layouts.push(SurfaceInfo {
            name: name.into(),
            title: title.into(),
            description: description.into(),
            window: None,
            form_factors: Vec::new(),
            phone_scope: PanelScope::Project,
            icon: None,
            desktop: true,
            computers: true,
            listed: true,
        });
        self
    }
    /// A key you handle yourself rather than a command (the composer's
    /// "send"), bound to `defaults` until the user changes it in Settings.
    /// Ask what it's bound to on this host with `host::keys_for(name)` (from
    /// `render` or an event, not `init`, when the host doesn't know your keys
    /// yet) and intercept those keystrokes; use `host::hint_keys_for(name)`
    /// (or [`keys::ViewKeys`] / [`keys::label`] / [`keys::pretty`]) for key
    /// hints and remote-safe matching by declared name. Single keystrokes, no
    /// chords.
    pub fn key(mut self, name: &str, title: &str, defaults: &[&str]) -> Self {
        self.0.keys.push(KeyInfo {
            name: name.into(),
            title: title.into(),
            defaults: defaults.iter().map(|k| (*k).to_owned()).collect(),
        });
        self
    }
    /// A command (shown in the palette); `keys` like "cmd-k" binds it.
    pub fn command(mut self, name: &str, title: &str, keys: Option<&str>) -> Self {
        self.0.commands.push(CommandInfo {
            name: name.into(),
            title: title.into(),
            keys: keys.map(Into::into),
            keywords: Vec::new(),
            form_factors: Vec::new(),
        });
        self
    }
    /// Offer your command `name`, declared before this, in the mobile app
    /// too: its ⋮ menu on your panels it shows lists it, and running it
    /// there sends [`UiEvent::Command`] with that view (its
    /// `form_factor` [`FormFactor::Phone`]). Mark only commands that make
    /// sense from the phone (not one that opens a pane on the Mac).
    pub fn command_on_phone(mut self, name: &str) -> Self {
        match self.0.commands.iter_mut().find(|c| c.name == name) {
            Some(c) if !c.form_factors.contains(&FormFactor::Phone) => {
                c.form_factors.push(FormFactor::Phone);
            }
            Some(_) => {}
            None => crate::host::log(&format!(
                "command_on_phone: no command \"{name}\" declared before it; declare the command first"
            )),
        }
        self
    }
    /// More words to find your command `name` by in ⌘K, beside its title:
    /// what people call it (`&["github", "pr"]`). Declare the command first.
    pub fn command_keywords(mut self, name: &str, keywords: &[&str]) -> Self {
        match self.0.commands.iter_mut().find(|c| c.name == name) {
            Some(command) => command.keywords.extend(keywords.iter().map(|k| (*k).to_owned())),
            None => crate::host::log(&format!(
                "command_keywords: no command \"{name}\" declared before it; declare the command first"
            )),
        }
        self
    }
    /// Override a theme token, e.g. `.theme("accent", 0x7dd3fcff)`. To change
    /// colors while running, use `host::set_theme` instead.
    pub fn theme(mut self, token: &str, rgba: u32) -> Self {
        self.0.theme.push((token.into(), rgba));
        self
    }
    /// Ask for a power beyond the sandbox. The user approves it once for
    /// your plugin. Known: `"process"` (run programs and terminals, see
    /// [`process`]), `"read-files"` (open text files of any size with
    /// `host::file_open` and show them with [`file_view`]; `host::read_file`,
    /// `read_folder`, `watch`), `"write-files"` (`host::write_file`,
    /// `copy_file`, `remove_file`, `screenshot`), `"web"` (open web pages:
    /// `host::webview_open`), `"local-network"` (HTTP to servers on this Mac
    /// and the local network, see [`http`]) and `"threads"` (drive agent threads:
    /// `host::send(_with)`, `queue_message`, `start_thread(_with)`,
    /// `answer_permission`, `answer_question`, `interrupt`, `stop_task`,
    /// `delete_thread`, `archive_thread`, `remove_project`, `create_plugin`,
    /// `new_worktree_thread`, `move_to_new_worktree`, `new_thread` or
    /// `new_pane_thread` in an unknown local folder, and `set_mode` or
    /// `set_new_thread_defaults` to a mode other than `Ask`/`Plan`). Built-ins and your copies of them have
    /// "threads", "web" and "local-network" without asking. `set_claude_config_dir` is
    /// retired: it always refuses.
    ///
    /// Two more say what your plugin is and need no approval:
    /// `"agent-provider"` (it runs threads on an agent CLI; see [`agent`])
    /// and `"importer"` (it brings in threads from another app; see
    /// [`import`]).
    pub fn capability(mut self, capability: &str) -> Self {
        if !self.0.capabilities.iter().any(|c| c == capability) {
            self.0.capabilities.push(capability.into());
        }
        self
    }
    /// Teach Claude something, usually your [`Plugin::call`] methods: the
    /// skill `halicarnassus:<name>` in every new session. Only `description`
    /// (say when to use it) is in context until Claude reads `body`
    /// (markdown).
    pub fn skill(mut self, name: &str, description: &str, body: &str) -> Self {
        self.0.skills.push(SkillInfo {
            name: name.into(),
            description: description.into(),
            body: body.into(),
        });
        self
    }
    /// Draw fenced code blocks in `language` (```` ```mermaid ````) wherever
    /// markdown shows them: `panel` is mounted in the block's place with the
    /// props `{"lang", "source"}`, once the block is closed.
    pub fn fence(mut self, language: &str, panel: &str) -> Self {
        self.0.fences.push(FenceInfo { language: language.into(), panel: panel.into() });
        self
    }
    /// Show web links matching `pattern` yourself, as `<kind>:<link>` for
    /// your viewer of `kind`, instead of the app's browser: e.g.
    /// `.link("https://github.com/*/*/pull/*", "my.plugin")`. `*` is one
    /// path segment; the link may go on past the pattern with `/`, `?` or
    /// `#`. ⌘- and ⌥-clicks still go to the default browser.
    pub fn link(mut self, pattern: &str, kind: &str) -> Self {
        self.0.links.push(LinkInfo {
            pattern: pattern.into(),
            kind: kind.into(),
            phone_panel: None,
        });
        self
    }
    /// The link `pattern` (declared with [`Self::link`] before this) opens
    /// your panel `panel` on the phone: a phone panel (see
    /// [`Self::on_phone_in`] or [`Self::phone_only`]) for the app or a
    /// project, mounted full screen with props `{"link": "<the link>"}`
    /// (read it with [`prop`]`(view, "link")`) when
    /// a link matching it is tapped there, in a message or a panel, or a
    /// phone tap's `open` names one. Without it the phone opens such links
    /// in the browser. Ignored for a pattern not declared yet.
    pub fn link_on_phone(mut self, pattern: &str, panel: &str) -> Self {
        for link in self.0.links.iter_mut().filter(|l| l.pattern == pattern) {
            link.phone_panel = Some(panel.into());
        }
        self
    }
    /// For a plugin in a project's `.halicarnassus/plugins/`: work in every
    /// project, not only that one.
    pub fn app_wide(mut self) -> Self {
        self.0.app_wide = true;
        self
    }
    /// The finished manifest, for [`Plugin::manifest`].
    pub fn build(self) -> Manifest {
        self.0
    }
}

// ---- Small conveniences ------------------------------------------------------

/// Nothing set: a thread like any new one (see `host::start_thread_with`).
/// `ThreadOptions { title: Some(…), ..Default::default() }`.
impl Default for ThreadOptions {
    fn default() -> Self {
        ThreadOptions {
            model: None,
            mode: None,
            effort: None,
            title: None,
            instructions: None,
            rules: PermissionRules::default(),
            parent: None,
            background: false,
            account: None,
        }
    }
}

#[expect(clippy::derivable_impls, reason = "generated by wit-bindgen without #[derive(Default)]")]
impl Default for PermissionRules {
    fn default() -> Self {
        PermissionRules { allow: Vec::new(), deny: Vec::new(), ask: Vec::new() }
    }
}

// The records a plugin builds and hands to the host get `Default`, so build
// them as `Record { field: …, ..Default::default() }`. A new WIT field (the
// additive way the contract grows) then gets its default instead of breaking
// every plugin that wrote the struct out in full.

/// An `info` notification with nothing set:
/// `NotificationSpec { title: …, ..Default::default() }`.
impl Default for NotificationSpec {
    fn default() -> Self {
        NotificationSpec {
            key: String::new(),
            kind: String::new(),
            level: NotificationLevel::Info,
            title: String::new(),
            body: None,
            open: None,
            actions: Vec::new(),
            sticky: false,
        }
    }
}

/// Sent as `send` would: for the user, not quiet, no meta.
impl Default for SendOptions {
    fn default() -> Self {
        SendOptions { as_plugin: false, quiet: false, meta: Vec::new() }
    }
}

/// `CommandRef { id: …, title: …, ..Default::default() }`: no keys, plugin
/// name or keywords, not an on/off command. For tests and fakes; the host
/// lists the real ones (`host::commands`).
impl Default for CommandRef {
    fn default() -> Self {
        CommandRef {
            id: String::new(),
            title: String::new(),
            keys: None,
            plugin_name: String::new(),
            on: None,
            keywords: Vec::new(),
        }
    }
}

/// `CatalogEntry { reference: …, title: …, ..Default::default() }`: no icon,
/// detail, status or keywords, not busy, not resolving in place.
impl Default for CatalogEntry {
    fn default() -> Self {
        CatalogEntry {
            reference: String::new(),
            title: String::new(),
            icon: None,
            detail: None,
            busy: false,
            status: None,
            keywords: Vec::new(),
            resolves_in_place: false,
        }
    }
}

/// No project, no thread.
impl Default for WorkspaceContext {
    fn default() -> Self {
        WorkspaceContext { project: None, thread: None }
    }
}

/// The manifest's title, not a toggle.
impl Default for CommandState {
    fn default() -> Self {
        CommandState { title: None, on: None }
    }
}

/// Square glass with no rim, cutout or hint card.
impl Default for BackdropSpec {
    fn default() -> Self {
        BackdropSpec { radius: 0.0, rim: None, cutout: None, title: None, hints: Vec::new() }
    }
}

/// Offered everywhere, chips not clickable, no items.
impl Default for MentionSource {
    fn default() -> Self {
        MentionSource {
            plugin: String::new(),
            kind: String::new(),
            name: String::new(),
            icon: String::new(),
            folders: Vec::new(),
            open_method: String::new(),
            items: Vec::new(),
        }
    }
}

/// One with only what's set: `Mentionable { token: …, title: …,
/// ..Default::default() }`.
impl Default for Mentionable {
    fn default() -> Self {
        Mentionable {
            token: String::new(),
            title: String::new(),
            detail: String::new(),
            label: String::new(),
            icon: String::new(),
            context: String::new(),
        }
    }
}

/// The user's login shell, piped, in their home folder (see
/// [`process::Spawn`], which builds these for you).
impl Default for SpawnOptions {
    fn default() -> Self {
        SpawnOptions { command: Vec::new(), cwd: String::new(), env: Vec::new(), pty: None }
    }
}

/// Read a string field from a view's JSON props (`{"thread": "…"}`).
pub fn prop(view: &ViewInfo, key: &str) -> Option<String> {
    match json::Value::parse(&view.props)?.get(key)? {
        json::Value::String(s) => Some(s.clone()),
        json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

/// Build JSON props for a [`mount`]: `props(&[("thread", id)])`.
pub fn props(pairs: &[(&str, &str)]) -> String {
    json::Value::Object(
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), json::Value::String((*v).to_owned())))
            .collect(),
    )
    .to_string()
}

/// Encode an action with an argument: `action("select", id)` → `"select:<id>"`.
/// Decode with `str::split_once(':')`.
pub fn action(name: &str, arg: impl std::fmt::Display) -> String {
    format!("{name}:{arg}")
}

/// The panel that draws Settings (`hal.settings`).
pub const SETTINGS: &str = "hal.settings/settings";

/// Open Settings over the window, at `section` (a qualified panel such as
/// `"hal.themes/themes"`, see [`ManifestBuilder::settings`]) or else where
/// it was last.
pub fn open_settings(section: Option<&str>) {
    host::open_modal(SETTINGS, &props(&[("section", section.unwrap_or_default())]));
}

/// Open Settings → Projects directly at the project at `path`.
pub fn open_project_settings(path: &str) {
    host::open_modal(SETTINGS, &props(&[("section", "hal.settings/projects"), ("project", path)]));
}

#[expect(clippy::derivable_impls, reason = "generated by wit-bindgen without #[derive(Default)]")]
impl Default for ProjectSettings {
    fn default() -> Self {
        ProjectSettings {
            name: None,
            initials: None,
            provider: None,
            model: None,
            effort: None,
            auto_archive_hours: None,
            account: None,
        }
    }
}

/// All-time daily overview with no project or provider filter.
impl Default for UsageQuery {
    fn default() -> Self {
        UsageQuery {
            from_at: None,
            to_at: None,
            bucket: UsageBucket::Day,
            utc_offset: 0,
            project: None,
            provider: None,
        }
    }
}

/// In a Settings section: the setting Settings' search opened it at, to
/// highlight (see [`ManifestBuilder::setting`]).
pub fn highlighted_setting(view: &ViewInfo) -> Option<String> {
    prop(view, "setting").filter(|s| !s.is_empty())
}

/// The Providers group in Settings (`hal.settings`): agent providers (Claude
/// Code, Codex, …) put their sections in it with [`settings_subsection`].
pub const SETTINGS_PROVIDERS: &str = "hal.settings/providers";

/// Put your Settings section `panel` (declared with
/// [`ManifestBuilder::settings`]) inside a group: another section, such as
/// [`SETTINGS_PROVIDERS`], whose qualified panel is `group`. Settings then
/// lists the group, not your section, on its left, and shows your section as
/// one of the group's tabs, titled `title`, lower `order` first. Search and
/// [`open_settings`] still find your section by its own panel.
///
/// Pass it to `host::extend` in `init`, with any other extensions you have
/// (each call replaces the last). Any section can be a group: declare one and
/// others can join it. A group that declares settings of its own shows them
/// in a first tab, "General".
pub fn settings_subsection(
    group: &str,
    panel: &str,
    title: &str,
    icon: &str,
    order: i32,
) -> Extension {
    Extension {
        point: group.into(),
        panel: panel.into(),
        title: title.into(),
        icon: icon.into(),
        summary: String::new(),
        order,
    }
}

/// A Settings heading: small and faint, or in the accent color when
/// Settings' search opened the section at it.
pub fn settings_heading(label: &str, highlighted: bool) -> El {
    ui::section_heading_highlighted(label, highlighted)
}

/// A timer token no other plugin instance has used: `"<name>:<random hex>"`.
///
/// Timers outlive a reload, so a chain an earlier instance armed with a fixed
/// token would fire into the new one and the chains would double up. Arm with
/// a fresh token, keep it, and in `on_timer` act only on the one you kept:
///
/// ```ignore
/// let token = timer_token("tick");
/// host::set_timer(1000, &token);
/// self.ticking = Some(token);
/// ```
pub fn timer_token(name: &str) -> String {
    use std::hash::BuildHasher;
    format!("{name}:{:x}", std::collections::hash_map::RandomState::new().hash_one(()))
}

/// Whether any view on screen shows this reference (see [`host::views`]),
/// e.g. to make a "toggle" command `open` or `close` it.
pub fn shown(reference: &str) -> bool {
    host::views().iter().any(|v| v.reference == reference)
}

/// Whether plugin `id` is currently loaded (a mount of a panel from an
/// unloaded plugin draws an error box). Reads [`interests::Topic::Plugins`].
pub fn plugin_loaded(id: &str) -> bool {
    host::plugins().iter().any(|p| p.id == id && p.state == PluginState::Loaded)
}

/// The thread a conversation-style panel shows: the `thread:` reference it
/// was mounted for, else its `thread` prop, else the active thread.
pub fn view_thread(view: &ViewInfo) -> Option<String> {
    Ref::of(view)
        .and_then(|r| r.id_of(Ref::THREAD).map(str::to_owned))
        .or_else(|| prop(view, "thread"))
        .filter(|t| !t.is_empty())
        .or_else(host::active_thread)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_without_skills_says_there_are_no_methods() {
        let mut m = manifest("me.t", "Thing").build();
        m.description = "Shows things.".into();
        assert_eq!(
            __glue::help(&m),
            "# Thing (`me.t`)\n\nShows things.\n\nIt documents no `hal call` methods.\n"
        );
    }

    #[test]
    fn help_lists_each_skill() {
        let m = manifest("me.t", "Thing")
            .skill("things", "Use for things.", "`hal call me.t list`\n")
            .skill("more", "Use for more.", "`hal call me.t more`")
            .build();
        let help = __glue::help(&m);
        assert_eq!(
            help,
            "# Thing (`me.t`)\n\n## things\n\nUse for things.\n\n`hal call me.t list`\n\
             \n## more\n\nUse for more.\n\n`hal call me.t more`\n"
        );
    }

    #[test]
    fn on_phone_marks_a_pane_panel_once() {
        let m = manifest("me.t", "T")
            .panel("list", "List")
            .panel("other", "Other")
            .window("pick", "Pick", WindowSize::Compact)
            .on_phone("list")
            .on_phone("list")
            .on_phone("pick")
            .on_phone("missing")
            .build();
        let factors = |name: &str| {
            m.panels.iter().find(|p| p.name == name).map(|p| p.form_factors.clone()).unwrap()
        };
        assert_eq!(factors("list"), [FormFactor::Phone]);
        assert!(factors("other").is_empty(), "desktop only");
        assert!(factors("pick").is_empty(), "windows aren't offered");
    }

    #[test]
    fn on_phone_in_sets_the_scope_and_panel_icon_the_icon() {
        let m = manifest("me.t", "T")
            .panel("tasks", "Tasks")
            .panel("usage", "Usage")
            .panel("changes", "Changes")
            .on_phone("tasks")
            .on_phone_in("usage", PanelScope::App)
            .on_phone_in("changes", PanelScope::Project)
            .on_phone_in("changes", PanelScope::Thread)
            .panel_icon("usage", "cpu")
            .panel_icon("missing", "x")
            .build();
        let panel = |name: &str| m.panels.iter().find(|p| p.name == name).unwrap();
        assert_eq!(panel("tasks").phone_scope, PanelScope::Project, "on_phone is a project's");
        assert_eq!(panel("usage").phone_scope, PanelScope::App);
        assert_eq!(panel("usage").form_factors, [FormFactor::Phone]);
        assert_eq!(panel("changes").phone_scope, PanelScope::Thread, "the last wins");
        assert_eq!(panel("changes").form_factors, [FormFactor::Phone], "once");
        assert_eq!(panel("usage").icon.as_deref(), Some("cpu"));
        assert_eq!(panel("tasks").icon, None);
    }

    #[test]
    fn not_on_computers_opts_one_panel_out() {
        let m = manifest("me.t", "T")
            .panel("files", "Files")
            .panel("local", "Local")
            .not_on_computers("local")
            .not_on_computers("missing")
            .build();
        let panel = |name: &str| m.panels.iter().find(|p| p.name == name).unwrap();
        assert!(panel("files").computers, "offered by default");
        assert!(!panel("local").computers);
    }

    #[test]
    fn panel_scope_marks_app_panels_without_adding_phone_form_factor() {
        let m = manifest("me.t", "T")
            .panel("schedules", "Schedules")
            .panel_scope("schedules", PanelScope::App)
            .panel_icon("schedules", "refresh")
            .window("win", "Win", WindowSize::Compact)
            .panel_scope("win", PanelScope::App)
            .build();
        let panel = |name: &str| m.panels.iter().find(|p| p.name == name).unwrap();
        assert_eq!(panel("schedules").phone_scope, PanelScope::App);
        assert!(panel("schedules").form_factors.is_empty());
        assert_eq!(panel("schedules").icon.as_deref(), Some("refresh"));
        assert_eq!(panel("win").phone_scope, PanelScope::Project);
    }

    #[test]
    fn phone_only_in_takes_a_pane_panel_off_the_mac() {
        let m = manifest("me.t", "T")
            .panel("allowance", "Allowance")
            .panel("usage", "Usage")
            .window("pick", "Pick", WindowSize::Compact)
            .on_phone_in("usage", PanelScope::App)
            .phone_only("allowance")
            .on_phone_in("allowance", PanelScope::App)
            .phone_only_in("pick", PanelScope::App)
            .phone_only_in("missing", PanelScope::App)
            .layout("tiles", "Tiles", "")
            .build();
        let panel = |name: &str| m.panels.iter().find(|p| p.name == name).unwrap();
        assert!(!panel("allowance").desktop, "on_phone_in after keeps it phone-only");
        assert_eq!(panel("allowance").form_factors, [FormFactor::Phone]);
        assert_eq!(panel("allowance").phone_scope, PanelScope::App);
        assert!(panel("usage").desktop, "on_phone keeps the Mac's");
        assert!(panel("pick").desktop && panel("pick").form_factors.is_empty(), "windows stay");
        assert!(m.layouts[0].desktop);
    }

    #[test]
    fn phone_layout_gives_a_panel_a_phone_layout_without_listing_it() {
        let m = manifest("me.t", "T")
            .panel("card", "Card")
            .window("pick", "Pick", WindowSize::Compact)
            .phone_layout("card")
            .phone_layout("pick")
            .build();
        let panel = |name: &str| m.panels.iter().find(|p| p.name == name).unwrap();
        assert_eq!(panel("card").form_factors, [FormFactor::Phone]);
        assert_eq!(panel("card").phone_scope, PanelScope::Nested);
        assert!(panel("card").desktop, "still the Mac's");
        assert!(panel("pick").form_factors.is_empty(), "windows stay");
    }

    #[test]
    fn timer_tokens_differ_per_arm() {
        let (a, b) = (timer_token("tick"), timer_token("tick"));
        assert!(a.starts_with("tick:") && b.starts_with("tick:"));
        assert_ne!(a, b);
    }
}
