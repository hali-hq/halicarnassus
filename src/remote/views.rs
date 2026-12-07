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
//! - **Interactive (T-egkd):** each view keeps its own text per input
//!   (`Request::ViewInput`), renders list rows on request
//!   (`Request::ListRows`), lists its plugin's commands
//!   (`Event::ViewCommands`), and serves its terminals' screens and files'
//!   lines off the main thread. See "Interactive panels" in
//!   `docs/design/phone-plugin-views.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use gpui::{App, Global, Subscription};
use hal_remote_proto::{self as proto, ServerMessage, view as wire};

use super::convert::Staged;
use super::view_nodes::{self, Actions, Named};
use super::view_pace;
use super::{Remote, arm_flush};
use crate::plugins::registry::{self, MountContext, PhoneOrigin, RemoteOrigin, RenderEpoch};
use crate::plugins::runtime::{Effect, t};
use crate::plugins::view::{Rendered, check_tree, render_item, render_view};
use crate::plugins::{interests, vector};

/// The phone's views, by connection and the phone's handle for each.
#[derive(Default)]
pub struct RemoteViews {
    views: BTreeMap<(u64, u64), RemoteView>,
    /// What the phone is offered, as last built (`catalog_changed`): what
    /// it may mount. Mirrors `SHARED.catalog`, which connection threads
    /// read for the Welcome: `catalog_changed` sets both.
    catalog: proto::Catalog,
    /// What a computer that may use panels is offered (`computer_catalog`):
    /// what its desktop mounts are checked against. Mirrors
    /// `SHARED.computer_catalog`, as `catalog` does the phone's.
    computer_catalog: proto::Catalog,
    /// What `host::phone-views` lists of each view, by the same key: kept
    /// apart from `views`, which a view leaves while it renders.
    listed: BTreeMap<(u64, u64), t::ViewEntry>,
    /// Plugins whose phone views changed and haven't heard
    /// `phone-views-changed` yet.
    unheard: BTreeSet<String>,
    /// Plugins that have read their phone views (`host::phone-views`): only
    /// they hear `phone-views-changed`, so a code block's view mounting as
    /// the phone scrolls wakes nobody else. A cell: host calls read the app.
    listening: std::cell::RefCell<BTreeSet<String>>,
    /// Connections that have sent `Request::FocusView` at least once. Until a
    /// connection does, its desktop views report as focused so older clients
    /// that never send focus messages keep showing key hints.
    seen_focus: HashSet<u64>,
    /// Each connection's budget for payload events ([`spend`]).
    budgets: HashMap<u64, view_pace::Budget>,
    /// Hovers and slider stops accepted and not dispatched yet, and whether
    /// the timer that dispatches them is set ([`pace`]).
    paced: view_pace::Coalesced,
    paced_armed: bool,
    _epoch: Option<Subscription>,
}

impl Global for RemoteViews {}

impl RemoteViews {
    /// Whether the catalog `view` goes by still offers it: the computer
    /// catalog for a desktop view, the phone's for the rest.
    fn offers(&self, view: &RemoteView) -> bool {
        if view.form_factor == t::FormFactor::Desktop {
            self.computer_catalog.offers_desktop(&view.reference, view.project.as_deref())
        } else {
            self.catalog.offers(&view.reference, view.project.as_deref(), view.thread.as_deref())
        }
    }
}

/// How a view went, as its `Event::ViewGone` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gone {
    /// For good: it failed, or what it was for went.
    Failed,
    /// Not offered now: mounted again when a catalog offers it.
    NotOffered,
}

#[allow(clippy::struct_excessive_bools, reason = "Independent view state and a negotiated feature")]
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
    /// A desktop view on a connection granted `DesktopEvents`.
    events: bool,
    /// The project and thread the phone shows it for (`view-info.project`,
    /// `view-info.thread`).
    project: Option<String>,
    thread: Option<String>,
    /// The parent view's slot it fills, for a panel another one mounts.
    slot: Option<proto::SlotOf>,
    /// A panel in a slot mounted before the plugins loaded (after a
    /// restart in place): checked, and drawn, once they have.
    pending: bool,
    /// The epoch, plugin generation and size of its last render.
    rendered: Option<(u64, u64, (f32, f32))>,
    /// The tree the phone has, as the plugin rendered it, as converted
    /// (`base`, its inputs empty), as sent (its inputs' text in), and its
    /// revision.
    nodes: Option<Vec<t::Node>>,
    base: Option<Vec<wire::ViewNode>>,
    sent: Option<Vec<wire::ViewNode>>,
    rev: u64,
    /// Its text inputs' text in this view, by input id: the phone's, or
    /// what the plugin set while handling it.
    inputs: HashMap<String, PhoneInput>,
    /// An input's text changed since the tree was last sent.
    inputs_changed: bool,
    /// What the current and the previous tree name (inputs, lists,
    /// terminals, files): what the phone may ask about.
    named: Named,
    named_before: Named,
    /// The list rows the phone was sent, by list and key: at most
    /// [`proto::MAX_ROWS_HELD`] a list, the latest asked for.
    rows: HashMap<String, HashMap<String, SentRow>>,
    /// Counts rows asked for ([`SentRow::asked`]).
    rows_asked: u64,
    /// The commands it was sent (`Event::ViewCommands`).
    commands: Option<Vec<wire::ViewCommand>>,
    /// The keys a desktop view was sent (`Event::ViewKeys`): what
    /// `Request::ViewKey` may name.
    keys: Option<Vec<wire::KeyOffer>>,
    /// The pictures its tree (as converted) names, and those of a tree sent
    /// since they were last offered ([`offer_images`]).
    base_images: Vec<(String, Staged)>,
    unoffered: Vec<(String, Staged)>,
    /// The pictures its trees and rows were sent, by ref, with exactly what
    /// each stands for: what its connection may fetch of a view's pictures
    /// ([`offered_image`]). The last [`MAX_OFFERED_IMAGES`], oldest first
    /// in `offered_order`.
    offered: HashMap<String, Staged>,
    offered_order: std::collections::VecDeque<String>,
    /// Its plugin's sliders its trees were converted by (a desktop view
    /// with payload events): a slider's insides aren't drawn, so aren't sent.
    sliders: Vec<(String, u32)>,
    /// The behaviours it was sent (`Event::ViewBehaviours`).
    behaviours: Option<wire::Behaviours>,
    /// Whether this desktop view currently has keyboard focus on the client.
    focused: bool,
    /// The terminal it shows was pinned for its device (`closing::pin`),
    /// so the shell parks rather than ends when the view goes: by the
    /// terminal plugin's instance of this generation.
    pinned: Option<u64>,
    /// The client's overridden keybindings for this view's declared keys
    /// (`Request::ViewKeybindings`), empty when it uses defaults.
    client_keys: std::sync::Arc<BTreeMap<String, Vec<String>>>,
    /// Terminals the phone was told have new output and hasn't asked
    /// about since (`Event::TerminalOutput`, once until it does).
    told: HashSet<String>,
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

/// A text input's text in a phone's view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PhoneInput {
    text: String,
    /// The phone's last edit applied (its `seq`).
    edit: u64,
    /// Times the plugin set the text itself.
    reset: u64,
}

/// A list row the phone was sent.
#[derive(Debug, Default)]
struct SentRow {
    /// When it was last asked for, by the view's own counter: the oldest
    /// go past [`proto::MAX_ROWS_HELD`].
    asked: u64,
    /// What it may fire.
    actions: Actions,
    /// The scenes it shows.
    scenes: Vec<String>,
    /// Its slots: id, what each shows and with what props.
    slots: Vec<(String, String, String)>,
}

impl RemoteView {
    /// Whether its tree, the one before or a row it was sent has slot `id`
    /// showing `show` with `props`.
    fn shows_slot(&self, id: &str, show: &str, props: &str) -> bool {
        self.named.shows_slot(id, show, props)
            || self.named_before.shows_slot(id, show, props)
            || (self.rows.values().flat_map(HashMap::values))
                .any(|r| r.slots.iter().any(|(i, s, p)| i == id && s == show && p == props))
    }

    /// Whether the phone may fire `action`: the tree (or the one before)
    /// offered it, or a row it was sent did.
    fn allows(&self, action: &str) -> bool {
        self.actions.allows(action)
            || self.previous.allows(action)
            || self.rows.values().flat_map(HashMap::values).any(|r| {
                // Its scenes' hotspots as the phone has them now (a scene
                // may change after the row was sent).
                r.actions.allows(action)
                    || (r.scenes.iter().filter_map(|n| self.hotspots.get(n)).flatten())
                        .any(|h| h == action)
            })
    }

    /// Whether the tree, the one before, or a row it was sent has this handler.
    fn has_handler(&self, kind: wire::EventKind, action: &str) -> bool {
        self.actions.has(kind, action)
            || self.previous.has(kind, action)
            || self.rows.values().flat_map(HashMap::values).any(|r| r.actions.has(kind, action))
    }

    /// Whether the tree, the one before, or a row draws slider `prefix` of
    /// `sliders` (its plugin's), as this Mac's renderer would.
    fn draws_slider(&self, sliders: &[(String, u32)], prefix: &str) -> bool {
        [&self.actions, &self.previous]
            .into_iter()
            .chain(self.rows.values().flat_map(HashMap::values).map(|r| &r.actions))
            .any(|actions| actions.draws_slider(sliders, prefix))
    }

