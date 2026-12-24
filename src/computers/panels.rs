//! Another computer's panels, drawn by it and shown here (T-mxmq, stage 1b
//! of `docs/design/desktop-remote-panels.md`): the computer is B, this app A.
//!
//! - **The reference.** A remote panel is `remote:<server>:panel:<plugin>/
//!   <panel>` (a resource one of B's panels opens, `remote:<server>:file:/…`),
//!   with [`RemoteProps`] as its props: B's own project and thread ids, and
//!   the panel's props, opaque here. Tabs and recents keep it as they keep
//!   any reference, and `PluginView` resolves it before any local plugin.
//! - **The worker side** ([`Desktop`], the session's extension): one mount
//!   store per computer ([`hal_remote_client::Mounts`], mounting as a
//!   desktop), what B's events for those views say, and their trees and
//!   scenes converted to WIT nodes off the main thread ([`Desktop::take`]).
//! - **The main side** ([`Panels`]): each mounted view's latest tree, rows,
//!   commands, keys, terminal screens and file lines, by mount handle. The
//!   view that mounted it reads them and is notified when they change, and
//!   nothing else is.
//!
//! What a remote view does goes to its computer and never to a local
//! plugin: actions, inputs, rows, commands and keys go through here. Calls
//! drawn from a tree of an older connection are refused; offline, nothing
//! goes at all.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::{App, ClipboardItem, Entity, SharedString, WeakEntity};
use hal_remote_client::mounts::{self, InputEvent, MountSpec, Mounts, Policy, TakenTree};
use hal_remote_client::{ExtOut, Extension};
use hal_remote_proto::{self as proto, Event, ReplyResult, Request, Response};
use serde::{Deserialize, Serialize};

use super::{Global_, ServerState, ids};
use crate::plugins::runtime::t;
use crate::plugins::vector::Stored;
use crate::plugins::view::PluginView;

/// A paired computer's session, as this app keeps one.
pub type Session = hal_remote_client::Session<Desktop>;

/// What a remote reference has after `remote:<server>:`, for a panel.
const PANEL: &str = "panel:";

/// Why a view went when its computer was forgotten.
const FORGOTTEN: &str = "That computer was forgotten.";

/// The most rows held for one list beyond those on screen, each way.
const ROW_MARGIN: u32 = 32;

/// The most rows held for one list of a view, whatever's on screen: what
/// the computer keeps sending again (and taking clicks in) for a view. A
/// row let go is asked for again when it's drawn.
pub const MAX_ROWS_HELD: usize = proto::MAX_ROWS_HELD;

/// How many rows past those on screen (`shown`) a list may hold.
pub fn row_slack(shown: usize) -> usize {
    (2 * ROW_MARGIN as usize).min(MAX_ROWS_HELD.saturating_sub(shown))
}

// ---- The reference ---------------------------------------------------------------------

/// What separates a remote reference from its context.
const CONTEXT: &str = "#ctx=";

/// A reference to something another computer shows: its server, the
/// reference as that computer has it (`panel:<plugin>/<panel>`, `file:/…`),
/// and where there it's shown. Written `remote:<server>:<reference>`, with
/// `#ctx=<json>` after it when it has a context: a pane keeps only its
/// reference, so the context goes with it into tabs and recents.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteRef {
    pub server: String,
    pub reference: String,
    pub context: RemoteProps,
}

impl RemoteRef {
    pub fn new(server: &str, reference: &str, context: RemoteProps) -> Self {
        RemoteRef { server: server.to_owned(), reference: reference.to_owned(), context }
    }

    /// The plugin and panel, for a panel.
    pub fn panel(&self) -> Option<(&str, &str)> {
        self.reference.strip_prefix(PANEL)?.split_once('/')
    }

    /// As a pane keeps it.
    pub fn qualified(&self) -> String {
        let base = ids::qualify(&self.server, &self.reference);
        if self.context == RemoteProps::default() {
            base
        } else {
            format!("{base}{CONTEXT}{}", self.context.write())
        }
    }
}

/// The remote panel or resource `reference` names, if it names one: a
/// reference of the other computer's, not a thread (an id without a colon)
/// or a folder (a path). A malformed one is never local either: it's
/// refused by [`ids::target`] wherever a local id is wanted.
pub fn parse(reference: &str) -> Option<RemoteRef> {
    let (base, context) = match reference.rsplit_once(CONTEXT) {
        Some((base, json)) => (base, serde_json::from_str(json).ok()?),
        None => (reference, RemoteProps::default()),
    };
    let remote = ids::remote(base)?;
    let inner = remote.id;
    let (kind, _) = inner.split_once(':')?;
    // A plugin's own kinds are qualified by its id (`hal.changes.pane`).
    let is_kind = !kind.is_empty()
        && kind.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'));
    (is_kind && !inner.starts_with('/')).then(|| RemoteRef::new(remote.server, inner, context))
}

/// Where on the other computer a remote reference is shown (its own ids),
/// and the panel's own props there, opaque here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteProps {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub props: String,
}

impl RemoteProps {
    /// As JSON, with no `#` in it (written `\u0023`, which reads back the
    /// same), so the context's start is the only `#ctx=` in a reference.
    pub fn write(&self) -> String {
        serde_json::to_string(self).unwrap_or_default().replace('#', "\\u0023")
    }
}

/// The rows a remote view's lists drew, frame by frame, so the computer
/// hears which are on screen: every row drawn counts, from the cache or not.
#[derive(Debug, Default)]
pub struct RowsDrawn {
    /// This frame's: by list, the first and last row drawn, and whether a
    /// row wasn't here.
    drawn: HashMap<String, (usize, usize, bool)>,
    /// What the computer was last told, by list.
    told: HashMap<String, (usize, usize)>,
}

impl RowsDrawn {
    /// Row `row` of `list` was drawn (`missing`: it isn't here yet).
    pub fn note(&mut self, list: &str, row: usize, missing: bool) {
        let drawn = self.drawn.entry(list.to_owned()).or_insert((row, row, false));
        *drawn = (drawn.0.min(row), drawn.1.max(row), drawn.2 || missing);
    }

    /// The lists whose rows on screen (first, last) the computer should
    /// hear about: a range it wasn't told, or one with a row missing.
    pub fn take(&mut self) -> Vec<(String, usize, usize)> {
        let mut out = Vec::new();
        for (list, (first, last, missing)) in std::mem::take(&mut self.drawn) {
            if missing || self.told.get(&list) != Some(&(first, last)) {
                self.told.insert(list.clone(), (first, last));
                out.push((list, first, last));
            }
        }
        out
    }

    /// A list no longer drawn: forget what it was told.
    pub fn forget(&mut self, keep: impl Fn(&str) -> bool) {
        self.told.retain(|list, _| keep(list));
    }
}

/// The key a remote view's inputs, scrolls and scenes go by, in place of a
/// plugin id: `remote:<server>:<mount>`, which no plugin id looks like, so
/// a local and a remote copy of a panel never share an input.
pub fn scope_key(server: &str, mount: u64) -> String {
    ids::qualify(server, &format!("view/{mount}"))
}

/// The server and mount of a [`scope_key`].
pub fn parse_scope(key: &str) -> Option<(&str, u64)> {
    let remote = ids::remote(key)?;
    let mount = remote.id.strip_prefix("view/")?.parse().ok()?;
    Some((remote.server, mount))
}

// ---- The worker side -------------------------------------------------------------------

/// What a desktop session keeps beyond the client's own: its mounted views
/// ([module docs](self)).
#[derive(Debug)]
pub struct Desktop {
    mounts: Mounts,
    /// The computer catalog the welcome had, for the welcome to use.
    welcome_catalog: Option<proto::Catalog>,
    effects: Vec<Effect>,
    /// Views whose keys changed, with all of them now.
    keys: HashMap<u64, Vec<proto::KeyOffer>>,
    behaviours: HashMap<u64, proto::Behaviours>,
    /// Each view's hovers and slider stops sent on this connection.
    sent: HashMap<u64, Sent>,
    /// Hovers and stops sent and not answered, by their tags (from
    /// [`PACED_TAG`] up): one refused (an older computer's budget, or a
    /// bad size) isn't the computer's after all.
    paced_asked: HashMap<u64, (u64, Paced)>,
    next_paced_tag: u64,
    /// The mounted view on this server that currently has keyboard focus on
    /// this Mac, if any.
    focused: Option<u64>,
    /// `ListRows` asked and not answered, by their tags (from [`ROWS_TAG`]
    /// up): the view, list and keys, asked for again after an error.
    rows_asked: HashMap<u64, (u64, String, Vec<String>)>,
    next_rows_tag: u64,
    /// Its interactive terminals ([`Feature::TerminalInput`]).
    pub(super) terms: super::term_worker::TermWorker,
    /// The host's run ([`proto::Event::TerminalBoot`]), which a create
    /// names: this connection's, none until it says.
    pub(super) boot: Option<String>,
    /// The host announced two different runs on this connection: no
    /// creates until the next one.
    boot_conflict: bool,
    /// A line of a file a view's tree doesn't show yet, by view: the host
    /// sends a plugin's effects before the tree it drew with them, so it
    /// waits for that view's next tree, and goes with it ([`Self::file_go`]).
    early: HashMap<u64, (u32, Go)>,
}

/// Where the tags of `ListRows` requests start: mounts are tagged by their
/// handles, which never get this high.
const ROWS_TAG: u64 = 1 << 63;

/// Where the tags of hovers and slider stops start, below [`ROWS_TAG`].
const PACED_TAG: u64 = 1 << 62;
// Terminal requests' tags stay below: a reply goes to one or the other.
const _: () = assert!(super::term_worker::LAST_TAG < PACED_TAG);

impl Default for Desktop {
    fn default() -> Self {
        // Each link's store counts its connections apart from the last
        // one's, so a view's generation never matches a later link's by
        // chance.
        static STORES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let store = STORES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Desktop {
            mounts: Mounts::new(Policy::DESKTOP).starting_at(store << 32),
            welcome_catalog: None,
            effects: Vec::new(),
            keys: HashMap::new(),
            behaviours: HashMap::new(),
            sent: HashMap::new(),
            paced_asked: HashMap::new(),
            next_paced_tag: PACED_TAG,
            focused: None,
            rows_asked: HashMap::new(),
            next_rows_tag: ROWS_TAG,
            terms: Default::default(),
            boot: None,
            boot_conflict: false,
            early: HashMap::new(),
        }
    }
}

/// What a remote view's effects ask of this app ([`Drained::effects`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    OpenThread {
        thread: String,
    },
    OpenUrl {
        url: String,
    },
    Open {
        view: u64,
        reference: String,
        tab: bool,
        props: String,
        /// In place of `view`, in the pane it's in (`Event::Open`'s).
        instead: bool,
    },
    Scroll {
        view: u64,
        node: String,
        child: Option<u32>,
    },
    Focus {
        view: u64,
        input: Option<String>,
    },
    FileScroll {
        view: u64,
        file: u32,
        go: Go,
    },
    Copy {
        text: String,
    },
    CopyImage {
        image: proto::ImageRef,
    },
    Toast {
        plugin_name: String,
        key: String,
        level: proto::ToastLevel,
        title: String,
        body: Option<String>,
    },
    Refused {
        plugin: String,
        reason: String,
    },
    TerminalOutput {
        view: u64,
        process: String,
    },
    AgentPane {
        op: String,
        thread: String,
        project: Option<String>,
        args: Vec<String>,
        check: bool,
    },
    /// A thread there replies to a local one ([`super::forward::deliver`]).
    ThreadMessage {
        op: String,
        thread: String,
        text: String,
        queue: bool,
        from: proto::FromThread,
    },
}

impl Extension for Desktop {
    fn computer_catalog(&mut self, catalog: Option<proto::Catalog>) {
        self.welcome_catalog = catalog;
    }

    fn welcome(&mut self, _host_version: &str, _catalog: Option<proto::Catalog>, out: &mut ExtOut) {
        // A desktop mounts from the computer catalog, never the phone's.
        let desktop_views = self.welcome_catalog.is_some();
        let (mounts, _) = self.mounts.welcome(self.welcome_catalog.take());
        self.keys.clear();
        self.behaviours.clear();
        self.sent.clear();
        self.paced_asked.clear();
        self.rows_asked.clear();
        self.early.clear();
        // A new connection: the last one's terminal handles are gone, and
        // its run waits to be said again.
        self.terms.reset();
        self.boot = None;
        self.boot_conflict = false;
        for request in mounts {
            let Request::MountView { view, .. } = &request else { continue };
            let view = *view;
            out.send(request, Some(view));
        }
        if desktop_views {
            let view = self.focused.filter(|v| self.mounts.spec(*v).is_some());
            out.send(Request::FocusView { view }, None);
        }
        out.changed();
    }

    fn event(&mut self, event: Event, out: &mut ExtOut) {
        let changed = match event {
            Event::View { view, rev, plugin, nodes } => {
                let (changed, requests) = self.mounts.tree(view, rev, plugin, nodes);
                for request in requests {
                    out.send(request, None);
                }
                for (view, request) in self.mounts.remount_shown(view) {
                    out.send(request, Some(view));
                }
                // A line that came before it: now or never.
                if let Some((file, go)) = self.early.remove(&view)
                    && self.mounts.shows_file(view, file) == Some(true)
                {
                    self.effect(Effect::FileScroll { view, file, go });
                }
                changed
            }
            Event::ListRows { view, list, rows } => self.mounts.rows(view, list, rows),
            Event::ViewCommands { view, commands } => self.mounts.set_commands(view, commands),
            Event::ViewKeys { view, keys } => {
                if self.mounts.spec(view).is_none() {
                    return;
                }
                self.keys.insert(view, keys);
                true
            }
            Event::ViewBehaviours { view, behaviours } => {
                if self.mounts.spec(view).is_none() {
                    return;
                }
                self.behaviours.insert(view, behaviours);
                true
            }
            Event::Scene { plugin, name, version, scene } => {
                self.mounts.scene(plugin, name, version, scene)
            }
            Event::ViewGone { view, reason, not_offered } => {
                self.early.remove(&view);
                self.mounts.view_gone(view, reason, not_offered)
            }
            Event::ComputerCatalog(catalog) => {
                if !self.mounts.set_catalog(catalog) {
                    return;
                }
                for (view, request) in self.mounts.remount_offered() {
                    out.send(request, Some(view));
                }
                true
            }
            Event::OpenThread { thread, view } => {
                self.is_mounted(view) && self.effect(Effect::OpenThread { thread })
            }
            Event::OpenUrl { url, view, .. } => {
                self.is_mounted(view) && self.effect(Effect::OpenUrl { url })
            }
            Event::Open { view, reference, tab, props, instead } => {
                self.mounts.spec(view).is_some()
                    && self.effect(Effect::Open { view, reference, tab, props, instead })
            }
            Event::ViewScroll { view, node, child } => {
                self.mounts.spec(view).is_some()
                    && self.effect(Effect::Scroll { view, node, child })
            }
            Event::FileViewScroll { view, file, line, reveal } => {
                self.file_go(view, file, Go { line, reveal })
            }
            // A computer's view moves the keyboard only within itself: one
            // that doesn't have it here can't claim it (say while the user
            // types in another pane and it mounts again on reconnect).
            Event::ViewFocus { view, input } => {
                self.focused == Some(view)
                    && self.mounts.spec(view).is_some()
                    && self.effect(Effect::Focus { view, input })
            }
            Event::CopyText { text, view } => {
                self.is_mounted(view) && self.effect(Effect::Copy { text })
            }
            Event::CopyImage { view, image } => {
                self.mounts.spec(view).is_some() && self.effect(Effect::CopyImage { image })
            }
            Event::Toast { view, plugin_name, key, level, title, body, .. } => {
                self.is_mounted(view)
                    && self.effect(Effect::Toast { plugin_name, key, level, title, body })
            }
            Event::CapabilityRefused { view, plugin, reason, .. } => {
                self.is_mounted(view) && self.effect(Effect::Refused { plugin, reason })
            }
            Event::TerminalOutput { view, process } => {
                self.mounts.spec(view).is_some()
                    && self.effect(Effect::TerminalOutput { view, process })
            }
            Event::TerminalFrame(part) => {
                for (request, tag) in self.terms.frame(&part) {
                    out.send(request, Some(tag));
                }
                self.terms.has_news()
            }
            Event::TerminalGone { handle, .. } => {
                self.terms.gone(handle);
                self.terms.has_news()
            }
            Event::TerminalBoot { boot } => self.terminal_boot(boot, out),
            // Never dropped, unlike a burst of view effects: the computer
            // waits for its answer.
            Event::AgentPane { op, thread, project, args, check } => {
                self.effects.push(Effect::AgentPane { op, thread, project, args, check });
                true
            }
            Event::ThreadMessage { op, thread, text, queue, from } => {
                self.effects.push(Effect::ThreadMessage { op, thread, text, queue, from });
                true
            }
            // The session's own, or the phone's.
            _ => false,
        };
        if changed {
            out.changed();
        }
    }

