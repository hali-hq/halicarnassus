//! Plugin views a phone mounted (`Request::MountView`): the plugin renders
//! as it would in a pane of the Mac's window, and its tree goes to the phone
//! instead of the screen, in the protocol's schema (`view_nodes`). No GPUI
//! window and no entity per view: the views live in [`RemoteViews`] and render
//! through the same path as the window's (`plugins::view::render_view`).
//!
//! - **Re-render:** when the render epoch moves, the next flush of the remote
//!   module (`arm_flush`, every 50 ms at most) renders the views whose
//!   interests changed, and sends the trees that differ, whole.
//! - **Scenes:** sent before the first tree naming them, and again when their
//!   version changes.
//! - **Actions:** only those the tree (or the one before) offered, then
//!   dispatched as a click on the Mac would be. What the plugin asks for in
//!   handling one doesn't land on the Mac's screen ([`phone_effects`]).
//! - **Gone:** a plugin that stops, fails, or draws a tree too big ends the
//!   view with `Event::ViewGone`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};

use gpui::{App, Global, Subscription};
use hal_remote_proto::{self as proto, ServerMessage, view as wire};

use super::view_nodes::{self, Actions};
use super::{Remote, arm_flush};
use crate::plugins::registry::{self, RenderEpoch};
use crate::plugins::runtime::{Effect, t};
use crate::plugins::view::{Rendered, check_tree, render_view};
use crate::plugins::{interests, vector};

/// The phone's views, by connection and the phone's handle for each.
#[derive(Default)]
pub struct RemoteViews {
    views: BTreeMap<(u64, u64), RemoteView>,
    /// What the phone is offered, as last built (`catalog_changed`): what
    /// it may mount. Mirrors `SHARED.catalog`, which connection threads
    /// read for the Welcome: `catalog_changed` sets both.
    catalog: proto::Catalog,
    _epoch: Option<Subscription>,
}

impl Global for RemoteViews {}

struct RemoteView {
    /// The plugin's `view-info.id` for it, from the registry's counter.
    view_id: u64,
    plugin: String,
    surface: String,
    reference: String,
    props: String,
    width: f32,
    height: f32,
    form_factor: t::FormFactor,
    /// The project and thread the phone shows it for (`view-info.project`,
    /// `view-info.thread`).
    project: Option<String>,
    thread: Option<String>,
    /// The epoch, plugin generation and size of its last render.
    rendered: Option<(u64, u64, (f32, f32))>,
    /// The tree the phone has, as the plugin rendered it, and its revision.
    nodes: Option<Vec<t::Node>>,
    sent: Option<Vec<wire::ViewNode>>,
    rev: u64,
    /// The scenes its tree shows, and the versions the phone has.
    scenes: Vec<String>,
    scene_versions: HashMap<String, u64>,
    /// Each shown scene's hotspot actions, as last sent.
    hotspots: HashMap<String, Vec<String>>,
    /// What the phone may fire: the current tree's, and the one before's
    /// (a tap may cross a new tree on the way).
    actions: Actions,
    previous: Actions,
}

impl RemoteView {
    fn info(&self) -> t::ViewInfo {
        t::ViewInfo {
            id: self.view_id,
            surface: self.surface.clone(),
            props: self.props.clone(),
            reference: self.reference.clone(),
            width: self.width,
            height: self.height,
            form_factor: self.form_factor,
            project: self.project.clone(),
            thread: self.thread.clone(),
        }
    }
}

/// Once, with the remote module.
pub(super) fn init(cx: &mut App) {
    let epoch = cx.observe_global::<RenderEpoch>(|cx| {
        if cx.try_global::<RemoteViews>().is_some_and(|v| !v.views.is_empty()) {
            cx.global_mut::<Remote>().dirty.views = true;
            arm_flush(cx);
        }
    });
    let catalog = catalog(cx);
    cx.set_global(RemoteViews { views: BTreeMap::new(), catalog, _epoch: Some(epoch) });
}

