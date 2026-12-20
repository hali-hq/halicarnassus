//! The plugin views a client mounted on one host, as the protocol has them:
//! what each was mounted with, its latest tree, its lists' rows, its text
//! inputs and commands, and the vector scenes their trees name. The phone's
//! core (`mobile/core/src/mounted.rs`) and the desktop's remote panels
//! (`src/computers/panels.rs`) each keep one per host and build their own
//! models from what [`Mounts::take`] hands over.
//!
//! One store is one host: its handles are that host's, and it counts its
//! connections ([`Mounts::generation`]). A fresh welcome mounts the views
//! again, parents before the panels in their slots; a view the host doesn't
//! offer waits for a catalog that does. Replies to an older connection never
//! reach it (the session drops them with that connection), and calls drawn
//! from an older connection's tree are refused ([`Mounts::current`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use hal_remote_proto::{self as proto, Request};

/// Most rows held per lazy list on a phone: bounds RAM and reconnect row
/// re-fetches while keeping scrolled rows warm.
pub const MAX_PHONE_LIST_ROWS: usize = 128;

/// How a client's views behave across a reconnect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// What views are mounted as.
    pub form_factor: proto::FormFactor,
    /// Keep a view's rows and commands across a reconnect, and ask for the
    /// rows again with its first tree (the phone). Without it (the
    /// desktop), a fresh welcome drops them: the host sends them afresh.
    pub keep_across_reconnect: bool,
}

impl Policy {
    pub const PHONE: Policy =
        Policy { form_factor: proto::FormFactor::Phone, keep_across_reconnect: true };
    pub const DESKTOP: Policy =
        Policy { form_factor: proto::FormFactor::Desktop, keep_across_reconnect: false };
}

impl Default for Policy {
    fn default() -> Self {
        Policy::PHONE
    }
}

/// What a view is mounted with ([`Mounts::mount`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MountSpec {
    /// The reference: `panel:<plugin>/<panel>`.
    pub show: String,
    /// The plugin's own props, opaque here.
    pub props: String,
    pub width: f32,
    pub height: f32,
    /// The host's own project and thread ids it's shown for: sent again
    /// with each remount.
    pub project: Option<String>,
    pub thread: Option<String>,
    /// The slot of another view it fills: it mounts with its parent, which
    /// stands in for the catalog.
    pub slot: Option<proto::SlotOf>,
}

/// What happened to a text input ([`Mounts::input`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    Changed,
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
struct View {
    spec: MountSpec,
    /// The host didn't offer it (refused as not offered, or its catalog
    /// dropped it), or its parent isn't mounted: mounted again when that
    /// changes.
    waiting: bool,
    /// The connection it was last mounted on ([`Mounts::generation`]).
    generation: u64,
    /// The last tree the host sent; kept across a reconnect until the next.
    tree: Option<Tree>,
    /// Its text inputs as the client has them, by id.
    inputs: HashMap<String, LocalInput>,
    /// Its lists' rows the host sent, by list and key, and the keys asked
    /// for and not here yet.
    rows: HashMap<String, HashMap<String, Arc<Vec<proto::ViewNode>>>>,
    /// Insertion/update order per list for oldest-arrived eviction on phones.
    row_order: HashMap<String, VecDeque<String>>,
    asked: HashSet<(String, String)>,
    /// Rows that arrived and the caller hasn't taken, by list.
    rows_dirty: BTreeMap<String, BTreeSet<String>>,
    /// What its plugin offers to run from it.
    commands: Vec<proto::ViewCommand>,
    /// Mounted again (a reconnect): the host starts it afresh, so the
    /// client's text (and, keeping them, rows) go to it again with its first
    /// tree.
    remounted: bool,
}

/// A text input as the client has it.
#[derive(Debug, Default)]
struct LocalInput {
    text: String,
    /// The last edit sent (`Request::ViewInput`'s `seq`).
    seq: u64,
    focused: bool,
    /// The plugin's last `reset` taken.
    reset: u64,
    /// That reset came with a tree the caller hasn't taken yet: its text
    /// replaces what the input shows, focused or not.
    reset_new: bool,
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

/// A view that went ([`Taken::gone`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gone {
    pub view: u64,
    pub reason: String,
    /// It waits for the host to offer it again (and stays mounted here).
    pub waiting: bool,
}

