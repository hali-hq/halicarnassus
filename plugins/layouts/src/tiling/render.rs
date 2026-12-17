//! Drawing the panes: tiles, headers, tab strips, menus.

use super::*;

/// O(1) lookup index over a fetched catalog slice, shared across a render.
#[derive(Default)]
pub struct CatalogIndex<'a> {
    pub items: &'a [CatalogItem],
    by_ref: HashMap<&'a str, &'a CatalogItem>,
}

impl<'a> CatalogIndex<'a> {
    pub fn new(items: &'a [CatalogItem]) -> Self {
        let mut by_ref = HashMap::with_capacity(items.len());
        for item in items {
            by_ref.entry(item.entry.reference.as_str()).or_insert(item);
        }
        Self { items, by_ref }
    }

    pub fn get(&self, reference: &str) -> Option<&'a CatalogItem> {
        self.by_ref.get(reference).copied()
    }
}

#[cfg(test)]
pub(super) static EMPTY_CATALOG: std::sync::LazyLock<CatalogIndex<'static>> =
    std::sync::LazyLock::new(CatalogIndex::default);

pub(super) struct Ctx<'a> {
    /// Everything a pane can show (threads first, most recent first), indexed
    /// by reference for O(1) title/status/icon lookup.
    pub(super) catalog: &'a CatalogIndex<'a>,
    /// Where the user went lately (`host::recent`) and the active thread
    /// (`thread:<id>`), which pickers list first. Fetched when a picker is
    /// drawn, not on every render.
    pub(super) recent: OnceCell<Vec<String>>,
    pub(super) active: OnceCell<Option<String>>,
    /// Every thread (`host::threads`), for when each was last active; also
    /// fetched when a picker is drawn.
    pub(super) threads: OnceCell<Vec<ThreadSummary>>,
    /// Shared activity batch from `Layouts::render` when available, so tiling
    /// and the workspace bar fetch `thread_activity` only once per render.
    pub(super) shared_activity: Option<&'a HashMap<String, host::ThreadState>>,
    /// What the threads the panes show are doing, by id
    /// (`host::thread_activity`, local and remote alike): read once, when
    /// a status is first drawn and `shared_activity` was not supplied.
    pub(super) activity: OnceCell<HashMap<String, host::ThreadState>>,
    /// The projects (`host::projects`), when a picker asks where "New
    /// thread" goes.
    pub(super) projects: OnceCell<Vec<Project>>,
    /// Current time (`host::now`), also fetched when a picker is drawn.
    pub(super) now: OnceCell<u64>,
    /// The paired computers, read when a remote pane's chip is first drawn
    /// (`hal_sdk::remote::Computers`), not once per chip.
    pub(super) computers: OnceCell<hal_sdk::remote::Computers>,
    pub(super) computer_titles: OnceCell<ComputerTitles>,
    /// The paired computer this workspace is tagged with (its server's id),
    /// as the tag says: whether it's still paired is checked when a mark is
    /// drawn ([`Ctx::own_computer`]).
    pub(super) own: Option<String>,
    /// The reference previewed by a drag, which may not be open yet.
    pub(super) incoming_reference: Option<String>,
    /// What the panes show, in every workspace (see
    /// [`Tiling::open_references`]).
    pub(super) open: Vec<String>,
    pub(super) panes: usize,
    pub(super) focused: u32,
    /// The pane under the ghost's glass while choosing where it goes: the
    /// new one (drawn as the ghost alone) or the one being moved.
    pub(super) ghost: Option<u32>,
    /// Each pane's width in px, as the window is now (none before the
    /// layout knows its own width).
    pub(super) widths: Vec<(u32, f32)>,
    /// The id of the focused pane's island ([`island_id`]), while it glows.
    pub(super) glow: Option<String>,
    /// Focus mode: no pane header, so the tab strip asks "Close this pane?".
    pub(super) bare: bool,
    /// ⌃ is held: the panes ⌃-digit goes to, in order, each showing its
    /// digit. Empty otherwise.
    pub(super) numbered: Vec<u32>,
    /// The workspace's id, which names its panes' nodes (`GLIDE_PREFIX`).
    pub(super) workspace: u32,
    /// What's being dragged (see `drag`): the panes are drawn as the drop
    /// would leave it, and take no drops themselves (the zones over them
    /// do). Their tab strips still take a tab.
    pub(super) dragging: Option<Source>,
}

impl Ctx<'_> {
    /// Pane `id`'s width in px, once the layout has measured it.
    pub(super) fn width(&self, id: u32) -> Option<f32> {
        self.widths.iter().find_map(|(p, w)| (*p == id).then_some(*w))
    }

    /// Whether pane `id` is too narrow for its split buttons: then its header
    /// keeps only the title (as much as fits) and ✕.
    pub(super) fn cramped(&self, id: u32) -> bool {
        self.widths.iter().any(|(p, w)| *p == id && *w < CRAMPED_BELOW)
    }

    /// Whether pane `id` is so narrow that its header keeps only a sliver of
    /// padding, to leave room for the title and ✕.
    pub(super) fn sliver(&self, id: u32) -> bool {
        self.widths.iter().any(|(p, w)| *p == id && *w < SLIVER_BELOW)
    }

    pub(super) fn recent(&self) -> &[String] {
        self.recent.get_or_init(host::recent)
    }

    pub(super) fn active(&self) -> Option<&str> {
        self.active.get_or_init(active_ref).as_deref()
    }

    pub(super) fn now(&self) -> u64 {
        *self.now.get_or_init(host::now)
    }

    pub(super) fn threads(&self) -> &[ThreadSummary] {
        self.threads.get_or_init(host::threads)
    }

    /// What thread `id` is doing, if the panes show it (see
    /// [`Ctx::activity`]).
    pub(super) fn activity_of(&self, id: &str) -> Option<&host::ThreadState> {
        if let Some(shared) = self.shared_activity {
            return shared.get(id);
        }
        self.activity
            .get_or_init(|| {
                let ids: std::collections::BTreeSet<&str> = (self.open.iter())
                    .chain(self.incoming_reference.as_ref())
                    .filter_map(|show| show.strip_prefix("thread:"))
                    .collect();
                thread_activity(ids)
            })
            .get(id)
    }

    /// What `show` is doing, as a tab or a pane's header shows it (see
    /// [`Statuses::status`]).
    pub(super) fn status(&self, show: &str) -> Option<EntryStatus> {
        match show.strip_prefix("thread:") {
            Some(id) => Statuses::visible(self.activity_of(id).and_then(|a| a.status.clone())),
            None => Statuses::catalog_status(self.catalog, show),
        }
    }

    /// A tab's mark for `status`, [`Ctx::status`]'s for what it shows. A
    /// thread that finished a turn you haven't seen gets its subthreads'
    /// mark beside the check: working ones before a `Done` status, the
    /// check after a waiting subthread's. Returns how many marks it holds.
    pub(super) fn tab_marks(&self, show: &str, status: &EntryStatus) -> (El, usize) {
        let mark = div().text_color(status.color()).child(status_mark(status));
        let Some(activity) = show.strip_prefix("thread:").and_then(|id| self.activity_of(id))
        else {
            return (mark, 1);
        };
        let pair = |first: El, second: El| {
            let both = div().flex_none().flex_row().items_center().gap(2.);
            (both.child(first).child(second), 2)
        };
        match status.kind {
            StatusKind::Done => match activity.rollup().mark() {
                Some(other) => pair(other, mark),
                None => (mark, 1),
            },
            kind if waits(kind) && activity.idle_unseen => pair(mark, thread_done_mark()),
            _ => (mark, 1),
        }
    }

    pub(super) fn projects(&self) -> &[Project] {
        self.projects.get_or_init(host::projects)
    }

    pub(super) fn title(&self, reference: &str) -> String {
        title_of_with_panel(self.catalog, reference, |show| {
            self.computer_titles
                .get_or_init(|| {
                    ComputerTitles::read(
                        self.open
                            .iter()
                            .map(String::as_str)
                            .chain(self.incoming_reference.as_deref()),
                    )
                })
                .get(show)
        })
    }
}

