//! Workspaces: the window's tabs. Each holds its own tiling tree; switching
//! tabs swaps the whole layout, like tmux windows. Each tree shows the
//! sidebar or not (⌘B hides it in that workspace only); where it's shown it
//! keeps the width it had last, and it's mounted in one slot whichever tree
//! is drawn (see `tiling::slot_of`). A new workspace starts like the one it
//! was made from.
//!
//! Workspaces are free-form: you make and name them. One can be tagged with a
//! project, which names its tab and is where new threads its panes start go.
//! The tab bar sits in the title bar, even with a single workspace (hidden
//! only in focus mode).
//!
//! A pane moves to another workspace by Pane: Move to another workspace…
//! (⌘K, or the pane's menu), which lists where to, or by dragging its name
//! onto a workspace's tab (or the + for a new one). Either way you go there
//! and ⌘P's ghost carries it, for the arrow keys to place; Escape comes back
//! with nothing moved. A workspace left with no panes closes.
//!
//! The host only sees the workspace on screen. What the others show is sent
//! with `host::set_offscreen`, so the host keeps it alive (empty threads over
//! a restart, the views of their panes) and the sidebar can mark it.

mod hand_over;
pub use hand_over::shown_by;
mod released;
mod remote;
mod shell;
mod thread_open;

pub use released::{Again, PARKED_RELEASED};
pub use remote::Places;
use remote::{RemoteRow, TagState};
pub use shell::Toggled;

use hal_sdk::{
    json::{Persist, Value},
    *,
};

use crate::{
    TITLEBAR_H,
    tiling::{CatalogIndex, GHOST_INPUT, How, Landed, Statuses, Tiling},
    title_row_left, title_row_right,
};

/// How many workspaces ⇧⌘-digit reaches: ⇧⌘1…⇧⌘9, then ⇧⌘0 for the tenth.
pub const WORKSPACE_NUMBERS: usize = 10;

/// Ids each workspace's tree has to itself: workspace `n`'s are
/// `n * SPAN + 1 .. (n + 1) * SPAN`. The first workspace keeps the ids its
/// tree had before there were workspaces.
pub const SPAN: u32 = 1 << 20;
/// The input in the tab menu that names the workspace.
const NAME_INPUT: &str = "ws-name";
/// The field nobody sees that takes the keys while the list of where to
/// move a pane is open.
const MOVER_INPUT: &str = "ws-mover";
const MAX_TAB_W: f32 = 200.;

pub struct Workspace {
    pub id: u32,
    /// What the user called it; else its tab says its project or what its
    /// focused pane shows.
    pub name: Option<String>,
    /// A project folder: names the tab and is where new threads go.
    pub project: Option<String>,
    /// The terminal it created on its tag's computer, which ctrl-` brings
    /// back ([`shell`]). Only the host's `terminal-created` sets it, and a
    /// new tag drops it.
    pub shell: Option<shell::Shell>,
    /// Creates started in this workspace's panes, waiting for
    /// their terminals ([`shell`]): only these may become its shell. Never
    /// saved, and gone with the workspace or a new tag.
    pub pending: Vec<String>,
    pub tiling: Tiling,
}

impl Workspace {
    pub(crate) fn new(id: u32, tiling: Tiling) -> Self {
        let mut ws =
            Workspace { id, name: None, project: None, shell: None, pending: Vec::new(), tiling };
        ws.tiling.rebase(id * SPAN, SPAN);
        ws
    }
}

pub struct Workspaces {
    pub list: Vec<Workspace>,
    /// Index into `list` of the one on screen.
    pub active: usize,
    /// Workspace IDs in visit order, with the most recent first.
    recent: Vec<u32>,
    /// The workspace whose tab menu is open, and the highlighted row in it
    /// (none: the name field).
    menu: Option<(u32, Option<MenuChoice>)>,
    /// Pane: Move to another workspace…'s list, open under the active tab:
    /// the pane it moves and the highlighted row.
    mover: Option<(u32, usize)>,
    /// What was last sent with `set_offscreen`.
    sent_offscreen: Option<Vec<String>>,
    /// What was last published on [`panes::KEPT_CHANNEL`].
    sent_kept: Option<Vec<String>>,
    /// What was last published on [`hal_sdk::workspace::IDS_CHANNEL`].
    sent_ids: Option<Vec<u32>>,
    /// What was last sent with `set_workspace_context`: (project, thread).
    sent_context: Option<(Option<String>, Option<String>)>,
    /// Terminal references a thread's removal dropped, sorted, until
    /// hal.terminal parks them (see `released`).
    released: Vec<String>,
    /// Whether `released` grew past its cap since it last fit (logged once).
    released_overflow_logged: bool,
    /// What `park-released` last named, and whether it was asked again
    /// since (see `released`).
    asked: Option<(Vec<String>, bool)>,
}

impl Default for Workspaces {
    fn default() -> Self {
        Workspaces::from_tiling(Tiling::default())
    }
}

/// How [`Workspaces::begin_carry`] left a pane it took to another workspace.
#[derive(Debug, PartialEq, Eq)]
enum Carried {
    /// In the ghost there, for the arrow keys to place.
    InGhost,
    /// Put straight in, in place of an empty pane (this one, there).
    Landed(u32),
}

/// A row of the tab menu, below its name field.
enum MenuRow {
    /// A project to tag it with (none: "No project"): its folder, name,
    /// effective icon image, and optional custom initials.
    Project(Option<String>, String, Option<String>, Option<String>),
    /// A paired computer's heading, or one of its projects.
    Remote(RemoteRow),
    Close,
}

impl MenuRow {
    /// What picking it does (none: a computer's heading, which the arrow
    /// keys skip and a click doesn't pick).
    fn choice(&self) -> Option<MenuChoice> {
        match self {
            MenuRow::Project(path, ..) => Some(MenuChoice::Project(path.clone())),
            MenuRow::Remote(RemoteRow::Project { id, .. }) => {
                Some(MenuChoice::Project(Some(id.clone())))
            }
            MenuRow::Remote(RemoteRow::Computer { .. }) => None,
            MenuRow::Close => Some(MenuChoice::Close),
        }
    }
}

/// A choice in the tab menu, by what it is rather than where its row sat:
/// the list can change between drawing it and the click or Enter, and a
/// row number would then pick its replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MenuChoice {
    /// Tag with this project (none: "No project"): a local folder, or a
    /// paired computer's full qualified id.
    Project(Option<String>),
    Close,
}

impl MenuChoice {
    /// Its click action for workspace `ws`.
    fn action(&self, ws: u32) -> String {
        match self {
            MenuChoice::Project(None) => format!("ws-pick:{ws}:none"),
            MenuChoice::Project(Some(project)) => format!("ws-pick:{ws}:project:{project}"),
            MenuChoice::Close => format!("ws-pick:{ws}:close"),
        }
    }

    /// Back from what follows the workspace in its action.
    fn parse(arg: &str) -> Option<Self> {
        match arg {
            "none" => Some(MenuChoice::Project(None)),
            "close" => Some(MenuChoice::Close),
            _ => arg
                .strip_prefix("project:")
                .filter(|p| !p.is_empty())
                .map(|p| MenuChoice::Project(Some(p.to_owned()))),
        }
    }

    /// Whether `rows` still offer it: a choice whose row is gone picks
    /// nothing rather than whatever took its place.
    fn offered(&self, rows: &[MenuRow]) -> bool {
        rows.iter().any(|r| r.choice().as_ref() == Some(self))
    }
}

/// The tab menu's scrolling list of rows.
const MENU_ROWS: &str = "ws-menu-rows";

/// Which child of the menu's list draws `choice` among `rows`: its row's,
/// past the separator drawn before Close.
fn menu_child(rows: &[MenuRow], choice: &MenuChoice) -> Option<usize> {
    let at = rows.iter().position(|r| r.choice().as_ref() == Some(choice))?;
    Some(if *choice == MenuChoice::Close { at + 1 } else { at })
}

/// The choice the arrow keys move to from `from` in `rows` (a stale one
/// starts again from the name field).
fn step_choice(rows: &[MenuRow], from: Option<&MenuChoice>, down: bool) -> Option<MenuChoice> {
    let choices: Vec<Option<MenuChoice>> = rows.iter().map(MenuRow::choice).collect();
    let pickable: Vec<bool> = choices.iter().map(Option::is_some).collect();
    let at = from.and_then(|c| choices.iter().position(|x| x.as_ref() == Some(c)));
    step_menu(&pickable, at, down).and_then(|r| choices[r].clone())
}

/// The next pickable row after `from` (none: the name field) going down
/// (or up), staying put at the ends. Up from the first pickable row goes
/// back to the name field.
fn step_menu(pickable: &[bool], from: Option<usize>, down: bool) -> Option<usize> {
    if down {
        let start = from.map_or(0, |r| r + 1);
        (start..pickable.len()).find(|r| pickable[*r]).or(from)
    } else {
        let from = from?;
        (0..from).rev().find(|r| pickable[*r])
    }
}

impl Workspaces {
    /// For tests: another workspace holding `tiling`.
    #[cfg(test)]
    pub fn push_for_test(&mut self, tiling: Tiling) {
        let id = self.free_id();
        self.list.push(Workspace::new(id, tiling));
    }

    /// One workspace holding `tiling` (a tree saved before workspaces).
    pub fn from_tiling(tiling: Tiling) -> Self {
        Workspaces {
            list: vec![Workspace::new(0, tiling)],
            active: 0,
            recent: vec![0],
            menu: None,
            mover: None,
            sent_offscreen: None,
            sent_kept: None,
            sent_ids: None,
            sent_context: None,
            released: Vec::new(),
            released_overflow_logged: false,
            asked: None,
        }
    }

    pub fn tiling(&self) -> &Tiling {
        &self.list[self.active].tiling
    }

    /// The workspace shown's id.
    pub fn active_id(&self) -> u32 {
        self.list[self.active].id
    }

    /// Every workspace's id, the one shown first.
    pub fn ids_on_screen_first(&self) -> Vec<u32> {
        let others = self.list.iter().map(|w| w.id).filter(|&id| id != self.active_id());
        std::iter::once(self.active_id()).chain(others).collect()
    }

    pub fn tiling_mut(&mut self) -> &mut Tiling {
        &mut self.list[self.active].tiling
    }

    pub fn all_mut(&mut self) -> impl Iterator<Item = &mut Tiling> {
        self.list.iter_mut().map(|w| &mut w.tiling)
    }

    /// Thread `thread` is gone: panes of the workspaces off screen that
    /// still show it (the last one in theirs) show their picker instead.
    /// Returns whether any did.
    pub fn blank_offscreen(&mut self, thread: &str) -> bool {
        let active = self.active;
        let mut changed = false;
        for (ix, ws) in self.list.iter_mut().enumerate() {
            if ix != active {
                changed |= ws.tiling.blank_thread(thread);
            }
        }
        changed
    }

    /// Whether there are multiple workspaces (so one can be closed).
    pub fn has_tabs(&self) -> bool {
        self.list.len() > 1
    }

    /// Another workspace whose panes show `reference`.
    pub fn elsewhere(&self, reference: &str) -> Option<usize> {
        self.others_by_recency().find(|&ix| self.list[ix].tiling.shows(reference))
    }