/// The catalog changed: what the phone may mount from now on. A mounted
/// view it no longer offers (its plugin stopped, or reloaded without a
/// phone layout) goes, with `Event::ViewGone` and
/// `not_offered`: the phone mounts it again if a later catalog offers it.
pub(super) fn set_catalog(catalog: proto::Catalog, cx: &mut App) {
    if !cx.has_global::<RemoteViews>() {
        return;
    }
    let views = cx.global_mut::<RemoteViews>();
    views.catalog = catalog;
    let gone: Vec<(u64, u64)> = (views.views.iter())
        .filter(|(_, v)| {
            !views.catalog.offers(&v.reference, v.project.as_deref(), v.thread.as_deref())
        })
        .map(|(key, _)| *key)
        .collect();
    for key in gone {
        let Some(view) = cx.global_mut::<RemoteViews>().views.remove(&key) else { continue };
        interests::forget_view(view.view_id, cx);
        let reason = "The Mac doesn't offer this panel to the phone any more.".to_owned();
        let gone =
            ServerMessage::Event(proto::Event::ViewGone { view: key.1, reason, not_offered: true });
        if let (Some(conn), Ok(json)) = (cx.global::<Remote>().conns.get(&key.0), encode(&gone)) {
            conn.out.send_json(json);
        }
    }
}

/// The plugins' `view-info.id`s of every view the phones have mounted.
pub(crate) fn view_ids(cx: &App) -> impl Iterator<Item = u64> + '_ {
    cx.try_global::<RemoteViews>()
        .into_iter()
        .flat_map(|remote| remote.views.values().map(|v| v.view_id))
}

/// The projects the phone was sent changed: views mounted for one that's
/// gone end (`Event::ViewGone`).
pub(super) fn projects_changed(cx: &mut App) {
    let projects = &cx.global::<Remote>().sent_projects;
    let gone =
        |v: &RemoteView| v.project.as_ref().is_some_and(|p| !projects.iter().any(|s| s.path == *p));
    let gone = views_where(gone, cx);
    end(gone, "Its project was removed from the Mac.", cx);
}

/// The threads the phone was sent changed: views mounted for one that's
/// gone end (`Event::ViewGone`).
pub(super) fn threads_changed(cx: &mut App) {
    let threads = &cx.global::<Remote>().sent_threads;
    let gone = views_where(|v| v.thread.as_ref().is_some_and(|t| !threads.contains_key(t)), cx);
    end(gone, "Its conversation was removed from the Mac.", cx);
}

fn views_where(pick: impl Fn(&RemoteView) -> bool, cx: &App) -> Vec<(u64, u64)> {
    let Some(views) = cx.try_global::<RemoteViews>() else { return Vec::new() };
    views.views.iter().filter(|(_, v)| pick(v)).map(|(key, _)| *key).collect()
}

/// Forget these views and tell their phones, for good (not `not_offered`).
fn end(keys: Vec<(u64, u64)>, reason: &str, cx: &mut App) {
    for key in keys {
        let Some(view) = cx.global_mut::<RemoteViews>().views.remove(&key) else { continue };
        interests::forget_view(view.view_id, cx);
        let gone = ServerMessage::Event(proto::Event::ViewGone {
            view: key.1,
            reason: reason.to_owned(),
            not_offered: false,
        });
        if let (Some(conn), Ok(json)) = (cx.global::<Remote>().conns.get(&key.0), encode(&gone)) {
            conn.out.send_json(json);
        }
    }
}

fn form_factor(form_factor: proto::FormFactor) -> t::FormFactor {
    match form_factor {
        proto::FormFactor::Desktop => t::FormFactor::Desktop,
        proto::FormFactor::Tablet => t::FormFactor::Tablet,
        proto::FormFactor::Phone | proto::FormFactor::Unknown => t::FormFactor::Phone,
    }
}

/// A size from the phone, as a plugin may be given it.
fn size(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0., 100_000.).round() } else { 0. }
}

/// Why a mount was refused.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// The catalog doesn't offer it now (or its plugin hasn't loaded): the
    /// phone gets `ViewGone` with `not_offered` and mounts it again when a
    /// catalog does.
    NotOffered(String),
    /// Anything else: an error reply.
    Error(String),
}

/// What the phone asked to mount (`Request::MountView`).
pub(super) struct Mount {
    pub show: String,
    pub props: String,
    pub size: (f32, f32),
    pub form_factor: proto::FormFactor,
    /// The project and thread it's shown for: ones the Mac sent the phone.
    pub project: Option<String>,
    pub thread: Option<String>,
}

