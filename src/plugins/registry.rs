//! Loaded plugins, calling into them, and applying what they ask for.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use super::runtime::wit::hal::plugin::host::Topic;
use gpui::{App, BorrowAppContext as _, ClipboardItem, Global, KeyBinding, Keystroke};

use super::{
    RunPluginCommand, build_info,
    config::{self, UiConfig},
    host_api::{from_wit_attachment, from_wit_mode},
    inputs,
    interests::{self, Change, Topics},
    manager,
    runtime::{Effect, HostState, Instance, t, wit},
};
use crate::app_state;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    /// Ships with the app (`plugins/` in the source tree).
    Builtin,
    /// In the user's plugin folder (created, customized or installed).
    User,
    /// In a project's `.halicarnassus/plugins/` (see `manager::project_plugins`).
    Project,
}

pub struct PluginEntry {
    /// Crate or file name; unique per origin.
    pub key: String,
    pub origin: Origin,
    /// Crate directory, when the plugin can be rebuilt from source.
    pub source_dir: Option<PathBuf>,
    pub wasm_path: PathBuf,
    pub manifest: Option<t::Manifest>,
    pub(super) setup: super::requirements::Setup,
    pub building: bool,
    /// Last load/build/crash error (the previous build may still be running).
    pub error: Option<String>,
    pub instance: Option<Rc<RefCell<Instance>>>,
    /// Bumped on every (re)load, so views drop cached renders.
    pub generation: u64,
    /// The running instance's `HostState::serial`, set with `instance`
    /// (readable while the instance is busy): whose publishes on channels
    /// count (see `channels`).
    pub serial: Option<u64>,
    /// Newest source mtime we've built (or decided not to build).
    pub built_mtime: Option<std::time::SystemTime>,
    /// Modification time of the `.wasm` the running instance came from.
    pub loaded_mtime: Option<std::time::SystemTime>,
    /// Theme overrides the running instance set with `set-theme`, on top of
    /// its manifest's. Cleared when it reloads.
    pub runtime_theme: Vec<(String, u32)>,
    /// Keystrokes the running instance takes while one of its views has the
    /// keyboard itself (`set-view-keys`). Cleared when it reloads.
    pub view_keys: Vec<String>,
    /// Its commands bound only while one of its views has the keyboard
    /// (`scope-commands`). Cleared when it reloads.
    pub scoped_commands: Vec<String>,
    /// What its commands say now, by name (`set-command-state`); one that
    /// never said keeps its manifest's title. Cleared when it reloads.
    pub command_states: Vec<(String, t::CommandState)>,
    /// Its drop targets that are list items: action prefixes and their
    /// list's axis (`list-drops`). Cleared when it reloads.
    pub list_drops: Vec<(String, t::Axis)>,
    /// The drags it follows (`watch-drags`). Cleared when it reloads.
    pub watch_drags: Option<DragWatch>,
    /// The targets over which it shows a dragged reference itself
    /// (`watch-reference-drops`). Cleared when it reloads.
    pub watch_references: Option<ReferenceWatch>,
    /// Its drags drawn as small windows (`drag-cards`). Cleared when it
    /// reloads.
    pub drag_cards: Vec<t::DragCard>,
    /// Id prefixes of its nodes that glide to where a drag moves them
    /// (`glide-nodes`). Cleared when it reloads.
    pub glide_nodes: Vec<String>,
    /// What a click on one of its splits' dividers sends, before the
    /// dividers it names (`divider-clicks`); empty: nothing. Cleared when
    /// it reloads.
    pub divider_clicks: String,
    /// Its nodes drawn as sliders: click-action prefixes and their number
    /// of stops (`sliders`). Cleared when it reloads.
    pub sliders: Vec<(String, u32)>,
    /// What the running instance offers to `@`-mention (`set-mentionables`),
    /// one source per kind. Cleared when it reloads.
    pub mentions: Vec<t::MentionSource>,
    /// Its panels mounted in other plugins' views (`extend`). Cleared when
    /// it reloads.
    pub extensions: Vec<t::Extension>,
    /// Its menus in the app's menu bar (`set-menus`). Cleared when it
    /// reloads.
    pub menus: Vec<wit::hal::plugin::host::Menu>,
    /// The serial of the instance that set [`Self::menus`]: who put an
    /// item in the bar, as the item says when it's chosen.
    pub menus_from: Option<u64>,
    /// Modification time of the `.wasm` this app last built from source.
    pub fresh_mtime: Option<std::time::SystemTime>,
    /// The build the running instance came from.
    pub loaded: Option<LoadedBuild>,
    /// The source as it is now (refreshed by `manager`'s source probe).
    pub source_info: Option<build_info::SourceInfo>,
    /// How many `hal build`s are publishing it: their errors go back to the
    /// caller, not into a toast.
    pub quiet_builds: u32,
    /// The last build of its source (of `built_mtime`) failed: the build
    /// running, if any, is older, and that error stands until one succeeds.
    pub last_build_failed: bool,
    /// The error the last `hal build` was told about. The Plugins panel
    /// shows it; the corner doesn't toast it (see [`PluginEntry::problem`]).
    pub quiet_error: Option<String>,
    /// For a built-in: what its `init` asked for at launch while the user's
    /// copy of it was still loading (see `manager::swap_in`).
    pub held_effects: Vec<super::runtime::Effect>,
}

/// Which build an instance came from (see the WIT's `plugin-build`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadedBuild {
    /// The `.wasm`'s modification time: when it was built.
    pub wasm_mtime: std::time::SystemTime,
    /// This app built it.
    pub fresh: bool,
    /// The machine code came from the compiled cache.
    pub from_cache: bool,
}

impl PluginEntry {
    /// Note what its command `name` says now (`set-command-state`). A name
    /// its manifest doesn't have is a mistake: logged, not kept.
    fn set_command_state(&mut self, name: &str, state: &t::CommandState) {
        if !self.manifest.as_ref().is_some_and(|m| m.commands.iter().any(|c| c.name == name)) {
            plugin_log!(
                self.key,
                "[plugins] {}: set-command-state for “{name}”, which isn't one of its commands",
                self.key
            );
            return;
        }
        match self.command_states.iter_mut().find(|(n, _)| n == name) {
            Some((_, old)) => old.clone_from(state),
            None => self.command_states.push((name.to_owned(), state.clone())),
        }
    }

    /// Its commands offered on the phone (`command-info.form-factors`), as
    /// ⌘K titles them now: (name, title, on).
    /// Its commands a remote view lists: a phone's those with a phone
    /// layout, a `desktop` view's all of them, with their default keys.
    fn remote_commands(&self, desktop: bool) -> Vec<RemoteCommand> {
        let Some(m) = &self.manifest else { return Vec::new() };
        m.commands
            .iter()
            .filter(|c| desktop || c.form_factors.contains(&t::FormFactor::Phone))
            .map(|c| {
                let (title, on) = self.command_now(c);
                let keys = if desktop { c.keys.iter().cloned().collect() } else { Vec::new() };
                RemoteCommand { name: c.name.clone(), title, on, keys }
            })
            .collect()
    }

    /// What its command `c` says now, and whether it's on: the state it
    /// set, else the manifest's title (and not an on/off command).
    fn command_now(&self, c: &t::CommandInfo) -> (String, Option<bool>) {
        match self.command_states.iter().find(|(name, _)| *name == c.name) {
            Some((_, state)) => (state.title.clone().unwrap_or_else(|| c.title.clone()), state.on),
            None => (c.title.clone(), None),
        }
    }

    pub fn new(
        key: String,
        origin: Origin,
        source_dir: Option<PathBuf>,
        wasm_path: PathBuf,
    ) -> Self {
        PluginEntry {
            key,
            origin,
            source_dir,
            wasm_path,
            manifest: None,
            setup: Default::default(),
            building: false,
            error: None,
            instance: None,
            generation: 0,
            serial: None,
            built_mtime: None,
            loaded_mtime: None,
            runtime_theme: Vec::new(),
            view_keys: Vec::new(),
            scoped_commands: Vec::new(),
            command_states: Vec::new(),
            list_drops: Vec::new(),
            watch_drags: None,
            watch_references: None,
            drag_cards: Vec::new(),
            glide_nodes: Vec::new(),
            divider_clicks: String::new(),
            sliders: Vec::new(),
            mentions: Vec::new(),
            extensions: Vec::new(),
            menus: Vec::new(),
            menus_from: None,
            fresh_mtime: None,
            loaded: None,
            source_info: None,
            quiet_builds: 0,
            last_build_failed: false,
            quiet_error: None,
            held_effects: Vec::new(),
        }
    }

    /// What to toast about it: a crash always, and an error unless it went
    /// back to the `hal build` that asked for it (the editor fixes those).
    pub fn problem(&self) -> Option<String> {
        let quiet =
            self.quiet_builds > 0 || (self.error.is_some() && self.error == self.quiet_error);
        let crash = || {
            self.instance.as_ref().and_then(|i| i.try_borrow().ok()?.poisoned().map(str::to_owned))
        };
        self.error.clone().filter(|_| !quiet).or_else(crash)
    }

    /// Its source has changes the running build doesn't: edited since that
    /// build, or never loaded. Saving doesn't load them; publishing does
    /// (`hal build`, Load changes), or live reload.
    pub fn unpublished(&self) -> bool {
        if self.source_dir.is_none() || self.bundled() {
            return false;
        }
        let Some(loaded) = self.loaded else { return true };
        // A build of the source as it was then that succeeded counts too:
        // cargo leaves the `.wasm` alone when what changed isn't code.
        let built = self.built_mtime.filter(|_| !self.last_build_failed);
        let published = built.map_or(loaded.wasm_mtime, |b| b.max(loaded.wasm_mtime));
        self.source_info
            .as_ref()
            .and_then(|s| s.modified)
            .is_some_and(|modified| modified > published)
    }

    pub fn id(&self) -> Option<&str> {
        self.manifest.as_ref().map(|m| m.id.as_str())
    }

    /// A built-in from the app's bundle (the app isn't running from its
    /// source tree). It ships built, inside a bundle that's read-only (and
    /// signed), so it's never rebuilt: its source is there for Customize,
    /// which copies it into the user's plugin folder, and for merging
    /// updates into such copies.
    pub fn bundled(&self) -> bool {
        self.origin == Origin::Builtin && !manager::running_from_source()
    }

    /// For a project plugin: the project it came from (the folder holding
    /// `.halicarnassus/plugins/<crate>`).
    pub fn project_root(&self) -> Option<&Path> {
        if self.origin != Origin::Project {
            return None;
        }
        self.source_dir.as_deref()?.parent()?.parent()?.parent()
    }

    /// A project plugin that works only in its own project (it didn't ask
    /// to be app-wide).
    pub fn scoped(&self) -> bool {
        self.origin == Origin::Project && !self.manifest.as_ref().is_some_and(|m| m.app_wide)
    }

    /// Whether this plugin works for something in `cwd`: everything does,
    /// except a scoped project plugin outside its project.
    pub fn serves(&self, cwd: &Path) -> bool {
        !self.scoped() || self.project_root().is_some_and(|root| cwd.starts_with(root))
    }

    /// Which build is running and where it came from, if one has loaded.
    pub fn build(&self) -> Option<t::PluginBuild> {
        let loaded = self.loaded?;
        let source = self.source_info.as_ref();
        let git = source.and_then(|s| s.git.as_ref());
        Some(t::PluginBuild {
            wasm: self.wasm_path.display().to_string(),
            fresh: loaded.fresh,
            from_cache: loaded.from_cache,
            built_at: unix_secs(loaded.wasm_mtime),
            source_modified_at: source.and_then(|s| s.modified).and_then(unix_secs),
            git: git.map(|g| t::SourceGit {
                root: g.root.display().to_string(),
                main_checkout: g.main_checkout.as_ref().map(|p| p.display().to_string()),
                branch: g.branch.clone(),
                default_branch: g.default_branch,
                commit: g.commit.clone(),
                uncommitted: g.uncommitted,
            }),
            off_main: self.origin == Origin::Builtin
                && git.is_some_and(build_info::GitInfo::off_main),
        })
    }

    pub fn running(&self) -> bool {
        self.instance
            .as_ref()
            .is_some_and(|i| i.try_borrow().map_or(true, |i| i.poisoned().is_none()))
    }
}

/// A command a remote view lists ([`PluginRegistry::plugin_commands`]):
/// its name, what it says now, whether it's on (for one that turns
/// something on and off), and its default keys (a desktop view's only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteCommand {
    pub name: String,
    pub title: String,
    pub on: Option<bool>,
    pub keys: Vec<String>,
}

/// A panel the phone may show ([`PluginRegistry::phone_panels`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhonePanel {
    pub plugin: String,
    pub panel: String,
    pub title: String,
    /// A scoped project plugin's repo: shown in that project only.
    pub project: Option<String>,
    /// Where the phone lists it (`surface-info.phone-scope`). A scoped
    /// project plugin's `app` panel is its project's: it only runs there.
    pub scope: t::PanelScope,
    /// A built-in icon's name to list it with.
    pub icon: Option<String>,
}

/// A panel a paired computer may be offered
/// ([`PluginRegistry::computer_panels`]): one the Mac's pane picker lists,
/// or an extension at one of its points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputerPanel {
    pub plugin: String,
    pub panel: String,
    pub title: String,
    /// A scoped project plugin's repo: shown in that project only.
    pub project: Option<String>,
    /// Whether the panel is app-wide, a project's or a thread's
    /// (`surface-info.phone-scope`, coerced from `App` to `Project` for a
    /// scoped project plugin, as for the phone).
    pub scope: t::PanelScope,
    pub icon: Option<String>,
    /// For an extension: its point, its summary panel (unqualified, empty
    /// for none) and its order.
    pub extension: Option<(String, String, i32)>,
}

/// [`PluginRegistry::computer_panels`] of these plugins. By the manifests
/// and extensions alone, not anything a window holds, so a headless Mac
/// offers the same.
fn computer_panels_of<'a>(entries: impl Iterator<Item = &'a PluginEntry>) -> Vec<ComputerPanel> {
    let entries: Vec<(&PluginEntry, &t::Manifest)> =
        entries.filter_map(|e| Some((e, e.manifest.as_ref()?))).collect();
    // Whether extension point `point` ("<plugin>/<name>") is somewhere a
    // computer is shown: not when it names a surface of its plugin that
    // isn't offered (Settings' sections: `hal.settings/providers`), so
    // what extends it isn't either, nor a point whose plugin isn't running
    // (nothing would place it). A point that names no surface (the
    // conversation's drawer) is the extender's to place.
    let point_offered = |point: &str| {
        let Some((plugin, name)) = split_qualified(point) else { return false };
        let Some((_, m)) = entries.iter().find(|(_, m)| m.id == plugin) else { return false };
        let surface = m.panels.iter().chain(&m.layouts).find(|p| p.name == name);
        surface.is_none_or(|p| {
            !m.layouts.iter().any(|l| l.name == name)
                && computer_offered(p)
                && !pane_hidden(m, name)
        })
    };
    let mut picker = Vec::new();
    let mut extensions = Vec::new();
    for &(entry, m) in &entries {
        let project =
            entry.scoped().then(|| entry.project_root().map(|p| p.display().to_string())).flatten();
        let hidden = |name: &str| pane_hidden(m, name);
        let offered = |p: &&t::SurfaceInfo| computer_offered(p);
        // An extension's panel and its summary are offered as that extension
        // (placed where this Mac's window places it), not as panes of their
        // own: a summary is only drawn beside its extension.
        let placed =
            |name: &str| entry.extensions.iter().any(|x| x.panel == name || x.summary == name);
        let pane = |p: &&t::SurfaceInfo| {
            !placed(&p.name)
                && p.listed
                && (!hidden(&p.name)
                    // An app-wide panel that is also a viewer (Token usage,
                    // which opens on its overview with no reference) is
                    // offered as an app panel too, unless it's a Settings
                    // section or fence.
                    || (p.phone_scope == t::PanelScope::App
                        && project.is_none()
                        && !settings_or_fence(m, &p.name)))
        };
        for p in m.panels.iter().filter(offered).filter(pane) {
            let scope = match p.phone_scope {
                t::PanelScope::App if project.is_some() => t::PanelScope::Project,
                scope => scope,
            };
            picker.push(ComputerPanel {
                plugin: m.id.clone(),
                panel: p.name.clone(),
                title: p.title.clone(),
                project: project.clone(),
                scope,
                icon: p.icon.clone(),
                extension: None,
            });
        }
        for x in entry.extensions.iter().filter(|x| point_offered(&x.point)) {
            // A Settings section or a viewer isn't offered as an extension
            // either: it's that, wherever it's mounted.
            let Some(p) =
                m.panels.iter().find(|p| p.name == x.panel && !hidden(&p.name)).filter(offered)
            else {
                continue;
            };
            // A summary that can't be offered isn't: the point goes without.
            let summary = (m.panels.iter().find(|s| s.name == x.summary && !hidden(&s.name)))
                .filter(offered)
                .map_or_else(String::new, |s| s.name.clone());
            extensions.push(ComputerPanel {
                plugin: m.id.clone(),
                panel: p.name.clone(),
                title: x.title.clone(),
                project: project.clone(),
                scope: t::PanelScope::Project,
                icon: (!x.icon.is_empty()).then(|| x.icon.clone()).or_else(|| p.icon.clone()),
                extension: Some((x.point.clone(), summary, x.order)),
            });
        }
    }
    picker.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.plugin.cmp(&b.plugin)));
    picker.extend(extensions);
    picker
}

/// Whether panel `p` may be shown for a paired computer at all: not a
/// window, one the Mac's window offers, and not opted out
/// (`surface-info.computers`).
fn computer_offered(p: &t::SurfaceInfo) -> bool {
    p.window.is_none() && on_mac(false, p) && p.computers
}

/// Whether `m`'s panel `name` is a Settings section (lives in Settings) or a
/// code block's panel (draws the block it's given): never a standalone pane.
fn settings_or_fence(m: &t::Manifest, name: &str) -> bool {
    m.settings.iter().any(|s| s.panel == name) || m.fences.iter().any(|f| f.panel == name)
}

/// Whether `m`'s panel `name` is something other than a pane, wherever it's
/// mounted: a viewer (it needs a reference), a Settings section or a code
/// block's panel. `screen::catalog` leaves these out of the Mac's pickers
/// too.
fn pane_hidden(m: &t::Manifest, name: &str) -> bool {
    m.viewers.iter().any(|v| v.panel == name) || settings_or_fence(m, name)
}

/// [`PluginRegistry::key_offers`] for `plugin`, whose manifest declares
/// `declared` and whose views take `view_keys` now.
fn key_offers_of(
    plugin: &str,
    declared: &[t::KeyInfo],
    view_keys: &[String],
    config: &UiConfig,
) -> Vec<hal_remote_proto::KeyOffer> {
    let mut out: Vec<hal_remote_proto::KeyOffer> = Vec::new();
    for stroke in view_keys {
        let named = declared.iter().find(|k| {
            super::keys::effective(&format!("{plugin}/{}", k.name), &k.defaults, config)
                .contains(stroke)
        });
        let offer = match named {
            Some(k) => {
                hal_remote_proto::KeyOffer { name: k.name.clone(), defaults: k.defaults.clone() }
            }
            None => {
                hal_remote_proto::KeyOffer { name: stroke.clone(), defaults: vec![stroke.clone()] }
            }
        };
        if !out.iter().any(|o| o.name == offer.name) {
            out.push(offer);
        }
    }
    // Declared keys unbound on this host (or all declared keys when no local
    // view has registered strokes here yet, e.g. a headless host) are still
    // offered so the paired computer's own keymap can bind them.
    for k in declared {
        let unbound =
            super::keys::effective(&format!("{plugin}/{}", k.name), &k.defaults, config).is_empty();
        if (view_keys.is_empty() || unbound) && !out.iter().any(|o| o.name == k.name) {
            out.push(hal_remote_proto::KeyOffer {
                name: k.name.clone(),
                defaults: k.defaults.clone(),
            });
        }
    }
    out
}

/// [`PluginRegistry::view_keystroke`] for `plugin`, as [`key_offers_of`].
fn keystroke_of(
    plugin: &str,
    declared: &[t::KeyInfo],
    view_keys: &[String],
    name: &str,
    config: &UiConfig,
) -> Option<String> {
    if let Some(k) = declared.iter().find(|k| k.name == name) {
        let strokes = super::keys::effective(&format!("{plugin}/{}", k.name), &k.defaults, config);
        return strokes.into_iter().find(|s| view_keys.contains(s));
    }
    view_keys.iter().find(|k| *k == name).cloned()
}

/// [`PluginRegistry::embedded_panels`] of these plugins.
fn embedded_panels_of<'a>(entries: impl Iterator<Item = &'a PluginEntry>) -> Vec<String> {
    entries
        .filter_map(|e| Some((e, e.manifest.as_ref()?)))
        .flat_map(|(e, m)| {
            let unlisted = m.panels.iter().filter(|p| !p.listed).map(|p| p.name.as_str());
            let fences = m.fences.iter().map(|f| f.panel.as_str());
            let summaries = e.extensions.iter().map(|x| x.summary.as_str());
            unlisted
                .chain(fences)
                .chain(summaries)
                .filter(|name| !name.is_empty())
                .map(move |name| format!("{}/{name}", m.id))
        })
        .collect()
}

/// [`PluginRegistry::phone_panels`] of these plugins.
fn phone_panels_of<'a>(entries: impl Iterator<Item = &'a PluginEntry>) -> Vec<PhonePanel> {
    let mut out: Vec<PhonePanel> = entries
        .filter_map(|e| Some((e, e.manifest.as_ref()?)))
        .flat_map(|(entry, m)| {
            let project = entry
                .scoped()
                .then(|| entry.project_root().map(|p| p.display().to_string()))
                .flatten();
            m.panels
                .iter()
                // `nested` ones show only inside another panel: not listed.
                .filter(|p| {
                    p.window.is_none()
                        && p.form_factors.contains(&t::FormFactor::Phone)
                        && p.phone_scope != t::PanelScope::Nested
                })
                .map(move |p| PhonePanel {
                    plugin: m.id.clone(),
                    panel: p.name.clone(),
                    title: p.title.clone(),
                    project: project.clone(),
                    scope: match p.phone_scope {
                        t::PanelScope::App if project.is_some() => t::PanelScope::Project,
                        scope => scope,
                    },
                    icon: p.icon.clone(),
                })
        })
        .collect();
    out.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.plugin.cmp(&b.plugin)));
    out
}

/// [`PluginRegistry::link_reference`] among these plugins.
fn link_reference_of<'a>(
    entries: impl Iterator<Item = &'a PluginEntry>,
    url: &str,
) -> Option<String> {
    let mut found: Option<(&PluginEntry, String)> = None;
    for entry in entries {
        let Some(m) = &entry.manifest else { continue };
        let claim = m.links.iter().find(|l| {
            link_pattern_ok(&l.pattern)
                && link_matches(&l.pattern, url)
                && m.viewers.iter().any(|v| v.kind == l.kind)
        });
        let Some(link) = claim else { continue };
        if found
            .as_ref()
            .is_none_or(|(f, _)| f.origin == Origin::Builtin && entry.origin == Origin::User)
        {
            found = Some((entry, format!("{}:{url}", link.kind)));
        }
    }
    found.map(|(_, reference)| reference)
}

/// [`PluginRegistry::link_offers`] of these plugins.
fn link_offers_of<'a>(
    entries: impl Iterator<Item = &'a PluginEntry>,
) -> Vec<hal_remote_proto::LinkOffer> {
    use hal_remote_proto::{LinkOffer, LinkOrigin};
    let mut out = Vec::new();
    for entry in entries {
        let Some(m) = &entry.manifest else { continue };
        let origin = match entry.origin {
            Origin::Builtin => LinkOrigin::Builtin,
            Origin::User => LinkOrigin::User,
            Origin::Project => LinkOrigin::Other,
        };
        let claims = m
            .links
            .iter()
            .filter(|l| link_pattern_ok(&l.pattern) && m.viewers.iter().any(|v| v.kind == l.kind));
        out.extend(claims.map(|l| LinkOffer {
            pattern: l.pattern.clone(),
            plugin: m.id.clone(),
            panel: l.phone_panel.clone(),
            origin,
        }));
    }
    out
}

/// A node drawn as a slider (`sliders`): see [`PluginRegistry::slider`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slider {
    /// The start of its click action, before `:<stop>`.
    pub prefix: String,
    /// How many stops it has (at least 2).
    pub stops: u32,
    /// The stop it's at.
    pub stop: u32,
}

pub(crate) fn slider_in(sliders: &[(String, u32)], action: &str) -> Option<Slider> {
    sliders.iter().filter(|(_, stops)| *stops > 1).find_map(|(prefix, stops)| {
        let stop = action.strip_prefix(prefix.as_str())?.strip_prefix(':')?;
        let stop = stop.parse::<u32>().unwrap_or(0).min(stops - 1);
        Some(Slider { prefix: prefix.clone(), stops: *stops, stop })
    })
}

#[derive(Default)]
pub struct PluginRegistry {
    pub entries: Vec<PluginEntry>,
    /// The first build/load pass finished (until then the window shows a splash).
    pub ready: bool,
    /// Non-blocking startup plugins (and any trailing entries waiting behind
    /// them for deterministic ID order) that haven't finished their initial
    /// build/load yet. [`plugins_ready`] stays false until this is empty.
    pub startup_pending: std::collections::BTreeSet<(String, Origin)>,
    /// Why plugins can't be built at all (no cargo, no wasm target, …).
    pub fatal: Option<String>,
    pub next_view_id: u64,
    /// Newer built-ins that couldn't be merged into the user's copies of them
    /// automatically, by crate key.
    pub updates: std::collections::BTreeMap<String, super::upstream::PendingUpdate>,
    /// The active thread's folder: scoped project plugins offer their
    /// panels and commands only inside their project.
    pub active_cwd: Option<PathBuf>,
}

impl Global for PluginRegistry {}

/// Bumped whenever plugin views should re-render.
#[derive(Default)]
pub struct RenderEpoch(pub u64);

impl Global for RenderEpoch {}

/// The drags a plugin follows (`watch-drags`).
#[derive(Clone, Debug)]
pub struct DragWatch {
    /// The `drag` actions it follows start with one of these.
    pub prefixes: Vec<String>,
    /// Its `drop` targets that show where a drag lands themselves, by
    /// action prefix (as `list-drops`): the host draws no highlight there.
    pub drawn: Vec<String>,
    /// What it hears when one starts, moves to another target or ends.
    pub action: String,
}

impl DragWatch {
    /// Whether the plugin shows where a drag lands on its target `action`.
    pub fn draws(&self, action: &str) -> bool {
        self.drawn.iter().any(|prefix| action_has_prefix(action, prefix))
    }
}

/// The `drop-reference` targets over which a plugin shows a dragged
/// reference itself (`watch-reference-drops`).
#[derive(Clone, Debug)]
pub struct ReferenceWatch {
    /// Their actions start with one of these (as `list-drops`).
    pub targets: Vec<String>,
    /// What it hears when a reference comes over one, moves, leaves or ends.
    pub action: String,
}

/// Whether `action` is `prefix`, or `prefix` and then `:` and more: how
/// `list-drops` and `watch-drags` name a plugin's targets.
pub(crate) fn action_has_prefix(action: &str, prefix: &str) -> bool {
    action.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
}

/// Anything plugins draw may have changed: every plugin view renders again.
/// When it's known what changed, [`interests::bump`] with that instead, so
/// only the plugins it concerns render.
#[track_caller]
pub fn bump_epoch(cx: &mut App) {
    interests::bump(Change::everything(), cx);
}

/// `HAL_TRACE_EPOCH=1`: log every render epoch with where it came from, and
/// the plugin events and host events behind them (see `src/dev.rs`).
pub fn trace_epoch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("HAL_TRACE_EPOCH").is_some_and(|v| v == "1"))
}

impl PluginRegistry {
    /// The entry serving plugin `id`: user copies win over built-ins, and
    /// disabled plugins don't count.
    pub fn active(&self, id: &str, config: &UiConfig) -> Option<&PluginEntry> {
        if config.disabled.contains(id) {
            return None;
        }
        self.installed(id).filter(|e| e.setup.ready())
    }

    pub(super) fn installed(&self, id: &str) -> Option<&PluginEntry> {
        self.installed_by(id, |e| e.instance.is_some())
    }

    /// [`Self::installed`], by the serial its instance loaded with: the
    /// same entry (both are set together), found without an instance, so
    /// tests can stand one up.
    pub(crate) fn serving(&self, id: &str) -> Option<&PluginEntry> {
        self.installed_by(id, |e| e.serial.is_some())
    }

    fn installed_by(&self, id: &str, loaded: fn(&PluginEntry) -> bool) -> Option<&PluginEntry> {
        let mut candidates = self.entries.iter().filter(|e| e.id() == Some(id) && loaded(e));
        let first = candidates.next()?;
        Some(
            std::iter::once(first)
                .chain(candidates)
                .find(|e| e.origin == Origin::User)
                .unwrap_or(first),
        )
    }

    /// Whether a plugin in the user's folder with crate `key` and manifest
    /// `id` is the user's copy of a built-in: a built-in has that crate name
    /// and that id (what Customize makes). Strict: both ids must be known.
    /// Trust decisions use this (see `grants`).
    pub fn copies_builtin(&self, id: &str, key: &str) -> bool {
        self.entries
            .iter()
            .any(|e| e.origin == Origin::Builtin && e.key == key && e.id() == Some(id))
    }

