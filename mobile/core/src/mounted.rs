//! The plugin views the app mounted on the Mac, the vector scenes their trees
//! name, the Mac's catalog and the app's theme. The session owns one and
//! sends what it asks; [`RawViews::finish`] builds the apps' model
//! ([`crate::ui_tree`]) outside the lock.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use hal_remote_proto::{self as proto, Request};

use crate::ui_tree::{self, Theme, TreeContext, UiRow, UiRows, UiScene, ViewUpdate};

/// Why a view went when the app was unpaired or moved to another Mac.
const FORGOTTEN: &str = "Disconnected from the Mac";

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

#[derive(Debug)]
struct View {
    show: String,
    props: String,
    width: f32,
    height: f32,
    /// The project and thread it's shown for: sent again with each remount.
    project: Option<String>,
    thread: Option<String>,
    /// The slot of another view it fills, for a panel a panel mounts: it
    /// mounts with its parent, which stands in for the catalog.
    slot: Option<proto::SlotOf>,
    /// The Mac didn't offer it (refused as not offered, or its catalog
    /// dropped it): mounted again when a catalog offers it.
    waiting: bool,
    /// The last tree the Mac sent; kept across a reconnect until the next.
    tree: Option<Tree>,
    /// Its text inputs as the phone has them, by id.
    inputs: HashMap<String, LocalInput>,
    /// Its lists' rows the Mac sent, by list and key, and the keys asked
    /// for and not here yet.
    rows: HashMap<String, HashMap<String, Arc<Vec<proto::ViewNode>>>>,
    asked: HashSet<(String, String)>,
    /// Rows that arrived and the app hasn't taken, by list.
    rows_dirty: BTreeMap<String, BTreeSet<String>>,
    /// What its plugin offers to run from it.
    commands: Vec<UiCommand>,
    /// Mounted again (a reconnect): the Mac starts it afresh, so the
    /// phone's text and rows go to it again with its first tree.
    remounted: bool,
}

/// A text input as the phone has it.
#[derive(Debug, Default)]
struct LocalInput {
    text: String,
    /// The last edit sent (`Request::ViewInput`'s `seq`).
    seq: u64,
    focused: bool,
    /// The plugin's last `reset` taken.
    reset: u64,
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

impl From<InputEvent> for proto::InputEvent {
    fn from(event: InputEvent) -> Self {
        match event {
            InputEvent::Changed => proto::InputEvent::Changed,
            InputEvent::Submit => proto::InputEvent::Submit,
            InputEvent::Focus => proto::InputEvent::Focus,
            InputEvent::Blur => proto::InputEvent::Blur,
        }
    }
}

#[derive(Debug)]
struct Tree {
    rev: u64,
    plugin: String,
    nodes: Arc<Vec<proto::ViewNode>>,
}

#[derive(Debug)]
struct HeldScene {
    version: u64,
    scene: Arc<proto::VectorScene>,
    /// A tree named it once: dropped when none does any more.
    used: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Mounted {
    views: BTreeMap<u64, View>,
    next: u64,
    /// By plugin and name.
    scenes: HashMap<(String, String), HeldScene>,
    /// Scene keys handed to the app since the theme last changed.
    emitted: HashSet<String>,
    catalog: Arc<proto::Catalog>,
    catalog_dirty: bool,
    /// Views whose trees the app hasn't taken.
    dirty: BTreeSet<u64>,
    /// Views gone, why, and whether they wait for the catalog.
    gone: Vec<(u64, String, bool)>,
    /// Views whose commands changed.
    commands_dirty: BTreeSet<u64>,
    copy_text: Option<String>,
    theme: Arc<Theme>,
    /// Icons the Mac sent, for the Mac version they came from.
    icons: HashMap<String, Option<Arc<proto::VectorScene>>>,
    icons_version: String,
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
        self.next += 1;
        let view = self.next;
        let (width, height) = (finite(width), finite(height));
        let v = View {
            show,
            props,
            width,
            height,
            project,
            thread,
            slot,
            waiting: false,
            tree: None,
            inputs: HashMap::new(),
            rows: HashMap::new(),
            asked: HashSet::new(),
            rows_dirty: BTreeMap::new(),
            commands: Vec::new(),
            remounted: false,
        };
        let request = mount_request(view, &v);
        self.views.insert(view, v);
        (view, request)
    }