/// `Request::MountView`: check `show` is something the catalog offers the
/// phone with this project and thread, by its scope ([`proto::Catalog::offers`]),
/// render it and send its tree. A thread's view gets the thread's own
/// project. A listed panel with a project or thread its scope doesn't take
/// is a [`Refused::Error`]; one the catalog doesn't list now (its plugin may
/// not have loaded) is [`Refused::NotOffered`].
pub(super) fn mount(conn: u64, handle: u64, mut m: Mount, cx: &mut App) -> Result<(), Refused> {
    if let Some(project) = &m.project
        && !cx.global::<Remote>().sent_projects.iter().any(|p| p.path == *project)
    {
        return Err(Refused::Error(format!("There's no project at {project}.")));
    }
    if let Some(thread) = &m.thread {
        let Some(summary) = cx.global::<Remote>().sent_threads.get(thread) else {
            return Err(Refused::Error(format!("There's no conversation {thread}.")));
        };
        // The plugin is told the thread and its project, whatever the phone said.
        if m.project.as_ref().is_some_and(|p| *p != summary.project) {
            let theirs = &summary.project;
            return Err(Refused::Error(format!("Conversation {thread} is in {theirs}.")));
        }
        m.project = Some(summary.project.clone());
    }
    let remote = cx.global::<RemoteViews>();
    let views = &remote.views;
    if views.contains_key(&(conn, handle)) {
        return Err(Refused::Error("That view is mounted already.".into()));
    }
    if views.range((conn, 0)..=(conn, u64::MAX)).count() >= proto::MAX_VIEWS {
        let many = format!("A phone may show {} plugin views at once.", proto::MAX_VIEWS);
        return Err(Refused::Error(many));
    }
    // By the catalog, not `resolve_reference`, which goes by the Mac's
    // active thread for scoped plugins: the phone says which project.
    let catalog = &remote.catalog;
    if m.show.split_once(':').is_none_or(|(kind, _)| kind.is_empty()) {
        return Err(Refused::Error(format!("“{}” isn't a reference (kind:id).", m.show)));
    }
    if !catalog.offers(&m.show, m.project.as_deref(), m.thread.as_deref()) {
        // Listed, so a scope or project it doesn't take: an error. Not
        // listed: its plugin may not have loaded yet (after a restart).
        return Err(match catalog.panels.iter().find(|p| p.reference() == m.show) {
            Some(offer) => Refused::Error(refusal(offer, m.project.as_deref())),
            None => Refused::NotOffered(format!("“{}” isn't offered to the phone.", m.show)),
        });
    }
    let (plugin, surface) = match catalog.panels.iter().find(|p| p.reference() == m.show) {
        Some(offer) => (offer.plugin.clone(), offer.panel.clone()),
        None => {
            let claim = (catalog.fences.iter().find(|f| f.reference() == m.show))
                .ok_or_else(|| Refused::Error(format!("No panel “{}”.", m.show)))?;
            let panel = format!("{}/{}", claim.plugin, claim.panel);
            if registry::window_of(&panel, cx).is_some() {
                return Err(Refused::Error(format!("“{panel}” opens as a window, not in a pane.")));
            }
            (claim.plugin.clone(), claim.panel.clone())
        }
    };
    let Mount { show, props, size: (width, height), form_factor: form, project, thread } = m;
    let view_id = {
        let registry = cx.default_global::<registry::PluginRegistry>();
        registry.next_view_id += 1;
        registry.next_view_id
    };
    interests::view_mounted(view_id, &plugin, cx);
    let view = RemoteView {
        view_id,
        plugin,
        surface,
        reference: show,
        props,
        width: size(width),
        height: size(height),
        form_factor: form_factor(form),
        project,
        thread,
        rendered: None,
        nodes: None,
        sent: None,
        rev: 0,
        scenes: Vec::new(),
        scene_versions: HashMap::new(),
        hotspots: HashMap::new(),
        actions: Actions::default(),
        previous: Actions::default(),
    };
    cx.global_mut::<RemoteViews>().views.insert((conn, handle), view);
    refresh_view((conn, handle), cx);
    Ok(())
}

/// `Request::ResizeView`: renders again at the new size.
pub(super) fn resize(
    conn: u64,
    handle: u64,
    (width, height): (f32, f32),
    cx: &mut App,
) -> Result<(), String> {
    let view =
        cx.global_mut::<RemoteViews>().views.get_mut(&(conn, handle)).ok_or("No such view.")?;
    (view.width, view.height) = (size(width), size(height));
    refresh_view((conn, handle), cx);
    Ok(())
}