    /// Mounts are tagged by their view (an error ends it), `ListRows` from
    /// [`ROWS_TAG`] up (an error lets its keys be asked for again), hovers
    /// and stops from [`PACED_TAG`] up (an error: not the computer's).
    fn reply(&mut self, view: u64, result: ReplyResult, out: &mut ExtOut) {
        if super::term_worker::is_terminal_tag(view) {
            for (request, tag) in self.terms.reply(view, result) {
                out.send(request, Some(tag));
            }
            if self.terms.has_news() {
                out.changed();
            }
            return;
        }
        if view >= ROWS_TAG {
            if let Some((view, list, keys)) = self.rows_asked.remove(&view)
                && matches!(result, ReplyResult::Error(_))
            {
                self.mounts.rows_failed(view, &list, &keys);
            }
            return;
        }
        if view >= PACED_TAG {
            if let Some((view, paced)) = self.paced_asked.remove(&view)
                && matches!(result, ReplyResult::Error(_))
                && let Some(sent) = self.sent.get_mut(&view)
            {
                sent.refused(&paced);
            }
            return;
        }
        if let ReplyResult::Error(reason) = result
            && self.mounts.view_gone(view, reason, false)
        {
            out.changed();
        }
    }

    fn clear(&mut self) {
        self.mounts.forget(FORGOTTEN);
        self.keys.clear();
        self.behaviours.clear();
        self.sent.clear();
        self.paced_asked.clear();
        self.focused = None;
        self.effects.clear();
        self.rows_asked.clear();
        self.terms.reset();
        self.boot = None;
        self.boot_conflict = false;
    }
}

/// The longest run id a host may announce (its own are 16 hex digits).
const MAX_BOOT: usize = 64;

impl Desktop {
    /// The host said which run it's in. Said once per connection: a
    /// different one later can't be (a restart is a new connection), so
    /// its terminals are dropped and no create goes until it reconnects.
    fn terminal_boot(&mut self, boot: String, out: &mut ExtOut) -> bool {
        if self.boot_conflict || boot.is_empty() || boot.len() > MAX_BOOT {
            log!("[computers] ignoring a terminal run id of {} bytes", boot.len());
            return false;
        }
        match &self.boot {
            None => {
                self.boot = Some(boot);
                true
            }
            Some(known) if *known == boot => false,
            Some(_) => {
                log!("[computers] the host announced a second run on one connection: closing it");
                self.boot = None;
                self.boot_conflict = true;
                // Nothing of its terminals goes on (attach, input, acks)
                // until the next connection's Welcome.
                self.terms.shut();
                out.hang_up("The other computer said two different things about its terminals.");
                true
            }
        }
    }

    /// Whether an effect from `view` (none: the host doesn't say) may land:
    /// one from a view unmounted since is dropped.
    fn is_mounted(&self, view: Option<u64>) -> bool {
        view.is_none_or(|view| self.mounts.spec(view).is_some())
    }

    /// A line of file `file` of `view`, in the order the host sent it: for
    /// a file its tree shows, now; for one it doesn't, only if its next
    /// tree does (the latest line waits, one per view). Nothing for a view
    /// that's gone or waits to be offered again.
    fn file_go(&mut self, view: u64, file: u32, go: Go) -> bool {
        match self.mounts.shows_file(view, file) {
            Some(true) => self.effect(Effect::FileScroll { view, file, go }),
            Some(false) => {
                let mounts = &self.mounts;
                self.early.retain(|v, _| mounts.spec(*v).is_some());
                self.early.insert(view, (file, go));
                false
            }
            None => false,
        }
    }

    fn effect(&mut self, effect: Effect) -> bool {
        // Bounded: a burst the app hasn't taken yet doesn't pile up.
        if self.effects.len() < 64 {
            self.effects.push(effect);
        }
        true
    }

    /// What changed, its trees and scenes converted for this app's
    /// renderer, done here, off the main thread. `server`: the computer's
    /// id, which its pictures' handles name. `desktop_views`: whether this
    /// connection was granted them, none before its Welcome.
    pub fn take(
        &mut self,
        server: &str,
        desktop_views: Option<bool>,
        events: bool,
        terminals: TermAccess,
    ) -> Drained {
        let access =
            desktop_views.map(|granted| if granted { Access::Granted } else { Access::Older });
        let terms = self.terms.take_news();
        // Most drains are a thread's transcript: nothing of the views.
        if !self.mounts.is_dirty()
            && self.keys.is_empty()
            && self.effects.is_empty()
            && self.behaviours.is_empty()
        {
            return Drained { access, terminals, terms, ..Drained::default() };
        }
        let taken = self.mounts.take();
        let trees = taken.trees.into_iter().map(|tree| converted(server, tree, events)).collect();
        let rows = (taken.rows.into_iter())
            .map(|r| Rows {
                view: r.view,
                list: r.list,
                rows: (r.rows.into_iter())
                    .map(|(key, nodes)| {
                        (key, super::panel_nodes::tree(server, &nodes, events).into())
                    })
                    .collect(),
            })
            .collect();
        let scenes = (taken.scenes.into_iter())
            .map(|s| Scene {
                plugin: s.plugin,
                name: s.name,
                stored: Arc::new(Stored {
                    version: crate::plugins::vector::next_version(),
                    scene: super::panel_nodes::scene(&s.scene),
                }),
            })
            .collect();
        Drained {
            access,
            trees,
            rows,
            commands: taken.commands,
            keys: self.keys.drain().collect(),
            behaviours: self.behaviours.drain().filter(|_| events).collect(),
            gone: taken.gone,
            scenes,
            catalog: taken.catalog,
            plugin_names: None,
            effects: std::mem::take(&mut self.effects),
            released: taken.released,
            terminals,
            terms,
        }
    }

    /// Mount `spec` as `view` (the app's handle). The request goes when
    /// connected; else the next welcome mounts it.
    pub fn mount(s: &mut Session, view: u64, spec: MountSpec) {
        if let Some(request) = s.ext_mut().mounts.mount_as(view, spec) {
            s.send_tagged(request, Some(view));
            if s.ext().focused == Some(view) && s.granted(proto::Feature::DesktopViews) {
                s.send_tagged(Request::FocusView { view: Some(view) }, None);
            }
        }
    }

    /// Mount again a view its computer refused ([`reopened`]).
    pub fn remount(s: &mut Session, view: u64, spec: MountSpec) {
        if let Some(request) = s.ext_mut().mounts.remount_as(view, spec) {
            s.send_tagged(request, Some(view));
        }
    }

    pub fn unmount(s: &mut Session, view: u64) {
        for request in s.ext_mut().terms.view_gone(view) {
            s.send_tagged(request, None);
        }
        s.ext_mut().keys.remove(&view);
        s.ext_mut().behaviours.remove(&view);
        s.ext_mut().sent.remove(&view);
        if s.ext().focused == Some(view) {
            s.ext_mut().focused = None;
        }
        if let Some(request) = s.ext_mut().mounts.unmount(view) {
            s.send_tagged(request, None);
        }
    }

    pub fn resize(s: &mut Session, view: u64, width: f32, height: f32) {
        if let Some(request) = s.ext_mut().mounts.resize(view, width, height) {
            s.send_tagged(request, None);
        }
    }

    /// A call drawn from the tree of connection `generation`: refused when
    /// that's not this connection's, or there is none.
    fn current(s: &Session, view: u64, generation: u64) -> bool {
        s.ready() && s.ext().mounts.current(view, generation)
    }

    pub fn action(s: &mut Session, view: u64, generation: u64, action: String) {
        if Self::current(s, view, generation)
            && let Some(request) = s.ext().mounts.action(view, action)
        {
            s.send_tagged(request, None);
        }
    }

    pub fn input(
        s: &mut Session,
        view: u64,
        generation: u64,
        input: String,
        text: String,
        cursor: u32,
        event: InputEvent,
    ) {
        if !Self::current(s, view, generation) {
            return;
        }
        if let Some(request) = s.ext_mut().mounts.input(view, input, text, cursor, event) {
            s.send_tagged(request, None);
        }
    }

    /// Sent only if the computer doesn't have that hover state yet.
    pub fn hover(s: &mut Session, view: u64, generation: u64, action: String, hovered: bool) {
        if Self::current(s, view, generation)
            && s.granted(proto::Feature::DesktopEvents)
            && s.ext_mut().sent.entry(view).or_default().hover(&action, hovered)
        {
            let request = Request::ViewHover { view, action: action.clone(), hovered };
            Self::send_paced(s, view, request, Paced::Hover { action, hovered });
        }
    }

    /// Sent only if `stop` isn't the one last sent.
    pub fn slide(s: &mut Session, view: u64, generation: u64, slider: String, stop: u32) {
        if Self::current(s, view, generation)
            && s.granted(proto::Feature::DesktopEvents)
            && s.ext_mut().sent.entry(view).or_default().slide(&slider, stop)
        {
            let request = Request::ViewSlide { view, slider: slider.clone(), stop };
            Self::send_paced(s, view, request, Paced::Slide { slider, stop });
        }
    }

    /// Send a hover or stop tagged, so a refusal un-marks it ([`Sent::refused`]).
    fn send_paced(s: &mut Session, view: u64, request: Request, paced: Paced) {
        let desktop = s.ext_mut();
        let tag = desktop.next_paced_tag;
        desktop.next_paced_tag = if tag + 1 >= ROWS_TAG { PACED_TAG } else { tag + 1 };
        desktop.paced_asked.insert(tag, (view, paced));
        if !s.send_tagged(request, Some(tag))
            && let Some((view, paced)) = s.ext_mut().paced_asked.remove(&tag)
            && let Some(sent) = s.ext_mut().sent.get_mut(&view)
        {
            sent.refused(&paced);
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "Fields of a ViewDrop request and its connection generation"
    )]
    pub fn drop(
        s: &mut Session,
        view: u64,
        generation: u64,
        from: u64,
        target: String,
        payload: String,
        edge: proto::DropEdge,
        reference: bool,
    ) {
        if Self::current(s, view, generation)
            && s.granted(proto::Feature::DesktopEvents)
            && s.ext().mounts.spec(from).is_some()
        {
            s.send_tagged(Request::ViewDrop { view, target, from, payload, edge, reference }, None);
        }
    }

    pub fn split(s: &mut Session, view: u64, generation: u64, split: String, sizes: Vec<f32>) {
        if Self::current(s, view, generation) && s.granted(proto::Feature::DesktopEvents) {
            s.send_tagged(Request::ViewSplit { view, split, sizes }, None);
        }
    }

    pub fn input_key(
        s: &mut Session,
        view: u64,
        generation: u64,
        input: String,
        key: String,
        text: String,
        cursor: u32,
    ) {
        if Self::current(s, view, generation)
            && s.granted(proto::Feature::DesktopEvents)
            && let Some(request) = s.ext_mut().mounts.input_key(view, input, key, text, cursor)
        {
            s.send_tagged(request, None);
        }
    }

    /// Rows `start..start + count` of a list are on screen: ask for the
    /// ones not held, and let go of those far from them.
    pub fn rows_shown(s: &mut Session, view: u64, list: &str, keys: &[String], start: u32) {
        if !s.ready() {
            return;
        }
        let count = u32::try_from(keys.len()).unwrap_or(u32::MAX);
        let mounts = &mut s.ext_mut().mounts;
        let keep: HashSet<&str> = keys.iter().map(String::as_str).collect();
        // Past what's on screen and a margin, held rows go.
        mounts.release_rows(view, list, &keep, row_slack(keep.len()));
        for request in mounts.list_rows(view, list, start, count) {
            let Request::ListRows { keys, .. } = &request else { continue };
            let desktop = s.ext_mut();
            let tag = desktop.next_rows_tag;
            desktop.next_rows_tag = desktop.next_rows_tag.wrapping_add(1).max(ROWS_TAG);
            desktop.rows_asked.insert(tag, (view, list.to_owned(), keys.clone()));
            s.send_tagged(request, Some(tag));
        }
    }

    pub fn command(s: &mut Session, view: u64, generation: u64, command: String) {
        if Self::current(s, view, generation)
            && let Some(request) = s.ext().mounts.run_command(view, command)
        {
            s.send_tagged(request, None);
        }
    }

    pub fn key(s: &mut Session, view: u64, generation: u64, key: String) {
        if Self::current(s, view, generation) && s.granted(proto::Feature::DesktopViews) {
            s.send_tagged(Request::ViewKey { view, key }, None);
        }
    }

    /// Tell the paired computer which of its mounted views has keyboard focus
    /// here (`None`: none of them). Sends only when the focused view changes.
    pub fn focus(s: &mut Session, view: Option<u64>) {
        if s.ext().focused == view {
            return;
        }
        s.ext_mut().focused = view;
        if s.ready() && s.granted(proto::Feature::DesktopViews) {
            let wire = view.filter(|v| s.ext().mounts.spec(*v).is_some());
            s.send_tagged(Request::FocusView { view: wire }, None);
        }
    }

    /// Tell the paired computer this Mac's overridden keybindings for `view`'s
    /// declared keys, so its key hints show what this Mac binds.
    pub fn keybindings(
        s: &mut Session,
        view: u64,
        generation: u64,
        keys: BTreeMap<String, Vec<String>>,
    ) {
        if Self::current(s, view, generation) && s.granted(proto::Feature::DesktopViews) {
            s.send_tagged(Request::ViewKeybindings { view, keys }, None);
        }
    }
}

fn converted(server: &str, tree: TakenTree, events: bool) -> Tree {
    Tree {
        view: tree.view,
        generation: tree.generation,
        events,
        plugin: tree.plugin,
        nodes: super::panel_nodes::tree(server, &tree.nodes, events),
        inputs: tree.inputs,
        resets: tree.resets,
    }
}

/// A view's inputs' text from a new tree, and those its plugin set
/// ([`Tree::resets`]).
type Texts = (u64, HashMap<String, String>, Vec<String>);

/// A view's new tree, as this app draws it.
#[derive(Debug)]
pub struct Tree {
    pub view: u64,
    pub generation: u64,
    /// Its connection granted desktop payload events.
    pub events: bool,
    pub plugin: String,
    pub nodes: Vec<t::Node>,
    /// Its inputs' text as the store merged it.
    pub inputs: HashMap<String, String>,
    /// Those whose plugin set their text: shown even while focused.
    pub resets: Vec<String>,
}

#[derive(Debug)]
pub struct Rows {
    pub view: u64,
    pub list: String,
    pub rows: Vec<(String, Arc<[t::Node]>)>,
}

#[derive(Debug)]
pub struct Scene {
    pub plugin: String,
    pub name: String,
    pub stored: Arc<Stored>,
}

/// Whether a computer can share its panels with this one (it was granted
/// them on this connection), or is older.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Access {
    Granted,
    /// It's older: it has no panels to offer another computer.
    #[default]
    Older,
}