    /// The loaded plugin, other than crate `key` from `origin`, that already
    /// holds manifest id `id`, if any. Storage, processes, saved state,
    /// events, calls and views all go by id, so a second plugin with it
    /// would share the first's state and never get its own events. Only the
    /// user's copy of a built-in (same crate name and id) shares its id.
    /// Whoever loaded first keeps it; at launch that's built-ins, then the
    /// user's plugins, then projects' (`manager::find_plugins`' order).
    pub fn id_holder(&self, id: &str, origin: Origin, key: &str) -> Option<&PluginEntry> {
        let pair = |e: &PluginEntry| {
            e.key == key
                && matches!(
                    (e.origin, origin),
                    (Origin::Builtin, Origin::User) | (Origin::User, Origin::Builtin)
                )
        };
        // A manifest means it loaded (`manager::swap_in` sets it with the instance).
        self.entries
            .iter()
            .find(|e| e.id() == Some(id) && !(e.key == key && e.origin == origin) && !pair(e))
    }

    /// The built-in `entry` is the user's copy of, for showing them as one
    /// plugin and merging updates: a plugin in the user's folder with the
    /// built-in's crate name and manifest id. A plugin there that only
    /// shares the crate name (`user.terminal` in `plugins/terminal`) is a
    /// plugin of its own. While either hasn't loaded (a copy that stopped
    /// building after an update, say), a recorded base, which Customize
    /// makes, says it's a copy.
    pub fn builtin_of(&self, entry: &PluginEntry) -> Option<&PluginEntry> {
        if entry.origin != Origin::User {
            return None;
        }
        let builtin =
            self.entries.iter().find(|b| b.origin == Origin::Builtin && b.key == entry.key)?;
        Self::matches_builtin_id(entry, builtin.id()).then_some(builtin)
    }

    fn matches_builtin_id(user: &PluginEntry, builtin_id: Option<&str>) -> bool {
        match (user.id(), builtin_id) {
            (Some(ours), Some(theirs)) => ours == theirs,
            _ => super::upstream::base_dir(&user.key).exists(),
        }
    }

    fn copy_for(&self, key: &str, builtin_id: Option<&str>) -> Option<&PluginEntry> {
        self.entries.iter().find(|entry| {
            entry.origin == Origin::User
                && entry.key == key
                && Self::matches_builtin_id(entry, builtin_id)
        })
    }

    /// The user's copy of the built-in `builtin` (see [`Self::builtin_of`]).
    pub fn copy_of(&self, builtin: &PluginEntry) -> Option<&PluginEntry> {
        if builtin.origin != Origin::Builtin {
            return None;
        }
        self.copy_for(&builtin.key, builtin.id())
    }

    /// The copy that will hide a built-in after it installs its incoming manifest.
    pub(super) fn incoming_copy_loaded(&self, key: &str, origin: Origin, id: &str) -> Option<bool> {
        if origin != Origin::Builtin {
            return None;
        }
        self.copy_for(key, Some(id)).map(|copy| copy.instance.is_some())
    }

    /// For the built-in crate `key` (`origin` is `Builtin`) that the user has
    /// a copy of: whether the copy has loaded, and so hides the built-in
    /// ([`Self::active`] picks it). `None` for anything else.
    pub fn copy_loaded(&self, key: &str, origin: Origin) -> Option<bool> {
        if origin != Origin::Builtin {
            return None;
        }
        let builtin = self.entries.iter().find(|e| e.origin == Origin::Builtin && e.key == key)?;
        self.copy_of(builtin).map(|copy| copy.instance.is_some())
    }

    /// Whether crate `key` from `origin` is a built-in hidden behind the
    /// user's copy of it, which has loaded: what its `init` asks for would act
    /// for the copy. A copy that turns out to have an id of its own doesn't
    /// hide it.
    pub fn hidden_by_copy(&self, key: &str, origin: Origin) -> bool {
        self.copy_loaded(key, origin) == Some(true)
    }

    /// The plugin `id` names, for commands (`hal build`, `hal grant`,
    /// Customize…): the plugin with that manifest id, else that crate name.
    /// Of several: the user's copy of a built-in, then the built-in, then
    /// another plugin of the user's, then a project's (those two may have
    /// copied the id). A built-in's copy that hasn't loaded yet (so its id
    /// is unknown) still stands for it.
    pub fn named(&self, id: &str) -> Option<&PluginEntry> {
        let rank = |e: &&PluginEntry| match e.origin {
            Origin::User if self.builtin_of(e).is_some() => 0,
            Origin::Builtin => 1,
            Origin::User => 2,
            Origin::Project => 3,
        };
        let found = (self.entries.iter().filter(|e| e.id() == Some(id)).min_by_key(rank))
            .or_else(|| self.entries.iter().filter(|e| e.key == id).min_by_key(rank))?;
        Some(self.copy_of(found).unwrap_or(found))
    }

    /// Every plugin id with a loaded instance, in load order.
    fn active_entries<'a>(&'a self, config: &'a UiConfig) -> impl Iterator<Item = &'a PluginEntry> {
        let mut seen = std::collections::HashSet::new();
        self.entries.iter().filter_map(move |e| {
            let id = e.id()?;
            if !seen.insert(id) {
                return None;
            }
            self.active(id, config)
        })
    }

    /// Whether `entry` is in scope for the active thread (see `PluginEntry::serves`).
    fn in_scope(&self, entry: &PluginEntry) -> bool {
        !entry.scoped() || self.active_cwd.as_deref().is_some_and(|cwd| entry.serves(cwd))
    }

    /// The active surface `qualified` ("<plugin-id>/<name>") names, and
    /// whether it's a layout. The same as finding it in `surfaces_with`,
    /// without building that list, except that this finds phone-only panels
    /// too (`surfaces_with` leaves them out): views look
    /// surfaces up for every pane on every frame, so this allocates nothing:
    /// it looks up the plugin each '/' could end the id of.
    fn find_surface<'a>(
        &'a self,
        config: &UiConfig,
        qualified: &str,
    ) -> Option<(bool, &'a t::SurfaceInfo)> {
        qualified.match_indices('/').find_map(|(at, _)| {
            let entry = self.active(&qualified[..at], config).filter(|e| self.in_scope(e))?;
            surface_in(entry.manifest.as_ref()?, qualified)
        })
    }

    /// The panel `qualified` ("<plugin-id>/<panel>") names, for a view shown
    /// for `project` (a phone's) rather than the Mac's active thread: a
    /// scoped project plugin's only there, and none without a project.
    /// Phone-only panels count: it's for the phone. Layouts don't.
    pub fn panel_for_project(
        &self,
        config: &UiConfig,
        qualified: &str,
        project: Option<&Path>,
    ) -> Option<&t::SurfaceInfo> {
        qualified.match_indices('/').find_map(|(at, _)| {
            let entry = (self.active(qualified.get(..at)?, config))
                .filter(|e| project.map_or_else(|| !e.scoped(), |p| e.serves(p)))?;
            match surface_in(entry.manifest.as_ref()?, qualified)? {
                (false, surface) => Some(surface),
                (true, _) => None,
            }
        })
    }

    pub fn surfaces_with(&self, config: &UiConfig) -> Vec<t::SurfaceRef> {
        let mut out = Vec::new();
        for entry in self.active_entries(config).filter(|e| self.in_scope(e)) {
            if let Some(m) = &entry.manifest {
                out.extend(mac_surfaces(m));
            }
        }
        out
    }

    /// Ids of the plugins with a loaded instance.
    pub fn loaded_ids(&self, config: &UiConfig) -> Vec<String> {
        self.active_entries(config).filter_map(|e| e.id().map(str::to_owned)).collect()
    }

    /// What a web link opens as when a plugin shows such links itself
    /// (`manifest.links`): `<kind>:<link>`, for that plugin's viewer of
    /// `kind`. A plugin of the user's wins over a built-in, else the first
    /// loaded.
    pub fn link_reference(&self, url: &str, config: &UiConfig) -> Option<String> {
        link_reference_of(self.active_entries(config), url)
    }

    /// The web links plugins show themselves, for the phone's catalog: in
    /// the order [`Self::link_reference`] weighs them, with the phone panel
    /// a link names (`link-info.phone-panel`), so the phone follows the
    /// same claim ([`hal_remote_proto::Catalog::link_for`]).
    pub fn link_offers(&self, config: &UiConfig) -> Vec<hal_remote_proto::LinkOffer> {
        link_offers_of(self.active_entries(config))
    }

    /// The panel ("<plugin-id>/<panel>") that shows references of `kind`:
    /// a plugin of the user's wins over a built-in, else the first loaded.
    pub fn viewer_for(&self, kind: &str, config: &UiConfig) -> Option<String> {
        let mut found: Option<(&PluginEntry, String)> = None;
        for entry in self.active_entries(config) {
            let Some(m) = &entry.manifest else { continue };
            // A phone-only panel can't show it on the Mac: as if it weren't there.
            let shows = |v: &&t::ViewerInfo| {
                v.kind == kind
                    && m.panels.iter().find(|p| p.name == v.panel).is_none_or(|p| on_mac(false, p))
            };
            let Some(viewer) = m.viewers.iter().find(shows) else { continue };
            if found
                .as_ref()
                .is_none_or(|(f, _)| f.origin == Origin::Builtin && entry.origin == Origin::User)
            {
                found = Some((entry, format!("{}/{}", m.id, viewer.panel)));
            }
        }
        found.map(|(_, panel)| panel)
    }

    /// The panel ("<plugin-id>/<panel>") that draws fenced blocks in
    /// `language` (`fence-info`, matched without case): a plugin of the
    /// user's wins over a built-in, else the first loaded.
    /// Plugins that have crashed, and claims naming a panel the plugin
    /// doesn't have, are passed over: the block shows as code instead.
    /// A phone-only panel is passed over too: the Mac shows the block as code.
    pub fn fence_for(&self, language: &str, config: &UiConfig) -> Option<String> {
        self.fence_on(language, config, true)
    }

    /// [`Self::fence_for`], on the Mac (`mac`) or on the phone, where a
    /// phone-only panel draws it too.
    fn fence_on(&self, language: &str, config: &UiConfig, mac: bool) -> Option<String> {
        fn claim<'m>(m: &'m t::Manifest, language: &str, mac: bool) -> Option<&'m t::FenceInfo> {
            m.fences.iter().find(|f| {
                f.language.eq_ignore_ascii_case(language)
                    && m.panels.iter().any(|p| p.name == f.panel && (!mac || on_mac(false, p)))
            })
        }
        let claims = |m| claim(m, language, mac);
        // Asked for every code block on every frame: most languages nobody
        // claims, and this finds that out without the full search.
        if !self.entries.iter().any(|e| e.manifest.as_ref().is_some_and(|m| claims(m).is_some())) {
            return None;
        }
        let mut found: Option<(&PluginEntry, String)> = None;
        for entry in self.active_entries(config).filter(|e| e.running()) {
            let Some(m) = &entry.manifest else { continue };
            let Some(fence) = claims(m) else { continue };
            if found
                .as_ref()
                .is_none_or(|(f, _)| f.origin == Origin::Builtin && entry.origin == Origin::User)
            {
                found = Some((entry, format!("{}/{}", m.id, fence.panel)));
            }
        }
        found.map(|(_, panel)| panel)
    }

    /// Every fenced block language a running plugin draws, and the panel
    /// ("<plugin-id>/<panel>") that does, as [`Self::fence_for`] resolves
    /// it for the phone (phone-only panels count): what the phone's catalog offers. Sorted by language, lowercased.
    pub fn fence_claims(&self, config: &UiConfig) -> Vec<(String, String)> {
        let mut languages: Vec<String> = self
            .entries
            .iter()
            .filter_map(|e| e.manifest.as_ref())
            .flat_map(|m| m.fences.iter().map(|f| f.language.to_ascii_lowercase()))
            .collect();
        languages.sort();
        languages.dedup();
        languages
            .into_iter()
            .filter_map(|language| {
                let panel = self.fence_on(&language, config, false)?;
                Some((language, panel))
            })
            .collect()
    }

    /// Panels of running plugins with a phone layout
    /// (`surface-info.form-factors` has `phone`), for the phone's catalog,
    /// by title. A [`PhonePanel::project`] is a scoped project plugin's repo;
    /// the rest work in every project (an app-wide project plugin too, as on
    /// the Mac). Windows are left out.
    pub fn phone_panels(&self, config: &UiConfig) -> Vec<PhonePanel> {
        phone_panels_of(self.active_entries(config).filter(|e| e.running()))
    }

    /// What a paired computer that may use panels is offered, from the
    /// running plugins' manifests and extensions (never a window's state,
    /// so a headless Mac offers the same): the panels the pane picker lists
    /// (by title), then every extension at every point. Windows, layouts,
    /// phone-only panels and those with `surface-info.computers` false are
    /// left out.
    pub fn computer_panels(&self, config: &UiConfig) -> Vec<ComputerPanel> {
        computer_panels_of(self.active_entries(config).filter(|e| e.running()))
    }

    /// Which panel a computer's concrete reference opens. Use the same
    /// viewer precedence and sharing checks as a desktop mount.
    pub fn computer_viewers(&self, config: &UiConfig) -> Vec<hal_remote_proto::ViewerOffer> {
        let kinds: std::collections::BTreeSet<&str> = self
            .active_entries(config)
            .filter_map(|e| e.manifest.as_ref())
            .flat_map(|m| m.viewers.iter().map(|v| v.kind.as_str()))
            .collect();
        kinds
            .into_iter()
            .filter_map(|kind| {
                let panel = self.viewer_for(kind, config)?;
                let (plugin, _) = split_qualified(&panel)?;
                let entry = self.active(plugin, config).filter(|e| e.running())?;
                let project = entry.scoped().then(|| entry.project_root()).flatten();
                self.computer_slot_panel(config, &panel, project).ok()?;
                let title = self.panel_for_project(config, &panel, project)?.title.clone();
                Some(hal_remote_proto::ViewerOffer {
                    kind: kind.to_owned(),
                    panel,
                    title,
                    project: project.map(|p| p.display().to_string()),
                })
            })
            .collect()
    }

    /// Whether `panel` ("<plugin-id>/<panel>") may show for a paired
    /// computer in a slot of one of its views, for `project`: a running
    /// plugin's panel the Mac's window offers, not a window, and not opted
    /// out (`surface-info.computers`).
    pub fn computer_slot_panel(
        &self,
        config: &UiConfig,
        panel: &str,
        project: Option<&Path>,
    ) -> Result<(), String> {
        let Some(surface) = self.panel_for_project(config, panel, project) else {
            return Err(format!("No panel “{panel}” here."));
        };
        if surface.window.is_some() {
            return Err(format!("“{panel}” opens as a window, not in a pane."));
        }
        if !on_mac(false, surface) {
            return Err(format!("“{panel}” is for the phone only."));
        }
        if !surface.computers {
            return Err(format!("“{panel}” isn't offered to other computers."));
        }
        // A Settings section stays in this Mac's Settings, wherever it's
        // mounted (a viewer is fine: resource references open through it).
        let settings = split_qualified(panel).is_some_and(|(plugin, name)| {
            (self.active(plugin, config).and_then(|e| e.manifest.as_ref()))
                .is_some_and(|m| m.settings.iter().any(|s| s.panel == name))
        });
        if settings {
            return Err(format!("“{panel}” is part of the remote computer's Settings."));
        }
        Ok(())
    }

    /// Panels that show a kind of reference ("<plugin-id>/<panel>"): they
    /// need one, so they're not worth listing as panels on their own.
    pub fn viewer_panels(&self, config: &UiConfig) -> Vec<String> {
        self.active_entries(config)
            .filter_map(|e| e.manifest.as_ref())
            .flat_map(|m| m.viewers.iter().map(move |v| format!("{}/{}", m.id, v.panel)))
            .collect()
    }

    /// Panels ("<plugin-id>/<panel>") only drawn where another panel mounts
    /// them, so not offered to panes: those declared `.embedded`
    /// (`surface-info.listed` false), code blocks' panels (they draw the
    /// block they're given) and extensions' summaries, which are only drawn
    /// beside their extension.
    pub fn embedded_panels(&self, config: &UiConfig) -> Vec<String> {
        embedded_panels_of(self.active_entries(config))
    }

    /// Panels that are Settings sections ("<plugin-id>/<panel>"): shown
    /// inside Settings, not offered to panes.
    pub fn settings_panels(&self, config: &UiConfig) -> Vec<String> {
        self.settings_sections_with(config).into_iter().map(|s| s.panel).collect()
    }

    /// Every loaded plugin's Settings sections, in load order.
    pub fn settings_sections_with(&self, config: &UiConfig) -> Vec<t::SettingsSection> {
        self.active_entries(config)
            .filter_map(|e| e.manifest.as_ref())
            .flat_map(|m| {
                m.settings.iter().map(move |s| t::SettingsSection {
                    panel: format!("{}/{}", m.id, s.panel),
                    title: s.title.clone(),
                    icon: s.icon.clone(),
                    plugin_name: m.name.clone(),
                    items: s.items.clone(),
                })
            })
            .collect()
    }

    /// What the active plugins add at `point` (see `extend`), by order, then
    /// plugin id.
    pub fn extensions(&self, point: &str, config: &UiConfig) -> Vec<t::ExtensionRef> {
        let mut out: Vec<t::ExtensionRef> = self
            .active_entries(config)
            .filter_map(|e| Some((e.manifest.as_ref()?, &e.extensions)))
            .flat_map(|(m, extensions)| {
                extensions.iter().filter(|x| x.point == point).map(move |x| t::ExtensionRef {
                    plugin: m.id.clone(),
                    plugin_name: m.name.clone(),
                    panel: format!("{}/{}", m.id, x.panel),
                    title: x.title.clone(),
                    icon: x.icon.clone(),
                    summary: if x.summary.is_empty() {
                        String::new()
                    } else {
                        format!("{}/{}", m.id, x.summary)
                    },
                    order: x.order,
                })
            })
            .collect();
        out.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.plugin.cmp(&b.plugin)));
        out
    }

    /// The loaded plugins' manifests, in load order.
    pub fn manifests<'a>(&'a self, config: &'a UiConfig) -> Vec<&'a t::Manifest> {
        self.active_entries(config).filter_map(|e| e.manifest.as_ref()).collect()
    }

    pub fn surfaces(&self) -> Vec<t::SurfaceRef> {
        self.surfaces_with(&UiConfig::default())
    }

    /// Commands bound only in their plugin's views (`scope-commands`), as
    /// "<plugin-id>/<name>", of the running plugins.
    pub fn scoped_commands(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| e.instance.is_some())
            .filter_map(|e| Some((e.id()?, &e.scoped_commands)))
            .flat_map(|(id, names)| names.iter().map(move |n| format!("{id}/{n}")))
            .collect()
    }

    /// The action `plugin` hears about its drag with the `drag` action
    /// `payload`, if it follows it (`watch-drags`).
    pub fn drag_watch(&self, plugin: &str, payload: &str) -> Option<&DragWatch> {
        let entry = self.entries.iter().find(|e| e.instance.is_some() && e.id() == Some(plugin))?;
        let watch = entry.watch_drags.as_ref()?;
        watch.prefixes.iter().any(|p| payload.starts_with(p.as_str())).then_some(watch)
    }

    /// What `plugin` hears about a reference dragged over its target
    /// `target` (a `drop-reference` action), if it shows that itself
    /// (`watch-reference-drops`).
    pub fn reference_watch(&self, plugin: &str, target: &str) -> Option<&ReferenceWatch> {
        let entry = self.entries.iter().find(|e| e.instance.is_some() && e.id() == Some(plugin))?;
        let watch = entry.watch_references.as_ref()?;
        watch.targets.iter().any(|p| action_has_prefix(target, p)).then_some(watch)
    }

    /// The id prefixes of `plugin`'s nodes that glide (`glide-nodes`).
    pub fn glide_nodes(&self, plugin: &str) -> &[String] {
        self.entries
            .iter()
            .find(|e| e.instance.is_some() && e.id() == Some(plugin))
            .map_or(&[], |e| e.glide_nodes.as_slice())
    }

    /// How `plugin`'s drag with the `drag` action `payload` looks as a
    /// small window (`drag-cards`), if it has a card.
    pub fn drag_card(&self, plugin: &str, payload: &str) -> Option<t::DragCard> {
        let entry = self.entries.iter().find(|e| e.instance.is_some() && e.id() == Some(plugin))?;
        entry.drag_cards.iter().find(|c| c.payload == payload).cloned()
    }

    /// The axis of the list a drop target of `plugin` with `action` is an
    /// item of (`list-drops`), if it's one.
    pub fn list_axis(&self, plugin: &str, action: &str) -> Option<t::Axis> {
        let entry = self.entries.iter().find(|e| e.instance.is_some() && e.id() == Some(plugin))?;
        entry
            .list_drops
            .iter()
            .find(|(prefix, _)| action_has_prefix(action, prefix))
            .map(|(_, axis)| *axis)
    }

    /// The action a click on one of `plugin`'s dividers sends
    /// (`divider-clicks`), if it asked for one.
    pub fn divider_click(&self, plugin: &str) -> Option<&str> {
        let entry = self.entries.iter().find(|e| e.instance.is_some() && e.id() == Some(plugin))?;
        Some(entry.divider_clicks.as_str()).filter(|a| !a.is_empty())
    }

    /// The slider a node of `plugin` with click `action` is (`sliders`), if
    /// it's one: its prefix, its number of stops, and the stop the action
    /// names (clamped; 0 if it names none).
    pub fn slider(&self, plugin: &str, action: &str) -> Option<Slider> {
        let entry = self.entries.iter().find(|e| e.instance.is_some() && e.id() == Some(plugin))?;
        slider_in(&entry.sliders, action)
    }

    /// `plugin`'s sliders and list drop targets, as a paired computer draws them.
    pub fn remote_behaviours(
        &self,
        plugin: &str,
        config: &UiConfig,
    ) -> hal_remote_proto::Behaviours {
        use hal_remote_proto::{Behaviours, ListDropOffer, SliderOffer};

        let Some(entry) = self.active(plugin, config) else { return Behaviours::default() };
        Behaviours {
            sliders: entry
                .sliders
                .iter()
                .filter(|(_, stops)| *stops > 1)
                .map(|(prefix, stops)| SliderOffer { prefix: prefix.clone(), stops: *stops })
                .collect(),
            list_drops: entry
                .list_drops
                .iter()
                .map(|(prefix, axis)| ListDropOffer {
                    prefix: prefix.clone(),
                    horizontal: *axis == t::Axis::Horizontal,
                })
                .collect(),
        }
    }

    /// `plugin`'s sliders as a paired computer may move them: the active
    /// entry's, as [`Self::remote_behaviours`] offers them.
    pub fn remote_sliders(&self, plugin: &str, config: &UiConfig) -> &[(String, u32)] {
        self.active(plugin, config).map_or(&[], |entry| entry.sliders.as_slice())
    }

    /// Every active plugin's menus (`set-menus`), in load order, each with
    /// the serial of the instance that set them (not the one running now:
    /// they're cleared when it reloads, but they're its predecessor's until then).
    pub fn menus_with(
        &self,
        config: &UiConfig,
    ) -> Vec<(Option<u64>, Vec<wit::hal::plugin::host::Menu>)> {
        self.active_entries(config)
            .filter(|e| self.in_scope(e) && !e.menus.is_empty())
            .map(|e| (e.menus_from, e.menus.clone()))
            .collect()
    }

    pub fn commands_with(&self, config: &UiConfig) -> Vec<t::CommandRef> {
        let mut out = Vec::new();
        for entry in self.active_entries(config).filter(|e| self.in_scope(e)) {
            let Some(m) = &entry.manifest else { continue };
            for c in &m.commands {
                let id = format!("{}/{}", m.id, c.name);
                let defaults: Vec<String> = c.keys.iter().cloned().collect();
                // The first of what it's bound to now (the user may have changed it).
                let keys = super::keys::effective(&id, &defaults, config).into_iter().next();
                let (title, on) = entry.command_now(c);
                out.push(t::CommandRef {
                    id,
                    title,
                    keys,
                    plugin_name: m.name.clone(),
                    on,
                    keywords: c.keywords.clone(),
                });
            }
        }
        out
    }

    /// The active plugin `plugin`'s commands it offers on the phone
    /// (`command-info.form-factors`), as ⌘K titles them now: (name, title,
    /// on). What a phone's view of one of its panels offers in its menu,
    /// whatever thread the Mac shows.
    /// `plugin`'s commands a remote view of it lists (name, what it says
    /// now, whether it's on, its default keys): for a phone those with a
    /// phone layout, for a `desktop` view (a paired computer's) all of them.
    pub fn plugin_commands(
        &self,
        plugin: &str,
        config: &UiConfig,
        desktop: bool,
    ) -> Vec<RemoteCommand> {
        self.active(plugin, config).map(|e| e.remote_commands(desktop)).unwrap_or_default()
    }

    /// The keys `plugin`'s views take now (`set-view-keys`), as a paired
    /// computer binds them: a keystroke one of its declared keys resolves
    /// to here goes by that key's name with its defaults (so the computer's
    /// own keymap can rebind `<plugin>/<name>`), any other by itself.
    pub fn key_offers(&self, plugin: &str, config: &UiConfig) -> Vec<hal_remote_proto::KeyOffer> {
        let Some(entry) = self.active(plugin, config) else { return Vec::new() };
        let declared = entry.manifest.as_ref().map_or(&[][..], |m| m.keys.as_slice());
        key_offers_of(plugin, declared, &entry.view_keys, config)
    }

    /// The keystroke to hand `plugin` for its key `name` from a paired
    /// computer ([`Self::key_offers`]'s name): one its views take now that
    /// the declared key resolves to here, or `name` itself when the views
    /// take that keystroke. None: they don't take it now.
    pub fn view_keystroke(&self, plugin: &str, name: &str, config: &UiConfig) -> Option<String> {
        let entry = self.active(plugin, config)?;
        let declared = entry.manifest.as_ref().map_or(&[][..], |m| m.keys.as_slice());
        keystroke_of(plugin, declared, &entry.view_keys, name, config)
    }

    /// What the active plugins that serve `cwd` offer to `@`-mention there,
    /// each item's `context` left out.
    pub fn mentionables(&self, cwd: &Path, config: &UiConfig) -> Vec<t::MentionSource> {
        self.active_entries(config)
            .filter(|e| e.serves(cwd))
            .flat_map(|e| &e.mentions)
            .filter(|s| s.folders.is_empty() || s.folders.iter().any(|f| cwd.starts_with(f)))
            .map(|s| t::MentionSource {
                items: s
                    .items
                    .iter()
                    .map(|i| t::Mentionable { context: String::new(), ..i.clone() })
                    .collect(),
                ..s.clone()
            })
            .collect()
    }

    /// The `context` of what the active plugin `plugin` offers as
    /// `@<kind>:<token>`.
    pub fn mention_context(
        &self,
        plugin: &str,
        kind: &str,
        token: &str,
        config: &UiConfig,
    ) -> Option<String> {
        self.active(plugin, config)?
            .mentions
            .iter()
            .filter(|s| s.kind == kind)
            .flat_map(|s| &s.items)
            .find(|i| i.token == token)
            .map(|i| i.context.clone())
    }

    pub fn commands(&self) -> Vec<t::CommandRef> {
        self.commands_with(&UiConfig::default())
    }

    /// One row per plugin. A customized built-in is one plugin: the row
    /// describes the user's copy, or the built-in standing in for it while
    /// the copy doesn't load (`paused`).
    pub fn statuses(&self, cx: &App) -> Vec<t::PluginStatus> {
        let config = cx.global::<UiConfig>();
        let rows = self.rows();
        let mut out = Vec::with_capacity(rows.len());
        for Row { first, builtin, user, paused, running, main, id } in rows {
            let manifest = main.manifest.as_ref().or(running.manifest.as_ref());
            let state = if main.building {
                t::PluginState::Building
            } else if config.disabled.contains(&id) || !running.setup.ready() {
                t::PluginState::Disabled
            } else if running.running() {
                t::PluginState::Loaded
            } else {
                t::PluginState::Failed
            };
            // A crash shows up as a poisoned instance.
            let crash = running
                .instance
                .as_ref()
                .and_then(|i| i.try_borrow().ok().and_then(|i| i.poisoned().map(str::to_owned)));
            out.push(t::PluginStatus {
                requirements: manifest.map(|m| m.requirements.clone()).unwrap_or_default(),
                checking_requirements: running.setup.checking(),
                setup_error: running.setup.error.clone(),
                id,
                name: manifest.map_or_else(|| first.key.clone(), |m| m.name.clone()),
                description: manifest.map(|m| m.description.clone()).unwrap_or_default(),
                version: manifest.map(|m| m.version.clone()).unwrap_or_default(),
                state,
                error: crash.or_else(|| main.error.clone()),
                has_source: main.source_dir.is_some(),
                source_dir: main.source_dir.as_ref().map(|d| d.display().to_string()),
                builtin: builtin.is_some(),
                customized: builtin.is_some() && user.is_some(),
                paused,
                update: self
                    .updates
                    .get(&first.key)
                    .filter(|_| builtin.is_some() && user.is_some())
                    .map(|u| t::PluginUpdate {
                        conflicts: u.conflicts.clone(),
                        build_error: u.build_error.clone(),
                    }),
                build: running.build(),
            });
        }
        out
    }

    /// What the user decides about each plugin [`statuses`](Self::statuses)
    /// lists, in the same order (`host.permissions`).
    pub fn permissions(&self, cx: &App) -> Vec<t::PluginPermissions> {
        self.rows()
            .into_iter()
            .map(|Row { main, running, id, .. }| {
                let manifest = main.manifest.as_ref().or(running.manifest.as_ref());
                t::PluginPermissions {
                    id,
                    capabilities: crate::processes::grants::grantee_of(running, self)
                        .zip(manifest)
                        .map(|(grantee, m)| {
                            crate::processes::grants::capability_states(
                                &grantee,
                                &m.capabilities,
                                cx,
                            )
                        })
                        .unwrap_or_default(),
                    project: running.project_root().map(|root| root.to_string_lossy().into_owned()),
                }
            })
            .collect()
    }

    /// Who grants are for of the plugin [`statuses`](Self::statuses) lists
    /// as `id` (`host.set-capability`). Not [`named`](Self::named): a plugin
    /// refused for taking another's id is listed under that id too, and
    /// changing what it may do mustn't change the other's.
    pub fn listed_grantee(&self, id: &str) -> Result<crate::processes::grants::Grantee, String> {
        let mut found = self.rows().into_iter().filter(|row| row.id == id);
        let row = found.next().ok_or_else(|| format!("There's no plugin {id}."))?;
        if found.next().is_some() {
            return Err(format!(
                "More than one plugin is called {id}: use `hal grant` with its crate name."
            ));
        }
        crate::processes::grants::grantee_of(row.running, self)
            .ok_or_else(|| format!("The app doesn't know where {id} was loaded from."))
    }

    /// Where each plugin with source stands against its running build (the
    /// WIT's `plugin-sources`), with the ids [`statuses`](Self::statuses) uses.
    pub fn sources(&self, config: &UiConfig) -> Vec<t::PluginSource> {
        self.rows()
            .into_iter()
            // A bundled built-in's source never changes: nothing to publish.
            .filter(|row| row.main.source_dir.is_some() && !row.main.bundled())
            .map(|row| t::PluginSource {
                unpublished: row.main.unpublished(),
                live_reload: config.live_reload.contains(&row.id),
                id: row.id,
            })
            .collect()
    }

    /// One [`Row`] per plugin, in load order.
    /// Each plugin's id and name, as [`Self::statuses`] gives them, in the
    /// same order (`hal call` takes the first match), without the rest.
    pub fn names(&self) -> Vec<(String, String)> {
        self.rows()
            .into_iter()
            .map(|Row { first, running, main, id, .. }| {
                let manifest = main.manifest.as_ref().or(running.manifest.as_ref());
                (id, manifest.map_or_else(|| first.key.clone(), |m| m.name.clone()))
            })
            .collect()
    }

    fn rows(&self) -> Vec<Row<'_>> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for first in &self.entries {
            if !seen.insert((first.key.as_str(), first.origin)) {
                continue;
            }
            let (builtin, user) = match first.origin {
                Origin::Builtin => (Some(first), self.copy_of(first)),
                Origin::User => (self.builtin_of(first), Some(first)),
                Origin::Project => (None, None),
            };
            for other in builtin.into_iter().chain(user) {
                seen.insert((other.key.as_str(), other.origin));
            }
            let paused = matches!((builtin, user), (Some(b), Some(u)) if u.instance.is_none() && b.running());
            // What runs (or tried to), and what Customize/errors refer to.
            let running = if paused { builtin } else { user.or(builtin) }.unwrap_or(first);
            let main = user.unwrap_or(running);
            let manifest = main.manifest.as_ref().or(running.manifest.as_ref());
            let id = manifest.map_or_else(|| first.key.clone(), |m| m.id.clone());
            out.push(Row { first, builtin, user, paused, running, main, id });
        }
        out
    }

    /// Theme overrides from every active plugin, in load order: each one's
    /// manifest, then what it set while running.
    pub fn theme(&self, config: &UiConfig) -> Vec<(String, u32)> {
        self.active_entries(config)
            .flat_map(|e| {
                let manifest = e.manifest.iter().flat_map(|m| m.theme.iter());
                manifest.chain(e.runtime_theme.iter()).cloned()
            })
            .collect()
    }
}