    /// Every scene its tree and rows show, each once.
    fn shown_scenes(&self) -> Vec<String> {
        let mut names = self.scenes.clone();
        for row in self.rows.values().flat_map(HashMap::values) {
            for name in &row.scenes {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
        }
        names
    }

    /// Its origin, as connection `conn`'s view `handle`: a desktop view's
    /// with its mount ([`MountContext`]). `seen_focus`: whether `conn` has
    /// sent `Request::FocusView` at least once (older clients that never send
    /// it treat every desktop view as focused).
    fn origin(&self, conn: u64, handle: u64, seen_focus: bool) -> RemoteOrigin {
        let mount = (self.form_factor == t::FormFactor::Desktop).then(|| MountContext {
            view_id: self.view_id,
            project: self.project.clone(),
            thread: self.thread.clone(),
            focused: !seen_focus || self.focused,
            keybindings: self.client_keys.clone(),
        });
        RemoteOrigin { origin: PhoneOrigin { conn, view: handle }, mount }
    }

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
    let computer_catalog = computer_catalog(cx);
    cx.set_global(RemoteViews {
        views: BTreeMap::new(),
        catalog,
        computer_catalog,
        listed: BTreeMap::new(),
        unheard: BTreeSet::new(),
        listening: std::cell::RefCell::default(),
        seen_focus: HashSet::new(),
        budgets: HashMap::new(),
        paced: view_pace::Coalesced::default(),
        paced_armed: false,
        _epoch: Some(epoch),
    });
    crate::processes::on_output(cx, |plugin, process, _end, cx| {
        process_output(plugin, process, cx);
    });
}

/// The catalogs changed: what phones and computers may mount from now on.
/// A mounted view its connection's catalog no longer offers (its plugin
/// stopped, or reloaded without that layout) goes, with `Event::ViewGone`
/// and `not_offered`: the client mounts it again if a later catalog offers
/// it. Each view goes by its own catalog: a desktop view by the computer
/// catalog, the rest by the phone's.
/// The phone catalog as last built (`set_catalog`).
pub(super) fn phone_catalog(cx: &App) -> proto::Catalog {
    cx.try_global::<RemoteViews>().map(|v| v.catalog.clone()).unwrap_or_default()
}

pub(super) fn set_catalog(catalog: proto::Catalog, computer: proto::Catalog, cx: &mut App) {
    if !cx.has_global::<RemoteViews>() {
        return;
    }
    let views = cx.global_mut::<RemoteViews>();
    views.catalog = catalog;
    views.computer_catalog = computer;
    // Slot panels go with their parent. Desktop launchers need the
    // viewer's opt-in even in a slot, and standalone desktop resources
    // also need a panel that may show them.
    let views = cx.global::<RemoteViews>();
    let gone: Vec<(u64, u64)> = views
        .views
        .iter()
        .filter(|(_, v)| {
            if v.form_factor != t::FormFactor::Desktop || v.reference.starts_with("panel:") {
                return v.slot.is_none() && !views.offers(v);
            }
            let project = v.project.as_deref();
            if proto::view::is_launcher(&v.reference)
                && (v.reference == NEW_TERMINAL
                    || !views.computer_catalog.offers_entry_from(&v.reference, project, &v.plugin))
            {
                return true;
            }
            v.slot.is_none()
                && slot_panel(&format!("{}/{}", v.plugin, v.surface), v.form_factor, project, cx)
                    .is_err()
        })
        .map(|(key, _)| *key)
        .collect();
    for key in gone {
        let Some(view) = cx.global_mut::<RemoteViews>().views.remove(&key) else { continue };
        ended(key, view.view_id, cx);
        let reason = "The remote computer doesn't offer this panel any more.";
        send_gone(key, reason, Gone::NotOffered, cx);
        end_children(key, Some(Gone::NotOffered), cx);
    }
    // The plugins changed: panels in slots that waited for them may draw.
    if cx.global::<RemoteViews>().views.values().any(|v| v.pending) {
        cx.global_mut::<Remote>().dirty.views = true;
        arm_flush(cx);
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
    end(gone, "Its project was removed from the remote computer.", cx);
}

/// The threads the client was sent changed: views mounted for one that's
/// gone end (`Event::ViewGone`).
pub(super) fn threads_changed(cx: &mut App) {
    let threads = &cx.global::<Remote>().sent_threads;
    let gone = views_where(|v| v.thread.as_ref().is_some_and(|t| !threads.contains_key(t)), cx);
    end(gone, "Its conversation was removed from the remote computer.", cx);
}

fn views_where(pick: impl Fn(&RemoteView) -> bool, cx: &App) -> Vec<(u64, u64)> {
    let Some(views) = cx.try_global::<RemoteViews>() else { return Vec::new() };
    views.views.iter().filter(|(_, v)| pick(v)).map(|(key, _)| *key).collect()
}

/// Forget these views and tell their phones, for good (not `not_offered`).
fn end(keys: Vec<(u64, u64)>, reason: &str, cx: &mut App) {
    for key in keys {
        let Some(view) = cx.global_mut::<RemoteViews>().views.remove(&key) else { continue };
        ended(key, view.view_id, cx);
        send_gone(key, reason, Gone::Failed, cx);
        end_children(key, Some(Gone::Failed), cx);
    }
}

/// Whether connection `conn` may use this Mac's panels: it's a paired
/// computer's, granted `DesktopViews` at its Welcome (its device paired as
/// a computer), and the device is still paired.
fn desktop_allowed(conn: u64, cx: &App) -> bool {
    cx.try_global::<Remote>()
        .and_then(|r| r.conns.get(&conn))
        .is_some_and(|c| c.granted.desktop && super::still_paired(&c.device))
}

/// Checked on every request about a view: a desktop view only for a
/// paired computer's connection.
fn check_grant(conn: u64, view: &RemoteView, cx: &App) -> Result<(), String> {
    if view.form_factor == t::FormFactor::Desktop && !desktop_allowed(conn, cx) {
        return Err(NOT_A_COMPUTER.into());
    }
    Ok(())
}

/// Checked on every payload request: a desktop view of a paired computer's
/// connection granted `DesktopEvents`.
fn check_events(conn: u64, view: &RemoteView, cx: &App) -> Result<(), String> {
    if view.form_factor != t::FormFactor::Desktop || !view.events {
        return Err("That view doesn't take these events.".into());
    }
    check_grant(conn, view, cx)
}

/// What a connection that isn't a paired computer's is told when it asks
/// for a desktop view.
const NOT_A_COMPUTER: &str = "A remote device can't mount a view as the host computer's.";

/// Tell view `key`'s phone it went.
fn send_gone(key: (u64, u64), reason: &str, how: Gone, cx: &App) {
    let gone = ServerMessage::Event(proto::Event::ViewGone {
        view: key.1,
        reason: reason.to_owned(),
        not_offered: how == Gone::NotOffered,
    });
    if let (Some(conn), Ok(json)) = (cx.global::<Remote>().conns.get(&key.0), encode(&gone)) {
        conn.out.send_json(json);
    }
}

/// The views in `parent`'s slots (and theirs) go with it: told so as
/// `told` says (`NotOffered`: it waits for its parent to come back), or
/// not told when the phone unmounted the parent (`None`: it drops them too).
fn end_children(parent: (u64, u64), told: Option<Gone>, cx: &mut App) {
    let children: Vec<(u64, u64)> = (cx.global::<RemoteViews>().views)
        .range((parent.0, 0)..=(parent.0, u64::MAX))
        .filter(|(_, v)| v.slot.as_ref().is_some_and(|s| s.parent == parent.1))
        .map(|(key, _)| *key)
        .collect();
    for key in children {
        let Some(view) = cx.global_mut::<RemoteViews>().views.remove(&key) else { continue };
        ended(key, view.view_id, cx);
        if let Some(how) = told {
            send_gone(key, "The panel it was in went.", how, cx);
        }
        end_children(key, told, cx);
    }
}

/// The views in `parent`'s slots that neither its tree, the one before nor
/// a row it was sent shows any more go, told for good: the phone drops them with the tree
/// it was sent, and they'd count against [`proto::MAX_VIEWS`] meanwhile.
fn prune_children(parent: (u64, u64), cx: &mut App) {
    let views = cx.global::<RemoteViews>();
    let Some(view) = views.views.get(&parent) else { return };
    let shown = |v: &RemoteView| {
        let slot = v.slot.as_ref().map_or("", |s| s.id.as_str());
        view.shows_slot(slot, &v.reference, &v.props)
    };
    let gone: Vec<(u64, u64)> = (views.views.range((parent.0, 0)..=(parent.0, u64::MAX)))
        .filter(|(_, v)| v.slot.as_ref().is_some_and(|s| s.parent == parent.1) && !shown(v))
        .map(|(key, _)| *key)
        .collect();
    end(gone, "The panel it was in doesn't show it any more.", cx);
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
    /// The slot of another of its views it fills (`Request::MountView`'s
    /// `slot`).
    pub slot: Option<proto::SlotOf>,
}

/// `Request::MountView`: check `show` is something the catalog offers the
/// phone with this project and thread, by its scope ([`proto::Catalog::offers`]),
/// render it and send its tree. A thread's view gets the thread's own
/// project. A listed panel with a project or thread its scope doesn't take
/// is a [`Refused::Error`]; one the catalog doesn't list now (its plugin may
/// not have loaded) is [`Refused::NotOffered`]. A panel in a slot goes by
/// its parent's tree instead ([`mount_slot`]).
pub(super) fn mount(conn: u64, handle: u64, mut m: Mount, cx: &mut App) -> Result<(), Refused> {
    let views = &cx.global::<RemoteViews>().views;
    if views.contains_key(&(conn, handle)) {
        return Err(Refused::Error("That view is mounted already.".into()));
    }
    if views.range((conn, 0)..=(conn, u64::MAX)).count() >= proto::MAX_VIEWS {
        let many = format!("A remote device may show {} plugin views at once.", proto::MAX_VIEWS);
        return Err(Refused::Error(many));
    }
    // A phone's view gets a phone's layout: never one meant for the Mac's
    // window, which may take what a phone shouldn't. A paired computer gets
    // the desktop layout.
    let desktop = m.form_factor == proto::FormFactor::Desktop;
    if desktop && !desktop_allowed(conn, cx) {
        return Err(Refused::Error(NOT_A_COMPUTER.into()));
    }
    if let Some(slot) = m.slot.take() {
        let child = mount_slot(conn, &mut m, &slot, cx)?;
        if child.form == t::FormFactor::Desktop {
            let catalog = &cx.global::<RemoteViews>().computer_catalog;
            check_desktop_launcher(&m, &child.plugin, catalog)?;
        }
        insert(conn, handle, child, m, Some(slot), cx);
        return Ok(());
    }
    let child = resolve_root(&mut m, cx)?;
    insert(conn, handle, child, m, None, cx);
    Ok(())
}

/// What a root mount (not in a slot) of `m` shows, by the same checks a
/// mount goes by: the project and thread sent to this connection, the
/// catalog that offers it, and for a desktop view the computer catalog,
/// the resolver and panel policy. A thread's view gets the thread's own
/// project. Changes nothing but `m`'s project and thread (as the plugin
/// is told them).
fn resolve_root(m: &mut Mount, cx: &App) -> Result<Child, Refused> {
    let desktop = m.form_factor == proto::FormFactor::Desktop;
    if let Some(project) = &m.project
        && !cx.global::<Remote>().sent_projects.iter().any(|p| p.path == *project)
    {
        return Err(Refused::Error(format!("There's no project at {project}.")));
    }
    // A paired computer's pane shown for a thread that has gone since (it
    // was deleted, or a restart lost a draft): a panel that isn't the
    // thread's own (Files, Changes) still shows its project.
    let gone =
        m.thread.as_ref().is_some_and(|t| !cx.global::<Remote>().sent_threads.contains_key(t));
    if gone && desktop && m.project.is_some() {
        let catalog = &cx.global::<RemoteViews>().computer_catalog;
        let threads = catalog
            .desktop_offer(&m.show, m.project.as_deref())
            .is_some_and(|(offer, _)| offer.scope == proto::PanelScope::Thread);
        if !threads {
            m.thread = None;
        }
    }
    if let Some(thread) = &m.thread {
        let Some(summary) = cx.global::<Remote>().sent_threads.get(thread) else {
            return Err(Refused::Error(
                "That conversation isn't on the remote computer any more.".into(),
            ));
        };
        // The plugin is told the thread and its project, whatever the phone said.
        if m.project.as_ref().is_some_and(|p| *p != summary.project) {
            let theirs = &summary.project;
            return Err(Refused::Error(format!("Conversation {thread} is in {theirs}.")));
        }
        m.project = Some(summary.project.clone());
    }
    // The "No project" group isn't a folder: no panel shows it as a
    // project, nor its threads' (their folders aren't a device's to browse).
    if m.project.as_deref() == Some(proto::PROJECTLESS_KEY) {
        return Err(Refused::Error(NO_PROJECT_PANELS.into()));
    }
    let remote = cx.global::<RemoteViews>();
    if m.show.split_once(':').is_none_or(|(kind, _)| kind.is_empty()) {
        return Err(Refused::Error(format!("“{}” isn't a reference (kind:id).", m.show)));
    }
    if desktop && m.show == NEW_TERMINAL {
        // Never mounted: a launcher's render would start a shell. A
        // computer opens one with `Request::TerminalCreate` (`terminals`).
        return Err(Refused::Error(NEW_TERMINAL_REFUSAL.into()));
    }
    if desktop && !m.show.starts_with("panel:") {
        // A file, a terminal or another reference one of this Mac's panels
        // opened for the computer (`Event::Open`): the panel that shows that
        // kind here, if a computer may have it.
        let found = registry::resolve_reference(&m.show, cx).and_then(|panel| {
            slot_panel(&panel, t::FormFactor::Desktop, m.project.as_deref(), cx)?;
            Ok(panel)
        });
        let panel = match found {
            Ok(panel) => panel,
            Err(_) if !registry::plugins_ready(cx) => {
                return Err(Refused::NotOffered("The remote computer is still starting.".into()));
            }
            Err(why) => return Err(Refused::NotOffered(why)),
        };
        let (plugin, surface) = registry::split_qualified(&panel)
            .ok_or_else(|| Refused::Error(format!("No panel “{panel}”.")))?;
        check_desktop_launcher(&m, plugin, &remote.computer_catalog)?;
        return Ok(Child {
            plugin: plugin.to_owned(),
            surface: surface.to_owned(),
            form: t::FormFactor::Desktop,
            pending: false,
        });
    }
    if desktop {
        // By the computer catalog: what the Mac's window offers, with any
        // context. Not listed: its plugin may not have loaded yet.
        let Some((offer, panel)) =
            remote.computer_catalog.desktop_offer(&m.show, m.project.as_deref())
        else {
            let why = format!("“{}” isn't offered to other computers.", m.show);
            return Err(Refused::NotOffered(why));
        };
        let (plugin, surface) = (offer.plugin.clone(), panel.to_owned());
        let form = t::FormFactor::Desktop;
        return Ok(Child { plugin, surface, form, pending: false });
    }
    // By the catalog, not `resolve_reference`, which goes by the Mac's
    // active thread for scoped plugins: the phone says which project.
    let catalog = &remote.catalog;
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
    let form = form_factor(m.form_factor);
    Ok(Child { plugin, surface, form, pending: false })
}

const NO_PROJECT_PANELS: &str = "Panels aren't offered for conversations with no project.";

/// What a mount shows: the plugin's surface, the form factor it's told,
/// and whether it waits for the plugins to load.
struct Child {
    plugin: String,
    surface: String,
    form: t::FormFactor,
    pending: bool,
}

/// Whether `panel` ("<plugin-id>/<panel>") may show in a slot of a view
/// drawn as `form`, for `project`. On a phone: a panel with a phone layout
/// (`on_phone`, `phone_layout`) that isn't a window. Others were written for
/// the Mac's window, where taps and what they may do differ. On a computer
/// (`Desktop`): a panel the Mac's window offers that isn't opted out
/// ([`registry::PluginRegistry::computer_slot_panel`]).
fn slot_panel(
    panel: &str,
    form: t::FormFactor,
    project: Option<&str>,
    cx: &App,
) -> Result<(), String> {
    let config = cx.global::<crate::plugins::config::UiConfig>();
    let project = project.map(std::path::Path::new);
    let registry = cx.global::<registry::PluginRegistry>();
    if form == t::FormFactor::Desktop {
        return registry.computer_slot_panel(config, panel, project);
    }
    let Some(surface) = registry.panel_for_project(config, panel, project) else {
        return Err(format!("No panel “{panel}” here."));
    };
    if surface.window.is_some() {
        return Err(format!("“{panel}” opens as a window, not in a pane."));
    }
    let touch = [t::FormFactor::Phone, t::FormFactor::Tablet];
    if !surface.form_factors.iter().any(|f| touch.contains(f)) {
        return Err(format!("“{panel}” has no phone layout."));
    }
    Ok(())
}

/// A mount into `slot` of another view: what it shows must be what that
/// slot shows in the parent's tree (or the one before), the parent's
/// project and thread are its, and it may not show a panel around it (a
/// panel mounting itself would never end) nor nest deeper than
/// [`proto::MAX_SLOT_DEPTH`]. The parent not being mounted (it waits for a
/// catalog) is [`Refused::NotOffered`]: the phone mounts it again with it.
fn mount_slot(conn: u64, m: &mut Mount, slot: &proto::SlotOf, cx: &App) -> Result<Child, Refused> {
    let views = &cx.global::<RemoteViews>().views;
    let Some(parent) = views.get(&(conn, slot.parent)) else {
        return Err(Refused::NotOffered("The panel it's in isn't shown.".into()));
    };
    if !parent.shows_slot(&slot.id, &m.show, &m.props) {
        let id = &slot.id;
        return Err(Refused::Error(format!("That view has no slot “{id}” showing “{}”.", m.show)));
    }
    let panel = match m.show.strip_prefix("panel:") {
        Some(panel) => panel.to_owned(),
        None => registry::resolve_reference(&m.show, cx).map_err(Refused::Error)?,
    };
    let (plugin, surface) = registry::split_qualified(&panel)
        .ok_or_else(|| Refused::Error(format!("No panel “{panel}”.")))?;
    let mut around = Some(parent);
    let mut depth = 0;
    while let Some(view) = around {
        if view.plugin == plugin && view.surface == surface {
            return Err(Refused::Error(format!("“{panel}” can't show inside itself.")));
        }
        depth += 1;
        if depth > proto::MAX_SLOT_DEPTH {
            let deep = proto::MAX_SLOT_DEPTH;
            return Err(Refused::Error(format!("Panels nest {deep} deep at most on the phone.")));
        }
        around = view.slot.as_ref().and_then(|s| views.get(&(conn, s.parent)));
    }
    // By the parent's project, not the Mac's active thread, as the catalog
    // goes for the parent. Before the plugins have loaded (a restart in
    // place) it waits for them, drawing nothing yet.
    let checked = slot_panel(&panel, parent.form_factor, parent.project.as_deref(), cx);
    let pending = checked.is_err() && !registry::plugins_ready(cx);
    if !pending {
        checked.map_err(Refused::Error)?;
    }
    m.project.clone_from(&parent.project);
    m.thread.clone_from(&parent.thread);
    // As its parent is shown, whatever the phone says.
    let form = parent.form_factor;
    Ok(Child { plugin: plugin.to_owned(), surface: surface.to_owned(), form, pending })
}

/// Mount `plugin`'s `surface` as the phone's view `handle`, render it and
/// send its tree.
fn insert(
    conn: u64,
    handle: u64,
    child: Child,
    m: Mount,
    slot: Option<proto::SlotOf>,
    cx: &mut App,
) {
    let Child { plugin, surface, form, pending } = child;
    let Mount { show, props, size: (width, height), project, thread, .. } = m;
    let view_id = {
        let registry = cx.default_global::<registry::PluginRegistry>();
        registry.next_view_id += 1;
        registry.next_view_id
    };
    interests::view_mounted(view_id, &plugin, cx);
    // Only a parent of the same plugin: another plugin's view id is none of
    // its business (the WIT says so).
    let parent = slot.as_ref().and_then(|s| {
        cx.global::<RemoteViews>()
            .views
            .get(&(conn, s.parent))
            .filter(|p| p.plugin == plugin)
            .map(|p| p.view_id)
    });
    let entry = t::ViewEntry {
        id: view_id,
        plugin: plugin.clone(),
        surface: surface.clone(),
        reference: show.clone(),
        props: props.clone(),
        parent,
        slot: PHONE_SLOT.to_owned(),
    };
    cx.global_mut::<RemoteViews>().listed.insert((conn, handle), entry);
    phone_views_changed(plugin.clone(), cx);
    let view = RemoteView {
        view_id,
        plugin,
        surface,
        reference: show,
        props,
        width: size(width),
        height: size(height),
        form_factor: form,
        events: form == t::FormFactor::Desktop
            && cx.global::<Remote>().conns.get(&conn).is_some_and(|c| c.granted.desktop_events),
        project,
        thread,
        slot,
        pending,
        rendered: None,
        nodes: None,
        base: None,
        sent: None,
        rev: 0,
        inputs: HashMap::new(),
        inputs_changed: false,
        named: Named::default(),
        named_before: Named::default(),
        rows: HashMap::new(),
        rows_asked: 0,
        commands: None,
        keys: None,
        sliders: Vec::new(),
        base_images: Vec::new(),
        unoffered: Vec::new(),
        offered: HashMap::new(),
        offered_order: std::collections::VecDeque::new(),
        behaviours: None,
        focused: false,
        pinned: None,
        client_keys: std::sync::Arc::default(),
        told: HashSet::new(),
        scenes: Vec::new(),
        scene_versions: HashMap::new(),
        hotspots: HashMap::new(),
        actions: Actions::default(),
        previous: Actions::default(),
    };
    cx.global_mut::<RemoteViews>().views.insert((conn, handle), view);
    refresh_view((conn, handle), cx);
}

/// The `slot` `host::phone-views` gives every phone view.
const PHONE_SLOT: &str = "phone";

/// `plugin`'s views the phones have mounted (`host::phone-views`).
pub(crate) fn phone_views(plugin: &str, cx: &App) -> Vec<t::ViewEntry> {
    let Some(remote) = cx.try_global::<RemoteViews>() else { return Vec::new() };
    if !remote.listening.borrow().contains(plugin) {
        remote.listening.borrow_mut().insert(plugin.to_owned());
    }
    remote.listed.values().filter(|entry| entry.plugin == plugin).cloned().collect()
}

/// View `key` (the plugin's `view_id`) went for good: its plugin forgets
/// it and hears that its phone views changed.
fn ended(key: (u64, u64), view_id: u64, cx: &mut App) {
    interests::forget_view(view_id, cx);
    super::terminals::view_gone(key.0, key.1, cx);
    cx.global_mut::<RemoteViews>().paced.forget(key);
    if let Some(entry) = cx.global_mut::<RemoteViews>().listed.remove(&key) {
        phone_views_changed(entry.plugin, cx);
    }
}

/// Tell `plugin` alone, soon, that its phone views changed
/// (`phone-views-changed`): once for everything up to then, and never from
/// inside the mount or render that changed them.
fn phone_views_changed(plugin: String, cx: &mut App) {
    let remote = cx.global_mut::<RemoteViews>();
    if !remote.listening.get_mut().contains(&plugin) {
        return;
    }
    let unheard = &mut remote.unheard;
    let first = unheard.is_empty();
    unheard.insert(plugin);
    if !first {
        return;
    }
    // A host event: this computer's own, whatever mounted or unmounted the
    // view (`plugins::provenance`, decision 2 of `docs/design/desktop-remote-terminals.md`).
    cx.defer(|cx| {
        let _provenance = crate::plugins::provenance::enter_local();
        if !cx.has_global::<RemoteViews>() {
            return;
        }
        for plugin in std::mem::take(&mut cx.global_mut::<RemoteViews>().unheard) {
            // A plugin that isn't running has nothing to tell.
            // It draws again only if it asks to: nothing on screen changed.
            let _ = registry::deliver(&plugin, &t::HostEvent::PhoneViewsChanged, cx);
        }
    });
}

/// `Request::ResizeView`: renders again at the new size.
pub(super) fn resize(
    conn: u64,
    handle: u64,
    (width, height): (f32, f32),
    cx: &mut App,
) -> Result<(), String> {
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    check_grant(conn, view, cx)?;
    let view =
        cx.global_mut::<RemoteViews>().views.get_mut(&(conn, handle)).ok_or("No such view.")?;
    (view.width, view.height) = (size(width), size(height));
    refresh_view((conn, handle), cx);
    Ok(())
}

/// `Request::UnmountView`, as `forget_view` does for the window's views.
pub(super) fn unmount(conn: u64, handle: u64, cx: &mut App) {
    if let Some(view) = cx.global_mut::<RemoteViews>().views.remove(&(conn, handle)) {
        ended((conn, handle), view.view_id, cx);
        // The phone forgets the panels in its slots with it.
        end_children((conn, handle), None, cx);
    }
}

/// The connection closed, or its phone was forgotten: its views go.
pub(super) fn closed(conn: u64, cx: &mut App) {
    let Some(views) = cx.try_global::<RemoteViews>() else { return };
    let gone: Vec<((u64, u64), u64)> =
        views.views.range((conn, 0)..=(conn, u64::MAX)).map(|(k, v)| (*k, v.view_id)).collect();
    let views = cx.global_mut::<RemoteViews>();
    views.seen_focus.remove(&conn);
    views.budgets.remove(&conn);
    views.paced.closed(conn);
    if gone.is_empty() {
        return;
    }
    cx.global_mut::<RemoteViews>().views.retain(|(c, _), _| *c != conn);
    for (key, view) in gone {
        ended(key, view, cx);
    }
}

/// `Request::ViewAction`: an action the view's tree offered, dispatched as
/// a click on the Mac would be. Actions starting with `app:` are handled by
/// the phone app itself and never reach the plugin.
pub(super) fn action(conn: u64, handle: u64, action: String, cx: &mut App) -> Result<(), String> {
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    check_grant(conn, view, cx)?;
    if action.starts_with("app:") {
        return Err("App-handled actions stay on the phone.".into());
    }
    if !view.allows(&action) {
        return Err("That action isn't in the view.".into());
    }
    if remote_lifecycle(&view.plugin, &action) {
        return Err(LIFECYCLE_REFUSED.into());
    }
    let seen_focus = cx.global::<RemoteViews>().seen_focus.contains(&conn);
    let (plugin, info, origin) =
        (view.plugin.clone(), view.info(), view.origin(conn, handle, seen_focus));
    dispatch(origin, &plugin, &info, t::UiEvent::Action(action), cx);
    Ok(())
}

/// What a paired computer's (or a phone's) view may not run: the commands
/// and actions that start or end a plugin's processes directly, by plugin.
/// A computer opens a terminal with `Request::TerminalCreate` only, which is
/// granted, counted and deduplicated; closing one remotely detaches (stage
/// 2 brings close). Matched on the action's name, before any `:` argument.
const REMOTE_LIFECYCLE: [(&str, &[&str]); 1] = [(
    "hal.terminal",
    &["new-terminal", "toggle", "close-hidden", "new-here", "close", "restart", "retry"],
)];

/// Plugin methods that start processes, by plugin: no remote view's
/// handling may call them, through whichever plugin.
const REMOTE_LIFECYCLE_CALLS: [(&str, &[&str]); 1] = [("hal.terminal", &["run"])];

/// Whether `name` (a command, or an action with its `:argument`) of
/// `plugin` starts or ends processes, which no remote view may do.
pub(crate) fn remote_lifecycle(plugin: &str, name: &str) -> bool {
    let name = name.split_once(':').map_or(name, |(name, _)| name);
    REMOTE_LIFECYCLE.iter().any(|(p, names)| *p == plugin && names.contains(&name))
}

/// Whether calling `method` of `plugin` starts processes, which nothing a
/// remote view led to may do.
pub(crate) fn remote_lifecycle_call(plugin: &str, method: &str) -> bool {
    REMOTE_LIFECYCLE_CALLS.iter().any(|(p, names)| *p == plugin && names.contains(&method))
}

/// What a remote view is told when it asks for one.
const LIFECYCLE_REFUSED: &str =
    "That starts or ends a process on the other computer: open a terminal from this one instead.";

/// What the phone did to a text input (`Request::ViewInput`).
pub(super) struct Input {
    pub id: String,
    pub text: String,
    pub cursor: u32,
    pub seq: u64,
    /// The plugin's last `reset` the phone had seen.
    pub reset: u64,
    pub event: wire::InputEvent,
}

/// `Request::ViewInput`: keep the view's text for an input its tree (or the
/// one before) has, and tell the plugin as the Mac's input would. An edit
/// older than one applied already changes nothing, but its event is still
/// delivered (a submit, say).
pub(super) fn input(conn: u64, handle: u64, input: Input, cx: &mut App) -> Result<(), String> {
    let Input { id, text, cursor, seq, reset, event } = input;
    if event == wire::InputEvent::Unknown {
        return Err("The remote computer doesn't know that input event.".into());
    }
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    check_grant(conn, view, cx)?;
    let seen_focus = cx.global::<RemoteViews>().seen_focus.contains(&conn);
    let view =
        cx.global_mut::<RemoteViews>().views.get_mut(&(conn, handle)).ok_or("No such view.")?;
    if !view.named.inputs.contains(&id) && !view.named_before.inputs.contains(&id) {
        return Err("That input isn't in the view.".into());
    }
    // The shell new terminals start, which runs as the user.
    if view.plugin == "hal.terminal" && id == "shell" {
        return Err(LIFECYCLE_REFUSED.into());
    }
    if !matches!(event, wire::InputEvent::Focus | wire::InputEvent::Blur) {
        apply_edit(view, &id, &text, seq, reset);
    }
    let text = view.inputs.entry(id.clone()).or_default().text.clone();
    let cursor = clamp_cursor(&text, cursor);
    let state = t::InputState { id: id.clone(), text, cursor };
    let event = match event {
        wire::InputEvent::Changed => t::UiEvent::InputChanged(state),
        wire::InputEvent::Submit => t::UiEvent::InputSubmit(state),
        wire::InputEvent::Focus => t::UiEvent::InputFocus((id, true)),
        // (`Unknown` was refused above.)
        wire::InputEvent::Blur | wire::InputEvent::Unknown => t::UiEvent::InputFocus((id, false)),
    };
    let changed = view.inputs_changed;
    let (plugin, info, origin) =
        (view.plugin.clone(), view.info(), view.origin(conn, handle, seen_focus));
    dispatch(origin, &plugin, &info, event, cx);
    // The edit's acknowledgement (`edit`) goes with the next tree, even if
    // the plugin draws nothing new for it.
    if changed {
        cx.global_mut::<Remote>().dirty.views = true;
        arm_flush(cx);
    }
    Ok(())
}

/// Reconcile the edit with the state the plugin has already set.
fn apply_edit(view: &mut RemoteView, id: &str, text: &str, seq: u64, reset: u64) {
    let state = view.inputs.entry(id.to_owned()).or_default();
    // An edit made before the plugin set the text itself would undo it
    // (for example, a field cleared on submit).
    if seq >= state.edit && reset >= state.reset && (state.text != text || state.edit != seq) {
        view.inputs_changed = true;
        state.text.clear();
        state.text.push_str(text);
        state.edit = seq;
    }
}

fn clamp_cursor(text: &str, cursor: u32) -> u32 {
    let mut cursor = (cursor as usize).min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    u32::try_from(cursor).unwrap_or(u32::MAX)
}

/// `Request::ListRows`: render the rows of `list` it asks for (keys the list
/// has now or had in the tree before, at most `MAX_ROWS_ASKED`) and send
/// them, with the scenes they show first.
pub(super) fn list_rows(
    conn: u64,
    handle: u64,
    list: &str,
    keys: Vec<String>,
    cx: &mut App,
) -> Result<(), String> {
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    check_grant(conn, view, cx)?;
    let lists = [view.named.lists.get(list), view.named_before.lists.get(list)];
    if lists.iter().all(Option::is_none) {
        return Err("That list isn't in the view.".into());
    }
    let keys: Vec<String> = keys
        .into_iter()
        .filter(|k| lists.iter().flatten().any(|items| items.contains(k)))
        .take(proto::MAX_ROWS_ASKED)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if keys.is_empty() {
        return Ok(());
    }
    with_view((conn, handle), cx, |view, cx| send_rows(view, (conn, handle), list, &keys, cx));
    Ok(())
}

/// `Request::ViewCommand`: run a command the view's commands listed, with
/// the view's `view-info`, from the phone.
pub(super) fn run_command(
    conn: u64,
    handle: u64,
    command: String,
    cx: &mut App,
) -> Result<(), String> {
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    check_grant(conn, view, cx)?;
    if !view.commands.iter().flatten().any(|c| c.name == command) {
        return Err("The view doesn't offer that command.".into());
    }
    if remote_lifecycle(&view.plugin, &command) {
        return Err(LIFECYCLE_REFUSED.into());
    }
    let seen_focus = cx.global::<RemoteViews>().seen_focus.contains(&conn);
    let (plugin, info, origin) =
        (view.plugin.clone(), view.info(), view.origin(conn, handle, seen_focus));
    dispatch(origin, &plugin, &info, t::UiEvent::Command(command), cx);
    Ok(())
}

/// `Request::TerminalScreen`: whose terminal `process` is, if the view's
/// tree shows it. The phone may be told of its output again.
pub(super) fn terminal(
    conn: u64,
    handle: u64,
    process: &str,
    cx: &mut App,
) -> Result<String, String> {
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    check_grant(conn, view, cx)?;
    let view =
        cx.global_mut::<RemoteViews>().views.get_mut(&(conn, handle)).ok_or("No such view.")?;
    if !view.named.processes.contains(process) && !view.named_before.processes.contains(process) {
        return Err("That terminal isn't in the view.".into());
    }
    view.told.remove(process);
    Ok(view.plugin.clone())
}

/// `Request::TerminalAttach`: whose terminal `process` is, if desktop view
/// `handle` of `conn` shows it in its current tree (not the one before, nor
/// a list row).
pub(super) fn desktop_terminal(
    conn: u64,
    handle: u64,
    process: &str,
    cx: &App,
) -> Result<String, String> {
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    check_grant(conn, view, cx)?;
    if view.form_factor != t::FormFactor::Desktop {
        return Err("Only a desktop view's terminals take input.".into());
    }
    if !view.named.processes.contains(process) {
        return Err("That terminal isn't in the view.".into());
    }
    Ok(view.plugin.clone())
}

/// The process a view of `plugin`'s `surface` showing `reference` is the
/// terminal pane of: the terminal plugin's own pane, of `terminal:<id>`
/// exactly (not the launcher).
pub(super) fn terminal_pane<'a>(
    plugin: &str,
    surface: &str,
    reference: &'a str,
) -> Option<&'a str> {
    if plugin != super::closing::TERMINAL_PLUGIN || surface != super::closing::TERMINAL_PANE {
        return None;
    }
    let process = reference.strip_prefix("terminal:")?;
    let plain = !process.is_empty() && process != "new" && !process.contains('#');
    plain.then_some(process)
}