/// Which interactive terminal features a computer granted this connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TermAccess {
    /// [`proto::Feature::TerminalInput`].
    pub input: bool,
    /// [`proto::Feature::TerminalCreate`].
    pub create: bool,
    /// [`proto::Feature::TerminalClose`].
    pub close: bool,
    /// The host's run, which a create names.
    pub boot: Option<String>,
}

/// What a computer's views did since the app last took it.
#[derive(Debug, Default)]
pub struct Drained {
    /// Whether the computer shares its panels (on this connection), once
    /// it has welcomed one: none before, which leaves what was known (none
    /// since launch says it's offline or connecting, never older).
    pub access: Option<Access>,
    /// Whether its terminals take input, and it opens new ones.
    pub terminals: TermAccess,
    /// What happened to its attached terminals.
    pub terms: Vec<super::term_worker::TermNews>,
    pub trees: Vec<Tree>,
    pub rows: Vec<Rows>,
    pub commands: Vec<(u64, Vec<proto::ViewCommand>)>,
    pub keys: Vec<(u64, Vec<proto::KeyOffer>)>,
    pub behaviours: Vec<(u64, proto::Behaviours)>,
    pub gone: Vec<mounts::Gone>,
    pub scenes: Vec<Scene>,
    pub catalog: Option<Arc<proto::Catalog>>,
    pub plugin_names: Option<Arc<[proto::PluginName]>>,
    pub effects: Vec<Effect>,
    /// Rows the store let go, by view and list: held here no longer either.
    pub released: Vec<(u64, String, Vec<String>)>,
}

impl Drained {
    fn is_empty(&self) -> bool {
        self.trees.is_empty()
            && self.rows.is_empty()
            && self.commands.is_empty()
            && self.keys.is_empty()
            && self.behaviours.is_empty()
            && self.gone.is_empty()
            && self.scenes.is_empty()
            && self.catalog.is_none()
            && self.plugin_names.is_none()
            && self.effects.is_empty()
            && self.released.is_empty()
            && self.terms.is_empty()
    }
}

// ---- The main side ---------------------------------------------------------------------

/// How often a remote view's hovers and slider stops go, at most.
const PACE: Duration = Duration::from_millis(16);

/// Pending hovers and slider stops: the latest of each wins. What the
/// computer already has is left out on the session's side ([`Sent`]), once
/// each actually goes.
#[derive(Debug, Default)]
pub struct Pacing {
    hovers: BTreeMap<String, bool>,
    stops: BTreeMap<String, u32>,
}

#[derive(Debug, PartialEq)]
pub enum Paced {
    Hover { action: String, hovered: bool },
    Slide { slider: String, stop: u32 },
}

impl Pacing {
    pub fn hover(&mut self, action: String, hovered: bool) {
        self.hovers.insert(action, hovered);
    }

    pub fn slide(&mut self, slider: String, stop: u32) {
        self.stops.insert(slider, stop);
    }

    pub fn is_empty(&self) -> bool {
        self.hovers.is_empty() && self.stops.is_empty()
    }

    /// The latest state of each hover, then the latest stop of each slider.
    pub fn take(&mut self) -> Vec<Paced> {
        let hovers = std::mem::take(&mut self.hovers)
            .into_iter()
            .map(|(action, hovered)| Paced::Hover { action, hovered });
        let stops = std::mem::take(&mut self.stops)
            .into_iter()
            .map(|(slider, stop)| Paced::Slide { slider, stop });
        hovers.chain(stops).collect()
    }
}

/// What a view's computer was sent of its hovers and slider stops, on the
/// current connection: marked as each request goes, so one that couldn't
/// go is sent with the next.
#[derive(Debug, Default)]
pub struct Sent {
    /// Hover actions the computer was last told are hovered.
    hovered: HashSet<String>,
    /// The last stop sent per slider.
    stops: HashMap<String, u32>,
}

impl Sent {
    /// Whether the computer doesn't have this hover state yet (and now
    /// counts it as having it).
    pub fn hover(&mut self, action: &str, hovered: bool) -> bool {
        if hovered {
            !self.hovered.contains(action) && self.hovered.insert(action.to_owned())
        } else {
            self.hovered.remove(action)
        }
    }

    /// Whether `stop` isn't the slider's last sent (and now is).
    pub fn slide(&mut self, slider: &str, stop: u32) -> bool {
        if self.stops.get(slider) == Some(&stop) {
            return false;
        }
        self.stops.insert(slider.to_owned(), stop);
        true
    }

    /// The computer refused `paced` (an older one's budget, say): unless
    /// something sent since replaced it, it's not the computer's, so the
    /// same hover state or stop goes again next time.
    pub fn refused(&mut self, paced: &Paced) {
        match paced {
            Paced::Hover { action, hovered: true } => {
                self.hovered.remove(action);
            }
            Paced::Hover { action, hovered: false } => {
                if !self.hovered.contains(action) {
                    self.hovered.insert(action.clone());
                }
            }
            Paced::Slide { slider, stop } => {
                // Put back if a later stop went since (rare: a refusal).
                if let Some((key, sent)) = self.stops.remove_entry(slider)
                    && sent != *stop
                {
                    self.stops.insert(key, sent);
                }
            }
        }
    }
}

/// A mounted view as the app has it.
struct Held {
    server: String,
    owner: WeakEntity<PluginView>,
    /// What it was mounted with: B's context, for what it opens.
    context: RemoteProps,
    /// Its mount, as the computer's session takes it: given again to each
    /// new link (a link made after it, or replacing the one it went to).
    spec: MountSpec,
    plugin: String,
    generation: u64,
    /// Its tree came on a connection granted desktop payload events.
    events: bool,
    /// Goes up with each tree.
    version: u64,
    /// Its latest tree, until its view takes it ([`shown`]).
    nodes: Option<Vec<t::Node>>,
    rows: HashMap<String, HashMap<String, Arc<[t::Node]>>>,
    commands: Vec<proto::ViewCommand>,
    keys: Vec<proto::KeyOffer>,
    /// Its plugin's sliders and list drop targets (`Event::ViewBehaviours`).
    sliders: Vec<(String, u32)>,
    list_drops: Vec<(String, t::Axis)>,
    /// Hovers and slider stops waiting to go, at most once a frame.
    pacing: Pacing,
    /// Keybinding overrides last sent to the server for this view's current
    /// connection generation (empty when matching defaults).
    sent_keybindings: BTreeMap<String, Vec<String>>,
    /// It went, and why; `waiting`: until the computer offers it again.
    gone: Option<(String, bool)>,
    terminals: HashMap<String, Text>,
    files: HashMap<u32, Text>,
    /// Where each of its files is to be ([`FileNav`]), by handle.
    navs: HashMap<u32, FileNav>,
    /// The files its latest tree shows, by handle.
    shows: Vec<u32>,
    /// The read each of its files waits for (its [`Text::fetch`] token,
    /// and the task waiting for the reply), by handle: at most one per file.
    /// Dropped with the file entry, the view, or a scroll page a line gone
    /// to replaced, which cancels the wait; the computer's session forgets
    /// a request nobody waits for ([`Session::request`]).
    reads: HashMap<u32, (u64, gpui::Task<()>)>,
}

impl Held {
    /// Its computer put the cursor of its file `file` on a line
    /// ([`Event::FileViewScroll`]): show it there, asking for that part of
    /// the file first if it isn't here. Whether it did: nothing for a file
    /// its tree doesn't show (the link held one that came before that tree
    /// until it came: [`Desktop::file_go`]), or once it's gone.
    fn go(&mut self, file: u32, go: Go) -> bool {
        if self.gone.is_some() || self.shows.binary_search(&file).is_err() {
            return false;
        }
        // Not clamped to the lines heard of: the file may have grown since,
        // or still be indexed. A line past its end is settled once the part
        // asked for comes back ([`file`]).
        let nav = self.navs.entry(file).or_default();
        let mut text = self.files.get_mut(&file);
        // A navigation wins over a scroll page: the page's reply, whenever
        // it comes, is no longer this entry's ([`page_came`]).
        if nav.paging.take().is_some()
            && let Some(text) = text.as_deref_mut()
        {
            text.asking = false;
            text.fetch = 0;
            // Its wait is dropped (cancelled): nothing waits for it.
            self.reads.remove(&file);
        }
        nav.page_failed = false;
        nav.parked = None;
        nav.refreshed = None;
        nav.recovered = false;
        // A line in the part held (grown by scrolling, so maybe longer than
        // one request takes) stays in it, unless it's so near an end of it
        // (not the file's own) that it couldn't be scrolled to its place:
        // then the part around it.
        let held = text
            .filter(|t| !t.asking && !t.stale && t.error.is_none() && t.start == nav.want)
            .map(|t| (t.start..t.start.saturating_add(t.lines.len() as u64), t.total));
        nav.want = match held {
            Some((held, total)) => {
                let near = PAGE_NEAR as u64;
                let room_above = held.start == 0 || go.line >= held.start.saturating_add(near);
                let room_below = held.end >= total || go.line.saturating_add(near) < held.end;
                // A match in view stays where it is, as the local viewer
                // leaves it, wherever it is in the part.
                let in_view = go.reveal
                    && nav.drawn == Some(held.start)
                    && go.line.checked_sub(held.start).is_some_and(|row| {
                        nav.in_view.is_some_and(|(top, bottom)| {
                            (top as u64..=bottom as u64).contains(&row)
                        })
                    });
                if held.contains(&go.line) && (in_view || room_above && room_below) {
                    nav.want
                } else {
                    go.line.saturating_sub(u64::from(proto::MAX_FILE_LINES) / 2)
                }
            }
            None => window(go.line, nav.want),
        };
        nav.cursor = Some(go.line);
        nav.go = Some(go);
        true
    }

    fn clear_behaviours(&mut self) {
        self.events = false;
        self.sliders.clear();
        self.list_drops.clear();
        self.pacing = Pacing::default();
    }
}

/// Where a computer put the cursor of one of its file views
/// ([`Event::FileViewScroll`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Go {
    pub line: u64,
    /// Scroll only as far as it takes to show it (a match found), rather
    /// than bring it near the top (go to line).
    pub reveal: bool,
}

/// A remote file view's place: the part of the file it shows, its cursor,
/// and a line to show once its part of the file is here.
#[derive(Clone, Debug, Default)]
pub struct FileNav {
    /// The first line of the part to show, asked for or here. A part asked
    /// for is as many lines as one request takes ([`proto::MAX_FILE_LINES`]);
    /// scrolling grows the part held to at most [`MAX_HELD`] lines, still
    /// from here (moved as it slides).
    want: u64,
    /// The cursor line (0-based), as its computer last put it.
    pub cursor: Option<u64>,
    go: Option<Go>,
    /// The first line of the part last asked for.
    asked: Option<u64>,
    /// The line gone to was past the end and the part with the last line
    /// was asked for instead: once per line gone to ([`past_the_end`]).
    recovered: bool,
    /// The first line of the part last drawn: the scroll handle's bounds
    /// are that part's rows.
    drawn: Option<u64>,
    /// Made once the file is drawn.
    pub scroll: Option<gpui::ScrollHandle>,
    /// The scroll page in flight: one at a time, and none while a part is
    /// asked for or gone to.
    paging: Option<Page>,
    /// Rows added above the rows last drawn (less those dropped from
    /// above) by the page that came: the scroll moves by as many so what's
    /// on screen stays put.
    shift: i64,
    /// A scroll page failed or came back as something else: none is asked
    /// for again until the next line gone to.
    page_failed: bool,
    /// A scroll page's reply came: the rows in view at the next draw are
    /// noted in `parked`.
    landed: bool,
    /// The rows in view when the last page's reply came: no page is asked
    /// for again until they change (the view is scrolled), so a reply
    /// that leaves it near an end (no lines, a few, a changed count) asks
    /// for nothing more on its own.
    parked: Option<(usize, usize)>,
    /// Lines before the part came short of it, and the part was asked for
    /// afresh: once per page. Short again, paging stops.
    refreshed: Option<Page>,
    /// The rows in view as last drawn (of the part `drawn` starts).
    in_view: Option<(usize, usize)>,
}

/// The most file reads waiting for one computer's replies, across all its
/// views: a read that doesn't come back holds one until the view, its file
/// or its connection goes.
const MAX_READS: usize = 8;

/// The longest line a computer can send ([`crate::remote::views::MAX_LINE_BYTES`],
/// each byte at most a replacement character's three when it isn't UTF-8,
/// and the "…" of a line cut short). A reply with a longer one is
/// something else, so a view holds at most this times [`MAX_HELD`] bytes
/// of text.
const MAX_LINE_BYTES: usize = 3 * crate::remote::views::MAX_LINE_BYTES + '…'.len_utf8();

impl FileNav {
    /// Paging stopped: a page failed or came back as something else, until
    /// the next line gone to.
    pub fn paging_stopped(&self) -> bool {
        self.page_failed
    }
}

/// A scroll page: lines just before or just after the part held, asked
/// for as the scroll nears that end of it ([`page_to_ask`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Page {
    start: u64,
    count: u32,
    /// Lines before the part (else after it).
    before: bool,
}

/// The most lines a file view holds: as many as three requests take. The
/// part slides as it's scrolled, dropping the far end, so memory stays
/// bounded however long the file.
const MAX_HELD: usize = 3 * proto::MAX_FILE_LINES as usize;

/// How near (in rows) either end of the part held the rows in view come
/// before the lines past it are asked for: well over a page, so a steady
/// scroll rarely reaches the end before they're here.
const PAGE_NEAR: usize = 150;

/// The page to ask for, if any, for a part of `len` lines from `start` of
/// a file with `total` lines, rows `shown` (first, last) of it in view: the
/// next lines near its bottom, the previous ones near its top; nothing
/// near the file's own start or end.
fn page_to_ask(start: u64, len: usize, total: u64, shown: (usize, usize)) -> Option<Page> {
    let (top, bottom) = shown;
    let end = start.saturating_add(len as u64);
    if len > 0 && bottom.saturating_add(PAGE_NEAR) >= len && end < total {
        return Some(Page { start: end, count: proto::MAX_FILE_LINES, before: false });
    }
    if top < PAGE_NEAR && start > 0 {
        let from = start.saturating_sub(u64::from(proto::MAX_FILE_LINES));
        let count = u32::try_from(start - from).ok()?;
        return Some(Page { start: from, count, before: true });
    }
    None
}

/// Join `lines` (with their `colours`), lines just before or after the part
/// in `text`, to it, dropping from the far end past [`MAX_HELD`] lines.
/// The rows added above the rows there before, less those dropped from
/// above: how far to move the scroll.
fn join_page(
    text: &mut Text,
    page: Page,
    lines: Vec<String>,
    colours: Option<&[crate::highlight::Spans]>,
    total: u64,
) -> i64 {
    use crate::highlight::Spans;
    let added = lines.len();
    // Each line's colours (none for a part without them).
    fn spans(c: Option<&[Spans]>, n: usize) -> impl Iterator<Item = Spans> + '_ {
        (0..n).map(move |ix| c.and_then(|c| c.get(ix).cloned()).unwrap_or_default())
    }
    let coloured = text.colours.is_some() || colours.is_some();
    let new = lines.into_iter().map(SharedString::from);
    let (old, old_spans) =
        (text.lines.iter().cloned(), spans(text.colours.as_deref(), text.lines.len()));
    let (mut joined, mut joined_spans): (Vec<_>, Vec<Spans>) = if page.before {
        let spans = coloured.then(|| spans(colours, added).chain(old_spans).collect());
        (new.chain(old).collect(), spans.unwrap_or_default())
    } else {
        let spans = coloured.then(|| old_spans.chain(spans(colours, added)).collect());
        (old.chain(new).collect(), spans.unwrap_or_default())
    };
    let rows = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
    let (mut start, mut shift) =
        if page.before { (page.start, rows(added)) } else { (text.start, 0) };
    let over = joined.len().saturating_sub(MAX_HELD);
    if page.before {
        joined.truncate(MAX_HELD);
        joined_spans.truncate(MAX_HELD);
    } else if over > 0 {
        joined.drain(..over);
        joined_spans.drain(..over.min(joined_spans.len()));
        start = start.saturating_add(over as u64);
        shift -= rows(over);
    }
    text.lines = joined.into();
    text.colours = coloured.then(|| joined_spans.into());
    text.start = start;
    text.total = total;
    shift
}