/// One plugin as the Plugins panel lists it: a customized built-in is one
/// plugin, whose row describes the user's copy (`main`), or the built-in
/// standing in for it while the copy doesn't load (`paused`).
struct Row<'a> {
    /// The entry the row was found at.
    first: &'a PluginEntry,
    builtin: Option<&'a PluginEntry>,
    user: Option<&'a PluginEntry>,
    paused: bool,
    /// What runs (or tried to).
    running: &'a PluginEntry,
    /// What Customize and errors refer to: the user's copy, if any.
    main: &'a PluginEntry,
    id: String,
}

fn unix_secs(time: std::time::SystemTime) -> Option<u64> {
    time.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// The layouts and panels of `m` the Mac offers: all but phone-only panels.
fn mac_surfaces(m: &t::Manifest) -> impl Iterator<Item = t::SurfaceRef> + '_ {
    [(&m.layouts, true), (&m.panels, false)].into_iter().flat_map(move |(list, is_layout)| {
        list.iter().filter(move |s| on_mac(is_layout, s)).map(move |s| t::SurfaceRef {
            id: format!("{}/{}", m.id, s.name),
            title: s.title.clone(),
            description: s.description.clone(),
            is_layout,
            window: if is_layout { None } else { s.window },
        })
    })
}

/// Whether the Mac's window offers a surface: all but a phone-only panel,
/// one the phone lists (as `phone_panels_of` reads it) with
/// `surface-info.desktop` false. A manifest's `desktop: false` on a layout,
/// a window or a panel the phone doesn't list is ignored: it would leave the
/// surface nowhere.
fn on_mac(is_layout: bool, s: &t::SurfaceInfo) -> bool {
    is_layout
        || s.desktop
        || s.window.is_some()
        || !s.form_factors.contains(&t::FormFactor::Phone)
        // The phone doesn't list it, so it would be nowhere.
        || s.phone_scope == t::PanelScope::Nested
}

/// `panel:<id>` on the Mac: the panel, or why not, given what
/// `find_surface` found for `id`.
fn mac_panel(id: &str, found: Option<(bool, &t::SurfaceInfo)>) -> Result<String, String> {
    match found {
        None => Err(format!("No panel “{id}”.")),
        Some((is_layout, s)) if !on_mac(is_layout, s) => {
            Err(format!("“{id}” is available on phones only."))
        }
        Some(_) => Ok(id.to_owned()),
    }
}

/// The surface `qualified` names in `m`, if it's one of its, and whether
/// it's a layout. `qualified` is "<plugin-id>/<name>", as `surfaces_with`
/// writes the ids.
fn surface_in<'m>(m: &'m t::Manifest, qualified: &str) -> Option<(bool, &'m t::SurfaceInfo)> {
    let name = qualified.strip_prefix(m.id.as_str())?.strip_prefix('/')?;
    [(&m.layouts, true), (&m.panels, false)]
        .into_iter()
        .find_map(|(list, is_layout)| Some((is_layout, list.iter().find(|s| s.name == name)?)))
}

/// The layout to show: the user's pick if it's available, else the first one.
pub fn current_layout(cx: &App) -> Option<String> {
    const TILING: &str = "hal.layouts/tiling";
    let registry = cx.global::<PluginRegistry>();
    let config = cx.global::<UiConfig>();
    let is_layout = |id: &str| registry.find_surface(config, id).is_some_and(|(layout, _)| layout);
    if let Some(picked) = config.layout.as_deref().filter(|l| is_layout(l)) {
        return Some(picked.to_owned());
    }
    if is_layout(TILING) {
        return Some(TILING.to_owned());
    }
    registry.surfaces_with(config).into_iter().find(|s| s.is_layout).map(|s| s.id)
}

/// Does an active plugin provide this panel/layout ("<id>/<name>")?
pub fn has_surface(qualified: &str, cx: &App) -> bool {
    cx.global::<PluginRegistry>().find_surface(cx.global::<UiConfig>(), qualified).is_some()
}

/// How a panel ("<plugin-id>/<panel>") opens if it's a window.
pub fn window_of(qualified: &str, cx: &App) -> Option<t::WindowSize> {
    match cx.global::<PluginRegistry>().find_surface(cx.global::<UiConfig>(), qualified)? {
        (false, s) => s.window,
        (true, _) => None,
    }
}

/// Whether a panel ("<plugin-id>/<panel>") is for the phone only
/// (`surface-info.desktop` false): the Mac neither lists nor shows it.
pub(crate) fn phone_only(qualified: &str, cx: &App) -> bool {
    cx.global::<PluginRegistry>()
        .find_surface(cx.global::<UiConfig>(), qualified)
        .is_some_and(|(is_layout, s)| !on_mac(is_layout, s))
}

/// The window panel a reference names, if it is one: `panel:<id>` of a
/// panel declared with `window`.
fn window_panel(reference: &str, cx: &App) -> Option<String> {
    let panel = reference.strip_prefix("panel:")?;
    window_of(panel, cx).map(|_| panel.to_owned())
}

/// The panel ("<plugin-id>/<panel>") that shows a reference: the panel
/// itself for `panel:`, else the one that declared the kind. Errs with a line
/// to show in its place.
pub fn resolve_reference(reference: &str, cx: &App) -> Result<String, String> {
    let Some((kind, id)) = reference.split_once(':').filter(|(k, _)| !k.is_empty()) else {
        return Err(format!("“{reference}” isn't a reference (kind:id)."));
    };
    if kind == "panel" {
        return mac_panel(
            id,
            cx.global::<PluginRegistry>().find_surface(cx.global::<UiConfig>(), id),
        );
    }
    cx.global::<PluginRegistry>()
        .viewer_for(kind, cx.global::<UiConfig>())
        .filter(|panel| has_surface(panel, cx))
        .ok_or_else(|| format!("No plugin shows “{kind}:” references."))
}

/// Whether `reference` is a phone-only panel the Mac won't open (said in
/// `from`'s log), rather than leave a pane that only says so.
fn refuse_phone_only(reference: &str, from: &str, cx: &App) -> bool {
    let Some(panel) = reference.strip_prefix("panel:").filter(|p| phone_only(p, cx)) else {
        return false;
    };
    plugin_log!(from, "[plugins] not opening {panel}: it's for the phone only");
    true
}

/// Hand an `open` request to the current layout, which decides where it goes.
pub fn open(reference: String, placement: t::Placement, from: &str, cx: &mut App) {
    if refuse_phone_only(&reference, from, cx) {
        return;
    }
    crate::computers::panels::reopened(&reference, cx);
    // Windows open over everything, not in the layout.
    if let Some(panel) = window_panel(&reference, cx) {
        super::root::open_modal(panel, "{}".into(), cx);
        return;
    }
    let request = t::OpenRequest { reference, placement, from: from.to_owned() };
    to_layout(t::UiEvent::OpenRequested(request), cx);
}

/// `open-choosing`: ask the current layout's plugin to show `reference` in
/// a new pane the user places (its `call("open-choosing", [reference])`).
/// One that can't, or has no such method, errs: open it beside instead.
pub fn open_choosing(reference: String, from: &str, cx: &mut App) {
    open_through_layout(reference, OPEN_CHOOSING, t::Placement::Beside, from, cx);
}

/// Show something in a new tab of the pane last used (`host::open-in-tab`).
pub fn open_in_tab(reference: String, from: &str, cx: &mut App) {
    open_through_layout(reference, OPEN_IN_TAB, t::Placement::Beside, from, cx);
}

/// Navigate as from the sidebar, with ordinary automatic routing as fallback.
pub fn open_navigate(reference: String, from: &str, cx: &mut App) {
    open_through_layout(reference, OPEN_NAVIGATE, t::Placement::Auto, from, cx);
}

/// Ask the current layout to show `reference` its own way, through its
/// `call` export (`method`). A layout that can't (an `Err`, as one without
/// the method answers) gets `open(reference, fallback)` instead. A panel
/// that's a window opens over everything.
fn open_through_layout(
    reference: String,
    method: &str,
    fallback: t::Placement,
    from: &str,
    cx: &mut App,
) {
    if refuse_phone_only(&reference, from, cx) {
        return;
    }
    crate::computers::panels::reopened(&reference, cx);
    if let Some(panel) = window_panel(&reference, cx) {
        super::root::open_modal(panel, "{}".into(), cx);
        return;
    }
    let Some((plugin, _)) = layout_surface(cx) else {
        log!("[plugins] no layout to open {reference} in");
        return;
    };
    let caller = host_caller();
    let args = [reference.clone()];
    let answer = call(&plugin, cx, |p, s| p.call_call(s, method, &args, &caller));
    match answer {
        Ok(Ok(_)) => bump_epoch(cx),
        Ok(Err(_)) => open(reference, fallback, from, cx),
        Err(why) => {
            plugin_log!(plugin, "[plugins] {plugin} failed {method} {reference}: {why}");
            open(reference, fallback, from, cx);
        }
    }
}

/// Call the current layout plugin's `call` export as the host: `hal open
/// --workspace` (`open-at`) and `hal views` (`workspaces`) ask the tiling
/// layout things the WIT has no function for. Errs if there's no layout,
/// it crashed, or it answered `Err` (as one without the method does).
pub fn call_layout(method: &str, args: &[String], cx: &mut App) -> Result<String, String> {
    let (plugin, _) = layout_surface(cx).ok_or("There's no layout.")?;
    let caller = host_caller();
    call(&plugin, cx, |p, s| p.call_call(s, method, args, &caller))?
}

/// Show `reference` for thread `thread` (its `hal open`, or a plugin it
/// called): in the workspace showing that thread, beside it, without
/// taking the user there or moving the focus, unless `focus`. A thread
/// works while the user is elsewhere, so what it opens mustn't pull them
/// away (the layout's `open-at --near`). `how`: `--beside`, `--replace` or
/// `--tab`, else the layout picks. Returns where it landed; errs if there's
/// no layout that can (the caller then opens it as usual) or it's a window.
pub fn open_near(
    reference: &str,
    how: Option<&str>,
    thread: &str,
    focus: bool,
    cx: &mut App,
) -> Result<String, String> {
    if window_panel(reference, cx).is_some() {
        return Err(format!("{reference} opens in a window."));
    }
    crate::computers::panels::reopened(reference, cx);
    let mut args = vec![reference.to_owned()];
    args.extend(how.map(str::to_owned));
    args.extend(["--near".to_owned(), format!("thread:{thread}")]);
    if focus {
        args.push("--focus".into());
    }
    let landed = call_layout("open-at", &args, cx)?;
    bump_epoch(cx);
    Ok(landed)
}

thread_local! {
    /// The thread whose `hal call` is running (see [`call_method`]): what
    /// the plugin opens meanwhile goes to that thread's workspace, quietly.
    static CALLING_THREAD: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
    /// The phone whose tap is being handled (see [`dispatch_remote`]):
    /// its effects don't land on the Mac's screen.
    static PHONE_ORIGIN: std::cell::Cell<Option<PhoneOrigin>> =
        const { std::cell::Cell::new(None) };
    /// A view is rendering for the phone (see [`rendering_for_phone`]).
    static PHONE_RENDER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The effects applying now were asked for while rendering a remote
    /// view, not while handling one of its events (see [`timer_origin`]).
    static RENDER_EFFECTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The desktop view of a paired computer being rendered, or whose
    /// event, timer or worker reply is being handled: where "where am I"
    /// is answered from (see [`mount_context`]).
    static MOUNT: std::cell::RefCell<Option<MountContext>> =
        const { std::cell::RefCell::new(None) };
}

/// Where a paired computer's desktop view is shown: the plugin's view id
/// for it, the project and thread on this Mac it's shown for, whether it has
/// keyboard focus on that computer, and any keybindings that computer
/// overrides. While the host renders it, handles one of its events, or a
/// timer or worker reply it led to, `active-thread`, `current-workspace`,
/// `focused-view` and `keys-for` answer from this, not from this Mac's window
/// (which may show something else, or not exist on a headless Mac).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MountContext {
    pub view_id: u64,
    pub project: Option<String>,
    pub thread: Option<String>,
    pub focused: bool,
    pub keybindings: std::sync::Arc<std::collections::BTreeMap<String, Vec<String>>>,
}

/// The desktop view being served now, if any (see [`MountContext`]).
pub fn mount_context() -> Option<MountContext> {
    MOUNT.with_borrow(Clone::clone)
}

/// A remote view's origin as it travels: the connection and view (as
/// [`phone_origin`] has it) and, for a computer's desktop view, its
/// [`MountContext`]. Captured with the effects a render or event leads to,
/// with the timers they set and the worker messages they post, and set
/// again when those run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteOrigin {
    pub origin: PhoneOrigin,
    pub mount: Option<MountContext>,
}

/// Whether stopping plugin `id` (disabling or resetting it) now would end
/// its running processes for a remote view: a paired computer or phone
/// never ends a process here, a shell least of all
/// (`docs/design/desktop-remote-terminals.md`, "Security").
fn ends_processes_remotely(plugin_id: &str, id: &str) -> bool {
    let refused = super::provenance::restricted()
        && crate::processes::has_running(id)
        && super::provenance::refused(plugin_id, "stopping a plugin with processes running");
    if refused {
        log!("[plugins] {plugin_id}: {id} has processes running, kept for a remote view");
    }
    refused
}

/// The remote view whose render or event is being handled now, if any.
pub fn remote_origin() -> Option<RemoteOrigin> {
    PHONE_ORIGIN.get().map(|origin| RemoteOrigin { origin, mount: mount_context() })
}

/// Run `f` on behalf of `origin` (or of nobody remote, `None`): what the
/// plugin asks for meanwhile goes as that view's effects, and "where am I"
/// answers from its mount. A remote origin is also its provenance
/// ([`super::provenance`]); `None` leaves the provenance as it is (a
/// render's timer is delivered as this computer's, but stays remote).
pub fn as_remote<R>(origin: Option<RemoteOrigin>, f: impl FnOnce() -> R) -> R {
    /// Sets both back, even if `f` unwinds.
    struct Reset(Option<PhoneOrigin>, Option<MountContext>);
    impl Drop for Reset {
        fn drop(&mut self) {
            MOUNT.set(self.1.take());
            PHONE_ORIGIN.set(self.0);
        }
    }
    let (phone, mount) = match origin {
        Some(RemoteOrigin { origin, mount }) => (Some(origin), mount),
        None => (None, None),
    };
    let _remote = phone.is_some().then(super::provenance::enter_remote);
    let _reset = Reset(PHONE_ORIGIN.replace(phone), MOUNT.replace(mount));
    f()
}

/// [`dispatch`] of an event of a remote view (`origin`): what the plugin
/// asks for in handling it goes through
/// [`crate::remote::views::phone_effects`] (a copy reaches the phone, a
/// conversation opens there; opening, focusing and screenshots don't
/// happen on the Mac), and it's asked for no capability. A computer's
/// desktop view's "where am I" is its mount meanwhile.
pub fn dispatch_remote(
    origin: RemoteOrigin,
    plugin_id: &str,
    view: &t::ViewInfo,
    event: t::UiEvent,
    cx: &mut App,
) {
    as_remote(Some(origin), || dispatch(plugin_id, Some(view), event, cx));
}

/// Run `f`, which renders a view (or its rows) for the phone: what it reads
/// is what the phone may see ([`for_phone`]), and what it sets off is a
/// remote view's ([`super::provenance`]).
pub fn rendering_for_phone<R>(f: impl FnOnce() -> R) -> R {
    let _remote = super::provenance::enter_remote();
    let _rendering = set_flag(&PHONE_RENDER, true);
    f()
}

/// Sets a flag back as it was when dropped, even on unwinding.
struct FlagReset(&'static std::thread::LocalKey<std::cell::Cell<bool>>, bool);

impl Drop for FlagReset {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

fn set_flag(flag: &'static std::thread::LocalKey<std::cell::Cell<bool>>, value: bool) -> FlagReset {
    FlagReset(flag, flag.replace(value))
}

/// Whose a timer set now is: the remote view whose event is being handled
/// (a click's delayed effect goes to that view), but nobody remote's while
/// one renders, or while what its render asked for applies. A plugin that
/// keeps one timer and re-arms it from `render` (a poll) would otherwise
/// have it owned by whichever view drew last, so this Mac's own tick would
/// run as a phone's or computer's view, and go nowhere once it's gone.
fn timer_origin() -> Option<RemoteOrigin> {
    if PHONE_RENDER.get() || RENDER_EFFECTS.get() { None } else { remote_origin() }
}

/// A timer fires for the same delegation, remote view and provenance that
/// armed it: one a remote view's event set fires as that view's (its
/// effects go there, or nowhere if it's gone), even from its render, which a
/// poll's timer isn't delivered for. `reaper` is the built-in terminal's own
/// reaper (its `reap:` rounds, by plugin and serial): it runs as this
/// computer's, only while that exact instance runs.
fn schedule_plugin_timer(
    ms: u32,
    reaper: Option<(String, u64)>,
    cx: &mut App,
    fire: impl FnOnce(&mut App) + 'static,
) {
    let delegation = super::drive::capture_delegation();
    let remote = timer_origin();
    let provenance = super::provenance::capture();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(u64::from(ms))).await;
        cx.update(|cx| {
            let own = reaper
                .is_some_and(|(id, serial)| crate::remote::closing::reaper_still(&id, serial, cx));
            let (remote, provenance) =
                if own { (None, super::provenance::Captured::LOCAL) } else { (remote, provenance) };
            // Not joined with anything: nothing's set between callbacks.
            let _provenance = provenance.enter();
            as_remote(remote, || super::drive::restore_delegation(delegation, || fire(cx)));
        });
    })
    .detach();
}

/// Whether the plugin called now works for the phone: it renders a view for
/// it, or handles a tap on one. The phone has no project, so project
/// plugins' channel values aren't for it (see `channels`).
pub fn for_phone() -> bool {
    // A computer's desktop view has a project (its mount's), as this Mac's
    // panes do.
    (PHONE_RENDER.get() || PHONE_ORIGIN.get().is_some()) && MOUNT.with_borrow(Option::is_none)
}

/// Where a phone's tap came from: remote connection `conn`, and the phone's
/// handle of the view it was in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhoneOrigin {
    pub conn: u64,
    pub view: u64,
}

/// The phone whose tap is being handled now, if any: set while the plugin
/// handles it, and while the effects, commands and plugin calls it led to
/// run. What would ask the user for something asks nobody then (a phone
/// can't answer the Mac's prompts).
pub fn phone_origin() -> Option<PhoneOrigin> {
    PHONE_ORIGIN.get()
}

/// The host asking a plugin's `call` export, not a `hal call` from a thread.
fn host_caller() -> t::Caller {
    t::Caller { plugin: None, thread: None, cwd: String::new() }
}

/// The `call` methods the host uses to request placement (see the WIT).
const OPEN_CHOOSING: &str = "open-choosing";
const OPEN_IN_TAB: &str = "open-in-tab";
const OPEN_NAVIGATE: &str = "open-navigate";

pub use hal_remote_proto::{link_matches, link_pattern_ok};

/// What a web link opens as when a plugin that's loaded shows such links
/// itself (`manifest.links`), e.g. `hal.github-pr:https://github.com/…`.
pub fn claimed_link(reference: &str, cx: &App) -> Option<String> {
    let web = reference.starts_with("https:") || reference.starts_with("http:");
    if !web {
        return None;
    }
    cx.global::<PluginRegistry>()
        .link_reference(reference, cx.global::<UiConfig>())
        .filter(|r| resolve_reference(r, cx).is_ok())
}

/// Whether a plain click on a web link should open the default browser
/// rather than the app's (the browser plugin's Settings → Browser choice).
/// No browser plugin, or one that doesn't say: the app's.
pub fn web_links_external(cx: &mut App) -> bool {
    instance("hal.browser", cx).is_some()
        && call_method("hal.browser", "link-target", &[], &host_caller(), cx).as_deref()
            == Ok("external")
}

/// Open a document picture with the other pictures in reading order.
pub fn open_image_gallery(paths: &[String], index: usize, cx: &mut App) {
    let args = std::iter::once(index.to_string()).chain(paths.iter().cloned()).collect::<Vec<_>>();
    if call_method("hal.preview", "show-at", &args, &host_caller(), cx).is_err()
        && let Some(path) = paths.get(index)
    {
        open_file_link(path.clone(), None, cx);
    }
}

/// Let Preview handle media links. A disabled or older Preview leaves
/// the normal file viewer available.
pub fn open_file_link(path: String, image_source: Option<(&str, usize)>, cx: &mut App) {
    if let Some((source, offset)) = image_source
        && let Some(source) = source.strip_prefix("transcript-images:")
        && instance("hal.preview", cx).is_some()
    {
        let args = [source.to_owned(), offset.to_string(), path.clone()];
        if call_method("hal.conversation", "preview-linked-image", &args, &host_caller(), cx)
            .as_deref()
            == Ok("shown")
        {
            return;
        }
    }
    let args = [path];
    if call_method("hal.preview", "preview-link", &args, &host_caller(), cx).as_deref()
        != Ok("shown")
    {
        let [path] = args;
        open_in_tab(format!("file:{path}"), "hal", cx);
    }
}

/// A markdown link to a `thread:`, `file:` or web reference was clicked: show it.
/// A thread goes where `open` puts it; a file opens beside the pane last
/// used, unless it's on screen already, so the transcript stays in view.
///
/// A web page (`http:`/`https:`) loads in a pane that shows one already, like
/// a browser's window, else beside.
pub fn open_link(reference: &str, cx: &mut App) {
    if let Some(claimed) = claimed_link(reference, cx) {
        open(claimed, t::Placement::Auto, "hal", cx);
        return;
    }
    let shown = cx
        .try_global::<super::screen::Screen>()
        .is_some_and(|s| s.views.iter().any(|v| v.reference == reference));
    let web = |r: &str| r.starts_with("https:") || r.starts_with("http:");
    if web(reference) && !shown {
        let browsing = cx.try_global::<super::screen::Screen>().and_then(|s| {
            s.views.iter().find(|v| web(&v.reference)).map(|v| v.reference.to_string())
        });
        match browsing {
            Some(old) => show_instead(old, reference.to_owned(), "hal", cx),
            None => open(reference.to_owned(), t::Placement::Beside, "hal", cx),
        }
        return;
    }
    let placement = if reference.starts_with("file:") && !shown {
        t::Placement::Beside
    } else {
        t::Placement::Auto
    };
    open(reference.to_owned(), placement, "hal", cx);
}

/// Ask the layout to show `new` in the pane that shows `old` (its
/// `show-instead`); a layout that can't opens `new` beside.
pub fn show_instead(old: String, new: String, from: &str, cx: &mut App) {
    let Some((plugin, _)) = layout_surface(cx) else { return };
    let caller = t::Caller { plugin: None, thread: None, cwd: String::new() };
    let args = [old, new.clone()];
    match call(&plugin, cx, |p, s| p.call_call(s, "show-instead", &args, &caller)) {
        Ok(Ok(_)) => bump_epoch(cx),
        _ => open(new, t::Placement::Beside, from, cx),
    }
}

/// Show `new` in place of `old` in the layout's pane `slot` (a slot id
/// like `pane-3`, in front or in a hidden tab, on any workspace), never
/// selecting, revealing or opening anything elsewhere: if that pane no
/// longer shows `old`, nothing happens. Whether the layout took it.
pub fn replace_in_pane(slot: &str, old: &str, new: &str, cx: &mut App) -> bool {
    let Some((plugin, _)) = layout_surface(cx) else { return false };
    let caller = t::Caller { plugin: None, thread: None, cwd: String::new() };
    let args = [slot.to_owned(), old.to_owned(), new.to_owned()];
    let done = matches!(
        call(&plugin, cx, |p, s| p.call_call(s, "replace-in-pane", &args, &caller)),
        Ok(Ok(_))
    );
    if done {
        bump_epoch(cx);
    }
    done
}

/// Terminal `new`, which a paired computer opened for the create `old`
/// that the user confirmed in the layout's pane `slot`: placed as
/// [`replace_in_pane`] would, through the layout's `terminal-created`, which
/// only the host may call ([`HOST_ONLY_METHODS`]). The layout may also
/// record it as that workspace's own shell. Whether the layout took it.
pub fn terminal_created(slot: &str, old: &str, new: &str, cx: &mut App) -> bool {
    let Some((plugin, _)) = layout_surface(cx) else { return false };
    let caller = host_caller();
    let args = [slot.to_owned(), old.to_owned(), new.to_owned()];
    let done = matches!(
        call(&plugin, cx, |p, s| p.call_call(s, TERMINAL_CREATED, &args, &caller)),
        Ok(Ok(_))
    );
    if done {
        bump_epoch(cx);
    }
    done
}