    /// `None` for a view that isn't mounted (or a size it has).
    pub(crate) fn resize(&mut self, view: u64, width: f32, height: f32) -> Option<Request> {
        let v = self.views.get_mut(&view)?;
        let (width, height) = (finite(width), finite(height));
        if v.width == width && v.height == height {
            return None;
        }
        (v.width, v.height) = (width, height);
        // A waiting view mounts at its latest size.
        (!v.waiting).then_some(Request::ResizeView { view, width, height })
    }

    pub(crate) fn unmount(&mut self, view: u64) -> Option<Request> {
        let gone = self.views.remove(&view)?;
        self.dirty.remove(&view);
        self.commands_dirty.remove(&view);
        let waiting = gone.waiting;
        self.forget_scenes_of(gone);
        // The panels in its slots go with it, on the Mac too.
        let children: Vec<u64> = (self.views.iter())
            .filter(|(_, v)| v.slot.as_ref().is_some_and(|s| s.parent == view))
            .map(|(id, _)| *id)
            .collect();
        for child in children {
            self.unmount(child);
        }
        // A waiting view isn't mounted on the Mac.
        (!waiting).then_some(Request::UnmountView { view })
    }

    /// A view went (or lost its tree): the scenes only it named are as good
    /// as dropped (the app drops scenes no tree names), so they're handed
    /// over again if a view names them later, as the Mac sends them again to
    /// each view mounted.
    fn forget_scenes_of(&mut self, gone: View) {
        let Some(plugin) = gone.tree.as_ref().map(|t| t.plugin.clone()) else { return };
        for name in gone.scene_names() {
            let named_elsewhere = self.views.values().any(|v| {
                v.tree.as_ref().is_some_and(|t| t.plugin == plugin)
                    && v.scene_names().any(|n| n == name)
            });
            if named_elsewhere {
                continue;
            }
            let key = (plugin.clone(), name.to_owned());
            if let Some(held) = self.scenes.remove(&key) {
                self.emitted.remove(&ui_tree::scene_key(&key.0, &key.1, held.version));
            }
        }
    }

    /// `None` until the view has a tree to have drawn the action from.
    pub(crate) fn action(&self, view: u64, action: String) -> Option<Request> {
        let rev = self.views.get(&view)?.tree.as_ref()?.rev;
        Some(Request::ViewAction { view, rev, action })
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
        let v = self.views.get_mut(&view)?;
        let tree = v.tree.as_ref()?;
        if !input_ids(&tree.nodes).any(|id| id == input) {
            return None;
        }
        let local = v.inputs.entry(input.clone()).or_default();
        match event {
            InputEvent::Changed | InputEvent::Submit => {
                local.text.clone_from(&text);
                local.seq += 1;
            }
            InputEvent::Focus => local.focused = true,
            InputEvent::Blur => local.focused = false,
        }
        let (text, seq, reset) = (local.text.clone(), local.seq, local.reset);
        Some(Request::ViewInput { view, input, text, cursor, seq, reset, event: event.into() })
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
        let Some(v) = self.views.get_mut(&view) else { return Vec::new() };
        let Some(tree) = &v.tree else { return Vec::new() };
        let Some(items) = list_items(&tree.nodes, list) else { return Vec::new() };
        let held = v.rows.get(list);
        let keys: Vec<String> = (items.iter())
            .skip(start as usize)
            .take(count as usize)
            .filter(|key| held.is_none_or(|rows| !rows.contains_key(*key)))
            .filter(|key| !v.asked.contains(&(list.to_owned(), (*key).clone())))
            .cloned()
            .collect();
        for key in &keys {
            v.asked.insert((list.to_owned(), key.clone()));
        }
        rows_requests(view, list, keys)
    }