/// What the references panes show are doing: a thread's from the host's
/// activity (this Mac's or a paired computer's, `host::thread_activity`),
/// anything else's from the catalog. Read once for every reference drawn
/// together.
pub struct Statuses<'a> {
    catalog: &'a CatalogIndex<'a>,
    activity: &'a HashMap<String, host::ThreadState>,
}

impl<'a> Statuses<'a> {
    /// Reuse a pre-fetched catalog index and activity map across a render.
    pub fn from_shared(
        catalog: &'a CatalogIndex<'a>,
        activity: &'a HashMap<String, host::ThreadState>,
    ) -> Self {
        Statuses { catalog, activity }
    }

    /// What `show` is doing. Never an `Info` dot.
    pub fn status(&self, show: &str) -> Option<EntryStatus> {
        match show.strip_prefix("thread:") {
            Some(id) => Self::visible(self.activity.get(id).and_then(|a| a.status.clone())),
            None => Self::catalog_status(self.catalog, show),
        }
    }

    fn catalog_status(catalog: &CatalogIndex<'_>, show: &str) -> Option<EntryStatus> {
        let item = catalog.get(show)?;
        Self::visible(item.entry.status.clone())
    }

    fn visible(status: Option<EntryStatus>) -> Option<EntryStatus> {
        status.filter(|s| s.kind != StatusKind::Info)
    }
}

/// Room (px) to reserve for the mounted conversation header beside the pane's
/// title. When the header draws a mark (`mark`: a paired computer's, or this
/// device's in a workspace about another computer) this includes it, so the
/// title truncates instead of pushing the drawer icon off the right edge.
fn header_controls_min_w(
    mark: Mark<'_>,
    cx: &Ctx,
    pane_w: Option<f32>,
    tools_w: f32,
    finished: bool,
) -> f32 {
    let marked = match mark {
        Mark::None => false,
        Mark::ThisDevice => true,
        Mark::Computer(server) => cx.computers().server(server).is_some(),
    };
    remote_header_min_w(marked, pane_w, tools_w, finished)
}

fn remote_header_min_w(paired: bool, pane_w: Option<f32>, tools_w: f32, finished: bool) -> f32 {
    if !paired {
        return CONVERSATION_CONTROLS_MIN_W;
    }
    let desired = CONVERSATION_CONTROLS_MIN_W + hal_sdk::remote::COMPUTER_MARK_SIZE + 8.;
    let Some(pane_w) = pane_w else {
        return desired;
    };
    let finished_w = if finished { 88. } else { 0. };
    // Keep room for left/right padding, gap, right-side pane tools, optional
    // Finished pill, and at least 60px for the truncated title.
    let chrome_w = 16. + 8. + 12. + tools_w + finished_w + 60.;
    desired.min((pane_w - chrome_w).max(CONVERSATION_CONTROLS_MIN_W))
}

/// Padding, close button, gaps, computer mark and room for a readable tab title.
const REMOTE_TAB_MIN_W: f32 = 126.;

/// A status that waits on the user (for a thread: its own wait, or an idle
/// one's subthread's).
fn waits(kind: StatusKind) -> bool {
    matches!(kind, StatusKind::Attention | StatusKind::Question | StatusKind::Decision)
}

/// Whether a conversation's pane header says it finished a turn you haven't
/// seen, given its catalog status `kind`: when that's `Done`, or when a
/// subthread's wait hides that, if `idle_unseen` (`thread-state.idle-unseen`).
pub(super) fn header_finished(
    kind: Option<StatusKind>,
    idle_unseen: impl FnOnce() -> bool,
) -> bool {
    match kind {
        Some(StatusKind::Done) => true,
        Some(kind) if waits(kind) => idle_unseen(),
        _ => false,
    }
}

/// What a pane showing `reference` is called: its catalog title, else (for a
/// remote thread, which isn't in the local catalog) its remote thread title,
/// else something readable from the reference (never a bare id like "term-2").
pub fn title_of(catalog: &CatalogIndex<'_>, reference: &str) -> String {
    title_of_with_panel(catalog, reference, |show| {
        host::computer_titles(&[show.to_owned()]).into_iter().next().flatten()
    })
}

/// One batch of titles for the remote references drawn together.
pub(super) struct ComputerTitles(std::collections::HashMap<String, String>);

impl ComputerTitles {
    pub(super) fn read<'a>(references: impl IntoIterator<Item = &'a str>) -> Self {
        let remote: Vec<_> = references
            .into_iter()
            .filter(|r| hal_sdk::remote::computer_reference(r).is_some())
            .map(str::to_owned)
            .collect();
        if remote.is_empty() {
            return Self(Default::default());
        }
        let titles = host::computer_titles(&remote);
        Self(remote.into_iter().zip(titles).filter_map(|(r, title)| Some((r, title?))).collect())
    }

    pub(super) fn get(&self, show: &str) -> Option<String> {
        self.0.get(show).cloned()
    }
}

pub(super) fn title_of_with_panel(
    catalog: &CatalogIndex<'_>,
    reference: &str,
    computer_title: impl FnOnce(&str) -> Option<String>,
) -> String {
    if hal_sdk::remote::computer_reference(reference).is_some() {
        return computer_title(reference).unwrap_or_else(|| "Remote pane".into());
    }
    title_of_with(catalog, reference, |id| {
        host::thread(id).map(|info| info.title.unwrap_or_else(|| "New thread".into()))
    })
}

/// Pure core for local references and remote conversations.
pub(super) fn title_of_with(
    catalog: &CatalogIndex<'_>,
    reference: &str,
    remote_title: impl FnOnce(&str) -> Option<String>,
) -> String {
    if reference.is_empty() {
        return "New pane".into();
    }
    if let Some(item) = catalog.get(reference) {
        return item.entry.title.clone();
    }
    let Some(r) = Ref::parse(reference) else { return reference.to_owned() };
    let last = || r.id.rsplit('/').find(|s| !s.is_empty()).unwrap_or(&r.id).to_owned();
    match r.kind.as_str() {
        Ref::FILE | Ref::PANEL => last(),
        Ref::TERMINAL => "Terminal".into(),
        Ref::THREAD if hal_sdk::is_remote(&r.id) => {
            remote_title(&r.id).unwrap_or_else(|| "Conversation".into())
        }
        Ref::THREAD => "Conversation".into(),
        // A plugin's own kind ("me.todo"): its last part.
        kind => kind.rsplit('.').next().unwrap_or(kind).to_owned(),
    }
}

/// Which mark a pane, tab or picker row showing `reference` gets in a
/// workspace whose own computer is `own` (the paired computer it's tagged
/// with, if any: [`hal_sdk::remote::tagged_server`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark<'a> {
    None,
    /// On this device, in a workspace about another computer.
    ThisDevice,
    /// On paired computer `server` (its id), not the workspace's own.
    Computer(&'a str),
}

/// [`Mark`] for `reference`: none on the workspace's own computer; this
/// device's on what's local there (but the sidebar, which is part of the
/// window, and an empty pane); any other computer's its own.
pub(super) fn mark_of<'a>(reference: &'a str, own: Option<&str>) -> Mark<'a> {
    match hal_sdk::remote::pane_server(reference) {
        Some(server) if Some(server) == own => Mark::None,
        Some(server) => Mark::Computer(server),
        None if own.is_some() && !reference.is_empty() && reference != SIDEBAR => Mark::ThisDevice,
        None => Mark::None,
    }
}

impl Ctx<'_> {
    pub(super) fn computers(&self) -> &hal_sdk::remote::Computers {
        self.computers.get_or_init(hal_sdk::remote::Computers::read)
    }

    /// The workspace's own computer, while it's paired: a forgotten
    /// computer's tag puts every mark back.
    pub(super) fn own_computer(&self) -> Option<&str> {
        let own = self.own.as_deref()?;
        self.computers().is_paired(own).then_some(own)
    }

    /// [`mark_of`] `reference` here.
    pub(super) fn mark<'a>(&self, reference: &'a str) -> Mark<'a> {
        // Untagged and local: nothing to read.
        if self.own.is_none() && hal_sdk::remote::pane_server(reference).is_none() {
            return Mark::None;
        }
        mark_of(reference, self.own_computer())
    }

    /// The mark `reference` gets here ([`mark_of`]): its computer's if it's
    /// another paired one's, this device's if it's local in a workspace about
    /// another computer, else none.
    pub(super) fn computer_mark(&self, reference: &str) -> Option<El> {
        match self.mark(reference) {
            Mark::None => None,
            Mark::ThisDevice => Some(hal_sdk::remote::this_device_mark()),
            Mark::Computer(server) => self.computers().mark(server),
        }
    }

    /// A reference dragged in from elsewhere is showing where it would go:
    /// the drop zones take it, not the panes as they move.
    fn previewing_reference(&self) -> bool {
        self.dragging == Some(Source::Reference)
    }
}