/// The create `create` (a terminal launcher with its id) that the user
/// confirmed in the layout's pane `slot`, just placed there, waits for its
/// terminal: the layout's host-only `shell-pending`, which notes it in the
/// workspace holding that pane, so only that workspace may record what
/// opens ([`terminal_created`]). The layout that took it
/// ([`current_layout`]'s `<plugin>/<surface>`).
pub fn shell_pending(slot: &str, create: &str, cx: &mut App) -> Option<String> {
    let layout = current_layout(cx)?;
    let (plugin, _) = split_qualified(&layout)?;
    let caller = host_caller();
    let args = [slot.to_owned(), create.to_owned()];
    let taken =
        matches!(call(plugin, cx, |p, s| p.call_call(s, SHELL_PENDING, &args, &caller)), Ok(Ok(_)));
    taken.then_some(layout)
}

/// Stop showing a reference: close the window if it's the one open, else
/// ask the layout.
pub fn close(reference: String, cx: &mut App) {
    if let Some(panel) = window_panel(&reference, cx) {
        if super::root::modal_panel(cx).as_deref() == Some(panel.as_str()) {
            super::root::close_modal(cx);
        }
        return;
    }
    to_layout(t::UiEvent::CloseRequested(reference), cx);
}

/// Deliver a request to the current layout, with its view. Returns false if
/// there's no layout to take it.
fn to_layout(event: t::UiEvent, cx: &mut App) -> bool {
    let Some((plugin, surface)) = layout_surface(cx) else {
        log!("[plugins] no layout to take {event:?}");
        return false;
    };
    let drawn = cx.try_global::<super::screen::Screen>().and_then(|s| {
        s.views
            .iter()
            .find(|v| {
                v.slot == "layout"
                    && v.parent.is_none()
                    && v.plugin == plugin
                    && v.surface == surface
            })
            .map(|v| v.id)
    });
    let info = t::ViewInfo {
        id: drawn.unwrap_or(0),
        surface,
        props: "{}".into(),
        reference: String::new(),
        width: 0.,
        height: 0.,
        form_factor: t::FormFactor::Desktop,
        project: None,
        thread: None,
    };
    dispatch(&plugin, Some(&info), event, cx);
    true
}

/// The layout chosen now as (plugin id, surface name). It may not have been
/// drawn yet (just switched).
fn layout_surface(cx: &App) -> Option<(String, String)> {
    let layout = current_layout(cx)?;
    let (plugin, surface) = split_qualified(&layout)?;
    Some((plugin.to_owned(), surface.to_owned()))
}

/// (plugin id, surface name) from "<id>/<name>".
pub fn split_qualified(qualified: &str) -> Option<(&str, &str)> {
    qualified.rsplit_once('/')
}

pub fn instance(plugin_id: &str, cx: &App) -> Option<Rc<RefCell<Instance>>> {
    let registry = cx.try_global::<PluginRegistry>()?;
    registry.active(plugin_id, cx.global::<UiConfig>())?.instance.clone()
}

/// Whether the plugin serving `id` now is the trusted built-in.
pub fn serves_trusted_builtin(id: &str, cx: &App) -> bool {
    let (Some(registry), Some(config)) =
        (cx.try_global::<PluginRegistry>(), cx.try_global::<UiConfig>())
    else {
        return false;
    };
    // The entry serving it (its instance and serial are set together).
    registry
        .serving(id)
        .filter(|entry| !config.disabled.contains(id) && entry.setup.ready())
        .is_some_and(|entry| {
            crate::processes::grants::trusted_builtin(id, entry.origin, &entry.key, cx)
        })
}

/// The serial (`HostState::serial`) of the instance [`call`] reaches for
/// `plugin_id` now: another one after a reload or a swap.
pub fn serving_serial(plugin_id: &str, cx: &App) -> Option<u64> {
    cx.try_global::<PluginRegistry>()?.active(plugin_id, cx.try_global::<UiConfig>()?)?.serial
}

/// The generation of the instance serving `plugin_id` (changes on reload).
pub fn generation(plugin_id: &str, cx: &App) -> u64 {
    cx.try_global::<PluginRegistry>()
        .and_then(|r| r.active(plugin_id, cx.global::<UiConfig>()))
        .map_or(0, |e| e.generation)
}

/// Write every plugin's storage that isn't on disk yet (at quit).
pub fn save_all_kv(cx: &App) {
    if let Some(registry) = cx.try_global::<PluginRegistry>() {
        for instance in registry.entries.iter().filter_map(|e| e.instance.as_ref()) {
            if let Ok(mut instance) = instance.try_borrow_mut() {
                instance.state().save_kv(true);
            }
        }
    }
    super::kv_writer::flush_all();
}

/// Call into a plugin. Effects it requests are applied right after.
#[track_caller]
pub fn call<R>(
    plugin_id: &str,
    cx: &mut App,
    f: impl FnOnce(&wit::Plugin, &mut wasmtime::Store<HostState>) -> wasmtime::Result<R>,
) -> Result<R, String> {
    super::layout_close::before_invoking(plugin_id, cx);
    let result = invoke(plugin_id, None, cx, f).map(|(result, _)| result);
    super::layout_close::layout_invoked(plugin_id, cx);
    result
}

/// [`call`] for a render (`render`, `render-item`): it doesn't count as an
/// invocation (`layout_close::layout_invoked`), which would ask the layout
/// again on every frame, but a check still owed runs before it.
#[track_caller]
pub fn call_to_render<R>(
    plugin_id: &str,
    cx: &mut App,
    f: impl FnOnce(&wit::Plugin, &mut wasmtime::Store<HostState>) -> wasmtime::Result<R>,
) -> Result<R, String> {
    // A render can still change what the layout has (it drops a removed
    // thread's tabs, history and all): a check owed for the state before
    // it runs first.
    super::layout_close::before_invoking(plugin_id, cx);
    invoke(plugin_id, None, cx, f).map(|(result, _)| result)
}

/// One call into `plugin_id`, under `auth` if it's given and was issued
/// for this instance, with its effects applied after: what it returned,
/// and what an authorized call captured.
#[track_caller]
fn invoke<R>(
    plugin_id: &str,
    auth: Option<super::layout_close::Authorization>,
    cx: &mut App,
    f: impl FnOnce(&wit::Plugin, &mut wasmtime::Store<HostState>) -> wasmtime::Result<R>,
) -> Result<(R, Option<super::layout_close::Captured>), String> {
    let Some(instance) = instance(plugin_id, cx) else {
        return Err(format!("The plugin “{plugin_id}” isn't loaded."));
    };
    let Ok(mut guard) = instance.try_borrow_mut() else {
        return Err(format!("The plugin “{plugin_id}” is busy."));
    };
    // Only the instance it was issued for.
    let serial = guard.state().serial;
    guard.state().close_auth = auth.filter(|auth| auth.serial == serial);
    let was_poisoned = guard.poisoned().is_some();
    let started = std::time::Instant::now();
    let result = guard.call(cx, f);
    super::storm::slow(plugin_id, started.elapsed(), std::panic::Location::caller());
    // Its storage was handed to the writer as the call ended
    // (`Instance::call_with_budget`).
    let state = guard.state();
    let auth = state.close_auth.take();
    let marker = std::mem::take(&mut state.close_marker);
    let effects = std::mem::take(&mut state.effects);
    drop(guard);
    after_call(plugin_id, result.is_err() && !was_poisoned, effects, cx);
    let result = result?;
    let captured = auth.map(|auth| super::layout_close::Captured { auth, marker });
    Ok((result, captured))
}

/// After a call into `plugin_id`, which `crashed` just now or not: what it
/// asked for goes ahead.
pub(super) fn after_call(plugin_id: &str, crashed: bool, effects: Vec<Effect>, cx: &mut App) {
    if crashed {
        // Show it everywhere this plugin renders. What it published goes
        // now, before the effects of the call it crashed in, which find
        // its instance no longer counts.
        super::channels::revoke(plugin_id, cx);
        super::provenance::defer(cx, bump_epoch);
    }
    if !effects.is_empty() {
        defer_effects(plugin_id, effects, cx);
    }
}

/// Apply `plugin_id`'s effects right after the call that asked for them,
/// still on behalf of whichever plugin that call was (see `drive`): a
/// built-in that handles another plugin's command by running one of its
/// own mustn't pass it on with its own rights.
fn defer_effects(plugin_id: &str, effects: Vec<Effect>, cx: &mut App) {
    let id = plugin_id.to_owned();
    let thread = CALLING_THREAD.with_borrow(Clone::clone);
    let delegation = super::drive::capture_delegation();
    let remote = remote_origin();
    let rendering = PHONE_RENDER.get();
    let provenance = super::provenance::capture();
    cx.defer(move |cx| {
        let _provenance = provenance.enter();
        let effects = match &remote {
            Some(remote) => crate::remote::views::phone_effects(&id, remote, effects, cx),
            None => effects,
        };
        // Still the phone's (or computer's view's) while they apply: a
        // command or a call to a plugin they run is filtered too, and a
        // timer an event of theirs set fires as theirs ([`timer_origin`]).
        let _rendering = set_flag(&RENDER_EFFECTS, rendering);
        as_remote(remote, || {
            super::drive::restore_delegation(delegation, || {
                apply_effects_for(&id, effects, thread.as_deref(), cx);
            });
        });
    });
}

/// Who a request from `plugin` aimed at `target` (a command of its, a
/// call to it) is carried out for ([`super::drive::for_plugin`]): `plugin`,
/// unless it's one of the app's own acting for the user, or aims at itself
/// (it has its own rights either way).
fn principal(plugin: &str, target: &str, cx: &App) -> Option<String> {
    if plugin == target {
        return None;
    }
    // By where the plugin serving the id came from, loaded or not (a
    // built-in mid hot-swap has no instance for a moment).
    let entry = cx.try_global::<PluginRegistry>().and_then(|registry| {
        registry.installed(plugin).or_else(|| {
            let mut entries = registry.entries.iter().filter(|e| e.id() == Some(plugin));
            let first = entries.next()?;
            Some(
                std::iter::once(first)
                    .chain(entries)
                    .find(|e| e.origin == Origin::User)
                    .unwrap_or(first),
            )
        })
    });
    principal_of(plugin, entry, cx)
}

/// [`principal`] for plugin `plugin`, `entry` (`None`: the registry has no
/// such plugin, so it can't be told to be the app's own).
fn principal_of(plugin: &str, entry: Option<&PluginEntry>, cx: &App) -> Option<String> {
    let trusted = entry.is_some_and(|entry| {
        crate::processes::grants::trusted_builtin(plugin, entry.origin, &entry.key, cx)
    });
    (!trusted).then(|| plugin.to_owned())
}

/// The loaded plugin `name` refers to: its id, else the one id whose last
/// dot-separated part it is (`tasks` for `halicarnassus.tasks`).
pub fn resolve_id(name: &str, cx: &App) -> Result<String, String> {
    let registry = cx.global::<PluginRegistry>();
    let ids: Vec<&str> = registry.entries.iter().filter_map(PluginEntry::id).collect();
    if ids.contains(&name) {
        return Ok(name.to_owned());
    }
    let matches: Vec<&str> =
        ids.iter().copied().filter(|id| id.rsplit('.').next() == Some(name)).collect();
    match matches.as_slice() {
        [one] => Ok((*one).to_owned()),
        [] => Err(format!("There's no plugin “{name}”. `hal status` lists them.")),
        many => Err(format!("“{name}” could be any of {}; use the full id.", many.join(", "))),
    }
}

/// `call-plugin`: plugin `from` calls `target`'s `call` export, as `hal call`
/// would, with no thread and the active thread's folder as the caller. The
/// answer goes nowhere; a failure is logged under `from`.
fn call_from_plugin(from: &str, target: &str, method: &str, args: &[String], cx: &mut App) {
    #[cfg(test)]
    super::drive::probe::saw("call-plugin");
    let cwd = {
        let state = crate::app_state::get(cx).read(cx);
        state
            .active_id(cx)
            .and_then(|id| state.thread(&id, cx))
            .map(|t| t.read(cx).cwd.display().to_string())
            .unwrap_or_default()
    };
    let caller = t::Caller { plugin: Some(from.to_owned()), thread: None, cwd };
    if let Err(err) = call_method(target, method, args, &caller, cx) {
        plugin_log!(from, "[plugin {from}] call-plugin {target} {method}: {err}");
    }
}

/// The layout's method placing a terminal a paired computer opened for a
/// confirmed create ([`terminal_created`]).
const TERMINAL_CREATED: &str = "terminal-created";

/// The layout's method noting a create the user just confirmed in one of
/// its panes, so only that workspace may record what opens
/// ([`shell_pending`]).
const SHELL_PENDING: &str = "shell-pending";

/// Methods only the host calls, never `hal call` or another plugin: opening
/// a terminal for a paired computer, whose device id the host takes from its
/// authenticated connection, and noting and placing one this device's user
/// confirmed on a paired computer, which the layout may keep as a
/// workspace's shell. And closing terminals across computers (remote
/// terminals stage 2): the terminal plugin's records of which computer
/// showed a terminal and may close it, its close decisions and this
/// computer's own trusted closes, and the layout's record drop and its
/// read-only membership query. And asking the user whether to hand a
/// thread over ([`super::host_api::ask_handover`]), which only the host may
/// start.
const HOST_ONLY_METHODS: [&str; 12] = [
    "computer-create",
    TERMINAL_CREATED,
    SHELL_PENDING,
    "computer-pin",
    "computer-hold",
    "computer-close",
    "computer-devices",
    "local-closed",
    "resume-kills",
    "terminal-closed",
    "has-terminals",
    super::host_api::ASK_HANDOVER,
];

/// Provider lifecycle and control calls are delivered directly by the host.
/// Detection, enablement and allowance calls also serve public callers.
const HOST_ONLY_PROVIDER_METHODS: [&str; 10] = [
    "agent.start",
    "agent.command",
    "agent.stop",
    "agent.session-ids",
    "agent.utility",
    "provider.probe-project",
    // Retired (the host never sends it now), but still reserved: an older
    // copy of the Claude plugin answers it by moving main to the legacy
    // folder setting, which no other caller may trigger.
    "provider.config-changed",
    "provider.accounts-ack",
    // Account changes: the host makes them for the user's own click or
    // key in Settings (docs/design/provider-accounts.md §8), and says how
    // they went.
    "provider.accounts-change",
    "provider.accounts-done",
];

/// Whether `plugin_id`'s active entry is the one that ships with the app
/// ([`Origin::Builtin`] exactly: not a user's copy of it).
pub fn is_active_builtin(plugin_id: &str, cx: &App) -> bool {
    cx.try_global::<PluginRegistry>()
        .and_then(|r| r.active(plugin_id, cx.global::<UiConfig>()))
        .is_some_and(|e| e.origin == Origin::Builtin)
}

/// The host calling `plugin`'s `call` export itself (no thread, no plugin,
/// no folder), for a method [`call_method`] refuses to anyone else. It's the
/// host's own pipeline, which checked what a paired device asked for: what
/// the call sets off in a built-in is this computer's
/// ([`super::provenance`]). A user's copy isn't raised to Local: it keeps
/// whatever was set (the user trusts what they installed, but the host
/// vouches only for its own).
pub fn call_as_host(
    plugin: &str,
    method: &str,
    args: &[String],
    cx: &mut App,
) -> Result<String, String> {
    let _provenance = host_call_provenance(plugin, cx);
    let caller = host_caller();
    let result = call(plugin, cx, |p, s| p.call_call(s, method, args, &caller))?;
    interests::bump(Change::plugin(plugin.to_owned()), cx);
    result
}

/// [`call_as_host`] for a call whose result nothing draws (a record kept
/// for later): the plugin's interests aren't bumped, so nothing renders
/// again for it. Its effects are applied as any call's.
pub fn call_as_host_quiet(
    plugin: &str,
    method: &str,
    args: &[String],
    cx: &mut App,
) -> Result<String, String> {
    let _provenance = host_call_provenance(plugin, cx);
    let caller = host_caller();
    call(plugin, cx, |p, s| p.call_call(s, method, args, &caller))?
}

/// Local for a host call to a built-in ([`call_as_host`]); nothing changed
/// for any other plugin.
fn host_call_provenance(plugin: &str, cx: &App) -> Option<super::provenance::Scope> {
    is_active_builtin(plugin, cx).then(super::provenance::enter_local)
}

/// `hal call <plugin> <method> [args…]`: the plugin's `call` export.
pub fn call_method(
    name: &str,
    method: &str,
    args: &[String],
    caller: &t::Caller,
    cx: &mut App,
) -> Result<String, String> {
    // The host's own, for a paired computer's request (`call_as_host`).
    if HOST_ONLY_METHODS.contains(&method) {
        return Err(format!("{method} is the host's own method."));
    }
    if HOST_ONLY_PROVIDER_METHODS.contains(&method) {
        return Err(format!("{method} is an internal agent provider method."));
    }
    let id = resolve_id(name, cx)?;
    if let Some(entry) =
        cx.global::<PluginRegistry>().entries.iter().find(|e| e.id() == Some(id.as_str()))
        && !entry.serves(Path::new(&caller.cwd))
    {
        return Err(format!(
            "{id} only works in its own project ({}).",
            entry.project_root().map_or_else(String::new, |p| p.display().to_string())
        ));
    }
    let outer = CALLING_THREAD.replace(caller.thread.clone());
    let result = call(&id, cx, |p, s| p.call_call(s, method, args, caller));
    CALLING_THREAD.set(outer);
    let result = result?;
    interests::bump(Change::plugin(id), cx);
    result
}

/// Deliver a UI event, then re-render.
pub fn dispatch(plugin_id: &str, view: Option<&t::ViewInfo>, event: t::UiEvent, cx: &mut App) {
    // A click, a key or a command: the user's own, unless `drive` says not.
    let input = matches!(
        event,
        t::UiEvent::Action(_)
            | t::UiEvent::InputSubmit(_)
            | t::UiEvent::InputKey(_)
            | t::UiEvent::Command(_)
    );
    dispatch_as(plugin_id, view, &event, input, cx);
}

/// Deliver an event the host raised itself (a web page's change, as an
/// `action`), then re-render. Whatever its shape, it isn't the user's input
/// ([`super::drive::user_event_for`]).
pub fn dispatch_from_host(plugin_id: &str, event: &t::UiEvent, cx: &mut App) {
    dispatch_as(plugin_id, None, event, false, cx);
}

fn dispatch_as(
    plugin_id: &str,
    view: Option<&t::ViewInfo>,
    event: &t::UiEvent,
    input: bool,
    cx: &mut App,
) {
    #[cfg(test)]
    {
        super::drive::probe::saw("dispatch");
        tests::DISPATCHED.with_borrow_mut(|seen| seen.push(remote_origin()));
        tests::DISPATCHED_PROVENANCE
            .with_borrow_mut(|seen| seen.push(super::provenance::current()));
        tests::DISPATCHED_EVENTS
            .with_borrow_mut(|seen| seen.push((plugin_id.to_owned(), event.clone())));
        if let Some(mut handle) = tests::HANDLER.with_borrow_mut(Option::take) {
            let effects = handle(plugin_id, event, cx);
            tests::HANDLER.with_borrow_mut(|h| *h = Some(handle));
            after_call(plugin_id, false, effects, cx);
            return;
        }
    }
    if trace_epoch() {
        eprintln!("[epoch] event for {plugin_id}: {event:?}");
    }
    let deliver = || {
        #[cfg(test)]
        tests::DELIVERED_AS.with_borrow_mut(|seen| seen.push(super::drive::user_event_for()));
        call(plugin_id, cx, |p, s| p.call_handle(s, view, event))
    };
    // The user's input carries what it was and the view it came in.
    let handled = if input {
        super::drive::delivering_in(plugin_id, view.map(|v| v.id), event, deliver)
    } else {
        super::drive::delivering(None, deliver)
    };
    if let Err(err) = handled {
        plugin_log!(plugin_id, "[plugins] {plugin_id} failed handling an event: {err}");
    }
    // What it changed elsewhere comes with its effects.
    interests::bump(Change::plugin(plugin_id), cx);
}

/// [`dispatch`] the user's own input to the trusted layout under `auth`
/// (`layout_close`): the one invocation it covers may report a close, read
/// from what it published before any of its effects are applied.
pub(super) fn dispatch_authorized(
    plugin_id: &str,
    view: Option<&t::ViewInfo>,
    event: &t::UiEvent,
    auth: super::layout_close::Authorization,
    cx: &mut App,
) {
    #[cfg(test)]
    {
        tests::DISPATCHED_EVENTS
            .with_borrow_mut(|seen| seen.push((plugin_id.to_owned(), event.clone())));
        tests::AUTHORIZED.with(|n| n.set(n.get() + 1));
    }
    // Only the view it was issued for.
    let auth = view.is_none_or(|v| v.id == auth.view).then_some(auth);
    super::layout_close::before_invoking(plugin_id, cx);
    match invoke(plugin_id, auth, cx, |p, s| p.call_handle(s, view, event)) {
        Ok(((), Some(captured))) => super::layout_close::accept(captured, cx),
        Ok(((), None)) => {}
        Err(err) => plugin_log!(plugin_id, "[plugins] {plugin_id} failed handling an event: {err}"),
    }
    interests::bump(Change::plugin(plugin_id), cx);
    super::layout_close::layout_invoked(plugin_id, cx);
}

/// `has-terminals` on the selected layout, through the host's own quiet
/// path (`docs/design/desktop-remote-terminals.md`, "Membership"): only
/// the trusted built-in `hal.layouts`, called as the host, with whatever
/// it asks for discarded unapplied, and no interests bumped. Each (server,
/// process) gets its answer; anything amiss (no trusted layout, a busy or
/// crashed instance, an effect, a malformed answer) makes them all
/// `Unsure`. A headless run, which never has a layout, answers `No`.
pub fn query_layout(
    asked: &[(String, String)],
    cx: &mut App,
) -> Vec<super::layout_close::Membership> {
    /// `HAL_TRACE_MEMBERSHIP=1` logs each query's time, read once.
    static TRACE: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("HAL_TRACE_MEMBERSHIP").is_some());
    use super::layout_close::Membership;
    let unsure = vec![Membership::Unsure; asked.len()];
    if asked.is_empty() {
        return Vec::new();
    }
    #[cfg(test)]
    tests::LAYOUT_QUERIES.with(|n| n.set(n.get() + 1));
    if crate::headless() {
        return vec![Membership::No; asked.len()];
    }
    if asked.len() > super::layout_close::MAX_ASKED || cx.windows().is_empty() {
        return unsure;
    }
    let Some(serial) = super::layout_close::trusted_layout(cx) else { return unsure };
    let Some(instance) = instance(super::layout_close::LAYOUTS, cx) else { return unsure };
    let Ok(mut guard) = instance.try_borrow_mut() else { return unsure };
    if guard.state().serial != serial {
        return unsure;
    }
    let args: Vec<String> =
        asked.iter().flat_map(|(server, process)| [server.clone(), process.clone()]).collect();
    let caller = host_caller();
    let was_poisoned = guard.poisoned().is_some();
    let started = std::time::Instant::now();
    let result = guard.call(cx, |p, s| p.call_call(s, "has-terminals", &args, &caller));
    let took = started.elapsed();
    super::storm::slow(super::layout_close::LAYOUTS, took, std::panic::Location::caller());
    let effects = std::mem::take(&mut guard.state().effects);
    drop(guard);
    if *TRACE {
        log!("[layout-close] has-terminals for {} took {} µs", asked.len(), took.as_micros());
    }
    let answer = match result {
        Err(_) => {
            if !was_poisoned {
                // The usual crash handling, once; nothing it asked for.
                after_call(super::layout_close::LAYOUTS, true, Vec::new(), cx);
            }
            return unsure;
        }
        Ok(Err(err)) => {
            log!("[layout-close] has-terminals refused: {err}");
            return unsure;
        }
        Ok(Ok(answer)) => answer,
    };
    if !effects.is_empty() {
        log!("[layout-close] has-terminals asked for {} effects: none applied", effects.len());
        return unsure;
    }
    super::layout_close::parse_answer(&answer, asked.len()).unwrap_or(unsure)
}

/// Tell the plugins that care (see `interests`) about a host event.
pub fn broadcast(event: t::HostEvent, cx: &mut App) {
    // The host's own event, unless a queue restored where it came from (a
    // channel's flush, a held event): nothing remote enqueues the others.
    let _provenance = super::provenance::enter_local_unless_set();
    #[cfg(test)]
    tests::BROADCAST.with_borrow_mut(|seen| {
        seen.push((super::storm::name(&event), super::provenance::current()));
    });
    // A loop of events waits for the run loop to turn (see `storm`).
    if super::storm::hold(&event, cx) {
        return;
    }
    if trace_epoch() {
        eprintln!("[epoch] host event: {event:?}");
    }
    let change = interests::event_change(&event);
    let ids: Vec<String> = {
        let registry = cx.global::<PluginRegistry>();
        let config = cx.global::<UiConfig>();
        registry
            .active_entries(config)
            .filter_map(PluginEntry::id)
            .filter(|id| interests::hears(id, &change, cx))
            .map(str::to_owned)
            .collect()
    };
    let _called_for = super::storm::CalledFor::new(super::storm::name(&event));
    #[cfg(test)]
    if let Some(mut handle) = tests::HOST_HANDLER.with_borrow_mut(Option::take) {
        handle(&event, cx);
        tests::HOST_HANDLER.with_borrow_mut(|h| *h = Some(handle));
    }
    for id in ids {
        let _ = call(&id, cx, |p, s| p.call_on_host_event(s, &event));
    }
    // Those that heard it are among those it concerns.
    interests::bump(change, cx);
}

/// Tell `plugin` alone about a host event that's only its business (its
/// processes, the paths it watches). Doesn't move the render epoch: bump
/// once after a batch, with [`Change::plugin`] for each that heard one.
pub fn deliver(plugin: &str, event: &t::HostEvent, cx: &mut App) -> Result<(), String> {
    call(plugin, cx, |p, s| p.call_on_host_event(s, event))
}

/// Run "<plugin-id>/<command>".
/// Route a keystroke to the plugin whose view has the keyboard itself (not
/// an input in it), if it asked for it with `set-view-keys`.
pub fn intercept_view_key(key: &str, window: &gpui::Window, cx: &mut App) -> bool {
    let Some((plugin, info)) = super::screen::focused_itself(window, cx) else {
        return false;
    };
    // Another computer's view: its keys and commands, by this Mac's keymap,
    // go to that computer, here as a local view's do (before any binding).
    if crate::computers::ids::is_remote(&plugin) {
        return crate::computers::panels::intercept_key(&plugin, key, cx);
    }
    let wants = cx
        .global::<PluginRegistry>()
        .entries
        .iter()
        .any(|e| e.id() == Some(plugin.as_str()) && e.view_keys.iter().any(|k| k == key));
    if !wants {
        return false;
    }
    let state = t::InputState { id: String::new(), text: String::new(), cursor: 0 };
    let event = t::UiEvent::InputKey((state, key.to_owned()));
    // Not from inside the keystroke: the plugin's effects may need the
    // window. This window's own key.
    let _provenance = super::provenance::enter_local_unless_set();
    super::provenance::defer(cx, move |cx| dispatch(&plugin, Some(&info), event, cx));
    true
}

pub fn run_command(id: &str, cx: &mut App) {
    #[cfg(test)]
    super::drive::probe::saw("run-command");
    // The palette's, a keybinding's or a menu's, unless a plugin's effect
    // passed it on (its own provenance is set then).
    let _provenance = super::provenance::enter_local_unless_set();
    if let Some((plugin, name)) = split_qualified(id) {
        dispatch(plugin, None, t::UiEvent::Command(name.to_owned()), cx);
    }
}

/// Key bindings want `&'static str`; plugin keys are few, so keep each once.
pub fn intern(keys: &str) -> &'static str {
    thread_local! {
        static INTERNED: RefCell<std::collections::HashSet<&'static str>> = RefCell::default();
    }
    INTERNED.with(|set| {
        let mut set = set.borrow_mut();
        if let Some(existing) = set.get(keys) {
            return *existing;
        }
        let leaked: &'static str = Box::leak(keys.to_owned().into_boxed_str());
        set.insert(leaked);
        leaked
    })
}

/// Base keybindings plus every active plugin command's.
pub fn rebind_keys(cx: &mut App) {
    cx.clear_key_bindings();
    super::bind_base_keys(cx);
    let commands = cx.global::<PluginRegistry>().commands_with(cx.global::<UiConfig>());
    let scoped = cx.global::<PluginRegistry>().scoped_commands();
    let mut bindings = Vec::new();
    let mut explicit = std::collections::HashSet::new();
    let mut companions = Vec::new();
    for binding in super::keys::all(cx) {
        // The app's own are bound by `bind_base_keys`, plugins' own keys by
        // the plugins (they intercept them).
        if binding.single || !commands.iter().any(|c| c.id == binding.id) {
            continue;
        }
        for keys in &binding.keys {
            let keys = intern(keys);
            // Global commands in the root's context; scoped ones in their
            // plugin's views', which is deeper, so they win there.
            let context = match split_qualified(&binding.id) {
                Some((plugin, _)) if scoped.contains(&binding.id) => intern(&format!(
                    "PluginView && plugin == {}",
                    super::keys::plugin_context(plugin)
                )),
                _ => super::keys::ROOT_CONTEXT,
            };
            if keys.split_whitespace().all(|k| Keystroke::parse(k).is_ok()) {
                explicit.insert((context, keys));
                bindings.push(KeyBinding::new(
                    keys,
                    RunPluginCommand { id: binding.id.clone() },
                    Some(context),
                ));
                // The menu bar's item shows it; the keystroke never runs it.
                if context == super::keys::ROOT_CONTEXT {
                    bindings.push(KeyBinding::new(
                        keys,
                        super::RunMenuCommand { id: binding.id.clone(), from: None },
                        Some(super::MENU_ONLY),
                    ));
                }
                if let Some(shifted) = super::keys::shifted_chord(keys) {
                    companions.push((context, intern(&shifted), binding.id.clone()));
                }
            } else {
                log!("[plugins] ignoring invalid keybinding {keys:?} for {}", binding.id);
            }
        }
    }
    // Companion bindings come after explicit ones so menus keep showing the
    // human-readable binding first, and skip anything explicitly bound.
    for (context, shifted, id) in companions {
        if !explicit.contains(&(context, shifted))
            && shifted.split_whitespace().all(|k| Keystroke::parse(k).is_ok())
        {
            bindings.push(KeyBinding::new(shifted, RunPluginCommand { id }, Some(context)));
        }
    }
    cx.bind_keys(bindings);
    // The bar shows the keys too.
    super::menus::refresh_soon(cx);
}

