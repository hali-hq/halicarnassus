//! The plugin views the app mounted on the Mac, the vector scenes their trees
//! name, the Mac's catalog and the app's theme. The session owns one and
//! sends what it asks; [`RawViews::finish`] builds the apps' model
//! ([`crate::ui_tree`]) outside the lock.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use hal_remote_proto::{self as proto, Request};

use crate::ui_tree::{self, Theme, TreeContext, UiScene, ViewUpdate};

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
    /// The Mac didn't offer it (refused as not offered, or its catalog
    /// dropped it): mounted again when a catalog offers it.
    waiting: bool,
    /// The last tree the Mac sent; kept across a reconnect until the next.
    tree: Option<Tree>,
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
    pub(crate) fn mount(
        &mut self,
        show: String,
        props: String,
        width: f32,
        height: f32,
        project: Option<String>,
        thread: Option<String>,
    ) -> (u64, Request) {
        self.next += 1;
        let view = self.next;
        let (width, height) = (finite(width), finite(height));
        let v = View { show, props, width, height, project, thread, waiting: false, tree: None };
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
        if let Some(tree) = gone.tree {
            self.forget_scenes_of(tree);
        }
        // A waiting view isn't mounted on the Mac.
        (!gone.waiting).then_some(Request::UnmountView { view })
    }

    /// A view went: the scenes only it named are as good as dropped (the app
    /// drops scenes no tree names), so they're handed over again if a view
    /// names them later, as the Mac sends them again to each view mounted.
    fn forget_scenes_of(&mut self, tree: Tree) {
        for name in ui_tree::scene_names(&tree.nodes) {
            let named_elsewhere = self.views.values().filter_map(|v| v.tree.as_ref()).any(|t| {
                t.plugin == tree.plugin && ui_tree::scene_names(&t.nodes).any(|n| n == name)
            });
            if named_elsewhere {
                continue;
            }
            let key = (tree.plugin.clone(), name.to_owned());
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

    /// Every tree and scene is drawn again in the new colors.
    pub(crate) fn set_theme(&mut self, theme: Theme) {
        self.theme = Arc::new(theme);
        self.emitted.clear();
        self.dirty.extend(self.views.iter().filter(|(_, v)| v.tree.is_some()).map(|(id, _)| *id));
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
        let mounts = (self.views.iter_mut())
            .filter(|(_, v)| !v.waiting || offered(&self.catalog, v))
            .map(|(id, v)| {
                v.waiting = false;
                mount_request(*id, v)
            })
            .collect();
        (mounts, changed)
    }

    /// The catalog changed: the waiting views it offers now, to mount again.
    pub(crate) fn remount_offered(&mut self) -> Vec<(u64, Request)> {
        (self.views.iter_mut())
            .filter(|(_, v)| v.waiting && offered(&self.catalog, v))
            .map(|(id, v)| {
                v.waiting = false;
                (*id, mount_request(*id, v))
            })
            .collect()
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

    /// Whether the app has anything new to take.
    pub(crate) fn tree(
        &mut self,
        view: u64,
        rev: u64,
        plugin: String,
        nodes: Vec<proto::ViewNode>,
    ) -> bool {
        let Some(v) = self.views.get_mut(&view) else { return false };
        // A tree means it's mounted, whatever was said before.
        v.waiting = false;
        for name in ui_tree::scene_names(&nodes) {
            if let Some(held) = self.scenes.get_mut(&(plugin.clone(), name.to_owned())) {
                held.used = true;
            }
        }
        v.tree = Some(Tree { rev, plugin, nodes: Arc::new(nodes) });
        self.dirty.insert(view);
        true
    }

    pub(crate) fn scene(
        &mut self,
        plugin: String,
        name: String,
        version: u64,
        scene: proto::VectorScene,
    ) -> bool {
        // Trees naming it show its new key; a scene a tree names already is
        // in use (a plugin may set it after the render that names it).
        let mut named = false;
        for (id, v) in &self.views {
            if let Some(t) = &v.tree
                && t.plugin == plugin
                && ui_tree::scene_names(&t.nodes).any(|n| n == name)
            {
                self.dirty.insert(*id);
                named = true;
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
        let tree = if not_offered {
            let Some(v) = self.views.get_mut(&view) else { return false };
            v.waiting = true;
            v.tree.take()
        } else {
            let Some(gone) = self.views.remove(&view) else { return false };
            gone.tree
        };
        if let Some(tree) = tree {
            self.forget_scenes_of(tree);
        }
        self.dirty.remove(&view);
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
        let trees = std::mem::take(&mut self.dirty)
            .into_iter()
            .filter_map(|id| {
                let tree = self.views.get(&id)?.tree.as_ref()?;
                let versions = ui_tree::scene_names(&tree.nodes)
                    .filter_map(|name| {
                        let held = self.scenes.get(&(tree.plugin.clone(), name.to_owned()))?;
                        Some((name.to_owned(), held.version))
                    })
                    .collect();
                Some(RawTree {
                    view: id,
                    rev: tree.rev,
                    plugin: tree.plugin.clone(),
                    nodes: tree.nodes.clone(),
                    versions,
                })
            })
            .collect();
        // The scenes mounted trees name now: new ones to hand over, and
        // ones that went out of use to drop.
        let mut named: HashSet<(String, String)> = HashSet::new();
        for tree in self.views.values().filter_map(|v| v.tree.as_ref()) {
            for name in ui_tree::scene_names(&tree.nodes) {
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
}

/// What changed about views, not yet in the apps' model.
pub(crate) struct RawViews {
    trees: Vec<RawTree>,
    gone: Vec<(u64, String, bool)>,
    scenes: Vec<(String, Arc<proto::VectorScene>)>,
    theme: Arc<Theme>,
    pub(crate) copy_text: Option<String>,
    pub(crate) catalog: Option<PhoneCatalog>,
}

impl RawViews {
    /// Fold the trees and resolve the scenes: done unlocked.
    pub(crate) fn finish(self) -> (Vec<ViewUpdate>, Vec<UiScene>) {
        let theme = &*self.theme;
        let mut views: Vec<ViewUpdate> = (self.gone.into_iter())
            .map(|(view, reason, waiting)| ViewUpdate::Gone { view, reason, waiting })
            .collect();
        for t in self.trees {
            let version = |name: &str| t.versions.get(name).copied();
            let cx = TreeContext { plugin: &t.plugin, scene_version: &version, theme };
            views.push(ViewUpdate::Tree { tree: ui_tree::ui_tree(t.view, t.rev, &t.nodes, &cx) });
        }
        let scenes = self
            .scenes
            .into_iter()
            .map(|(key, scene)| ui_tree::ui_scene(key, &scene, theme))
            .collect();
        (views, scenes)
    }
}