/// A view's new tree ([`Taken::trees`]).
#[derive(Clone, Debug)]
pub struct TakenTree {
    pub view: u64,
    /// The connection it came on: what the caller passes back with calls
    /// drawn from it ([`Mounts::current`]).
    pub generation: u64,
    pub rev: u64,
    pub plugin: String,
    pub nodes: Arc<Vec<proto::ViewNode>>,
    /// The versions of the scenes it names that the store holds.
    pub versions: HashMap<String, u64>,
    /// Its inputs' text as the store merged it.
    pub inputs: HashMap<String, String>,
    /// The inputs whose plugin set their text since the last tree taken:
    /// that text replaces what they show, focused or not.
    pub resets: Vec<String>,
}

/// Rows of a view's list that arrived ([`Taken::rows`]).
#[derive(Clone, Debug)]
pub struct TakenRows {
    pub view: u64,
    pub list: String,
    pub plugin: String,
    pub rows: Vec<(String, Arc<Vec<proto::ViewNode>>)>,
    pub versions: HashMap<String, u64>,
}

/// A vector scene some tree or row names, new to the caller
/// ([`Taken::scenes`]).
#[derive(Clone, Debug)]
pub struct TakenScene {
    pub plugin: String,
    pub name: String,
    pub version: u64,
    pub scene: Arc<proto::VectorScene>,
}

/// What changed about views since the last [`Mounts::take`].
#[derive(Clone, Debug, Default)]
pub struct Taken {
    pub trees: Vec<TakenTree>,
    pub rows: Vec<TakenRows>,
    /// Views whose commands changed, with all of them now.
    pub commands: Vec<(u64, Vec<proto::ViewCommand>)>,
    pub gone: Vec<Gone>,
    /// Scenes to keep by `(plugin, name, version)` until no tree names them;
    /// handed over once each (again after [`Mounts::redraw_all`]).
    pub scenes: Vec<TakenScene>,
    /// The catalog, when it changed.
    pub catalog: Option<Arc<proto::Catalog>>,
    /// Rows the store let go since (by view and list): the caller lets them
    /// go too, so it holds just what the store does, and a row it lacks is
    /// one the store asks for again.
    pub released: Vec<(u64, String, Vec<String>)>,
}

/// One host's mounted views ([module docs](self)).
#[derive(Debug, Default)]
pub struct Mounts {
    policy: Policy,
    views: BTreeMap<u64, View>,
    next: u64,
    /// Welcomes counted: each connection is a generation.
    generation: u64,
    /// By plugin and name.
    scenes: HashMap<(String, String), HeldScene>,
    /// Scenes handed to the caller since it last drew everything again.
    emitted: HashSet<(String, String, u64)>,
    catalog: Arc<proto::Catalog>,
    catalog_dirty: bool,
    /// Views whose trees the caller hasn't taken.
    dirty: BTreeSet<u64>,
    gone: Vec<Gone>,
    /// Views whose commands changed.
    commands_dirty: BTreeSet<u64>,
    /// Rows let go, for [`Taken::released`].
    released: Vec<(u64, String, Vec<String>)>,
    /// A scene came since the last take.
    scenes_dirty: bool,
    /// Waiting panels in slots a parent's new tree shows and its tree
    /// before didn't ([`Mounts::remount_shown`]).
    shown_again: Vec<u64>,
}

impl Mounts {
    pub fn new(policy: Policy) -> Self {
        Mounts { policy, ..Mounts::default() }
    }

    /// Count connections from `generation` on: a caller with several
    /// stores for one host over time (a new link replacing one) keeps their
    /// generations apart.
    pub fn starting_at(mut self, generation: u64) -> Self {
        self.generation = generation;
        self
    }

    pub fn policy(&self) -> Policy {
        self.policy
    }

    /// The connection now: bumped by each welcome and by [`Mounts::forget`].
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether `view` is mounted and its tree came on connection
    /// `generation`: a call drawn from an older tree is stale.
    pub fn current(&self, view: u64, generation: u64) -> bool {
        self.views.get(&view).is_some_and(|v| {
            v.generation == generation && generation == self.generation && v.tree.is_some()
        })
    }

    // -----------------------------------------------------------------------
    // The caller asks

    /// Mount a view; returns its handle and the request to send.
    pub fn mount(&mut self, spec: MountSpec) -> (u64, Request) {
        self.next += 1;
        let view = self.next;
        (view, self.mount_with(view, spec))
    }