/// `Request::UnmountView`, as `forget_view` does for the window's views.
pub(super) fn unmount(conn: u64, handle: u64, cx: &mut App) {
    if let Some(view) = cx.global_mut::<RemoteViews>().views.remove(&(conn, handle)) {
        interests::forget_view(view.view_id, cx);
    }
}

/// The connection closed, or its phone was forgotten: its views go.
pub(super) fn closed(conn: u64, cx: &mut App) {
    let Some(views) = cx.try_global::<RemoteViews>() else { return };
    let gone: Vec<u64> =
        views.views.range((conn, 0)..=(conn, u64::MAX)).map(|(_, v)| v.view_id).collect();
    if gone.is_empty() {
        return;
    }
    cx.global_mut::<RemoteViews>().views.retain(|(c, _), _| *c != conn);
    for view in gone {
        interests::forget_view(view, cx);
    }
}

/// `Request::ViewAction`: an action the view's tree offered, dispatched as
/// a click on the Mac would be. Actions starting with `app:` are handled by
/// the phone app itself and never reach the plugin.
pub(super) fn action(conn: u64, handle: u64, action: String, cx: &mut App) -> Result<(), String> {
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    if action.starts_with("app:") {
        return Err("App-handled actions stay on the phone.".into());
    }
    if !view.actions.allows(&action) && !view.previous.allows(&action) {
        return Err("That action isn't in the view.".into());
    }
    let (plugin, info) = (view.plugin.clone(), view.info());
    registry::dispatch_from_phone(conn, &plugin, &info, t::UiEvent::Action(action), cx);
    Ok(())
}

/// `plugin` set or cleared its scene `name`: send it to the phones that
/// show it, at the next flush.
pub fn scene_changed(plugin: &str, name: &str, cx: &mut App) {
    let shown = cx.try_global::<RemoteViews>().is_some_and(|views| {
        views.views.values().any(|v| v.plugin == plugin && v.scenes.iter().any(|s| s == name))
    });
    if shown {
        cx.global_mut::<Remote>().dirty.views = true;
        arm_flush(cx);
    }
}

/// Render every view whose interests changed, and send what differs.
pub(super) fn refresh(cx: &mut App) {
    let keys: Vec<(u64, u64)> = cx.global::<RemoteViews>().views.keys().copied().collect();
    for key in keys {
        refresh_view(key, cx);
    }
}

/// Render one view if it needs it, and send the phone its new scenes and
/// tree, or `ViewGone` if it can't be shown any more.
fn refresh_view(key: (u64, u64), cx: &mut App) {
    // Out of the map while the plugin runs: nothing it does can reach it.
    let Some(mut view) = cx.global_mut::<RemoteViews>().views.remove(&key) else { return };
    let messages = match render(&mut view, key.1, cx) {
        Ok(messages) => {
            cx.global_mut::<RemoteViews>().views.insert(key, view);
            messages
        }
        Err(reason) => {
            interests::forget_view(view.view_id, cx);
            let gone = ServerMessage::Event(proto::Event::ViewGone {
                view: key.1,
                reason,
                not_offered: false,
            });
            encode(&gone).into_iter().collect()
        }
    };
    let remote = cx.global::<Remote>();
    match remote.conns.get(&key.0) {
        Some(conn) => {
            for message in messages {
                conn.out.send_json(message);
            }
        }
        // Closed meanwhile.
        None => closed(key.0, cx),
    }
}

/// `message` as the JSON the outbox sends, encoded once: what's measured
/// against the limits is what goes out.
fn encode(message: &ServerMessage) -> Result<String, String> {
    serde_json::to_string(message).map_err(|err| format!("The Mac couldn't encode it: {err}"))
}

/// What to send for `view` (the phone's `handle`) now, as JSON; an error
/// ends it, saying why.
fn render(view: &mut RemoteView, handle: u64, cx: &mut App) -> Result<Vec<String>, String> {
    if registry::generation(&view.plugin, cx) == 0 {
        return Err(format!("The plugin “{}” isn't running.", view.plugin));
    }
    let size = (view.width, view.height);
    // Its `view-info` (props hold a fence's whole source) only if it renders.
    let mut last = view.rendered.take();
    let rendered = render_view(&view.plugin, view.view_id, size, || view.info(), &mut last, cx);
    view.rendered = last;
    let mut images = std::mem::take(&mut cx.global_mut::<Remote>().images);
    let plugin = view.plugin.clone();
    let lookup = |name: &str| vector::lookup(&plugin, name, cx);
    let result = apply(view, handle, rendered, &lookup, &mut images);
    cx.global_mut::<Remote>().images = images;
    result
}