/// The mount a hold remembers (`closing`): what was shown, as what, and the
/// project and thread this computer checked when it was mounted.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct HoldContext {
    pub plugin: String,
    pub surface: String,
    pub reference: String,
    pub project: Option<String>,
    pub thread: Option<String>,
}

/// The context to hold `process` by, when connection `conn`'s view `handle`
/// is a root desktop mount (not in a slot) of the terminal plugin's own
/// pane showing it. None for anything else (a child slot, another plugin's
/// panel): those count as live views, never as a right to close.
pub(super) fn hold_context(conn: u64, handle: u64, process: &str, cx: &App) -> Option<HoldContext> {
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle))?;
    let root = view.slot.is_none() && view.form_factor == t::FormFactor::Desktop;
    let shown = terminal_pane(&view.plugin, &view.surface, &view.reference) == Some(process);
    (root && shown).then(|| HoldContext {
        plugin: view.plugin.clone(),
        surface: view.surface.clone(),
        reference: view.reference.clone(),
        project: view.project.clone(),
        thread: view.thread.clone(),
    })
}

/// Whether connection `conn` could mount `context` again now, as a root
/// desktop view, by every check a mount goes by, and it would be the same
/// plugin's same pane.
pub(super) fn may_mount_again(conn: u64, context: &HoldContext, cx: &App) -> bool {
    if !desktop_allowed(conn, cx) {
        return false;
    }
    let mut m = Mount {
        show: context.reference.clone(),
        props: String::new(),
        size: (0., 0.),
        form_factor: proto::FormFactor::Desktop,
        project: context.project.clone(),
        thread: context.thread.clone(),
        slot: None,
    };
    let child = match resolve_root(&mut m, cx) {
        Ok(child) => child,
        Err(why) => {
            log!("[remote] a closed terminal's pane can't be mounted again: {why:?}");
            return false;
        }
    };
    // A thread gone since may have been dropped from the context: that
    // isn't the mount it attached through.
    child.plugin == context.plugin
        && child.surface == context.surface
        && m.project == context.project
        && m.thread == context.thread
}

