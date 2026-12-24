//! The plugin views the app mounted on the Mac, the vector scenes their trees
//! name, the Mac's catalog and the app's theme: the phone's model over the
//! client's mount store ([`hal_remote_client::Mounts`]). The session owns
//! one and sends what it asks; [`RawViews::finish`] builds the apps' model
//! ([`crate::ui_tree`]) outside the lock.

use std::collections::HashMap;
use std::sync::Arc;

use hal_remote_client::mounts::{self, Gone, MountSpec, Mounts, Policy, TakenRows, TakenTree};
use hal_remote_proto::{self as proto, Request};

use crate::ui_tree::{self, Theme, TreeContext, UiRow, UiRows, UiScene, ViewUpdate};

/// Why a view went when the app was unpaired or moved to another Mac.
const FORGOTTEN: &str = "Disconnected from the computer";

/// A code block language a plugin on the Mac draws
/// ([`crate::Changes::catalog`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FenceClaim {
    pub language: String,
    /// The reference to mount: `panel:<plugin>/<panel>`.
    pub show: String,
}

/// Where a panel goes on the phone, so what it's mounted with
/// ([`crate::HalClient::mount_view`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PanelScope {
    /// The drawer's Panels section ([`crate::HalClient::app_panels`]),
    /// opened full screen: mount it with no project and no thread.
    App,
    /// Beside a conversation in a project
    /// ([`crate::HalClient::panels_for`]): mount it with that project.
    Project,
    /// Beside a conversation, after the project's: mount it with the
    /// thread and its project.
    Thread,
}

impl PanelScope {
    /// `None` for one the core doesn't know: it isn't listed.
    fn of(scope: proto::PanelScope) -> Option<Self> {
        match scope {
            proto::PanelScope::App => Some(Self::App),
            proto::PanelScope::Project => Some(Self::Project),
            proto::PanelScope::Thread => Some(Self::Thread),
            proto::PanelScope::Unknown => None,
        }
    }
}

/// A plugin panel the app may show ([`crate::HalClient::app_panels`],
/// [`crate::HalClient::panels_for`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct PanelInfo {
    /// The reference to mount: `panel:<plugin>/<panel>`.
    pub show: String,
    pub title: String,
    /// The plugin's id.
    pub plugin: String,
    /// The project it belongs to; none: every project's. Mount a project or
    /// thread panel with the project it's shown for either way.
    pub project: Option<String>,
    /// Where it goes, and what to mount it with.
    pub scope: PanelScope,
    /// A built-in icon's name to list it with ([`crate::HalClient::icon`]);
    /// none: the app's own fallback.
    pub icon: Option<String>,
    /// For a thread panel: the only threads it's for; none: every thread.
    #[uniffi(default = None)]
    pub threads: Option<Vec<String>>,
}

/// A web link's panel on the phone ([`crate::HalClient::link_panel`]): mount
/// `panel.show` with `props`, full screen, with a project when its scope is
/// [`PanelScope::Project`] (one it serves) and none for [`PanelScope::App`].
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LinkPanel {
    pub panel: PanelInfo,
    /// `{"link": "<the link>"}`.
    pub props: String,
}

/// A web page a tap on a view opened ([`crate::Changes::open_url`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct OpenUrl {
    pub url: String,
    /// The panel to open it in; none: the browser (nothing claims it, its
    /// claim has no phone panel, or the plugin asked for the browser).
    pub panel: Option<LinkPanel>,
}

impl PanelInfo {
    /// `None` for a scope the core doesn't know.
    fn of(p: &proto::PanelOffer) -> Option<Self> {
        Some(PanelInfo {
            show: p.reference(),
            title: p.title.clone(),
            plugin: p.plugin.clone(),
            project: p.project.clone(),
            scope: PanelScope::of(p.scope)?,
            icon: p.icon.clone(),
            threads: p.threads.clone(),
        })
    }
}

/// What the Mac's plugins offer the phone ([`crate::Changes::catalog`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, uniffi::Record)]
pub struct PhoneCatalog {
    /// Code block languages a plugin draws.
    pub fences: Vec<FenceClaim>,
    /// Panels with a phone layout, every scope's and project's: pick the
    /// drawer's with [`crate::HalClient::app_panels`] and a conversation's
    /// with [`crate::HalClient::panels_for`].
    pub panels: Vec<PanelInfo>,
}