    /// The commands `view`'s plugin offers now.
    pub(crate) fn commands(&self, view: u64) -> Vec<UiCommand> {
        self.views.get(&view).map(|v| v.commands.clone()).unwrap_or_default()
    }

    /// `None` for a command the view doesn't offer.
    pub(crate) fn run_command(&self, view: u64, command: String) -> Option<Request> {
        let v = self.views.get(&view)?;
        v.commands
            .iter()
            .any(|c| c.name == command)
            .then_some(Request::ViewCommand { view, command })
    }

    /// Every tree, row and scene is drawn again in the new colors.
    pub(crate) fn set_theme(&mut self, theme: Theme) {
        self.theme = Arc::new(theme);
        self.emitted.clear();
        self.dirty.extend(self.views.iter().filter(|(_, v)| v.tree.is_some()).map(|(id, _)| *id));
        for v in self.views.values_mut() {
            for (list, rows) in &v.rows {
                v.rows_dirty.entry(list.clone()).or_default().extend(rows.keys().cloned());
            }
        }
    }

    pub(crate) fn theme(&self) -> Arc<Theme> {
        self.theme.clone()
    }

    /// The icon held for `name`: `Some(None)` when the Mac has none by it.
    pub(crate) fn icon(&self, name: &str) -> Option<Option<Arc<proto::VectorScene>>> {
        self.icons.get(name).cloned()
    }

    pub(crate) fn keep_icon(&mut self, name: String, scene: Option<proto::VectorScene>) {
        if self.icons.len() < 512 {
            self.icons.insert(name, scene.map(Arc::new));
        }
    }

    pub(crate) fn catalog(&self) -> Arc<proto::Catalog> {
        self.catalog.clone()
    }

    /// The app-wide panels, in the catalog's order.
    pub(crate) fn app_panels(&self) -> Vec<PanelInfo> {
        self.catalog.app_panels().filter_map(PanelInfo::of).collect()
    }

    /// The panels beside a conversation in `project`: the project's (for
    /// every project and its own), then the thread panels, each in the
    /// catalog's order ([`proto::Catalog::conversation_panels`]).
    pub(crate) fn panels_for(&self, project: &str) -> Vec<PanelInfo> {
        self.catalog.conversation_panels(project).filter_map(PanelInfo::of).collect()
    }

    /// The panel a web link opens in on the phone, as the Mac's plugins
    /// claim it ([`proto::Catalog::link_panel`]); none: the browser.
    pub(crate) fn link_panel(&self, url: &str) -> Option<LinkPanel> {
        let panel = PanelInfo::of(self.catalog.link_panel(url)?)?;
        let props = serde_json::json!({ "link": url }).to_string();
        Some(LinkPanel { panel, props })
    }

    // -----------------------------------------------------------------------
    // The Mac says

    /// A welcome: the views to mount again, and whether the catalog changed.
    pub(crate) fn welcome(
        &mut self,
        host_version: &str,
        catalog: Option<proto::Catalog>,
    ) -> (Vec<Request>, bool) {
        if self.icons_version != host_version {
            self.icons.clear();
            self.icons_version = host_version.to_owned();
        }
        let changed = self.set_catalog(catalog.unwrap_or_default());
        // Waiting ones only if this Mac offers them now.
        let mounts = self.remount_where(|v| !v.waiting).into_iter().map(|(_, r)| r).collect();
        (mounts, changed)
    }

    /// The catalog changed: the waiting views it offers now, to mount again.
    pub(crate) fn remount_offered(&mut self) -> Vec<(u64, Request)> {
        self.remount_where(|_| false)
    }