    /// Mount a view under the caller's own handle `view` (one it never used
    /// with this store); returns the request to send. `None` if it's in use.
    pub fn mount_as(&mut self, view: u64, spec: MountSpec) -> Option<Request> {
        if view == 0 || self.views.contains_key(&view) || view <= self.next {
            return None;
        }
        self.next = view;
        Some(self.mount_with(view, spec))
    }

    /// Mount again, under its own handle, a view the host ended
    /// ([`Self::view_gone`], refused): the caller asks once more, as it
    /// is. `None` if `view` is mounted now, or was never one of the
    /// caller's handles.
    pub fn remount_as(&mut self, view: u64, spec: MountSpec) -> Option<Request> {
        if view == 0 || self.views.contains_key(&view) || view > self.next {
            return None;
        }
        Some(self.mount_with(view, spec))
    }

    /// Mount `spec` under handle `view`; callers own the numbering.
    fn mount_with(&mut self, view: u64, spec: MountSpec) -> Request {
        let spec = MountSpec { width: finite(spec.width), height: finite(spec.height), ..spec };
        let v = View {
            spec,
            waiting: false,
            generation: self.generation,
            tree: None,
            inputs: HashMap::new(),
            rows: HashMap::new(),
            row_order: HashMap::new(),
            asked: HashSet::new(),
            rows_dirty: BTreeMap::new(),
            commands: Vec::new(),
            remounted: false,
        };
        let request = mount_request(view, &v, self.policy.form_factor);
        self.views.insert(view, v);
        request
    }

    /// Whether `view`'s tree shows file `file` (a
    /// [`proto::view::NodeKind::FileText`]'s handle): None when it isn't
    /// mounted or waits to be offered again, false before its first tree
    /// since it was mounted (again).
    pub fn shows_file(&self, view: u64, file: u32) -> Option<bool> {
        let v = self.views.get(&view).filter(|v| !v.waiting)?;
        let tree = v.tree.as_ref().filter(|_| !v.remounted);
        Some(tree.is_some_and(|t| {
            t.nodes.iter().any(
                |n| matches!(n.kind, proto::view::NodeKind::FileText { file: f, .. } if f == file),
            )
        }))
    }

    /// What `view` was mounted with.
    pub fn spec(&self, view: u64) -> Option<&MountSpec> {
        self.views.get(&view).map(|v| &v.spec)
    }