/// A command a view's plugin offers ([`crate::HalClient::view_commands`]):
/// run it with [`crate::HalClient::run_view_command`].
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct UiCommand {
    pub name: String,
    pub title: String,
    /// For one that turns something on and off: whether it's on (a tick).
    pub on: Option<bool>,
}

/// A view's commands changed ([`crate::Changes::commands`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct UiCommands {
    pub view: u64,
    pub commands: Vec<UiCommand>,
}

/// What happened to a text input ([`crate::HalClient::view_input`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum InputEvent {
    /// Its text changed: report it debounced (about 300 ms after typing
    /// stops), not every keystroke.
    Changed,
    /// The keyboard's send key, or Enter in a single-line field.
    Submit,
    Focus,
    Blur,
}

impl From<InputEvent> for mounts::InputEvent {
    fn from(event: InputEvent) -> Self {
        match event {
            InputEvent::Changed => mounts::InputEvent::Changed,
            InputEvent::Submit => mounts::InputEvent::Submit,
            InputEvent::Focus => mounts::InputEvent::Focus,
            InputEvent::Blur => mounts::InputEvent::Blur,
        }
    }
}

/// The phone's views: the client's mount store
/// ([`hal_remote_client::Mounts`], mounting as a phone and keeping rows and
/// text across a reconnect), with the app's theme, the Mac's icons and what
/// a view asked to copy.
#[derive(Debug)]
pub(crate) struct Mounted {
    store: Mounts,
    copy_text: Option<String>,
    theme: Arc<Theme>,
    /// Icons the Mac sent, for the Mac version they came from.
    icons: HashMap<String, Option<Arc<proto::VectorScene>>>,
    icons_version: String,
}

impl Default for Mounted {
    fn default() -> Self {
        Mounted {
            store: Mounts::new(Policy::PHONE),
            copy_text: None,
            theme: Arc::default(),
            icons: HashMap::new(),
            icons_version: String::new(),
        }
    }
}

impl Mounted {
    // -----------------------------------------------------------------------
    // The app asks