/// [`render`]'s outcome for `view`: the phone's new scenes (by `scene`,
/// which looks one up by name) and tree, if they changed.
fn apply(
    view: &mut RemoteView,
    handle: u64,
    rendered: Rendered,
    scene: &dyn Fn(&str) -> Option<std::sync::Arc<vector::Stored>>,
    images: &mut super::convert::Images,
) -> Result<Vec<String>, String> {
    let mut tree_changed = false;
    if let Rendered::Nodes { nodes, rebuilt } = rendered {
        let nodes = nodes.map_err(|err| format!("The plugin failed: {err}"))?;
        if rebuilt || view.nodes.as_ref() != Some(&nodes) {
            if !nodes.is_empty() {
                check_tree(&nodes)
                    .map_err(|why| format!("The plugin drew a broken tree: {why}"))?;
            }
            let converted = view_nodes::tree(&nodes, images);
            view.nodes = Some(nodes);
            tree_changed = view.sent.as_ref() != Some(&converted.nodes);
            view.sent = Some(converted.nodes);
            view.scenes = converted.scenes;
        }
    }
    // Scenes the phone lacks, before the tree that names them.
    let mut messages = Vec::new();
    let mut hotspots_changed = false;
    for name in &view.scenes {
        let Some(stored) = scene(name) else { continue };
        if view.scene_versions.get(name) == Some(&stored.version) {
            continue;
        }
        let converted = view_nodes::scene(&stored.scene);
        let hotspots: Vec<String> = converted
            .shapes
            .iter()
            .filter_map(|s| match s {
                wire::VectorShape::Hotspot(h) => Some(h.action.clone()),
                _ => None,
            })
            .collect();
        hotspots_changed |= view.hotspots.get(name) != Some(&hotspots);
        view.hotspots.insert(name.clone(), hotspots);
        view.scene_versions.insert(name.clone(), stored.version);
        let message = encode(&ServerMessage::Event(proto::Event::Scene {
            plugin: view.plugin.clone(),
            name: name.clone(),
            version: stored.version,
            scene: converted,
        }))?;
        if message.len() > proto::MAX_SCENE_BYTES {
            return Err(format!("Its picture “{name}” is too big to send to the phone."));
        }
        messages.push(message);
    }
    view.hotspots.retain(|name, _| view.scenes.contains(name));
    view.scene_versions.retain(|name, _| view.scenes.contains(name));
    if tree_changed || hotspots_changed {
        let nodes = view.sent.clone().unwrap_or_default();
        let shown = view.scenes.iter().filter_map(|name| view.hotspots.get(name)).flatten();
        let actions = Actions::of(&nodes, shown);
        view.previous = std::mem::replace(&mut view.actions, actions);
        if tree_changed {
            view.rev += 1;
            let event = proto::Event::View {
                view: handle,
                rev: view.rev,
                plugin: view.plugin.clone(),
                nodes,
            };
            let message = encode(&ServerMessage::Event(event))?;
            if message.len() > proto::MAX_TREE_BYTES {
                return Err("It drew more than the phone takes.".into());
            }
            messages.push(message);
        }
    }
    Ok(messages)
}

/// What the Mac does of the effects of handling a tap on remote connection
/// `conn`'s phone: a copy goes to the phone's clipboard; what would land on
/// the Mac's screen (opening things, panes, focus, modals, dialogs, layouts,
/// scrolling, screenshots, pictures on the clipboard) is dropped, for now
/// (T-egkd opens references on the phone). The rest (renders, timers,
/// storage, threads, host calls) as usual. Commands and calls to plugins
/// it asks for run with the phone as origin too (see `registry::defer_effects`).
pub fn phone_effects(conn: u64, effects: Vec<Effect>, cx: &mut App) -> Vec<Effect> {
    effects
        .into_iter()
        .filter(|effect| match on_phone(effect) {
            OnPhone::Keep => true,
            OnPhone::Drop => false,
            OnPhone::CopyText(text) => {
                if let Some(c) = cx.try_global::<Remote>().and_then(|r| r.conns.get(&conn)) {
                    let event = proto::Event::CopyText { text: text.to_owned() };
                    c.out.send(&ServerMessage::Event(event));
                }
                false
            }
        })
        .collect()
}