/// Lines kept above a line gone to, as this Mac's viewer keeps.
const CONTEXT_ABOVE: usize = 3;

/// The first line of the part of a file to have for `line`: `want`'s part
/// if `line` is in it, else one with `line` in the middle.
fn window(line: u64, want: u64) -> u64 {
    let size = u64::from(proto::MAX_FILE_LINES);
    if (want..want.saturating_add(size)).contains(&line) {
        want
    } else {
        line.saturating_sub(size / 2)
    }
}

/// The files a view's tree shows, by handle.
fn file_views(nodes: &[t::Node]) -> Vec<u32> {
    let mut files: Vec<u32> = nodes
        .iter()
        .filter_map(|n| match &n.kind {
            t::NodeKind::FileView(spec) => Some(spec.file),
            _ => None,
        })
        .collect();
    files.sort_unstable();
    files.dedup();
    files
}

/// A terminal's screen or a file's lines, as last fetched.
#[derive(Clone, Debug, Default)]
pub struct Text {
    pub lines: Arc<[SharedString]>,
    /// For a file: each line's colours, in the language its computer
    /// highlights it as; none for plain text (or an older computer).
    pub colours: Option<Arc<[crate::highlight::Spans]>>,
    /// For a file: the lines it has (so far).
    pub total: u64,
    /// For a file: the line `lines` start at (0-based).
    pub start: u64,
    /// For a file: the request it waits for, or was filled by
    /// ([`Panels::next_fetch`]): a reply for another (one asked before it
    /// was dropped and made again) isn't its.
    fetch: u64,
    /// Why it couldn't be had, as the computer said.
    pub error: Option<SharedString>,
    /// Asked for and not here yet, or out of date and to ask again.
    asking: bool,
    stale: bool,
}

/// Every computer's mounted views, by the app's handle (unique app-wide).
#[derive(Default)]
pub struct Panels {
    held: HashMap<u64, Held>,
    /// The last file request's token ([`Text::fetch`]).
    next_fetch: u64,
    next: u64,
    /// Scenes by (server, plugin, name): a remote view's scene is never this
    /// app's, nor another computer's.
    scenes: HashMap<(String, String, String), Arc<Stored>>,
    /// Each computer's catalog, and whether it shares its panels.
    catalogs: HashMap<String, Arc<proto::Catalog>>,
    plugin_names: HashMap<String, Arc<[proto::PluginName]>>,
    access: HashMap<String, Access>,
    term_access: HashMap<String, TermAccess>,
    pacing_armed: bool,
    /// The remote `(server, mount)` that currently has keyboard focus here.
    focused: Option<(String, u64)>,
    /// Views that would have asked for a file read while their computer
    /// had [`MAX_READS`] out: redrawn (to ask) as soon as it has room again,
    /// whether a read came back or was cancelled ([`wake_denied`]).
    denied: HashSet<u64>,
}

impl gpui::Global for Panels {}

fn panels(cx: &mut App) -> &mut Panels {
    cx.default_global::<Panels>()
}

/// Run `then` on computer `server`'s session; nothing if it has no link.
pub(super) fn on_session(server: &str, then: impl FnOnce(&mut Session) + Send + 'static, cx: &App) {
    if let Some(global) = cx.try_global::<Global_>() {
        global.model.run_on(server, Box::new(then));
    }
}

/// What a remote view is now, for drawing.
pub struct Shown {
    pub generation: u64,
    pub events: bool,
    pub version: u64,
    pub plugin: String,
    /// Its tree, when there's one newer than the version drawn: handed over,
    /// not copied.
    pub nodes: Option<Vec<t::Node>>,
    /// It went (or waits), and why.
    pub gone: Option<String>,
}

/// Mount the remote reference `remote` for `owner` at its size; returns
/// the handle. `parent`: the mount and slot id of the view of the same
/// computer whose slot shows it (it mounts with that view, and takes its
/// context there).
pub fn mount(
    remote: &RemoteRef,
    parent: Option<(u64, String)>,
    size: (f32, f32),
    owner: WeakEntity<PluginView>,
    cx: &mut App,
) -> u64 {
    let context = remote.context.clone();
    let panels = panels(cx);
    panels.next += 1;
    let view = panels.next;
    panels.held.insert(
        view,
        Held {
            server: remote.server.clone(),
            owner,
            context: context.clone(),
            spec: MountSpec::default(),
            plugin: remote.panel().map(|(p, _)| p.to_owned()).unwrap_or_default(),
            generation: 0,
            events: false,
            version: 0,
            nodes: None,
            rows: HashMap::new(),
            commands: Vec::new(),
            keys: Vec::new(),
            sliders: Vec::new(),
            list_drops: Vec::new(),
            pacing: Pacing::default(),
            sent_keybindings: BTreeMap::new(),
            gone: None,
            terminals: HashMap::new(),
            files: HashMap::new(),
            navs: HashMap::new(),
            shows: Vec::new(),
            reads: HashMap::new(),
        },
    );
    let spec = MountSpec {
        show: remote.reference.clone(),
        props: context.props,
        width: size.0,
        height: size.1,
        project: context.project,
        thread: context.thread,
        slot: parent.map(|(parent, id)| proto::SlotOf { parent, id }),
    };
    if let Some(held) = panels.held.get_mut(&view) {
        held.spec = spec.clone();
    }
    on_session(&remote.server, move |s| Desktop::mount(s, view, spec), cx);
    view
}

/// `reference` is being opened again: a view of it whose mount its computer
/// refused (not one waiting to be offered, which mounts by itself) asks
/// again, in its pane as it is. What was wrong may be right now (a project
/// opened there, a plugin that loaded).
pub fn reopened(reference: &str, cx: &mut App) {
    let Some(remote) = parse(reference) else { return };
    if !cx.has_global::<Panels>() {
        return;
    }
    let panels = cx.global_mut::<Panels>();
    let refused: Vec<(u64, MountSpec, WeakEntity<PluginView>)> = (panels.held.iter_mut())
        .filter(|(_, h)| {
            h.server == remote.server
                && h.spec.show == remote.reference
                && h.spec.slot.is_none()
                && matches!(h.gone, Some((_, false)))
        })
        .map(|(id, h)| {
            h.gone = None;
            // Its view reads the change (it goes by the version).
            h.version += 1;
            (*id, h.spec.clone(), h.owner.clone())
        })
        .collect();
    for (view, spec, owner) in refused {
        on_session(&remote.server, move |s| Desktop::remount(s, view, spec), cx);
        if let Some(owner) = owner.upgrade() {
            owner.update(cx, |_, cx| cx.notify());
        }
    }
}

/// Computer `server` has a new link (loaded at launch, paired again): its
/// session has none of the views, so each goes to it again, in the order
/// they were mounted (a slot's parent before it).
pub fn relinked(server: &str, cx: &mut App) {
    // A fresh session can reuse generation numbers. Its first trees have
    // to establish their grant and behaviours again.
    if cx.has_global::<Panels>() {
        for held in cx.global_mut::<Panels>().held.values_mut().filter(|h| h.server == server) {
            held.clear_behaviours();
        }
    }
    let mut views: Vec<(u64, MountSpec)> = (cx.try_global::<Panels>().into_iter())
        .flat_map(|p| p.held.iter())
        .filter(|(_, h)| h.server == server)
        .map(|(id, h)| (*id, h.spec.clone()))
        .collect();
    views.sort_by_key(|(id, _)| *id);
    let focused = cx
        .try_global::<Panels>()
        .and_then(|p| p.focused.as_ref())
        .filter(|(s, _)| s == server)
        .map(|(_, view)| *view);
    on_session(
        server,
        move |s| {
            // A pairing that became the paired link had its catalog taken
            // while its drains were dropped: have it again.
            s.ext_mut().mounts.report_catalog();
            s.wake();
            for (view, spec) in views {
                Desktop::mount(s, view, spec);
            }
            if let Some(view) = focused {
                Desktop::focus(s, Some(view));
            }
        },
        cx,
    );
}

pub fn unmount(view: u64, cx: &mut App) {
    let Some(held) = cx.try_global::<Panels>().and_then(|p| p.held.get(&view)) else { return };
    let server = held.server.clone();
    crate::ui::terminal::remote::unmounted(view, cx);
    let p = panels(cx);
    p.held.remove(&view);
    if p.focused.as_ref().is_some_and(|(_, m)| *m == view) {
        p.focused = None;
    }
    on_session(&server, move |s| Desktop::unmount(s, view), cx);
    // Its reads went with it.
    wake_denied(cx);
}

/// Keyboard focus in this window moved to `view_id` (`screen::focus`): tell
/// any affected paired computer which of its mounted views is focused now
/// (one message per focus change; nothing when focus moves between local
/// views or stays on the same remote view).
pub fn focus_changed(view_id: Option<u64>, cx: &mut App) {
    if !cx.has_global::<Panels>() {
        return;
    }
    let target = view_id.and_then(|id| {
        cx.try_global::<crate::plugins::screen::Screen>()
            .and_then(|s| s.views.iter().find(|v| v.id == id))
            .and_then(|v| parse_scope(&v.plugin))
            .map(|(s, m)| (s.to_owned(), m))
            .or_else(|| {
                cx.global::<Panels>()
                    .held
                    .iter()
                    .find(|(_, h)| h.owner.upgrade().is_some_and(|o| o.read(cx).id() == id))
                    .map(|(m, h)| (h.server.clone(), *m))
            })
    });
    let prev = cx.global::<Panels>().focused.clone();
    if prev == target {
        return;
    }
    cx.global_mut::<Panels>().focused.clone_from(&target);
    if let Some((old_server, _)) = prev
        && target.as_ref().map(|(s, _)| s.as_str()) != Some(old_server.as_str())
    {
        on_session(&old_server, |s| Desktop::focus(s, None), cx);
    }
    if let Some((new_server, new_mount)) = target {
        on_session(&new_server, move |s| Desktop::focus(s, Some(new_mount)), cx);
    }
}

/// This Mac's keybindings changed (`keys::set`): push any changed overrides
/// to mounted remote views so their key hints stay in sync.
pub fn keybindings_changed(cx: &mut App) {
    let Some(views): Option<Vec<u64>> =
        cx.try_global::<Panels>().map(|p| p.held.keys().copied().collect())
    else {
        return;
    };
    for view in views {
        sync_keybindings(view, cx);
    }
}

/// Send this Mac's overridden bindings for `view`'s offered keys if they
/// differ from what was last sent for its current connection generation.
fn sync_keybindings(view: u64, cx: &mut App) {
    let Some(config) = cx.try_global::<crate::plugins::config::UiConfig>() else {
        return;
    };
    let Some(held) = cx.try_global::<Panels>().and_then(|p| p.held.get(&view)) else {
        return;
    };
    if held.keys.is_empty() || held.plugin.is_empty() || !usable(&held.server, cx) {
        return;
    }
    let mut overrides = BTreeMap::new();
    for offer in &held.keys {
        let norm_defaults: Vec<String> =
            offer.defaults.iter().filter_map(|k| crate::plugins::keys::normalize(k)).collect();
        let effective = crate::plugins::keys::effective(
            &format!("{}/{}", held.plugin, offer.name),
            &offer.defaults,
            config,
        );
        if effective != norm_defaults {
            overrides.insert(offer.name.clone(), effective);
        }
    }
    if overrides == held.sent_keybindings {
        return;
    }
    let (server, generation) = (held.server.clone(), held.generation);
    if let Some(held) = cx.global_mut::<Panels>().held.get_mut(&view) {
        held.sent_keybindings.clone_from(&overrides);
    }
    on_session(&server, move |s| Desktop::keybindings(s, view, generation, overrides), cx);
}

fn server_of(view: u64, cx: &App) -> Option<String> {
    cx.try_global::<Panels>()?.held.get(&view).map(|h| h.server.clone())
}

pub fn resize(view: u64, size: (f32, f32), cx: &App) {
    if let Some(server) = server_of(view, cx) {
        on_session(&server, move |s| Desktop::resize(s, view, size.0, size.1), cx);
    }
}

/// An action of the tree of `generation`, if the view may act now.
pub fn action(view: u64, generation: u64, action: String, cx: &App) {
    if let Some(server) = server_of(view, cx).filter(|s| usable(s, cx)) {
        on_session(&server, move |s| Desktop::action(s, view, generation, action), cx);
    }
}

pub fn command(view: u64, generation: u64, command: String, cx: &App) {
    if let Some(server) = server_of(view, cx).filter(|s| usable(s, cx)) {
        on_session(&server, move |s| Desktop::command(s, view, generation, command), cx);
    }
}

pub fn key(view: u64, generation: u64, key: String, cx: &App) {
    if let Some(server) = server_of(view, cx).filter(|s| usable(s, cx)) {
        on_session(&server, move |s| Desktop::key(s, view, generation, key), cx);
    }
}

pub fn split(view: u64, generation: u64, split: String, sizes: Vec<f32>, cx: &App) -> bool {
    let Some(held) = cx.try_global::<Panels>().and_then(|p| p.held.get(&view)) else {
        return false;
    };
    if !held.events || held.generation != generation || !usable(&held.server, cx) {
        return false;
    }
    on_session(&held.server, move |s| Desktop::split(s, view, generation, split, sizes), cx);
    true
}

/// The pointer entered or left a remote view's node with a hover handler.
pub fn hover(view: u64, generation: u64, action: String, hovered: bool, cx: &mut App) {
    if let Some(pacing) = pacing_for(view, generation, cx) {
        pacing.hover(action, hovered);
        arm_pacing(cx);
    }
}

/// A remote view's slider moved to `stop`.
pub fn slide(view: u64, generation: u64, slider: String, stop: u32, cx: &mut App) {
    if let Some(pacing) = pacing_for(view, generation, cx) {
        pacing.slide(slider, stop);
        arm_pacing(cx);
    }
}

fn pacing_for(view: u64, generation: u64, cx: &mut App) -> Option<&mut Pacing> {
    let held = cx.try_global::<Panels>()?.held.get(&view)?;
    if !held.events
        || held.generation != generation
        || held.gone.is_some()
        || !usable(&held.server, cx)
    {
        return None;
    }
    Some(&mut cx.global_mut::<Panels>().held.get_mut(&view)?.pacing)
}

fn arm_pacing(cx: &mut App) {
    if std::mem::replace(&mut panels(cx).pacing_armed, true) {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(PACE).await;
        cx.update(flush_pacing);
    })
    .detach();
}