/// Keep the panels `plugin_id` mounts in other plugins' views, replacing
/// what it added before. Ones naming a panel it doesn't declare are dropped.
fn extend(plugin_id: &str, extensions: Vec<t::Extension>, cx: &mut App) {
    cx.update_global::<PluginRegistry, _>(|registry, _| {
        let hidden: Vec<bool> = registry
            .entries
            .iter()
            .map(|e| registry.hidden_by_copy(&e.key, e.origin))
            .collect();
        for (entry, is_hidden) in registry.entries.iter_mut().zip(hidden) {
            if entry.id() != Some(plugin_id) {
                continue;
            }
            let declared = |name: &str| {
                entry.manifest.as_ref().is_some_and(|m| m.panels.iter().any(|p| p.name == name))
            };
            let mut kept = extensions.clone();
            kept.retain(|x| {
                let ok = !x.point.is_empty()
                    && declared(&x.panel)
                    && (x.summary.is_empty() || declared(&x.summary));
                if !ok && !is_hidden && entry.instance.is_some() {
                    plugin_log!(plugin_id, "[plugin {plugin_id}] extend: ignoring {:?} at {:?}: not a panel it declares", x.panel, x.point);
                }
                ok
            });
            entry.extensions = kept;
        }
    });
}

/// Keep what `plugin_id` offers to `@`-mention of `source.kind`, replacing
/// what it offered of that kind before (none: withdraw them).
fn set_mentionables(plugin_id: &str, mut source: t::MentionSource, cx: &mut App) {
    if let Err(err) = check_mention_kind(&source.kind) {
        plugin_log!(plugin_id, "[plugin {plugin_id}] set-mentionables: {err}");
        return;
    }
    if source.open_method.contains(|c: char| c == ':' || c.is_whitespace()) {
        plugin_log!(
            plugin_id,
            "[plugin {plugin_id}] set-mentionables: the open method {:?} has a colon or a space",
            source.open_method
        );
        return;
    }
    plugin_id.clone_into(&mut source.plugin);
    source.items.retain(|i| mention_token_ok(&i.token));
    let changed = cx.update_global::<PluginRegistry, _>(|registry, _| {
        let mut changed = false;
        for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
            let before = entry
                .mentions
                .iter()
                .position(|s| s.kind == source.kind)
                .map(|ix| entry.mentions.remove(ix));
            changed |= match &before {
                Some(before) => !looks_alike(before, &source),
                None => !source.items.is_empty(),
            };
            if !source.items.is_empty() {
                entry.mentions.push(source.clone());
            }
        }
        changed
    });
    // Chips for these mentions in sent messages show them as they are now.
    if changed {
        super::provenance::defer_local(cx, |cx| broadcast(t::HostEvent::MentionablesChanged, cx));
    }
}

/// Whether two offers of mentionables draw alike: everything but the
/// context each item sends Claude.
fn looks_alike(a: &t::MentionSource, b: &t::MentionSource) -> bool {
    let item = |a: &t::Mentionable, b: &t::Mentionable| {
        (&a.token, &a.title, &a.detail, &a.label, &a.icon)
            == (&b.token, &b.title, &b.detail, &b.label, &b.icon)
    };
    (&a.name, &a.icon, &a.folders, &a.open_method) == (&b.name, &b.icon, &b.folders, &b.open_method)
        && a.items.len() == b.items.len()
        && a.items.iter().zip(&b.items).all(|(a, b)| item(a, b))
}

/// A token the composer can find again in a message: no whitespace, and no
/// punctuation at the end (where a mention stops, as in "see @task:T-k3f9.").
fn mention_token_ok(token: &str) -> bool {
    !token.contains(char::is_whitespace)
        && token.chars().next_back().is_some_and(|c| !",.;:!?)\"'".contains(c))
}

/// A mention kind is lowercase letters, digits and dashes, starting with a
/// letter; `thread` is the composer's own.
fn check_mention_kind(kind: &str) -> Result<(), String> {
    let well_formed = kind.starts_with(|c: char| c.is_ascii_lowercase())
        && kind.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !well_formed {
        return Err(format!("the kind \"{kind}\" isn't lowercase letters, digits and dashes"));
    }
    if kind == "thread" {
        return Err("the kind \"thread\" is the composer's own".into());
    }
    Ok(())
}

/// Note the active thread's folder; true if that changes which project
/// plugins are in scope. A thread on another computer has none here: no
/// project's plugins serve it.
pub fn update_active_cwd(cx: &mut App) -> bool {
    let state = app_state::get(cx);
    let cwd = state.read(cx).active_local().map(|t| t.read(cx).cwd.clone());
    let registry = cx.global::<PluginRegistry>();
    if registry.active_cwd == cwd {
        return false;
    }
    let scope = |cwd: &Option<PathBuf>| -> Vec<bool> {
        registry
            .entries
            .iter()
            .map(|e| !e.scoped() || cwd.as_deref().is_some_and(|c| e.serves(c)))
            .collect()
    };
    let changed = scope(&registry.active_cwd) != scope(&cwd);
    cx.global_mut::<PluginRegistry>().active_cwd = cwd;
    changed
}

/// Push plugin theme overrides into the native theme.
pub fn apply_theme(cx: &mut App) {
    let overrides = cx.global::<PluginRegistry>().theme(cx.global::<UiConfig>());
    crate::ui::theme::set_overrides(overrides);
    // The terminal cores answer colour queries (OSC 10/11) with the
    // theme's: on a computer with no terminal drawn too.
    crate::processes::sync_palette();
    #[cfg(target_os = "macos")]
    crate::ui::webview::sync_appearance();
}

/// Manifests of the loaded plugins, each with its project if it's a scoped
/// project plugin.
pub fn loaded_manifests(cx: &App) -> Vec<(t::Manifest, Option<PathBuf>)> {
    let registry = cx.global::<PluginRegistry>();
    registry
        .active_entries(cx.global::<UiConfig>())
        .filter_map(|e| {
            let root = e.scoped().then(|| e.project_root().map(Path::to_path_buf)).flatten();
            Some((e.manifest.clone()?, root))
        })
        .collect()
}

/// The active plugins that declare the agent-provider capability: (id, name).
pub fn provider_plugins(cx: &App) -> Vec<(String, String)> {
    let (Some(registry), Some(config)) =
        (cx.try_global::<PluginRegistry>(), cx.try_global::<UiConfig>())
    else {
        return Vec::new();
    };
    registry
        .manifests(config)
        .into_iter()
        .filter(|m| m.capabilities.iter().any(|c| c == crate::agent::plugins::CAPABILITY))
        .map(|m| (m.id.clone(), m.name.clone()))
        .collect()
}

/// The plugins found at launch have all loaded (or failed to).
pub fn plugins_ready(cx: &App) -> bool {
    cx.try_global::<PluginRegistry>().is_some_and(|r| r.ready && r.startup_pending.is_empty())
}

/// True while the plugin subsystem has been initialized and is still running
/// its initial startup pass (or deferred startup builds). Returns `false` when
/// `PluginRegistry` was never initialized (e.g. unit tests without the plugin
/// manager).
pub fn plugins_starting(cx: &App) -> bool {
    cx.try_global::<PluginRegistry>().is_some_and(|r| !r.ready || !r.startup_pending.is_empty())
}

/// True while a plugin with manifest id `plugin_id` is actively building.
pub fn provider_building(plugin_id: &str, cx: &App) -> bool {
    cx.try_global::<PluginRegistry>()
        .is_some_and(|r| r.entries.iter().any(|e| e.building && e.id() == Some(plugin_id)))
}

/// True while any agent-provider plugin (or an unloaded plugin whose manifest
/// isn't known yet) is actively building. Non-provider plugins that already
/// have a loaded manifest (themes, sidebars, panels) are excluded so they never
/// stall message dispatch.
pub fn any_provider_building(cx: &App) -> bool {
    cx.try_global::<PluginRegistry>().is_some_and(|r| {
        r.entries.iter().any(|e| {
            e.building
                && e.manifest.as_ref().is_none_or(|m| {
                    m.capabilities.iter().any(|c| c == crate::agent::plugins::CAPABILITY)
                })
        })
    })
}

/// Something about the set of loaded plugins changed.
pub fn plugins_changed(cx: &mut App) {
    super::skill::write(cx);
    crate::remote::plugins_changed(cx);
    rebind_keys(cx);
    apply_theme(cx);
    broadcast(t::HostEvent::PluginsChanged, cx);
    super::provenance::defer_local(cx, crate::app_state::providers_changed);
    cx.refresh_windows();
}

fn with_thread(
    id: &str,
    cx: &mut App,
    f: impl FnOnce(&mut crate::thread::Thread, &mut gpui::Context<crate::thread::Thread>),
) {
    let state = app_state::get(cx);
    if let Some(thread) = state.read(cx).thread(id, cx) {
        thread.update(cx, f);
    }
}

/// Whose views must render again after an effect is applied.
enum Reach {
    /// No one's: it changes nothing a plugin's render reads, or its handler
    /// re-renders for a change itself.
    Nothing,
    /// The plugin that asked: it changes what only it reads, or its handler
    /// tells the others itself (a broadcast).
    Own,
    /// The plugins that care about these.
    Topics(Topics),
    /// Everyone's.
    Everything,
}

/// Whose views must render again after `effect`. Plugins request some
/// effects from `render`: a new epoch for those would render the views again,
/// for nothing.
///
/// An effect a plugin may ask for on every render (rather than once, or only
/// when what it says changes) must be [`Reach::Nothing`], with its handler
/// redrawing what it changes itself: anything wider and each render asks for
/// the next. `render_requests_are_quiet` in the tests lists those; add a new
/// one there too. The match has no `_` arm, so a new effect can't skip this.
fn reach(effect: &Effect) -> Reach {
    match effect {
        Effect::RecheckRequirements
        | Effect::PublishCatalog(_)
        | Effect::SetOffscreen(_)
        | Effect::WebviewShow(..)
        | Effect::WebviewFocus(_)
        | Effect::ScrollToChild(..)
        | Effect::ScrollToNode(_)
        | Effect::FollowFile(_)
        | Effect::FileViewScroll(..)
        | Effect::FileViewReveal(..)
        | Effect::FileViewKeys(_)
        | Effect::SetViewKeys(_)
        | Effect::Copy(_)
        | Effect::CopyImage(_)
        | Effect::OpenUrl(_)
        | Effect::SetTimer(..)
        | Effect::Screenshot(..)
        | Effect::Watch(..)
        // The menu bar isn't in the window; `host-changes` draws views
        // again itself when the answer is new.
        | Effect::SetMenus(..)
        | Effect::RefreshHostChanges
        | Effect::RefreshUsageOverview(..)
        // The updater draws views again itself when its state changes.
        | Effect::Update(_)
        // The app quits.
        | Effect::ConfirmProfileReset
        | Effect::Relaunch
        // Files asks for its project on every render: nothing when it's
        // indexed already, and an index finishing renders plugins again by
        // itself. As
        // a new epoch it rendered Files again, which asked again, ~30
        // times a second for as long as a Files pane was open.
        | Effect::EnsureProject(_)
        | Effect::ProbeCommands(..)
        | Effect::ProjectCommands(..)
        // Read when a drag starts, never drawn: a layout sets its cards
        // as panes resize, every frame of a window resize.
        | Effect::DragCards(_)
        | Effect::WatchDrags(_)
        | Effect::WatchReferences(_)
        // Read as nodes are built, and set in `init`; motion only changes
        // how the next change looks.
        | Effect::GlideNodes(_)
        | Effect::SetMotion { .. }
        // Its handler redraws every window itself, and only on a change.
        | Effect::SetFonts { .. }
        | Effect::SetTextSize { .. }
        // The approval card is the root's (it observes the requests); a
        // plugin without the capability asks again each time it renders.
        | Effect::RequestCapability(..)
        // Their handlers tell every plugin (`plugins-changed`).
        | Effect::SetCapability(..)
        | Effect::SetProjectTrust(..)
        // Declared from `render` as often as not; what it changes is whom
        // the next changes concern.
        | Effect::Subscribe(_)
        | Effect::SubscribeView(..)
        // Its handler tells those who show it.
        | Effect::LogToDiskChanged
        // Its handler tells Settings itself, once there's news.
        | Effect::Remote(_)
        | Effect::Computers(_)
        // What it loads comes back with `thread-items-changed`.
        | Effect::LoadEarlier(_)
        // Its handler tells the views showing the thread.
        | Effect::RemoteSend(..)
        // A frame later, `channel-changed` reaches those who listed the
        // channel; the publisher handled something already.
        | Effect::Publish { .. }
        // Its handler redraws the views showing the scene, no others.
        | Effect::VectorScene(_)
        // Its handler redraws the views showing the scene, no others.
        | Effect::VectorZoom(..)
        // Its handler redraws the plugin's file view when wrapping changes.
        // The viewer sets it from `render`: as `Own`, each render asked for
        // the next, ~30 times a second while a file was on screen.
        | Effect::FileViewWrap(..)
        // `set_project_settings` already emits `Topic::Settings`; the handler
        // notifies `Threads` (`list_changed`) only when `project.name` changed.
        | Effect::SyncProjectName(..)
        // `Thread::set_background` notifies `AppState` (`Topic::Threads` for
        // that thread) only when the flag actually changes.
        | Effect::SetThreadBackground(..) => Reach::Nothing,
        Effect::RequestRender
        | Effect::SetInputText(..)
        | Effect::ReplaceInputRange(..)
        | Effect::SetInputChips(..)
        | Effect::FocusInput(_)
        | Effect::SelectInput(_)
        | Effect::ListDrops(_)
        | Effect::DividerClicks(_)
        | Effect::Sliders(_)
        | Effect::BackdropBlur(..)
        | Effect::FileViewLanguage(..)
        | Effect::CaptureKeys(_)
        | Effect::PickFiles(..)
        | Effect::PickFolder(..)
        | Effect::ImportAttachments(..)
        | Effect::WatchModifiers(..)
        // The plugin called renders once it's done (`call_method`).
        | Effect::CallPlugin(..)
        // These broadcast what they change.
        | Effect::Notify(..)
        | Effect::WithdrawNotification(_)
        | Effect::DismissNotification(_)
        | Effect::SetMentionables(_)
        // `recent::visit` tells those who care.
        | Effect::Visit(_) => Reach::Own,
        Effect::Changed(topics) => Reach::Topics(*topics),
        Effect::ProvidersChanged { .. } => Reach::Topics(Topics::of(Topic::Models)),
        // Its handler calls `providers_changed` once the ack is in.
        Effect::AccountsAck(_) => Reach::Nothing,
        // The provider republishes, and hears how it went
        // (`provider.accounts-done`): its own redraw.
        Effect::ChangeAccounts(..) => Reach::Nothing,
        // No `_` arm: a new effect must be placed in one of these by hand.
        Effect::ActivateNotification(..)
        | Effect::AnswerPermission { .. }
        | Effect::AnswerQuestion { .. }
        | Effect::ArchiveThread(..)
        | Effect::Close(..)
        | Effect::CloseModal
        | Effect::CreatePlugin(..)
        | Effect::CustomizePlugin(..)
        | Effect::DeleteThread(..)
        | Effect::Extend(..)
        | Effect::FocusView(..)
        | Effect::FocusViewItself(..)
        | Effect::ForkThread(..)
        | Effect::ForkThreadAt { .. }
        | Effect::ImportCreate(..)
        | Effect::ImportLoad(..)
        | Effect::ImportRefresh
        | Effect::ImportsChanged
        | Effect::InstallToolchain
        | Effect::Interrupt(..)
        | Effect::MergePluginUpdate(..)
        | Effect::MoveProject(..)
        | Effect::MoveThread(..)
        | Effect::PinThread(..)
        | Effect::UnpinThread(..)
        | Effect::MoveThreadToFolder(..)
        | Effect::RemoveProject(..)
        | Effect::SetProjectIcon(..)
        | Effect::MoveToWorktree { .. }
        | Effect::NewPaneThread(..)
        | Effect::NewProjectlessThread(..)
        | Effect::NewThread(..)
        | Effect::Open(..)
        | Effect::OpenChoosing(..)
        | Effect::OpenFolder
        | Effect::OpenFullscreen(..)
        | Effect::OpenBlocking(..)
        | Effect::OpenInTab(..)
        | Effect::OpenNavigate(..)
        | Effect::OpenModal(..)
        | Effect::QueueMessage { .. }
        | Effect::ReloadPlugin(..)
        | Effect::RemoveToolchain
        | Effect::RenameThread(..)
        | Effect::ResetPlugin(..)
        | Effect::RunCommand(..)
        | Effect::ScopeCommands(..)
        | Effect::SelectThread(..)
        | Effect::Send { .. }
        | Effect::SendQueued(..)
        | Effect::SetAppIcon(..)
        | Effect::SetBlur(..)
        | Effect::SetCommandState(..)
        | Effect::SetEffort(..)
        | Effect::SetKeybinding(..)
        | Effect::SetLayout(..)
        | Effect::SetMode(..)
        | Effect::SetModel(..)
        | Effect::SetModifierHint(..)
        | Effect::SetPluginEnabled(..)
        | Effect::SetPluginLiveReload(..)
        | Effect::SetTheme(..)
        | Effect::SetToastPanel(..)
        | Effect::SetWorkspaceContext(..)
        | Effect::StartThread { .. }
        | Effect::StopTask(..)
        | Effect::ToggleExpanded(..)
        | Effect::UnarchiveThread(..)
        | Effect::Unqueue(..)
        | Effect::WorktreeThread { .. } => Reach::Everything,
    }
}

pub fn apply_effects(plugin_id: &str, effects: Vec<Effect>, cx: &mut App) {
    apply_effects_for(plugin_id, effects, None, cx);
}

/// Whether `effect` changes what this computer's layout shows: which
/// layout, or what's open in it ([`apply_effects_for`] gates these by
/// provenance).
fn changes_local_layout(effect: &Effect) -> bool {
    matches!(
        effect,
        Effect::SetLayout(_)
            | Effect::Open(..)
            | Effect::OpenChoosing(_)
            | Effect::OpenNavigate(_)
            | Effect::OpenInTab(_)
            | Effect::Close(_)
    )
}