    /// Mount a view; returns its handle and the request to send.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mount(
        &mut self,
        show: String,
        props: String,
        width: f32,
        height: f32,
        project: Option<String>,
        thread: Option<String>,
        slot: Option<proto::SlotOf>,
    ) -> (u64, Request) {
        self.store.mount(MountSpec { show, props, width, height, project, thread, slot })
    }

    /// `None` for a view that isn't mounted (or a size it has).
    pub(crate) fn resize(&mut self, view: u64, width: f32, height: f32) -> Option<Request> {
        self.store.resize(view, width, height)
    }

    pub(crate) fn unmount(&mut self, view: u64) -> Option<Request> {
        self.store.unmount(view)
    }

    /// `None` until the view has a tree to have drawn the action from.
    pub(crate) fn action(&self, view: u64, action: String) -> Option<Request> {
        self.store.action(view, action)
    }

    /// The phone's text input `input` of `view` did `event` with `text`
    /// (all of it) and the cursor at byte `cursor`: kept, and the request
    /// that tells the Mac. `None` for a view or input it doesn't have.
    pub(crate) fn input(
        &mut self,
        view: u64,
        input: String,
        text: String,
        cursor: u32,
        event: InputEvent,
    ) -> Option<Request> {
        self.store.input(view, input, text, cursor, event.into())
    }

    /// The rows of `view`'s list `list` from `start` (`count` of them) the
    /// core doesn't hold and hasn't asked for: the requests that ask.
    pub(crate) fn list_rows(
        &mut self,
        view: u64,
        list: &str,
        start: u32,
        count: u32,
    ) -> Vec<Request> {
        self.store.list_rows(view, list, start, count)
    }

    /// The commands `view`'s plugin offers now.
    pub(crate) fn commands(&self, view: u64) -> Vec<UiCommand> {
        self.store.commands(view).iter().map(UiCommand::of).collect()
    }

    /// `None` for a command the view doesn't offer.
    pub(crate) fn run_command(&self, view: u64, command: String) -> Option<Request> {
        self.store.run_command(view, command)
    }

    /// Every tree, row and scene is drawn again in the new colors.
    pub(crate) fn set_theme(&mut self, theme: Theme) {
        self.theme = Arc::new(theme);
        self.store.redraw_all();
    }

    pub(crate) fn theme(&self) -> Arc<Theme> {
        self.theme.clone()
    }

    /// The icon held for `name`: `Some(None)` when the Mac has none by it.
    pub(crate) fn icon(&self, name: &str) -> Option<Option<Arc<proto::VectorScene>>> {
        self.icons.get(name).cloned()
    }

    /// Not a plugin's own (`"<plugin id>/<name>"`): it changes with the
    /// plugin, and is the generic one while the plugin is still loading.
    pub(crate) fn keep_icon(&mut self, name: String, scene: Option<proto::VectorScene>) {
        if self.icons.len() < 512 && !name.contains('/') {
            self.icons.insert(name, scene.map(Arc::new));
        }
    }

    pub(crate) fn catalog(&self) -> Arc<proto::Catalog> {
        self.store.catalog()
    }

    /// The app-wide panels, in the catalog's order.
    pub(crate) fn app_panels(&self) -> Vec<PanelInfo> {
        self.store.catalog().app_panels().filter_map(PanelInfo::of).collect()
    }

    /// The panels beside a conversation in `project`: the project's (for
    /// every project and its own), then the thread panels, each in the
    /// catalog's order ([`proto::Catalog::conversation_panels`]).
    pub(crate) fn panels_for(&self, project: &str) -> Vec<PanelInfo> {
        self.store.catalog().conversation_panels(project).filter_map(PanelInfo::of).collect()
    }

    /// The panel a web link opens in on the phone, as the Mac's plugins
    /// claim it ([`proto::Catalog::link_panel`]); none: the browser.
    pub(crate) fn link_panel(&self, url: &str) -> Option<LinkPanel> {
        let catalog = self.store.catalog();
        let panel = PanelInfo::of(catalog.link_panel(url)?)?;
        let props = serde_json::json!({ "link": url }).to_string();
        Some(LinkPanel { panel, props })
    }

    // -----------------------------------------------------------------------
    // The Mac says

    /// A welcome: the views to mount again.
    pub(crate) fn welcome(
        &mut self,
        host_version: &str,
        catalog: Option<proto::Catalog>,
    ) -> Vec<Request> {
        if self.icons_version != host_version {
            self.icons.clear();
            self.icons_version = host_version.to_owned();
        }
        self.store.welcome(catalog).0
    }

    /// The catalog changed: the waiting views it offers now, to mount again.
    pub(crate) fn remount_offered(&mut self) -> Vec<(u64, Request)> {
        self.store.remount_offered()
    }

    /// Whether it changed.
    pub(crate) fn set_catalog(&mut self, catalog: proto::Catalog) -> bool {
        self.store.set_catalog(catalog)
    }

    /// Whether the app has anything new to take, and what to send the Mac
    /// (after a remount: the phone's text and the rows it holds).
    pub(crate) fn tree(
        &mut self,
        view: u64,
        rev: u64,
        plugin: String,
        nodes: Vec<proto::ViewNode>,
    ) -> (bool, Vec<Request>) {
        self.store.tree(view, rev, plugin, nodes)
    }

    /// The panels in `view`'s slots that its new tree shows again, to mount
    /// again.
    pub(crate) fn remount_shown(&mut self, view: u64) -> Vec<(u64, Request)> {
        self.store.remount_shown(view)
    }

    /// Rows of `view`'s list `list` arrived: whether the app has anything
    /// new to take.
    pub(crate) fn rows(&mut self, view: u64, list: String, rows: Vec<proto::ListRow>) -> bool {
        self.store.rows(view, list, rows)
    }

    /// The view's plugin offers these commands now.
    pub(crate) fn set_commands(&mut self, view: u64, commands: Vec<proto::ViewCommand>) -> bool {
        self.store.set_commands(view, commands)
    }

    pub(crate) fn scene(
        &mut self,
        plugin: String,
        name: String,
        version: u64,
        scene: proto::VectorScene,
    ) -> bool {
        self.store.scene(plugin, name, version, scene)
    }

    /// `not_offered`: the Mac doesn't offer it now, so it waits for a
    /// catalog that does ([`Mounted::remount_offered`]); else it's
    /// forgotten.
    pub(crate) fn view_gone(&mut self, view: u64, reason: String, not_offered: bool) -> bool {
        self.store.view_gone(view, reason, not_offered)
    }

    pub(crate) fn copy(&mut self, text: String) {
        self.copy_text = Some(text);
    }

    /// Unpaired, or another Mac: every view goes.
    pub(crate) fn forget(&mut self) {
        self.store.forget(FORGOTTEN);
        self.icons.clear();
    }

    // -----------------------------------------------------------------------
    // What the app sees

    pub(crate) fn take(&mut self) -> RawViews {
        let taken = self.store.take();
        let mut scenes: Vec<(String, Arc<proto::VectorScene>)> = (taken.scenes.into_iter())
            .map(|s| (ui_tree::scene_key(&s.plugin, &s.name, s.version), s.scene))
            .collect();
        scenes.sort_by(|a, b| a.0.cmp(&b.0));
        RawViews {
            trees: taken.trees,
            rows: taken.rows,
            commands: (taken.commands.into_iter())
                .map(|(view, commands)| UiCommands {
                    view,
                    commands: commands.iter().map(UiCommand::of).collect(),
                })
                .collect(),
            gone: taken.gone,
            scenes,
            theme: self.theme.clone(),
            copy_text: self.copy_text.take(),
            catalog: taken.catalog.map(|catalog| PhoneCatalog {
                fences: (catalog.fences.iter())
                    .map(|c| FenceClaim { language: c.language.clone(), show: c.reference() })
                    .collect(),
                panels: catalog.panels.iter().filter_map(PanelInfo::of).collect(),
            }),
        }
    }
}