/// Hand each view's pending hovers and stops to its session, which leaves
/// out what the computer has. A view whose computer isn't connected keeps
/// them: its next connection resets them ([`Held::clear_behaviours`]).
fn flush_pacing(cx: &mut App) {
    panels(cx).pacing_armed = false;
    let pending: Vec<(u64, String)> = (cx.global::<Panels>().held.iter())
        .filter(|(_, held)| !held.pacing.is_empty())
        .map(|(&view, held)| (view, held.server.clone()))
        .collect();
    for (view, server) in pending {
        if !usable(&server, cx) {
            continue;
        }
        let Some(held) = panels(cx).held.get_mut(&view) else { continue };
        let (generation, events) = (held.generation, held.pacing.take());
        on_session(
            &server,
            move |s| {
                for event in events {
                    match event {
                        Paced::Hover { action, hovered } => {
                            Desktop::hover(s, view, generation, action, hovered);
                        }
                        Paced::Slide { slider, stop } => {
                            Desktop::slide(s, view, generation, slider, stop);
                        }
                    }
                }
            },
            cx,
        );
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "Fields of a ViewDrop request and its connection generation"
)]
pub fn drop(
    view: u64,
    generation: u64,
    from: u64,
    target: String,
    payload: String,
    edge: t::DropEdge,
    reference: bool,
    cx: &App,
) {
    let Some(panels) = cx.try_global::<Panels>() else { return };
    let (Some(held), Some(source)) = (panels.held.get(&view), panels.held.get(&from)) else {
        return;
    };
    if !held.events
        || !source.events
        || held.server != source.server
        || held.generation != generation
        || source.generation != generation
        || !usable(&held.server, cx)
    {
        return;
    }
    let edge = match edge {
        t::DropEdge::Center => proto::DropEdge::Center,
        t::DropEdge::Left => proto::DropEdge::Left,
        t::DropEdge::Right => proto::DropEdge::Right,
        t::DropEdge::Top => proto::DropEdge::Top,
        t::DropEdge::Bottom => proto::DropEdge::Bottom,
    };
    on_session(
        &held.server,
        move |s| Desktop::drop(s, view, generation, from, target, payload, edge, reference),
        cx,
    );
}

/// `view`'s slider for click `action`, from its plugin's behaviours.
pub fn slider(view: u64, action: &str, cx: &App) -> Option<crate::plugins::registry::Slider> {
    let held = cx.try_global::<Panels>()?.held.get(&view)?;
    crate::plugins::registry::slider_in(&held.sliders, action)
}

/// The axis of the list `view`'s drop target `action` is an item of.
pub fn list_axis(view: u64, action: &str, cx: &App) -> Option<t::Axis> {
    let held = cx.try_global::<Panels>()?.held.get(&view)?;
    held.list_drops
        .iter()
        .find(|(prefix, _)| crate::plugins::registry::action_has_prefix(action, prefix))
        .map(|(_, axis)| *axis)
}

/// What a drag from a remote view knows of where it came from.
pub struct DragSource {
    pub server: String,
    pub mount: u64,
    context: RemoteProps,
}

pub fn drag_source(view: u64, cx: &App) -> Option<DragSource> {
    let held = cx.try_global::<Panels>()?.held.get(&view)?;
    Some(DragSource { server: held.server.clone(), mount: view, context: held.context.clone() })
}

impl DragSource {
    #[cfg(test)]
    pub(crate) fn test_source(server: &str, mount: u64) -> Self {
        Self { server: server.to_owned(), mount, context: RemoteProps::default() }
    }

    /// `reference` (one of its computer's) as this Mac names it, if it can
    /// open it as that computer's.
    pub fn qualify(&self, reference: &str) -> Option<String> {
        qualify_reference(&self.server, &self.context, reference)
    }
}

/// A reference from one computer as this Mac can open it.
pub fn qualify_reference(server: &str, context: &RemoteProps, reference: &str) -> Option<String> {
    if let Some(thread) = reference.strip_prefix("thread:") {
        return Some(format!("thread:{}", ids::qualify(server, thread)));
    }
    let (kind, _) = reference.split_once(':')?;
    if (kind.eq_ignore_ascii_case("http") || kind.eq_ignore_ascii_case("https"))
        && reference.get(kind.len() + 1..)?.starts_with("//")
    {
        return Some(reference.to_owned());
    }
    if kind == "mention" {
        return None;
    }
    let remote = RemoteRef::new(server, reference, context.clone());
    let qualified = remote.qualified();
    (parse(&qualified) == Some(remote)).then_some(qualified)
}

/// A remote view's input (by [`scope_key`]) did `event`.
pub fn input(key: &str, event: t::UiEvent, cx: &mut App) {
    let Some((server, view)) = parse_scope(key) else { return };
    let Some(held) = cx.try_global::<Panels>().and_then(|p| p.held.get(&view)) else { return };
    if held.server != server || !usable(server, cx) {
        return;
    }
    let generation = held.generation;
    let (input, text, cursor, event) = match event {
        t::UiEvent::InputChanged(s) => (s.id, s.text, s.cursor, InputEvent::Changed),
        t::UiEvent::InputSubmit(s) => (s.id, s.text, s.cursor, InputEvent::Submit),
        t::UiEvent::InputFocus((id, true)) => (id, String::new(), 0, InputEvent::Focus),
        t::UiEvent::InputFocus((id, false)) => (id, String::new(), 0, InputEvent::Blur),
        t::UiEvent::InputKey((input, key)) if held.events && !input.id.is_empty() => {
            on_session(
                server,
                move |s| {
                    Desktop::input_key(
                        s,
                        view,
                        generation,
                        input.id,
                        key,
                        input.text,
                        input.cursor,
                    );
                },
                cx,
            );
            return;
        }
        // Pastes and attachments don't cross.
        _ => return,
    };
    let server = server.to_owned();
    on_session(
        &server,
        move |s| Desktop::input(s, view, generation, input, text, cursor, event),
        cx,
    );
}

/// Rows `keys` of list `list` (from `start`) are on screen. The rows held
/// here are let go as the store lets them go ([`Drained::released`]).
pub fn rows_shown(view: u64, list: String, keys: Vec<String>, start: u32, cx: &mut App) {
    let Some(server) = server_of(view, cx).filter(|s| usable(s, cx)) else { return };
    on_session(&server, move |s| Desktop::rows_shown(s, view, &list, &keys, start), cx);
}

/// What `view` shows now, its tree handed over if it's newer than
/// `drawn` (the version its view drew).
pub fn shown(view: u64, drawn: u64, cx: &mut App) -> Option<Shown> {
    if !cx.has_global::<Panels>() {
        return None;
    }
    let held = cx.global_mut::<Panels>().held.get_mut(&view)?;
    let nodes = if held.version == drawn { None } else { held.nodes.take() };
    Some(Shown {
        generation: held.generation,
        events: held.events,
        version: held.version,
        plugin: held.plugin.clone(),
        nodes,
        gone: held.gone.as_ref().map(|(why, _)| why.clone()),
    })
}

/// Row `key` of `view`'s list `list`, if it's here.
pub fn row(view: u64, list: &str, key: &str, cx: &App) -> Option<Arc<[t::Node]>> {
    cx.try_global::<Panels>()?.held.get(&view)?.rows.get(list)?.get(key).cloned()
}

/// A key pressed while the remote view with scope key `scope`
/// ([`scope_key`]) has the keyboard itself: one of its keys or commands (by
/// [`bound`]) goes to its computer, and the key is taken. Offline or gone,
/// it takes nothing.
pub fn intercept_key(scope: &str, pressed: &str, cx: &App) -> bool {
    let Some((server, view)) = parse_scope(scope) else { return false };
    let Some(held) = cx.try_global::<Panels>().and_then(|p| p.held.get(&view)) else {
        return false;
    };
    if held.server != server || held.gone.is_some() || !usable(server, cx) {
        return false;
    }
    let generation = held.generation;
    match bound(view, &held.plugin, pressed, cx) {
        Some(Bound::Key(name)) => key(view, generation, name, cx),
        Some(Bound::Command(name)) => command(view, generation, name, cx),
        None => return false,
    }
    true
}

/// What a key pressed in a remote view stands for ([`bound`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bound {
    /// One of the view's keys ([`proto::Event::ViewKeys`]), by its name.
    Key(String),
    /// One of its commands ([`proto::Event::ViewCommands`]).
    Command(String),
}

/// What `pressed` (a keystroke, as GPUI writes it) does in view `view` of
/// `plugin` on its computer, by this Mac's keymap: the key or command whose
/// `<plugin>/<name>` the keybindings bind to it, else whose computer's
/// default keys have it.
pub fn bound(view: u64, plugin: &str, pressed: &str, cx: &App) -> Option<Bound> {
    let held = cx.try_global::<Panels>()?.held.get(&view)?;
    let config = cx.try_global::<crate::plugins::config::UiConfig>();
    let chords = |name: &str, defaults: &[String]| match config {
        Some(config) => {
            crate::plugins::keys::effective(&format!("{plugin}/{name}"), defaults, config)
        }
        None => defaults.to_vec(),
    };
    let key = (held.keys.iter())
        .find(|k| chords(&k.name, &k.defaults).iter().any(|c| c == pressed))
        .map(|k| Bound::Key(k.name.clone()));
    key.or_else(|| {
        (held.commands.iter())
            .find(|c| chords(&c.name, &c.keys).iter().any(|k| k == pressed))
            .map(|c| Bound::Command(c.name.clone()))
    })
}

/// Scene `name` of `plugin` on `server`.
pub fn scene(server: &str, plugin: &str, name: &str, cx: &App) -> Option<Arc<Stored>> {
    let key = (server.to_owned(), plugin.to_owned(), name.to_owned());
    cx.try_global::<Panels>()?.scenes.get(&key).cloned()
}

/// Whether views of `server` may act: it's connected.
/// Whether `server`'s terminals take input, and it opens new ones, on its
/// connection now.
pub fn terminal_access(server: &str, cx: &App) -> TermAccess {
    cx.try_global::<Panels>().and_then(|p| p.term_access.get(server).cloned()).unwrap_or_default()
}

/// Tests: what `server` granted, as if its connection said so.
#[cfg(test)]
pub fn set_terminal_access(server: &str, access: TermAccess, cx: &mut App) {
    panels(cx).term_access.insert(server.to_owned(), access);
}

pub fn usable(server: &str, cx: &App) -> bool {
    super::mirror(cx)
        .and_then(|m| m.server(server))
        .is_some_and(|s| s.info.state == ServerState::Connected)
}

/// What a remote view of `server` with nothing to draw says, centred:
/// a heading naming the computer and a line on what to do. None while it
/// may show its panels (it's waiting for its first tree).
pub fn unavailable_state(server: &str, cx: &App) -> Option<(String, String)> {
    let state = super::mirror(cx).and_then(|m| m.server(server)).map(|s| s.info.state);
    let name = super::actions::server_name(server, cx);
    // Starting a sentence: "Another computer isn't paired…".
    let lead = sentence_start(&name);
    let access = cx.try_global::<Panels>().and_then(|p| p.access.get(server).copied());
    Some(match state {
        None | Some(ServerState::Unpaired) => (
            format!("{lead} isn't paired with this device"),
            "Pair it again in Settings → Remote to see its panels.".to_owned(),
        ),
        Some(ServerState::Offline) if unrecognised(server, cx) => (
            format!("{lead} doesn't recognise this device"),
            "It was unpaired there: pair it again in Settings → Remote.".to_owned(),
        ),
        Some(ServerState::Offline) => {
            (format!("{lead} is offline"), "Its panels show here again once it's back.".to_owned())
        }
        Some(ServerState::Connecting) => {
            (format!("Connecting to {name}…"), "Its panels show here once it's connected.".into())
        }
        Some(ServerState::Connected) => match access.unwrap_or_default() {
            Access::Granted => return None,
            Access::Older => (
                format!("{lead} can't share its panels"),
                "It runs an older Halicarnassus: update it to see its panels here.".to_owned(),
            ),
        },
    })
}

/// Whether `server` said it doesn't know this Mac (it was unpaired there),
/// rather than being out of reach.
fn unrecognised(server: &str, cx: &App) -> bool {
    super::list(cx)
        .iter()
        .any(|c| c.id == server && matches!(c.state, super::State::Offline { unknown: true, .. }))
}

/// Computer `name` ([`server_name`]) at the start of a sentence: the
/// fallback for one not known, "another computer", capitalised. A computer's
/// own name stays as its user wrote it.
fn sentence_start(name: &str) -> String {
    if name == super::actions::UNKNOWN_COMPUTER {
        "Another computer".to_owned()
    } else {
        name.to_owned()
    }
}

/// The name of computer `server`, as this device calls it.
pub fn server_name(server: &str, cx: &App) -> String {
    super::actions::server_name(server, cx)
}

/// Why `server`'s panels can't show here now, if they can't: what a remote
/// view, the drawer and the picker say instead.
pub fn unavailable(server: &str, cx: &App) -> Option<String> {
    let state = super::mirror(cx).and_then(|m| m.server(server)).map(|s| s.info.state);
    let name = super::actions::server_name(server, cx);
    // Starting a sentence: "Another computer isn't paired…".
    let lead = sentence_start(&name);
    match state {
        None | Some(ServerState::Unpaired) => {
            Some(format!("{lead} isn't paired with this device."))
        }
        Some(ServerState::Offline) if unrecognised(server, cx) => {
            Some(format!("{lead} doesn't recognise this device: pair it again."))
        }
        Some(ServerState::Offline) => Some(format!("{lead} is offline.")),
        Some(ServerState::Connecting) => Some(format!("Connecting to {name}…")),
        Some(ServerState::Connected) => {
            let access = cx.try_global::<Panels>().and_then(|p| p.access.get(server).copied());
            match access.unwrap_or_default() {
                Access::Granted => None,
                Access::Older => Some(older(server, cx)),
            }
        }
    }
}

/// Why `server` doesn't share its panels with this Mac at all, if it
/// doesn't: it isn't paired, or (last it said) it's older. Offline or
/// connecting isn't: its views wait, greyed.
fn refused(server: &str, cx: &App) -> Option<String> {
    let state = super::mirror(cx).and_then(|m| m.server(server)).map(|s| s.info.state);
    // Not paired, or no longer recognised there: that, whatever it last
    // said it shares.
    if matches!(state, None | Some(ServerState::Unpaired))
        || (state == Some(ServerState::Offline) && unrecognised(server, cx))
    {
        return unavailable(server, cx);
    }
    let access = cx.try_global::<Panels>().and_then(|p| p.access.get(server).copied());
    match access {
        // Never heard from yet: offline or connecting says so.
        None => unavailable(server, cx),
        Some(Access::Granted) => None,
        Some(Access::Older) => Some(older(server, cx)),
    }
}

/// What a computer too old to share its panels says.
fn older(server: &str, cx: &App) -> String {
    let name = super::actions::server_name(server, cx);
    format!("{name} runs an older Halicarnassus, which can't show its panels on another computer.")
}

/// `host.computer-panels`: what computer `place`'s window offers there (see
/// the WIT), as references to mount. While it's offline, the catalog it
/// last sent: its views stay, greyed, rather than this Mac's taking their
/// place.
pub fn computer_panels(place: &str, point: &str, cx: &App) -> Result<Vec<t::ExtensionRef>, String> {
    let Place { server, catalog, thread, project, app_only, projectless } =
        place_catalog(place, cx)?;
    // A thread with no project there: only its own sections (the Run
    // section), never a folder's panels. That computer refuses the rest.
    if projectless && point.is_empty() {
        return Err(crate::remote::views::NO_PROJECT_PANELS.to_owned());
    }
    // A thread's extensions (its drawer's sections and their summaries) are
    // mounted with `{"thread": "<id>"}` as the point's own are, in that
    // computer's id; its panes take none.
    let props = match (&thread, point.is_empty()) {
        (Some(thread), false) => serde_json::json!({ "thread": thread }).to_string(),
        _ => String::new(),
    };
    let context = RemoteProps { project: project.clone(), thread, props };
    let offers: Vec<&proto::PanelOffer> = if !point.is_empty() {
        catalog.extensions_at(point)
    } else if app_only {
        catalog.app_panels().filter(|o| o.extension_point.is_none()).collect()
    } else {
        catalog.picker_panels().collect()
    };
    let reference = |plugin: &str, panel: &str| {
        RemoteRef::new(server, &format!("{PANEL}{plugin}/{panel}"), context.clone()).qualified()
    };
    Ok(offers
        .into_iter()
        .filter(|o| !projectless || o.scope == proto::PanelScope::Thread)
        .filter(|o| o.shows_for(context.thread.as_deref()))
        .filter(|o| {
            catalog.offers_desktop(&format!("{PANEL}{}/{}", o.plugin, o.panel), project.as_deref())
        })
        .map(|o| t::ExtensionRef {
            plugin: o.plugin.clone(),
            plugin_name: o.title.clone(),
            panel: reference(&o.plugin, &o.panel),
            title: o.title.clone(),
            icon: o.icon.clone().unwrap_or_else(|| "layout".to_owned()),
            summary: o.summary.as_deref().map(|s| reference(&o.plugin, s)).unwrap_or_default(),
            order: o.order.unwrap_or_default(),
        })
        .collect())
}