    /// Mount again the views `mounted` says were, and the waiting ones
    /// offered now, in the order they were mounted: a panel in a slot after
    /// its parent, and only with it (else it waits for it).
    fn remount_where(&mut self, mounted: impl Fn(&View) -> bool) -> Vec<(u64, Request)> {
        let mut requests = Vec::new();
        let ids: Vec<u64> = self.views.keys().copied().collect();
        for id in ids {
            let Some(v) = self.views.get(&id) else { continue };
            let was = mounted(v);
            let again = match &v.slot {
                Some(slot) => {
                    (v.waiting || was) && self.views.get(&slot.parent).is_some_and(|p| !p.waiting)
                }
                None => was || (v.waiting && offered(&self.catalog, v)),
            };
            let Some(v) = self.views.get_mut(&id) else { continue };
            if again {
                v.waiting = false;
                v.remount();
                requests.push((id, mount_request(id, v)));
            } else if was && v.slot.is_some() {
                // Its parent didn't come back: it waits for it.
                v.waiting = true;
            }
        }
        requests
    }

    /// Whether it changed.
    pub(crate) fn set_catalog(&mut self, catalog: proto::Catalog) -> bool {
        if *self.catalog == catalog {
            return false;
        }
        self.catalog = Arc::new(catalog);
        self.catalog_dirty = true;
        true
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
        let Some(v) = self.views.get_mut(&view) else { return (false, Vec::new()) };
        // A tree means it's mounted, whatever was said before.
        v.waiting = false;
        for name in ui_tree::scene_names(&nodes) {
            if let Some(held) = self.scenes.get_mut(&(plugin.clone(), name.to_owned())) {
                held.used = true;
            }
        }
        let mut requests = v.merge_inputs(view, &nodes);
        v.prune_rows(&nodes);
        if std::mem::take(&mut v.remounted) {
            // The Mac draws the rows the app holds afresh (and takes their
            // taps again).
            let lists: Vec<(String, Vec<String>)> = (v.rows.iter())
                .map(|(list, rows)| (list.clone(), rows.keys().cloned().collect()))
                .collect();
            for (list, keys) in lists {
                for key in &keys {
                    v.asked.insert((list.clone(), key.clone()));
                }
                requests.extend(rows_requests(view, &list, keys));
            }
        }
        v.tree = Some(Tree { rev, plugin, nodes: Arc::new(nodes) });
        self.dirty.insert(view);
        (true, requests)
    }

    /// Rows of `view`'s list `list` arrived: whether the app has anything
    /// new to take.
    pub(crate) fn rows(&mut self, view: u64, list: String, rows: Vec<proto::ListRow>) -> bool {
        let Some(v) = self.views.get_mut(&view) else { return false };
        let Some(tree) = &v.tree else { return false };
        let Some(items) = list_items(&tree.nodes, &list) else { return false };
        let plugin = tree.plugin.clone();
        let mut any = false;
        for row in rows {
            v.asked.remove(&(list.clone(), row.key.clone()));
            // A key the list dropped meanwhile: nothing will show it.
            if !items.contains(&row.key) {
                continue;
            }
            for name in ui_tree::scene_names(&row.nodes) {
                if let Some(held) = self.scenes.get_mut(&(plugin.clone(), name.to_owned())) {
                    held.used = true;
                }
            }
            v.rows_dirty.entry(list.clone()).or_default().insert(row.key.clone());
            v.rows.entry(list.clone()).or_default().insert(row.key, Arc::new(row.nodes));
            any = true;
        }
        any
    }

    /// The view's plugin offers these commands now.
    pub(crate) fn set_commands(&mut self, view: u64, commands: Vec<proto::ViewCommand>) -> bool {
        let Some(v) = self.views.get_mut(&view) else { return false };
        let commands: Vec<UiCommand> = commands
            .into_iter()
            .map(|c| UiCommand { name: c.name, title: c.title, on: c.on })
            .collect();
        if v.commands == commands {
            return false;
        }
        v.commands = commands;
        self.commands_dirty.insert(view);
        true
    }