    /// Other workspaces, most recently visited first, then unvisited tabs in order.
    fn others_by_recency(&self) -> impl Iterator<Item = usize> + '_ {
        self.recent
            .iter()
            .filter_map(|&id| self.index_of(id))
            .chain(
                self.list
                    .iter()
                    .enumerate()
                    .filter(|(_, ws)| !self.recent.contains(&ws.id))
                    .map(|(ix, _)| ix),
            )
            .filter(|&ix| ix != self.active)
    }

    /// Go to workspace `ix`: the keyboard goes to its focused pane. Returns whether it changed.
    pub fn switch(&mut self, ix: usize) -> bool {
        if !self.go(ix) {
            return false;
        }
        self.tiling_mut().refocus_soon();
        true
    }

    /// Tell the workspace on screen what the others show
    /// ([`Tiling::elsewhere`]), so its pickers leave that out of Active and Recent.
    pub fn note_elsewhere(&mut self) {
        let refs: Vec<String> = (0..self.list.len())
            .filter(|&ix| ix != self.active)
            .flat_map(|ix| self.list[ix].tiling.references())
            .collect();
        self.tiling_mut().elsewhere = refs;
    }

    /// Go to workspace `ix` and focus the pane there showing `reference`
    /// (the sidebar's click on a thread another workspace shows).
    pub fn reveal_in(&mut self, ix: usize, reference: &str) -> bool {
        self.reveal_in_with(ix, reference, |pane, reference| {
            crate::tiling::after_replace_in_pane(pane, reference);
        })
    }

    /// Core of [`Workspaces::reveal_in`], parameterized on the host focus /
    /// thread-select callback so tests exercise the exact shipped path.
    pub(crate) fn reveal_in_with(
        &mut self,
        ix: usize,
        reference: &str,
        on_reveal: impl FnOnce(u32, &str),
    ) -> bool {
        if !self.go(ix) {
            return false;
        }
        if let Some(pane) = self.tiling_mut().place_auto(reference) {
            on_reveal(pane, reference);
        }
        true
    }

    /// Replace `old` with `new` in `pane` (active or hidden tab) across any
    /// workspace (active or offscreen), discarding the replacement if `pane`
    /// is gone or no longer shows `old`. Never switches workspaces, never
    /// switches tabs, and never steals focus. When `focus` is true and the
    /// replaced tab is the active tab of the currently focused pane in the
    /// active workspace, keeps keyboard focus on that pane.
    ///
    /// Returns `(changed, refocused)`.
    pub fn replace_in_pane(
        &mut self,
        pane: u32,
        old: &str,
        new: &str,
        focus: bool,
    ) -> (bool, bool) {
        let (changed, should_focus) = self.replace_in_pane_tree(pane, old, new, focus);
        if should_focus {
            crate::tiling::after_replace_in_pane(pane, new);
        }
        (changed, should_focus)
    }

    /// Pure tree update for [`Workspaces::replace_in_pane`] (without host
    /// focus calls). Returns `(changed, should_focus)`.
    pub fn replace_in_pane_tree(
        &mut self,
        pane: u32,
        old: &str,
        new: &str,
        focus: bool,
    ) -> (bool, bool) {
        let active = self.active;
        let Some((ws_ix, ws)) =
            self.list.iter_mut().enumerate().find(|(_, ws)| ws.tiling.has_pane(pane))
        else {
            return (false, false);
        };
        let Some(was_active_tab) = ws.tiling.replace_in_pane_tree(pane, old, new) else {
            return (false, false);
        };
        let should_focus = focus && ws_ix == active && was_active_tab && ws.tiling.is_focused(pane);
        (true, should_focus)
    }

    /// Make workspace `ix` the one on screen. Its sidebar stays shown or
    /// hidden as it was there; shown in both, it takes the width it had here.
    fn go(&mut self, ix: usize) -> bool {
        if ix == self.active || ix >= self.list.len() {
            return false;
        }
        let sidebar = self.tiling().sidebar_width();
        self.tiling_mut().settle();
        self.menu = None;
        self.mover = None;
        let previous = self.active_id();
        if !self.recent.contains(&previous) {
            self.recent.insert(0, previous);
        }
        self.active = ix;
        let active = self.active_id();
        self.recent.retain(|&id| id != active);
        self.recent.insert(0, active);
        if sidebar.is_some() && self.tiling().sidebar_width().is_some() {
            self.tiling_mut().match_sidebar(sidebar);
        }
        self.tiling().scroll_all_current_tabs_into_view();
        true
    }

    /// The next (or previous) workspace, wrapping around.
    pub fn step(&mut self, forward: bool) -> bool {
        let n = self.list.len();
        self.switch(if forward { (self.active + 1) % n } else { (self.active + n - 1) % n })
    }

    /// ⌘⇧T: a new workspace after the others, with one empty pane asking
    /// what to show.
    pub fn add(&mut self) {
        let ix = self.insert_new();
        self.switch(ix);
    }

    /// A new workspace after the others, like the active one: the sidebar
    /// shown or not, at its width. Returns its index.
    fn insert_new(&mut self) -> usize {
        let id = self.free_id();
        let tiling = Tiling::for_workspace(id * SPAN, self.tiling().sidebar_width());
        self.list.push(Workspace::new(id, tiling));
        self.list.len() - 1
    }

    /// Close workspace `ix` (never the last one). What its panes showed goes
    /// on running, as when a pane closes.
    pub fn close(&mut self, ix: usize) -> bool {
        let was_active = ix == self.active;
        let closing = self.list.get(ix).filter(|_| self.list.len() > 1);
        if let Some(ws) = closing {
            crate::closing::note(ws.tiling.all_references());
        }
        if !self.remove(ix) {
            return false;
        }
        if was_active {
            self.tiling_mut().refocus_soon();
        }
        true
    }

    /// [`Workspaces::close`] without handing over the keyboard.
    fn remove(&mut self, ix: usize) -> bool {
        if self.list.len() < 2 || ix >= self.list.len() {
            return false;
        }
        self.menu = None;
        self.mover = None;
        if ix == self.active {
            // To the one on its left, as browsers do (the right one if it's first).
            self.go(if ix == 0 { 1 } else { ix - 1 });
        }
        let removed = self.list.remove(ix);
        self.recent.retain(|&id| id != removed.id);
        if self.active > ix {
            self.active -= 1;
        }
        true
    }

    /// Drag and drop: put workspace `from` (an id) where `to` is, before or
    /// after it.
    fn reorder(&mut self, from: u32, to: u32, after: bool) -> bool {
        let (Some(a), Some(_)) = (self.index_of(from), self.index_of(to)) else {
            return false;
        };
        if from == to {
            return false;
        }
        let active = self.list[self.active].id;
        let ws = self.list.remove(a);
        let b = self.index_of(to).unwrap_or(0);
        self.list.insert(if after { b + 1 } else { b }, ws);
        self.active = self.index_of(active).unwrap_or(0);
        true
    }

    fn index_of(&self, id: u32) -> Option<usize> {
        self.list.iter().position(|w| w.id == id)
    }

    /// Tag workspace `ix` with a project (or none). A workspace that shows
    /// nothing yet gets a new thread there.
    fn set_project(&mut self, ix: usize, project: Option<String>) {
        let active = ix == self.active;
        let Some(ws) = self.list.get_mut(ix) else {
            return;
        };
        let tagged = project.is_some();
        // Another tag: the shell was the old one's.
        if ws.project != project {
            ws.shell = None;
            ws.pending.clear();
        }
        ws.tiling.project.clone_from(&project);
        ws.project = project;
        if tagged && active {
            ws.tiling.new_thread_if_empty();
        }
    }

    /// Tell the host what changed of what it's told: what's shown off
    /// screen, and what the workspace on screen is about.
    pub fn publish(&mut self) {
        self.publish_offscreen();
        self.publish_context();
        self.publish_ids();
    }

    /// Publish the workspaces' ids, the one on screen first, if they changed
    /// ([`hal_sdk::workspace::IDS_CHANNEL`]).
    fn publish_ids(&mut self) {
        let ids = self.ids_on_screen_first();
        if self.sent_ids.as_ref() == Some(&ids) {
            return;
        }
        let json = Value::Array(ids.iter().map(|&id| id.to_json()).collect()).to_string();
        // Refused while rendering: the next change publishes it.
        if channels::publish(hal_sdk::workspace::IDS_CHANNEL, hal_sdk::workspace::IDS_KEY, &json)
            .is_ok()
        {
            self.sent_ids = Some(ids);
        }
    }

    /// Tell the host what the workspace on screen is about, if that changed:
    /// its project, and the thread its most recently focused pane showing
    /// one shows. Panels that open on a folder go by it rather than by the
    /// active thread, which may be one in another workspace.
    pub fn publish_context(&mut self) {
        let ws = &self.list[self.active];
        let context = (ws.project.clone(), ws.tiling.workspace_thread());
        if self.sent_context.as_ref() != Some(&context) {
            let (project, thread) = context.clone();
            host::set_workspace_context(Some(&WorkspaceContext { project, thread }));
            self.sent_context = Some(context);
        }
    }

    /// Tell the host what's shown but not on screen, if that changed: the
    /// other workspaces' tabs, and tabs behind others in this one.
    fn publish_offscreen(&mut self) {
        let mut refs: Vec<String> = Vec::new();
        for (ix, ws) in self.list.iter().enumerate() {
            if ix == self.active {
                refs.extend(ws.tiling.hidden_references());
            } else {
                refs.extend(ws.tiling.references());
            }
        }
        refs.sort_unstable();
        refs.dedup();
        if self.sent_offscreen.as_ref() != Some(&refs) {
            host::set_offscreen(&refs);
            self.sent_offscreen = Some(refs);
        }
        self.publish_kept();
    }

    /// Publish what every workspace's pane history keeps, and what's
    /// released, if that changed ([`panes::KEPT_CHANNEL`]). An empty list too: readers take
    /// no value at all to mean the layout hasn't said yet.
    fn publish_kept(&mut self) {
        self.supersede_held();
        let refs = self.published_kept();
        if self.sent_kept.as_ref() == Some(&refs) {
            return;
        }
        let json = Value::Array(refs.iter().cloned().map(Value::String).collect()).to_string();
        // Refused while rendering (the first load can come from `render`):
        // the next change publishes it.
        if channels::publish(panes::KEPT_CHANNEL, panes::KEPT_KEY, &json).is_ok() {
            self.sent_kept = Some(refs);
        }
    }

    // ---- `hal open --workspace/--pane` ------------------------------------------------

    /// Show `reference` in a workspace (`workspace`: its number from 1, its
    /// name or project, or `new` for a new one after the others) and/or a
    /// pane of one (`pane`), as `how` says. The window stays as it is unless
    /// `focus`: then it goes there, as if the user had. `places` name
    /// workspaces tagged with one. Returns where it landed, as `hal open`
    /// reports it.
    pub fn open_at(
        &mut self,
        reference: &str,
        how: How,
        workspace: Option<&str>,
        pane: Option<u32>,
        focus: bool,
        places: &Places,
    ) -> Result<String, String> {
        let ix = match self.locate(workspace, pane, places)? {
            Some(ix) => ix,
            None => self.insert_new(),
        };
        let landed = self.list[ix].tiling.put(reference, how, pane)?;
        if focus {
            self.go(ix);
            self.tiling_mut().focus_on(landed);
        }
        let label = self.label(ix, places).map(|l| format!(" ({l})")).unwrap_or_default();
        Ok(format!("workspace {}{label}, pane-{landed}", ix + 1))
    }

    /// Show `reference` for whoever `near` is, a thread asking (`hal open`
    /// from it, or a plugin it called): in the workspace showing `near`
    /// (the one on screen if it does, else the first), else the one on
    /// screen. Quietly, as [`Workspaces::open_at`] does: the window, the
    /// focus and the active thread stay as they were, unless `focus`. Left
    /// to the layout (`how` is [`How::Auto`]), it's revealed where it's
    /// shown there already, else it goes beside `near`'s pane (see
    /// [`Tiling::spot_near`]), never in place of the pane the user is in.
    pub fn open_near(
        &mut self,
        reference: &str,
        how: How,
        near: &str,
        focus: bool,
        places: &Places,
    ) -> Result<String, String> {
        let ix = self.workspace_showing(near).unwrap_or(self.active);
        let tiling = &mut self.list[ix].tiling;
        let (how, pane) = match how {
            How::Auto => tiling.spot_near(reference, near),
            How::Tab => (how, tiling.pane_of_tab(near)),
            _ => (how, None),
        };
        let landed = tiling.put(reference, how, pane)?;
        if focus {
            self.go(ix);
            self.tiling_mut().focus_on(landed);
        }
        let label = self.label(ix, places).map(|l| format!(" ({l})")).unwrap_or_default();
        Ok(format!("workspace {}{label}, pane-{landed}", ix + 1))
    }

    /// The workspace showing `reference` (in front or in a tab behind): the
    /// one on screen if it does, else the first.
    fn workspace_showing(&self, reference: &str) -> Option<usize> {
        if self.list.get(self.active).is_some_and(|ws| ws.tiling.shows(reference)) {
            return Some(self.active);
        }
        self.list.iter().position(|ws| ws.tiling.shows(reference))
    }

    /// The workspace [`Workspaces::open_at`] would put something in, and
    /// whether it has pane `pane`: `None` for a new one (`new`), else its
    /// index. Changes nothing, so `hal thread new` can check first.
    pub fn locate(
        &self,
        workspace: Option<&str>,
        pane: Option<u32>,
        places: &Places,
    ) -> Result<Option<usize>, String> {
        let ix = match (workspace, pane) {
            (Some(w), Some(_)) if w.eq_ignore_ascii_case("new") => {
                return Err(
                    "A new workspace has no panes yet: give --workspace new or --pane, not both."
                        .into(),
                );
            }
            (Some(w), None) if w.eq_ignore_ascii_case("new") => return Ok(None),
            (Some(w), _) => self.find(w, places)?,
            (None, Some(p)) => self
                .list
                .iter()
                .position(|ws| ws.tiling.has_pane(p))
                .ok_or_else(|| format!("There's no pane-{p}. `hal views` lists them."))?,
            (None, None) => self.active,
        };
        if let Some(p) = pane
            && !self.list[ix].tiling.has_pane(p)
        {
            return Err(format!("Workspace {} has no pane-{p}. `hal views` lists them.", ix + 1));
        }
        Ok(Some(ix))
    }

    /// The workspace `which` names: its number from 1, or its name or
    /// project, whatever the case.
    fn find(&self, which: &str, places: &Places) -> Result<usize, String> {
        if let Ok(n) = which.parse::<usize>() {
            return n.checked_sub(1).filter(|ix| *ix < self.list.len()).ok_or_else(|| {
                format!("There's no workspace {n}: they go from 1 to {}.", self.list.len())
            });
        }
        let named: Vec<usize> = (0..self.list.len())
            .filter(|ix| self.label(*ix, places).is_some_and(|l| l.eq_ignore_ascii_case(which)))
            .collect();
        match named.as_slice() {
            [ix] => Ok(*ix),
            [] => Err(format!("No workspace is called “{which}”. `hal views` lists them.")),
            _ => Err(format!("Several workspaces are called “{which}”: give its number.")),
        }
    }

    /// The lowest id no workspace has, so ids (and the id ranges of their
    /// trees) stay small however many come and go.
    fn free_id(&self) -> u32 {
        (0..).find(|id| self.index_of(*id).is_none()).unwrap_or(0)
    }

    /// Only expose references that the asking computer can reuse. A
    /// workspace's automatic title may be a private tab or file name.
    pub fn for_agent(&self, server: &str) -> String {
        let mut out = vec!["Workspaces (* on screen)".to_owned()];
        for (ix, ws) in self.list.iter().enumerate() {
            let mark = if ix == self.active { '*' } else { ' ' };
            out.push(format!("{mark} {}  {}", ix + 1, ws.name.as_deref().unwrap_or_default()));
            let visible = ws.tiling.panes().into_iter().map(|p| (p, ""));
            let tucked = ws.tiling.minimised_panes().iter().map(|m| (&m.pane, " (minimised)"));
            for (pane, state) in visible.chain(tucked) {
                let refs = pane
                    .tab_shows()
                    .into_iter()
                    .filter_map(|s| agent_reference(server, s))
                    .collect::<Vec<_>>();
                out.push(format!("  pane-{}{state}  {}", pane.id, refs.join("  ")));
            }
        }
        out.join("\n")
    }

    /// Every workspace, its panes and what their tabs show, for `hal views`:
    /// what `hal open --workspace/--pane` can aim at.
    pub fn describe(&self) -> String {
        let catalog = host::catalog();
        let catalog_index = CatalogIndex::new(&catalog);
        let places = Places::read();
        let mut out =
            vec!["Workspaces (* on screen; → the pane `hal open` uses there):".to_owned()];
        for (ix, ws) in self.list.iter().enumerate() {
            let mark = if ix == self.active { '*' } else { ' ' };
            out.push(format!("{mark} {}  {}", ix + 1, self.title(ix, &catalog_index, &places)));
            let target = ws.tiling.open_target();
            for pane in ws.tiling.panes() {
                let arrow = if target == Some(pane.id) { '→' } else { ' ' };
                let slot = format!("pane-{}", pane.id);
                for (t, (show, name)) in
                    pane.tab_shows().into_iter().zip(pane.tab_names()).enumerate()
                {
                    let lead = if t == 0 {
                        format!("   {arrow} {slot}")
                    } else {
                        " ".repeat(5 + slot.len())
                    };
                    let behind = if t == pane.current_tab() { "" } else { "  (a tab behind)" };
                    let named = name.map(|n| format!("  (tab named “{n}”)")).unwrap_or_default();
                    out.push(format!("{lead}  {}{named}{behind}", shown_as(&catalog, show)));
                }
            }
            for entry in ws.tiling.minimised_panes() {
                let pane = &entry.pane;
                let slot = format!("pane-{}", pane.id);
                for (t, (show, name)) in
                    pane.tab_shows().into_iter().zip(pane.tab_names()).enumerate()
                {
                    let lead =
                        if t == 0 { format!("     {slot}") } else { " ".repeat(5 + slot.len()) };
                    let state =
                        if t == pane.current_tab() { "  (minimised)" } else { "  (minimised tab)" };
                    let named = name.map(|n| format!("  (tab named “{n}”)")).unwrap_or_default();
                    out.push(format!("{lead}  {}{named}{state}", shown_as(&catalog, show)));
                }
            }
        }
        out.join("\n")
    }

    // ---- Moving a pane to another workspace -------------------------------------

    /// Pane: Move to another workspace…: the list of where pane `pane` can
    /// go (the other workspaces, then a new one), under the active tab.
    /// Not for the sidebar, which stays docked.
    pub fn open_mover(&mut self, pane: u32) {
        let tiling = self.tiling_mut();
        // The bar hangs the list; focus mode hides it.
        tiling.leave_focus_mode();
        if tiling.lift_out(pane).is_none() {
            return;
        }
        self.menu = None;
        self.mover = Some((pane, 0));
        host::set_input_text(MOVER_INPUT, "");
        host::focus_input(MOVER_INPUT);
        // Again once it's drawn: closing ⌘K hands the keyboard back late.
        host::set_timer(30, "ws-focus-mover");
        host::set_timer(250, "ws-focus-mover:again");
    }

    /// [`Workspaces::open_mover`] for the pane commands act on.
    pub fn open_mover_for_focused(&mut self) {
        let pane = self.tiling().command_pane();
        self.open_mover(pane);
    }

    /// The mover's rows: the other workspaces' places, then `None` for a
    /// new one.
    fn mover_rows(&self) -> Vec<Option<usize>> {
        (0..self.list.len()).filter(|&ix| ix != self.active).map(Some).chain([None]).collect()
    }

    fn close_mover(&mut self) {
        if self.mover.take().is_some() {
            self.tiling_mut().refocus_soon();
        }
    }

    /// Row `row` of the mover, clicked or picked with Enter.
    fn pick_mover(&mut self, row: usize) -> bool {
        let Some((pane, _)) = self.mover.take() else { return false };
        match self.mover_rows().get(row) {
            Some(&to) => self.carry(pane, to),
            None => false,
        }
    }

    /// Take pane `pane` of the workspace on screen to workspace `to` (a new
    /// one after this if `None`), going there: the ghost carries it, for the
    /// arrow keys to place, unless the workspace has only an empty pane,
    /// which it replaces. Returns whether anything changed.
    pub fn carry(&mut self, pane: u32, to: Option<usize>) -> bool {
        match self.begin_carry(pane, to) {
            Some(Carried::Landed(pane)) => {
                self.tiling_mut().arrived(pane);
                true
            }
            Some(Carried::InGhost) => {
                Tiling::show_ghost();
                true
            }
            None => false,
        }
    }

    /// [`Workspaces::carry`], without the keyboard and the glass.
    fn begin_carry(&mut self, pane: u32, to: Option<usize>) -> Option<Carried> {
        if to.is_some_and(|ix| ix == self.active || ix >= self.list.len()) {
            return None;
        }
        // Before a new workspace exists, so the sidebar doesn't leave one.
        let carried = self.tiling_mut().lift_out(pane)?;
        let from = self.list[self.active].id;
        let to = to.unwrap_or_else(|| self.insert_new());
        self.go(to);
        let tiling = self.tiling_mut();
        if let Some(empty) = tiling.lone_empty_pane() {
            tiling.leave_focus_mode();
            tiling.take_in(empty, carried);
            self.remove_from(from, pane);
            return Some(Carried::Landed(empty));
        }
        tiling.carry_in(carried, from);
        Some(Carried::InGhost)
    }

    /// Enter on the ghost carrying a pane: put it there, and take it from
    /// where it came from. Returns where it landed.
    fn land(&mut self) -> Option<u32> {
        let Landed { pane, from, from_pane } = self.tiling_mut().place_incoming()?;
        self.remove_from(from, from_pane);
        Some(pane)
    }

    /// Escape on the ghost carrying a pane: nothing moves, and the window
    /// goes back to where it came from. Returns whether it went back.
    fn cancel_carry(&mut self) -> bool {
        let from = self.tiling().carried_from();
        self.tiling_mut().settle();
        from.and_then(|id| self.index_of(id)).is_some_and(|ix| self.go(ix))
    }

    /// Pane `pane` of workspace `from` (an id) has gone to another: it
    /// closes there, and so does the workspace if that was its last pane.
    fn remove_from(&mut self, from: u32, pane: u32) {
        let Some(ix) = self.index_of(from) else { return };
        if self.list[ix].tiling.is_last_pane(pane) {
            self.remove(ix);
        } else {
            self.list[ix].tiling.remove_moved(pane);
        }
    }

    // ---- The tab menu -------------------------------------------------------------

    /// Open (or close) workspace `id`'s tab menu, with its name field focused.
    fn toggle_menu(&mut self, id: u32) {
        if self.menu.as_ref().is_some_and(|(m, _)| *m == id) {
            self.menu = None;
            self.tiling_mut().refocus_soon();
            return;
        }
        self.menu = Some((id, None));
        let name = self.index_of(id).and_then(|ix| self.list[ix].name.clone()).unwrap_or_default();
        host::set_input_text(NAME_INPUT, &name);
        // Opened at its top, not where the last menu was scrolled to.
        host::scroll_to_child(MENU_ROWS, 0);
        host::set_timer(30, "ws-focus-name");
    }

    fn menu_rows(&self, places: &Places) -> Vec<MenuRow> {
        let prefs = host::all_project_settings();
        let mut rows = vec![MenuRow::Project(None, "No project".into(), None, None)];
        rows.extend(places.projects.iter().cloned().map(|p| {
            let initials = prefs
                .iter()
                .find(|(path, _)| path == &p.path)
                .and_then(|(_, s)| s.initials.clone());
            let image = project_icon_image(&p, initials.as_deref()).map(str::to_owned);
            MenuRow::Project(Some(p.path), p.name, image, initials)
        }));
        // Then each paired computer's projects, under its heading.
        rows.extend(
            remote::remote_rows(places.computers(), |server| places.share(server))
                .into_iter()
                .map(MenuRow::Remote),
        );
        if self.has_tabs() {
            rows.push(MenuRow::Close);
        }
        rows
    }

    fn close_menu(&mut self) {
        self.menu = None;
        self.tiling_mut().refocus_soon();
    }

    /// Save the name typed in the menu's field.
    fn rename(&mut self, id: u32, text: &str) {
        if let Some(ix) = self.index_of(id) {
            let name = text.trim();
            self.list[ix].name = (!name.is_empty()).then(|| name.to_owned());
        }
    }

    /// Pick `choice` in workspace `id`'s menu, if the menu still offers it.
    fn pick(&mut self, id: u32, choice: MenuChoice) -> bool {
        let Some(ix) = self.index_of(id) else {
            return false;
        };
        if !choice.offered(&self.menu_rows(&Places::read())) {
            // Gone since it was drawn: pick nothing, and drop the stale
            // highlight so the next Enter can't land on it either.
            if let Some((menu, picked)) = &mut self.menu
                && *menu == id
            {
                *picked = None;
            }
            return false;
        }
        match choice {
            // A local folder, or the full qualified id of a paired
            // computer's project.
            MenuChoice::Project(project) => {
                self.close_menu();
                self.set_project(ix, project);
                true
            }
            MenuChoice::Close => self.close(ix),
        }
    }

    /// Open the active workspace's tab menu (a command, so it has a key).
    pub fn menu_for_active(&mut self) {
        let id = self.list[self.active].id;
        self.toggle_menu(id);
    }

    // ---- Events -----------------------------------------------------------------

    /// A tab bar event. Returns `None` if it isn't one (the tiling's, then),
    /// else whether anything worth saving changed.
    pub fn handle(&mut self, event: &UiEvent) -> Option<bool> {
        match event {
            UiEvent::Action(action) => {
                let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
                let id: Option<u32> = arg.split(':').next().and_then(|s| s.parse().ok());
                Some(match (name, id) {
                    ("ws-go", Some(id)) => match self.index_of(id) {
                        Some(ix) => self.switch(ix),
                        None => false,
                    },
                    ("ws-new", _) => {
                        self.add();
                        true
                    }
                    ("ws-menu", Some(id)) => {
                        self.toggle_menu(id);
                        false
                    }
                    ("ws-close-menu", _) => {
                        self.menu = None;
                        false
                    }
                    ("ws-close", Some(id)) => match self.index_of(id) {
                        Some(ix) => self.close(ix),
                        None => false,
                    },
                    ("ws-pick", Some(id)) => {
                        let choice = arg.split_once(':').and_then(|(_, c)| MenuChoice::parse(c));
                        choice.is_some_and(|choice| self.pick(id, choice))
                    }
                    // The pane menu's Move to another workspace….
                    ("ws-move-pane", Some(pane)) => {
                        self.open_mover(pane);
                        false
                    }
                    ("ws-move-to", Some(row)) => self.pick_mover(row as usize),
                    ("ws-close-mover", _) => {
                        self.close_mover();
                        false
                    }
                    _ => return None,
                })
            }
            UiEvent::Dropped(drop) => {
                // A pane dragged by its name onto a workspace's tab, or the +.
                if let Some(pane) = drop.payload.strip_prefix("pane:").and_then(|s| s.parse().ok())
                {
                    let to = match drop.action.strip_prefix("ws-drop:") {
                        Some(id) => Some(id.parse().ok().and_then(|id| self.index_of(id))?),
                        None if drop.action == "ws-new-drop" => None,
                        None => return None,
                    };
                    return Some(self.carry(pane, to));
                }
                let from = drop.payload.strip_prefix("ws:").and_then(|s| s.parse().ok())?;
                let to = drop.action.strip_prefix("ws-drop:").and_then(|s| s.parse().ok())?;
                let after = matches!(drop.edge, DropEdge::Right | DropEdge::Bottom)
                    || (drop.edge == DropEdge::Center && self.index_of(from) < self.index_of(to));
                Some(self.reorder(from, to, after))
            }
            // The ghost carrying a pane in: Enter lands it (and closes its
            // old place), Escape goes back. The arrows are the tiling's.
            UiEvent::InputKey((state, key))
                if state.id == GHOST_INPUT
                    && self.tiling().carried_from().is_some()
                    && (key == "enter" || key == "escape") =>
            {
                if key == "enter" {
                    let landed = self.land();
                    if let Some(pane) = landed {
                        self.tiling_mut().arrived(pane);
                    }
                    Some(landed.is_some())
                } else {
                    let back = self.cancel_carry();
                    // Back to the pane it would have moved (or still here,
                    // if its workspace is gone).
                    self.tiling_mut().refocus_soon();
                    Some(back)
                }
            }
            UiEvent::InputChanged(state) if state.id == MOVER_INPUT => {
                // It only takes keys: what's typed goes nowhere.
                if !state.text.is_empty() {
                    host::set_input_text(MOVER_INPUT, "");
                }
                Some(false)
            }
            UiEvent::InputKey((state, key)) if state.id == MOVER_INPUT => {
                let Some((pane, picked)) = self.mover else {
                    return Some(false);
                };
                let last = self.mover_rows().len().saturating_sub(1);
                Some(match key.as_str() {
                    "down" => {
                        self.mover = Some((pane, (picked + 1).min(last)));
                        false
                    }
                    "up" => {
                        self.mover = Some((pane, picked.saturating_sub(1)));
                        false
                    }
                    "enter" => self.pick_mover(picked),
                    "escape" => {
                        self.close_mover();
                        false
                    }
                    _ => false,
                })
            }
            UiEvent::Timer(token) if token.starts_with("ws-focus-mover") => {
                if self.mover.is_some() {
                    host::focus_input(MOVER_INPUT);
                }
                Some(false)
            }
            UiEvent::InputChanged(state) if state.id == NAME_INPUT => {
                if let Some((id, _)) = self.menu {
                    self.rename(id, &state.text);
                }
                Some(true)
            }
            UiEvent::InputKey((state, key)) if state.id == NAME_INPUT => {
                let Some((id, picked)) = self.menu.clone() else {
                    return Some(false);
                };
                Some(match key.as_str() {
                    "down" | "up" => {
                        let rows = self.menu_rows(&Places::read());
                        let next = step_choice(&rows, picked.as_ref(), key == "down");
                        // Keep the highlight in view; back at the name, the top.
                        let child = next.as_ref().and_then(|c| menu_child(&rows, c)).unwrap_or(0);
                        host::scroll_to_child(MENU_ROWS, u32::try_from(child).unwrap_or(u32::MAX));
                        self.menu = Some((id, next));
                        false
                    }
                    "enter" => match picked {
                        Some(choice) => self.pick(id, choice),
                        None => {
                            self.close_menu();
                            false
                        }
                    },
                    "escape" => {
                        self.close_menu();
                        false
                    }
                    _ => false,
                })
            }
            UiEvent::Timer(token) if token == "ws-focus-name" => {
                // Selected, so typing replaces the name.
                host::select_input(NAME_INPUT);
                Some(false)
            }
            _ => None,
        }
    }

    // ---- Drawing ------------------------------------------------------------------

    /// What workspace `ix`'s tab says: its name, else its project's, else
    /// what its focused pane shows.
    fn title(&self, ix: usize, catalog: &CatalogIndex<'_>, places: &Places) -> String {
        self.label(ix, places).unwrap_or_else(|| self.list[ix].tiling.command_title(catalog))
    }

    /// Workspace `ix`'s name, else its project's: what `--workspace <name>`
    /// matches.
    fn label(&self, ix: usize, places: &Places) -> Option<String> {
        let ws = &self.list[ix];
        if let Some(name) = &ws.name {
            return Some(name.clone());
        }
        let path = ws.project.as_ref()?;
        // A paired computer's project: its name there, else its folder's.
        if let Some(tag) = places.remote_tag(path) {
            return Some(tag.name);
        }
        Some(
            (places.projects.iter().find(|p| &p.path == path).map(|p| p.name.clone()))
                .unwrap_or_else(|| {
                    path.rsplit('/').find(|s| !s.is_empty()).unwrap_or(path).to_owned()
                }),
        )
    }

    /// The most pressing status among what workspace `ix`'s panes show:
    /// waiting for you, then failed, working, done, subthreads working,
    /// waiting on subagents, background processes.
    fn badge(&self, ix: usize, statuses: &Statuses) -> Option<EntryStatus> {
        let rank = |kind: StatusKind| match kind {
            StatusKind::Attention | StatusKind::Question | StatusKind::Decision => 0,
            StatusKind::Failed => 1,
            StatusKind::Working => 2,
            StatusKind::Done => 3,
            StatusKind::SubthreadsWorking => 4,
            StatusKind::Waiting => 5,
            StatusKind::Background => 6,
            StatusKind::Info => 7,
        };
        (self.list[ix].tiling.references().iter())
            .filter_map(|r| statuses.status(r))
            .min_by_key(|s| rank(s.kind))
    }

    /// Whether `render_bar` needs `Places::read()` and `all_project_settings()`.
    pub(crate) fn bar_needs_places(&self) -> bool {
        self.menu.is_some() || self.list.iter().any(|ws| ws.project.is_some())
    }

    /// The tab bar, in the title bar beside the traffic lights. It has no
    /// line under it: the gap above the panes sets them apart. `trailing`
    /// goes at its right end (the update button).
    pub fn render_bar(
        &self,
        catalog: &CatalogIndex<'_>,
        activity: &std::collections::HashMap<String, host::ThreadState>,
        trailing: Option<El>,
    ) -> El {
        let needs_places = self.bar_needs_places();
        let places = if needs_places { Places::read() } else { Places::with(Vec::new()) };
        let prefs = if needs_places { host::all_project_settings() } else { Vec::new() };
        let statuses = Statuses::from_shared(catalog, activity);
        let mut tabs = div().flex_row().items_center().gap(2.).min_w_0().overflow_hidden();
        for ix in 0..self.list.len() {
            tabs = tabs.child(self.tab(ix, catalog, &statuses, &places, &prefs));
        }
        div()
            .h(TITLEBAR_H)
            .flex_none()
            .flex_row()
            .items_center()
            .gap(4.)
            // Off the Mac the first tab lines up with the sidebar.
            .pl(title_row_left(8.))
            .pr(title_row_right(8.))
            // No fill: the window shows, and the focused pane's glow fades
            // out over it rather than stopping at the bar.
            .window_drag()
            .child(tabs)
            .child(
                div()
                    .flex_none()
                    .size(24.)
                    .rounded(6.)
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .text_color("text-faint")
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .tooltip(format!(
                        "New workspace  {}",
                        hal_sdk::util::mac_or("⌘⇧T", "cmd-shift-t")
                    ))
                    .on_click("ws-new")
                    // A pane dropped here moves to a new workspace.
                    .drop_target("ws-new-drop")
                    .child(icon("plus").size(14.)),
            )
            .when_some(trailing, |d, el| d.child(div().flex_1()).child(el))
    }

    /// Workspace `ix`'s tab: click to go there, right-click for its menu,
    /// middle-click to close it, drag to reorder.
    fn tab(
        &self,
        ix: usize,
        catalog: &CatalogIndex<'_>,
        statuses: &Statuses<'_>,
        places: &Places,
        prefs: &[(String, ProjectSettings)],
    ) -> El {
        let ws = &self.list[ix];
        let active = ix == self.active;
        let title = self.title(ix, catalog, places);
        let remote = ws.project.as_deref().and_then(|tag| places.remote_tag(tag));
        // What it's about, before its key: a paired computer's project says
        // where it is.
        let about = match &remote {
            Some(tag) if ws.name.is_some() => format!("{title} — {}", tag.tooltip()),
            Some(tag) => tag.tooltip(),
            None => title.clone(),
        };
        // What's going on in it, on the active tab too, so a tab doesn't
        // change width as it's picked.
        let badge = self.badge(ix, statuses);
        let digit = (ix < WORKSPACE_NUMBERS).then(|| {
            hal_sdk::util::pretty_keys(&format!("cmd-shift-{}", (ix + 1) % WORKSPACE_NUMBERS))
        });
        div()
            .relative()
            .flex_row()
            .items_center()
            .gap(6.)
            // Grows with the text size, as pane tabs do.
            .min_h(28.)
            .py(2.)
            .pl(10.)
            .pr(if self.has_tabs() { 4. } else { 10. })
            .min_w(64.)
            .max_w(MAX_TAB_W)
            .rounded(7.)
            .text_sm()
            // Every tab has the border, so the active one's doesn't make it
            // wider and nudge the titles; only the active one shows it.
            .border_1()
            .when(active, |d| d.bg("surface-raised").border_color("border").text_color("text"))
            .when(!active, |d| {
                d.border_color(faded("border", 0.))
                    .text_color("text-muted")
                    .hover(|s| s.bg("surface-hover").text_color("text"))
            })
            .tooltip(match &digit {
                Some(d) => format!("{about}  {d}"),
                None => about,
            })
            .on_click(action("ws-go", ws.id))
            .on_right_click(action("ws-menu", ws.id))
            .on_middle_click(action("ws-close", ws.id))
            .draggable(format!("ws:{}", ws.id))
            .drop_target(action("ws-drop", ws.id))
            .when_some(badge, |d, status| {
                d.child(div().text_color(status_color(status.kind)).child(status_mark(&status)))
            })
            .when_some(remote.as_ref(), |d, tag| {
                // B's project icon file is on B: its initials.
                d.child(project_icon_with_initials(&tag.name, None, None, 16.))
            })
            .when_some(ws.project.as_ref().filter(|_| remote.is_none()), |d, path| {
                let project = places.projects.iter().find(|p| &p.path == path);
                let initials =
                    prefs.iter().find(|(p, _)| p == path).and_then(|(_, s)| s.initials.as_deref());
                // A project no longer listed: its folder's name.
                let name = project.map_or_else(
                    || path.rsplit('/').find(|s| !s.is_empty()).unwrap_or(path).to_owned(),
                    |p| p.name.clone(),
                );
                let image = project.and_then(|p| project_icon_image(p, initials));
                d.child(project_icon_with_initials(&name, initials, image, 16.))
            })
            .child(div().flex_1().min_w_0().truncate().child(title.clone()))
            // Which computer it's on, with its connection dot; or that the
            // computer was forgotten, or the project isn't there any more.
            .when_some(remote.as_ref(), |d, tag| d.child(tag_mark(tag, places, active)))
            .when(self.has_tabs(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .size(18.)
                        .rounded(4.)
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .text_color("text-faint")
                        .hover(|s| s.bg("surface-hover").text_color("text"))
                        .tooltip("Close workspace")
                        .on_click(action("ws-close", ws.id))
                        .child(icon("x").size(11.)),
                )
            })
            .when(self.menu.as_ref().is_some_and(|(m, _)| *m == ws.id), |d| {
                d.child(self.menu(ws, &title, places))
            })
            .when(active && self.mover.is_some(), |d| d.child(self.mover_menu(catalog, places)))
    }

    /// Pane: Move to another workspace…'s list: the other workspaces, then
    /// a new one. ↑ ↓ and Enter, or a click; Escape closes it.
    fn mover_menu(&self, catalog: &CatalogIndex<'_>, places: &Places) -> El {
        let picked = self.mover.map_or(0, |(_, p)| p);
        let mut menu = ui::menu_frame(OverlayAnchor::BelowLeft, "ws-close-mover")
            .id("ws-mover-menu")
            .w(280.)
            .child(
                div().size(0.).overflow_hidden().opacity(0.).child(
                    text_input(MOVER_INPUT, "")
                        .max_lines(1)
                        .intercept(&["up", "down", "enter", "escape"]),
                ),
            )
            .child(ui::menu_heading("Move pane to workspace"));
        for (row, to) in self.mover_rows().into_iter().enumerate() {
            let label = match to {
                Some(ix) => self.title(ix, catalog, places),
                None => "New workspace".to_owned(),
            };
            if to.is_none() {
                menu = menu.child(ui::menu_separator());
            }
            let mut item = ui::menu_item(label)
                .highlighted(picked == row)
                .on_click(format!("ws-move-to:{row}"));
            if to.is_none() {
                item = item.icon("plus");
            }
            menu = menu.child(item);
        }
        menu
    }

    /// A tab's menu: its name, its project (here or on a paired computer),
    /// closing it.
    fn menu(&self, ws: &Workspace, title: &str, places: &Places) -> El {
        let picked = self.menu.as_ref().and_then(|(_, p)| p.as_ref());
        let menu = ui::menu_frame(OverlayAnchor::BelowLeft, "ws-close-menu")
            .id("ws-menu")
            .w(280.)
            .child(
                div()
                    .flex_none()
                    .px(8.)
                    .py(6.)
                    .rounded(6.)
                    .border_1()
                    .border_color(if picked.is_none() { "accent" } else { "border" })
                    .child(
                        text_input(NAME_INPUT, title)
                            .max_lines(1)
                            .intercept(&["up", "down", "enter", "escape"]),
                    ),
            )
            .child(ui::menu_heading("Project"));
        // Many projects scroll, the name field and heading staying put.
        let mut rows = div().flex_col().max_h(420.).scroll_y().id(MENU_ROWS);
        for item in self.menu_rows(places) {
            let (label, selected, badge) = match &item {
                MenuRow::Remote(RemoteRow::Computer { server, name, connecting }) => {
                    rows = rows.child(computer_heading(server, name, *connecting, places));
                    continue;
                }
                MenuRow::Remote(RemoteRow::Project { id, name, path, offline }) => {
                    let mut entry = ui::menu_item(name.clone());
                    if *offline {
                        // What it shared last: greyed, still pickable.
                        entry = entry.color("text-muted");
                    }
                    let entry = entry
                        .leading(project_icon_with_initials(name, None, None, 16.))
                        .detail(path.clone())
                        .tooltip(format!("{name} ({path})"))
                        .selected(ws.project.as_deref() == Some(id.as_str()))
                        .highlighted(item.choice().as_ref() == picked && picked.is_some())
                        .on_click(MenuChoice::Project(Some(id.clone())).action(ws.id));
                    rows = rows.child(entry);
                    continue;
                }
                MenuRow::Project(path, name, image, initials) => (
                    name.clone(),
                    ws.project == *path,
                    path.is_some().then(|| {
                        project_icon_with_initials(name, initials.as_deref(), image.as_deref(), 16.)
                    }),
                ),
                MenuRow::Close => {
                    rows = rows.child(ui::menu_separator());
                    ("Close workspace".to_owned(), false, None)
                }
            };
            let choice = item.choice();
            let mut entry = ui::menu_item(label)
                .selected(selected)
                .highlighted(picked.is_some() && choice.as_ref() == picked);
            if let Some(choice) = choice {
                entry = entry.on_click(choice.action(ws.id));
            }
            if let Some(badge) = badge {
                entry = entry.leading(badge);
            }
            rows = rows.child(entry);
        }
        menu.child(rows)
    }
}