/// [`apply_effects`] for a plugin's `call` that thread `thread` made (`hal
/// call`): what it opens goes to that thread's workspace (see [`open_near`]).
fn apply_effects_for(plugin_id: &str, effects: Vec<Effect>, thread: Option<&str>, cx: &mut App) {
    use crate::computers::routing::{self, Route};
    // A thread or folder on another computer: carried out there (it tells
    // whom it concerns itself), or dropped, in its place among the others.
    // Never applied to a local thread or the local disk, and nothing redraws
    // for what's dropped.
    let effects: Vec<(Effect, Route)> = effects
        .into_iter()
        .map(|effect| {
            let route = routing::route(&effect);
            (effect, route)
        })
        .collect();
    let local = || effects.iter().filter(|(_, r)| *r == Route::Local).map(|(e, _)| e);
    let mut change = Change::default();
    for effect in local() {
        match reach(effect) {
            Reach::Nothing => continue,
            Reach::Own => {}
            Reach::Topics(topics) => change.topics = change.topics.union(topics),
            Reach::Everything => change.topics = Topics::ALL,
        }
        change.plugin = Some(plugin_id.to_owned());
    }
    if change.plugin.is_some() && trace_epoch() {
        let kinds: Vec<String> = local()
            .filter(|e| !matches!(reach(e), Reach::Nothing))
            .map(|e| format!("{e:?}").chars().take(60).collect())
            .collect();
        eprintln!("[epoch] effects from {plugin_id}: {kinds:?}");
    }
    let state = app_state::get(cx);
    for (effect, route) in effects {
        match route {
            Route::Local => {}
            Route::Remote => {
                routing::apply(plugin_id, &effect, cx);
                continue;
            }
            Route::Refused(why) => {
                plugin_log!(plugin_id, "[remote] dropped: {why}");
                continue;
            }
        }
        // What changes this computer's layout: never from a remote view's
        // work, even delivered here (a render's timer). A remote view's own
        // opens went back to its device in `phone_effects` already.
        if changes_local_layout(&effect)
            && super::provenance::refused(plugin_id, "changing this computer's layout")
        {
            log!("[plugins] {plugin_id}: {effect:?} isn't for this computer's layout");
            continue;
        }
        if !matches!(reach(&effect), Reach::Nothing) {
            super::storm::effect_applied(plugin_id, &effect, cx);
        }
        // A window over the app for a thread the user isn't looking at:
        // held until they click its notification (see `held`).
        if let Some(thread) = thread
            && super::held::is_window(&effect)
            && !super::held::on_screen(thread, cx)
        {
            super::held::hold(plugin_id, thread, effect, cx);
            continue;
        }
        match effect {
            Effect::ProbeCommands(path, id, account) => {
                crate::project::probe_commands(path, id, account.as_deref(), cx);
            }
            Effect::ProjectCommands(path, reported_generation, account, commands, skills) => {
                if reported_generation == generation(plugin_id, cx)
                    && crate::agent::plugins::available(plugin_id, cx)
                    && crate::project::reported_commands(
                        &path,
                        plugin_id,
                        account.as_deref(),
                        commands,
                        skills,
                        cx,
                    )
                {
                    change.topics = change.topics.with(Topic::Models);
                    change.plugin = Some(plugin_id.to_owned());
                }
            }
            Effect::EnsureProject(path) => crate::project::ensure(&path, cx),
            Effect::Watch(path, on) => super::fs::set_watch(plugin_id, path, on, cx),
            // A plugin goes to a thread when the user does (a sidebar row, a
            // pane's header, opening it): they see how it ended.
            Effect::SelectThread(id) => state.update(cx, |s, cx| {
                s.mark_seen(&id, cx);
                s.select_thread(&id, cx);
            }),
            Effect::NewThread(cwd) => {
                state.update(cx, |s, cx| s.new_thread(cwd.map(PathBuf::from), cx))
            }
            Effect::NewPaneThread(cwd) => {
                // Never one another workspace shows either.
                let on_screen = super::screen::shown_threads(cx);
                state.update(cx, |s, cx| s.new_pane_thread(cwd.map(PathBuf::from), &on_screen, cx));
            }
            Effect::NewProjectlessThread(own_pane) => {
                let on_screen =
                    if own_pane { super::screen::shown_threads(cx) } else { Vec::new() };
                state.update(cx, |s, cx| s.new_projectless_thread(&on_screen, cx));
            }
            Effect::DeleteThread(id) => state.update(cx, |s, cx| s.delete_thread(&id, cx)),
            Effect::ArchiveThread(id) => {
                if let Err(err) = state.update(cx, |s, cx| s.archive_thread(&id, cx)) {
                    plugin_log!(plugin_id, "[plugins] archive-thread: {err}");
                }
            }
            Effect::UnarchiveThread(id) => {
                if let Err(err) = state.update(cx, |s, cx| s.unarchive_thread(&id, cx)) {
                    plugin_log!(plugin_id, "[plugins] unarchive-thread: {err}");
                }
            }
            Effect::MoveProject(path, to) => {
                state.update(cx, |s, cx| s.move_project(&path, to, cx))
            }
            Effect::RemoveProject(path) => {
                if let Err(err) = state.update(cx, |s, cx| s.remove_project(&path, cx)) {
                    plugin_log!(plugin_id, "[plugins] remove-project: {err}");
                }
            }
            Effect::SetProjectIcon(path, image) => {
                state.update(cx, |s, cx| s.set_project_icon(&path, image, cx))
            }
            Effect::SyncProjectName(path) => {
                state.update(cx, |s, cx| s.sync_project_name(&path, cx))
            }
            Effect::MoveThread(id, to) => state.update(cx, |s, cx| s.move_thread(&id, to, cx)),
            Effect::PinThread(id, to) => state.update(cx, |s, cx| s.pin_thread(&id, to, cx)),
            Effect::UnpinThread(id) => state.update(cx, |s, cx| s.unpin_thread(&id, cx)),
            Effect::MoveThreadToFolder(id, folder) => {
                if let Err(err) =
                    state.update(cx, |s, cx| s.move_thread_to_folder(&id, &folder, cx))
                {
                    plugin_log!(plugin_id, "[plugins] move-thread-to-folder: {err}");
                }
            }
            Effect::OpenFolder => state.update(cx, |s, cx| s.open_folder(cx)),
            Effect::Send { thread, text, attachments, envelope } => {
                let attachments = attachments.iter().map(from_wit_attachment).collect();
                with_thread(&thread, cx, |t, cx| t.send_with(text, attachments, envelope, cx));
            }
            Effect::Interrupt(id) => with_thread(&id, cx, |t, cx| {
                if let Err(err) = t.interrupt(cx) {
                    t.notice(err, true);
                    cx.notify();
                }
            }),
            Effect::StopTask(id, task) => with_thread(&id, cx, |t, cx| {
                if let Err(err) = t.stop_task(&task, cx) {
                    t.notice(err, true);
                    cx.notify();
                }
            }),
            Effect::QueueMessage { thread, text, attachments, envelope } => {
                let attachments = attachments.iter().map(from_wit_attachment).collect();
                with_thread(&thread, cx, |t, cx| t.queue_with(text, attachments, envelope, cx));
            }
            Effect::SendQueued(id, item) => with_thread(&id, cx, |t, cx| t.send_queued(item, cx)),
            Effect::Unqueue(id, item) => with_thread(&id, cx, |t, cx| {
                t.unqueue(item, cx);
            }),
            Effect::ForkThread(id) => {
                let state = crate::app_state::get(cx);
                if let Err(err) = state.update(cx, |state, cx| state.fork_thread(&id, true, cx)) {
                    plugin_log!(plugin_id, "[plugins] fork-thread: {err}");
                }
            }
            Effect::ForkThreadAt { thread, item, fork } => {
                let state = crate::app_state::get(cx);
                if let Err(err) = state.update(cx, |state, cx| {
                    state.fork_thread_at(&thread, item, Some(fork), true, cx)
                }) {
                    plugin_log!(plugin_id, "[plugins] fork-thread-at: {err}");
                }
            }
            Effect::SetModel(id, model, account, handover) => {
                let mut asks = None;
                with_thread(&id, cx, |t, cx| {
                    match t.set_model_account(model, account, handover, cx) {
                        Ok(crate::thread::ModelChange::Asks(model, account)) => {
                            asks = Some((model, account))
                        }
                        Ok(crate::thread::ModelChange::Done) => {}
                        Err(err) => {
                            t.notice(err, true);
                            cx.notify();
                        }
                    }
                });
                // A question the user can't see can't be answered.
                if let Some((model, account)) = asks
                    && !super::host_api::ask_handover(&id, &model, account.as_deref(), cx)
                {
                    with_thread(&id, cx, |t, _| t.withdraw_handover());
                }
            }
            Effect::SetEffort(id, effort) => with_thread(&id, cx, |t, cx| {
                if let Err(err) = t.set_effort(effort, cx) {
                    t.notice(err, true);
                    cx.notify();
                }
            }),
            Effect::RenameThread(id, title) => with_thread(&id, cx, |t, cx| t.rename(&title, cx)),
            Effect::SetThreadBackground(id, background) => {
                with_thread(&id, cx, |t, cx| t.set_background(background, cx))
            }
            Effect::SetMode(id, mode) => with_thread(&id, cx, |t, cx| {
                if let Err(err) = t.set_mode(from_wit_mode(mode), cx) {
                    t.notice(err, true);
                    cx.notify();
                }
            }),
            Effect::AnswerPermission { thread, tool, allow, always } => {
                with_thread(&thread, cx, |t, cx| {
                    if let Some(ix) = t.find_tool(&tool)
                        && let Err(err) = t.answer_permission(ix, allow, always, cx)
                    {
                        t.notice(err, true);
                        cx.notify();
                    }
                })
            }
            Effect::AnswerQuestion { thread, tool, answers } => {
                with_thread(&thread, cx, |t, cx| {
                    if let Some(ix) = t.find_tool(&tool)
                        && let Err(err) = t.answer_question(ix, answers, cx)
                    {
                        t.notice(err, true);
                        cx.notify();
                    }
                })
            }
            Effect::ToggleExpanded(thread, item) => with_thread(&thread, cx, |t, cx| {
                if let Some(ix) = t.item_index(item) {
                    t.toggle_expanded(ix, cx);
                }
            }),
            Effect::PickFiles(token, images_only) => {
                let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: true,
                    prompt: Some(if images_only {
                        gpui::SharedString::new_static("Attach images")
                    } else {
                        gpui::SharedString::new_static("Choose files")
                    }),
                });
                let id = plugin_id.to_owned();
                let provenance = super::provenance::capture();
                cx.spawn(async move |cx| {
                    provenance
                        .within(async move {
                            let picked: Vec<String> = match paths.await {
                                Ok(Ok(Some(paths))) => paths
                                    .iter()
                                    .filter(|p| !images_only || crate::attachments::is_image(p))
                                    .map(|p| p.display().to_string())
                                    .collect(),
                                _ => Vec::new(),
                            };
                            cx.update(|cx| {
                                dispatch(&id, None, t::UiEvent::FilesPicked((token, picked)), cx)
                            });
                        })
                        .await
                })
                .detach();
            }
            Effect::ImportAttachments(input, paths, name, memory) => {
                let paths = paths.into_iter().map(std::path::PathBuf::from).collect();
                let called = Some(name);
                super::inputs::import_in_background(plugin_id, &input, paths, called, memory, cx);
            }
            Effect::PickFolder(token, prompt) => {
                let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(prompt.into()),
                });
                let id = plugin_id.to_owned();
                let provenance = super::provenance::capture();
                cx.spawn(async move |cx| {
                    provenance
                        .within(async move {
                            let picked: Vec<String> = match paths.await {
                                Ok(Ok(Some(paths))) => {
                                    paths.iter().map(|p| p.display().to_string()).collect()
                                }
                                _ => Vec::new(),
                            };
                            cx.update(|cx| {
                                dispatch(&id, None, t::UiEvent::FilesPicked((token, picked)), cx)
                            });
                        })
                        .await
                })
                .detach();
            }
            Effect::InstallToolchain => super::toolchain::install(cx),
            Effect::RemoveToolchain => super::toolchain::uninstall(cx),
            Effect::FocusInput(id) => inputs::focus(plugin_id, &id, cx),
            Effect::SelectInput(id) => inputs::select(plugin_id, &id, cx),
            Effect::FocusView(view) => {
                inputs::with_window(cx, |window, cx| super::screen::focus_view(view, window, cx))
            }
            Effect::FocusViewItself(view) => {
                inputs::with_window(cx, |window, cx| {
                    super::screen::focus_view_itself(view, window, cx)
                });
            }
            Effect::SetMentionables(source) => set_mentionables(plugin_id, source, cx),
            Effect::Publish { serial, round, channel, key, value } => {
                super::channels::apply(plugin_id, (serial, round), &channel, &key, &value, cx);
            }
            Effect::Extend(extensions) => extend(plugin_id, extensions, cx),
            Effect::ScopeCommands(names) => {
                let changed = cx.update_global::<PluginRegistry, _>(|registry, _| {
                    let mut changed = false;
                    for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
                        changed |= entry.scoped_commands != names;
                        entry.scoped_commands.clone_from(&names);
                    }
                    changed
                });
                if changed {
                    rebind_keys(cx);
                }
            }
            // ⌘K and `hal commands` read it when they list commands.
            Effect::SetCommandState(name, state) => {
                cx.update_global::<PluginRegistry, _>(|registry, _| {
                    for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
                        entry.set_command_state(&name, &state);
                    }
                });
                // The menu bar shows commands' titles and ticks too.
                super::menus::refresh_soon(cx);
            }
            Effect::SetMenus(serial, menus) => super::menus::set(plugin_id, serial, menus, cx),
            Effect::RefreshHostChanges => crate::instance::refresh_host_changes(cx),
            Effect::RefreshUsageOverview(view_id, query) => {
                super::usage_cache::refresh(plugin_id, view_id, query, cx);
            }
            Effect::Update(request) => crate::updater::handle(request, cx),
            // Not now: let the plugin's call finish first.
            Effect::ConfirmProfileReset => {
                super::provenance::defer(cx, crate::data_folder::confirm_reset)
            }
            Effect::Relaunch => super::provenance::defer(cx, crate::data_folder::relaunch),
            Effect::SetAppIcon(icon) => {
                match crate::settings::update(|s| s.app_icon = Some(icon)) {
                    Ok(()) => crate::ui::icons::sync_dock_icon(cx),
                    Err(err) => plugin_log!(
                        plugin_id,
                        "[plugin {plugin_id}] couldn't save the app icon: {err}"
                    ),
                }
            }
            Effect::ListDrops(targets) => {
                cx.update_global::<PluginRegistry, _>(|registry, _| {
                    for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
                        entry.list_drops.clone_from(&targets);
                    }
                });
                // Drop targets take their list's axis as they're drawn.
                cx.refresh_windows();
            }
            Effect::WatchDrags(watch) => {
                // No prefixes: it follows none.
                let watch = Some(watch).filter(|w| !w.prefixes.is_empty());
                cx.update_global::<PluginRegistry, _>(|registry, _| {
                    for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
                        entry.watch_drags.clone_from(&watch);
                    }
                })
            }
            Effect::WatchReferences(watch) => {
                // No targets: it shows none itself.
                let watch = Some(watch).filter(|w| !w.targets.is_empty());
                cx.update_global::<PluginRegistry, _>(|registry, _| {
                    for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
                        entry.watch_references.clone_from(&watch);
                    }
                })
            }
            Effect::DragCards(cards) => cx.update_global::<PluginRegistry, _>(|registry, _| {
                for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
                    entry.drag_cards.clone_from(&cards);
                }
            }),
            Effect::GlideNodes(prefixes) => cx.update_global::<PluginRegistry, _>(|registry, _| {
                for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
                    entry.glide_nodes.clone_from(&prefixes);
                }
            }),
            Effect::SetMotion { windows, panes } => crate::ui::motion::set(windows, panes),
            Effect::SetFonts { ui, mono } => {
                if crate::ui::fonts::set(&ui, &mono) {
                    cx.refresh_windows();
                }
            }
            Effect::SetTextSize { ui, mono } => {
                if crate::ui::fonts::set_text_sizes(ui, mono) {
                    cx.refresh_windows();
                }
            }
            Effect::DividerClicks(action) => {
                cx.update_global::<PluginRegistry, _>(|registry, _| {
                    for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
                        entry.divider_clicks.clone_from(&action);
                    }
                })
            }
            Effect::Sliders(sliders) => {
                cx.update_global::<PluginRegistry, _>(|registry, _| {
                    for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
                        entry.sliders.clone_from(&sliders);
                    }
                });
                // Its views draw those nodes differently now.
                cx.refresh_windows();
            }
            Effect::SetViewKeys(keys) => cx.update_global::<PluginRegistry, _>(|registry, _| {
                for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
                    entry.view_keys.clone_from(&keys);
                }
            }),
            Effect::SetInputText(id, text) => inputs::set_text(plugin_id, &id, &text, cx),
            Effect::ReplaceInputRange(id, start, end, text) => {
                inputs::replace_range(plugin_id, &id, start as usize..end as usize, &text, cx)
            }
            Effect::SetInputChips(id, chips) => inputs::set_chips(plugin_id, &id, chips, cx),
            Effect::Copy(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            Effect::CopyImage(png) => cx.write_to_clipboard(ClipboardItem::new_image(
                &gpui::Image::from_bytes(gpui::ImageFormat::Png, png),
            )),
            Effect::OpenUrl(url) => cx.open_url(&url),
            Effect::RequestRender => {}
            Effect::VectorScene(name) => super::vector::scene_changed(plugin_id, &name, cx),
            Effect::VectorZoom(name, op) => super::vector::zoom(plugin_id, &name, op, cx),
            Effect::SetTimer(serial, ms, token) => {
                let id = plugin_id.to_owned();
                let reaper = crate::remote::closing::reaper_timer(plugin_id, serial, &token, cx)
                    .map(|serial| (id.clone(), serial));
                schedule_plugin_timer(ms, reaper, cx, move |cx| {
                    dispatch(&id, None, t::UiEvent::Timer(token), cx);
                });
            }
            Effect::OpenModal(panel, props) => super::root::open_modal(panel, props, cx),
            Effect::OpenFullscreen(panel, props) => super::root::open_fullscreen(panel, props, cx),
            Effect::OpenBlocking(panel, props) => super::root::open_blocking(panel, props, cx),
            Effect::CloseModal => super::root::close_modal_from(plugin_id, cx),
            Effect::SetModifierHint(panel, delay_ms) => {
                super::hint::set(plugin_id, panel, delay_ms, cx)
            }
            Effect::WatchModifiers(token, delay_ms) => {
                super::hint::watch(plugin_id, token, delay_ms, cx)
            }
            Effect::Notify(id, name, spec) => {
                super::notifications::notify(id, plugin_id, &name, spec, cx)
            }
            Effect::WithdrawNotification(key) => {
                super::notifications::withdraw(plugin_id, &key, cx)
            }
            Effect::DismissNotification(id) => super::notifications::dismiss(id, cx),
            // Another plugin answering a built-in's notification (or the
            // app's own) acts for itself, as with its commands.
            Effect::ActivateNotification(id, action) => {
                let principal = principal(plugin_id, "", cx);
                super::drive::as_plugin(principal, || {
                    super::notifications::activate(id, action, cx);
                });
            }
            Effect::SetToastPanel(panel) => {
                super::notifications::set_toast_panel(plugin_id, panel, cx)
            }
            Effect::SetLayout(layout) => config::update(cx, |c| c.layout = Some(layout)),
            // Carried out for `plugin_id` when it isn't the app's own: the
            // built-in whose command it is acts without a built-in's rights
            // (it can't turn remote access on, say, for another plugin).
            Effect::RunCommand(id) => {
                let (target, name) = split_qualified(&id).unwrap_or(("", ""));
                // Any plugin's view on another computer may pass a command
                // on: one that starts or ends processes isn't run for it.
                // Nor one of the layout's: closing a workspace or pane here
                // can leave a shell of this computer's to the reaper.
                if (crate::remote::views::remote_lifecycle(target, name)
                    || crate::remote::views::layout_target(target, cx))
                    && super::provenance::refused(plugin_id, "a forwarded layout command")
                {
                    log!("[plugins] {plugin_id}: {id} isn't run for a remote view");
                    continue;
                }
                let principal = principal(plugin_id, target, cx);
                super::drive::as_plugin(principal, || run_command(&id, cx));
            }
            Effect::CallPlugin(target, method, args) => {
                let resolved = resolve_id(&target, cx).unwrap_or_else(|_| target.clone());
                if (crate::remote::views::remote_lifecycle_call(&resolved, &method)
                    || crate::remote::views::layout_target(&resolved, cx))
                    && super::provenance::refused(plugin_id, "a forwarded layout call")
                {
                    log!(
                        "[plugins] {plugin_id}: {resolved}'s {method} isn't called for a remote view"
                    );
                    continue;
                }
                let principal = principal(plugin_id, &resolved, cx);
                super::drive::as_plugin(principal, || {
                    call_from_plugin(plugin_id, &target, &method, &args, cx);
                });
            }
            Effect::ReloadPlugin(id) => manager::reload_by_id(&id, cx),
            Effect::SetTheme(overrides) => {
                cx.update_global::<PluginRegistry, _>(|registry, _| {
                    for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
                        entry.runtime_theme.clone_from(&overrides);
                    }
                });
                apply_theme(cx);
                cx.refresh_windows();
            }
            Effect::RecheckRequirements => {
                super::requirements::check(plugin_id, cx);
            }
            Effect::SetPluginEnabled(id, enabled) => {
                if !enabled && ends_processes_remotely(plugin_id, &id) {
                    continue;
                }
                if enabled && super::requirements::check(&id, cx) {
                    continue;
                }
                if !enabled {
                    super::requirements::cancel(&id, cx);
                }
                set_enabled(&id, enabled, cx);
            }
            Effect::SetPluginLiveReload(id, on) => {
                config::update(cx, |c| {
                    if on {
                        c.live_reload.insert(id);
                    } else {
                        c.live_reload.remove(&id);
                    }
                });
                bump_epoch(cx);
            }
            Effect::AccountsAck(ack) => crate::agent::accounts::send_ack(ack, cx),
            Effect::ChangeAccounts(provider, change) => {
                crate::agent::accounts::settings::apply(provider, change, cx);
            }
            Effect::ProvidersChanged { readiness_changed } => {
                if readiness_changed {
                    crate::project::forget_probes(plugin_id, cx);
                }
                // Phones name threads' models by the catalog.
                crate::remote::providers_changed(cx);
                super::provenance::defer_local(cx, crate::app_state::providers_changed);
            }
            Effect::ImportsChanged => bump_epoch(cx),
            Effect::ImportRefresh => crate::import::refresh(cx),
            Effect::ImportLoad(plugin, id) => crate::import::load(&plugin, &id, cx),
            Effect::ImportCreate(id, conversation) => {
                crate::import::create(plugin_id, &id, *conversation, cx)
            }
            Effect::CustomizePlugin(id) => manager::customize(&id, cx),
            Effect::CreatePlugin(name, idea) => manager::create(&name, &idea, cx),
            Effect::MergePluginUpdate(id) => {
                if let Err(err) = manager::merge_update(&id, cx) {
                    plugin_log!(plugin_id, "[plugins] {err}");
                }
            }
            Effect::RequestCapability(grantee, capability) => {
                let id = plugin_id.to_owned();
                // Not while a plugin call or render is on the stack.
                super::provenance::defer(cx, move |cx| {
                    crate::processes::request_approval(grantee, &id, &capability, cx)
                });
            }
            Effect::SetCapability(grantee, capability, allow) => {
                // Declining it ends every process the grantee's plugins run.
                if !allow
                    && capability == crate::processes::CAPABILITY
                    && super::provenance::refused(plugin_id, "declining a process grant")
                {
                    log!(
                        "[plugins] {plugin_id}: {grantee:?} keeps running processes for a remote view"
                    );
                    continue;
                }
                // Declining stops its processes: not while a plugin call or
                // render is on the stack.
                super::provenance::defer(cx, move |cx| {
                    crate::processes::grant(&grantee, &capability, allow, cx)
                });
            }
            Effect::SetProjectTrust(folder, trusted) => {
                super::provenance::defer(cx, move |cx| {
                    crate::processes::grants::set_project_trust(&folder, trusted, cx)
                });
            }
            Effect::FollowFile(handle) => crate::textfiles::follow(plugin_id, handle, cx),
            Effect::FileViewScroll(handle, line) => {
                crate::ui::file_view::scroll(plugin_id, handle, line, cx)
            }
            Effect::FileViewReveal(handle, line) => {
                crate::ui::file_view::reveal(plugin_id, handle, line, cx)
            }
            Effect::FileViewKeys(keys) => crate::ui::file_view::set_keys(plugin_id, keys, cx),
            Effect::FileViewWrap(handle, wrap) => {
                crate::ui::file_view::set_wrap(plugin_id, handle, wrap, cx)
            }
            Effect::FileViewLanguage(handle, language) => {
                crate::ui::file_view::set_language(plugin_id, handle, language.as_deref(), cx);
            }
            Effect::SetKeybinding(id, keys) => {
                if let Err(err) = super::keys::set(&id, keys, cx) {
                    plugin_log!(plugin_id, "[plugins] {plugin_id}: {err}");
                }
            }
            Effect::CaptureKeys(on) => super::keys::capture(plugin_id, on, cx),
            Effect::SetBlur(radius) => {
                #[cfg(target_os = "macos")]
                crate::ui::backdrop::set_blur(radius);
                let _ = radius;
                // Not in any plugin's nodes: the root and the glass read it as they draw.
                cx.refresh_windows();
            }
            Effect::BackdropBlur(id, spec) => super::view::set_backdrop(plugin_id, id, spec, cx),
            Effect::WebviewShow(id, handle) => super::view::set_webview(plugin_id, id, handle, cx),
            Effect::WebviewFocus(handle) => {
                #[cfg(target_os = "macos")]
                crate::ui::webview::focus(plugin_id, handle, cx);
                let _ = handle;
            }
            Effect::ScrollToChild(id, child) => {
                super::view::scroll_to_child(plugin_id, id, child, cx)
            }
            Effect::ScrollToNode(id) => super::view::scroll_to_node(plugin_id, id, cx),
            Effect::Open(reference, placement) => {
                let how = match placement {
                    t::Placement::Auto => None,
                    t::Placement::Beside => Some("--beside"),
                    t::Placement::Replace => Some("--replace"),
                };
                let near = thread.map(|t| open_near(&reference, how, t, false, cx));
                if !matches!(near, Some(Ok(_))) {
                    open(reference, placement, plugin_id, cx);
                }
            }
            Effect::OpenChoosing(reference) => open_choosing(reference, plugin_id, cx),
            Effect::OpenNavigate(reference) => open_navigate(reference, plugin_id, cx),
            Effect::OpenInTab(reference) => {
                let near = thread.map(|t| open_near(&reference, Some("--tab"), t, false, cx));
                if !matches!(near, Some(Ok(_))) {
                    open_in_tab(reference, plugin_id, cx);
                }
            }
            Effect::Close(reference) => close(reference, cx),
            Effect::PublishCatalog(entries) => super::screen::publish(plugin_id, entries, cx),
            Effect::SetOffscreen(references) => {
                super::screen::set_offscreen(plugin_id, references, cx)
            }
            Effect::SetWorkspaceContext(context) => {
                super::screen::set_workspace_context(plugin_id, context, cx)
            }
            Effect::Screenshot(path, max_width) => {
                let Some(window) = cx.windows().first().copied() else {
                    plugin_log!(plugin_id, "[plugins] {plugin_id}: no window to capture");
                    continue;
                };
                let plugin = plugin_id.to_owned();
                // Next frame: what the plugin just changed is on screen, and
                // no window is borrowed.
                let provenance = super::provenance::capture();
                cx.spawn(async move |cx| {
                    provenance
                        .within(async move {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(16))
                                .await;
                            // Never with a pairing secret on screen: checked on the
                            // main thread, as it renders, with nothing in between.
                            let secret = cx.update(|cx| crate::remote::pairing_secret_live(cx));
                            // Render here (main thread), encode in the background.
                            let rendered = if secret {
                                Err(crate::remote::PAIRING_ON_SCREEN.to_owned())
                            } else {
                                crate::dev::render_window(window, cx)
                            };
                            let saved = match rendered {
                                Ok(image) => {
                                    let target = path.clone();
                                    gpui::AppContext::background_spawn(cx, async move {
                                        crate::dev::save_png(image, &target, max_width)
                                    })
                                    .await
                                }
                                Err(err) => Err(err),
                            };
                            if let Err(err) = saved {
                                plugin_log!(
                                    plugin,
                                    "[plugins] {plugin}: screenshot {}: {err}",
                                    path.display()
                                );
                            }
                        })
                        .await
                })
                .detach();
            }
            Effect::MoveToWorktree { thread, text } => {
                let found = state.read(cx).thread(&thread, cx);
                if let Some(thread) = found
                    && let Err(err) =
                        thread.update(cx, |t, cx| t.move_to_titled_worktree(&text, cx))
                {
                    plugin_log!(plugin_id, "[plugins] move-to-new-worktree: {err}");
                }
            }
            Effect::WorktreeThread { id, worktree, prompt, sender } => {
                let made = state.update(cx, |s, cx| {
                    let thread = s.start_in_worktree(worktree, Some(id), Default::default(), cx)?;
                    s.activate(thread.clone(), cx);
                    Ok::<_, String>(thread)
                });
                if let Ok(thread) = &made {
                    // Waits until the worktree is made.
                    thread.update(cx, |t, cx| t.send_from(prompt, Vec::new(), sender, cx));
                }
                if let Err(err) = made {
                    plugin_log!(plugin_id, "[plugins] new-worktree-thread: {err}");
                }
            }
            Effect::StartThread { id, cwd: None, prompt, sender, setup } => {
                let thread =
                    state.update(cx, |s, cx| s.start_projectless_with(Some(id), *setup, cx));
                if !prompt.trim().is_empty() {
                    thread.update(cx, |t, cx| t.send_initial(prompt, Vec::new(), sender, cx));
                }
            }
            Effect::StartThread { id, cwd: Some(cwd), prompt, sender, setup } => {
                // A way into the scratch root (a symlink, another spelling)
                // is where it leads, found off the main thread: a chat's
                // folder joins that chat, the root makes a new one.
                let state = state.clone();
                let resolved = cx.background_executor().spawn(async move {
                    match crate::scratch::resolve_place(&cwd) {
                        (_, crate::scratch::Place::Outside) => cwd,
                        (real, _) => real,
                    }
                });
                let provenance = super::provenance::capture();
                cx.spawn(async move |cx| {
                    provenance
                        .within(async move {
                            let cwd = resolved.await;
                            cx.update(|cx| {
                                let thread = state.update(cx, |s, cx| {
                                    s.start_thread_with(cwd, Some(id), *setup, cx)
                                });
                                if !prompt.trim().is_empty() {
                                    thread.update(cx, |t, cx| {
                                        t.send_initial(prompt, Vec::new(), sender, cx)
                                    });
                                }
                            });
                        })
                        .await
                })
                .detach();
            }
            Effect::Visit(key) => super::recent::visit(&key, cx),
            Effect::Subscribe(list) => interests::declare(plugin_id, &list, cx),
            Effect::SubscribeView(view, list) => {
                interests::declare_view(plugin_id, view, &list, cx);
            }
            // Bumped below.
            Effect::Changed(_) => {}
            Effect::LogToDiskChanged => super::log_to_disk_changed(cx),
            Effect::Remote(action) => crate::remote::act(action, cx),
            Effect::LoadEarlier(thread) => crate::computers::routing::load_earlier(&thread, cx),
            Effect::RemoteSend(op, action) => {
                if let Err(err) = crate::computers::actions::act_on_send(&op, action, cx) {
                    plugin_log!(plugin_id, "[remote] remote-send-act: {err}");
                }
            }
            Effect::Computers(action) => {
                // It changed since the host call checked it (rare): say so
                // in the plugin's log.
                if let Err(err) = crate::computers::act(action, cx) {
                    plugin_log!(plugin_id, "[computers] {err}");
                }
            }
            Effect::ResetPlugin(id) => {
                if ends_processes_remotely(plugin_id, &id) {
                    continue;
                }
                if let Err(err) = manager::reset(&id, cx) {
                    plugin_log!(plugin_id, "[plugins] {err}");
                }
            }
        }
    }
    if change.plugin.is_some() {
        interests::bump(change, cx);
    }
}