    pub(crate) fn scene(
        &mut self,
        plugin: String,
        name: String,
        version: u64,
        scene: proto::VectorScene,
    ) -> bool {
        // Trees and rows naming it show its new key; a scene a tree names
        // already is in use (a plugin may set it after the render that
        // names it).
        let mut named = false;
        for (id, v) in &mut self.views {
            if !v.tree.as_ref().is_some_and(|t| t.plugin == plugin) {
                continue;
            }
            if v.tree.as_ref().is_some_and(|t| ui_tree::scene_names(&t.nodes).any(|n| n == name)) {
                self.dirty.insert(*id);
                named = true;
            }
            for (list, rows) in &v.rows {
                for (key, nodes) in rows {
                    if ui_tree::scene_names(nodes).any(|n| n == name) {
                        v.rows_dirty.entry(list.clone()).or_default().insert(key.clone());
                        named = true;
                    }
                }
            }
        }
        let used =
            named || self.scenes.get(&(plugin.clone(), name.clone())).is_some_and(|h| h.used);
        self.scenes.insert((plugin, name), HeldScene { version, scene: Arc::new(scene), used });
        true
    }

    /// `not_offered`: the Mac doesn't offer it now, so it waits for a
    /// catalog that does ([`Mounted::remount_offered`]); else it's
    /// forgotten.
    pub(crate) fn view_gone(&mut self, view: u64, reason: String, not_offered: bool) -> bool {
        let gone = if not_offered {
            let Some(v) = self.views.get_mut(&view) else { return false };
            v.waiting = true;
            // Its tree and rows go; what the phone typed stays for the next
            // mount.
            let gone =
                View { tree: v.tree.take(), rows: std::mem::take(&mut v.rows), ..v.forgotten() };
            v.asked.clear();
            v.rows_dirty.clear();
            v.commands.clear();
            gone
        } else {
            let Some(gone) = self.views.remove(&view) else { return false };
            gone
        };
        self.forget_scenes_of(gone);
        self.dirty.remove(&view);
        self.commands_dirty.remove(&view);
        self.gone.push((view, reason, not_offered));
        true
    }

    pub(crate) fn copy(&mut self, text: String) {
        self.copy_text = Some(text);
    }

    /// Unpaired, or another Mac: every view goes.
    pub(crate) fn forget(&mut self) {
        let views: Vec<u64> = self.views.keys().copied().collect();
        for view in views {
            self.view_gone(view, FORGOTTEN.to_owned(), false);
        }
        self.scenes.clear();
        self.emitted.clear();
        self.icons.clear();
        self.set_catalog(proto::Catalog::default());
    }

    // -----------------------------------------------------------------------
    // What the app sees