// ---- Saving ----------------------------------------------------------------------------

impl Persist for Workspaces {
    fn to_json(&self) -> Value {
        let list = self
            .list
            .iter()
            .map(|ws| {
                let mut map = std::collections::BTreeMap::new();
                map.insert("id".into(), ws.id.to_json());
                map.insert("name".into(), ws.name.to_json());
                map.insert("project".into(), ws.project.to_json());
                if let Some(shell) = &ws.shell {
                    map.insert("shell".into(), shell.to_json());
                }
                map.insert("tiling".into(), ws.tiling.to_json());
                Value::Object(map)
            })
            .collect();
        let mut map = std::collections::BTreeMap::new();
        map.insert("active".into(), self.active.to_json());
        map.insert("list".into(), Value::Array(list));
        map.insert("recent".into(), self.recent.to_json());
        if !self.released.is_empty() {
            map.insert("released".into(), self.released.to_json());
        }
        Value::Object(map)
    }

    fn from_json(value: &Value) -> Option<Self> {
        let mut list: Vec<Workspace> = Vec::new();
        let saved_active = value.get("active").and_then(usize::from_json).unwrap_or(0);
        // `active` counts the saved list; it moves down past what's skipped.
        let mut active = None;
        for (ix, item) in value.get("list")?.as_array()?.iter().enumerate() {
            if item.as_object().is_none() {
                continue;
            }
            if ix <= saved_active {
                active = Some(list.len());
            }
            // A tree this build can't read leaves the workspace (its name,
            // project and place in the list) with a fresh layout.
            let tiling = item.get("tiling").and_then(Tiling::from_json).unwrap_or_default();
            let id = item.get("id").and_then(u32::from_json).unwrap_or(0);
            // Ids must be unique and keep their trees' ranges in u32 (a
            // hand-edited file): anything else gets the lowest free one.
            let taken = |id: u32| list.iter().any(|w| w.id == id);
            let id = if taken(id) || id >= u32::MAX / SPAN {
                (0..).find(|id| !taken(*id)).unwrap_or(0)
            } else {
                id
            };
            let mut ws = Workspace::new(id, tiling);
            ws.name = item.get("name").and_then(Option::<String>::from_json).flatten();
            ws.project = item.get("project").and_then(Option::<String>::from_json).flatten();
            ws.tiling.project.clone_from(&ws.project);
            // Kept only with the tag it was made for.
            ws.shell = item
                .get("shell")
                .and_then(shell::Shell::from_json)
                .filter(|s| ws.project.as_deref() == Some(s.project.as_str()));
            list.push(ws);
        }
        if list.is_empty() {
            return None;
        }
        let active = active.unwrap_or(0).min(list.len() - 1);
        let mut seen = std::collections::BTreeSet::from([list[active].id]);
        let mut recent = value.get("recent").and_then(Vec::<u32>::from_json).unwrap_or_default();
        recent.retain(|id| list.iter().any(|ws| ws.id == *id) && seen.insert(*id));
        recent.insert(0, list[active].id);
        let mut released =
            value.get("released").and_then(Vec::<String>::from_json).unwrap_or_default();
        released.retain(|r| crate::membership::is_terminal(r));
        released.sort_unstable();
        released.dedup();
        Some(Workspaces {
            list,
            active,
            recent,
            menu: None,
            mover: None,
            sent_offscreen: None,
            sent_kept: None,
            sent_ids: None,
            sent_context: None,
            released,
            released_overflow_logged: false,
            asked: None,
        })
    }
}