impl Tiling {
    /// The layout, `width` × `height` px (0 until it's known), and how
    /// dragging each pane and tab looks (see [`Tiling::drag_cards`]).
    /// The reference currently being dragged in from elsewhere, if any.
    pub fn incoming_reference(&self) -> Option<&str> {
        self.ref_hover.as_ref().map(|drag| drag.reference.as_str())
    }

    /// `titlebar`: its top row doubles as the window's title bar (nothing
    /// is drawn above it). `numbered`: ⌃ is held, so each pane shows the
    /// digit that goes to it. `workspace`: the id of the workspace it is.
    #[expect(
        clippy::too_many_lines,
        reason = "layout render orchestration across ghost, drag, focus-mode, and resize overlays"
    )]
    pub fn render(
        &self,
        (width, height): (f32, f32),
        titlebar: bool,
        numbered: bool,
        workspace: u32,
        catalog: &CatalogIndex<'_>,
        shared_activity: Option<&HashMap<String, host::ThreadState>>,
    ) -> (El, Vec<DragCard>, Option<Vec<ThreadSummary>>) {
        // The accent marks where ⌘D and ⌘W go.
        let mut cx = Ctx {
            catalog,
            recent: OnceCell::new(),
            active: OnceCell::new(),
            threads: OnceCell::new(),
            shared_activity,
            activity: OnceCell::new(),
            projects: OnceCell::new(),
            now: OnceCell::new(),
            computers: OnceCell::new(),
            computer_titles: OnceCell::new(),
            own: self.tagged_server(),
            incoming_reference: self.ref_hover.as_ref().map(|drag| drag.reference.clone()),
            open: self.open_references(),
            panes: self.pane_count(),
            focused: self.command_pane(),
            ghost: None,
            widths: Vec::new(),
            glow: None,
            bare: false,
            numbered: Vec::new(),
            dragging: None,
            workspace,
        };
        let cards_h =
            if self.minimised.is_empty() { height } else { (height - MINIMISED_BAR_H).max(0.) };
        let cards = self.drag_cards(&cx, width, cards_h);
        if self.ghost.is_none()
            && let Some(pane) = self.focus_mode_pane().and_then(|id| self.root.pane(id))
        {
            let el = self.focus_mode_view(pane, width, &mut cx);
            return (el, cards, cx.threads.into_inner());
        }
        // Choosing where a pane goes: the panes as Enter would leave them,
        // with the ghost's glass on that pane.
        let chosen = self.chosen();
        // Dragging a pane by its header, or a tab: the panes as the drop
        // would leave them, under static drop zones laid out like `root`.
        let dragged = if chosen.is_none() { self.dragged() } else { None };
        // A thread dragged in from elsewhere, anywhere over the panes: the
        // zones take it the whole time, its header included, whether or not
        // anything is previewed. The panes moving under it (a preview, or
        // gliding back as it goes over a header) never take it, so the
        // split preview and the header's tab can't take turns.
        let referencing = chosen.is_none() && self.drag.is_none() && self.ref_hover.is_some();
        let zones = if referencing {
            Some(self.reference_zones(&self.root, titlebar))
        } else {
            dragged
                .as_ref()
                .zip(self.shown_drag())
                .and_then(|(_, d)| self.drag_zones(d.source, titlebar))
        };
        let tree = match (&chosen, &dragged) {
            (Some(chosen), _) => {
                cx.ghost = Some(chosen.pane);
                &chosen.tree
            }
            (None, Some(dragged)) => {
                cx.ghost = dragged.glass;
                cx.dragging = self.shown_drag().map(|d| d.source);
                &dragged.tree
            }
            (None, None) => {
                if referencing {
                    cx.dragging = Some(Source::Reference);
                }
                &self.root
            }
        };
        // One pane has nothing to choose between.
        if numbered && cx.ghost.is_none() && cx.dragging.is_none() {
            cx.numbered = self.numbered();
            if cx.numbered.len() < 2 {
                cx.numbered.clear();
            }
        }
        if width > 0. {
            cx.widths = tree
                .rects()
                .into_iter()
                .map(|(id, [x0, _, x1, _])| (id, (x1 - x0) * width))
                .collect();
        }
        // The directional focus rim tracks the ghost slot (new pane), the
        // lifted moving pane, or the dragged preview slot; otherwise the
        // focused pane when there are multiple.
        if let Some(ghost_id) = cx.ghost {
            let new_slot =
                self.moving.is_none() && self.incoming.is_none() && cx.dragging.is_none();
            cx.glow = Some(if new_slot {
                GHOST_GLASS.to_owned()
            } else {
                island_id(cx.workspace, ghost_id)
            });
        } else if cx.panes > 1 && cx.dragging.is_none() {
            cx.glow = Some(island_id(cx.workspace, cx.focused));
        }
        // Resize mode: not over the ghost's preview, whose splits aren't `root`'s.
        let resizing =
            if chosen.is_none() && cx.dragging.is_none() { self.resize_overlay() } else { None };
        let ghost_hud = chosen.is_some().then(|| {
            Self::ghost_hud_pill(
                self.ghost_title(),
                self.moving.is_some() || self.incoming.is_some(),
            )
        });
        // Half the gap around the layout, and half around each pane. The
        // directional focus rim goes after the panes so it paints cleanly over
        // the focused island's perimeter.
        let tiles = div()
            .relative()
            .p(ISLAND_GAP / 2.)
            .child(self.tile(tree, titlebar, true, &cx))
            .when_some(cx.glow.as_ref(), |d, at| d.child(focus_rim(at)))
            .when_some(ghost_hud, |d, hud| d.child(hud))
            .when_some(resizing, |d, overlay| d.child(overlay))
            .when_some(zones, |d, zones| {
                d.child(div().absolute().inset(0.).p(ISLAND_GAP / 2.).child(zones))
            });
        let el = if self.minimised.is_empty() {
            tiles.size_full()
        } else {
            div()
                .size_full()
                .flex_col()
                .child(tiles.flex_1().min_h_0().w_full())
                .child(self.minimised_bar(&cx))
        };
        (el, cards, cx.threads.into_inner())
    }

    /// `top`/`left`: the tile touches the window's top edge / left edge.
    pub(super) fn tile(&self, tile: &Tile, top: bool, left: bool, cx: &Ctx) -> El {
        match tile {
            Tile::Pane(pane) => self.pane(pane, top, left, cx),
            Tile::Split { id, axis, sizes, children } => {
                split(format!("tile-{id}"), *axis, sizes.clone()).min_size(MIN_PANE).children(
                    children.iter().enumerate().map(|(ix, child)| {
                        let (top, left) = match axis {
                            Axis::Horizontal => (top, left && ix == 0),
                            Axis::Vertical => (top && ix == 0, left),
                        };
                        self.tile(child, top, left, cx)
                    }),
                )
            }
        }
    }

    pub(super) fn pane(&self, pane: &Pane, top: bool, left: bool, cx: &Ctx) -> El {
        let id = pane.id;
        let ghost = cx.ghost == Some(id);
        if ghost && self.moving.is_none() && self.incoming.is_none() && cx.dragging.is_none() {
            // The new pane: recessed illuminated cavity until Enter.
            return Self::ghost_new(self.ghost_title()).size_full();
        }
        let sidebarish = pane.show == SIDEBAR;
        let lit = cx.panes > 1 && cx.focused == id && cx.ghost.is_none();
        let frame = Color::from("border");
        let el = div()
            .id(island_id(cx.workspace, id))
            .size_full()
            .flex_col()
            .relative()
            .rounded(ISLAND_RADIUS)
            .border_1()
            .border_color(frame.clone())
            .overflow_hidden()
            .when(sidebarish, |d| d.bg("sidebar-bg"))
            // Painted behind the header: it comes before the header and body,
            // so those carry their own ids — otherwise focusing the pane on
            // mouse-down would shift their sibling indices and GPUI would
            // drop the click on mouse-up.
            .when(lit, |d| d.child(top_radial_sheen(faded("accent", 0.12), 200.)))
            // While a pane is dragged, the zones over the panes take it.
            .when(cx.dragging.is_none(), |d| d.drop_target(action("tile-drop", id)))
            // While a reference dragged in shows where it goes, the zones
            // over the panes take it (see `reference_zones`).
            .when(!cx.previewing_reference(), |d| d.reference_drop_target(action("tile-drop", id)))
            // With tabs, their strip is the top row (the title bar's, in the
            // top row of panes) and the header sits under it.
            .when(pane.tab_count() > 1, |d| {
                // A pane along the window's top touches its right edge too.
                let right = if top && left { title_row_right(0.) } else { 0. };
                d.child(self.tab_strip(pane, top, left, right, cx))
            })
            .child(self.header(pane, top && pane.tab_count() < 2, left, cx))
            .children(self.unsaved_card(id))
            .child({
                // Tell what it shows that it's in an island, so it can
                // frame its insides to match (the conversation's drawer, a
                // card). A thread is told which pane it's in too, as its
                // header is, so they pair up. Only a thread: the sidebar
                // keeps one slot everywhere (`slot_of`), and a view is kept
                // only while its props stay the same, but its pane's id
                // changes as it's hidden and shown and between workspaces.
                // An empty pane mounts our picker panel so pressing anywhere
                // inside it focuses the pane on mouse-down via `focus_view`,
                // matching every other pane.
                let id = pane.id.to_string();
                let (reference, props) = if pane.show.is_empty() {
                    (Ref::panel(PICKER).as_string(), props(&[("pane", &id)]))
                } else if pane.show.starts_with("thread:") {
                    (pane.show.clone(), props(&[("chrome", "islands"), ("pane", &id)]))
                } else if pane.show == SIDEBAR {
                    // The sidebar's New thread and Open folder are in its
                    // header here (`SIDEBAR_HEADER`), so the list leaves its
                    // own out.
                    (pane.show.clone(), props(&[("chrome", "islands"), ("header", "layout")]))
                } else {
                    (pane.show.clone(), props(&[("chrome", "islands")]))
                };
                div().id("body").flex_1().min_h_0().child(mount(reference, slot_of(pane), props))
            })
            // The pane being moved (or carried in, or dragged), in its new
            // place with the directional highlight wash.
            .when(ghost, |d| {
                if cx.dragging.is_some() {
                    d.child(Self::drag_glass())
                } else {
                    d.child(Self::ghost_move_overlay())
                }
            })
            .when_some(cx.numbered.iter().position(|p| *p == id), |d, n| {
                d.child(number_badge(n, cx.focused == id))
            })
            .when(fills(&pane.show), |d| d.children(corners(&frame)));
        div()
            .id(format!("{GLIDE_PREFIX}{}-{id}", cx.workspace))
            .size_full()
            .p(ISLAND_GAP / 2.)
            .child(el)
    }

    /// A pane's tabs: click one to show it, right-click for its menu (its
    /// name), middle-click to close it, drag to reorder, drop something on the strip (or the header
    /// under it) for a new tab.
    /// Each says what's going on in it.
    /// `right`: room it leaves at its right for the window's buttons (off
    /// the Mac, along the window's top).
    pub(super) fn tab_strip(&self, pane: &Pane, top: bool, left: bool, right: f32, cx: &Ctx) -> El {
        let id = pane.id;
        let height = TAB_STRIP_H;
        let strip = div()
            .h(height)
            .flex_none()
            .flex_row()
            .items_center()
            .gap(2.)
            .pl(if top && left { title_row_left(TAB_STRIP_INSET) } else { TAB_STRIP_INSET })
            .pr(TAB_STRIP_INSET + right)
            // No line under it, and no fill over the frame's corners.
            .overflow_hidden()
            .when(top, |d| d.window_drag())
            .when(!cx.previewing_reference(), |d| d.reference_drop_target(action("tab-strip", id)));
        let mut tabs = div()
            .id(tab_strip_scroll_id(id))
            .flex_row()
            .items_center()
            .gap(2.)
            // Leave room for a computer mark's corner dot at larger text sizes.
            .py(2.)
            .min_w_0()
            .shrink(1.)
            .scroll_x();
        let menu = self.tab_menu_target();
        let landing = self.landing_tab(pane);
        // Every tab on one other computer: the pane's title names it once,
        // and the tabs keep their room for their titles.
        let shows = pane.tab_shows();
        let tab_count = shows.len();
        let one_computer = shows
            .first()
            .map(|s| cx.mark(s))
            .is_some_and(|first| first != Mark::None && shows.iter().all(|s| cx.mark(s) == first));
        // Floor width estimate for overflow detection: errs toward showing the
        // overflow button (status marks reserve +16 px) rather than hiding it
        // when tabs clip.
        let mut needed_tabs_w = 2. * tab_count.saturating_sub(1) as f32;
        for (ix, (show, name)) in shows.into_iter().zip(pane.tab_names()).enumerate() {
            let current = ix == pane.current_tab();
            let shown = cx.title(show);
            // A name the user gave it; the tooltip still says what it shows.
            let base_tooltip = match name {
                Some(name) => format!("{name} — {shown}"),
                None => shown.clone(),
            };
            let title = name.map_or_else(|| shown.clone(), str::to_owned);
            let tooltip = if ix < TAB_NUMBERS {
                format!(
                    "{base_tooltip}  {}",
                    hal_sdk::util::pretty_keys(&format!("cmd-{}", (ix + 1) % TAB_NUMBERS))
                )
            } else {
                base_tooltip
            };
            // Tabs on one computer share the mark in the pane header.
            let chip = if one_computer { None } else { cx.computer_mark(show) };
            let min_w = if chip.is_some() { REMOTE_TAB_MIN_W } else { LOCAL_TAB_MIN_W };
            // The shown tab too, so a tab doesn't change width as it's picked.
            let status = cx.status(show);
            let marks = status.as_ref().map(|status| cx.tab_marks(show, status));
            needed_tabs_w += min_w + marks.as_ref().map_or(0., |(_, n)| 16. * *n as f32);
            tabs = tabs.child(
                div()
                    .relative()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    // Let the tab grow with the label and the mark's corner dot.
                    .min_h(24.)
                    .py(2.)
                    .pl(10.)
                    .pr(3.)
                    .min_w(min_w)
                    .max_w(MAX_TAB_W)
                    .shrink(1.)
                    .rounded(6.)
                    .text_sm()
                    // Every tab has the border, so the current one's doesn't
                    // make it wider; only the current one shows it.
                    .border_1()
                    .when(current, |d| {
                        d.bg("surface-raised").border_color("border").text_color("text")
                    })
                    .when(!current, |d| {
                        d.border_color(faded("border", 0.))
                            .text_color("text-muted")
                            .hover(|s| s.bg("surface-hover").text_color("text"))
                    })
                    // A thread dragged over the strip that this tab shows:
                    // dropping brings it forward.
                    .when(landing == Some(ix), |d| d.border_color("accent"))
                    .tooltip(tooltip)
                    .on_click(format!("tab-go:{id}:{ix}"))
                    .on_right_click(format!("tab-menu:{id}:{ix}"))
                    .on_middle_click(format!("tab-close:{id}:{ix}"))
                    .draggable(format!("tab:{id}:{ix}"))
                    // Not while a pane is dragged: it can't land in a strip.
                    .when(!matches!(cx.dragging, Some(Source::Pane(_))), |d| {
                        d.drop_target(format!("tab-drop:{id}:{ix}"))
                    })
                    .when(!cx.previewing_reference(), |d| {
                        d.reference_drop_target(format!("tab-drop:{id}:{ix}"))
                    })
                    .when_some(marks, |d, (marks, _)| d.child(marks))
                    .when(unsaved::has_draft(show), |d| d.child(unsaved::dot()))
                    .children(match chip {
                        // The computer mark stays beside the truncated title.
                        Some(chip) => {
                            vec![div().min_w_0().truncate().child(title), chip, div().flex_1()]
                        }
                        None => vec![div().flex_1().min_w_0().truncate().child(title)],
                    })
                    .child(
                        div()
                            .flex_none()
                            .size(16.)
                            .rounded(4.)
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .text_color("text-faint")
                            .hover(|s| s.bg("surface-hover").text_color("text"))
                            .tooltip("Close tab")
                            .on_click(format!("tab-close:{id}:{ix}"))
                            .child(icon("x").size(10.)),
                    )
                    .when(menu == Some((id, ix)), |d| d.child(self.tab_menu(id, &shown))),
            );
        }
        let tabs =
            tabs.when_some(self.incoming_tab(pane), |d, show| d.child(ghost_tab(&cx.title(show))));
        let tab_list_open = self.tab_list_open(id);
        let overflows = cx
            .width(id)
            .is_some_and(|w| tab_strip_overflows(w, top && left, right, cx.bare, needed_tabs_w));
        let strip = strip
            .child(tabs)
            // When overflowing, visually separate the scrolling tab area from
            // the pinned `+` / overflow controls so a clipped tab's `×` never
            // sits flush against `+`.
            .when(overflows, |d| d.child(div().flex_none().w(1.).h(14.).mx(4.).bg("border")))
            .child(
                div()
                    .flex_none()
                    .size(22.)
                    .rounded(5.)
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .text_color("text-faint")
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .tooltip(format!("New tab  {}", hal_sdk::util::pretty_keys("cmd-t")))
                    .on_click(action("tab-new", id))
                    .child(icon("plus").size(12.)),
            )
            .when(overflows || tab_list_open, |d| {
                d.child(
                    div()
                        .relative()
                        .flex_none()
                        .child(
                            div()
                                .flex_none()
                                .size(22.)
                                .rounded(5.)
                                .flex_row()
                                .items_center()
                                .justify_center()
                                .when(tab_list_open, |d| d.bg("surface-hover").text_color("text"))
                                .when(!tab_list_open, |d| {
                                    d.text_color("text-faint")
                                        .hover(|s| s.bg("surface-hover").text_color("text"))
                                })
                                .tooltip(format!(
                                    "All tabs  {}",
                                    hal_sdk::util::pretty_keys("cmd-alt-t")
                                ))
                                .on_click(action("tab-list", id))
                                .child(icon("chevron-down").size(12.)),
                        )
                        .when(tab_list_open, |d| d.child(self.tab_list_menu(pane, cx))),
                )
            })
            // Focus mode has no header: put the exit button on the right of
            // the tab strip, and hang "Close this pane?" from it too.
            .when(cx.bare, |d| {
                d.child(div().flex_1()).child(
                    div()
                        .relative()
                        .flex_none()
                        .child(
                            icon_button("maximize")
                                .bg("surface-hover")
                                .text_color("text")
                                .tooltip(format!(
                                    "Exit focus mode ({})",
                                    hal_sdk::util::pretty_keys("cmd-shift-f")
                                ))
                                .on_click("tile-exit-focus-mode"),
                        )
                        .when(self.confirm_close == Some(id), |d| {
                            d.child(Self::confirm_card(pane, cx))
                        }),
                )
            });
        // A click on the empty space of the strip focuses the pane (around
        // `strip`, not on it, so `window_drag` still sees the press first on
        // the Mac). Not in the top row (focus mode, whose only pane has the
        // focus already): on Windows a clickable ancestor stops the drag.
        let strip = if top {
            strip
        } else {
            div().flex_none().on_click(action("tile-focus-pane", id)).child(strip)
        };
        strip.id("tabs").cursor(CursorStyle::Arrow)
    }

    /// Render the mounted `hal.layouts/picker` view for empty pane `id`.
    /// `width`: the picker's view's width as last laid out (0 before).
    pub fn render_empty_pane(&self, id: u32, width: f32) -> Option<El> {
        let pane = self.root.pane(id).filter(|p| p.show.is_empty())?;
        let catalog = host::catalog();
        let catalog_index = CatalogIndex::new(&catalog);
        let cx = Ctx {
            catalog: &catalog_index,
            recent: OnceCell::new(),
            active: OnceCell::new(),
            threads: OnceCell::new(),
            shared_activity: None,
            activity: OnceCell::new(),
            projects: OnceCell::new(),
            now: OnceCell::new(),
            computers: OnceCell::new(),
            computer_titles: OnceCell::new(),
            own: self.tagged_server(),
            incoming_reference: None,
            open: self.open_references(),
            panes: 0,
            focused: id,
            ghost: None,
            widths: (width > 0.).then_some((id, width)).into_iter().collect(),
            glow: None,
            bare: false,
            numbered: Vec::new(),
            workspace: 0,
            dragging: None,
        };
        Some(self.empty_pane(pane, &cx))
    }

    /// A pane that shows nothing yet: the picker, in place, as tall as the
    /// pane.
    pub(super) fn empty_pane(&self, pane: &Pane, cx: &Ctx) -> El {
        // Keep `on_click` on the background (with the arrow cursor): its
        // `stop_propagation` on mouse-down prevents `PluginView`'s `track_focus`
        // from blurring the filter input when the empty pane is already
        // focused, while `capture_any_mouse_down` still focuses an unfocused
        // pane immediately on mouse-down.
        div()
            .size_full()
            .flex_col()
            .items_center()
            .pt(28.)
            .pb(12.)
            .px(16.)
            .on_click(action("tile-focus-pane", pane.id))
            .cursor(CursorStyle::Arrow)
            .child(
                div()
                    .w_full()
                    .max_w(680.)
                    .flex_1()
                    .min_h_0()
                    .flex_col()
                    .gap(8.)
                    .child(
                        text("What should this pane show?")
                            .text_sm()
                            .medium()
                            .text_color("text-muted"),
                    )
                    .child(self.picker(pane, cx, true)),
            )
    }

    pub(super) fn header(&self, pane: &Pane, top: bool, left: bool, cx: &Ctx) -> El {
        let id = pane.id;
        let sidebar = pane.show == SIDEBAR;
        // The sidebar's holds its search field and buttons
        // (`SIDEBAR_HEADER`): as tall as the title bar, so they have room
        // around them. Under a tab strip, the header is a compact sub-header
        // so the pane keeps the same combined height without double padding.
        let height = if top || sidebar {
            TITLEBAR_H
        } else if pane.tab_count() > 1 {
            SUB_HEADER_H
        } else {
            PANE_HEADER_H
        };
        let thread = pane.show.strip_prefix("thread:");
        // Drag a pane by its header to move it, as you'd move a window by its
        // title bar. In the top row, where the header is the window's title
        // bar, its empty space moves the window, so only the name moves the
        // pane. (The sidebar has no name: it moves by keys.) The name drags
        // even inside a draggable header: it takes clicks, and the host stops
        // a clicked node's press, so the header's drag would never see it.
        let whole = !top && !sidebar;
        let name = || {
            div()
                .min_w_0()
                .text_sm()
                .medium()
                .truncate()
                .draggable(action("pane", id))
                .child(pane.shown_name().map_or_else(|| cx.title(&pane.show), str::to_owned))
        };
        // Viewing a thread clears Finished. Only a reply or dismissal clears Asked you.
        let status = thread.filter(|t| !t.is_empty()).and_then(|_| cx.status(&pane.show));
        let badge = if status.as_ref().is_some_and(EntryStatus::asked) {
            Some((
                "Asked you",
                "message",
                "series-6",
                "Reply here or dismiss the question in At a glance.",
            ))
        } else if header_finished(status.map(|s| s.kind), || {
            thread.and_then(|t| cx.activity_of(t)).is_some_and(|a| a.idle_unseen)
        }) {
            Some((
                "Finished",
                "circle-check",
                "success",
                "The turn finished. Click in the pane to dismiss.",
            ))
        } else {
            None
        };
        let title = match thread {
            // A conversation's header: its title, then the conversation's
            // status and buttons.
            // In a narrow pane those may add a second line under this one
            // (`line` is this one's height): the row grows to fit.
            Some(thread) => div()
                .flex_1()
                .min_w_0()
                .min_h(height)
                .flex_row()
                .items_start()
                .gap(12.)
                .when(!thread.is_empty(), |d| {
                    // A click on it focuses the pane, as on the rest of the
                    // header (a drag stops the press before the host sees it).
                    let name = name()
                        .text_color("text")
                        .on_click(action("tile-focus-pane", id))
                        .cursor(CursorStyle::Arrow);
                    d.child(div().h(height).min_w_0().flex_row().items_center().child(name))
                })
                .when_some(badge.filter(|_| !cx.sliver(id)), |d, (label, icon_name, color, tip)| {
                    d.child(
                        div()
                            .h(height)
                            .flex_none()
                            .flex_row()
                            .items_center()
                            .gap(4.)
                            .text_xs()
                            .medium()
                            .text_color(color)
                            .tooltip(tip)
                            .child(icon(icon_name).size(12.5))
                            .when(!cx.cramped(id), |d| d.child(label)),
                    )
                })
                .child(
                    div()
                        // The "Finished" badge before this disappears on mouse-down
                        // (`seen_at`); a stable id keeps GPUI from dropping the click.
                        .id("header-view")
                        .flex_1()
                        // The drawer's button (and remote computer badge) stay
                        // in reach: the title gives way first.
                        .min_w(if cx.sliver(id) {
                            0.
                        } else {
                            let mark = cx.mark(&pane.show);
                            let (tools_w, quiet_w) = if cx.cramped(id) {
                                (36., 0.)
                            } else if self.can_minimise(id) {
                                (142., QUIET_BUTTON_W)
                            } else {
                                (116., QUIET_BUTTON_W)
                            };
                            let width = cx.width(id).map(|w| w - quiet_w);
                            quiet_w
                                + header_controls_min_w(mark, cx, width, tools_w, badge.is_some())
                        })
                        .min_h(height)
                        .flex_row()
                        .items_center()
                        .overflow_hidden()
                        .child(mount(
                            Ref::panel(HEADER),
                            format!("pane-{id}/header"),
                            if thread.is_empty() {
                                "{}".to_owned()
                            } else {
                                props(&[
                                    ("thread", thread),
                                    ("line", &height.to_string()),
                                    ("untitled", "1"),
                                    // Which pane's: the conversation in it is
                                    // told too, so they pair up.
                                    ("pane", &id.to_string()),
                                ])
                            },
                        )),
                ),
            // The sidebar says what it is; a title would only repeat
            // "Threads". Its New thread and Open folder go here instead.
            None if pane.show == SIDEBAR => {
                div().flex_1().min_w_0().h(height).flex_row().items_center().child(mount(
                    Ref::panel(SIDEBAR_HEADER),
                    "sidebar/header",
                    // Its height: the buttons sit on its middle.
                    props(&[("line", &height.to_string())]),
                ))
            }
            // Click the title to change what the pane shows. It looks like
            // the rest of the header under the pointer, as a window's title
            // does: no highlight, and the arrow (`on_click` sets the hand, so
            // every click in the header sets the arrow after it).
            None => div()
                .flex_1()
                .min_w_0()
                .h(height)
                .relative()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(
                    name()
                        .text_color("text-muted")
                        .tooltip("Change what this pane shows, or drag to move it")
                        .on_click(action("tile-menu", id))
                        .cursor(CursorStyle::Arrow),
                )
                // A remote thread's header draws its own mark.
                .when_some(cx.computer_mark(&pane.show), El::child)
                .when(self.menu == Some(id), |d| d.child(self.menu(pane, cx))),
        };
        // Pane: Rename tab in a pane with one tab (no strip): its menu
        // hangs under the header's title.
        let title = match self.tab_menu_target() {
            Some((menu, _)) if menu == id && pane.tab_count() < 2 => {
                title.relative().child(self.tab_menu(id, &cx.title(&pane.show)))
            }
            _ => title,
        };
        // A thread dragged over a pane with no strip: the header shows the
        // strip it would get, what it shows now as a tab and the new one
        // after it. What the header holds stays mounted under it, unseen.
        let title = match self.incoming_tab(pane).filter(|_| pane.tab_count() < 2) {
            Some(show) => {
                let shown = is_place(&pane.show);
                let current = pane.shown_name().map_or_else(|| cx.title(&pane.show), str::to_owned);
                div().flex_1().min_w_0().flex_row().relative().child(title.opacity(0.)).child(
                    div().absolute().inset(0.).child(
                        div()
                            .h(height)
                            .flex_row()
                            .items_center()
                            .gap(2.)
                            .overflow_hidden()
                            .when(shown, |d| d.child(current_tab(&current)))
                            .child(ghost_tab(&cx.title(show))),
                    ),
                )
            }
            None => title,
        };
        // Everything sits on the first line, `height` tall (beside the
        // traffic lights in the top row); a conversation's header may add a
        // second line under it.
        let first_line = |el: El| div().h(height).flex_none().flex_row().items_center().child(el);
        let sliver = cx.sliver(id);
        let row = div()
            .min_h(height)
            .flex_none()
            .flex_row()
            .items_start()
            .gap(2.)
            .pl(if top && left {
                title_row_left(16.)
            } else if sliver {
                2.
            } else if sidebar {
                SIDEBAR_INSET
            } else {
                // As far in as panes put their content (and the tab strip
                // its first tab's name), so the title lines up with it.
                16.
            })
            .pr(if sliver {
                2.
            } else if top && left {
                title_row_right(8.)
            } else {
                8.
            })
            .when(top, |d| d.window_drag())
            .when_some(badge, |d, (_, _, color, _)| d.bg(faded(color, 0.06)))
            .child(title)
            // Always shown: appearing on hover squeezed the header, so
            // everything in it (the drawer's button…) jumped about.
            .child(first_line(self.tools(pane, cx)));
        // A click anywhere else on the header focuses the pane (a
        // conversation's header is a view in the pane, so the host already
        // says so: `focus_view`). The buttons and title stop the press
        // before it gets here. It's on a node around the row, not the row: the
        // host stops a clicked node's press, which would keep the row's
        // window drag from starting; this way the drag sees it first on the
        // Mac. On Windows a clickable ancestor stops the drag too, so not in
        // the top row (focus mode, whose only pane has the focus already).
        let row = if top || thread.is_some() {
            row
        } else {
            div()
                .flex_none()
                .on_click(action("tile-focus-pane", id))
                .cursor(CursorStyle::Arrow)
                .child(row)
        };
        row.id("header")
            .when(whole, |d| d.draggable(action("pane", id)))
            // A thread (or anything) dropped on the header joins the pane as
            // a tab, as on a strip; without a strip, the header is where to
            // aim. Below it, the pane's own target replaces or splits.
            .when(!cx.previewing_reference(), |d| d.reference_drop_target(action("tab-strip", id)))
    }

    pub(super) fn tools(&self, pane: &Pane, cx: &Ctx) -> El {
        let id = pane.id;
        // While this pane is lifted in Move pane, show a clean "Moving" pill in
        // place of the header action buttons.
        if cx.ghost == Some(id) && cx.dragging.is_none() {
            return div()
                .flex_none()
                .px(8.)
                .py(2.)
                .rounded_full()
                .bg(faded("accent", 0.14))
                .border_1()
                .border_color(faded("accent", 0.35))
                .text_xs()
                .medium()
                .text_color("accent")
                .child("Moving");
        }
        // Fixed panels (the sidebar…) are often narrow and rarely split: their
        // split buttons are in the menu their title opens, so the header fits.
        let splits = !pane.is_fixed() && !cx.cramped(id);
        let can_minimise = self.can_minimise(id) && !cx.cramped(id);
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(2.)
            .when(splits, |d| {
                d.child(
                    icon_button("columns")
                        .flex_none()
                        .tooltip(format!("Split right ({})", hal_sdk::util::pretty_keys("cmd-d")))
                        .on_click(action("tile-split-right", id)),
                )
                .child(
                    icon_button("rows")
                        .flex_none()
                        .tooltip(format!(
                            "Split down ({})",
                            hal_sdk::util::pretty_keys("cmd-shift-d")
                        ))
                        .on_click(action("tile-split-down", id)),
                )
                .child(
                    icon_button("maximize")
                        .flex_none()
                        .tooltip(format!(
                            "Focus mode ({})",
                            hal_sdk::util::pretty_keys("cmd-shift-f")
                        ))
                        .on_click(action("tile-focus-mode", id)),
                )
            })
            .when(can_minimise, |d| {
                d.child(
                    icon_button(MINIMISE_ICON)
                        .flex_none()
                        .tooltip(format!(
                            "Minimise pane ({})",
                            hal_sdk::util::pretty_keys("cmd-shift-m")
                        ))
                        .on_click(action("tile-minimise", id)),
                )
            })
            .when(cx.panes > 1, |d| {
                d.child(
                    div()
                        .relative()
                        .flex_none()
                        .child(
                            icon_button("x")
                                .tooltip(format!(
                                    "Close pane ({})",
                                    hal_sdk::util::pretty_keys("cmd-w")
                                ))
                                .on_click(action("tile-close", id)),
                        )
                        .when(self.confirm_close == Some(id), |d| {
                            d.child(Self::confirm_card(pane, cx))
                        }),
                )
            })
    }

    /// "Close this pane?" when something runs in it.
    pub(super) fn confirm_card(pane: &Pane, cx: &Ctx) -> El {
        let id = pane.id;
        // ⌘W closes a pane's shown tab while it has several.
        let tab = pane.tab_count() > 1;
        ui::menu_frame(OverlayAnchor::BelowRight, "tile-close-cancel")
            .id(format!("tile-confirm-{id}"))
            .w(280.)
            .p(12.)
            .gap(10.)
            .child(
                text(if tab { "Close this tab?" } else { "Close this pane?" })
                    .text_sm()
                    .medium()
                    .text_color("text"),
            )
            .child(
                text(confirm_text(&pane.show, &cx.title(&pane.show), tab))
                    .text_xs()
                    .text_color("text-muted"),
            )
            .child(
                div()
                    .flex_row()
                    .justify_end()
                    .gap(6.)
                    .child(ghost_button("Cancel").on_click("tile-close-cancel"))
                    .child(
                        primary_button(format!(
                            "Close {}  {}",
                            if tab { "tab" } else { "pane" },
                            hal_sdk::util::pretty_keys("cmd-w")
                        ))
                        .on_click(action("tile-close", id)),
                    ),
            )
    }

    pub(super) fn menu(&self, pane: &Pane, cx: &Ctx) -> El {
        let id = pane.id;
        let item = |label: &str, act: String| ui::menu_item(label).on_click(act);
        // Under the title that opens it.
        let mut menu = ui::menu_frame(OverlayAnchor::BelowLeft, "tile-close-menu")
            .id(format!("tile-menu-{id}"))
            .w(360.);
        // An empty pane already shows the picker (one field per pane).
        if !pane.show.is_empty() {
            menu = menu.child(self.picker(pane, cx, false)).child(ui::menu_separator());
        }
        menu = menu
            .child(item("Split right", action("tile-split-right", id)))
            .child(item("Split down", action("tile-split-down", id)));
        if self.can_minimise(id) {
            menu = menu.child(item("Minimise pane", action("tile-minimise", id)));
        }
        if pane.show != SIDEBAR {
            // The workspaces' (`crate::workspaces`): it lists where to.
            menu = menu.child(item("Move to another workspace…", action("ws-move-pane", id)));
        }
        if cx.panes > 1 {
            menu = menu
                .child(ui::menu_separator())
                .child(item("Close pane", action("tile-close", id)));
        }
        // The presets and Equalize, as in ⌘K.
        menu = menu.child(ui::menu_separator()).child(ui::menu_heading("Layout"));
        for (_, name, title) in Preset::ALL {
            menu = menu.child(item(title, format!("tile-preset:{id}:{name}")));
        }
        if cx.panes > 1 {
            menu = menu.child(item("Equalize pane sizes", action("tile-equalize", id)));
        }
        menu
    }
}