/// `host.computer-entries`: what `place`'s computer published for its pane
/// picker, for a pane about `place`, each opening as a remote reference
/// with `place`'s context (as [`computer_panels`]' panes have it).
pub fn computer_entries(place: &str, cx: &App) -> Result<Vec<t::CatalogItem>, String> {
    let Place { server, catalog, thread, project, app_only, projectless } =
        place_catalog(place, cx)?;
    if projectless {
        return Err(crate::remote::views::NO_PROJECT_PANELS.to_owned());
    }
    if app_only {
        return Err("A computer's own place has no pane picker entries.".to_owned());
    }
    let context = RemoteProps { project: project.clone(), thread, props: String::new() };
    // "New terminal on B", when B opens them for this computer.
    let new_terminal = terminal_access(server, cx).create.then(|| t::CatalogItem {
        plugin: "hal.terminal".into(),
        entry: t::CatalogEntry {
            reference: RemoteRef::new(server, "terminal:new", context.clone()).qualified(),
            title: format!("New terminal on {}", server_name(server, cx)),
            icon: Some("terminal".into()),
            detail: None,
            busy: false,
            status: None,
            keywords: vec!["shell".into(), "console".into(), "remote".into()],
            resolves_in_place: true,
        },
    });
    Ok(new_terminal
        .into_iter()
        .chain(catalog.entries_for(project.as_deref()).map(|e| t::CatalogItem {
            plugin: e.plugin.clone(),
            entry: t::CatalogEntry {
                reference: RemoteRef::new(server, &e.reference, context.clone()).qualified(),
                title: e.title.clone(),
                icon: e.icon.clone(),
                detail: e.detail.clone(),
                busy: false,
                status: None,
                keywords: e.keywords.clone(),
                resolves_in_place: false,
            },
        }))
        .collect())
}

/// Titles from each reference's own computer. The rest of a workspace's
/// catalog, including this Mac's entries with matching ids, is irrelevant.
pub fn computer_title(reference: &str, cx: &App) -> Option<String> {
    let remote = parse(reference)?;
    let known = cx.try_global::<Panels>().zip(catalog(&remote.server, cx));
    let Some((panels, catalog)) = known else {
        // Its catalog not in yet (the computer offline since this app
        // started): a terminal is still a terminal and a file its name, as
        // a local one is called.
        return terminal_title(&remote.reference)
            .map(str::to_owned)
            .or_else(|| file_title(&remote));
    };
    // A file the catalog doesn't list (one a link opened, with its line):
    // its name, as a local file's pane is called, not the viewer's.
    if remote.reference.starts_with("file:")
        && !catalog.entries.iter().any(|e| e.reference == remote.reference)
    {
        return file_title(&remote);
    }
    let project = remote.context.project.as_deref().or_else(|| {
        let thread = remote.context.thread.as_deref()?;
        super::mirror(cx)?.server(&remote.server)?.threads.get(thread).map(|t| t.project.as_str())
    });
    let names = panels.plugin_names.get(&remote.server).map_or(&[][..], Arc::as_ref);
    catalog_title(&remote, project, &catalog, names)
        .or_else(|| terminal_title(&remote.reference))
        .map(str::to_owned)
}

/// A file's title when its computer's catalog doesn't name it, as a local
/// one is called: the last part of its path (`notes.md:61`).
fn file_title(remote: &RemoteRef) -> Option<String> {
    let path = remote.reference.strip_prefix("file:")?;
    path.rsplit('/').find(|s| !s.is_empty()).map(str::to_owned)
}

/// A terminal's title when its computer's catalog doesn't name it, as a
/// local one is called: the launcher, or a shell.
fn terminal_title(reference: &str) -> Option<&'static str> {
    match reference.strip_prefix("terminal:")? {
        "new" => Some("New terminal"),
        _ => Some("Terminal"),
    }
}

fn catalog_title<'a>(
    remote: &RemoteRef,
    project: Option<&'a str>,
    catalog: &'a proto::Catalog,
    names: &'a [proto::PluginName],
) -> Option<&'a str> {
    let (kind, _) = remote.reference.split_once(':')?;
    let entries = || catalog.entries_for(project);
    if let Some(entry) = entries().find(|e| e.reference == remote.reference) {
        return Some(&entry.title);
    }
    if remote.panel().is_some() {
        return catalog
            .desktop_offer(&remote.reference, project)
            .map(|(panel, _)| panel.title.as_str());
    }
    let in_project = |root: Option<&str>| {
        root.is_none_or(|root| project.is_some_and(|p| std::path::Path::new(p).starts_with(root)))
    };
    if let Some(viewer) = catalog.viewers.iter().find(|v| v.kind == kind) {
        return in_project(viewer.project.as_deref()).then_some(viewer.title.as_str());
    }
    // Older peers didn't advertise a mapping. Use the owner of a published
    // entry of this kind, or the longest qualified plugin id naming it.
    let plugin = entries()
        .find(|e| e.reference.split_once(':').is_some_and(|(k, _)| k == kind))
        .map(|e| e.plugin.as_str())
        .or_else(|| {
            names
                .iter()
                .map(|p| p.id.as_str())
                .chain(catalog.panels.iter().map(|p| p.plugin.as_str()))
                .filter(|id| {
                    *id == kind || kind.strip_prefix(id).is_some_and(|s| s.starts_with('.'))
                })
                .max_by_key(|id| id.len())
        })?;
    let mut offers =
        catalog.panels.iter().filter(|p| p.plugin == plugin && in_project(p.project.as_deref()));
    if let Some(first) = offers.next()
        && offers.all(|p| p.panel == first.panel)
    {
        return Some(&first.title);
    }
    names.iter().find(|p| p.id == plugin).map(|p| p.name.as_str())
}

/// A thread, project, or bare computer on another computer, as
/// [`place_catalog`] finds it.
struct Place<'a> {
    server: &'a str,
    /// Its computer's catalog.
    catalog: Arc<proto::Catalog>,
    /// The thread and project there it's about, in that computer's own ids.
    thread: Option<String>,
    project: Option<String>,
    /// True when `place` named the computer itself (`remote:<server>`), so
    /// [`computer_panels`] with an empty `point` returns only app-wide panels.
    app_only: bool,
    /// A thread with no project there: only its own sections mount.
    projectless: bool,
}

/// For `place` (a qualified remote thread, project, or bare computer
/// `remote:<server>`): its computer, that computer's catalog when it shares
/// its panels (else why not), and the thread and project there it's about.
fn place_catalog<'a>(place: &'a str, cx: &App) -> Result<Place<'a>, String> {
    let bare = ids::server_only(place);
    let remote = bare.is_none().then(|| ids::remote(place)).flatten();
    let server = bare
        .or_else(|| remote.map(|r| r.server))
        .ok_or("That's on this device: it has no other computer's panels.")?;
    if let Some(why) = refused(server, cx) {
        return Err(why);
    }
    let catalog = catalog(server, cx).ok_or_else(|| "That computer has no panels.".to_owned())?;
    let Some(remote) = remote else {
        let app_only = true;
        let (thread, project, projectless) = (None, None, false);
        return Ok(Place { server, catalog, thread, project, app_only, projectless });
    };
    // A thread's id, or a project's (a path): the context its panels get,
    // in that computer's own ids.
    let draft =
        super::sends::is_draft(remote.id).then(|| super::actions::draft(place, cx)).flatten();
    let (thread, project) = if remote.id.starts_with('/') {
        (None, Some(remote.id.to_owned()))
    } else if let Some(draft) = draft {
        // A thread not started there yet (a draft): its project's panels,
        // and the thread its first message started, once it has.
        (draft.thread.and_then(|t| ids::remote(&t).map(|r| r.id.to_owned())), Some(draft.path))
    } else {
        let project = super::mirror(cx).and_then(|m| m.summary(remote)).map(|s| s.project.clone());
        (Some(remote.id.to_owned()), project)
    };
    // That computer refuses all but a thread's own sections (`views::mount`):
    // say so before asking.
    let projectless = project.as_deref() == Some(proto::PROJECTLESS_KEY);
    if remote.id == proto::PROJECTLESS_KEY || (projectless && thread.is_none()) {
        // The other computer's own refusal, word for word.
        return Err(crate::remote::views::NO_PROJECT_PANELS.to_owned());
    }
    let project = project.filter(|_| !projectless);
    Ok(Place { server, catalog, thread, project, app_only: false, projectless })
}

/// Whether `server`'s computer catalog lists a panel of `plugin`: the
/// plugin is on there, and shares its panels with this computer.
pub fn offers_plugin(server: &str, plugin: &str, cx: &App) -> bool {
    catalog(server, cx).is_some_and(|c| c.panels.iter().any(|p| p.plugin == plugin))
}

/// The computer catalog of `server`, when it shares its panels.
pub fn catalog(server: &str, cx: &App) -> Option<Arc<proto::Catalog>> {
    let panels = cx.try_global::<Panels>()?;
    (panels.access.get(server) == Some(&Access::Granted))
        .then(|| panels.catalogs.get(server).cloned())?
}

/// The screen of terminal `process` of `view`, fetched again when it's out
/// of date, unless `ask` is false (the view is offline or gone: it keeps
/// what it has).
pub fn terminal(view: u64, process: &str, ask: bool, cx: &mut App) -> Option<Text> {
    let held = panels(cx).held.get_mut(&view)?;
    let text = (held.terminals.entry(process.to_owned()))
        .or_insert_with(|| Text { stale: true, ..Text::default() });
    let ask = ask && text.stale && !text.asking;
    if ask {
        text.asking = true;
        text.stale = false;
    }
    let shown = text.clone();
    let (server, generation) = (held.server.clone(), held.generation);
    if ask {
        let process = process.to_owned();
        let request = Request::TerminalScreen { view, process: process.clone() };
        let nothing = |_: &Response| None::<()>;
        let read = fetch(&server, request, cx, nothing, move |panels, reply, _| {
            let Some(text) = panels
                .held
                .get_mut(&view)
                .filter(|h| h.generation == generation)
                .and_then(|h| h.terminals.get_mut(&process))
            else {
                return false;
            };
            settle(text, reply, |text, response| match response {
                Response::TerminalScreen { lines, .. } => {
                    *text = Text { lines: shared(lines), ..Text::default() };
                    true
                }
                _ => false,
            })
        });
        // A screen is asked for again once it's out of date: nothing to cancel.
        if let Some(read) = read {
            read.detach();
        }
    }
    Some(shown)
}

/// The part of file `file` of `view` it holds (from the top, or around a
/// line its computer went to: as many lines as one request takes, grown by
/// scrolling up to [`MAX_HELD`]), fetched once (again if that was lost, or
/// for another part), unless `ask` is false, and where the view is in it. A
/// line gone to is scrolled to once its part is here; lines past either
/// end of the part are asked for as the view nears it. `row_h`: how tall
/// each of its rows is drawn (they're all as tall).
pub fn file(
    view: u64,
    file: u32,
    ask: bool,
    row_h: gpui::Pixels,
    cx: &mut App,
) -> Option<(Text, FileNav)> {
    file_drawn(view, file, ask, |scroll| Drawn::of(scroll, row_h), cx)
}

/// Where a file view's rows are, from its scroll handle (its offset and its
/// height as last drawn) and how tall a row is.
#[derive(Clone, Copy, Debug, Default)]
struct Drawn {
    /// The first and last rows wholly in view.
    rows: Option<(usize, usize)>,
    /// How tall a row is.
    row_h: Option<gpui::Pixels>,
    /// How many rows a page has.
    page: Option<usize>,
    /// How tall the view is.
    view_h: f32,
}

impl Drawn {
    fn of(scroll: &gpui::ScrollHandle, row_h: gpui::Pixels) -> Self {
        let (h, view) = (f32::from(row_h), f32::from(scroll.bounds().size.height));
        if h <= 0. {
            return Self { view_h: view, ..Self::default() };
        }
        if view < h {
            return Self { row_h: Some(row_h), view_h: view, ..Self::default() };
        }
        // How far down the rows the view's top is.
        let above = f32::from(-scroll.offset().y).max(0.);
        let top = (above / h).ceil();
        let bottom = ((above + view) / h).floor() - 1.;
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "rows, ≥ 0")]
        let (rows, page) =
            ((bottom >= top).then_some((top as usize, bottom as usize)), (view / h) as usize);
        Self { rows, row_h: Some(row_h), page: Some(page), view_h: view }
    }
}

/// [`file`], with `drawn` measuring the rows as last drawn (a test's own).
fn file_drawn(
    view: u64,
    file: u32,
    ask: bool,
    drawn: impl Fn(&gpui::ScrollHandle) -> Drawn,
    cx: &mut App,
) -> Option<(Text, FileNav)> {
    let Panels { held: all, next_fetch, denied: turned_away, .. } = panels(cx);
    // Room for another read of its computer's (counted only to ask).
    let server = all.get(&view)?.server.clone();
    let room = ask
        && all.values().filter(|h| h.server == server).map(|h| h.reads.len()).sum::<usize>()
            < MAX_READS;
    let full = ask && !room;
    let held = all.get_mut(&view)?;
    let nav = held.navs.entry(file).or_default();
    let text = held.files.entry(file).or_insert_with(|| Text { stale: true, ..Text::default() });
    past_the_end(text, nav);
    // Another part than the one asked for: ask for it (not again after the
    // computer couldn't send it).
    let other = nav.asked.is_some_and(|asked| asked != nav.want) && text.error.is_none();
    let wants = (text.stale || other) && !text.asking;
    let ask_part = room && wants;
    if ask_part {
        *next_fetch += 1;
        text.asking = true;
        text.stale = false;
        text.fetch = *next_fetch;
        nav.asked = Some(nav.want);
    }
    // A page joined the part: move the scroll by the rows it added (or
    // dropped) above, so what's on screen stays where it was.
    let shift = std::mem::take(&mut nav.shift);
    if shift != 0
        && let Some(scroll) = &nav.scroll
        && let Some(row_h) = drawn(scroll).row_h
    {
        #[expect(clippy::cast_precision_loss, reason = "rows held: at most MAX_HELD")]
        let by = row_h * shift as f32;
        let offset = scroll.offset();
        scroll.set_offset(gpui::point(offset.x, offset.y - by));
    }
    // The rows in view, and whether they moved since a page's reply came.
    let rows = nav.scroll.as_ref().and_then(|s| drawn(s).rows);
    nav.in_view = rows;
    if std::mem::take(&mut nav.landed) {
        nav.parked = rows;
    } else if nav.parked.is_some() && rows != nav.parked {
        nav.parked = None;
    }
    let here = !text.asking && !text.stale && nav.asked == Some(nav.want);
    // The part asked for is here: show the line gone to. Nothing is paged
    // in on that draw: the rows in view are where it was before.
    let mut went = false;
    if here && let Some(go) = nav.go.take() {
        went = true;
        let scroll = nav.scroll.get_or_insert_with(gpui::ScrollHandle::new);
        let at = drawn(scroll);
        // In view as last drawn, if that was this part; else how many rows
        // a page has (rows are as tall in every part).
        let shown = (nav.drawn == Some(text.start)).then_some(at.rows).flatten();
        if let Some(ix) = row_of(go.line, text.start, text.lines.len()) {
            // The line it's on: the last one, for a line past them.
            nav.cursor = u64::try_from(ix).ok().and_then(|ix| text.start.checked_add(ix));
            if let Some((top, row_h)) = scroll_row(ix, go.reveal, shown, at.page).zip(at.row_h) {
                // No further than its last row can be scrolled (as its
                // layout will clamp it): what's drawn is built from here.
                #[expect(clippy::cast_precision_loss, reason = "rows held: at most MAX_HELD")]
                let (y, end) =
                    (f32::from(row_h) * top as f32, f32::from(row_h) * text.lines.len() as f32);
                let y = y.min((end - at.view_h).max(0.));
                scroll.set_offset(gpui::point(scroll.offset().x, gpui::px(-y)));
            }
        }
    }
    // Scrolled near either end of the part as last drawn (this part, not
    // moved since): the lines past it, one page at a time.
    let edge = (ask && here && !went && shift == 0 && !nav.page_failed)
        .then_some(())
        .filter(|()| text.error.is_none())
        .filter(|()| nav.go.is_none() && nav.paging.is_none() && nav.drawn == Some(text.start))
        .filter(|()| nav.parked.is_none())
        .and(rows)
        .and_then(|rows| page_to_ask(text.start, text.lines.len(), text.total, rows));
    let page = edge.filter(|_| room);
    // Turned away for its computer's reads: a part or a page it wants,
    // asked for again when a read of that computer's ends.
    let denied = full && (wants || edge.is_some());
    if let Some(page) = page {
        *next_fetch += 1;
        text.asking = true;
        text.fetch = *next_fetch;
        nav.paging = Some(page);
    }
    if !text.lines.is_empty() {
        nav.drawn = Some(text.start);
    }
    // Drawn from here on: it scrolls by its own handle.
    nav.scroll.get_or_insert_with(gpui::ScrollHandle::new);
    let shown = (text.clone(), nav.clone());
    let generation = held.generation;
    let token = text.fetch;
    if denied {
        turned_away.insert(view);
    }
    let (start, count) = match page {
        Some(page) => (page.start, page.count),
        None => (nav.want, proto::MAX_FILE_LINES),
    };
    if ask_part || page.is_some() {
        let asked = FileAsk { view, file, generation, token, start, count };
        read(&server, asked, page, cx);
    }
    Some(shown)
}