enum OnPhone<'e> {
    Keep,
    Drop,
    CopyText(&'e str),
}

/// Where an effect of a phone's tap goes. No `_` arm: a new effect must be
/// placed by hand.
fn on_phone(effect: &Effect) -> OnPhone<'_> {
    use OnPhone::{Drop, Keep};
    match effect {
        Effect::Copy(text) => OnPhone::CopyText(text),
        // The Mac's screen: windows, panes, focus, dialogs, scrolling.
        Effect::SelectThread(_)
        | Effect::NewThread(_)
        | Effect::NewPaneThread(_)
        | Effect::OpenFolder
        | Effect::PickFiles(..)
        | Effect::PickFolder(..)
        | Effect::FocusInput(_)
        | Effect::FocusView(_)
        | Effect::FocusViewItself(_)
        | Effect::SelectInput(_)
        | Effect::CaptureKeys(_)
        | Effect::ConfirmProfileReset
        | Effect::Relaunch
        | Effect::Update(_)
        | Effect::CopyImage(_)
        | Effect::OpenUrl(_)
        | Effect::Open(..)
        | Effect::OpenChoosing(_)
        | Effect::OpenInTab(_)
        | Effect::Close(_)
        | Effect::Visit(_)
        | Effect::OpenModal(..)
        | Effect::OpenFullscreen(..)
        | Effect::OpenBlocking(..)
        | Effect::CloseModal
        | Effect::SetModifierHint(..)
        | Effect::WatchModifiers(..)
        | Effect::SetToastPanel(_)
        | Effect::SetLayout(_)
        | Effect::ScrollToChild(..)
        | Effect::ScrollToNode(_)
        | Effect::WebviewShow(..)
        | Effect::WebviewFocus(_)
        | Effect::Screenshot(..)
        | Effect::VectorZoom(..)
        | Effect::FileViewScroll(..)
        | Effect::FileViewReveal(..) => Drop,
        // The plugin's own state, the app's data and host calls.
        Effect::EnsureProject(_)
        | Effect::ProbeCommands(..)
        | Effect::ProjectCommands(..)
        | Effect::DeleteThread(_)
        | Effect::ArchiveThread(_)
        | Effect::UnarchiveThread(_)
        | Effect::MoveProject(..)
        | Effect::RemoveProject(_)
        | Effect::SetProjectIcon(..)
        | Effect::SyncProjectName(_)
        | Effect::MoveThread(..)
        | Effect::MoveThreadToFolder(..)
        | Effect::Send { .. }
        | Effect::Interrupt(_)
        | Effect::StopTask(..)
        | Effect::QueueMessage { .. }
        | Effect::Unqueue(..)
        | Effect::SendQueued(..)
        | Effect::ForkThread(_)
        | Effect::ForkThreadAt { .. }
        | Effect::SetModel(..)
        | Effect::SetEffort(..)
        | Effect::RenameThread(..)
        | Effect::SetMode(..)
        | Effect::AnswerPermission { .. }
        | Effect::AnswerQuestion { .. }
        | Effect::ToggleExpanded(..)
        | Effect::ImportAttachments(..)
        | Effect::InstallToolchain
        | Effect::RemoveToolchain
        | Effect::SetViewKeys(_)
        | Effect::ListDrops(_)
        | Effect::WatchDrags(_)
        | Effect::WatchReferences(_)
        | Effect::DragCards(_)
        | Effect::GlideNodes(_)
        | Effect::DividerClicks(_)
        | Effect::Sliders(_)
        | Effect::ScopeCommands(_)
        | Effect::SetCommandState(..)
        | Effect::SetMenus(_)
        | Effect::RefreshHostChanges
        | Effect::RefreshUsageOverview(..)
        | Effect::SetAppIcon(_)
        | Effect::SetInputText(..)
        | Effect::ReplaceInputRange(..)
        | Effect::SetInputChips(..)
        | Effect::SetMentionables(_)
        | Effect::Extend(_)
        | Effect::RequestRender
        | Effect::VectorScene(_)
        | Effect::SetTimer(..)
        | Effect::Notify(..)
        | Effect::WithdrawNotification(_)
        | Effect::DismissNotification(_)
        | Effect::ActivateNotification(..)
        | Effect::RunCommand(_)
        | Effect::CallPlugin(..)
        | Effect::ReloadPlugin(_)
        | Effect::SetTheme(_)
        | Effect::SetPluginEnabled(..)
        | Effect::RecheckRequirements
        | Effect::SetPluginLiveReload(..)
        | Effect::ClaudeConfigChanged
        | Effect::ProvidersChanged { .. }
        | Effect::ImportsChanged
        | Effect::ImportRefresh
        | Effect::ImportLoad(..)
        | Effect::ImportCreate(..)
        | Effect::CustomizePlugin(_)
        | Effect::CreatePlugin(..)
        | Effect::MergePluginUpdate(_)
        | Effect::ResetPlugin(_)
        | Effect::RequestCapability(..)
        | Effect::SetCapability(..)
        | Effect::SetProjectTrust(..)
        | Effect::FollowFile(_)
        | Effect::FileViewKeys(_)
        | Effect::FileViewLanguage(..)
        | Effect::FileViewWrap(..)
        | Effect::BackdropBlur(..)
        | Effect::SetBlur(_)
        | Effect::SetMotion { .. }
        | Effect::SetFonts { .. }
        | Effect::SetTextSize { .. }
        | Effect::SetKeybinding(..)
        | Effect::PublishCatalog(_)
        | Effect::SetOffscreen(_)
        | Effect::SetWorkspaceContext(_)
        | Effect::Watch(..)
        | Effect::MoveToWorktree { .. }
        | Effect::WorktreeThread { .. }
        | Effect::StartThread { .. }
        | Effect::Subscribe(_)
        | Effect::SubscribeView(..)
        | Effect::Changed(_)
        | Effect::LogToDiskChanged
        | Effect::Remote(_) => Keep,
    }
}