impl Tiling {
    /// A tab's menu: a field with its name (empty for none: then it's
    /// called `shown`, what it shows), then Close tab.
    pub(super) fn tab_menu(&self, pane: u32, shown: &str) -> El {
        let picked = self.tab_menu.as_ref().and_then(|m| m.picked);
        let mut menu = ui::menu_frame(OverlayAnchor::BelowLeft, "tab-close-menu")
            .id(format!("tab-menu-{pane}"))
            .w(280.)
            .child(ui::menu_heading("Tab name"))
            .child(
                div()
                    .flex_none()
                    .px(8.)
                    .py(6.)
                    .rounded(6.)
                    .border_1()
                    .border_color(if picked.is_none() { "accent" } else { "border" })
                    .child(
                        text_input(tab_name_input(pane), shown)
                            .max_lines(1)
                            .intercept(&["up", "down", "enter", "escape"]),
                    ),
            );
        for (row, item) in self.tab_menu_rows(pane).into_iter().enumerate() {
            let label = match item {
                TabMenuRow::Close => {
                    menu = menu.child(ui::menu_separator());
                    "Close tab"
                }
            };
            menu = menu.child(
                ui::menu_item(label)
                    .highlighted(picked == Some(row))
                    .on_click(format!("tab-menu-pick:{pane}:{row}")),
            );
        }
        menu
    }