/// A paired computer's heading in the tab menu: its mark and name, not
/// pickable; "Connecting…" until it has sent its projects since launch.
fn computer_heading(server: &str, name: &str, connecting: bool, places: &Places) -> El {
    // As `ui::menu_heading_with_hint`: the name in medium, the hint plain.
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(8.)
        .pt(8.)
        .pb(3.)
        .text_xs()
        .text_color("text-faint")
        .children(places.computers().mark_on(server, "surface-raised"))
        .child(div().flex_1().min_w_0().medium().truncate().tooltip(name).child(name.to_owned()))
        .when(connecting, |d| d.child(div().flex_none().nowrap().child("Connecting…")))
}

/// Beside a remote-tagged workspace's title: its computer's mark (with the
/// connection dot), with a warning colour when the project isn't there any
/// more; "forgotten" once the computer is.
fn tag_mark(tag: &remote::RemoteTag, places: &Places, active: bool) -> El {
    // The dot's edge in the tab's own colour (the active one's is raised).
    let cutout = if active { "surface-raised" } else { "surface" };
    let mark = match tag.state {
        TagState::Forgotten => None,
        TagState::Here | TagState::Gone => places.computers().mark_on(&tag.server, cutout),
    };
    match mark {
        // Clear of the dot, which stands out past the mark's corner.
        Some(mark) if tag.state == TagState::Gone => div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(5.)
            .child(mark)
            .child(icon("alert").size(11.).text_color("warning")),
        Some(mark) => mark,
        None => div()
            .flex_none()
            .px(5.)
            .py(1.)
            .rounded(4.)
            .border_1()
            .border_color("border")
            .text_xs()
            .text_color("text-muted")
            .child("forgotten"),
    }
}