/// Why a listed panel doesn't mount with what the phone sent.
fn refusal(offer: &proto::PanelOffer, project: Option<&str>) -> String {
    let title = &offer.title;
    match (offer.scope, &offer.project) {
        (proto::PanelScope::App, _) => {
            format!("“{title}” is the whole app's: it takes no project or conversation.")
        }
        (_, Some(own)) if project.is_none_or(|p| !offer.serves(p)) => {
            format!("“{title}” is only for the project at {own}.")
        }
        (proto::PanelScope::Project, _) if project.is_none() => {
            format!("“{title}” is shown for a project.")
        }
        (proto::PanelScope::Project, _) => format!("“{title}” takes no conversation."),
        (proto::PanelScope::Thread, _) => format!("“{title}” is shown for a conversation."),
        (proto::PanelScope::Unknown, _) => format!("“{title}” isn't for the phone."),
    }
}

/// What a Welcome and `Event::Catalog` say: the code block languages
/// running plugins draw, and their panels with a phone layout.
pub(super) fn catalog(cx: &App) -> proto::Catalog {
    let Some(registry) = cx.try_global::<registry::PluginRegistry>() else {
        return proto::Catalog::default();
    };
    let config = cx.global::<crate::plugins::config::UiConfig>();
    let fences = registry
        .fence_claims(config)
        .into_iter()
        .filter_map(|(language, panel)| {
            let (plugin, panel) = registry::split_qualified(&panel)?;
            Some(proto::FenceClaim { language, plugin: plugin.to_owned(), panel: panel.to_owned() })
        })
        .collect();
    let panels = registry
        .phone_panels(config)
        .into_iter()
        .map(|p| proto::PanelOffer {
            plugin: p.plugin,
            panel: p.panel,
            title: p.title,
            project: p.project,
            scope: match p.scope {
                t::PanelScope::App => proto::PanelScope::App,
                t::PanelScope::Project => proto::PanelScope::Project,
                t::PanelScope::Thread => proto::PanelScope::Thread,
            },
            icon: p.icon,
        })
        .collect();
    proto::Catalog { fences, panels }
}

/// A built-in icon as a vector scene (`Request::Icon`), its strokes and
/// fills in the text color (`current`). Parses the SVG the first time a name
/// is asked for: not on the main thread.
pub fn icon(name: &str) -> Option<wire::VectorScene> {
    static ICONS: Mutex<Option<HashMap<String, wire::VectorScene>>> = Mutex::new(None);
    let cached = |icons: &mut Option<HashMap<String, wire::VectorScene>>| {
        icons.get_or_insert_with(HashMap::new).get(name).cloned()
    };
    if let Some(found) = cached(&mut ICONS.lock().unwrap_or_else(PoisonError::into_inner)) {
        return Some(found);
    }
    // Only names that exist are kept, so asking for made-up ones can't grow it.
    let scene = icon_scene(name)?;
    ICONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(HashMap::new)
        .insert(name.to_owned(), scene.clone());
    Some(scene)
}