/// The connections whose views show terminal `process` (the terminal
/// plugin's pane of it, or a terminal in one of its trees), each once.
pub(super) fn terminal_viewers(process: &str, cx: &App) -> Vec<u64> {
    let Some(views) = cx.try_global::<RemoteViews>() else { return Vec::new() };
    let mut conns: Vec<u64> = views
        .views
        .iter()
        .filter(|(_, v)| v.plugin == super::closing::TERMINAL_PLUGIN)
        .filter(|(_, v)| {
            v.reference.strip_prefix("terminal:") == Some(process)
                || v.named.processes.contains(process)
        })
        .map(|((conn, _), _)| *conn)
        .collect();
    conns.dedup();
    conns
}

/// Whether desktop view `handle` of `conn` still shows terminal `process`
/// in its current tree.
pub(super) fn shows_terminal(conn: u64, handle: u64, process: &str, cx: &App) -> bool {
    cx.try_global::<RemoteViews>().and_then(|views| views.views.get(&(conn, handle))).is_some_and(
        |view| {
            view.form_factor == t::FormFactor::Desktop
                && view.named.processes.contains(process)
                && desktop_allowed(conn, cx)
        },
    )
}

/// `Request::FileLines`: whose file `file` is, if the view's tree shows it.
pub(super) fn file(conn: u64, handle: u64, file: u32, cx: &App) -> Result<String, String> {
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    check_grant(conn, view, cx)?;
    if !view.named.files.contains(&file) && !view.named_before.files.contains(&file) {
        return Err("That file isn't in the view.".into());
    }
    Ok(view.plugin.clone())
}

/// What the phone is being served off the main thread now (a terminal's
/// screen, a file's lines), by connection, view and what: one at a time
/// each, so a phone asking again and again can't start any number of
/// replays at once.
static SERVING: Mutex<Option<HashSet<(u64, u64, String)>>> = Mutex::new(None);

/// A claim on serving `what` for view `(conn, view)`, given up when
/// dropped; `None` while one is under way.
pub(super) struct Serving((u64, u64, String));

impl Serving {
    pub(super) fn claim(conn: u64, view: u64, what: String) -> Result<Self, String> {
        let key = (conn, view, what);
        let new = (SERVING.lock().unwrap_or_else(PoisonError::into_inner))
            .get_or_insert_with(HashSet::new)
            .insert(key.clone());
        if !new {
            return Err("The remote computer is still answering the last request for that.".into());
        }
        Ok(Serving(key))
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        let mut serving = SERVING.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(serving) = serving.as_mut() {
            serving.remove(&self.0);
        }
    }
}

/// A terminal's screen for the phone (`Response::TerminalScreen`). Blocks:
/// not on the main thread.
pub fn terminal_screen(plugin: &str, process: &str) -> Result<proto::Response, String> {
    let (lines, cols, rows) = crate::ui::terminal::screen_text(plugin, process)
        .ok_or_else(|| format!("There's no terminal “{process}” any more."))?;
    Ok(proto::Response::TerminalScreen { lines, cols, rows })
}

/// The longest line [`file_lines`] sends, in bytes, before it's cut (and
/// "…" added). A computer reading these takes no line longer than that can
/// come out as (`computers::panels`).
pub const MAX_LINE_BYTES: usize = 4096;

/// A file's lines for the phone (`Response::FileLines`). Blocks: not on the
/// main thread.
pub fn file_lines(
    plugin: &str,
    file: u32,
    start: u64,
    count: u32,
    language: Option<String>,
) -> Result<proto::Response, String> {
    let text = crate::textfiles::get(plugin, file).ok_or("That file isn't open any more.")?;
    let count = count.min(proto::MAX_FILE_LINES) as usize;
    let lines = text.lines(start, count, MAX_LINE_BYTES);
    Ok(proto::Response::FileLines {
        start,
        lines,
        total: text.line_count(),
        done: text.is_indexed(),
        language,
    })
}

/// A capability a phone's tap needed was refused ([`crate::processes::grants::gate`]):
/// tell that phone, once per plugin and capability every few seconds (a
/// plugin may try again and again in one tap).
pub fn capability_refused(
    origin: PhoneOrigin,
    plugin: &str,
    capability: &str,
    reason: &str,
    cx: &App,
) {
    use std::time::{Duration, Instant};
    thread_local! {
        static LAST: std::cell::RefCell<Option<(PhoneOrigin, String, String, Instant)>> =
            const { std::cell::RefCell::new(None) };
    }
    let again = LAST.with_borrow_mut(|last| {
        let same = last.as_ref().is_some_and(|(o, p, c, at)| {
            *o == origin && p == plugin && c == capability && at.elapsed() < Duration::from_secs(3)
        });
        if !same {
            *last = Some((origin, plugin.to_owned(), capability.to_owned(), Instant::now()));
        }
        same
    });
    if again {
        return;
    }
    let Some(conn) = cx.try_global::<Remote>().and_then(|r| r.conns.get(&origin.conn)) else {
        return;
    };
    conn.out.send(&ServerMessage::Event(proto::Event::CapabilityRefused {
        view: Some(origin.view),
        plugin: plugin.to_owned(),
        capability: capability.to_owned(),
        reason: reason.to_owned(),
    }));
}

/// A plugin's process has new output: tell the phones whose views show it
/// as a terminal, once until they ask for its screen.
fn process_output(plugin: &str, process: &str, cx: &mut App) {
    let Some(views) = cx.try_global::<RemoteViews>() else { return };
    let shows = |v: &RemoteView| {
        v.plugin == plugin
            && !v.told.contains(process)
            && (v.named.processes.contains(process) || v.named_before.processes.contains(process))
    };
    let keys: Vec<(u64, u64)> =
        views.views.iter().filter(|(_, v)| shows(v)).map(|(k, _)| *k).collect();
    for key in keys {
        if let Some(view) = cx.global_mut::<RemoteViews>().views.get_mut(&key) {
            view.told.insert(process.to_owned());
        }
        let event = proto::Event::TerminalOutput { view: key.1, process: process.to_owned() };
        if let Some(conn) = cx.global::<Remote>().conns.get(&key.0) {
            conn.out.send(&ServerMessage::Event(event));
        }
    }
}