fn agent_reference(server: &str, show: &str) -> Option<String> {
    if let Some(rest) = show.strip_prefix("thread:remote:") {
        let (origin, thread) = rest.split_once(':')?;
        return (server == origin).then(|| format!("thread:{thread}"));
    }
    let (origin, reference) = hal_sdk::remote::computer_reference(show)?;
    (server == origin).then(|| reference.to_owned())
}

/// What a pane's tab shows, for `hal views`: the reference, and its title
/// when something names it.
fn shown_as(catalog: &[CatalogItem], show: &str) -> String {
    match show {
        "" => "(empty: its picker asks what to show)".into(),
        "thread:" => "thread: (stands for the active thread)".into(),
        _ => match catalog.iter().find(|i| i.entry.reference == show) {
            Some(item) if !item.entry.title.is_empty() => format!("{show}  “{}”", item.entry.title),
            _ => show.to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_hides_local_and_other_computers_tabs() {
        assert_eq!(agent_reference("a", "file:/app/main.rs"), None);
        assert_eq!(agent_reference("a", "remote:b:file:/app/main.rs"), None);
        assert_eq!(agent_reference("a", "thread:remote:b:t"), None);
        assert_eq!(agent_reference("a", "thread:remote:a:t").as_deref(), Some("thread:t"));
        assert_eq!(
            agent_reference("a", "remote:a:file:/app/main.rs#ctx={}").as_deref(),
            Some("file:/app/main.rs")
        );
        let mut w = three();
        w.list[0].name = Some("Demo".into());
        let views = w.for_agent("a");
        assert!(views.contains("Demo") && views.contains("pane-"));
        assert!(!views.contains("thread:"));
    }

    fn three() -> Workspaces {
        let mut w = Workspaces::default();
        w.list.push(Workspace::new(1, Tiling::for_workspace(SPAN, None)));
        w.list.push(Workspace::new(2, Tiling::for_workspace(2 * SPAN, None)));
        w
    }

    #[test]
    fn workspace_recency_survives_saving_reordering_and_removal() {
        let mut ws = three();
        assert!(ws.go(2));
        assert!(ws.go(1));
        assert!(ws.reorder(0, 2, true));
        assert_eq!(ws.recent, [1, 2, 0]);
        let mut restored = Workspaces::from_json(&ws.to_json()).unwrap();
        assert_eq!(restored.active_id(), 1);
        assert_eq!(restored.recent, [1, 2, 0]);
        assert_eq!(
            restored.others_by_recency().map(|ix| restored.list[ix].id).collect::<Vec<_>>(),
            [2, 0]
        );
        assert!(restored.remove(restored.index_of(2).unwrap()));
        assert_eq!(restored.recent, [1, 0]);
        assert!(restored.remove(restored.active));
        assert_eq!(restored.recent, [0]);
    }

    #[test]
    fn workspace_recency_loads_from_old_layout_and_repairs_stale_ids() {
        let mut ws = three();
        ws.go(2);
        let Value::Object(mut saved) = ws.to_json() else { panic!() };
        saved.remove("recent");
        let old = Workspaces::from_json(&Value::Object(saved.clone())).unwrap();
        assert_eq!(old.recent, [2]);
        assert_eq!(old.others_by_recency().collect::<Vec<_>>(), [0, 1]);
        saved.insert("recent".into(), vec![101u32, 1, 2, 1].to_json());
        let repaired = Workspaces::from_json(&Value::Object(saved)).unwrap();
        assert_eq!(repaired.recent, [2, 1]);
        assert_eq!(repaired.others_by_recency().collect::<Vec<_>>(), [1, 0]);
    }

    #[test]
    fn workspace_badge_ranks_working_subthreads_after_done_before_subagents() {
        let mut w = three();
        let tiling = &mut w.list[0].tiling;
        let remote = "thread:remote:0123456789abcdef:r";
        for (ix, show) in ["thread:a", "thread:b", "thread:c", remote].into_iter().enumerate() {
            let how = if ix == 0 { How::Replace } else { How::Tab };
            assert!(tiling.put(show, how, None).is_ok());
        }
        // Threads' statuses come from the host's activity, not the catalog.
        let state = |kind| host::ThreadState {
            status: Some(EntryStatus { kind, label: String::new() }),
            running: false,
            waiting: None,
            idle_unseen: false,
            subthreads_working: 0,
            subthreads_waiting: None,
        };
        let badge = |states: &[(&str, StatusKind)]| {
            let empty = CatalogIndex::default();
            let activity = states.iter().map(|&(id, k)| (id.to_owned(), state(k))).collect();
            w.badge(0, &Statuses::from_shared(&empty, &activity)).map(|s| s.kind)
        };
        let mut states = [
            ("a", StatusKind::Background),
            ("b", StatusKind::Waiting),
            ("c", StatusKind::SubthreadsWorking),
        ];
        assert_eq!(badge(&states), Some(StatusKind::SubthreadsWorking));
        states[0].1 = StatusKind::Done;
        assert_eq!(badge(&states), Some(StatusKind::Done));
        // A paired computer's thread counts like this Mac's.
        let with_remote = [states[0], ("remote:0123456789abcdef:r", StatusKind::Question)];
        assert_eq!(badge(&with_remote), Some(StatusKind::Question));
    }

    #[test]
    fn a_gone_thread_off_screen_is_no_longer_shown() {
        let mut w = three();
        let show = |t: &mut Tiling| assert!(t.put("thread:x", How::Replace, None).is_ok());
        show(&mut w.list[0].tiling);
        show(&mut w.list[1].tiling);
        assert!(w.list[1].tiling.references().contains(&"thread:x".to_owned()));
        assert!(w.blank_offscreen("x"));
        assert!(!w.list[1].tiling.references().contains(&"thread:x".to_owned()));
        // The one on screen is `fix_threads`' to point elsewhere as it draws.
        assert!(w.list[0].tiling.references().contains(&"thread:x".to_owned()));
        assert!(!w.blank_offscreen("x"));
    }

    #[test]
    fn an_unreadable_tree_keeps_its_workspace_and_the_active_one() {
        let mut w = three();
        w.list[1].name = Some("broken".into());
        let Value::Object(mut map) = w.to_json() else { panic!() };
        let Some(Value::Array(list)) = map.get_mut("list") else { panic!() };
        if let Some(Value::Object(ws)) = list.get_mut(1) {
            ws.insert("tiling".into(), Value::String("not a tree".into()));
        }
        // Something that isn't a workspace at all, before them.
        list.insert(0, Value::Null);
        // The third workspace, counting the junk.
        map.insert("active".into(), 3usize.to_json());
        let back = Workspaces::from_json(&Value::Object(map)).unwrap();
        assert_eq!(ids(&back), [0, 1, 2]);
        assert_eq!(back.list[1].name.as_deref(), Some("broken"));
        assert_eq!(back.active, 2);
    }

    fn ids(w: &Workspaces) -> Vec<u32> {
        w.list.iter().map(|ws| ws.id).collect()
    }

    #[test]
    fn workspace_ids_put_the_one_on_screen_first() {
        let mut w = three();
        assert_eq!(w.ids_on_screen_first(), [0, 1, 2]);
        w.active = 1;
        assert_eq!(w.ids_on_screen_first(), [1, 0, 2]);
    }

    #[test]
    fn open_at_lands_in_a_workspace_without_going_there() {
        let mut w = three();
        let pane = 2 * SPAN + 1;
        // By number: its one pane is empty, so it shows it there.
        assert_eq!(
            w.open_at("thread:a", How::Auto, Some("3"), None, false, &Places::with(Vec::new())),
            Ok(format!("workspace 3, pane-{pane}"))
        );
        assert_eq!(w.active, 0);
        assert!(w.list[2].tiling.shows("thread:a"));
        // By pane: the workspace is the one that has it.
        assert!(
            w.open_at("thread:b", How::Tab, None, Some(pane), false, &Places::with(Vec::new()))
                .is_ok()
        );
        assert_eq!(w.list[2].tiling.panes()[0].tab_shows(), ["thread:a", "thread:b"]);
        // By name, whatever the case.
        w.list[1].name = Some("Workers".into());
        let landed = w.open_at(
            "thread:c",
            How::Auto,
            Some("workers"),
            None,
            false,
            &Places::with(Vec::new()),
        );
        assert_eq!(landed, Ok(format!("workspace 2 (Workers), pane-{}", SPAN + 1)));
        // Nothing that isn't there.
        assert!(
            w.open_at(
                "thread:d",
                How::Auto,
                Some("1"),
                Some(pane),
                false,
                &Places::with(Vec::new())
            )
            .is_err()
        );
        assert!(
            w.open_at("thread:d", How::Auto, None, Some(99), false, &Places::with(Vec::new()))
                .is_err()
        );
        assert!(
            w.open_at("thread:d", How::Auto, Some("4"), None, false, &Places::with(Vec::new()))
                .is_err()
        );
        assert!(
            w.open_at("thread:d", How::Auto, Some("0"), None, false, &Places::with(Vec::new()))
                .is_err()
        );
        assert!(
            w.open_at("thread:d", How::Auto, Some("nope"), None, false, &Places::with(Vec::new()))
                .is_err()
        );
        assert!(
            w.open_at(
                "thread:d",
                How::Auto,
                Some("new"),
                Some(pane),
                false,
                &Places::with(Vec::new())
            )
            .is_err()
        );
        assert_eq!(w.list.len(), 3);
        // Checking first changes nothing.
        assert_eq!(w.locate(Some("new"), None, &Places::with(Vec::new())), Ok(None));
        assert_eq!(w.locate(None, Some(pane), &Places::with(Vec::new())), Ok(Some(2)));
        assert_eq!(w.list.len(), 3);
        // `new`: one more after the others, still not gone to.
        let landed = w
            .open_at("thread:e", How::Auto, Some("new"), None, false, &Places::with(Vec::new()))
            .unwrap();
        assert!(landed.starts_with("workspace 4,"), "{landed}");
        assert_eq!((w.list.len(), w.active), (4, 0));
        assert!(w.list[3].tiling.shows("thread:e"));
        assert_eq!(w.list[3].tiling.sidebar_width(), w.tiling().sidebar_width());
    }

    #[test]
    fn each_tree_has_its_own_ids() {
        let w = three();
        assert!(w.list[1].tiling.base() == SPAN && w.list[2].tiling.base() == 2 * SPAN);
        assert!(w.list[1].tiling.references().is_empty());
    }

    #[test]
    fn reordering_keeps_the_active_one() {
        let mut w = three();
        w.active = 0;
        assert!(w.reorder(0, 2, true));
        assert_eq!(ids(&w), [1, 2, 0]);
        assert_eq!(w.list[w.active].id, 0);
        assert!(w.reorder(0, 1, false));
        assert_eq!(ids(&w), [0, 1, 2]);
        assert!(!w.reorder(1, 1, false));
    }

    #[test]
    fn round_trips_through_json() {
        let mut w = three();
        w.list[1].name = Some("Docs".into());
        w.list[2].project = Some("/p".into());
        w.active = 2;
        let back = Workspaces::from_json(&w.to_json()).unwrap();
        assert_eq!(ids(&back), [0, 1, 2]);
        assert_eq!(back.active, 2);
        assert_eq!(back.list[1].name.as_deref(), Some("Docs"));
        assert_eq!(back.list[2].tiling.project.as_deref(), Some("/p"));
        assert_eq!(back.list[2].tiling.base(), 2 * SPAN);
    }

    /// A paired computer's project is saved as its qualified id in the same
    /// field, and loads back as it was. A file from before (a local path, no
    /// `shell`) loads as before; one with a `shell` record (stage 3) keeps
    /// its tag.
    #[test]
    fn a_remote_tag_round_trips_and_old_files_still_load() {
        const TAG: &str = "remote:0123456789abcdef:/Users/me/app";
        let mut w = three();
        w.list[1].project = Some(TAG.into());
        w.list[2].project = Some("/Users/me/local".into());
        let saved = w.to_json();
        let back = Workspaces::from_json(&saved).unwrap();
        assert_eq!(back.list[1].project.as_deref(), Some(TAG));
        assert_eq!(back.list[1].tiling.project.as_deref(), Some(TAG));
        assert_eq!(back.list[2].project.as_deref(), Some("/Users/me/local"));
        // Nothing of the computer's names is written.
        assert!(!saved.to_string().contains("MacBook"));
        let old =
            Value::parse(r#"{"active":0,"list":[{"id":0,"name":null,"project":"/Users/me/app"}]}"#)
                .unwrap();
        let back = Workspaces::from_json(&old).unwrap();
        assert_eq!(back.list[0].project.as_deref(), Some("/Users/me/app"));
        let with_shell = Value::parse(&format!(
            r#"{{"active":0,"list":[{{"id":0,"project":"{TAG}",
               "shell":{{"project":"{TAG}","reference":"remote:0123456789abcdef:terminal:t1"}}}}]}}"#
        ))
        .unwrap();
        let back = Workspaces::from_json(&with_shell).unwrap();
        assert_eq!(back.list[0].project.as_deref(), Some(TAG));
    }

    /// The tab menu's arrow keys skip computer headings; up from the first
    /// row goes back to the name field, and the ends hold.
    #[test]
    fn menu_keys_skip_computer_headings() {
        // No project, a local project, a heading, its project, a heading
        // with nothing, Close.
        let pickable = [true, true, false, true, false, true];
        assert_eq!(super::step_menu(&pickable, None, true), Some(0));
        assert_eq!(super::step_menu(&pickable, Some(1), true), Some(3));
        assert_eq!(super::step_menu(&pickable, Some(3), true), Some(5));
        assert_eq!(super::step_menu(&pickable, Some(5), true), Some(5));
        assert_eq!(super::step_menu(&pickable, Some(5), false), Some(3));
        assert_eq!(super::step_menu(&pickable, Some(3), false), Some(1));
        assert_eq!(super::step_menu(&pickable, Some(0), false), None);
        assert_eq!(super::step_menu(&pickable, None, false), None);
    }

    #[test]
    fn a_menu_choice_that_changed_under_the_pointer_picks_nothing() {
        use super::{MenuChoice, MenuRow, RemoteRow};
        let remote = |id: &str, path: &str| {
            MenuRow::Remote(RemoteRow::Project {
                id: id.into(),
                name: "api".into(),
                path: path.into(),
                offline: false,
            })
        };
        let heading = || {
            MenuRow::Remote(RemoteRow::Computer {
                server: "b".into(),
                name: "B".into(),
                connecting: false,
            })
        };
        // Drawn: No project, a local one, B's api, Close.
        let drawn = vec![
            MenuRow::Project(None, "No project".into(), None, None),
            MenuRow::Project(Some("/w/site".into()), "site".into(), None, None),
            heading(),
            remote("remote:b:/srv/api", "/srv/api"),
            MenuRow::Close,
        ];
        // The click carries the qualified id (a path with colons in it
        // too), not a row number.
        let api = MenuChoice::Project(Some("remote:b:/srv/api".into()));
        let action = api.action(7);
        assert_eq!(action, "ws-pick:7:project:remote:b:/srv/api");
        let arg = action.strip_prefix("ws-pick:").unwrap();
        assert_eq!(arg.split_once(':').and_then(|(_, c)| MenuChoice::parse(c)), Some(api.clone()));
        assert_eq!(MenuChoice::parse("none"), Some(MenuChoice::Project(None)));
        assert_eq!(MenuChoice::parse("close"), Some(MenuChoice::Close));
        assert_eq!(MenuChoice::parse("3"), None);
        assert_eq!(MenuChoice::parse("project:"), None);
        assert!(api.offered(&drawn));
        // Before the click lands, the local project goes and B's api moves
        // to another folder: by row number the click would now be Close
        // or B's other project. By choice, nothing is picked.
        let now = vec![
            MenuRow::Project(None, "No project".into(), None, None),
            heading(),
            remote("remote:b:/srv/api2", "/srv/api2"),
            MenuRow::Close,
        ];
        assert!(!api.offered(&now));
        assert!(!MenuChoice::Project(Some("/w/site".into())).offered(&now));
        assert!(MenuChoice::Close.offered(&now));
        // The arrow keys hold a choice too: a stale one starts again from
        // the top, never resolving to its row's new occupant.
        assert_eq!(super::step_choice(&now, Some(&api), true), Some(MenuChoice::Project(None)));
        assert_eq!(
            super::step_choice(&drawn, Some(&MenuChoice::Project(Some("/w/site".into()))), true),
            Some(api.clone())
        );
        assert_eq!(
            super::step_choice(&drawn, Some(&api), false),
            Some(MenuChoice::Project(Some("/w/site".into())))
        );
        // The list's children: each row, the heading included, and a
        // separator before Close.
        assert_eq!(super::menu_child(&drawn, &api), Some(3));
        assert_eq!(super::menu_child(&drawn, &MenuChoice::Close), Some(5));
        assert_eq!(super::menu_child(&now, &api), None);
    }

    #[test]
    fn a_tree_outside_its_range_is_renumbered() {
        // Workspace 1 handed a tree with ids from 0 (hand-edited, say).
        let ws = Workspace::new(1, Tiling::default());
        let ids = ws.tiling.ids();
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|id| *id > SPAN && *id < 2 * SPAN), "{ids:?}");
        // The first workspace's tree keeps its ids.
        let first = Workspace::new(0, Tiling::default());
        assert_eq!(first.tiling.ids(), Tiling::default().ids());
    }

    #[test]
    fn each_workspace_shows_the_sidebar_or_not() {
        let mut w = three();
        let width = w.list[0].tiling.sidebar_width();
        assert!(width.is_some());
        assert_eq!(w.list[1].tiling.sidebar_width(), None);
        // Hidden there, it stays hidden.
        w.go(1);
        assert_eq!(w.tiling().sidebar_width(), None);
        // Hidden here (⌘B), it stays shown in the others.
        w.go(0);
        w.tiling_mut().toggle_sidebar();
        assert_eq!(w.tiling().sidebar_width(), None);
        w.go(2);
        w.tiling_mut().toggle_sidebar();
        assert!(w.tiling().sidebar_width().is_some());
        w.go(0);
        assert_eq!(w.tiling().sidebar_width(), None);
        w.go(2);
        assert!(w.tiling().sidebar_width().is_some());
    }

    #[test]
    fn a_shown_sidebar_keeps_its_width_across_workspaces() {
        let mut w = three();
        w.go(1);
        w.tiling_mut().toggle_sidebar();
        w.go(0);
        w.tiling_mut().match_sidebar(Some(0.3));
        w.go(1);
        assert!((w.tiling().sidebar_width().unwrap() - 0.3).abs() < 1e-3);
    }

    #[test]
    fn a_new_workspace_starts_like_the_one_it_came_from() {
        let mut w = three();
        assert_eq!(w.insert_new(), 3, "after the others");
        assert_eq!(w.list[3].tiling.sidebar_width(), w.tiling().sidebar_width());
        w.go(3);
        w.tiling_mut().toggle_sidebar();
        assert_eq!(w.insert_new(), 4);
        assert_eq!(w.list[4].tiling.sidebar_width(), None);
    }

    #[test]
    fn closing_a_workspace_says_its_terminals_and_moving_its_last_pane_doesnt() {
        const T: &str = "remote:0123456789abcdef:terminal:t1";
        let mut w = Workspaces::from_tiling(Tiling::default());
        w.push_for_test(Tiling::of_panes(&[&[&["file:/a", T]]]));
        w.push_for_test(Tiling::of_panes(&[&[&["terminal:t2"]]]));
        crate::closing::take();
        assert!(w.close(1));
        assert_eq!(crate::closing::take(), [T]);
        // Its last pane moved away: nothing closed.
        assert!(w.remove(1));
        assert!(crate::closing::take().is_empty());
        // The last one stays, and says nothing.
        assert!(!w.close(0));
        assert!(crate::closing::take().is_empty());
    }

    #[test]
    fn closing_goes_left_and_keeps_the_last() {
        let mut w = three();
        w.go(1);
        assert!(w.remove(1));
        assert_eq!(ids(&w), [0, 2]);
        assert_eq!(w.list[w.active].id, 0);
        // Closing one before the active one keeps it active.
        w.go(1);
        assert!(w.remove(0));
        assert_eq!(w.list[w.active].id, 2);
        assert!(!w.remove(0));
    }

    /// Three workspaces: the first shows thread a (pane 3) and thread b
    /// beside it, the second thread c, the third nothing yet. Returns b's pane.
    fn three_showing() -> (Workspaces, u32) {
        let mut w = three();
        let b = w.list[0].tiling.put("thread:b", How::Beside, Some(3)).unwrap();
        assert!(w.list[0].tiling.put("thread:a", How::Replace, Some(3)).is_ok());
        assert!(w.list[1].tiling.put("thread:c", How::Replace, None).is_ok());
        (w, b)
    }

    fn panes_of(w: &Workspaces, ix: usize) -> Vec<String> {
        w.list[ix].tiling.panes().iter().map(|p| p.show.clone()).collect()
    }

    #[test]
    fn a_threads_open_lands_beside_it_in_its_workspace_quietly() {
        let (mut w, _) = three_showing();
        let focus = |w: &Workspaces, ix: usize| w.list[ix].tiling.focused_panel().map(|(p, _)| p);
        let before = (focus(&w, 0), focus(&w, 1));
        let here = panes_of(&w, 0);
        // Thread c is in workspace 2: the file goes beside it, not here.
        let landed = w
            .open_near("file:/x", How::Auto, "thread:c", false, &Places::with(Vec::new()))
            .unwrap();
        assert!(landed.starts_with("workspace 2,"), "{landed}");
        assert_eq!(w.active, 0);
        assert_eq!(panes_of(&w, 1), ["thread:c", "file:/x"]);
        assert_eq!(panes_of(&w, 0), here);
        // Shown already: no second pane.
        assert!(
            w.open_near("file:/x", How::Auto, "thread:c", false, &Places::with(Vec::new())).is_ok()
        );
        assert_eq!(panes_of(&w, 1), ["thread:c", "file:/x"]);
        // A page goes where a page is.
        assert!(
            w.open_near("https://a.test/", How::Auto, "thread:c", false, &Places::with(Vec::new()))
                .is_ok()
        );
        assert!(
            w.open_near("https://b.test/", How::Auto, "thread:c", false, &Places::with(Vec::new()))
                .is_ok()
        );
        assert_eq!(panes_of(&w, 1), ["thread:c", "https://b.test/", "file:/x"]);
        // Nobody's focus moved.
        assert_eq!((focus(&w, 0), focus(&w, 1)), before);
        // A thread no workspace shows: the one on screen, beside, replacing nothing.
        assert!(
            w.open_near("file:/y", How::Auto, "thread:gone", false, &Places::with(Vec::new()))
                .is_ok()
        );
        let mut now = panes_of(&w, 0);
        now.retain(|p| p != "file:/y");
        assert_eq!(now, here);
        assert_eq!(focus(&w, 0), before.0);
    }

    #[test]
    fn child_tabs_share_the_callers_pane_even_when_another_tab_is_in_front() {
        let (mut w, parent_pane) = three_showing();
        w.list[0].tiling.put("file:/notes", How::Tab, Some(parent_pane)).unwrap();
        assert_ne!(w.list[0].tiling.open_target(), Some(parent_pane));
        w.go(1);
        let landed = w
            .open_near("thread:child", How::Tab, "thread:b", false, &Places::with(Vec::new()))
            .unwrap();
        assert!(landed.ends_with(&format!("pane-{parent_pane}")), "{landed}");
        assert_eq!(w.list[0].tiling.pane_of_tab("thread:b"), Some(parent_pane));
        assert_eq!(w.active, 1);
    }

    #[test]
    fn a_carried_pane_lands_where_the_ghost_is_and_leaves_home() {
        let (mut w, b) = three_showing();
        assert_eq!(w.begin_carry(b, Some(1)), Some(Carried::InGhost));
        // There, with the ghost; nothing has moved yet.
        assert_eq!(w.active, 1);
        assert_eq!(w.tiling().carried_from(), Some(0));
        assert!(w.list[0].tiling.shows("thread:b"));
        assert!(!w.list[1].tiling.shows("thread:b"));
        let landed = w.land().unwrap();
        assert!(landed > SPAN && landed < 2 * SPAN, "{landed}");
        assert_eq!(panes_of(&w, 1), ["thread:c", "thread:b"]);
        assert_eq!(w.tiling().command_pane(), landed);
        // The sidebar, and thread a.
        assert_eq!(panes_of(&w, 0).len(), 2);
        assert_eq!(panes_of(&w, 0)[1], "thread:a");
        assert_eq!(w.tiling().carried_from(), None);
        assert_eq!(w.list.len(), 3);
    }

    #[test]
    fn escape_goes_back_with_nothing_moved() {
        let (mut w, b) = three_showing();
        assert!(w.begin_carry(b, Some(1)).is_some());
        assert!(w.cancel_carry());
        assert_eq!(w.active, 0);
        assert_eq!(w.tiling().command_pane(), b);
        assert_eq!(panes_of(&w, 1), ["thread:c"]);
        assert!(w.list[0].tiling.shows("thread:b"));
        assert_eq!(w.list[1].tiling.carried_from(), None);
    }

    #[test]
    fn moving_a_workspaces_last_pane_closes_it() {
        let mut w = three();
        assert!(w.list[0].tiling.put("thread:a", How::Replace, Some(3)).is_ok());
        assert!(w.list[1].tiling.put("thread:c", How::Replace, None).is_ok());
        assert!(w.begin_carry(3, Some(1)).is_some());
        assert!(w.land().is_some());
        assert_eq!(ids(&w), [1, 2]);
        assert_eq!(w.list[w.active].id, 1);
        assert_eq!(panes_of(&w, w.active), ["thread:c", "thread:a"]);
    }

    #[test]
    fn an_empty_workspace_takes_the_pane_in_place_of_its_own() {
        let (mut w, b) = three_showing();
        let empty = 2 * SPAN + 1;
        assert_eq!(w.begin_carry(b, Some(2)), Some(Carried::Landed(empty)));
        assert_eq!((w.active, panes_of(&w, 2)), (2, vec!["thread:b".to_owned()]));
        assert!(!w.list[0].tiling.shows("thread:b"));
        // A new one: after the others, showing it alone.
        assert!(w.begin_carry(empty, None).is_some());
        assert_eq!(ids(&w), [0, 1, 3]);
        assert_eq!((w.active, panes_of(&w, 2)), (2, vec!["thread:b".to_owned()]));
    }

    #[test]
    fn a_carried_pane_keeps_its_tabs_and_history() {
        let (mut w, b) = three_showing();
        assert!(w.list[0].tiling.put("thread:d", How::Tab, Some(b)).is_ok());
        assert!(w.list[0].tiling.put("thread:e", How::Replace, Some(b)).is_ok());
        // Everything but its id: tabs, names, history (thread b, behind e).
        let without_id = |t: &Tiling, id: u32| {
            let pane = t.panes().into_iter().find(|p| p.id == id).unwrap();
            format!("{pane:?}").replace(&format!("id: {id},"), "")
        };
        let before = without_id(&w.list[0].tiling, b);
        assert!(before.contains("thread:b"), "{before}");
        assert!(w.begin_carry(b, Some(1)).is_some());
        let landed = w.land().unwrap();
        assert_eq!(without_id(w.tiling(), landed), before);
    }

    #[test]
    fn the_sidebar_stays_and_a_workspace_cant_take_its_own_pane() {
        let (mut w, b) = three_showing();
        assert_eq!(w.begin_carry(2, None), None);
        assert_eq!(w.begin_carry(2, Some(1)), None);
        assert_eq!(w.begin_carry(b, Some(0)), None);
        assert_eq!(w.begin_carry(b, Some(7)), None);
        assert_eq!((w.list.len(), w.active), (3, 0));
    }

    #[test]
    fn tab_tooltips_show_shift_cmd_digits_up_to_ten() {
        let mut w = Workspaces::default();
        for _ in 1..11 {
            w.insert_new();
        }
        for (ix, ws) in w.list.iter_mut().enumerate() {
            ws.name = Some(format!("W{}", ix + 1));
        }
        let tooltip = |ix: usize| {
            let click = action("ws-go", w.list[ix].id);
            let empty = CatalogIndex::default();
            let activity = std::collections::HashMap::new();
            w.tab(
                ix,
                &empty,
                &Statuses::from_shared(&empty, &activity),
                &Places::with(Vec::new()),
                &[],
            )
            .into_nodes()
            .into_iter()
            .find(|n| n.on.iter().any(|h| h.event == EventKind::Click && h.action == click))
            .and_then(|n| n.tooltip)
            .unwrap()
        };
        assert_eq!(tooltip(0), "W1  ⇧⌘1");
        assert_eq!(tooltip(8), "W9  ⇧⌘9");
        assert_eq!(tooltip(9), "W10  ⇧⌘0");
        assert_eq!(tooltip(10), "W11");
    }

    #[test]
    fn single_workspace_tab_omits_close_button_until_multiple_exist() {
        let has_close = |w: &Workspaces, ix: usize| {
            let close = action("ws-close", w.list[ix].id);
            let empty = CatalogIndex::default();
            let activity = std::collections::HashMap::new();
            w.tab(
                ix,
                &empty,
                &Statuses::from_shared(&empty, &activity),
                &Places::with(Vec::new()),
                &[],
            )
            .into_nodes()
            .into_iter()
            .any(|n| n.on.iter().any(|h| h.event == EventKind::Click && h.action == close))
        };
        let mut w = Workspaces::default();
        assert!(!w.has_tabs());
        assert!(!has_close(&w, 0));

        w.insert_new();
        assert!(w.has_tabs());
        assert!(has_close(&w, 0));
        assert!(has_close(&w, 1));
    }

    #[test]
    fn replace_in_pane_handles_active_offscreen_hidden_tab_and_stale_discard() {
        let (mut w, b) = three_showing();
        let ws1_pane = SPAN + 1;
        // Put launcher in active ws pane `b` (active tab), in a hidden tab of pane 3,
        // and in offscreen ws 1 pane `ws1_pane`.
        w.list[0].tiling.put("hal.github-pr:new", How::Replace, Some(b)).unwrap();
        w.list[0].tiling.put("hal.github-pr:new", How::Tab, Some(3)).unwrap();
        w.list[0].tiling.put("thread:a", How::Auto, Some(3)).unwrap(); // hides launcher tab in pane 3
        w.list[1].tiling.put("hal.github-pr:new", How::Replace, Some(ws1_pane)).unwrap();

        // 1. Active workspace, active tab, pane focused, focus=true -> replaces and keeps focus.
        w.list[0].tiling.focus_pane_for_test(b);
        assert_eq!(
            w.replace_in_pane_tree(b, "hal.github-pr:new", "hal.github-pr:o/r#1", true),
            (true, true)
        );
        assert_eq!(w.active, 0);
        assert!(w.list[0].tiling.shows("hal.github-pr:o/r#1"));
        assert!(!w.list[0].tiling.panes().iter().find(|p| p.id == b).unwrap().show.contains("new"));

        // 2. Active workspace, active tab, another pane focused, focus=true -> replaces quietly (no focus steal).
        w.list[0].tiling.put("hal.github-pr:new", How::Replace, Some(b)).unwrap();
        w.list[0].tiling.focus_pane_for_test(3);
        assert_eq!(
            w.replace_in_pane_tree(b, "hal.github-pr:new", "hal.github-pr:o/r#2", true),
            (true, false)
        );
        assert!(w.list[0].tiling.is_focused(3));
        assert_eq!(
            w.list[0].tiling.panes().iter().find(|p| p.id == b).unwrap().show,
            "hal.github-pr:o/r#2"
        );

        // 3. Active workspace, hidden tab in pane 3 -> replaces in place without switching tabs or stealing focus.
        let tab_before = w.list[0].tiling.panes().iter().find(|p| p.id == 3).unwrap().current_tab();
        assert_eq!(
            w.replace_in_pane_tree(3, "hal.github-pr:new", "hal.github-pr:o/r#3", true),
            (true, false)
        );
        let p3 = w.list[0].tiling.panes().into_iter().find(|p| p.id == 3).unwrap();
        assert_eq!(p3.current_tab(), tab_before);
        assert_eq!(p3.show, "thread:a");
        assert!(p3.tab_shows().contains(&"hal.github-pr:o/r#3"));

        // 4. Offscreen workspace -> replaces quietly without switching workspace or stealing focus.
        assert_eq!(
            w.replace_in_pane_tree(ws1_pane, "hal.github-pr:new", "hal.github-pr:o/r#4", true),
            (true, false)
        );
        assert_eq!(w.active, 0);
        assert!(w.list[1].tiling.shows("hal.github-pr:o/r#4"));

        // 5. Stale discard: pane already navigated away -> discarded cleanly, nothing opened beside!
        let before_count = w.list[0].tiling.panes().len();
        assert_eq!(
            w.replace_in_pane_tree(b, "hal.github-pr:new", "hal.github-pr:o/r#99", true),
            (false, false)
        );
        assert_eq!(w.list[0].tiling.panes().len(), before_count);
        assert!(!w.list[0].tiling.shows("hal.github-pr:o/r#99"));

        // 6. Stale discard: closed/non-existent pane -> discarded cleanly!
        assert_eq!(
            w.replace_in_pane_tree(999_999, "hal.github-pr:new", "hal.github-pr:o/r#100", true),
            (false, false)
        );
        assert!(!w.list[0].tiling.shows("hal.github-pr:o/r#100"));
    }

    /// A paired computer's new terminal (`remote:<server>:terminal:new`)
    /// whose create succeeds late is swapped in place, as the host does
    /// (`replace-in-pane` with the launcher's slot, no focus): in a hidden
    /// tab and in another workspace nothing is selected, revealed or
    /// switched; with its launcher closed, nothing opens anywhere.
    #[test]
    fn a_late_remote_terminal_replaces_only_its_own_launcher() {
        const NEW: &str = "remote:srv:terminal:new";
        let (mut w, b) = three_showing();
        let other = SPAN + 1;
        w.list[0].tiling.put(NEW, How::Tab, Some(3)).unwrap();
        w.list[0].tiling.put("thread:a", How::Auto, Some(3)).unwrap();
        w.list[1].tiling.put(NEW, How::Replace, Some(other)).unwrap();
        w.list[0].tiling.focus_pane_for_test(b);
        let layout =
            |w: &Workspaces| w.list.iter().map(|ws| ws.tiling.panes().len()).collect::<Vec<_>>();
        let before = layout(&w);

        // A hidden tab: replaced there, its pane still in front of the
        // same tab, focus left where it was.
        let tab = w.list[0].tiling.panes().iter().find(|p| p.id == 3).unwrap().current_tab();
        let one = "remote:srv:terminal:term-x-1#c1";
        assert_eq!(w.replace_in_pane_tree(3, NEW, one, false), (true, false));
        let p3 = w.list[0].tiling.panes().into_iter().find(|p| p.id == 3).unwrap();
        assert_eq!((p3.current_tab(), p3.show.as_str()), (tab, "thread:a"));
        assert!(p3.tab_shows().contains(&one));
        assert!(w.list[0].tiling.is_focused(b));

        // Another workspace: replaced there, no switch.
        let two = "remote:srv:terminal:term-x-2#c2";
        assert_eq!(w.replace_in_pane_tree(other, NEW, two, false), (true, false));
        assert_eq!(w.active, 0);
        assert!(w.list[1].tiling.shows(two));

        // Its launcher closed (the pane shows something else, or is gone):
        // nothing opens, beside or anywhere.
        let three = "remote:srv:terminal:term-x-3#c3";
        assert_eq!(w.replace_in_pane_tree(b, NEW, three, false), (false, false));
        assert_eq!(w.replace_in_pane_tree(999_999, NEW, three, false), (false, false));
        assert!(w.list.iter().all(|ws| !ws.tiling.shows(three)));
        assert_eq!(layout(&w), before);
        assert_eq!(w.active, 0);
        assert!(w.list[0].tiling.is_focused(b));
    }

    #[test]
    fn bar_needs_places_only_when_tagged_or_menu_open() {
        let mut w = Workspaces::default();
        assert!(!w.bar_needs_places());

        w.menu = Some((w.list[0].id, None));
        assert!(w.bar_needs_places());
        w.menu = None;
        assert!(!w.bar_needs_places());

        w.list[0].project = Some("/Users/me/app".into());
        assert!(w.bar_needs_places());
    }
}