fn icon_scene(name: &str) -> Option<wire::VectorScene> {
    use gpui::AssetSource as _;
    use resvg::usvg::{self, tiny_skia_path::PathSegment};
    if name.len() > 64 {
        return None;
    }
    let svg = crate::ui::icons::Assets.load(&format!("icons/{name}.svg")).ok().flatten()?;
    let tree = usvg::Tree::from_data(&svg, &usvg::Options::default()).ok()?;
    let current = || wire::Color::Token("current".into());
    let mut shapes = Vec::new();
    let mut stack = vec![tree.root()];
    while let Some(group) = stack.pop() {
        for node in group.children() {
            let path = match node {
                usvg::Node::Group(group) => {
                    stack.push(group);
                    continue;
                }
                usvg::Node::Path(path) => path,
                usvg::Node::Image(_) | usvg::Node::Text(_) => continue,
            };
            let Some(data) = path.data().clone().transform(path.abs_transform()) else { continue };
            let paint = wire::VectorPaint {
                fill: path.fill().map(|_| current()),
                stroke: path.stroke().map(|_| current()),
                stroke_width: path.stroke().map_or(0., |s| s.width().get()),
                dash: None,
            };
            // One path per subpath: the protocol's paths start once.
            let mut open: Option<wire::VectorPath> = None;
            let mut last = (0., 0.);
            let flush = |open: &mut Option<wire::VectorPath>, shapes: &mut Vec<_>| {
                if let Some(p) = open.take() {
                    shapes.push(wire::VectorShape::Path(p));
                }
            };
            for segment in data.segments() {
                match segment {
                    PathSegment::MoveTo(p) => {
                        flush(&mut open, &mut shapes);
                        last = (p.x, p.y);
                        open = Some(wire::VectorPath {
                            start: last,
                            segments: Vec::new(),
                            closed: false,
                            arrow: false,
                            paint: paint.clone(),
                        });
                    }
                    PathSegment::LineTo(p) => {
                        last = (p.x, p.y);
                        if let Some(o) = &mut open {
                            o.segments.push(wire::VectorSegment::LineTo(last));
                        }
                    }
                    PathSegment::QuadTo(c, p) => {
                        // As a cubic: control points two thirds of the way.
                        let c1 =
                            (last.0 + (c.x - last.0) * 2. / 3., last.1 + (c.y - last.1) * 2. / 3.);
                        let c2 = (p.x + (c.x - p.x) * 2. / 3., p.y + (c.y - p.y) * 2. / 3.);
                        last = (p.x, p.y);
                        if let Some(o) = &mut open {
                            o.segments.push(wire::VectorSegment::CubicTo((c1, c2, last)));
                        }
                    }
                    PathSegment::CubicTo(c1, c2, p) => {
                        last = (p.x, p.y);
                        if let Some(o) = &mut open {
                            o.segments.push(wire::VectorSegment::CubicTo((
                                (c1.x, c1.y),
                                (c2.x, c2.y),
                                last,
                            )));
                        }
                    }
                    PathSegment::Close => {
                        if let Some(o) = &mut open {
                            o.closed = true;
                        }
                        flush(&mut open, &mut shapes);
                    }
                }
            }
            flush(&mut open, &mut shapes);
        }
    }
    Some(wire::VectorScene { width: 24., height: 24., fit: wire::VectorFit::Contain, shapes })
}

/// For tests elsewhere: a full connection `conn` with remote views, and a
/// way to read the messages queued for it (as JSON).
#[cfg(test)]
pub fn test_connection(conn: u64, cx: &mut App) -> impl Fn() -> Vec<String> + use<> {
    let (outbox, rx, _) = super::server::Outbox::detached();
    let (tx, _rx) = futures::channel::mpsc::unbounded();
    let mut remote = Remote::new(tx);
    remote.conns.insert(
        conn,
        super::Conn {
            via: super::server::Via::Lan,
            device: "d1".into(),
            mode: proto::Mode::Full,
            out: outbox,
            open: HashMap::new(),
        },
    );
    cx.set_global(remote);
    init(cx);
    move || {
        rx.try_iter()
            .filter_map(|out| match out {
                super::server::Out::Message(json, _) => Some(json),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "views_tests.rs"]
mod tests;