    /// The tab-list (overflow) menu for `pane`: filterable list of all tabs in
    /// strip order, with the current tab checked and ⌘1…⌘0 hints.
    pub(super) fn tab_list_menu(&self, pane: &Pane, cx: &Ctx) -> El {
        let Some(menu) = self.tab_list_menu_state(pane.id) else {
            return div();
        };
        let id = pane.id;
        let current = pane.current_tab();
        let query = menu.query();
        let picked = menu.picked();
        let rows: Vec<_> = tab_list_rows_with(
            pane,
            query,
            |show| cx.title(show),
            |show| match cx.mark(show) {
                Mark::Computer(server) => cx.computers().name(server).map(str::to_owned),
                Mark::ThisDevice => Some(hal_sdk::remote::THIS_DEVICE.to_owned()),
                Mark::None => None,
            },
        )
        .into_iter()
        .enumerate()
        .map(|(row_ix, row)| {
            let status = cx.status(&row.show);
            let mut item = ui::menu_item(row.title)
                .selected(row.ix == current)
                .highlighted(row_ix == picked)
                .on_click(format!("tab-go:{id}:{}", row.ix));
            let mark = row.computer.then(|| cx.computer_mark(&row.show)).flatten();
            let dirty = unsaved::has_draft(&row.show);
            if status.is_some() || mark.is_some() || dirty {
                item = item.leading(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .when_some(status, |d, status| d.child(cx.tab_marks(&row.show, &status).0))
                        .when_some(mark, El::child)
                        .when(dirty, |d| d.child(unsaved::dot())),
                );
            }
            if let Some(detail) = row.detail {
                item = item.detail(detail);
            }
            if row.ix < TAB_NUMBERS {
                item = item.hint(hal_sdk::util::pretty_keys(&format!(
                    "cmd-{}",
                    (row.ix + 1) % TAB_NUMBERS
                )));
            }
            item
        })
        .collect();
        menu.view_ref(OverlayAnchor::BelowRight, "tab-list-close", "Filter tabs…")
            .width(280.)
            .empty("No matching tabs")
            .rows(rows)
            .into_el()
    }
}