/// Ask `server` for `asked` (a part, or scroll page `page`): the one read
/// its file waits for, until the reply comes or the read is dropped.
fn read(server: &str, asked: FileAsk, page: Option<Page>, cx: &mut App) {
    let FileAsk { view, file, token, start, count, .. } = asked;
    let request = Request::FileLines { view, file, start, count };
    // The lines' colours, worked out off the main thread: only for the
    // part asked for.
    let colour = move |response: &Response| match response {
        Response::FileLines { lines, language: Some(language), .. }
            if part_asked(response, start, count) =>
        {
            crate::highlight::lines(language, lines).map(Arc::<[_]>::from)
        }
        _ => None,
    };
    let read = fetch(server, request, cx, colour, move |panels, reply, colours| {
        came(panels, asked, page, reply, colours)
    });
    // The one read it waits for: one it waited for before (none, but for an
    // entry made again) is dropped, and its wait with it.
    if let (Some(held), Some(read)) = (panels(cx).held.get_mut(&view), read) {
        held.reads.insert(file, (token, read));
    }
}

/// A file part asked for ([`file`]).
#[derive(Clone, Copy, Debug)]
struct FileAsk {
    view: u64,
    file: u32,
    /// The connection it went on.
    generation: u64,
    /// Its [`Text::fetch`].
    token: u64,
    start: u64,
    count: u32,
}

/// The reply to `asked` came: keep it in the very file entry that asked
/// (not one made again since, nor one of a later connection), if it's the
/// part asked for. Anything else (another part, too many lines, line
/// numbers past what can be counted) is something else. Whether to redraw.
fn file_came(
    panels: &mut Panels,
    asked: FileAsk,
    reply: Fetched,
    colours: Option<Arc<[crate::highlight::Spans]>>,
) -> bool {
    let Some(text) = panels
        .held
        .get_mut(&asked.view)
        .filter(|h| h.generation == asked.generation)
        .and_then(|h| h.files.get_mut(&asked.file))
        .filter(|t| t.fetch == asked.token)
    else {
        return false;
    };
    settle(text, reply, |text, response| {
        if !part_asked(&response, asked.start, asked.count) {
            return false;
        }
        let Response::FileLines { lines, total, .. } = response else { return false };
        *text = Text {
            lines: shared(lines),
            colours,
            total,
            start: asked.start,
            fetch: asked.token,
            ..Text::default()
        };
        true
    })
}

/// The reply to `asked` (a part, or scroll page `page`) came, or it was
/// lost: it's off the wire, and kept if it's what's waited for. Whether
/// to redraw.
fn came(
    panels: &mut Panels,
    asked: FileAsk,
    page: Option<Page>,
    reply: Fetched,
    colours: Option<Arc<[crate::highlight::Spans]>>,
) -> bool {
    off_the_wire(panels, asked);
    match page {
        Some(page) => page_came(panels, asked, page, reply, colours.as_deref()),
        None => file_came(panels, asked, reply, colours),
    }
}

/// The read `asked` is answered (or lost): its file waits for it no more
/// (views turned away for it are woken after: [`wake_denied`]).
fn off_the_wire(panels: &mut Panels, asked: FileAsk) {
    let Some(held) = panels.held.get_mut(&asked.view) else { return };
    let Some((token, read)) = held.reads.remove(&asked.file) else { return };
    if token != asked.token {
        // Another's (this one was dropped, and then came anyway).
        held.reads.insert(asked.file, (token, read));
        return;
    }
    // This very task: let it finish.
    read.detach();
}

/// The reply to scroll page `page` came: join it to the part held, if
/// it's still the page that very file entry waits for (not one dropped for
/// a line gone to since, nor one of an entry made again or a later
/// connection), and is the lines asked for. Lost with the connection, it's
/// asked for again on the next scroll; failed, or something else, none is
/// asked for until the next line gone to. Whether to redraw.
fn page_came(
    panels: &mut Panels,
    asked: FileAsk,
    page: Page,
    reply: Fetched,
    colours: Option<&[crate::highlight::Spans]>,
) -> bool {
    let Some(held) = panels.held.get_mut(&asked.view).filter(|h| h.generation == asked.generation)
    else {
        return false;
    };
    let (Some(text), Some(nav)) = (
        held.files.get_mut(&asked.file).filter(|t| t.fetch == asked.token),
        held.navs.get_mut(&asked.file).filter(|n| n.paging == Some(page)),
    ) else {
        return false;
    };
    text.asking = false;
    nav.paging = None;
    let response = match reply {
        Fetched::Reply(Ok(response)) => response,
        // Lost: asked for again on the next scroll, as if it never went.
        Fetched::Reply(Err(hal_remote_client::Error::Disconnected)) | Fetched::NoLink => {
            return false;
        }
        // Said in its footer: redrawn once.
        Fetched::Reply(Err(_)) => {
            nav.page_failed = true;
            return true;
        }
    };
    // It came: the next draw notes the rows in view ([`FileNav::parked`]).
    nav.landed = true;
    // Lines before the part must reach it: the file changed under it if
    // fewer came. Ask for the part afresh then.
    let joins = |lines: &[String]| !page.before || lines.len() == page.count as usize;
    match response {
        Response::FileLines { start: from, lines, total, .. }
            if part_asked_lines(from, &lines, asked.start, asked.count) && joins(&lines) =>
        {
            if lines.is_empty() {
                // Nothing past the part: the file is no longer than it (or
                // its computer says otherwise and sends nothing). Paging
                // that way stops until the next line gone to.
                let changed = text.total != total;
                text.total = total;
                nav.page_failed =
                    !page.before && total > text.start.saturating_add(text.lines.len() as u64);
                return changed || nav.page_failed;
            }
            nav.shift = join_page(text, page, lines, colours, total);
            nav.want = text.start;
            nav.asked = Some(text.start);
            true
        }
        // Once per page: short again after that, it stops.
        Response::FileLines { .. } if page.before && nav.refreshed != Some(page) => {
            nav.refreshed = Some(page);
            text.stale = true;
            true
        }
        _ => {
            nav.page_failed = true;
            true
        }
    }
}

/// Whether `response` is the part of a file asked for: lines from `start`,
/// at most `count` of them, each numbered (from 1) within a `u64`.
fn part_asked(response: &Response, start: u64, count: u32) -> bool {
    let Response::FileLines { start: from, lines, .. } = response else { return false };
    part_asked_lines(*from, lines, start, count)
}

/// [`part_asked`], for lines from `from` that came.
fn part_asked_lines(from: u64, lines: &[String], start: u64, count: u32) -> bool {
    from == start
        && lines.len() <= count as usize
        && lines.iter().all(|line| line.len() <= MAX_LINE_BYTES)
        && u64::try_from(lines.len())
            .ok()
            .and_then(|n| start.checked_add(n))
            .is_some_and(|end| end < u64::MAX)
}

/// Row `ix` of a part of a file from line `start` with `len` rows: where
/// `line` is, or the last row for a line past them. None for a line above
/// them, or no rows.
fn row_of(line: u64, start: u64, len: usize) -> Option<usize> {
    let last = len.checked_sub(1)?;
    let ix = line.checked_sub(start)?;
    Some(usize::try_from(ix).map_or(last, |ix| ix.min(last)))
}

/// The part asked for came back with no lines although the file has some:
/// the line gone to is past its end (or the file shrank). Go to its last
/// line instead, asking for the part around it, once per line gone to: if
/// that comes back empty too, it stays as it is.
fn past_the_end(text: &Text, nav: &mut FileNav) {
    let here = !text.asking && !text.stale && text.error.is_none();
    if nav.recovered
        || !(here && nav.asked == Some(nav.want) && text.lines.is_empty() && text.start > 0)
    {
        return;
    }
    let Some(last) = text.total.checked_sub(1) else {
        // An empty file: its top, with nothing to go to.
        nav.recovered = true;
        nav.want = 0;
        nav.cursor = None;
        nav.go = None;
        return;
    };
    if last >= text.start {
        return;
    }
    nav.recovered = true;
    nav.want = window(last, nav.want);
    nav.cursor = nav.cursor.map(|line| line.min(last));
    if let Some(go) = &mut nav.go {
        go.line = go.line.min(last);
    }
}

/// The row to scroll to the top to show row `ix`, as this Mac's viewer
/// does: a few rows above it for a line gone to; for a match revealed,
/// nothing if it's in view (`shown`: the first and last rows wholly in view,
/// when known), else a third of the way down (of `page` rows, when the rows
/// in view aren't known: a part just drawn).
fn scroll_row(
    ix: usize,
    reveal: bool,
    shown: Option<(usize, usize)>,
    page: Option<usize>,
) -> Option<usize> {
    if !reveal {
        return Some(ix.saturating_sub(CONTEXT_ABOVE));
    }
    match (shown, page) {
        (Some((top, bottom)), _) if (top..=bottom).contains(&ix) => None,
        (Some((top, bottom)), _) => Some(ix.saturating_sub((bottom.saturating_sub(top) + 1) / 3)),
        (None, Some(page)) => Some(ix.saturating_sub(page / 3)),
        (None, None) => Some(ix.saturating_sub(CONTEXT_ABOVE)),
    }
}

/// What a terminal or file request came back with ([`fetch`]).
#[expect(clippy::large_enum_variant, reason = "one per reply, moved once into `settle`")]
enum Fetched {
    Reply(Result<Response, hal_remote_client::Error>),
    /// The computer has no link to ask on (it's loading, or being
    /// replaced): the request never went.
    NoLink,
}

/// Take `reply` into `text`: `take` keeps a response (false: not the one
/// asked for). Lost with the connection, or never sent, `text` keeps its
/// lines and is asked for again once its view may ask: nothing to redraw,
/// so a view with no link doesn't ask again at frame rate. Whether to redraw.
fn settle(text: &mut Text, reply: Fetched, take: impl FnOnce(&mut Text, Response) -> bool) -> bool {
    text.asking = false;
    match reply {
        Fetched::Reply(Ok(response)) => {
            if take(text, response) {
                return true;
            }
            text.error = Some(SharedString::new_static("The other computer sent something else."));
            true
        }
        Fetched::Reply(Err(hal_remote_client::Error::Disconnected)) | Fetched::NoLink => {
            text.stale = true;
            false
        }
        Fetched::Reply(Err(err)) => {
            text.error = Some(format!("The other computer couldn't send it: {err}").into());
            true
        }
    }
}

fn shared(lines: Vec<String>) -> Arc<[SharedString]> {
    lines.into_iter().map(SharedString::from).collect()
}

/// Ask `server` `request`; `prepare` works on the reply off the main
/// thread, and `then` takes both on it and says whether to redraw the view.
fn fetch<P: Send + 'static>(
    server: &str,
    request: Request,
    cx: &mut App,
    prepare: impl FnOnce(&Response) -> Option<P> + Send + 'static,
    then: impl FnOnce(&mut Panels, Fetched, Option<P>) -> bool + 'static,
) -> Option<gpui::Task<()>> {
    let view = match &request {
        Request::TerminalScreen { view, .. } | Request::FileLines { view, .. } => *view,
        _ => return None,
    };
    let (tx, rx) = futures::channel::oneshot::channel();
    on_session(server, move |s| s.request(request, tx, None), cx);
    // Dropped (not detached) by its caller: the wait is cancelled, and the
    // session forgets the request.
    Some(cx.spawn(async move |cx| {
        // Cancelled: the closure was dropped with no link to run on.
        let reply = rx.await.map_or(Fetched::NoLink, Fetched::Reply);
        let (reply, prepared) = cx
            .background_executor()
            .spawn(async move {
                let prepared = match &reply {
                    Fetched::Reply(Ok(response)) => prepare(response),
                    _ => None,
                };
                (reply, prepared)
            })
            .await;
        cx.update(|cx| {
            if then(panels(cx), reply, prepared) {
                notify_view(view, cx);
            }
            wake_denied(cx);
        });
    }))
}

/// Redraw the views turned away for a read whose computer has room again
/// (a read came back, or was cancelled: a line gone to, a file or view
/// gone): they ask for what they wait for. The views woken.
fn wake_denied(cx: &mut App) -> Vec<u64> {
    if !cx.has_global::<Panels>() {
        return Vec::new();
    }
    let Panels { held, denied, .. } = cx.global_mut::<Panels>();
    if denied.is_empty() {
        return Vec::new();
    }
    let out = |server: &str| {
        held.values().filter(|h| h.server == server).map(|h| h.reads.len()).sum::<usize>()
    };
    let mut woken = Vec::new();
    denied.retain(|view| {
        let Some(h) = held.get(view) else { return false };
        let room = out(&h.server) < MAX_READS;
        if room {
            woken.push(*view);
        }
        !room
    });
    for &view in &woken {
        notify_view(view, cx);
    }
    woken
}

fn notify_view(view: u64, cx: &mut App) {
    let owner = cx.try_global::<Panels>().and_then(|p| p.held.get(&view)).map(|h| h.owner.clone());
    if let Some(owner) = owner.and_then(|o| o.upgrade()) {
        owner.update(cx, |_, cx| cx.notify());
    }
}

/// Redraw every view of `server` (it came or went, or a picture came).
pub fn notify_server(server: &str, cx: &mut App) {
    let owners: Vec<Entity<PluginView>> = cx
        .try_global::<Panels>()
        .map(|p| {
            p.held
                .values()
                .filter(|h| h.server == server)
                .filter_map(|h| h.owner.upgrade())
                .collect()
        })
        .unwrap_or_default();
    for owner in owners {
        owner.update(cx, |_, cx| cx.notify());
    }
}

/// A picture a view of `server` shows came.
pub fn picture_came(server: &str, cx: &mut App) {
    notify_server(server, cx);
}