pub(super) fn set_enabled(id: &str, enabled: bool, cx: &mut App) {
    if !enabled {
        super::screen::forget_plugin(id, cx);
        // Its instance stays (and so would its workers): before
        // it's marked disabled, which hides it from `instance`.
        if let Some(instance) = instance(id, cx) {
            match instance.try_borrow_mut() {
                Ok(mut instance) => super::worker::stop_all(instance.state()),
                Err(_) => plugin_log!(
                    id,
                    "[plugins] {id} was busy: its workers keep running until it reloads"
                ),
            }
        }
        crate::processes::kill_plugin(id);
        crate::http::close_plugin(id);
        crate::textfiles::close_plugin(id);
        #[cfg(target_os = "macos")]
        crate::ui::webview::close_plugin(id);
        // Disabling is a fresh start; hot reloads and crashes aren't.
        super::session_store::clear(id);
    }
    config::update(cx, |c| {
        if enabled {
            c.disabled.remove(id);
        } else {
            c.disabled.insert(id.to_owned());
        }
    });
    plugins_changed(cx);
    // Reads skip what a disabled plugin published (by the setting); its
    // readers read again.
    super::channels::announce(id, cx);
    if enabled {
        super::fs::plugin_enabled(id, cx);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A user plugin running a build made at `built` (seconds), whose
    /// source last changed at `modified`.
    fn published_entry(built: u64, modified: u64) -> PluginEntry {
        let at = |secs| std::time::UNIX_EPOCH + Duration::from_secs(secs);
        let mut entry = PluginEntry::new(
            "notes".into(),
            Origin::User,
            Some(PathBuf::from("/plugins/notes")),
            PathBuf::from("/target/notes.wasm"),
        );
        entry.loaded = Some(LoadedBuild { wasm_mtime: at(built), fresh: true, from_cache: false });
        entry.source_info =
            Some(build_info::SourceInfo { modified: Some(at(modified)), git: None });
        entry
    }

    /// `terminal-created` records a workspace's shell: only the host's own
    /// call reaches the layout, never `hal call` (no plugin) or another
    /// plugin's `call-plugin`, whatever layout it names.
    #[gpui::test]
    fn only_the_host_may_place_a_created_terminal(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let args =
                ["pane-3".into(), "remote:b:terminal:new".into(), "remote:b:terminal:t1".into()];
            let hal_call = t::Caller { plugin: None, thread: None, cwd: String::new() };
            let plugin = t::Caller { plugin: Some("hal.terminal".into()), ..hal_call.clone() };
            for caller in [hal_call, plugin] {
                for layout in ["hal.layouts", "layouts"] {
                    for method in [TERMINAL_CREATED, SHELL_PENDING] {
                        let refused = call_method(layout, method, &args, &caller, cx);
                        assert!(refused.unwrap_err().contains("the host's own"), "{caller:?}");
                    }
                }
            }
        });
    }

    /// Closing terminals across computers: the terminal plugin's records
    /// and decisions and the layout's membership and record drop are the
    /// host's alone, refused to `hal call` (with or without a thread) and to
    /// another plugin's `call-plugin`.
    #[gpui::test]
    fn only_the_host_keeps_terminal_close_records(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let args = ["dev-1".into(), "term-1".into()];
            let hal_call = t::Caller { plugin: None, thread: None, cwd: String::new() };
            let agent = t::Caller { thread: Some("t1".into()), ..hal_call.clone() };
            let plugin = t::Caller { plugin: Some("hal.git".into()), ..hal_call.clone() };
            let methods = [
                ("hal.terminal", "computer-pin"),
                ("hal.terminal", "computer-hold"),
                ("hal.terminal", "computer-close"),
                ("hal.terminal", "computer-devices"),
                ("hal.terminal", "local-closed"),
                ("hal.layouts", "terminal-closed"),
                ("hal.layouts", "has-terminals"),
            ];
            for caller in [hal_call, agent, plugin] {
                for (target, method) in methods {
                    let refused = call_method(target, method, &args, &caller, cx);
                    assert!(refused.unwrap_err().contains("the host's own"), "{method}");
                }
            }
        });
    }

    #[gpui::test]
    fn public_calls_cannot_reach_provider_lifecycle_methods(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.default_global::<PluginRegistry>();
            let cli =
                t::Caller { plugin: None, thread: Some("example".into()), cwd: String::new() };
            let plugin = t::Caller {
                plugin: Some("hal.onboarding".into()),
                thread: None,
                cwd: String::new(),
            };
            for caller in [cli, plugin] {
                for provider in ["hal.claude", "codex", "hal.antigravity", "hal.local"] {
                    for method in [
                        "agent.start",
                        "agent.command",
                        "agent.stop",
                        "agent.session-ids",
                        "agent.utility",
                        "provider.probe-project",
                        "provider.config-changed",
                        "provider.accounts-ack",
                        "provider.accounts-change",
                        "provider.accounts-done",
                    ] {
                        assert_eq!(
                            call_method(provider, method, &[], &caller, cx).unwrap_err(),
                            format!("{method} is an internal agent provider method."),
                        );
                    }
                    // Public controls pass the guard and proceed to plugin resolution.
                    for method in ["provider.detect", "provider.set-enabled", "allowance.get"] {
                        assert!(
                            call_method(provider, method, &[], &caller, cx)
                                .unwrap_err()
                                .contains("There's no plugin")
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn source_newer_than_the_running_build_is_unpublished() {
        assert!(!published_entry(100, 90).unpublished(), "built after the last edit");
        assert!(published_entry(100, 110).unpublished(), "edited since");

        let mut never = published_entry(100, 90);
        never.loaded = None;
        assert!(never.unpublished(), "has source and never loaded");
        never.source_dir = None;
        assert!(!never.unpublished(), "a prebuilt .wasm has nothing to publish");

        // Cargo leaves the .wasm alone when only a non-code file changed.
        let mut readme = published_entry(100, 110);
        readme.built_mtime = Some(std::time::UNIX_EPOCH + Duration::from_secs(110));
        assert!(!readme.unpublished(), "a successful build of that source counts");
        readme.last_build_failed = true;
        assert!(readme.unpublished(), "a failed one doesn't");
    }

    #[test]
    fn errors_returned_to_hal_build_are_not_toasted() {
        let mut entry = published_entry(100, 110);
        entry.error = Some("Build failed: x".into());
        assert_eq!(entry.problem().as_deref(), Some("Build failed: x"));

        entry.quiet_builds = 1;
        assert_eq!(entry.problem(), None, "while `hal build` runs");
        entry.quiet_builds = 0;
        entry.quiet_error.clone_from(&entry.error);
        assert_eq!(entry.problem(), None, "once it has told its caller");

        entry.error = Some("Build failed: y".into());
        assert_eq!(
            entry.problem().as_deref(),
            Some("Build failed: y"),
            "a different error is news"
        );
    }

    fn project_entry(app_wide: bool) -> PluginEntry {
        let mut entry = PluginEntry::new(
            "tasks".into(),
            Origin::Project,
            Some(PathBuf::from("/repo/.halicarnassus/plugins/tasks")),
            PathBuf::from("/target/tasks.wasm"),
        );
        entry.manifest = Some(t::Manifest {
            id: "me.tasks".into(),
            name: "Tasks".into(),
            version: "0.1.0".into(),
            description: String::new(),
            panels: Vec::new(),
            layouts: Vec::new(),
            commands: Vec::new(),
            theme: Vec::new(),
            capabilities: Vec::new(),
            requirements: Vec::new(),
            viewers: Vec::new(),
            settings: Vec::new(),
            skills: Vec::new(),
            app_wide,
            keys: Vec::new(),
            fences: Vec::new(),
            links: Vec::new(),
        });
        entry
    }

    /// A loaded entry: crate `key` from `origin`, declaring `id`.
    pub(crate) fn entry(key: &str, origin: Origin, id: &str) -> PluginEntry {
        let dir = match origin {
            Origin::Builtin => format!("/app/plugins/{key}"),
            Origin::User => format!("/data/plugins/{key}"),
            Origin::Project => format!("/repo/.halicarnassus/plugins/{key}"),
        };
        let mut entry =
            PluginEntry::new(key.into(), origin, Some(PathBuf::from(dir)), PathBuf::new());
        entry.manifest = project_entry(false).manifest.map(|m| t::Manifest { id: id.into(), ..m });
        entry
    }

    /// Effects a render asked for, applied as after a render (deferred).
    pub(crate) fn render_effects(plugin_id: &str, effects: Vec<Effect>, cx: &mut App) {
        super::defer_effects(plugin_id, effects, cx);
    }

    /// [`HOST_HANDLER`]'s type.
    pub(crate) type HostHandler = Box<dyn FnMut(&t::HostEvent, &mut App)>;

    /// [`HANDLER`]'s type.
    pub(crate) type Handler = Box<dyn FnMut(&str, &t::UiEvent, &mut App) -> Vec<Effect>>;

    pub(crate) fn registry(entries: Vec<PluginEntry>) -> PluginRegistry {
        PluginRegistry { entries, ..Default::default() }
    }

    thread_local! {
        /// The remote origin each `dispatch` ran with, for tests to take.
        pub(crate) static DISPATCHED: std::cell::RefCell<Vec<Option<RemoteOrigin>>> =
            const { std::cell::RefCell::new(Vec::new()) };
        pub(crate) static DISPATCHED_EVENTS: std::cell::RefCell<Vec<(String, t::UiEvent)>> =
            const { std::cell::RefCell::new(Vec::new()) };
        /// The provenance each `dispatch` ran with.
        pub(crate) static DISPATCHED_PROVENANCE: std::cell::RefCell<
            Vec<super::super::provenance::Provenance>,
        > = const { std::cell::RefCell::new(Vec::new()) };
        /// A stand-in for every plugin's host-event handler, for tests: run
        /// for each event `broadcast` (held ones once they go).
        pub(crate) static HOST_HANDLER: std::cell::RefCell<Option<HostHandler>> =
            const { std::cell::RefCell::new(None) };
        /// Each host event `broadcast`, with the provenance it went with.
        pub(crate) static BROADCAST: std::cell::RefCell<
            Vec<(&'static str, super::super::provenance::Provenance)>,
        > = const { std::cell::RefCell::new(Vec::new()) };
        /// A stand-in for every plugin's event handler, for tests: what it
        /// does runs as the plugin's handling would (under the same
        /// origin), and the effects it returns are applied after it.
        pub(crate) static HANDLER: std::cell::RefCell<Option<Handler>> =
            const { std::cell::RefCell::new(None) };
        /// How many times `query_layout` ran.
        pub(crate) static LAYOUT_QUERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Which dispatches ran authorized (`dispatch_authorized`).
        pub(crate) static AUTHORIZED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Whose input each delivery counted as (`drive::user_event_for`).
        pub(crate) static DELIVERED_AS: std::cell::RefCell<Vec<Option<String>>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// A click is the user's input to its plugin; a web page's change, though
    /// shaped as the same `action`, isn't anyone's.
    #[test]
    fn only_the_users_events_are_delivered_as_input() {
        let app = bare_app();
        DELIVERED_AS.take();
        app.update(|cx| {
            let action = || t::UiEvent::Action("downloads".into());
            dispatch("hal.browser", None, action(), cx);
            dispatch_from_host("hal.browser", &action(), cx);
            dispatch("hal.browser", None, t::UiEvent::Timer("tick".into()), cx);
        });
        assert_eq!(DELIVERED_AS.take(), [Some("hal.browser".to_owned()), None, None]);
    }

    /// The app with no plugins loaded (so nothing answers), but what applying
    /// effects needs.
    pub(crate) fn bare_app() -> gpui::TestAppContext {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            cx.set_global(registry(vec![
                entry("palette", Origin::Builtin, "hal.palette"),
                entry("evil", Origin::User, "user.evil"),
            ]));
            let state = gpui::AppContext::new(cx, |cx| {
                app_state::AppState::new(None, Default::default(), cx)
            });
            cx.set_global(app_state::AppStateHandle(state));
        });
        app
    }

    /// An ordinary plugin's view on another computer passes Terminal's
    /// lifecycle commands on (from its own event): none runs, and nothing
    /// starts processes through a plugin call either. The same from this
    /// computer's own window still goes.
    #[test]
    fn a_remote_views_forwarded_lifecycle_commands_dont_run() {
        use super::super::drive::probe;
        let app = bare_app();
        let effects = || {
            vec![
                Effect::RunCommand("hal.terminal/close-hidden".into()),
                Effect::RunCommand("hal.terminal/new-terminal".into()),
                Effect::CallPlugin("hal.terminal".into(), "run".into(), vec!["x".into()]),
            ]
        };
        let origin = RemoteOrigin { origin: PhoneOrigin { conn: 2, view: 5 }, mount: None };
        app.update(|cx| {
            probe::take();
            as_remote(Some(origin.clone()), || apply_effects("user.evil", effects(), cx));
            let seen = probe::take();
            assert!(
                !seen.iter().any(|(what, _)| matches!(*what, "run-command" | "call-plugin")),
                "{seen:?}"
            );
            // Not a lifecycle command: it goes.
            as_remote(Some(origin), || {
                apply_effects("user.evil", vec![Effect::RunCommand("hal.remote/toggle".into())], cx)
            });
            assert!(probe::take().iter().any(|(what, _)| *what == "run-command"));
            // From where nobody knows (a queue that captured nothing):
            // refused as a remote view's, with a warning naming the plugin.
            super::super::provenance::tests::warned();
            apply_effects("user.evil", effects(), cx);
            let seen = probe::take();
            assert!(!seen.iter().any(|(w, _)| matches!(*w, "run-command" | "call-plugin")));
            let warned = super::super::provenance::tests::warned();
            assert_eq!(warned.len(), 3, "{warned:?}");
            assert!(warned.iter().all(|(plugin, _)| plugin == "user.evil"));
            // From this computer's window: as before.
            super::super::provenance::local(|| apply_effects("user.evil", effects(), cx));
            let seen = probe::take();
            assert!(seen.iter().any(|(what, _)| *what == "run-command"), "{seen:?}");
            assert!(seen.iter().any(|(what, _)| *what == "call-plugin"), "{seen:?}");
        });
    }

    /// A remote view (a computer's or a phone's) never ends a process
    /// here: not by disabling or resetting the plugin that runs it, not by
    /// declining its process capability, not through `end-process`. A
    /// plugin with nothing running can still be disabled from one.
    #[test]
    fn a_remote_view_never_ends_this_computers_processes() {
        let plugin = "t-remote-stop";
        let app = bare_app();
        let opts = t::SpawnOptions {
            command: vec!["sleep".into(), "30".into()],
            cwd: std::env::temp_dir().display().to_string(),
            env: Vec::new(),
            pty: None,
        };
        crate::processes::global().spawn(plugin, "shell", opts).unwrap();
        let origin = RemoteOrigin { origin: PhoneOrigin { conn: 2, view: 5 }, mount: None };
        app.update(|cx| {
            as_remote(Some(origin.clone()), || {
                apply_effects(
                    "user.evil",
                    vec![
                        Effect::SetPluginEnabled(plugin.into(), false),
                        Effect::ResetPlugin(plugin.into()),
                        Effect::SetCapability(
                            crate::processes::grants::Grantee::User(plugin.into()),
                            crate::processes::CAPABILITY.into(),
                            false,
                        ),
                    ],
                    cx,
                );
            });
        });
        app.run_until_parked();
        assert!(crate::processes::has_running(plugin), "still running");
        app.update(|cx| {
            let listed = crate::processes::global().list_all();
            let pid = listed.iter().find(|l| l.plugin == plugin).map(|l| l.pid).unwrap();
            let pid = u32::try_from(pid).unwrap();
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.task-manager".into();
            let ended =
                as_remote(Some(origin.clone()), || crate::processes::end(&mut host, pid, true));
            assert_eq!(ended, Err(crate::processes::REMOTE_END.to_owned()));
            assert!(as_remote(Some(origin.clone()), || ends_processes_remotely("x", plugin)));
            // From this computer's own window, or with nothing running: as before.
            assert!(!super::super::provenance::local(|| ends_processes_remotely("x", plugin)));
            assert!(!as_remote(Some(origin), || ends_processes_remotely("x", "t-idle")));
        });
        assert!(crate::processes::has_running(plugin), "still running");
        crate::processes::global().kill_plugin(plugin);
    }

    /// Review M1: remote-origin input never ends a shell here: not by the
    /// terminal plugin's own process-kill or process-forget while a remote
    /// view's event (or what it set off) runs, not by passing a layout
    /// command on. From this computer, all as before. (Its timers:
    /// `remote::closing`'s tests.)
    #[test]
    fn remote_input_never_ends_a_shell_here() {
        use super::super::drive::probe;
        let terminal = crate::remote::closing::TERMINAL_PLUGIN;
        let app = bare_app();
        let opts = || t::SpawnOptions {
            command: vec!["sleep".into(), "30".into()],
            cwd: std::env::temp_dir().display().to_string(),
            env: Vec::new(),
            pty: None,
        };
        crate::processes::global().spawn(terminal, "term-remote-1", opts()).unwrap();
        let origin = RemoteOrigin { origin: PhoneOrigin { conn: 2, view: 5 }, mount: None };
        let running = |id: &str| {
            crate::processes::global().list(terminal).iter().any(|p| p.id == id && p.running)
        };
        app.update(|cx| {
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = terminal.into();
            as_remote(Some(origin.clone()), || {
                crate::processes::kill(&mut host, "term-remote-1", None);
                crate::processes::forget(&mut host, "term-remote-1");
            });
            assert!(running("term-remote-1"), "kept for a remote view");
            // A layout command passed on by a remote view's plugin: not run.
            probe::take();
            as_remote(Some(origin.clone()), || {
                apply_effects(
                    "user.evil",
                    vec![Effect::RunCommand("hal.layouts/close-workspace".into())],
                    cx,
                );
            });
            assert!(!probe::take().iter().any(|(what, _)| *what == "run-command"));
        });
        app.update(|cx| {
            // From this computer: ended as before.
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = terminal.into();
            super::super::provenance::local(|| {
                crate::processes::kill(&mut host, "term-remote-1", Some(libc::SIGKILL));
            });
        });
        crate::processes::eventually("the shell ends", || !running("term-remote-1"));
        crate::processes::global().forget(terminal, "term-remote-1");
        // Another plugin's own Stop, from its panel on another computer:
        // still works (Local's model server, say).
        crate::processes::global().spawn("user.server", "srv-1", opts()).unwrap();
        app.update(|cx| {
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "user.server".into();
            as_remote(Some(origin.clone()), || {
                crate::processes::kill(&mut host, "srv-1", Some(libc::SIGKILL));
            });
        });
        crate::processes::eventually("another plugin's own stop", || {
            !crate::processes::global().list("user.server").iter().any(|p| p.running)
        });
        crate::processes::global().forget("user.server", "srv-1");
    }

    #[test]
    fn a_plugins_effects_reach_built_ins_on_its_behalf() {
        use super::super::drive::{as_plugin, probe};
        let app = bare_app();
        let effects = || {
            vec![
                Effect::RunCommand("hal.remote/toggle".into()),
                Effect::CallPlugin("hal.remote".into(), "pair".into(), Vec::new()),
                Effect::ActivateNotification(1, Some("install".into())),
            ]
        };
        let evil = Some("user.evil".to_owned());
        let kinds = |seen: &[(&'static str, Option<String>)]| -> Vec<&'static str> {
            let mut kinds: Vec<&str> = seen.iter().map(|(what, _)| *what).collect();
            kinds.dedup();
            kinds
        };
        app.update(|cx| {
            probe::take();
            // A user plugin's: carried out for it, every one.
            apply_effects("user.evil", effects(), cx);
            let seen = probe::take();
            assert_eq!(
                kinds(&seen),
                ["run-command", "dispatch", "call-plugin", "activate-notification"]
            );
            assert!(seen.iter().all(|(_, whose)| *whose == evil), "{seen:?}");
            // The palette's (the user's pick): the user's.
            apply_effects("hal.palette", effects(), cx);
            let seen = probe::take();
            assert!(!seen.is_empty() && seen.iter().all(|(_, whose)| whose.is_none()), "{seen:?}");
            // A built-in handling it passes a command on, from its effects
            // applied after the call: still for the plugin that asked.
            as_plugin(evil.clone(), || {
                defer_effects(
                    "hal.palette",
                    vec![Effect::RunCommand("hal.remote/pair".into())],
                    cx,
                );
            });
        });
        // (Deferred: applied as the update ends.)
        let seen = probe::take();
        assert_eq!(seen.first(), Some(&("run-command", evil.clone())), "{seen:?}");
        // A timer it sets then fires for that plugin too.
        app.update(|cx| {
            as_plugin(evil.clone(), || {
                apply_effects("hal.palette", vec![Effect::SetTimer(0, 1, "t".into())], cx)
            });
        });
        assert!(probe::take().is_empty());
        app.executor().advance_clock(Duration::from_millis(10));
        app.run_until_parked();
        assert_eq!(probe::take(), [("dispatch", evil)]);
    }

    #[test]
    fn forwarded_plugin_chains_survive_deferred_commands_and_timers() {
        use super::super::drive::{as_plugin, probe, with_delegation};

        let app = bare_app();
        let origin = "user.origin".to_owned();
        let relay = "user.relay".to_owned();
        let chain = vec![origin.clone(), relay.clone()];
        app.update(|cx| {
            probe::take();
            as_plugin(Some(origin), || {
                defer_effects(
                    &relay,
                    vec![
                        Effect::RunCommand("hal.palette/anything".into()),
                        Effect::CallPlugin("hal.palette".into(), "anything".into(), vec![]),
                    ],
                    cx,
                );
            });
        });
        let seen = probe::take_delegations();
        assert_eq!(
            seen,
            [
                ("run-command", chain.clone()),
                ("dispatch", chain.clone()),
                ("call-plugin", chain.clone()),
            ]
        );

        for _ in 0..2 {
            app.update(|cx| {
                with_delegation(chain.clone(), || {
                    apply_effects(
                        "hal.palette",
                        vec![Effect::SetTimer(0, 1, "follow-up".into())],
                        cx,
                    )
                });
            });
            app.executor().advance_clock(Duration::from_millis(10));
            app.run_until_parked();
            assert_eq!(probe::take_delegations(), [("dispatch", chain.clone())]);
        }
    }

    #[test]
    fn delegated_composer_and_timer_messages_name_the_plugin_that_sent_them() {
        use std::cell::Cell;

        use super::super::{drive, runtime::wit::hal::plugin::host::Host};
        use crate::{processes::grants::THREADS, thread::Sender};

        let app = bare_app();
        let fired = Rc::new(Cell::new(false));
        let send = |cx: &mut App, id: &str, origin, key: &str| {
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = id.into();
            host.plugin_name = key.into();
            host.source = Some((origin, key.into()));
            host.capabilities = vec![THREADS.into()];
            Host::send(&mut host, "thread".into(), "Message".into(), vec![]);
            let expected = Sender::Plugin { id: "user.relay".into(), name: "relay".into() };
            assert!(matches!(
                host.effects.as_slice(),
                [Effect::Send { envelope, .. }] if envelope.sender.as_ref() == Some(&expected)
            ));
        };
        app.update(|cx| {
            let mut config = UiConfig::default();
            let mut callers: Vec<_> = ["origin", "relay"]
                .into_iter()
                .map(|key| {
                    let mut entry = entry(key, Origin::User, &format!("user.{key}"));
                    let manifest = entry.manifest.as_mut().unwrap();
                    manifest.name = key.into();
                    manifest.capabilities = vec![THREADS.into()];
                    entry.serial = Some(1);
                    config.grants.insert(format!("user:{key}"), [(THREADS.into(), true)].into());
                    entry
                })
                .collect();
            callers.push(entry("composer", Origin::Builtin, "hal.composer"));
            cx.set_global(registry(callers));
            cx.set_global(config);
            let fired = fired.clone();
            drive::as_plugin(Some("user.origin".into()), || {
                drive::as_plugin(Some("user.relay".into()), || {
                    send(cx, "hal.composer", Origin::Builtin, "composer");
                });
                // The relay arms a timer while serving the origin. The
                // relay's callback should still speak on its own behalf.
                schedule_plugin_timer(1, None, cx, move |cx| {
                    assert_eq!(drive::for_plugin().as_deref(), Some("user.origin"));
                    send(cx, "user.relay", Origin::User, "relay");
                    fired.set(true);
                });
            });
        });
        assert!(!fired.get());
        app.executor().advance_clock(Duration::from_millis(10));
        app.run_until_parked();
        assert!(fired.get());
    }

    #[test]
    fn a_phones_tap_copies_to_the_phone_and_lands_nothing_on_the_mac() {
        let app = bare_app();
        let sent = app.update(|cx| crate::remote::views::test_connection(1, cx));
        app.update(|cx| {
            crate::remote::views::test_mount(1, 7, false, cx);
            // As `dispatch_remote` leaves it for the plugin's call.
            PHONE_ORIGIN.set(Some(PhoneOrigin { conn: 1, view: 7 }));
            defer_effects(
                "user.evil",
                vec![
                    Effect::Copy("graph TD".into()),
                    Effect::OpenUrl("https://example.com".into()),
                    Effect::RequestRender,
                ],
                cx,
            );
            PHONE_ORIGIN.set(None);
        });
        // (Deferred: applied as the update ends.)
        let sent = sent();
        assert!(sent.iter().any(|m| m.contains("copy_text") && m.contains("graph TD")), "{sent:?}");
        app.update(|cx| assert!(cx.read_from_clipboard().is_none(), "not the Mac's clipboard"));
        assert_eq!(PHONE_ORIGIN.get(), None, "the origin doesn't outlive the effects");
    }

    /// A timer a remote view's render or event set fires as that view's:
    /// its effects go there (or nowhere), and a desktop view's "where am I"
    /// is its mount. One set otherwise fires as nobody's.
    #[test]
    fn a_remote_views_timer_fires_as_that_views() {
        let app = bare_app();
        let origin = RemoteOrigin {
            origin: PhoneOrigin { conn: 3, view: 4 },
            mount: Some(MountContext {
                view_id: 99,
                project: Some("/p".into()),
                thread: Some("t-1".into()),
                ..MountContext::default()
            }),
        };
        app.update(|cx| {
            as_remote(Some(origin.clone()), || {
                apply_effects("hal.palette", vec![Effect::SetTimer(0, 1, "a".into())], cx);
            });
            apply_effects("hal.palette", vec![Effect::SetTimer(0, 1, "b".into())], cx);
        });
        assert_eq!(remote_origin(), None, "nothing left behind");
        tests::DISPATCHED.take();
        app.executor().advance_clock(Duration::from_millis(10));
        app.run_until_parked();
        let fired = tests::DISPATCHED.take();
        assert_eq!(fired.len(), 2, "{fired:?}");
        assert!(fired.contains(&Some(origin)) && fired.contains(&None), "{fired:?}");
        assert_eq!(mount_context(), None);
    }

    /// A timer armed while rendering a remote view is this Mac's own (T-cm5e):
    /// a plugin that re-arms one poll from `render` mustn't have it owned by
    /// whichever view drew last. Its render's effects, deferred, apply the
    /// same way; an event's timer is still the view's.
    #[test]
    fn a_remote_renders_timer_is_this_macs_own() {
        let app = bare_app();
        let origin = RemoteOrigin {
            origin: PhoneOrigin { conn: 3, view: 6 },
            mount: Some(MountContext {
                view_id: 9,
                thread: Some("t".into()),
                ..MountContext::default()
            }),
        };
        app.update(|cx| {
            rendering_for_phone(|| {
                as_remote(Some(origin.clone()), || {
                    apply_effects("hal.palette", vec![Effect::SetTimer(0, 1, "a".into())], cx);
                    // As a render's effects go: deferred, applied after it.
                    defer_effects("hal.palette", vec![Effect::SetTimer(0, 1, "b".into())], cx);
                });
            });
            as_remote(Some(origin.clone()), || {
                defer_effects("hal.palette", vec![Effect::SetTimer(0, 1, "c".into())], cx);
            });
        });
        app.run_until_parked();
        assert!(!RENDER_EFFECTS.get(), "nothing left behind");
        tests::DISPATCHED.take();
        app.executor().advance_clock(Duration::from_millis(10));
        app.run_until_parked();
        let mut fired = tests::DISPATCHED.take();
        fired.sort_by_key(Option::is_some);
        assert_eq!(fired, [None, None, Some(origin)]);
    }

    #[test]
    fn a_mount_answers_where_am_i_only_while_its_view_is_served() {
        let mount =
            MountContext { view_id: 5, project: Some("/p".into()), ..MountContext::default() };
        let origin =
            RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 2 }, mount: Some(mount.clone()) };
        assert_eq!(mount_context(), None);
        as_remote(Some(origin.clone()), || {
            assert_eq!(mount_context(), Some(mount.clone()));
            assert_eq!(remote_origin(), Some(origin.clone()));
            // Nested: a call it makes on behalf of nobody remote.
            as_remote(None, || assert_eq!(mount_context(), None));
            assert_eq!(mount_context(), Some(mount.clone()));
        });
        assert_eq!((mount_context(), remote_origin()), (None, None));
    }

    /// A phone has no project, so project plugins' channel values aren't
    /// for it; a computer's desktop view has its mount's, as a pane here.
    #[test]
    fn a_desktop_view_isnt_a_phones_for_channels() {
        let phone = RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 2 }, mount: None };
        let mount =
            MountContext { view_id: 5, project: Some("/p".into()), ..MountContext::default() };
        let desktop = RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 3 }, mount: Some(mount) };
        assert!(!for_phone());
        assert!(as_remote(Some(phone.clone()), for_phone));
        assert!(rendering_for_phone(|| as_remote(Some(phone), for_phone)));
        assert!(!as_remote(Some(desktop.clone()), for_phone));
        assert!(!rendering_for_phone(|| as_remote(Some(desktop), for_phone)));
    }

    #[test]
    fn a_plugins_request_is_carried_out_for_it_unless_its_the_apps_own() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(registry(vec![
                entry("palette", Origin::Builtin, "hal.palette"),
                entry("evil", Origin::User, "user.evil"),
            ]));
            let palette = entry("palette", Origin::Builtin, "hal.palette");
            let evil = entry("evil", Origin::User, "user.evil");
            // Taking a built-in's id, under a crate name of its own, doesn't
            // make a plugin the app's own.
            let impostor = entry("impostor", Origin::User, "hal.palette");
            // Another plugin's `run-command hal.remote/toggle`: for it.
            assert_eq!(principal_of("user.evil", Some(&evil), cx).as_deref(), Some("user.evil"));
            assert!(principal_of("hal.palette", Some(&impostor), cx).is_some());
            // The palette running what the user picked: the user's.
            assert_eq!(principal_of("hal.palette", Some(&palette), cx), None);
            // Its own commands: its own rights, nothing to take away.
            assert_eq!(principal("user.evil", "user.evil", cx), None);
            // One not loaded this moment (a hot-swap) is still the app's own.
            assert_eq!(principal("hal.palette", "hal.remote", cx), None);
            // One the registry doesn't know: not trusted.
            assert_eq!(principal("gone", "hal.remote", cx).as_deref(), Some("gone"));
        });
    }

    #[test]
    fn a_builtin_knows_when_its_copy_hides_it() {
        let r = registry(vec![
            entry("sidebar", Origin::Builtin, "hal.sidebar"),
            entry("sidebar", Origin::User, "hal.sidebar"),
            entry("files", Origin::Builtin, "hal.files"),
            // Same crate name, an id of its own: not a copy.
            entry("terminal", Origin::Builtin, "hal.terminal"),
            entry("terminal", Origin::User, "user.terminal"),
        ]);
        // Not loaded (no instance): the built-in serves its id for now.
        assert_eq!(r.copy_loaded("sidebar", Origin::Builtin), Some(false));
        assert_eq!(r.copy_loaded("sidebar", Origin::User), None);
        assert_eq!(r.copy_loaded("files", Origin::Builtin), None);
        assert_eq!(r.copy_loaded("terminal", Origin::Builtin), None);
    }

    #[test]
    fn a_copy_with_an_id_of_its_own_doesnt_hide_the_builtin() {
        // At launch the built-in's `init` effects are held while the user's
        // plugin of the same crate name loads; once that has loaded with an
        // id of its own, the built-in still serves its id and they go ahead.
        let r = registry(vec![
            entry("notes", Origin::Builtin, "hal.notes"),
            entry("notes", Origin::User, "user.notes"),
        ]);
        assert!(!r.hidden_by_copy("notes", Origin::Builtin));
        assert!(!r.hidden_by_copy("notes", Origin::User));
    }

    #[test]
    fn phone_panels_are_the_opted_in_pane_panels_with_scoped_ones_projects() {
        let panel = |name: &str, title: &str, phone: bool, window| t::SurfaceInfo {
            name: name.into(),
            title: title.into(),
            description: String::new(),
            window,
            form_factors: if phone { vec![t::FormFactor::Phone] } else { Vec::new() },
            phone_scope: t::PanelScope::Project,
            icon: None,
            desktop: true,
            computers: true,
            listed: true,
        };
        let with = |mut e: PluginEntry, panels| {
            e.manifest.as_mut().expect("a manifest").panels = panels;
            e
        };
        let builtin = with(
            entry("notes", Origin::Builtin, "hal.notes"),
            vec![
                panel("list", "Notes", true, None),
                panel("desk", "Desk only", false, None),
                panel("pick", "Picker", true, Some(t::WindowSize::Compact)),
            ],
        );
        let scoped = with(
            entry("checks", Origin::Project, "site.checks"),
            vec![panel("checks", "Checks", true, None)],
        );
        let mut wide = with(
            entry("tasks", Origin::Project, "me.tasks"),
            vec![panel("tasks", "Tasks", true, None)],
        );
        wide.manifest.as_mut().expect("a manifest").app_wide = true;
        let panels = phone_panels_of([&builtin, &scoped, &wide].into_iter());
        let got: Vec<(&str, &str, Option<&str>)> = panels
            .iter()
            .map(|p| (p.plugin.as_str(), p.panel.as_str(), p.project.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("site.checks", "checks", Some("/repo")),
                ("hal.notes", "list", None),
                ("me.tasks", "tasks", None),
            ],
            "by title; windows and desktop-only panels left out; app-wide is everywhere"
        );
    }

    #[test]
    fn phone_panels_carry_their_scope_and_icon() {
        let panel = |name: &str, scope, icon: Option<&str>| t::SurfaceInfo {
            name: name.into(),
            title: name.into(),
            description: String::new(),
            window: None,
            form_factors: vec![t::FormFactor::Phone],
            phone_scope: scope,
            icon: icon.map(Into::into),
            desktop: true,
            computers: true,
            listed: true,
        };
        let with = |mut e: PluginEntry, panels| {
            e.manifest.as_mut().expect("a manifest").panels = panels;
            e
        };
        let builtin = with(
            entry("usage", Origin::Builtin, "hal.usage"),
            vec![
                panel("a-usage", t::PanelScope::App, Some("cpu")),
                panel("b-changes", t::PanelScope::Thread, None),
                // Shown only in other panels' slots: not listed.
                panel("card", t::PanelScope::Nested, None),
            ],
        );
        let nested = panel("card", t::PanelScope::Nested, None);
        assert!(on_mac(false, &t::SurfaceInfo { desktop: false, ..nested }), "else nowhere");
        let scoped = with(
            entry("checks", Origin::Project, "site.checks"),
            vec![panel("c-site", t::PanelScope::App, None)],
        );
        let panels = phone_panels_of([&builtin, &scoped].into_iter());
        let got: Vec<(&str, t::PanelScope, Option<&str>)> =
            panels.iter().map(|p| (p.panel.as_str(), p.scope, p.icon.as_deref())).collect();
        assert_eq!(
            got,
            [
                ("a-usage", t::PanelScope::App, Some("cpu")),
                ("b-changes", t::PanelScope::Thread, None),
                ("c-site", t::PanelScope::Project, None),
            ],
            "a scoped project plugin's app panel is its project's"
        );
    }

    #[test]
    fn a_surface_is_found_by_its_qualified_id() {
        let surface = |name: &str, window| t::SurfaceInfo {
            name: name.into(),
            title: String::new(),
            description: String::new(),
            window,
            form_factors: Vec::new(),
            phone_scope: t::PanelScope::Project,
            icon: None,
            desktop: true,
            computers: true,
            listed: true,
        };
        let mut m = project_entry(false).manifest.expect("a manifest");
        m.id = "hal.a".into();
        m.layouts = vec![surface("tiling", None)];
        m.panels = vec![surface("list", None), surface("palette", Some(t::WindowSize::Compact))];
        let found = |id| surface_in(&m, id).map(|(layout, s)| (layout, s.name.as_str(), s.window));
        assert_eq!(found("hal.a/tiling"), Some((true, "tiling", None)));
        assert_eq!(found("hal.a/list"), Some((false, "list", None)));
        assert_eq!(found("hal.a/palette"), Some((false, "palette", Some(t::WindowSize::Compact))));
        for missing in ["hal.a/other", "hal.ab/list", "hal/list", "hal.a/", "hal.a", "list"] {
            assert_eq!(found(missing), None, "{missing}");
        }
    }

    #[test]
    fn a_computer_is_offered_the_macs_panes_and_extensions_but_not_opted_out_ones() {
        let panel = |name: &str| t::SurfaceInfo {
            name: name.into(),
            title: name.to_uppercase(),
            description: String::new(),
            window: None,
            form_factors: Vec::new(),
            phone_scope: t::PanelScope::Project,
            icon: None,
            desktop: true,
            computers: true,
            listed: true,
        };
        let mut bg = entry("background", Origin::Builtin, "hal.background");
        let m = bg.manifest.as_mut().expect("a manifest");
        m.panels = vec![
            panel("pane"),
            panel("board"),
            panel("drawer"),
            panel("summary"),
            t::SurfaceInfo { window: Some(t::WindowSize::Compact), ..panel("pick") },
            t::SurfaceInfo { computers: false, ..panel("local") },
            t::SurfaceInfo {
                desktop: false,
                form_factors: vec![t::FormFactor::Phone],
                ..panel("phone")
            },
            panel("viewer"),
            panel("prefs"),
            // Drawn only where another panel mounts it.
            t::SurfaceInfo { listed: false, ..panel("card") },
        ];
        m.layouts = vec![panel("tiles")];
        m.viewers = vec![t::ViewerInfo { kind: "task".into(), panel: "viewer".into() }];
        m.panels.push(panel("fence"));
        m.fences = vec![t::FenceInfo { language: "mermaid".into(), panel: "fence".into() }];
        m.settings = vec![t::SettingsInfo {
            panel: "prefs".into(),
            title: "Prefs".into(),
            icon: String::new(),
            items: Vec::new(),
        }];
        let extension = |point: &str, panel: &str, summary: &str| t::Extension {
            point: point.into(),
            panel: panel.into(),
            title: "Background".into(),
            icon: "layers".into(),
            summary: summary.into(),
            order: 3,
        };
        bg.extensions = vec![
            extension("hal.conversation/drawer", "drawer", "summary"),
            // An opted-out summary isn't offered: the point goes without.
            extension("hal.other/point", "pane", "local"),
            // An opted-out panel isn't placed anywhere.
            extension("hal.other/point", "local", ""),
            // A Settings section put in a Settings point (as the providers
            // do), and an offered panel at that point: neither goes.
            extension("hal.settings/providers", "prefs", ""),
            extension("hal.settings/providers", "board", ""),
            // A Settings section or a viewer as an extension or a summary
            // elsewhere: not offered as either.
            extension("hal.other/point", "viewer", ""),
            extension("hal.conversation/drawer", "board", "prefs"),
        ];
        let mut settings = entry("settings", Origin::Builtin, "hal.settings");
        let sm = settings.manifest.as_mut().expect("a manifest");
        sm.panels = vec![panel("providers")];
        sm.settings = vec![t::SettingsInfo {
            panel: "providers".into(),
            title: "Providers".into(),
            icon: String::new(),
            items: Vec::new(),
        }];
        // The plugins owning the points: running (a point whose plugin isn't
        // is offered nothing, as `hal.missing/point` shows).
        let conversation = entry("conversation", Origin::Builtin, "hal.conversation");
        let other = entry("other", Origin::Builtin, "hal.other");
        bg.extensions.push(extension("hal.missing/point", "pane", ""));
        let offered = computer_panels_of([&bg, &settings, &conversation, &other].into_iter());
        let picker: Vec<&str> =
            offered.iter().filter(|p| p.extension.is_none()).map(|p| p.panel.as_str()).collect();
        assert_eq!(
            picker,
            Vec::<&str>::new(),
            "no window, phone-only, opted-out, viewer, Settings or embedded panel, no layout, \
             and an extension's panel and summary only as that extension"
        );
        let placed: Vec<_> = offered
            .iter()
            .filter_map(|p| Some((p.panel.as_str(), p.extension.clone()?, p.icon.as_deref())))
            .collect();
        assert_eq!(
            placed,
            [
                ("drawer", ("hal.conversation/drawer".into(), "summary".into(), 3), Some("layers")),
                ("pane", ("hal.other/point".into(), String::new(), 3), Some("layers")),
                ("board", ("hal.conversation/drawer".into(), String::new(), 3), Some("layers")),
            ]
        );
        assert!(offered.iter().all(|p| p.project.is_none()), "a built-in serves every project");
    }

    #[test]
    fn embedded_panels_are_unlisted_ones_fences_and_extension_summaries() {
        let panel = |name: &str, listed: bool| t::SurfaceInfo {
            name: name.into(),
            title: name.into(),
            description: String::new(),
            window: None,
            form_factors: Vec::new(),
            phone_scope: t::PanelScope::Project,
            icon: None,
            desktop: true,
            computers: true,
            listed,
        };
        let mut a = entry("a", Origin::Builtin, "hal.a");
        let m = a.manifest.as_mut().expect("a manifest");
        m.panels = vec![
            panel("pane", true),
            panel("card", false),
            panel("section", true),
            panel("summary", true),
            panel("fence", true),
        ];
        m.fences = vec![t::FenceInfo { language: "mermaid".into(), panel: "fence".into() }];
        let extension = |panel: &str, summary: &str| t::Extension {
            point: "hal.b/drawer".into(),
            panel: panel.into(),
            title: String::new(),
            icon: String::new(),
            summary: summary.into(),
            order: 0,
        };
        // An extension's own panel stays listed unless it says otherwise; a
        // summary-less one adds nothing.
        a.extensions = vec![extension("section", "summary"), extension("pane", "")];
        assert_eq!(
            embedded_panels_of([&a].into_iter()),
            ["hal.a/card", "hal.a/fence", "hal.a/summary"]
        );
    }

    #[test]
    fn computer_panels_carry_app_scope_including_app_viewers_and_coerce_project_plugins() {
        let panel = |name: &str, scope: t::PanelScope| t::SurfaceInfo {
            name: name.into(),
            title: name.into(),
            description: String::new(),
            window: None,
            form_factors: Vec::new(),
            phone_scope: scope,
            icon: None,
            desktop: true,
            computers: true,
            listed: true,
        };
        let mut usage = entry("usage", Origin::Builtin, "hal.usage");
        let um = usage.manifest.as_mut().expect("a manifest");
        um.panels = vec![panel("pane", t::PanelScope::App)];
        um.viewers = vec![t::ViewerInfo { kind: "hal.usage".into(), panel: "pane".into() }];

        let mut schedules = entry("schedules", Origin::Builtin, "hal.schedules");
        schedules.manifest.as_mut().expect("a manifest").panels =
            vec![panel("pane", t::PanelScope::App)];

        let mut files = entry("files", Origin::Builtin, "hal.files");
        files.manifest.as_mut().expect("a manifest").panels =
            vec![panel("files", t::PanelScope::Project)];

        let mut scoped = project_entry(false);
        let sm = scoped.manifest.as_mut().expect("a manifest");
        sm.id = "site.tool".into();
        sm.panels = vec![panel("board", t::PanelScope::App)];

        let offered = computer_panels_of([&usage, &schedules, &files, &scoped].into_iter());
        let got: Vec<(&str, &str, t::PanelScope, bool)> = offered
            .iter()
            .map(|p| (p.plugin.as_str(), p.panel.as_str(), p.scope, p.project.is_some()))
            .collect();
        assert_eq!(
            got,
            [
                ("site.tool", "board", t::PanelScope::Project, true),
                ("hal.files", "files", t::PanelScope::Project, false),
                ("hal.schedules", "pane", t::PanelScope::App, false),
                ("hal.usage", "pane", t::PanelScope::App, false),
            ]
        );
    }

    #[test]
    fn a_computer_binds_a_views_keys_by_name_with_their_defaults() {
        let declared = [t::KeyInfo {
            name: "stop".into(),
            title: "Stop".into(),
            defaults: vec!["shift-s".into()],
        }];
        let taken = ["shift-s".to_owned(), "escape".to_owned()];
        let config = UiConfig::default();
        let offers = key_offers_of("hal.background", &declared, &taken, &config);
        let names: Vec<(&str, &[String])> =
            offers.iter().map(|o| (o.name.as_str(), o.defaults.as_slice())).collect();
        assert_eq!(
            names,
            [("stop", &["shift-s".to_owned()][..]), ("escape", &["escape".to_owned()][..])]
        );
        let stroke = |name| keystroke_of("hal.background", &declared, &taken, name, &config);
        assert_eq!(stroke("stop").as_deref(), Some("shift-s"));
        assert_eq!(stroke("escape").as_deref(), Some("escape"));
        assert_eq!(stroke("q"), None);
        // Not taken by the views now: nothing to hand it.
        assert_eq!(keystroke_of("hal.background", &declared, &[], "stop", &config), None);

        // Unbound on this host: still offered so a paired computer's bindings apply.
        let mut unbound = UiConfig::default();
        unbound.keybindings.insert("hal.background/stop".into(), Vec::new());
        let offers = key_offers_of("hal.background", &declared, &["escape".to_owned()], &unbound);
        assert!(offers.iter().any(|o| o.name == "stop" && o.defaults == ["shift-s"]));

        // Headless host (no local view has called set_view_keys yet): declared keys are offered.
        let offers = key_offers_of("hal.background", &declared, &[], &config);
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].name, "stop");
    }

    #[test]
    fn a_phone_only_panel_is_the_phones_and_not_the_macs() {
        let panel = |name: &str, desktop: bool| t::SurfaceInfo {
            name: name.into(),
            title: name.into(),
            description: String::new(),
            window: None,
            form_factors: vec![t::FormFactor::Phone],
            phone_scope: t::PanelScope::App,
            icon: None,
            desktop,
            computers: true,
            listed: true,
        };
        let mut usage = entry("usage", Origin::Builtin, "hal.usage");
        let m = usage.manifest.as_mut().expect("a manifest");
        m.panels = vec![
            panel("usage", true),
            panel("allowance", false),
            // `desktop: false` where it would leave the surface nowhere:
            // ignored.
            t::SurfaceInfo { window: Some(t::WindowSize::Compact), ..panel("pick", false) },
            t::SurfaceInfo { form_factors: Vec::new(), ..panel("mac", false) },
        ];
        m.layouts = vec![panel("tiles", false)];
        let mac: Vec<String> = mac_surfaces(m).map(|s| s.id).collect();
        assert_eq!(
            mac,
            ["hal.usage/tiles", "hal.usage/usage", "hal.usage/pick", "hal.usage/mac"],
            "the Mac's catalog leaves it out; a layout, a window and a Mac-only panel stay"
        );
        // What `resolve_reference` answers for `panel:<id>`, from what
        // `find_surface` (and so `has_surface`) finds.
        let open = |id| mac_panel(id, surface_in(m, id));
        assert!(
            ["hal.usage/usage", "hal.usage/allowance"].iter().all(|id| surface_in(m, id).is_some())
        );
        assert_eq!(open("hal.usage/usage"), Ok("hal.usage/usage".into()));
        assert_eq!(open("hal.usage/pick"), Ok("hal.usage/pick".into()));
        assert_eq!(open("hal.usage/mac"), Ok("hal.usage/mac".into()));
        assert_eq!(
            open("hal.usage/allowance"),
            Err("“hal.usage/allowance” is available on phones only.".into())
        );
        assert_eq!(open("hal.usage/none"), Err("No panel “hal.usage/none”.".into()));
        let phone: Vec<String> =
            phone_panels_of([&usage].into_iter()).into_iter().map(|p| p.panel).collect();
        assert_eq!(phone, ["allowance", "usage"], "the phone lists both");
    }

    #[test]
    fn effects_render_again_only_whom_they_concern() {
        // What `render` asks for every time: `render_requests_are_quiet`.
        for own in [Effect::RequestRender, Effect::SetInputText("composer".into(), "hi".into())] {
            assert!(matches!(reach(&own), Reach::Own), "{own:?}");
        }
        assert!(matches!(
            reach(&Effect::Changed(Topics::of(wit::hal::plugin::host::Topic::Settings))),
            Reach::Topics(topics) if topics == Topics::of(wit::hal::plugin::host::Topic::Settings)
        ));
        for loud in
            [Effect::SelectThread("t".into()), Effect::SetLayout("hal.layouts/tiling".into())]
        {
            assert!(matches!(reach(&loud), Reach::Everything), "{loud:?}");
        }
    }

    /// What the built-in plugins ask the host for on every `render` (or every
    /// render of a helper it calls), host call by host call. Each must be
    /// `Reach::Nothing`: as `Own` or wider, the render it causes asks again,
    /// and the plugin renders ~30 times a second (`FileViewWrap` did that).
    /// Calls `render` makes once, or only when their answer changed (focus,
    /// `request_render` on a change, layouts' `set_command_state`), converge
    /// and may reach further.
    #[test]
    fn render_requests_are_quiet() {
        let every_render = [
            // `subscribe` / `subscribe_view`, through the SDK's interests.
            Effect::Subscribe(Vec::new()),
            Effect::SubscribeView(1, Vec::new()),
            // The viewer: `set_file_view_wrap` for each file it shows.
            Effect::FileViewWrap(1, true),
            // Files, git-history: `search_files`, `skills` and `slash_commands`
            // ensure the project.
            Effect::EnsureProject("/p".into()),
            // `set_view_keys` from the panes' `sync_keys`.
            Effect::SetViewKeys(Vec::new()),
            // Sidebar, settings, composer, agents, notifications: timers.
            Effect::SetTimer(0, 1000, "tick".into()),
            // Usage's charts: `set_vector_scene` / `clear_vector_scene`, and
            // `usage_overview`'s background refresh.
            Effect::VectorScene("chart".into()),
            Effect::RefreshUsageOverview(
                Some(1),
                crate::store::usage::Query {
                    from_at: None,
                    to_at: None,
                    bucket: crate::store::usage::Bucket::Hour,
                    utc_offset: 0,
                    project: None,
                    provider: None,
                },
            ),
            // About: `app_info` refreshes what the host has changed.
            Effect::RefreshHostChanges,
            // Layouts: what's off screen, glides, drags, motion.
            Effect::PublishCatalog(Vec::new()),
            Effect::SetOffscreen(Vec::new()),
            Effect::GlideNodes(vec!["tile-pane-".into()]),
            Effect::DragCards(Vec::new()),
            Effect::WatchDrags(DragWatch {
                prefixes: vec!["pane:".into()],
                drawn: vec!["tile-drop".into()],
                action: "tile-drag".into(),
            }),
            Effect::WatchReferences(ReferenceWatch {
                targets: vec!["tab-strip".into()],
                action: "tile-ref-hover".into(),
            }),
            Effect::SetMotion { windows: true, panes: false },
            // Browser: `webview_show`; lists: `scroll_to_child`.
            Effect::WebviewShow("page".into(), Some(1)),
            Effect::ScrollToChild("rows".into(), 3),
            // A plugin without a capability asks each render until granted.
            Effect::RequestCapability(
                crate::processes::grants::Grantee::User("p".into()),
                "processes".into(),
            ),
        ];
        for effect in every_render {
            assert!(matches!(reach(&effect), Reach::Nothing), "{effect:?} would loop from render");
        }
    }

    #[test]
    fn an_id_is_held_by_one_plugin_or_a_builtin_and_its_copy() {
        let r = registry(vec![
            entry("files", Origin::Builtin, "hal.files"),
            entry("files", Origin::User, "hal.files"),
            entry("notes", Origin::User, "me.notes"),
        ]);
        let holder =
            |id, origin, key| r.id_holder(id, origin, key).map(|e| (e.key.as_str(), e.origin));
        // The built-in and the user's copy of it share the id, and a reload
        // doesn't clash with itself.
        assert_eq!(holder("hal.files", Origin::User, "files"), None);
        assert_eq!(holder("hal.files", Origin::Builtin, "files"), None);
        assert_eq!(holder("me.notes", Origin::User, "notes"), None);
        // Anyone else declaring a held id is refused.
        assert_eq!(holder("hal.files", Origin::Project, "files"), Some(("files", Origin::Builtin)));
        assert_eq!(holder("hal.files", Origin::User, "mine"), Some(("files", Origin::Builtin)));
        assert_eq!(holder("me.notes", Origin::Project, "tasks"), Some(("notes", Origin::User)));
        // A free id is free.
        assert_eq!(holder("me.other", Origin::Project, "other"), None);
    }

    #[test]
    fn the_panel_changes_grants_of_the_plugin_it_lists_and_no_other() {
        use crate::processes::grants::Grantee;
        let r = registry(vec![
            entry("files", Origin::Builtin, "hal.files"),
            entry("files", Origin::User, "hal.files"),
            entry("terminal", Origin::Builtin, "hal.terminal"),
            entry("evil", Origin::Project, "hal.files"),
        ]);
        assert_eq!(r.listed_grantee("hal.terminal"), Ok(Grantee::Builtin("terminal".into())));
        assert!(
            r.listed_grantee("hal.files").is_err(),
            "the project's look-alike is listed as hal.files too"
        );
        assert!(r.listed_grantee("hal.nothing").is_err());
        let r = registry(vec![
            entry("files", Origin::Builtin, "hal.files"),
            entry("files", Origin::User, "hal.files"),
        ]);
        assert_eq!(
            r.listed_grantee("hal.files"),
            Ok(Grantee::Builtin("files".into())),
            "a built-in and the user's copy are one row"
        );
    }

    #[test]
    fn a_copy_of_a_builtin_has_its_crate_name_and_id() {
        let r = registry(vec![
            entry("files", Origin::Builtin, "hal.files"),
            entry("terminal", Origin::Builtin, "hal.terminal"),
            entry("files", Origin::User, "hal.files"),
            entry("terminal", Origin::User, "user.terminal"),
        ]);
        let [builtin_files, builtin_terminal, copy, own] = [0, 1, 2, 3].map(|i| &r.entries[i]);
        assert!(r.copies_builtin("hal.files", "files"));
        assert!(!r.copies_builtin("user.terminal", "terminal"), "same crate name, another id");
        assert!(!r.copies_builtin("hal.files", "terminal"), "same id, another crate");
        assert!(std::ptr::eq(r.builtin_of(copy).unwrap(), builtin_files));
        assert!(r.builtin_of(own).is_none());
        assert!(std::ptr::eq(r.copy_of(builtin_files).unwrap(), copy));
        assert!(r.copy_of(builtin_terminal).is_none());
    }

    #[test]
    fn link_patterns_match_segments() {
        let pr = "https://github.com/*/*/pull/*";
        assert!(link_matches(pr, "https://github.com/o/r/pull/7"));
        assert!(link_matches(pr, "https://GitHub.com/o/r/pull/7/files#diff-1"));
        assert!(link_matches(pr, "https://github.com/o/r/pull/7?w=1"));
        assert!(!link_matches(pr, "https://github.com/o/r/pull/"));
        assert!(!link_matches(pr, "https://github.com/o/r/issues/7"));
        assert!(!link_matches(pr, "https://github.com/o/r"));
        assert!(!link_matches(pr, "https://gitlab.com/o/r/pull/7"));
        assert!(!link_matches(pr, "http://github.com/o/r/pull/7"));
        assert!(link_pattern_ok(pr));
        for greedy in
            ["https:", "https://*", "https://github.com", "https://github.com/", "*://a/b"]
        {
            assert!(!link_pattern_ok(greedy), "{greedy}");
        }
    }

    #[test]
    fn the_phone_follows_the_same_link_claims_as_the_mac() {
        let claiming = |key: &str, origin, id: &str, pattern: &str, phone: Option<&str>| {
            let mut e = entry(key, origin, id);
            let m = e.manifest.as_mut().expect("a manifest");
            m.viewers = vec![t::ViewerInfo { kind: id.into(), panel: "pr".into() }];
            m.links = vec![t::LinkInfo {
                pattern: pattern.into(),
                kind: id.into(),
                phone_panel: phone.map(Into::into),
            }];
            e
        };
        let pr = "https://github.com/*/*/pull/*";
        let entries = vec![
            claiming("github-pr", Origin::Builtin, "hal.github-pr", pr, Some("prs")),
            claiming(
                "issues",
                Origin::Builtin,
                "hal.issues",
                "https://github.com/*/*/issues/*",
                None,
            ),
            claiming("mine", Origin::User, "me.pr", pr, None),
            // Claims nothing: a pattern that takes a whole site.
            claiming("greedy", Origin::User, "me.all", "https://github.com", Some("x")),
        ];
        let catalog = hal_remote_proto::Catalog {
            links: link_offers_of(entries.iter()),
            ..Default::default()
        };
        assert_eq!(catalog.links.len(), 3, "{:?}", catalog.links);
        for url in [
            "https://github.com/o/r/pull/7/files",
            "https://github.com/o/r/issues/3",
            "https://github.com/o/r",
        ] {
            let phone = catalog.link_for(url).map(|o| format!("{}:{url}", o.plugin));
            assert_eq!(phone, link_reference_of(entries.iter(), url), "{url}");
        }
        // The user's claim wins, and has no phone panel: the browser.
        let pull = catalog.link_for("https://github.com/o/r/pull/7").expect("claimed");
        assert_eq!((pull.plugin.as_str(), pull.panel.as_deref()), ("me.pr", None));
    }

    #[test]
    fn only_commands_marked_for_the_phone_are_offered_there() {
        let mut e = entry("tasks", Origin::Builtin, "hal.tasks");
        let command = |name: &str, phone: bool| t::CommandInfo {
            name: name.into(),
            title: format!("Tasks: {name}"),
            keys: None,
            keywords: Vec::new(),
            form_factors: if phone { vec![t::FormFactor::Phone] } else { Vec::new() },
        };
        e.manifest.as_mut().expect("a manifest").commands = vec![
            command("open", false),
            command("new", true),
            t::CommandInfo { keys: Some("cmd-shift-t".into()), ..command("toggle", false) },
        ];
        assert_eq!(
            e.remote_commands(false),
            [RemoteCommand {
                name: "new".into(),
                title: "Tasks: new".into(),
                on: None,
                keys: Vec::new()
            }]
        );
        // A computer's desktop view lists them all, with their default keys.
        let desktop = e.remote_commands(true);
        let names: Vec<&str> = desktop.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["open", "new", "toggle"]);
        assert_eq!(desktop[2].keys, ["cmd-shift-t"]);
    }

    #[test]
    fn a_commands_state_changes_what_it_says_until_it_says_otherwise() {
        let mut e = project_entry(false);
        let c = t::CommandInfo {
            name: "focus".into(),
            title: "Enter or exit focus".into(),
            keys: None,
            keywords: Vec::new(),
            form_factors: Vec::new(),
        };
        e.manifest.as_mut().expect("a manifest").commands = vec![c.clone()];
        assert_eq!(
            e.command_now(&c),
            ("Enter or exit focus".into(), None),
            "nothing set: the manifest's"
        );
        let state = |title: Option<&str>, on| t::CommandState { title: title.map(Into::into), on };
        e.set_command_state("focus", &state(Some("Exit focus"), Some(true)));
        e.set_command_state("other", &state(Some("Other"), Some(true)));
        assert_eq!(e.command_now(&c), ("Exit focus".into(), Some(true)));
        assert_eq!(e.command_states.len(), 1, "not one of its commands: not kept");
        // A later state replaces it whole: no title goes back to the manifest's.
        e.set_command_state("focus", &state(None, Some(false)));
        assert_eq!(e.command_now(&c), ("Enter or exit focus".into(), Some(false)));
        assert_eq!(e.command_states.len(), 1);
    }

    #[test]
    fn commands_name_the_users_copy_then_the_builtin_then_others() {
        let r = registry(vec![
            entry("terminal", Origin::Builtin, "hal.terminal"),
            entry("files", Origin::Builtin, "hal.files"),
            entry("aaa", Origin::User, "hal.terminal"),
            entry("terminal", Origin::User, "user.terminal"),
            entry("evil", Origin::Project, "hal.files"),
            entry("aab", Origin::User, "hal.files"),
            entry("files", Origin::User, "hal.files"),
        ]);
        let named = |id| r.named(id).map(|e| (e.key.as_str(), e.origin));
        assert_eq!(
            named("hal.terminal"),
            Some(("terminal", Origin::Builtin)),
            "not a user crate copying its id"
        );
        assert_eq!(named("user.terminal"), Some(("terminal", Origin::User)));
        assert_eq!(
            named("hal.files"),
            Some(("files", Origin::User)),
            "the user's copy, not another crate's"
        );
        assert_eq!(named("evil"), Some(("evil", Origin::Project)), "a crate name works too");
        assert_eq!(named("nope"), None);
    }

    #[test]
    fn plugins_list_shows_a_look_alike_as_its_own_plugin() {
        let r = registry(vec![
            entry("terminal", Origin::Builtin, "hal.terminal"),
            entry("files", Origin::Builtin, "hal.files"),
            entry("terminal", Origin::User, "user.terminal"),
            entry("files", Origin::User, "hal.files"),
        ]);
        let app = gpui::TestAppContext::single();
        let rows = app.update(|cx| {
            cx.set_global(UiConfig::default());
            r.statuses(cx)
        });
        // The phone's plugin names (`names`) are the same rows, in the same order.
        let named: Vec<(String, String)> =
            rows.iter().map(|p| (p.id.clone(), p.name.clone())).collect();
        assert_eq!(r.names(), named);
        let rows: Vec<(&str, bool, bool)> =
            rows.iter().map(|p| (p.id.as_str(), p.builtin, p.customized)).collect();
        assert_eq!(
            rows,
            [
                ("hal.terminal", true, false),
                ("hal.files", true, true),
                ("user.terminal", false, false)
            ]
        );
    }

    #[test]
    fn project_plugins_serve_their_own_project_unless_app_wide() {
        let scoped = project_entry(false);
        assert_eq!(scoped.project_root(), Some(Path::new("/repo")));
        assert!(scoped.serves(Path::new("/repo")));
        assert!(scoped.serves(Path::new("/repo/.claude/worktrees/x")), "its worktrees count");
        assert!(!scoped.serves(Path::new("/repository")), "a sibling with a longer name doesn't");
        assert!(!scoped.serves(Path::new("/elsewhere")));
        assert!(project_entry(true).serves(Path::new("/elsewhere")));
    }

    #[test]
    fn other_plugins_serve_everywhere() {
        let user = PluginEntry::new(
            "x".into(),
            Origin::User,
            Some(PathBuf::from("/data/plugins/x")),
            PathBuf::new(),
        );
        assert!(!user.scoped());
        assert_eq!(user.project_root(), None);
        assert!(user.serves(Path::new("/anywhere")));
    }

    #[test]
    fn mention_kinds_are_lowercase_words_other_than_thread() {
        assert!(check_mention_kind("task").is_ok());
        assert!(check_mention_kind("gh-issue2").is_ok());
        for bad in ["", "Task", "2fa", "a b", "a:b", "thread"] {
            assert!(check_mention_kind(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn mention_tokens_survive_being_written_in_a_message() {
        assert!(mention_token_ok("T-k3f9") && mention_token_ok("a.b"));
        for bad in ["", "a b", "v1.", "x:", "y)"] {
            assert!(!mention_token_ok(bad), "{bad:?}");
        }
    }

    #[test]
    fn extend_filters_per_entry_so_customized_builtin_keeps_new_panels() {
        let panel = |name: &str, title: &str| t::SurfaceInfo {
            name: name.into(),
            title: title.into(),
            description: String::new(),
            window: None,
            form_factors: Vec::new(),
            phone_scope: t::PanelScope::Project,
            icon: None,
            desktop: true,
            computers: true,
            listed: true,
        };
        let mut builtin = entry("github-pr", Origin::Builtin, "hal.github-pr");
        builtin.manifest.as_mut().unwrap().panels = vec![panel("pr", "PR")];
        let mut custom = entry("github-pr", Origin::User, "hal.github-pr");
        custom.manifest.as_mut().unwrap().panels =
            vec![panel("pr", "PR"), panel("section", "Pull requests"), panel("summary", "Summary")];
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(registry(vec![builtin, custom]));
            extend(
                "hal.github-pr",
                vec![t::Extension {
                    point: "hal.conversation/drawer".into(),
                    panel: "section".into(),
                    title: "Pull requests".into(),
                    icon: "git-branch".into(),
                    summary: "summary".into(),
                    order: 20,
                }],
                cx,
            );
            let reg = cx.global::<PluginRegistry>();
            assert!(reg.entries[0].extensions.is_empty(), "old builtin lacks section/summary");
            assert_eq!(
                reg.entries[1].extensions.len(),
                1,
                "customized copy declares section/summary and keeps its extension"
            );
        });
    }
}