/// Whether `needed_tabs_w` (sum of tab minimum widths plus inter-tab gaps)
/// exceeds the width available for tabs in a pane of width `pane_w`.
/// `title_row`: the strip starts at the window's top left, beside its
/// controls; `right`: the room it leaves for them at its right.
pub(super) fn tab_strip_overflows(
    pane_w: f32,
    title_row: bool,
    right: f32,
    bare: bool,
    needed_tabs_w: f32,
) -> bool {
    let pl = if title_row { title_row_left(TAB_STRIP_INSET) } else { TAB_STRIP_INSET };
    let pr = TAB_STRIP_INSET + right;
    let plus_w = 22. + 2.;
    let bare_w = if bare { 24. + 2. } else { 0. };
    // Non-bare panes sit inside a 1 px border on each side, plus up to a few
    // pixels of split/subpixel rounding; subtract them so the overflow control
    // appears before a tab clips at the edge.
    let frame_w = if bare { 0. } else { 2. };
    let slack_w = 4.;
    let available = pane_w - pl - pr - plus_w - bare_w - frame_w - slack_w;
    needed_tabs_w > available
}

/// The id of pane `pane`'s island in workspace `workspace`: what its focus rim
/// goes around.
fn island_id(workspace: u32, pane: u32) -> String {
    format!("island-{workspace}-{pane}")
}