impl UiCommand {
    fn of(c: &proto::ViewCommand) -> Self {
        UiCommand { name: c.name.clone(), title: c.title.clone(), on: c.on }
    }
}

#[cfg(test)]
impl Mounted {
    /// How many scenes it holds.
    pub(crate) fn held_scenes(&self) -> usize {
        self.store.held_scenes()
    }
}

/// What changed about views, not yet in the apps' model.
pub(crate) struct RawViews {
    trees: Vec<TakenTree>,
    rows: Vec<TakenRows>,
    pub(crate) commands: Vec<UiCommands>,
    gone: Vec<Gone>,
    scenes: Vec<(String, Arc<proto::VectorScene>)>,
    theme: Arc<Theme>,
    pub(crate) copy_text: Option<String>,
    pub(crate) catalog: Option<PhoneCatalog>,
}

impl RawViews {
    /// Fold the trees and rows and resolve the scenes: done unlocked.
    pub(crate) fn finish(self) -> (Vec<ViewUpdate>, Vec<UiRows>, Vec<UiScene>) {
        let theme = &*self.theme;
        let mut views: Vec<ViewUpdate> = (self.gone.into_iter())
            .map(|g| ViewUpdate::Gone { view: g.view, reason: g.reason, waiting: g.waiting })
            .collect();
        for t in self.trees {
            let version = |name: &str| t.versions.get(name).copied();
            let cx = TreeContext {
                plugin: &t.plugin,
                scene_version: &version,
                theme,
                inputs: &t.inputs,
            };
            views.push(ViewUpdate::Tree { tree: ui_tree::ui_tree(t.view, t.rev, &t.nodes, &cx) });
        }
        let no_inputs = HashMap::new();
        let rows = (self.rows.into_iter())
            .map(|r| {
                let version = |name: &str| r.versions.get(name).copied();
                let cx = TreeContext {
                    plugin: &r.plugin,
                    scene_version: &version,
                    theme,
                    inputs: &no_inputs,
                };
                let rows: Vec<UiRow> = r
                    .rows
                    .iter()
                    .map(|(key, nodes)| ui_tree::ui_row(key.clone(), nodes, &cx))
                    .collect();
                UiRows { view: r.view, list: r.list, rows }
            })
            .collect();
        let scenes = self
            .scenes
            .into_iter()
            .map(|(key, scene)| ui_tree::ui_scene(key, &scene, theme))
            .collect();
        (views, rows, scenes)
    }
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    /// A built-in icon (or a miss) is kept for the Mac's version; a
    /// plugin's own is asked for again, so a new build's shows.
    #[test]
    fn only_built_in_icons_are_kept() {
        let scene = proto::VectorScene {
            width: 24.,
            height: 24.,
            fit: proto::view::VectorFit::Contain,
            shapes: Vec::new(),
        };
        let mut mounted = Mounted::default();
        mounted.keep_icon("copy".into(), Some(scene.clone()));
        mounted.keep_icon("no-such".into(), None);
        mounted.keep_icon("hal.pi/pi".into(), Some(scene.clone()));
        mounted.keep_icon("hal.pi/gone".into(), None);
        assert_eq!(mounted.icon("copy"), Some(Some(Arc::new(scene))));
        assert_eq!(mounted.icon("no-such"), Some(None));
        assert_eq!(mounted.icon("hal.pi/pi"), None);
        assert_eq!(mounted.icon("hal.pi/gone"), None);
    }
}