/// `plugin` set or cleared its scene `name`: send it to the phones that
/// show it, at the next flush.
pub fn scene_changed(plugin: &str, name: &str, cx: &mut App) {
    let shown = cx.try_global::<RemoteViews>().is_some_and(|views| {
        views
            .views
            .values()
            .any(|v| v.plugin == plugin && v.shown_scenes().iter().any(|s| s == name))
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
    // Terminals a tree stopped showing, or whose plugin was swapped.
    super::terminals::sweep(cx);
}

/// Render one view if it needs it, and send the phone its new scenes and
/// tree, or `ViewGone` if it can't be shown any more.
fn refresh_view(key: (u64, u64), cx: &mut App) {
    with_view(key, cx, |view, cx| render(view, key, cx));
    prune_children(key, cx);
}

/// Run `f` on view `key` out of the map (nothing the plugin does meanwhile
/// can reach it), then send the phone what it returns, or end the view with
/// `ViewGone` saying why it failed.
fn with_view(
    key: (u64, u64),
    cx: &mut App,
    f: impl FnOnce(&mut RemoteView, &mut App) -> Result<Vec<String>, String>,
) {
    let Some(mut view) = cx.global_mut::<RemoteViews>().views.remove(&key) else { return };
    let messages = match f(&mut view, cx) {
        Ok(messages) => {
            cx.global_mut::<RemoteViews>().views.insert(key, view);
            messages
        }
        Err(reason) => {
            ended(key, view.view_id, cx);
            end_children(key, Some(Gone::Failed), cx);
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
    serde_json::to_string(message)
        .map_err(|err| format!("The remote computer couldn't encode it: {err}"))
}

/// What to send for `view` (the phone's `handle`) now, as JSON; an error
/// ends it, saying why.
/// A computer showing a terminal in its own pane (root or in a slot) pins
/// it: once per terminal plugin instance, before it draws; again at the
/// next render if there was no such terminal yet. A pin that couldn't be
/// saved (or asked for) fails the render, which ends the view: a computer
/// never sees a live shell it doesn't protect.
fn pin_shown(view: &mut RemoteView, conn: u64, cx: &mut App) -> Result<(), String> {
    use super::closing::Pinned;
    if view.form_factor == t::FormFactor::Desktop
        && let Some(process) = terminal_pane(&view.plugin, &view.surface, &view.reference)
        && view.pinned.is_none_or(|g| g != super::closing::terminal_generation(cx))
    {
        match super::closing::pin(conn, process, cx) {
            Pinned::Saved(generation) => view.pinned = Some(generation),
            Pinned::Missing => view.pinned = None,
            Pinned::Unsaved => {
                view.pinned = None;
                return Err(PIN_UNSAVED.into());
            }
        }
    }
    Ok(())
}

/// What a view whose terminal couldn't be pinned shows.
const PIN_UNSAVED: &str =
    "This terminal can't be shown now: the other computer couldn't save that it's open here.";

fn render(view: &mut RemoteView, key: (u64, u64), cx: &mut App) -> Result<Vec<String>, String> {
    let handle = key.1;
    if view.pending {
        if !registry::plugins_ready(cx) {
            return Ok(Vec::new());
        }
        let panel = format!("{}/{}", view.plugin, view.surface);
        slot_panel(&panel, view.form_factor, view.project.as_deref(), cx)?;
        view.pending = false;
    }
    if registry::generation(&view.plugin, cx) == 0 {
        return Err(format!("The plugin “{}” isn't running.", view.plugin));
    }
    pin_shown(view, key.0, cx)?;
    let size = (view.width, view.height);
    // Its `view-info` (props hold a fence's whole source) only if it renders.
    let mut last = view.rendered.take();
    // As the view's: what it asks for while rendering goes to that client
    // (or nowhere), and a desktop view's "where am I" is its mount.
    let seen_focus = cx.global::<RemoteViews>().seen_focus.contains(&key.0);
    let origin = view.origin(key.0, handle, seen_focus);
    let rendered = registry::rendering_for_phone(|| {
        registry::as_remote(Some(origin), || {
            render_view(&view.plugin, view.view_id, size, || view.info(), &mut last, cx)
        })
    });
    view.rendered = last;
    // New sliders draw other nodes: convert the tree (and rows) again.
    let sliders = if view.events {
        let config = cx.global::<crate::plugins::config::UiConfig>();
        (cx.try_global::<registry::PluginRegistry>())
            .map(|r| r.remote_sliders(&view.plugin, config).to_vec())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let rendered = if sliders == view.sliders {
        rendered
    } else {
        view.sliders = sliders;
        match rendered {
            Rendered::Nodes { nodes, .. } => Rendered::Nodes { nodes, rebuilt: true },
            Rendered::Skipped => match view.nodes.clone() {
                Some(nodes) => Rendered::Nodes { nodes: Ok(nodes), rebuilt: true },
                None => Rendered::Skipped,
            },
        }
    };
    let rebuilt = matches!(rendered, Rendered::Nodes { rebuilt: true, .. });
    let mut images = std::mem::take(&mut cx.global_mut::<Remote>().images);
    let plugin = view.plugin.clone();
    let lookup = |name: &str| vector::lookup(&plugin, name, cx);
    let result = apply(view, handle, rendered, &lookup, &mut images);
    cx.global_mut::<Remote>().images = images;
    let mut messages = result?;
    // Its pictures may be fetched once the tree naming them goes.
    let unoffered = std::mem::take(&mut view.unoffered);
    offer_images(view, unoffered);
    // A new build may draw its rows otherwise: the phone's go again.
    if rebuilt {
        let lists: Vec<(String, Vec<String>)> = (view.rows.iter())
            .map(|(list, rows)| (list.clone(), rows.keys().cloned().collect()))
            .collect();
        for (list, keys) in lists {
            for keys in keys.chunks(proto::MAX_ROWS_ASKED) {
                messages.extend(send_rows(view, key, &list, keys, cx)?);
            }
        }
    }
    // Its commands, once it has a tree, when they changed: a phone's those
    // with a phone layout, a desktop view's all of them (as ⌘K lists them),
    // with their default keys.
    if view.sent.is_some() {
        let desktop = view.form_factor == t::FormFactor::Desktop;
        let config = cx.global::<crate::plugins::config::UiConfig>();
        let registry = cx.try_global::<registry::PluginRegistry>();
        let commands: Vec<wire::ViewCommand> = registry
            .map(|r| r.plugin_commands(&view.plugin, config, desktop))
            .unwrap_or_default()
            .into_iter()
            .filter(|c| !remote_lifecycle(&view.plugin, &c.name))
            .map(|c| wire::ViewCommand { name: c.name, title: c.title, on: c.on, keys: c.keys })
            .collect();
        if view.commands.as_ref() != Some(&commands) {
            let event = proto::Event::ViewCommands { view: handle, commands: commands.clone() };
            messages.push(encode(&ServerMessage::Event(event))?);
            view.commands = Some(commands);
        }
        if desktop {
            let keys = registry.map(|r| r.key_offers(&view.plugin, config)).unwrap_or_default();
            if view.keys.as_ref() != Some(&keys) {
                let event = proto::Event::ViewKeys { view: handle, keys: keys.clone() };
                messages.push(encode(&ServerMessage::Event(event))?);
                view.keys = Some(keys);
            }
        }
        send_behaviours(view, handle, registry, config, &mut messages)?;
    }
    Ok(messages)
}

fn send_behaviours(
    view: &mut RemoteView,
    handle: u64,
    registry: Option<&registry::PluginRegistry>,
    config: &crate::plugins::config::UiConfig,
    messages: &mut Vec<String>,
) -> Result<(), String> {
    if view.events && view.sent.is_some() {
        let behaviours =
            registry.map(|r| r.remote_behaviours(&view.plugin, config)).unwrap_or_default();
        if view.behaviours.as_ref() != Some(&behaviours) {
            let event =
                proto::Event::ViewBehaviours { view: handle, behaviours: behaviours.clone() };
            messages.push(encode(&ServerMessage::Event(event))?);
            view.behaviours = Some(behaviours);
        }
    }
    Ok(())
}

/// `Request::ViewKey`: a key a desktop view's keys listed (by name),
/// delivered as `input-key` with an empty input id, as when one of its
/// views has the keyboard here: the keystroke this Mac binds the name to
/// (empty if none) and, in the input's `text`, the name, which the
/// computer's own keymap picked.
pub(super) fn view_key(conn: u64, handle: u64, key: &str, cx: &mut App) -> Result<(), String> {
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    if view.form_factor != t::FormFactor::Desktop {
        return Err("Only a desktop view takes keys.".into());
    }
    check_grant(conn, view, cx)?;
    if !view.keys.iter().flatten().any(|k| k.name == key) {
        return Err("The view doesn't take that key.".into());
    }
    if remote_lifecycle(&view.plugin, key) {
        return Err(LIFECYCLE_REFUSED.into());
    }
    let config = cx.global::<crate::plugins::config::UiConfig>();
    if registry::generation(&view.plugin, cx) == 0 {
        return Err(format!("The plugin “{}” isn't running.", view.plugin));
    }
    // Unbound here (or not claimed now) is fine: the name says which key.
    let stroke = (cx.global::<registry::PluginRegistry>())
        .view_keystroke(&view.plugin, key, config)
        .unwrap_or_default();
    let seen_focus = cx.global::<RemoteViews>().seen_focus.contains(&conn);
    let (plugin, info, origin) =
        (view.plugin.clone(), view.info(), view.origin(conn, handle, seen_focus));
    let state = t::InputState { id: String::new(), text: key.to_owned(), cursor: 0 };
    let event = t::UiEvent::InputKey((state, stroke));
    dispatch(origin, &plugin, &info, event, cx);
    Ok(())
}

/// `Request::FocusView`: which mounted desktop view of `conn` has the
/// keyboard on the client (`None`: none of them). Re-renders only the views
/// whose focus state actually changed.
pub(super) fn focus_view(conn: u64, handle: Option<u64>, cx: &mut App) -> Result<(), String> {
    if !desktop_allowed(conn, cx) {
        return Err(NOT_A_COMPUTER.into());
    }
    if let Some(h) = handle
        && let Some(view) = cx.global::<RemoteViews>().views.get(&(conn, h))
        && view.form_factor != t::FormFactor::Desktop
    {
        return Err("Only a desktop view takes focus.".into());
    }
    let first = cx.global_mut::<RemoteViews>().seen_focus.insert(conn);
    let current: Option<u64> = cx
        .global::<RemoteViews>()
        .views
        .range((conn, 0)..=(conn, u64::MAX))
        .find(|(_, v)| v.focused)
        .map(|((_, h), _)| *h);
    if !first && current == handle {
        return Ok(());
    }
    let mut changed = Vec::new();
    let views = &mut cx.global_mut::<RemoteViews>().views;
    if first {
        // Before the first FocusView, every desktop view on `conn` reported as
        // focused: re-render every other one now that it's unfocused.
        for ((_, h), view) in views.range_mut((conn, 0)..=(conn, u64::MAX)) {
            if view.form_factor != t::FormFactor::Desktop {
                continue;
            }
            if Some(*h) == handle {
                view.focused = true;
            } else {
                view.focused = false;
                view.rendered = None;
                changed.push(*h);
            }
        }
    } else {
        if let Some(old) = current
            && let Some(view) = views.get_mut(&(conn, old))
        {
            view.focused = false;
            view.rendered = None;
            changed.push(old);
        }
        if let Some(new) = handle
            && let Some(view) = views.get_mut(&(conn, new))
        {
            view.focused = true;
            view.rendered = None;
            changed.push(new);
        }
    }
    for h in changed {
        refresh_view((conn, h), cx);
    }
    Ok(())
}

/// `Request::ViewKeybindings`: the client's overridden keybindings for a
/// mounted desktop view's offered keys (`name -> chords`), so its key hints
/// show what the client binds. Keeps only names in the view's `Event::ViewKeys`
/// offers and re-renders only on change.
pub(super) fn view_keybindings(
    conn: u64,
    handle: u64,
    keys: BTreeMap<String, Vec<String>>,
    cx: &mut App,
) -> Result<(), String> {
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    if view.form_factor != t::FormFactor::Desktop {
        return Err("Only a desktop view takes keybindings.".into());
    }
    check_grant(conn, view, cx)?;
    // Keep only key names this view actually offered (`Event::ViewKeys`).
    let offered: HashSet<&str> = view.keys.iter().flatten().map(|k| k.name.as_str()).collect();
    let bounded: BTreeMap<String, Vec<String>> = keys
        .into_iter()
        .filter(|(k, _)| offered.contains(k.as_str()))
        .map(|(k, v)| (k, v.into_iter().filter(|s| s.len() <= 80).take(8).collect()))
        .collect();
    let changed = {
        let Some(view) = cx.global_mut::<RemoteViews>().views.get_mut(&(conn, handle)) else {
            return Ok(());
        };
        if *view.client_keys == bounded {
            false
        } else {
            view.client_keys = std::sync::Arc::new(bounded);
            view.rendered = None;
            true
        }
    };
    if changed {
        refresh_view((conn, handle), cx);
    }
    Ok(())
}

/// The longest action, handler, input, slider or split name a payload
/// request may carry.
const MAX_NAME: usize = 1024;
/// The longest drag payload (a reference, with `reference`) it may carry.
const MAX_PAYLOAD: usize = 16 * 1024;

/// Refused before anything is looked up by it.
fn check_len(value: &str, max: usize) -> Result<(), String> {
    if value.len() > max {
        return Err("That's longer than the remote computer takes.".into());
    }
    Ok(())
}

/// Whether connection `conn` may send one more payload event now (its
/// [`view_pace::Budget`]). One over budget is dropped, with one error reply
/// (so the computer doesn't count it as delivered); drops are logged once a
/// second at most.
fn spend(conn: u64, cx: &mut App) -> Result<(), String> {
    const TOO_FAST: &str = "The remote computer dropped that: too many events at once.";
    let now = std::time::Instant::now();
    let budget = (cx.global_mut::<RemoteViews>().budgets.entry(conn))
        .or_insert_with(|| view_pace::Budget::new(now));
    match budget.take(now) {
        view_pace::Spent::Ok => Ok(()),
        view_pace::Spent::Dropped => Err(TOO_FAST.into()),
        view_pace::Spent::DroppedLog(dropped) => {
            log!("[remote] connection {conn} sent views' events too fast: dropped {dropped}");
            Err(TOO_FAST.into())
        }
    }
}

/// How often a view's hovers and slider stops reach its plugin, at most,
/// whatever pace the computer sends them at.
const PACE: std::time::Duration = std::time::Duration::from_millis(16);

/// Dispatch view `key`'s hover or slider stop with the next batch (in
/// [`PACE`]), unless a later one for the same hover or slider replaces it.
fn pace(key: (u64, u64), kind: view_pace::Paced, name: &str, value: u32, cx: &mut App) {
    let Some(view_id) = cx.global::<RemoteViews>().views.get(&key).map(|v| v.view_id) else {
        return;
    };
    let views = cx.global_mut::<RemoteViews>();
    views.paced.offer(key, view_id, kind, name, value);
    if std::mem::replace(&mut views.paced_armed, true) {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(PACE).await;
        cx.update(flush_paced);
    })
    .detach();
}

/// Dispatch the hovers and slider stops held, each to the mount it was
/// accepted for if it's still there, and still offers it.
fn flush_paced(cx: &mut App) {
    let views = cx.global_mut::<RemoteViews>();
    views.paced_armed = false;
    for (key, view_id, held) in views.paced.take() {
        deliver_paced(key, view_id, held, cx);
    }
}

/// Dispatch what view `key` holds now, before another of its events, so
/// its plugin hears them in order.
fn flush_paced_view(key: (u64, u64), cx: &mut App) {
    if !cx.has_global::<RemoteViews>() {
        return;
    }
    let held = cx.global_mut::<RemoteViews>().paced.take_view(key);
    if let Some((view_id, held)) = held {
        deliver_paced(key, view_id, held, cx);
    }
}

fn deliver_paced(key: (u64, u64), view_id: u64, held: Vec<view_pace::Held>, cx: &mut App) {
    let Some(view) = cx.global::<RemoteViews>().views.get(&key) else { return };
    if view.view_id != view_id || check_events(key.0, view, cx).is_err() {
        return;
    }
    let actions: Vec<String> = held
        .into_iter()
        .filter_map(|(kind, name, value)| match kind {
            view_pace::Paced::Hover => view
                .has_handler(wire::EventKind::Hover, &name)
                .then(|| format!("{name}:{}", if value == 1 { "in" } else { "out" })),
            view_pace::Paced::Slide => {
                check_slide(view, &name, value, cx).ok().map(|()| format!("{name}:{value}"))
            }
        })
        .collect();
    let (plugin, info, origin) = payload_target(key.0, key.1, view, cx);
    for action in actions {
        let event = t::UiEvent::Action(action);
        if refused_remotely(&plugin, &event) {
            continue;
        }
        registry::dispatch_remote(origin.clone(), &plugin, &info, event, cx);
    }
}

/// Whether `event` would reach what starts or ends processes, or the
/// shell new terminals start, from a remote view: checked where every
/// remote view's event goes to its plugin ([`dispatch`], paced events), so
/// a new kind of event can't get past it.
fn refused_remotely(plugin: &str, event: &t::UiEvent) -> bool {
    let refused = match event {
        t::UiEvent::Action(name) | t::UiEvent::Command(name) => remote_lifecycle(plugin, name),
        t::UiEvent::InputChanged(state)
        | t::UiEvent::InputSubmit(state)
        | t::UiEvent::InputKey((state, _)) => plugin == "hal.terminal" && state.id == "shell",
        t::UiEvent::InputFocus((id, _))
        | t::UiEvent::InputAttachments((id, _))
        | t::UiEvent::InputPaths((id, _)) => plugin == "hal.terminal" && id == "shell",
        t::UiEvent::FilesDropped((action, _)) => remote_lifecycle(plugin, action),
        t::UiEvent::Dropped(drop) | t::UiEvent::ReferenceDropped(drop) => {
            remote_lifecycle(plugin, &drop.action)
        }
        t::UiEvent::FilesPicked((action, _)) | t::UiEvent::KeyCaptured(action) => {
            remote_lifecycle(plugin, action)
        }
        // Nothing a remote view names: the plugin's own timers, a split's
        // sizes, the layout's requests and notifications.
        t::UiEvent::Timer(_)
        | t::UiEvent::SplitResized(_)
        | t::UiEvent::OpenRequested(_)
        | t::UiEvent::CloseRequested(_)
        | t::UiEvent::NotificationActivated(_) => false,
    };
    if refused {
        log!("[remote] {plugin}: {LIFECYCLE_REFUSED}");
    }
    refused
}

/// Every other event a remote view's plugin gets goes through here: what
/// its view holds of hovers and stops goes first.
fn dispatch(
    origin: RemoteOrigin,
    plugin: &str,
    info: &t::ViewInfo,
    event: t::UiEvent,
    cx: &mut App,
) {
    flush_paced_view((origin.origin.conn, origin.origin.view), cx);
    if refused_remotely(plugin, &event) {
        return;
    }
    registry::dispatch_remote(origin, plugin, info, event, cx);
}

/// `Request::ViewHover`: paced ([`pace`]).
pub(super) fn hover(
    conn: u64,
    handle: u64,
    action: &str,
    hovered: bool,
    cx: &mut App,
) -> Result<(), String> {
    spend(conn, cx)?;
    check_len(action, MAX_NAME)?;
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    check_events(conn, view, cx)?;
    if !view.has_handler(wire::EventKind::Hover, action) {
        return Err("That hover isn't in the view.".into());
    }
    pace((conn, handle), view_pace::Paced::Hover, action, u32::from(hovered), cx);
    Ok(())
}

/// Whether `view` may move its plugin's slider `slider` to `stop`: the
/// plugin registered it, the stop is on it, and the tree draws it as this
/// Mac would.
fn check_slide(view: &RemoteView, slider: &str, stop: u32, cx: &App) -> Result<(), String> {
    let config = cx.global::<crate::plugins::config::UiConfig>();
    let sliders = cx
        .try_global::<registry::PluginRegistry>()
        .map_or(&[][..], |r| r.remote_sliders(&view.plugin, config));
    let stops = sliders
        .iter()
        .find_map(|(prefix, stops)| (prefix == slider && *stops > 1).then_some(*stops))
        .ok_or("That slider isn't the plugin's.")?;
    if stop >= stops {
        return Err("That stop is past the slider's last.".into());
    }
    if !view.draws_slider(sliders, slider) {
        return Err("That slider isn't in the view.".into());
    }
    Ok(())
}

/// `Request::ViewSlide`: a slider the plugin registered and the tree draws
/// as this Mac would draw it; paced ([`pace`]).
pub(super) fn slide(
    conn: u64,
    handle: u64,
    slider: &str,
    stop: u32,
    cx: &mut App,
) -> Result<(), String> {
    spend(conn, cx)?;
    check_len(slider, MAX_NAME)?;
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    check_events(conn, view, cx)?;
    check_slide(view, slider, stop, cx)?;
    pace((conn, handle), view_pace::Paced::Slide, slider, stop, cx);
    Ok(())
}

/// The smallest share each of a split's children may be committed at:
/// what a local divider drag can leave it at. A drag moves the two panes
/// beside one divider, holding each to the split's minimum over the view's
/// width (or height), or to half the pair when they're smaller together;
/// the panes it doesn't touch keep their declared shares, under the minimum
/// or not. So each pane's floor is the least of the minimum, its declared
/// share, and half of each pair it's in. The split is no bigger than its
/// view, so this is never stricter than here; when the size isn't known,
/// the view counts as [`UNKNOWN_EXTENT`].
fn pane_minimums(shape: &view_nodes::SplitShape, (width, height): (f32, f32)) -> Vec<f32> {
    let extent = if shape.horizontal { width } else { height };
    let extent = if extent > 0. { extent } else { UNKNOWN_EXTENT };
    let floor = shape.min_size.max(0.) / extent;
    let declared = &shape.declared;
    (0..declared.len())
        .map(|i| {
            let before = i.checked_sub(1).map(|b| (declared[b] + declared[i]) / 2.);
            let after = declared.get(i + 1).map(|a| (declared[i] + a) / 2.);
            [Some(floor), Some(declared[i]), before, after]
                .into_iter()
                .flatten()
                .fold(f32::MAX, f32::min)
        })
        .collect()
}

/// Raise each share under its floor (by no more than the slack) to it,
/// taking the difference from the shares above theirs, in proportion to
/// how far above: the total stays 1. The floors add up to 1 at most (each
/// is at most its pane's declared share), so there's always room.
#[allow(clippy::cast_possible_truncation, reason = "Shares are between zero and one")]
fn snap_to_floors(sizes: &mut [f32], floors: &[f32]) {
    let raised: Vec<f64> =
        sizes.iter().zip(floors).map(|(&s, &f)| f64::from(s).max(f64::from(f))).collect();
    let total: f64 = raised.iter().sum();
    let above: f64 = raised.iter().zip(floors).map(|(r, &f)| r - f64::from(f)).sum();
    let excess = total - 1.;
    if excess <= 0. || above <= 0. {
        // Nothing to take back (rounding aside): the raised shares as they are.
        for (size, raised) in sizes.iter_mut().zip(raised) {
            *size = raised as f32;
        }
        return;
    }
    let take = (excess / above).min(1.);
    for ((size, raised), &floor) in sizes.iter_mut().zip(raised).zip(floors) {
        let floor = f64::from(floor);
        *size = (raised - (raised - floor) * take) as f32;
    }
}

/// The size a split's view is taken to have when the computer didn't say.
const UNKNOWN_EXTENT: f32 = 4000.;

/// `Request::ViewSplit`: the split's children's shares, normalized, each
/// at least what a local drag could leave it at ([`pane_minimums`]).
#[allow(clippy::cast_possible_truncation, reason = "Shares are between zero and one")]
pub(super) fn split(
    conn: u64,
    handle: u64,
    split: String,
    mut sizes: Vec<f32>,
    cx: &mut App,
) -> Result<(), String> {
    spend(conn, cx)?;
    check_len(&split, MAX_NAME)?;
    let view = cx.global::<RemoteViews>().views.get(&(conn, handle)).ok_or("No such view.")?;
    check_events(conn, view, cx)?;
    let shape = (view.named.splits.get(&split))
        .or_else(|| view.named_before.splits.get(&split))
        .ok_or("That split isn't in the view.")?;
    // The count first, against the tree's: nothing longer is summed.
    let n = shape.declared.len();
    if sizes.len() != n || n < 2 {
        return Err("Those sizes don't fit the split.".into());
    }
    let sum: f64 = sizes.iter().map(|&size| f64::from(size)).sum();
    if sum <= 0. || !sum.is_finite() || !sizes.iter().all(|size| size.is_finite() && *size >= 0.) {
        return Err("Those sizes don't fit the split.".into());
    }
    for size in &mut sizes {
        *size = (f64::from(*size) / sum) as f32;
    }
    // Rounding: a share dragged to its floor may land a hair under it,
    // relative to the floor (a small one at a large size still counts).
    let floors = pane_minimums(shape, (view.width, view.height));
    if sizes.iter().zip(&floors).any(|(&share, &floor)| share < floor - floor * 1e-3) {
        return Err("Those sizes don't fit the split.".into());
    }
    // What the plugin keeps is no less than each floor: saved, it would be
    // the next tree's declared share, and the next commit's floor.
    snap_to_floors(&mut sizes, &floors);
    dispatch_payload(
        payload_target(conn, handle, view, cx),
        t::UiEvent::SplitResized((split, sizes)),
        cx,
    );
    Ok(())
}

/// What a computer dropped (`Request::ViewDrop`).
pub(super) struct Dropped {
    pub target: String,
    pub from: u64,
    pub payload: String,
    pub edge: wire::DropEdge,
    pub reference: bool,
}

/// `Request::ViewDrop`: both handlers in their views' trees (or rows), and
/// for an item of a list, an edge along the list.
pub(super) fn drop(conn: u64, handle: u64, drop: Dropped, cx: &mut App) -> Result<(), String> {
    use crate::plugins::view::MENTION_TARGET;
    use wire::{DropEdge, EventKind};

    spend(conn, cx)?;
    check_len(&drop.target, MAX_NAME)?;
    check_len(&drop.payload, MAX_PAYLOAD)?;
    let views = &cx.global::<RemoteViews>().views;
    let view = views.get(&(conn, handle)).ok_or("No such view.")?;
    check_events(conn, view, cx)?;
    let edge = match drop.edge {
        DropEdge::Center => t::DropEdge::Center,
        DropEdge::Left => t::DropEdge::Left,
        DropEdge::Right => t::DropEdge::Right,
        DropEdge::Top => t::DropEdge::Top,
        DropEdge::Bottom => t::DropEdge::Bottom,
        DropEdge::Unknown => return Err("The remote computer doesn't know that drop edge.".into()),
    };
    let from = views.get(&(conn, drop.from)).ok_or("No such view.")?;
    check_events(conn, from, cx)?;
    let (target_kind, source_kind) = if drop.reference {
        if drop.payload.starts_with("mention:") != drop.target.starts_with(MENTION_TARGET) {
            return Err("That drop target isn't in the view.".into());
        }
        (EventKind::DropReference, EventKind::DragReference)
    } else {
        if from.plugin != view.plugin {
            return Err("Only the plugin's own views take its drags.".into());
        }
        (EventKind::Drop, EventKind::Drag)
    };
    if !view.has_handler(target_kind, &drop.target) {
        return Err("That drop target isn't in the view.".into());
    }
    if !from.has_handler(source_kind, &drop.payload) {
        return Err("That drag isn't in the view.".into());
    }
    // An item of a list (`list-drops`, by its handler's action as drawn)
    // takes a drop before or after it, as this Mac's list_edge picks.
    let config = cx.global::<crate::plugins::config::UiConfig>();
    let axis = cx.try_global::<registry::PluginRegistry>().and_then(|r| {
        let entry = r.active(&view.plugin, config)?;
        let list =
            entry.list_drops.iter().find(|(p, _)| registry::action_has_prefix(&drop.target, p));
        list.map(|(_, axis)| *axis)
    });
    let along = match axis {
        None => true,
        Some(t::Axis::Vertical) => matches!(edge, t::DropEdge::Top | t::DropEdge::Bottom),
        Some(t::Axis::Horizontal) => matches!(edge, t::DropEdge::Left | t::DropEdge::Right),
    };
    if !along {
        return Err("That edge isn't along the list.".into());
    }
    let action = if drop.reference {
        drop.target.strip_prefix(MENTION_TARGET).map(str::to_owned).unwrap_or(drop.target)
    } else {
        drop.target
    };
    let info = t::DropInfo { action, payload: drop.payload, edge };
    let event =
        if drop.reference { t::UiEvent::ReferenceDropped(info) } else { t::UiEvent::Dropped(info) };
    dispatch_payload(payload_target(conn, handle, view, cx), event, cx);
    Ok(())
}

/// The longest text an intercepted key may carry or leave in its input
/// (the input's whole text): what a whole tree may be, so any text a tree
/// could show in the field passes (a big pasted prompt's submit key too).
/// `Request::ViewInput` has no bound of its own past the channel's.
const MAX_INPUT_TEXT: usize = proto::MAX_TREE_BYTES;

/// The longest key name an input may intercept.
const MAX_KEY: usize = 64;

/// `Request::ViewInputKey`: the text applies first, as an edit, then the
/// plugin gets the key.
pub(super) fn input_key(
    conn: u64,
    handle: u64,
    input: Input,
    key: String,
    cx: &mut App,
) -> Result<(), String> {
    let Input { id, text, cursor, seq, reset, .. } = input;
    spend(conn, cx)?;
    check_len(&id, MAX_NAME)?;
    check_len(&text, MAX_INPUT_TEXT)?;
    // An empty id is a view's own key (`Request::ViewKey`), never an input's.
    if id.is_empty() {
        return Err("That input isn't in the view.".into());
    }
    let remote = cx.global::<RemoteViews>();
    let view = remote.views.get(&(conn, handle)).ok_or("No such view.")?;
    check_events(conn, view, cx)?;
    if !view.named.inputs.contains(&id) && !view.named_before.inputs.contains(&id) {
        return Err("That input isn't in the view.".into());
    }
    // The shell new terminals start, which runs as the user.
    if view.plugin == "hal.terminal" && id == "shell" {
        return Err(LIFECYCLE_REFUSED.into());
    }
    if key.len() > MAX_KEY
        || ![&view.named, &view.named_before]
            .into_iter()
            .any(|named| named.intercepts.get(&id).is_some_and(|keys| keys.contains(&key)))
    {
        return Err("That input doesn't take that key.".into());
    }
    let seen_focus = remote.seen_focus.contains(&conn);
    let view =
        cx.global_mut::<RemoteViews>().views.get_mut(&(conn, handle)).ok_or("No such view.")?;
    apply_edit(view, &id, &text, seq, reset);
    // The text the plugin gets: the field's, which an older edit leaves as
    // it was (set by the plugin, or a `ViewInput`), checked too.
    let field = &view.inputs[&id].text;
    check_len(field, MAX_INPUT_TEXT)?;
    let text = field.clone();
    let cursor = clamp_cursor(&text, cursor);
    let event = t::UiEvent::InputKey((t::InputState { id, text, cursor }, key));
    let changed = view.inputs_changed;
    let (plugin, info, origin) =
        (view.plugin.clone(), view.info(), view.origin(conn, handle, seen_focus));
    dispatch(origin, &plugin, &info, event, cx);
    if changed {
        cx.global_mut::<Remote>().dirty.views = true;
        arm_flush(cx);
    }
    Ok(())
}

fn payload_target(
    conn: u64,
    handle: u64,
    view: &RemoteView,
    cx: &App,
) -> (String, t::ViewInfo, registry::RemoteOrigin) {
    let seen_focus = cx.global::<RemoteViews>().seen_focus.contains(&conn);
    (view.plugin.clone(), view.info(), view.origin(conn, handle, seen_focus))
}

fn dispatch_payload(
    (plugin, info, origin): (String, t::ViewInfo, registry::RemoteOrigin),
    event: t::UiEvent,
    cx: &mut App,
) {
    dispatch(origin, &plugin, &info, event, cx);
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
    let mut restamp = std::mem::take(&mut view.inputs_changed);
    if let Rendered::Nodes { nodes, rebuilt } = rendered {
        let nodes = nodes.map_err(|err| format!("The plugin failed: {err}"))?;
        if rebuilt || view.nodes.as_ref() != Some(&nodes) {
            if !nodes.is_empty() {
                check_tree(&nodes)
                    .map_err(|why| format!("The plugin drew a broken tree: {why}"))?;
            }
            let desktop = view.form_factor == t::FormFactor::Desktop;
            let converted = view_nodes::tree(
                &nodes,
                images,
                view_nodes::Detail { desktop, events: view.events },
                &view.sliders,
            );
            view.nodes = Some(nodes);
            view.base = Some(converted.nodes);
            view.scenes = converted.scenes;
            view.base_images = converted.images;
            restamp = true;
        }
    }
    let mut tree_changed = false;
    if restamp {
        let mut nodes = view.base.clone().unwrap_or_default();
        stamp_inputs(&mut nodes, &view.inputs);
        tree_changed = view.sent.as_ref() != Some(&nodes);
        view.sent = Some(nodes);
    }
    // Scenes the phone lacks, before the tree that names them.
    let shown = view.shown_scenes();
    let (mut messages, hotspots_changed) = scene_messages(view, &shown, scene)?;
    view.hotspots.retain(|name, _| shown.contains(name));
    view.scene_versions.retain(|name, _| shown.contains(name));
    if tree_changed || hotspots_changed {
        let nodes = view.sent.clone().unwrap_or_default();
        let shown = view.scenes.iter().filter_map(|name| view.hotspots.get(name)).flatten();
        let actions = Actions::of(&nodes, shown);
        view.previous = std::mem::replace(&mut view.actions, actions);
        if tree_changed {
            view.rev += 1;
            let named = Named::of(&nodes);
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
            // Only a tree that passed is what the phone may ask about.
            view.named_before = std::mem::replace(&mut view.named, named);
            // Rows of keys neither list has any more can't be fired.
            let (now, before) = (&view.named, &view.named_before);
            view.rows.retain(|list, rows| {
                let keys = [now.lists.get(list), before.lists.get(list)];
                rows.retain(|key, _| keys.iter().flatten().any(|k| k.contains(key)));
                !rows.is_empty()
            });
            view.inputs.retain(|id, _| now.inputs.contains(id) || before.inputs.contains(id));
            view.told.retain(|p| now.processes.contains(p));
            messages.push(message);
            view.unoffered.extend(view.base_images.iter().cloned());
        }
    }
    Ok(messages)
}

/// The view's text inputs with its own text for each: what the phone draws.
fn stamp_inputs(nodes: &mut [wire::ViewNode], inputs: &HashMap<String, PhoneInput>) {
    for node in nodes {
        if let wire::NodeKind::TextInput { id, value, edit, reset, .. } = &mut node.kind {
            let held = inputs.get(id.as_str());
            *value = Some(held.map(|i| i.text.clone()).unwrap_or_default());
            *edit = held.map_or(0, |i| i.edit);
            *reset = held.map_or(0, |i| i.reset);
        }
    }
}

/// The `Event::Scene`s of `names` the phone lacks (by `scene`, which looks
/// one up), and whether the hotspots they hold changed. Records what's sent.
fn scene_messages(
    view: &mut RemoteView,
    names: &[String],
    scene: &dyn Fn(&str) -> Option<std::sync::Arc<vector::Stored>>,
) -> Result<(Vec<String>, bool), String> {
    let mut messages = Vec::new();
    let mut hotspots_changed = false;
    for name in names {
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
    Ok((messages, hotspots_changed))
}

/// Render `keys` of `view`'s list `list` and return the messages that send
/// them: their scenes, then `Event::ListRows` in pieces under
/// `MAX_TREE_BYTES`. A row that fails, or is too big alone, goes without
/// nodes. Remembers what the rows may fire.
fn send_rows(
    view: &mut RemoteView,
    (conn, handle): (u64, u64),
    list: &str,
    keys: &[String],
    cx: &mut App,
) -> Result<Vec<String>, String> {
    let info = view.info();
    let seen_focus = cx.global::<RemoteViews>().seen_focus.contains(&conn);
    let origin = view.origin(conn, handle, seen_focus);
    let mut rows = Vec::with_capacity(keys.len());
    for key in keys {
        let rendered = registry::rendering_for_phone(|| {
            registry::as_remote(Some(origin.clone()), || {
                render_item(&view.plugin, &info, list, key, cx)
            })
        });
        let nodes = match rendered {
            Ok(nodes) if !nodes.is_empty() && check_tree(&nodes).is_ok() => nodes,
            Ok(_) => Vec::new(),
            Err(err) => {
                log!("[remote] {} couldn't draw row {key} of {list}: {err}", view.plugin);
                Vec::new()
            }
        };
        let mut images = std::mem::take(&mut cx.global_mut::<Remote>().images);
        let desktop = view.form_factor == t::FormFactor::Desktop;
        let converted = view_nodes::tree(
            &nodes,
            &mut images,
            view_nodes::Detail { desktop, events: view.events },
            &view.sliders,
        );
        cx.global_mut::<Remote>().images = images;
        rows.push((key.clone(), converted));
    }
    // Each row as it goes: one too big goes without nodes, and so without
    // the scenes it names.
    let rows: Vec<Fitted> =
        rows.into_iter().map(|(key, converted)| fit_row(key, converted)).collect();
    let plugin = view.plugin.clone();
    let lookup = |name: &str| vector::lookup(&plugin, name, cx);
    let mut names: Vec<String> = Vec::new();
    for fitted in &rows {
        for name in &fitted.scenes {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
    }
    let (mut messages, _) = scene_messages(view, &names, &lookup)?;
    let mut batch: Vec<wire::ListRow> = Vec::new();
    let mut size = 0;
    let event = |rows: Vec<wire::ListRow>| {
        encode(&ServerMessage::Event(proto::Event::ListRows {
            view: handle,
            list: list.to_owned(),
            rows,
        }))
    };
    let mut pictures = Vec::new();
    for Fitted { row, bytes, scenes, images } in rows {
        pictures.extend(images);
        let key = row.key.clone();
        let sent = sent_row(view, &row, scenes);
        if size + bytes > proto::MAX_TREE_BYTES - 1024 && !batch.is_empty() {
            messages.push(event(std::mem::take(&mut batch))?);
            size = 0;
        }
        size += bytes;
        view.rows.entry(list.to_owned()).or_default().insert(key, sent);
        batch.push(row);
    }
    if !batch.is_empty() {
        messages.push(event(batch)?);
    }
    offer_images(view, pictures);
    // Only the latest asked for are kept (and drawn again on a rebuild).
    if let Some(held) = view.rows.get_mut(list) {
        forget_oldest_rows(held, proto::MAX_ROWS_HELD);
    }
    Ok(messages)
}

/// A row as it goes ([`fit_row`]).
struct Fitted {
    row: wire::ListRow,
    /// Its size in the event.
    bytes: usize,
    /// The scenes and pictures it shows, as sent.
    scenes: Vec<String>,
    images: Vec<(String, Staged)>,
}

/// Row `key` as it goes: without its nodes (and so naming no scene or
/// picture) if it's too big alone.
fn fit_row(key: String, converted: view_nodes::Converted) -> Fitted {
    let row = wire::ListRow { key, nodes: converted.nodes };
    let bytes = serde_json::to_string(&row).map_or(usize::MAX, |json| json.len());
    // Room for the event around it.
    if bytes > proto::MAX_TREE_BYTES - 1024 {
        let bytes = row.key.len() + 32;
        let row = wire::ListRow { key: row.key, nodes: Vec::new() };
        return Fitted { row, bytes, scenes: Vec::new(), images: Vec::new() };
    }
    Fitted { row, bytes, scenes: converted.scenes, images: converted.images }
}

/// How many picture refs a view remembers it was sent.
const MAX_OFFERED_IMAGES: usize = 4096;

/// `staged` (pictures a tree or row of `view` named) went to its
/// connection: it may fetch them, each as exactly what it stood for. A ref
/// the view was already sent for something else (a hash collision) keeps
/// the first.
fn offer_images(view: &mut RemoteView, staged: Vec<(String, Staged)>) {
    for (key, source) in staged {
        if let std::collections::hash_map::Entry::Vacant(e) = view.offered.entry(key) {
            view.offered_order.push_back(e.key().clone());
            e.insert(source);
        }
    }
    while view.offered_order.len() > MAX_OFFERED_IMAGES {
        if let Some(old) = view.offered_order.pop_front() {
            view.offered.remove(&old);
        }
    }
}

/// What picture `image` stands for, if a view of connection `conn` was
/// sent it: exactly what that view was sent.
pub(super) fn offered_image(conn: u64, image: &str, cx: &App) -> Option<Staged> {
    let views = cx.try_global::<RemoteViews>()?;
    (views.views.range((conn, 0)..=(conn, u64::MAX)))
        .find_map(|(_, v)| v.offered.get(image).cloned())
}

/// What `row` (as sent, showing `scenes`) may fire, show and mount: only
/// what the computer was sent of it, so a row sent empty offers nothing.
/// Its scenes' hotspots as the view has them now (sent before the row).
fn sent_row(view: &mut RemoteView, row: &wire::ListRow, scenes: Vec<String>) -> SentRow {
    let hotspots = scenes.iter().filter_map(|n| view.hotspots.get(n)).flatten();
    let actions = Actions::of(&row.nodes, hotspots);
    let slots = Named::of(&row.nodes).slots;
    view.rows_asked += 1;
    SentRow { asked: view.rows_asked, actions, scenes, slots }
}

/// Keep the `max` rows of `held` asked for last.
fn forget_oldest_rows(held: &mut HashMap<String, SentRow>, max: usize) {
    if held.len() <= max {
        return;
    }
    let mut asked: Vec<u64> = held.values().map(|r| r.asked).collect();
    asked.sort_unstable();
    let cut = asked[held.len() - max];
    held.retain(|_, row| row.asked >= cut);
}

/// What the Mac does of the effects of handling a tap on a phone
/// (`origin`): a copy goes to the phone's clipboard, a conversation or a
/// web page opened opens on the phone, and text set in an input is that view's; what would
/// land on the Mac's screen (opening other things, panes, focus, modals,
/// dialogs, layouts, scrolling, screenshots, pictures on the clipboard) is
/// dropped, and so is a capability prompt (none is made: see `grants::gate`).
/// The rest (renders, timers, storage, threads, host calls) as usual.
/// Commands and calls to plugins it asks for run with the phone as origin
/// too (see `registry::defer_effects`).
///
/// A paired computer's desktop view (`remote.mount`) gets more of them, as
/// the design's dispositions say ([`on_desktop`]): opening a panel or file
/// of this Mac opens it there as one of its views, scrolling and focus go
/// to that view, a picture copied goes to its clipboard, and a plugin's
/// notification shows there, naming this Mac.
///
/// Checked at delivery: nothing goes to a view that's gone (unmounted, its
/// connection closed or replaced) or, for a desktop view, to a computer
/// that may no longer use panels. The data effects still apply.
pub fn phone_effects(
    plugin: &str,
    remote: &RemoteOrigin,
    effects: Vec<Effect>,
    cx: &mut App,
) -> Vec<Effect> {
    let origin = remote.origin;
    // The very mount it came from: a view mounted again under the same
    // handle is another (its own timers and replies are its own).
    let live = cx
        .try_global::<RemoteViews>()
        .and_then(|v| v.views.get(&(origin.conn, origin.view)))
        .is_some_and(|v| remote.mount.as_ref().is_none_or(|m| m.view_id == v.view_id))
        && (remote.mount.is_none() || desktop_allowed(origin.conn, cx));
    let send = |event: proto::Event, cx: &App| {
        if !live {
            return;
        }
        if let Some(c) = cx.try_global::<Remote>().and_then(|r| r.conns.get(&origin.conn)) {
            c.out.send(&ServerMessage::Event(event));
        }
    };
    // A desktop view's are named, so its computer can drop them if the
    // view went meanwhile; a phone's go as they always have.
    let view = remote.mount.as_ref().map(|_| origin.view);
    let mut kept = Vec::new();
    for effect in effects {
        if let Some(mount) = &remote.mount {
            // Gone to in that view, so its next match is found from there,
            // as a reveal's is (`textfiles::find_next`); no other view's.
            if let Effect::FileViewScroll(file, line) = effect
                && live
                && let Some(file) = crate::textfiles::get(plugin, file)
            {
                // Past the end of a file read through: its last line, as
                // this computer's viewer clamps it (not while still being
                // read: more lines may come).
                let lines = file.line_count();
                let line = if file.is_indexed() { line.min(lines.saturating_sub(1)) } else { line };
                let live = |key| mount_live(key, cx);
                file.set_remote_cursor(crate::textfiles::mount_key(remote), line, live);
            }
            match on_desktop(&effect, origin.view, mount) {
                OnDesktop::Phone => {}
                OnDesktop::Drop => continue,
                OnDesktop::Send(event) => {
                    send(*event, cx);
                    continue;
                }
                OnDesktop::CopyImage(png) => {
                    if live {
                        let image = cx.global_mut::<Remote>().images.copied(origin.conn, png);
                        send(proto::Event::CopyImage { view: origin.view, image }, cx);
                    }
                    continue;
                }
                OnDesktop::Toast(spec) => {
                    let name = plugin_name(plugin, cx);
                    send(toast(origin.view, plugin, name, spec), cx);
                    continue;
                }
            }
        }
        // The window's layout arranges this Mac's window (a launcher asking
        // it to `show-instead`): nothing a remote view may move.
        if let Effect::CallPlugin(target, ..) = &effect
            && layout_target(target, cx)
        {
            continue;
        }
        match on_phone(&effect) {
            OnPhone::Keep => kept.push(effect),
            OnPhone::Drop => {}
            OnPhone::CopyText(text) => {
                send(proto::Event::CopyText { text: text.to_owned(), view }, cx);
            }
            OnPhone::OpenThread(thread) => {
                send(proto::Event::OpenThread { thread: thread.to_owned(), view }, cx);
            }
            OnPhone::OpenUrl(url, browser) => {
                send(proto::Event::OpenUrl { url: url.to_owned(), browser, view }, cx);
            }
            OnPhone::SetInput(id, text) => set_input(origin, id, |_| text.to_owned(), cx),
            OnPhone::ReplaceInput(id, start, end, text) => {
                set_input(origin, id, |old| replace_range(old, start, end, text), cx);
            }
        }
    }
    kept
}

/// Whether the remote view `key` (`textfiles::mount_key`) is still
/// mounted: that very mount, not another under the same handle.
pub fn mount_live(key: crate::textfiles::MountKey, cx: &App) -> bool {
    let (conn, view, id) = key;
    cx.try_global::<RemoteViews>()
        .and_then(|v| v.views.get(&(conn, view)))
        .is_some_and(|v| id == 0 || v.view_id == id)
}

/// Set the text of input `id` in the phone's view `origin` to what `text`
/// makes of the old one, as the plugin asked while handling its tap, and
/// send the view again.
fn set_input(origin: PhoneOrigin, id: &str, text: impl FnOnce(&str) -> String, cx: &mut App) {
    if !cx.has_global::<RemoteViews>() {
        return;
    }
    let Some(view) = cx.global_mut::<RemoteViews>().views.get_mut(&(origin.conn, origin.view))
    else {
        return;
    };
    let input = view.inputs.entry(id.to_owned()).or_default();
    input.text = text(&input.text);
    input.reset += 1;
    view.inputs_changed = true;
    cx.global_mut::<Remote>().dirty.views = true;
    arm_flush(cx);
}

/// `old` with bytes `start..end` replaced by `text`, both ends moved back to
/// character boundaries and into it (as `replace-input-range` does).
fn replace_range(old: &str, start: u32, end: u32, text: &str) -> String {
    let boundary = |at: u32| {
        let mut at = (at as usize).min(old.len());
        while !old.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    let (start, end) = (boundary(start), boundary(end));
    let (start, end) = (start.min(end), start.max(end));
    // Both are boundaries in `old`, so `get` always finds them.
    let (before, after) = (old.get(..start).unwrap_or(old), old.get(end..).unwrap_or(""));
    format!("{before}{text}{after}")
}

/// What a desktop view's effect does on the computer showing it, past
/// what [`on_phone`] does for a phone's.
enum OnDesktop<'e> {
    /// As for a phone ([`on_phone`]).
    Phone,
    Drop,
    Send(Box<proto::Event>),
    /// A picture on its clipboard, served by ref.
    CopyImage(&'e [u8]),
    /// A notification to show there.
    Toast(&'e t::NotificationSpec),
}

/// Where an effect of a computer's desktop view goes (the design's
/// dispositions): opening a panel or a file of this Mac's opens it there,
/// as a view of this Mac (a thread or a web page as for a phone);
/// scrolling and focus go to that view, by node, and a file view's line
/// by its file; a copied picture and a notification go there; the rest as
/// [`on_phone`] says.
fn on_desktop<'e>(effect: &'e Effect, view: u64, mount: &MountContext) -> OnDesktop<'e> {
    fn elsewhere(reference: &str) -> bool {
        let web = |p: &str| reference.get(..p.len()).is_some_and(|r| r.eq_ignore_ascii_case(p));
        !reference.starts_with("thread:")
            && !web("https://")
            && !web("http://")
            && reference
                .split_once(':')
                .is_some_and(|(kind, rest)| !kind.is_empty() && !rest.is_empty())
    }
    let open = |reference: &str, tab: bool| {
        OnDesktop::Send(Box::new(proto::Event::Open {
            view,
            reference: reference.to_owned(),
            tab,
            props: String::new(),
        }))
    };
    match effect {
        Effect::Open(reference, _)
        | Effect::OpenChoosing(reference)
        | Effect::OpenNavigate(reference)
            if elsewhere(reference) =>
        {
            open(reference, false)
        }
        Effect::OpenInTab(reference) if elsewhere(reference) => open(reference, true),
        Effect::ScrollToNode(node) => OnDesktop::Send(Box::new(proto::Event::ViewScroll {
            view,
            node: node.clone(),
            child: None,
        })),
        Effect::ScrollToChild(node, child) => OnDesktop::Send(Box::new(proto::Event::ViewScroll {
            view,
            node: node.clone(),
            child: Some(*child),
        })),
        // The line of its own file view, in that view only (not this
        // Mac's views of the file): the computer pages it in.
        Effect::FileViewScroll(file, line) | Effect::FileViewReveal(file, line) => {
            OnDesktop::Send(Box::new(proto::Event::FileViewScroll {
                view,
                file: *file,
                line: *line,
                reveal: matches!(effect, Effect::FileViewReveal(..)),
            }))
        }
        Effect::FocusInput(input) => {
            OnDesktop::Send(Box::new(proto::Event::ViewFocus { view, input: Some(input.clone()) }))
        }
        // Only its own view: another of the plugin's is on this Mac's
        // screen, or another computer's.
        Effect::FocusView(id) | Effect::FocusViewItself(id) if *id == mount.view_id => {
            OnDesktop::Send(Box::new(proto::Event::ViewFocus { view, input: None }))
        }
        Effect::FocusView(_) | Effect::FocusViewItself(_) => OnDesktop::Drop,
        Effect::CopyImage(png) => OnDesktop::CopyImage(png),
        Effect::Notify(_, _, spec) => OnDesktop::Toast(spec),
        _ => OnDesktop::Phone,
    }
}

/// `plugin`'s name as the user knows it (its manifest's), else its id.
fn plugin_name(plugin: &str, cx: &App) -> String {
    let config = cx.global::<crate::plugins::config::UiConfig>();
    (cx.try_global::<registry::PluginRegistry>())
        .and_then(|r| {
            r.manifests(config).into_iter().find(|m| m.id == plugin).map(|m| m.name.clone())
        })
        .unwrap_or_else(|| plugin.to_owned())
}

/// A plugin's notification as a desktop view's computer shows it.
fn toast(view: u64, plugin: &str, plugin_name: String, spec: &t::NotificationSpec) -> proto::Event {
    proto::Event::Toast {
        view: Some(view),
        plugin: plugin.to_owned(),
        plugin_name,
        key: spec.key.clone(),
        level: match spec.level {
            t::NotificationLevel::Info => proto::ToastLevel::Info,
            t::NotificationLevel::Success => proto::ToastLevel::Success,
            t::NotificationLevel::Warning => proto::ToastLevel::Warning,
            t::NotificationLevel::Error => proto::ToastLevel::Error,
        },
        title: spec.title.clone(),
        body: spec.body.clone(),
    }
}

enum OnPhone<'e> {
    Keep,
    Drop,
    CopyText(&'e str),
    OpenThread(&'e str),
    /// A web page, and whether in the browser past any link claim.
    OpenUrl(&'e str, bool),
    SetInput(&'e str, &'e str),
    ReplaceInput(&'e str, u32, u32, &'e str),
}

/// Whether `target`, however a plugin spelled it (`layouts` for
/// `hal.layouts`), is the window's layout, or the built-in one: it arranges
/// this computer's window (`show-instead`, `hand-over`), which nothing a
/// remote view led to may do.
pub(crate) fn layout_target(target: &str, cx: &App) -> bool {
    let resolved = cx
        .try_global::<registry::PluginRegistry>()
        .and_then(|_| registry::resolve_id(target, cx).ok())
        .unwrap_or_else(|| target.to_owned());
    resolved == "hal.layouts" || resolved == layout_plugin(cx)
}

/// The plugin drawing this Mac's window's layout (`hal.layouts` unless the
/// user picked another's).
fn layout_plugin(cx: &App) -> String {
    let layout =
        cx.try_global::<registry::PluginRegistry>().and_then(|_| registry::current_layout(cx));
    layout
        .as_deref()
        .and_then(registry::split_qualified)
        .map_or_else(|| "hal.layouts".to_owned(), |(plugin, _)| plugin.to_owned())
}

/// Where an effect of a phone's tap goes. No `_` arm: a new effect must be
/// placed by hand.
fn on_phone(effect: &Effect) -> OnPhone<'_> {
    use OnPhone::{Drop, Keep};
    fn thread(reference: &str) -> Option<&str> {
        reference.strip_prefix("thread:").filter(|id| !id.is_empty())
    }
    /// A web page the phone opens itself (in the panel a link offer names,
    /// or its browser).
    fn web(reference: &str) -> bool {
        let lower = |n: usize| reference.get(..n).map(str::to_ascii_lowercase);
        lower(8).as_deref() == Some("https://") || lower(7).as_deref() == Some("http://")
    }
    match effect {
        Effect::Copy(text) => OnPhone::CopyText(text),
        Effect::SelectThread(id) => OnPhone::OpenThread(id),
        Effect::Open(reference, _)
        | Effect::OpenChoosing(reference)
        | Effect::OpenNavigate(reference)
        | Effect::OpenInTab(reference)
            if thread(reference).is_some() =>
        {
            thread(reference).map_or(Drop, OnPhone::OpenThread)
        }
        Effect::OpenUrl(url) if web(url) => OnPhone::OpenUrl(url, true),
        Effect::Open(reference, _)
        | Effect::OpenChoosing(reference)
        | Effect::OpenNavigate(reference)
        | Effect::OpenInTab(reference)
            if web(reference) =>
        {
            OnPhone::OpenUrl(reference, false)
        }
        Effect::SetInputText(id, text) => OnPhone::SetInput(id, text),
        Effect::ReplaceInputRange(id, start, end, text) => {
            OnPhone::ReplaceInput(id, *start, *end, text)
        }
        // The Mac's screen: windows, panes, focus, dialogs, scrolling,
        // inputs' chips (the phone draws none), and a capability prompt
        // (nobody may be at the Mac to answer it; `gate` makes none).
        Effect::RequestCapability(..)
        | Effect::NewThread(_)
        | Effect::NewPaneThread(_)
        | Effect::NewProjectlessThread(_)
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
        | Effect::OpenNavigate(_)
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
        | Effect::FileViewReveal(..)
        | Effect::SetInputChips(..) => Drop,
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
        | Effect::PinThread(..)
        | Effect::UnpinThread(..)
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
        | Effect::SetThreadBackground(..)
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
        | Effect::SetMenus(..)
        | Effect::RefreshHostChanges
        | Effect::RefreshUsageOverview(..)
        | Effect::SetAppIcon(_)
        | Effect::SetMentionables(_)
        | Effect::Publish { .. }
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
        | Effect::AccountsAck(_)
        | Effect::ImportsChanged
        | Effect::ImportRefresh
        | Effect::ImportLoad(..)
        | Effect::ImportCreate(..)
        | Effect::CustomizePlugin(_)
        | Effect::CreatePlugin(..)
        | Effect::MergePluginUpdate(_)
        | Effect::ResetPlugin(_)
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
        | Effect::Remote(_)
        | Effect::Computers(_)
        | Effect::LoadEarlier(_)
        | Effect::RemoteSend(..) => Keep,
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
                // Never listed (`phone_panels` leaves them out).
                t::PanelScope::Nested => proto::PanelScope::Unknown,
            },
            icon: p.icon,
            extension_point: None,
            summary: None,
            order: None,
        })
        .collect();
    let links = registry.link_offers(config);
    proto::Catalog { fences, panels, links, ..proto::Catalog::default() }
}

/// What a computer that may use panels is offered (`Welcome` and
/// `Event::ComputerCatalog`): what the Mac's window offers, from the
/// running plugins' manifests and extensions
/// ([`registry::PluginRegistry::computer_panels`]), never from a window or
/// layout, so a headless Mac offers the same. Leaves out the toast and
/// modifier-hint panels, which show themselves (as the pane picker does).
/// An extension at the conversation's drawer is a thread's; the rest are
/// placed by project, as the picker lists them.
pub(super) fn computer_catalog(cx: &App) -> proto::Catalog {
    let Some(registry) = cx.try_global::<registry::PluginRegistry>() else {
        return proto::Catalog::default();
    };
    let config = cx.global::<crate::plugins::config::UiConfig>();
    let hint = cx.try_global::<crate::plugins::hint::ModifierHint>();
    let toasts = cx.try_global::<crate::plugins::notifications::Notifications>();
    let panels = registry
        .computer_panels(config)
        .into_iter()
        .filter(|p| {
            let id = format!("{}/{}", p.plugin, p.panel);
            !hint.is_some_and(|h| h.is_hint_panel(&id))
                && !toasts.is_some_and(|n| n.is_toast_panel(&id))
        })
        .map(|p| {
            let (extension_point, summary, order) = match p.extension {
                Some((point, summary, order)) => {
                    (Some(point), (!summary.is_empty()).then_some(summary), Some(order))
                }
                None => (None, None, None),
            };
            let scope = if extension_point.as_deref() == Some(DRAWER_POINT) {
                proto::PanelScope::Thread
            } else if extension_point.is_none() && p.scope == t::PanelScope::App {
                proto::PanelScope::App
            } else {
                proto::PanelScope::Project
            };
            proto::PanelOffer {
                plugin: p.plugin,
                panel: p.panel,
                title: p.title,
                project: p.project,
                scope,
                icon: p.icon,
                extension_point,
                summary,
                order,
            }
        })
        .collect();
    proto::Catalog {
        panels,
        entries: computer_entries(cx),
        viewers: registry.computer_viewers(config),
        ..proto::Catalog::default()
    }
}

/// The terminal plugin's launcher (`terminal:new`).
const NEW_TERMINAL: &str = "terminal:new";
const NEW_TERMINAL_REFUSAL: &str = "A new terminal can't be opened from another computer this way.";

/// Check the opt-in against the plugin that actually draws this launcher.
fn check_desktop_launcher(
    mount: &Mount,
    plugin: &str,
    catalog: &proto::Catalog,
) -> Result<(), Refused> {
    let show = &mount.show;
    if show == NEW_TERMINAL {
        return Err(Refused::Error(NEW_TERMINAL_REFUSAL.into()));
    }
    if proto::view::is_launcher(show)
        && !catalog.offers_entry_from(show, mount.project.as_deref(), plugin)
    {
        return Err(Refused::NotOffered(format!("“{show}” isn't offered to other computers.")));
    }
    Ok(())
}

/// Whether a plugin's published catalog `entry` is offered to a paired
/// computer: anything but a launcher, unless the plugin declared that it
/// resolves the launcher in place (`catalog-entry.resolves-in-place`). A
/// launcher that does something when drawn would do it here for a view
/// nobody here sees: `terminal:new` stays refused even if a plugin flags
/// it, and a computer offers "New terminal on <this Mac>" itself
/// (`Request::TerminalCreate`).
fn offered_entry(entry: &t::CatalogEntry) -> bool {
    !proto::view::is_launcher(&entry.reference)
        || (entry.resolves_in_place && entry.reference != NEW_TERMINAL)
}

/// What running plugins published for this Mac's pane picker, as a paired
/// computer's picker lists them: those a panel a computer may have shows
/// (the same check a mount of the reference goes through), each with the
/// project a project plugin's belong to.
fn computer_entries(cx: &App) -> Vec<proto::EntryOffer> {
    let registry = cx.global::<registry::PluginRegistry>();
    let config = cx.global::<crate::plugins::config::UiConfig>();
    crate::plugins::screen::published(cx)
        .into_iter()
        .filter(|(_, entry)| offered_entry(entry))
        .filter_map(|(plugin, entry)| {
            let project = (registry.active(&plugin, config))
                .filter(|e| e.scoped())
                .and_then(|e| e.project_root())
                .map(|p| p.display().to_string());
            let panel = registry::resolve_reference(&entry.reference, cx).ok()?;
            if proto::view::is_launcher(&entry.reference)
                && !registry::split_qualified(&panel).is_some_and(|(owner, _)| owner == plugin)
            {
                return None;
            }
            let root = project.as_deref().map(std::path::Path::new);
            registry.computer_slot_panel(config, &panel, root).ok()?;
            Some(proto::EntryOffer {
                plugin,
                reference: entry.reference,
                title: entry.title,
                icon: entry.icon,
                detail: entry.detail,
                keywords: entry.keywords,
                project,
            })
        })
        .collect()
}

/// The conversation's drawer: extensions there are mounted with a thread.
const DRAWER_POINT: &str = "hal.conversation/drawer";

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

/// For tests elsewhere: a view `handle` of connection `conn` (a desktop
/// one, or a phone's), so effects for it are delivered.
#[cfg(test)]
pub fn test_mount(conn: u64, handle: u64, desktop: bool, cx: &mut App) {
    let form_factor = if desktop { t::FormFactor::Desktop } else { t::FormFactor::Phone };
    let view = RemoteView {
        view_id: 1000 + handle,
        plugin: "p".into(),
        surface: "x".into(),
        reference: "panel:p/x".into(),
        props: String::new(),
        width: 0.,
        height: 0.,
        form_factor,
        events: desktop,
        project: None,
        thread: None,
        slot: None,
        pending: false,
        rendered: None,
        nodes: None,
        base: None,
        sent: None,
        rev: 0,
        inputs: HashMap::new(),
        inputs_changed: false,
        named: Named::default(),
        named_before: Named::default(),
        rows: HashMap::new(),
        rows_asked: 0,
        commands: None,
        keys: None,
        sliders: Vec::new(),
        base_images: Vec::new(),
        unoffered: Vec::new(),
        offered: HashMap::new(),
        offered_order: std::collections::VecDeque::new(),
        behaviours: None,
        focused: false,
        pinned: None,
        client_keys: std::sync::Arc::default(),
        told: HashSet::new(),
        scenes: Vec::new(),
        scene_versions: HashMap::new(),
        hotspots: HashMap::new(),
        actions: Actions::default(),
        previous: Actions::default(),
    };
    cx.global_mut::<RemoteViews>().views.insert((conn, handle), view);
}

/// For tests elsewhere: desktop view `handle` of `conn`, of `plugin`,
/// whose current tree shows terminals `now` and whose tree before showed
/// `before`.
#[cfg(test)]
pub fn test_terminal_view(
    conn: u64,
    handle: u64,
    plugin: &str,
    now: &[&str],
    before: &[&str],
    cx: &mut App,
) {
    test_mount(conn, handle, true, cx);
    let view = cx.global_mut::<RemoteViews>().views.get_mut(&(conn, handle)).unwrap();
    view.plugin = plugin.to_owned();
    view.named.processes = now.iter().map(|p| (*p).to_owned()).collect();
    view.named_before.processes = before.iter().map(|p| (*p).to_owned()).collect();
}

/// For tests elsewhere: view `handle` of `conn`, a desktop view of the
/// terminal plugin's own pane showing `process`, at the root or (`slot`) in
/// another view's slot.
#[cfg(test)]
pub fn test_terminal_pane(conn: u64, handle: u64, process: &str, slot: bool, cx: &mut App) {
    test_mount(conn, handle, true, cx);
    let view = cx.global_mut::<RemoteViews>().views.get_mut(&(conn, handle)).unwrap();
    super::closing::TERMINAL_PLUGIN.clone_into(&mut view.plugin);
    super::closing::TERMINAL_PANE.clone_into(&mut view.surface);
    view.reference = format!("terminal:{process}");
    view.named.processes = std::iter::once(process.to_owned()).collect();
    view.slot = slot.then(|| proto::SlotOf { parent: 1, id: "pane".into() });
}

/// For tests elsewhere: what rendering view `handle` of `conn` pins first.
#[cfg(test)]
pub fn test_pin_shown(conn: u64, handle: u64, cx: &mut App) -> Result<(), String> {
    let mut view = cx.global_mut::<RemoteViews>().views.remove(&(conn, handle)).unwrap();
    let shown = pin_shown(&mut view, conn, cx);
    cx.global_mut::<RemoteViews>().views.insert((conn, handle), view);
    shown
}

/// For tests elsewhere: view `handle` of `conn`'s tree now shows terminals
/// `now`.
#[cfg(test)]
pub fn test_show_terminals(conn: u64, handle: u64, now: &[&str], cx: &mut App) {
    let view = cx.global_mut::<RemoteViews>().views.get_mut(&(conn, handle)).unwrap();
    view.named_before = std::mem::take(&mut view.named);
    view.named.processes = now.iter().map(|p| (*p).to_owned()).collect();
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
            granted: Default::default(),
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