/// The focused pane's directional architectural rim, drawn by the host over
/// `target`'s perimeter: brightest at top-center, fading smoothly down the
/// sides into the quiet base border.
fn focus_rim(target: &str) -> El {
    div().halo(Halo {
        target: target.to_owned(),
        color: Color::from("accent"),
        reach: 0.,
        radius: ISLAND_RADIUS,
        clip: None,
    })
}

/// Centered soft radial light wash peeking in from the top edge of the focused
/// pane, behind its header.
fn top_radial_sheen(color: Color, diameter: f32) -> El {
    div()
        .id("sheen")
        .absolute()
        .top(0.)
        .left(0.)
        .right(0.)
        .h(diameter / 2.)
        .overflow_hidden()
        .flex_row()
        .justify_center()
        .child(div().relative().w(diameter).h(diameter / 2.).child(
            icon("glow").absolute().top(-(diameter / 2.)).left(0.).size(diameter).text_color(color),
        ))
}

/// Whether what `show` names fills its pane with a color of its own,
/// whatever the theme: the file viewer and terminals (`code-bg`, which
/// see-through themes leave opaque).
fn fills(show: &str) -> bool {
    Ref::parse(show).is_some_and(|r| r.kind == Ref::FILE || r.kind == Ref::TERMINAL)
}