    pub(crate) fn take(&mut self) -> RawViews {
        let versions_of = |scenes: &HashMap<(String, String), HeldScene>,
                           plugin: &str,
                           names: &mut dyn Iterator<Item = &str>| {
            names
                .filter_map(|name| {
                    let held = scenes.get(&(plugin.to_owned(), name.to_owned()))?;
                    Some((name.to_owned(), held.version))
                })
                .collect::<HashMap<String, u64>>()
        };
        let trees = std::mem::take(&mut self.dirty)
            .into_iter()
            .filter_map(|id| {
                let v = self.views.get(&id)?;
                let tree = v.tree.as_ref()?;
                let versions =
                    versions_of(&self.scenes, &tree.plugin, &mut ui_tree::scene_names(&tree.nodes));
                Some(RawTree {
                    view: id,
                    rev: tree.rev,
                    plugin: tree.plugin.clone(),
                    nodes: tree.nodes.clone(),
                    versions,
                    inputs: v.inputs.iter().map(|(id, i)| (id.clone(), i.text.clone())).collect(),
                })
            })
            .collect();
        let mut rows = Vec::new();
        for (id, v) in &mut self.views {
            let Some(tree) = &v.tree else { continue };
            for (list, keys) in std::mem::take(&mut v.rows_dirty) {
                let Some(held) = v.rows.get(&list) else { continue };
                let picked: Vec<(String, Arc<Vec<proto::ViewNode>>)> = (keys.into_iter())
                    .filter_map(|key| Some((key.clone(), held.get(&key)?.clone())))
                    .collect();
                let versions = {
                    let mut names = picked.iter().flat_map(|(_, n)| ui_tree::scene_names(n));
                    versions_of(&self.scenes, &tree.plugin, &mut names)
                };
                rows.push(RawRows {
                    view: *id,
                    list,
                    plugin: tree.plugin.clone(),
                    rows: picked,
                    versions,
                });
            }
        }
        let commands = std::mem::take(&mut self.commands_dirty)
            .into_iter()
            .filter_map(|id| {
                let v = self.views.get(&id)?;
                Some(UiCommands { view: id, commands: v.commands.clone() })
            })
            .collect();
        // The scenes mounted trees and rows name now: new ones to hand
        // over, and ones that went out of use to drop.
        let mut named: HashSet<(String, String)> = HashSet::new();
        for v in self.views.values() {
            let Some(tree) = &v.tree else { continue };
            for name in v.scene_names() {
                named.insert((tree.plugin.clone(), name.to_owned()));
            }
        }
        self.scenes.retain(|key, held| !held.used || named.contains(key));
        let mut scenes = Vec::new();
        let mut emitted = HashSet::new();
        for (key, held) in &self.scenes {
            if !named.contains(key) {
                continue;
            }
            let id = ui_tree::scene_key(&key.0, &key.1, held.version);
            if !self.emitted.contains(&id) {
                scenes.push((id.clone(), held.scene.clone()));
            }
            emitted.insert(id);
        }
        scenes.sort_by(|a, b| a.0.cmp(&b.0));
        self.emitted = emitted;
        RawViews {
            trees,
            rows,
            commands,
            gone: std::mem::take(&mut self.gone),
            scenes,
            theme: self.theme.clone(),
            copy_text: self.copy_text.take(),
            catalog: std::mem::take(&mut self.catalog_dirty).then(|| PhoneCatalog {
                fences: (self.catalog.fences.iter())
                    .map(|c| FenceClaim { language: c.language.clone(), show: c.reference() })
                    .collect(),
                panels: self.catalog.panels.iter().filter_map(PanelInfo::of).collect(),
            }),
        }
    }
}

impl View {
    /// The scene names its tree and rows show.
    fn scene_names(&self) -> impl Iterator<Item = &str> {
        let tree = self.tree.iter().flat_map(|t| ui_tree::scene_names(&t.nodes));
        let rows =
            self.rows.values().flat_map(HashMap::values).flat_map(|n| ui_tree::scene_names(n));
        tree.chain(rows)
    }

    /// An empty view to move what's gone out into.
    fn forgotten(&self) -> View {
        View {
            show: String::new(),
            props: String::new(),
            width: 0.,
            height: 0.,
            project: None,
            thread: None,
            slot: None,
            waiting: false,
            tree: None,
            inputs: HashMap::new(),
            rows: HashMap::new(),
            asked: HashSet::new(),
            rows_dirty: BTreeMap::new(),
            commands: Vec::new(),
            remounted: false,
        }
    }

    /// It's being mounted again: the Mac starts it afresh.
    fn remount(&mut self) {
        self.remounted = true;
        self.asked.clear();
        for input in self.inputs.values_mut() {
            // The Mac counts its resets afresh too.
            input.reset = 0;
        }
    }

    /// Merge a new tree's inputs into the phone's (see "Text inputs" in the
    /// design doc): the plugin setting the text wins, then the phone's
    /// while focused or while its last edit isn't in the tree, then the
    /// tree's. Returns the edits to send again: after a remount, text the
    /// Mac doesn't have.
    fn merge_inputs(&mut self, view: u64, nodes: &[proto::ViewNode]) -> Vec<Request> {
        let mut requests = Vec::new();
        let mut present = HashSet::new();
        for node in nodes {
            let proto::view::NodeKind::TextInput { id, value: Some(value), edit, reset, .. } =
                &node.kind
            else {
                continue;
            };
            present.insert(id.as_str());
            let local = self.inputs.entry(id.clone()).or_default();
            if *reset > local.reset {
                local.reset = *reset;
                local.text.clone_from(value);
            } else if self.remounted && local.text != *value {
                // The Mac lost it with the old connection.
                local.seq += 1;
                requests.push(Request::ViewInput {
                    view,
                    input: id.clone(),
                    text: local.text.clone(),
                    cursor: u32::try_from(local.text.len()).unwrap_or(u32::MAX),
                    seq: local.seq,
                    reset: local.reset,
                    event: proto::InputEvent::Changed,
                });
            } else if !local.focused && *edit >= local.seq {
                local.text.clone_from(value);
            }
        }
        self.inputs.retain(|id, _| present.contains(id.as_str()));
        requests
    }