/// Computer `server` was forgotten: its views go with every tree, row and
/// scene held for it (its tabs close when the layout hears it's gone).
pub fn forget(server: &str, cx: &mut App) {
    if !cx.has_global::<Panels>() {
        return;
    }
    let panels = cx.global_mut::<Panels>();
    panels.scenes.retain(|(s, _, _), _| s != server);
    panels.term_access.remove(server);
    panels.catalogs.remove(server);
    panels.plugin_names.remove(server);
    panels.access.remove(server);
    if panels.focused.as_ref().is_some_and(|(s, _)| s == server) {
        panels.focused = None;
    }
    for held in panels.held.values_mut().filter(|h| h.server == server) {
        held.nodes = None;
        held.rows.clear();
        held.commands.clear();
        held.keys.clear();
        held.clear_behaviours();
        held.sent_keybindings.clear();
        held.terminals.clear();
        held.files.clear();
        held.navs.clear();
        held.reads.clear();
        held.shows.clear();
        held.gone = Some((FORGOTTEN.to_owned(), false));
        held.version += 1;
    }
    notify_server(server, cx);
    wake_denied(cx);
}

/// What `server`'s views did came: keep it, redraw the views it changed,
/// and carry out their effects.
pub fn apply(server: &str, drained: Drained, cx: &mut App) {
    let before = cx.try_global::<Panels>().and_then(|p| p.access.get(server).copied());
    let term_before = cx.try_global::<Panels>().and_then(|p| p.term_access.get(server).cloned());
    if term_before.as_ref() != Some(&drained.terminals) {
        // Panes asking to open a terminal wait on it (B's run).
        cx.defer({
            let server = server.to_owned();
            move |cx| super::terminals::access_changed(&server, cx)
        });
    }
    let panels = panels(cx);
    if let Some(access) = drained.access {
        panels.access.insert(server.to_owned(), access);
    }
    let access_changed = drained.access.is_some_and(|access| before != Some(access))
        || term_before.as_ref() != Some(&drained.terminals);
    panels.term_access.insert(server.to_owned(), drained.terminals.clone());
    if drained.is_empty() && !access_changed {
        return;
    }
    let mut touched: HashSet<u64> = HashSet::new();
    let mine = |held: &Held| held.server == server;
    let catalog_changed =
        drained.catalog.is_some() || drained.plugin_names.is_some() || access_changed;
    if let Some(catalog) = drained.catalog {
        panels.catalogs.insert(server.to_owned(), catalog);
    }
    if let Some(names) = drained.plugin_names {
        panels.plugin_names.insert(server.to_owned(), names);
    }
    for scene in drained.scenes {
        let key = (server.to_owned(), scene.plugin.clone(), scene.name.clone());
        panels.scenes.insert(key, scene.stored);
        for (id, held) in &panels.held {
            if mine(held) && held.plugin == scene.plugin {
                touched.insert(*id);
            }
        }
    }
    let inputs =
        panels.keep_rows(server, drained.released, drained.trees, drained.rows, &mut touched);
    let key_views: Vec<u64> = drained.keys.iter().map(|(v, _)| *v).collect();
    panels.keep_offers(server, drained.commands, drained.keys, drained.behaviours, &mut touched);
    panels.keep_gone(server, drained.gone, &mut touched);
    if access_changed {
        touched.extend(panels.held.iter().filter(|(_, h)| mine(h)).map(|(id, _)| *id));
    }
    for view in key_views {
        sync_keybindings(view, cx);
    }
    for (view, texts, resets) in inputs {
        let key = scope_key(server, view);
        for (input, text) in texts {
            let forced = resets.contains(&input);
            crate::plugins::inputs::take_remote_text(&key, &input, &text, forced, cx);
        }
    }
    for effect in drained.effects {
        carry_out(server, effect, &mut touched, cx);
    }
    super::terminals::news(server, drained.terms, cx);
    for view in touched {
        notify_view(view, cx);
    }
    // Reads cancelled with files, views or pages gone: others may ask.
    wake_denied(cx);
    // The drawers and pickers listing its panels.
    if catalog_changed {
        use crate::plugins::interests::{self, Change, Topics};
        use crate::plugins::runtime::wit::hal::plugin::host::Topic;
        interests::bump(Change::topics(Topics::of(Topic::Catalog)), cx);
    }
}

impl Panels {
    /// What a drain of `server` says of its views' trees and rows: first
    /// the rows its store let go, then those that came. A row in `rows`
    /// came after its key's last release (the store takes a released key
    /// out of what it hands over), so it stays. Returns the inputs' text.
    fn keep_rows(
        &mut self,
        server: &str,
        released: Vec<(u64, String, Vec<String>)>,
        trees: Vec<Tree>,
        rows: Vec<Rows>,
        touched: &mut HashSet<u64>,
    ) -> Vec<Texts> {
        self.release(server, released);
        self.keep_views(server, trees, rows, touched)
    }

    /// New trees and rows of `server`'s views; returns their inputs' text.
    fn keep_views(
        &mut self,
        server: &str,
        trees: Vec<Tree>,
        rows: Vec<Rows>,
        touched: &mut HashSet<u64>,
    ) -> Vec<Texts> {
        let mut inputs = Vec::new();
        for tree in trees {
            let Some(held) = self.mine(server, tree.view) else { continue };
            if held.generation != tree.generation {
                // A new connection's: what was held for the old one goes.
                held.rows.clear();
                held.terminals.clear();
                held.files.clear();
                held.navs.clear();
                held.reads.clear();
                held.sent_keybindings.clear();
                held.clear_behaviours();
            }
            held.generation = tree.generation;
            held.events = tree.events;
            held.plugin = tree.plugin;
            held.shows = file_views(&tree.nodes);
            // A file it no longer shows is no longer held, nor gone to: shown
            // again, it starts afresh.
            let shows = &held.shows;
            held.navs.retain(|file, _| shows.binary_search(file).is_ok());
            held.files.retain(|file, _| shows.binary_search(file).is_ok());
            held.reads.retain(|file, _| shows.binary_search(file).is_ok());
            held.nodes = Some(tree.nodes);
            held.gone = None;
            held.version += 1;
            inputs.push((tree.view, tree.inputs, tree.resets));
            touched.insert(tree.view);
        }
        for rows in rows {
            let Some(held) = self.mine(server, rows.view) else { continue };
            held.rows.entry(rows.list).or_default().extend(rows.rows);
            touched.insert(rows.view);
        }
        inputs
    }

    /// Rows of `server`'s views the store let go.
    fn release(&mut self, server: &str, released: Vec<(u64, String, Vec<String>)>) {
        for (view, list, keys) in released {
            let Some(rows) = self.mine(server, view).and_then(|h| h.rows.get_mut(&list)) else {
                continue;
            };
            for key in &keys {
                rows.remove(key);
            }
        }
    }

    /// The commands, keys and behaviours `server`'s views offer now.
    fn keep_offers(
        &mut self,
        server: &str,
        commands: Vec<(u64, Vec<proto::ViewCommand>)>,
        keys: Vec<(u64, Vec<proto::KeyOffer>)>,
        behaviours: Vec<(u64, proto::Behaviours)>,
        touched: &mut HashSet<u64>,
    ) {
        for (view, commands) in commands {
            if let Some(held) = self.mine(server, view) {
                held.commands = commands;
            }
        }
        for (view, keys) in keys {
            if let Some(held) = self.mine(server, view) {
                held.keys = keys;
            }
        }
        for (view, behaviours) in behaviours {
            let Some(held) = self.mine(server, view).filter(|held| held.events) else { continue };
            held.sliders = behaviours.sliders.into_iter().map(|s| (s.prefix, s.stops)).collect();
            held.list_drops = behaviours
                .list_drops
                .into_iter()
                .map(|d| {
                    (d.prefix, if d.horizontal { t::Axis::Horizontal } else { t::Axis::Vertical })
                })
                .collect();
            touched.insert(view);
        }
    }

    /// Views of `server` that went (or wait to be offered again).
    fn keep_gone(&mut self, server: &str, gone: Vec<mounts::Gone>, touched: &mut HashSet<u64>) {
        for gone in gone {
            let Some(held) = self.mine(server, gone.view) else { continue };
            held.nodes = None;
            held.rows.clear();
            held.commands.clear();
            held.keys.clear();
            held.clear_behaviours();
            held.sent_keybindings.clear();
            // Its files aren't shown, and nowhere is gone to in them.
            held.shows.clear();
            held.navs.clear();
            held.files.clear();
            held.reads.clear();
            held.gone = Some((gone.reason, gone.waiting));
            held.version += 1;
            touched.insert(gone.view);
        }
    }

    /// View `view`, if it's `server`'s.
    fn mine(&mut self, server: &str, view: u64) -> Option<&mut Held> {
        self.held.get_mut(&view).filter(|h| h.server == server)
    }
}

/// What the layout pane showing `server`'s view `view` keeps, as the
/// pane keeps it, when the last frame drew that view straight in a pane of
/// the window's layout: none when it's off screen, in another panel's slot,
/// in a window, or gone.
fn pane_of(server: &str, view: u64, cx: &App) -> Option<String> {
    let held = cx.try_global::<Panels>()?.held.get(&view).filter(|h| h.server == server)?;
    let id = held.owner.upgrade()?.read(cx).id();
    crate::plugins::screen::in_layout_pane(id, cx)
}

/// An effect of one of `server`'s views, on this Mac.
#[expect(clippy::too_many_lines, reason = "one short arm per effect")]
#[cfg_attr(
    dylint_lib = "hal_lints",
    expect(
        non_local_effect_before_unhandled_error,
        reason = "the result, including any layout error, goes back to the caller in PaneResult"
    )
)]
fn carry_out(server: &str, effect: Effect, touched: &mut HashSet<u64>, cx: &mut App) {
    use crate::plugins::registry;
    // The app's handle of the computer's view `view` (they're the same).
    let held = |view: u64, cx: &App| {
        cx.try_global::<Panels>()
            .and_then(|p| p.held.get(&view))
            .filter(|h| h.server == server)
            .map(|h| h.context.clone())
    };
    match effect {
        Effect::OpenThread { thread } => {
            let reference = format!("thread:{}", ids::qualify(server, &thread));
            registry::open(reference, t::Placement::Auto, "remote", cx);
        }
        Effect::OpenUrl { url } => {
            if url.starts_with("https://") || url.starts_with("http://") {
                cx.open_url(&url);
            }
        }
        Effect::Open { view, reference, tab, props, instead } => {
            // Mounted with the context of the view it came from.
            let Some(context) = held(view, cx) else { return };
            // A secret request's card: answered here, stored there.
            if let Some(id) = reference.strip_prefix("secret:") {
                crate::secrets::editor::open_on(server, id, cx);
                return;
            }
            let remote = RemoteRef::new(server, &reference, RemoteProps { props, ..context });
            // Only what reads back as one of the computer's references.
            let Some(remote) = parse(&remote.qualified()).filter(|r| *r == remote) else { return };
            if instead {
                if let Some(old) = pane_of(server, view, cx) {
                    registry::show_instead(old, remote.qualified(), "remote", cx);
                }
            } else if tab {
                registry::open_in_tab(remote.qualified(), "remote", cx);
            } else {
                registry::open(remote.qualified(), t::Placement::Auto, "remote", cx);
            }
        }
        Effect::Scroll { view, node, child } => {
            if held(view, cx).is_none() {
                return;
            }
            let key = scope_key(server, view);
            match child {
                Some(child) => {
                    crate::plugins::view::scroll_to_child(&key, node, child, None, false, cx)
                }
                None => crate::plugins::view::scroll_to_node(&key, node, cx),
            }
            touched.insert(view);
        }
        Effect::FileScroll { view, file, go } => {
            if panels(cx).mine(server, view).is_some_and(|held| held.go(file, go)) {
                touched.insert(view);
            }
        }
        Effect::Focus { view, input } => {
            // Only while that view still has the keyboard here: the focus
            // may have moved since the link let this through.
            let has_focus = (cx.try_global::<Panels>())
                .and_then(|p| p.focused.as_ref())
                .is_some_and(|(s, v)| s == server && *v == view);
            if held(view, cx).is_none() || !has_focus {
                return;
            }
            match input {
                Some(input) => {
                    // An input not drawn yet is focused when it is, if this
                    // mount still has the keyboard then.
                    let (server_id, view_id) = (server.to_owned(), view);
                    let still: crate::plugins::inputs::StillWanted = std::rc::Rc::new(move |cx| {
                        (cx.try_global::<Panels>())
                            .and_then(|p| p.focused.as_ref())
                            .is_some_and(|(s, v)| *s == server_id && *v == view_id)
                    });
                    let key = scope_key(server, view);
                    crate::plugins::inputs::focus_while(&key, &input, Some(still), cx);
                }
                None => {
                    if let Some(owner) = cx
                        .try_global::<Panels>()
                        .and_then(|p| p.held.get(&view))
                        .and_then(|h| h.owner.upgrade())
                    {
                        let id = owner.read(cx).id();
                        crate::plugins::inputs::with_window(cx, |window, cx| {
                            crate::plugins::screen::focus_view_itself(id, window, cx);
                        });
                    }
                }
            }
        }
        Effect::Copy { text } => crate::dev_terminals::write_clipboard(text, cx),
        Effect::AgentPane { op, thread, project, args, check } => {
            let result =
                crate::plugins::cli::desktop_pane(server, &thread, project, &args, check, cx);
            super::forward::respond(server, Request::PaneResult { op, result }, cx);
        }
        Effect::ThreadMessage { op, thread, text, queue, from } => {
            super::forward::deliver(server, op, thread, text, queue, from, cx);
        }
        Effect::CopyImage { image } => copy_image(server, image, cx),
        Effect::Toast { plugin_name, key, level, title, body } => {
            let name = super::actions::server_name(server, cx);
            let spec = t::NotificationSpec {
                key,
                kind: "remote.panel".into(),
                level: match level {
                    proto::ToastLevel::Success => t::NotificationLevel::Success,
                    proto::ToastLevel::Warning => t::NotificationLevel::Warning,
                    proto::ToastLevel::Error => t::NotificationLevel::Error,
                    _ => t::NotificationLevel::Info,
                },
                title,
                body,
                open: None,
                actions: Vec::new(),
                sticky: false,
            };
            let source = ids::qualify(server, "panels");
            let source_name = format!("{plugin_name} on {name}");
            crate::plugins::notifications::notify(
                crate::plugins::notifications::next_id(),
                &source,
                &source_name,
                spec,
                cx,
            );
        }
        Effect::Refused { plugin, reason } => {
            let name = super::actions::server_name(server, cx);
            let spec = t::NotificationSpec {
                key: String::new(),
                kind: "remote.refused".into(),
                level: t::NotificationLevel::Warning,
                title: format!("Allow it on {name} first"),
                body: Some(reason),
                open: None,
                actions: Vec::new(),
                sticky: false,
            };
            let source = ids::qualify(server, "panels");
            crate::plugins::notifications::notify(
                crate::plugins::notifications::next_id(),
                &source,
                &format!("{plugin} on {name}"),
                spec,
                cx,
            );
        }
        Effect::TerminalOutput { view, process } => {
            if let Some(held) = panels(cx).held.get_mut(&view)
                && let Some(text) = held.terminals.get_mut(&process)
            {
                text.stale = true;
                touched.insert(view);
            }
        }
    }
}

/// Put picture `image` of `server` on the clipboard, fetched as views'
/// pictures are and checked the same way.
fn copy_image(server: &str, image: proto::ImageRef, cx: &mut App) {
    let (tx, rx) = futures::channel::oneshot::channel();
    let request = Request::Image { image, max_px: None };
    on_session(server, move |s| s.request(request, tx, None), cx);
    cx.spawn(async move |cx| {
        let reply = rx.await.unwrap_or(Err(hal_remote_client::Error::Disconnected));
        let image = cx
            .background_executor()
            .spawn(async move { super::images::checked_bytes(reply) })
            .await;
        if let Some((format, bytes)) = image {
            cx.update(|cx| {
                cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image::from_bytes(
                    format, bytes,
                )))
            });
        }
    })
    .detach();
}

#[cfg(test)]
#[path = "panels_tests.rs"]
mod tests;