/// The bottom corners of a pane whose view fills it ([`fills`]), over the
/// view. The host clips a pane to its box, not its rounded corners, so such
/// a view paints the bit of each corner outside the curve, and over the
/// frame's curve. Each redraws the curve of the pane's `frame` over it.
fn corners(frame: &Color) -> [El; 2] {
    [true, false].map(|left| {
        let cap = div().absolute().bottom(0.).size(ISLAND_RADIUS).overflow_hidden();
        let cap = if left { cap.left(0.) } else { cap.right(0.) };
        // A rounded box the size of the pane's curve, so only its corner
        // reaches into the corner's box. Placed from inside the pane's 1px
        // frame, as absolute boxes are, so a px out.
        let span = 2. * ISLAND_RADIUS + 1.;
        let curve = div()
            .absolute()
            .bottom(-1.)
            .w(span)
            .h(span)
            .rounded(ISLAND_RADIUS)
            .border_1()
            .border_color(frame.clone());
        cap.child(if left { curve.left(-1.) } else { curve.right(-1.) })
    })
}

/// The slot a pane mounts what it shows in. The sidebar's is the same in
/// every workspace, so switching keeps its one view (scroll position and
/// all); only one workspace is drawn at a time.
/// The digit that goes to the pane numbered `n` (from 0: ⌃1…⌃9, then ⌃0),
/// big in the middle of it while ⌃ is held. The focused pane's is
/// accented.
fn number_badge(n: usize, focused: bool) -> El {
    let digit = (n + 1) % PANE_NUMBERS;
    div().absolute().inset(0.).flex_row().items_center().justify_center().child(
        div()
            .min_w(56.)
            .h(56.)
            .px(16.)
            .flex_row()
            .items_center()
            .justify_center()
            .rounded(12.)
            .bg("surface-raised")
            .shadow()
            .border(2.)
            .border_color(if focused { "accent" } else { "border-strong" })
            .text_size(28.)
            .semibold()
            .text_color(if focused { "accent" } else { "text" })
            .child(digit.to_string()),
    )
}

pub(super) fn slot_of(pane: &Pane) -> String {
    if pane.show == SIDEBAR { SIDEBAR_SLOT.to_owned() } else { format!("pane-{}", pane.id) }
}

pub(super) const SIDEBAR_SLOT: &str = "sidebar";

/// Why closing a pane needs a second look, by what it shows.
pub(super) fn confirm_text(reference: &str, title: &str, tab: bool) -> String {
    let what = match Ref::parse(reference).map(|r| r.kind) {
        Some(kind) if kind == Ref::THREAD => format!("The agent is still working in “{title}”."),
        Some(kind) if kind == Ref::TERMINAL => {
            format!("A program is still running in the terminal “{title}”.")
        }
        _ => format!("“{title}” is still running."),
    };
    let closing = if tab { "the tab" } else { "the pane" };
    format!(
        "{what} Closing {closing} doesn't stop it, and {} opens it again.",
        hal_sdk::util::pretty_keys("cmd-k")
    )
}

/// The tab a thread dragged over a strip or header would become: outlined
/// in the accent, with a +.
fn ghost_tab(title: &str) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(5.)
        .h(24.)
        .pl(7.)
        .pr(10.)
        .max_w(MAX_TAB_W)
        .rounded(6.)
        .text_sm()
        .border_1()
        .border_color("accent")
        .bg(faded("accent", 0.14))
        .text_color("accent")
        .child(icon("plus").size(10.))
        .child(div().min_w_0().truncate().child(title.to_owned()))
}

/// A pane's one tab, as its strip would show it once a second one comes:
/// the header's preview while a thread is dragged over it.
fn current_tab(title: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .h(24.)
        .px(10.)
        .min_w(48.)
        .max_w(MAX_TAB_W)
        .shrink(1.)
        .rounded(6.)
        .text_sm()
        .border_1()
        .bg("surface-raised")
        .border_color("border")
        .text_color("text")
        .child(div().min_w_0().truncate().child(title.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_header_reserves_badge_room_and_clamps_on_narrow_panes() {
        let wide = remote_header_min_w(true, Some(520.), 142., false);
        assert_eq!(wide, CONVERSATION_CONTROLS_MIN_W + hal_sdk::remote::COMPUTER_MARK_SIZE + 8.);
        // Narrow pane clamps down so pane tools and truncated title keep room.
        let narrow = remote_header_min_w(true, Some(250.), 142., false);
        assert!(narrow >= CONVERSATION_CONTROLS_MIN_W);
        assert!(narrow < wide);
        // Finished badge leaves room for itself too.
        let with_finished = remote_header_min_w(true, Some(360.), 142., true);
        let without_finished = remote_header_min_w(true, Some(360.), 142., false);
        assert!(with_finished <= without_finished);
        // Unknown server falls back to local controls minimum.
        assert_eq!(
            remote_header_min_w(false, Some(520.), 116., false),
            CONVERSATION_CONTROLS_MIN_W
        );
    }

    #[test]
    fn catalog_index_lookup_matches_titles_and_statuses() {
        let catalog: Vec<CatalogItem> = (0..100)
            .map(|i| CatalogItem {
                plugin: "hal.test".into(),
                entry: CatalogEntry {
                    reference: format!("panel:hal.test/p{i}"),
                    title: format!("Panel {i}"),
                    detail: None,
                    icon: None,
                    busy: false,
                    status: Some(EntryStatus { kind: StatusKind::Working, label: String::new() }),
                    keywords: Vec::new(),
                    resolves_in_place: false,
                },
            })
            .collect();
        let index = CatalogIndex::new(&catalog);
        for i in 80..100 {
            let r = format!("panel:hal.test/p{i}");
            assert_eq!(title_of_with(&index, &r, |_| None), format!("Panel {i}"));
            assert_eq!(
                Statuses::catalog_status(&index, &r).map(|s| s.kind),
                Some(StatusKind::Working)
            );
        }
        assert_eq!(title_of_with(&index, "panel:hal.test/missing", |_| None), "missing");
        assert!(Statuses::catalog_status(&index, "panel:hal.test/missing").is_none());
    }
}