    /// Forget rows of keys the tree's lists don't have.
    fn prune_rows(&mut self, nodes: &[proto::ViewNode]) {
        self.rows.retain(|list, rows| {
            let Some(items) = list_items(nodes, list) else { return false };
            let items: HashSet<&String> = items.iter().collect();
            rows.retain(|key, _| items.contains(key));
            !rows.is_empty()
        });
        self.asked.retain(|(list, key)| list_items(nodes, list).is_some_and(|i| i.contains(key)));
        let rows = &self.rows;
        self.rows_dirty.retain(|list, keys| {
            keys.retain(|key| rows.get(list).is_some_and(|r| r.contains_key(key)));
            !keys.is_empty()
        });
    }
}

/// The ids of a tree's text inputs (those an older Mac sends included).
fn input_ids(nodes: &[proto::ViewNode]) -> impl Iterator<Item = &str> {
    nodes.iter().filter_map(|n| match &n.kind {
        proto::view::NodeKind::TextInput { id, value: Some(_), .. } => Some(id.as_str()),
        _ => None,
    })
}

/// The keys of the tree's list `list`, if it has one the Mac sends rows of.
fn list_items<'a>(nodes: &'a [proto::ViewNode], list: &str) -> Option<&'a Vec<String>> {
    nodes.iter().find_map(|n| match &n.kind {
        proto::view::NodeKind::List { id, items, rows: true, .. } if id == list => Some(items),
        _ => None,
    })
}

/// `Request::ListRows` for `keys`, in pieces the Mac takes.
fn rows_requests(view: u64, list: &str, keys: Vec<String>) -> Vec<Request> {
    keys.chunks(proto::MAX_ROWS_ASKED)
        .map(|keys| Request::ListRows { view, list: list.to_owned(), keys: keys.to_vec() })
        .collect()
}

/// Whether the catalog offers what `v` shows, by the Mac's own rule.
fn offered(catalog: &proto::Catalog, v: &View) -> bool {
    catalog.offers(&v.show, v.project.as_deref(), v.thread.as_deref())
}

/// A size from the app's layout, as the Mac can read it: JSON has no NaN.
fn finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn mount_request(view: u64, v: &View) -> Request {
    Request::MountView {
        view,
        show: v.show.clone(),
        props: v.props.clone(),
        width: v.width,
        height: v.height,
        form_factor: proto::FormFactor::Phone,
        project: v.project.clone(),
        thread: v.thread.clone(),
        slot: v.slot.clone(),
    }
}

#[cfg(test)]
impl Mounted {
    /// How many scenes it holds.
    pub(crate) fn held_scenes(&self) -> usize {
        self.scenes.len()
    }
}

struct RawTree {
    view: u64,
    rev: u64,
    plugin: String,
    nodes: Arc<Vec<proto::ViewNode>>,
    /// The versions of the scenes it names that the core holds.
    versions: HashMap<String, u64>,
    /// Its inputs' text as the core merged it.
    inputs: HashMap<String, String>,
}

struct RawRows {
    view: u64,
    list: String,
    plugin: String,
    rows: Vec<(String, Arc<Vec<proto::ViewNode>>)>,
    versions: HashMap<String, u64>,
}

/// What changed about views, not yet in the apps' model.
pub(crate) struct RawViews {
    trees: Vec<RawTree>,
    rows: Vec<RawRows>,
    pub(crate) commands: Vec<UiCommands>,
    gone: Vec<(u64, String, bool)>,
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
            .map(|(view, reason, waiting)| ViewUpdate::Gone { view, reason, waiting })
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