    /// The views mounted, in the order they were.
    pub fn views(&self) -> impl Iterator<Item = u64> + '_ {
        self.views.keys().copied()
    }

    /// `None` for a view that isn't mounted (or a size it has).
    pub fn resize(&mut self, view: u64, width: f32, height: f32) -> Option<Request> {
        let v = self.views.get_mut(&view)?;
        let (width, height) = (finite(width), finite(height));
        if v.spec.width == width && v.spec.height == height {
            return None;
        }
        (v.spec.width, v.spec.height) = (width, height);
        // A waiting view mounts at its latest size.
        (!v.waiting).then_some(Request::ResizeView { view, width, height })
    }

    pub fn unmount(&mut self, view: u64) -> Option<Request> {
        let gone = self.views.remove(&view)?;
        self.dirty.remove(&view);
        self.commands_dirty.remove(&view);
        let waiting = gone.waiting;
        self.forget_scenes_of(gone);
        // The panels in its slots go with it, on the host too.
        let children: Vec<u64> = (self.views.iter())
            .filter(|(_, v)| v.spec.slot.as_ref().is_some_and(|s| s.parent == view))
            .map(|(id, _)| *id)
            .collect();
        for child in children {
            self.unmount(child);
        }
        // A waiting view isn't mounted on the host.
        (!waiting).then_some(Request::UnmountView { view })
    }

    /// A view went (or lost its tree): the scenes only it named are as good
    /// as dropped (callers drop scenes no tree names), so they're handed
    /// over again if a view names them later, as the host sends them again
    /// to each view mounted.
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
                self.emitted.remove(&(key.0, key.1, held.version));
            }
        }
    }

    /// `None` until the view has a tree to have drawn the action from.
    pub fn action(&self, view: u64, action: String) -> Option<Request> {
        let rev = self.views.get(&view)?.tree.as_ref()?.rev;
        Some(Request::ViewAction { view, rev, action })
    }

    /// The text input `input` of `view` did `event` with `text` (all of it)
    /// and the cursor at byte `cursor`: kept, and the request that tells the
    /// host. `None` for a view or input it doesn't have.
    pub fn input(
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

    /// A key text input `input` of `view` intercepts was pressed with `text`
    /// in it: kept as an edit if the text changed, and the request that tells
    /// the host. `None` for a view or input it doesn't have.
    pub fn input_key(
        &mut self,
        view: u64,
        input: String,
        key: String,
        text: String,
        cursor: u32,
    ) -> Option<Request> {
        let v = self.views.get_mut(&view)?;
        let tree = v.tree.as_ref()?;
        if !input_ids(&tree.nodes).any(|id| id == input) {
            return None;
        }
        let local = v.inputs.entry(input.clone()).or_default();
        if local.text != text {
            local.text = text;
            local.seq += 1;
        }
        Some(Request::ViewInputKey {
            view,
            input,
            key,
            text: local.text.clone(),
            cursor,
            seq: local.seq,
            reset: local.reset,
        })
    }

    /// The rows of `view`'s list `list` from `start` (`count` of them) the
    /// store doesn't hold and hasn't asked for: the requests that ask.
    pub fn list_rows(&mut self, view: u64, list: &str, start: u32, count: u32) -> Vec<Request> {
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

    /// Once `view`'s list `list` holds more than `keep` (the keys on screen)
    /// and `slack` more, forget the rows outside `keep`: held rows stay
    /// bounded by what's visible. The caller hears which ([`Taken::released`]).
    pub fn release_rows(&mut self, view: u64, list: &str, keep: &HashSet<&str>, slack: usize) {
        let Some(v) = self.views.get_mut(&view) else { return };
        let Some(rows) = v.rows.get_mut(list) else { return };
        if rows.len() <= keep.len() + slack {
            return;
        }
        let gone: Vec<String> =
            rows.keys().filter(|key| !keep.contains(key.as_str())).cloned().collect();
        rows.retain(|key, _| keep.contains(key.as_str()));
        if let Some(order) = v.row_order.get_mut(list) {
            order.retain(|key| keep.contains(key.as_str()));
        }
        self.released.push((view, list.to_owned(), gone));
        if let Some(dirty) = v.rows_dirty.get_mut(list) {
            dirty.retain(|key| keep.contains(key.as_str()));
        }
    }

    /// The host answered a `ListRows` for `keys` of `view`'s list `list`
    /// with an error: they're asked for again when they're drawn.
    pub fn rows_failed(&mut self, view: u64, list: &str, keys: &[String]) {
        if let Some(v) = self.views.get_mut(&view) {
            for key in keys {
                v.asked.remove(&(list.to_owned(), key.clone()));
            }
        }
    }

    /// Whether [`Mounts::take`] has anything to hand over.
    pub fn is_dirty(&self) -> bool {
        !self.dirty.is_empty()
            || !self.gone.is_empty()
            || !self.commands_dirty.is_empty()
            || !self.released.is_empty()
            || self.catalog_dirty
            || self.scenes_dirty
            || self.views.values().any(|v| !v.rows_dirty.is_empty())
    }

    /// The commands `view`'s plugin offers now.
    pub fn commands(&self, view: u64) -> &[proto::ViewCommand] {
        self.views.get(&view).map_or(&[], |v| &v.commands)
    }

    /// `None` for a command the view doesn't offer.
    pub fn run_command(&self, view: u64, command: String) -> Option<Request> {
        let v = self.views.get(&view)?;
        (v.commands.iter())
            .any(|c| c.name == command)
            .then_some(Request::ViewCommand { view, command })
    }

    /// Every tree, row and scene is handed over again (the caller draws
    /// them in new colors).
    pub fn redraw_all(&mut self) {
        self.emitted.clear();
        self.dirty.extend(self.views.iter().filter(|(_, v)| v.tree.is_some()).map(|(id, _)| *id));
        for v in self.views.values_mut() {
            for (list, rows) in &v.rows {
                v.rows_dirty.entry(list.clone()).or_default().extend(rows.keys().cloned());
            }
        }
    }

    pub fn catalog(&self) -> Arc<proto::Catalog> {
        self.catalog.clone()
    }

    // -----------------------------------------------------------------------
    // The host says

    /// A welcome on a new connection: the views to mount again, and
    /// whether the catalog changed.
    pub fn welcome(&mut self, catalog: Option<proto::Catalog>) -> (Vec<Request>, bool) {
        self.generation += 1;
        let changed = self.set_catalog(catalog.unwrap_or_default());
        // Waiting ones only if this host offers them now.
        let mounts = self.remount_where(|v| !v.waiting).into_iter().map(|(_, r)| r).collect();
        (mounts, changed)
    }

    /// The catalog changed: retry waiting views it now offers and desktop
    /// resources the host resolves on mount.
    pub fn remount_offered(&mut self) -> Vec<(u64, Request)> {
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
            let again = match &v.spec.slot {
                Some(slot) => self.views.get(&slot.parent).is_some_and(|p| {
                    // A waiting one only if its parent's tree (if it has one
                    // yet) shows it: else the host would end it again.
                    let shown = p.tree.as_ref().is_none_or(|t| shows_slot(&t.nodes, &v.spec, slot));
                    !p.waiting && (was || (v.waiting && shown))
                }),
                None => was || (v.waiting && offered(&self.catalog, v, self.policy)),
            };
            let generation = self.generation;
            let keep = self.policy.keep_across_reconnect;
            let Some(v) = self.views.get_mut(&id) else { continue };
            if again {
                v.waiting = false;
                v.generation = generation;
                v.remount(keep);
                requests.push((id, mount_request(id, v, self.policy.form_factor)));
            } else if was && v.spec.slot.is_some() {
                // Its parent didn't come back: it waits for it.
                v.waiting = true;
            }
        }
        requests
    }

    /// Hand the catalog over again with the next [`Mounts::take`] (a
    /// caller that dropped what it took).
    pub fn report_catalog(&mut self) {
        self.catalog_dirty = true;
    }

    /// Whether it changed.
    pub fn set_catalog(&mut self, catalog: proto::Catalog) -> bool {
        if *self.catalog == catalog {
            return false;
        }
        self.catalog = Arc::new(catalog);
        self.catalog_dirty = true;
        true
    }

    /// Whether the caller has anything new to take, and what to send the
    /// host (after a remount: the client's text, and the rows it holds when
    /// it keeps them).
    pub fn tree(
        &mut self,
        view: u64,
        rev: u64,
        plugin: String,
        nodes: Vec<proto::ViewNode>,
    ) -> (bool, Vec<Request>) {
        let Some(v) = self.views.get_mut(&view) else { return (false, Vec::new()) };
        // A tree means it's mounted, whatever was said before.
        v.waiting = false;
        for name in scene_names(&nodes) {
            if let Some(held) = self.scenes.get_mut(&(plugin.clone(), name.to_owned())) {
                held.used = true;
            }
        }
        let mut requests = v.merge_inputs(view, &nodes);
        for (list, keys) in v.prune_rows(&nodes) {
            self.released.push((view, list, keys));
        }
        if std::mem::take(&mut v.remounted) {
            // The host draws the rows the client holds afresh (and takes
            // their taps again).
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
        let before = v.tree.take().map(|t| t.nodes);
        let nodes = Arc::new(nodes);
        v.tree = Some(Tree { rev, plugin, nodes: nodes.clone() });
        self.dirty.insert(view);
        // Waiting panels in slots it shows now and didn't before.
        self.shown_again = (self.views.iter())
            .filter(|(_, c)| {
                c.waiting
                    && c.spec.slot.as_ref().is_some_and(|s| {
                        s.parent == view
                            && shows_slot(&nodes, &c.spec, s)
                            && !before.as_ref().is_some_and(|b| shows_slot(b, &c.spec, s))
                    })
            })
            .map(|(id, _)| *id)
            .collect();
        (true, requests)
    }

    /// The panels in slots `view`'s last tree shows and the one before
    /// didn't, that wait because the host ended them as not offered (its
    /// parent had stopped showing them), mount again. Call after
    /// [`Self::tree`]; send each request as `view`'s mount, as
    /// [`Self::remount_offered`]'s. One refused while its slot stays shown
    /// waits for a catalog that offers it.
    pub fn remount_shown(&mut self, view: u64) -> Vec<(u64, Request)> {
        let generation = self.generation;
        let keep = self.policy.keep_across_reconnect;
        let form_factor = self.policy.form_factor;
        let mut requests = Vec::new();
        for id in std::mem::take(&mut self.shown_again) {
            let Some(v) = self.views.get_mut(&id) else { continue };
            if !v.waiting || v.spec.slot.as_ref().is_none_or(|s| s.parent != view) {
                continue;
            }
            v.waiting = false;
            v.generation = generation;
            v.remount(keep);
            requests.push((id, mount_request(id, v, form_factor)));
        }
        requests
    }

    /// Rows of `view`'s list `list` arrived: whether the caller has
    /// anything new to take.
    pub fn rows(&mut self, view: u64, list: String, rows: Vec<proto::ListRow>) -> bool {
        let Some(v) = self.views.get_mut(&view) else { return false };
        let Some(tree) = &v.tree else { return false };
        let Some(items) = list_items(&tree.nodes, &list) else { return false };
        let plugin = tree.plugin.clone();
        let phone = self.policy.form_factor == proto::FormFactor::Phone;
        let mut any = false;
        for row in rows {
            v.asked.remove(&(list.clone(), row.key.clone()));
            // A key the list dropped meanwhile: nothing will show it.
            if !items.contains(&row.key) {
                continue;
            }
            for name in scene_names(&row.nodes) {
                if let Some(held) = self.scenes.get_mut(&(plugin.clone(), name.to_owned())) {
                    held.used = true;
                }
            }
            v.rows_dirty.entry(list.clone()).or_default().insert(row.key.clone());
            let replaced = v
                .rows
                .entry(list.clone())
                .or_default()
                .insert(row.key.clone(), Arc::new(row.nodes))
                .is_some();
            if phone {
                let order = v.row_order.entry(list.clone()).or_default();
                if replaced && let Some(pos) = order.iter().position(|k| k == &row.key) {
                    order.remove(pos);
                }
                order.push_back(row.key);
            }
            any = true;
        }
        if phone
            && let Some(held) = v.rows.get_mut(&list)
            && held.len() > MAX_PHONE_LIST_ROWS
        {
            let mut evicted = Vec::new();
            if let Some(order) = v.row_order.get_mut(&list) {
                while held.len() > MAX_PHONE_LIST_ROWS {
                    let Some(oldest) = order.pop_front() else { break };
                    if held.remove(&oldest).is_some() {
                        if let Some(dirty) = v.rows_dirty.get_mut(&list) {
                            dirty.remove(&oldest);
                        }
                        evicted.push(oldest);
                    }
                }
            }
            if !evicted.is_empty() {
                self.released.push((view, list, evicted));
            }
        }
        any
    }

    /// The view's plugin offers these commands now.
    pub fn set_commands(&mut self, view: u64, commands: Vec<proto::ViewCommand>) -> bool {
        let Some(v) = self.views.get_mut(&view) else { return false };
        if v.commands == commands {
            return false;
        }
        v.commands = commands;
        self.commands_dirty.insert(view);
        true
    }

    pub fn scene(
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
            if v.tree.as_ref().is_some_and(|t| scene_names(&t.nodes).any(|n| n == name)) {
                self.dirty.insert(*id);
                named = true;
            }
            for (list, rows) in &v.rows {
                for (key, nodes) in rows {
                    if scene_names(nodes).any(|n| n == name) {
                        v.rows_dirty.entry(list.clone()).or_default().insert(key.clone());
                        named = true;
                    }
                }
            }
        }
        self.scenes_dirty = true;
        let used =
            named || self.scenes.get(&(plugin.clone(), name.clone())).is_some_and(|h| h.used);
        self.scenes.insert((plugin, name), HeldScene { version, scene: Arc::new(scene), used });
        true
    }

    /// `not_offered`: the host doesn't offer it now, so it waits for a
    /// catalog that does ([`Mounts::remount_offered`]); else it's
    /// forgotten.
    pub fn view_gone(&mut self, view: u64, reason: String, not_offered: bool) -> bool {
        let gone = if not_offered {
            let Some(v) = self.views.get_mut(&view) else { return false };
            v.waiting = true;
            // Its tree and rows go; what the client typed stays for the next
            // mount.
            let gone = View {
                tree: v.tree.take(),
                rows: std::mem::take(&mut v.rows),
                ..View::forgotten()
            };
            v.row_order.clear();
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
        self.gone.push(Gone { view, reason, waiting: not_offered });
        true
    }

    /// Unpaired, or another host: every view goes (`reason` says why), with
    /// every scene and the catalog.
    pub fn forget(&mut self, reason: &str) {
        let views: Vec<u64> = self.views.keys().copied().collect();
        for view in views {
            self.view_gone(view, reason.to_owned(), false);
        }
        self.scenes.clear();
        self.emitted.clear();
        self.generation += 1;
        self.set_catalog(proto::Catalog::default());
    }

    // -----------------------------------------------------------------------
    // What the caller sees

    pub fn take(&mut self) -> Taken {
        if !self.is_dirty() {
            return Taken::default();
        }
        self.scenes_dirty = false;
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
                let v = self.views.get_mut(&id)?;
                let tree = v.tree.as_ref()?;
                let resets = (v.inputs.iter_mut())
                    .filter_map(|(id, i)| std::mem::take(&mut i.reset_new).then(|| id.clone()))
                    .collect();
                let versions =
                    versions_of(&self.scenes, &tree.plugin, &mut scene_names(&tree.nodes));
                Some(TakenTree {
                    view: id,
                    generation: v.generation,
                    rev: tree.rev,
                    plugin: tree.plugin.clone(),
                    nodes: tree.nodes.clone(),
                    versions,
                    inputs: v.inputs.iter().map(|(id, i)| (id.clone(), i.text.clone())).collect(),
                    resets,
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
                    let mut names = picked.iter().flat_map(|(_, n)| scene_names(n));
                    versions_of(&self.scenes, &tree.plugin, &mut names)
                };
                rows.push(TakenRows {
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
            .filter_map(|id| Some((id, self.views.get(&id)?.commands.clone())))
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
            let id = (key.0.clone(), key.1.clone(), held.version);
            if !self.emitted.contains(&id) {
                scenes.push(TakenScene {
                    plugin: key.0.clone(),
                    name: key.1.clone(),
                    version: held.version,
                    scene: held.scene.clone(),
                });
            }
            emitted.insert(id);
        }
        self.emitted = emitted;
        Taken {
            trees,
            rows,
            commands,
            gone: std::mem::take(&mut self.gone),
            scenes,
            catalog: std::mem::take(&mut self.catalog_dirty).then(|| self.catalog.clone()),
            released: std::mem::take(&mut self.released),
        }
    }

    /// How many scenes it holds.
    pub fn held_scenes(&self) -> usize {
        self.scenes.len()
    }
}

impl View {
    /// The scene names its tree and rows show.
    fn scene_names(&self) -> impl Iterator<Item = &str> {
        let tree = self.tree.iter().flat_map(|t| scene_names(&t.nodes));
        let rows = self.rows.values().flat_map(HashMap::values).flat_map(|n| scene_names(n));
        tree.chain(rows)
    }

    /// An empty view to move what's gone out into.
    fn forgotten() -> View {
        View {
            spec: MountSpec::default(),
            waiting: false,
            generation: 0,
            tree: None,
            inputs: HashMap::new(),
            rows: HashMap::new(),
            row_order: HashMap::new(),
            asked: HashSet::new(),
            rows_dirty: BTreeMap::new(),
            commands: Vec::new(),
            remounted: false,
        }
    }

    /// It's being mounted again: the host starts it afresh. `keep`: its
    /// rows and commands stay, to ask for again; else they go.
    fn remount(&mut self, keep: bool) {
        self.remounted = true;
        self.asked.clear();
        if !keep {
            self.rows.clear();
            self.row_order.clear();
            self.rows_dirty.clear();
            self.commands.clear();
        }
        for input in self.inputs.values_mut() {
            // The host counts its resets afresh too.
            input.reset = 0;
        }
    }

    /// Merge a new tree's inputs into the client's (see "Text inputs" in
    /// `docs/design/phone-plugin-views.md`): the plugin setting the text
    /// wins, then the client's while focused or while its last edit isn't
    /// in the tree, then the tree's. Returns the edits to send again: after
    /// a remount, text the host doesn't have (the same input of the same
    /// mount, so a draft never moves to another field).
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
                local.reset_new = true;
                local.text.clone_from(value);
            } else if self.remounted && local.text != *value {
                // The host lost it with the old connection.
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

    /// Forget rows of keys the tree's lists don't have; returns them.
    fn prune_rows(&mut self, nodes: &[proto::ViewNode]) -> Vec<(String, Vec<String>)> {
        let mut gone = Vec::new();
        self.rows.retain(|list, rows| {
            let items: HashSet<&String> =
                list_items(nodes, list).map(|i| i.iter().collect()).unwrap_or_default();
            let dropped: Vec<String> =
                rows.keys().filter(|key| !items.contains(key)).cloned().collect();
            if !dropped.is_empty() {
                rows.retain(|key, _| items.contains(key));
                gone.push((list.clone(), dropped));
            }
            !rows.is_empty()
        });
        self.asked.retain(|(list, key)| list_items(nodes, list).is_some_and(|i| i.contains(key)));
        let rows = &self.rows;
        self.row_order.retain(|list, order| {
            order.retain(|key| rows.get(list).is_some_and(|r| r.contains_key(key)));
            !order.is_empty()
        });
        self.rows_dirty.retain(|list, keys| {
            keys.retain(|key| rows.get(list).is_some_and(|r| r.contains_key(key)));
            !keys.is_empty()
        });
        gone
    }
}

/// The names of the vector scenes a tree (or row) draws.
pub fn scene_names(nodes: &[proto::ViewNode]) -> impl Iterator<Item = &str> {
    nodes.iter().filter_map(|n| match &n.kind {
        proto::view::NodeKind::Vector(name) => Some(name.as_str()),
        _ => None,
    })
}

/// The ids of a tree's text inputs (those an older host sends included).
fn input_ids(nodes: &[proto::ViewNode]) -> impl Iterator<Item = &str> {
    nodes.iter().filter_map(|n| match &n.kind {
        proto::view::NodeKind::TextInput { id, value: Some(_), .. } => Some(id.as_str()),
        _ => None,
    })
}

/// The keys of the tree's list `list`, if it has one the host sends rows of.
fn list_items<'a>(nodes: &'a [proto::ViewNode], list: &str) -> Option<&'a Vec<String>> {
    nodes.iter().find_map(|n| match &n.kind {
        proto::view::NodeKind::List { id, items, rows: true, .. } if id == list => Some(items),
        _ => None,
    })
}

/// `Request::ListRows` for `keys`, in pieces the host takes.
fn rows_requests(view: u64, list: &str, keys: Vec<String>) -> Vec<Request> {
    keys.chunks(proto::MAX_ROWS_ASKED)
        .map(|keys| Request::ListRows { view, list: list.to_owned(), keys: keys.to_vec() })
        .collect()
}

/// Whether to retry a waiting view. The computer catalog lists panels and
/// launchers. Other desktop references, such as files, may be available
/// as soon as a plugin for that kind loads.
fn offered(catalog: &proto::Catalog, v: &View, policy: Policy) -> bool {
    let (show, project) = (&v.spec.show, v.spec.project.as_deref());
    match policy.form_factor {
        proto::FormFactor::Desktop => {
            catalog.offers_desktop(show, project)
                || catalog.offers_entry(show, project)
                || (!show.starts_with("panel:") && !proto::view::is_launcher(show))
        }
        _ => catalog.offers(show, project, v.spec.thread.as_deref()),
    }
}

/// A size from the caller's layout, as the host can read it: JSON has no
/// NaN.
fn finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn mount_request(view: u64, v: &View, form_factor: proto::FormFactor) -> Request {
    Request::MountView {
        view,
        show: v.spec.show.clone(),
        props: v.spec.props.clone(),
        width: v.spec.width,
        height: v.spec.height,
        form_factor,
        project: v.spec.project.clone(),
        thread: v.spec.thread.clone(),
        slot: v.spec.slot.clone(),
    }
}

#[cfg(test)]
#[path = "mounts_tests.rs"]
mod tests;

/// Whether `nodes` show the panel `spec` in its slot `slot`: its id,
/// panel and props.
fn shows_slot(nodes: &[proto::ViewNode], spec: &MountSpec, slot: &proto::SlotOf) -> bool {
    nodes.iter().any(|n| {
        matches!(&n.kind, proto::view::NodeKind::Slot { show, id, props }
            if *id == slot.id && *show == spec.show
                && props.as_deref().unwrap_or_default() == spec.props)
    })
}
