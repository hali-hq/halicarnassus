//! Settings → Roles: which roles at the top (this computer's or a
//! project's); the role list on the left; the selected role on the right,
//! with its models in order (and how each stands now), the two thresholds
//! (this computer's) and its prompt. Every change is saved at once.

use std::collections::HashMap;

use hal_sdk::{
    allowance,
    ui::{self, MenuTrigger},
    *,
};

use crate::{
    Orchestrator, cli,
    resolve::{self, World},
    store::{self, Candidate, Role, Roles},
};

const TITLE: &str = "title";
const PROMPT: &str = "prompt";
const FLOOR: &str = "floor";
const WARN: &str = "warn";
const NEW_ROLE: &str = "new-role";
/// In `Page::bad`: the floor typed is above the warn level.
const ORDER: &str = "order";
/// The inputs in tab order.
const TAB_ORDER: [&str; 5] = [NEW_ROLE, TITLE, FLOOR, WARN, PROMPT];
const TAB_KEYS: [&str; 2] = ["tab", "shift-tab"];
/// Below this page width the role list stacks over the role.
const NARROW_BELOW: f32 = 560.;
/// Below this page width a model row puts the model on a line of its own.
const ONE_LINE_ROW_FROM: f32 = 760.;

#[derive(Default)]
pub struct Ui {
    /// Each view's page: a new mount (the Settings window opened again,
    /// or a page on another computer) starts afresh.
    pages: HashMap<u64, Page>,
}

/// What one view's page holds apart from the saved roles. Its inputs are
/// its own too ([`input_id`]): two pages can show two lists.
#[derive(Clone, Default)]
struct Page {
    /// The roles shown: `None` this computer's, else a project's folder.
    scope: Option<String>,
    /// The `project` property taken (a Run section's Roles…).
    took: Option<String>,
    /// The selected role's id.
    selected: Option<String>,
    /// The open menu: `scope`, `model:<i>`, `effort:<i>`, `account:<i>` or `add`.
    menu: Option<String>,
    /// Remove was pressed once for the selected role.
    confirm_remove: bool,
    /// "Use the roles of this computer" was pressed once.
    confirm_drop: bool,
    /// The list and role its inputs were filled with: what typing there
    /// changes, also before the next draw fills them for another.
    filled: Option<(Option<String>, String)>,
    /// Its list changed elsewhere: the inputs are filled at the next draw.
    stale: bool,
    /// The floor and warn text typed since.
    shown: Shown,
    /// The thresholds typed wrong (`FLOOR`, `WARN`, or [`ORDER`]).
    bad: Vec<&'static str>,
}

/// The floor's and the warn level's typed text (none: the saved value).
type Shown = [Option<String>; 2];

impl Ui {
    /// Fill the inputs of the pages that show a list `shows` takes (but
    /// `except`'s) again at their next draw: it changed elsewhere.
    pub fn refill_where(&mut self, except: Option<u64>, shows: impl Fn(Option<&str>) -> bool) {
        for (view, page) in &mut self.pages {
            if Some(*view) != except && shows(page.scope.as_deref()) {
                page.stale = true;
            }
        }
    }

    fn page(&mut self, view: u64) -> &mut Page {
        self.pages.entry(view).or_default()
    }
}

/// Input `id` of `view`'s page.
fn input_id(id: &str, view: u64) -> String {
    format!("{id}:{view}")
}

/// The input an id of [`input_id`] is.
fn input_of(id: &str) -> &str {
    id.rsplit_once(':').map_or(id, |(input, _)| input)
}

fn selected<'a>(roles: &'a Roles, id: Option<&str>) -> Option<&'a Role> {
    id.and_then(|id| roles.get(id)).or_else(|| roles.roles.first())
}

/// An event from `view`'s page.
pub fn handle(p: &mut Orchestrator, view: Option<u64>, event: UiEvent) {
    let view = view.unwrap_or_default();
    match event {
        UiEvent::Action(action) => act(p, view, &action),
        UiEvent::InputChanged(state) => {
            typed(p, view, input_of(&state.id), &state.text);
        }
        UiEvent::InputKey((input, key)) if TAB_KEYS.contains(&key.as_str()) => {
            let levels = p.ui.page(view).scope.is_none();
            let next = next_input(input_of(&input.id), key == "tab", levels);
            host::focus_input(&input_id(next, view));
        }
        UiEvent::InputKey((input, key)) if input_of(&input.id) == NEW_ROLE && key == "enter" => {
            let scope = p.ui.page(view).scope.clone();
            let mut list = p.list(scope.as_deref()).clone();
            if let Some(id) = list.add(&input.text) {
                host::set_input_text(&input.id, "");
                p.keep(scope.as_deref(), list);
                p.refill_pages(scope.as_deref(), Some(view));
                select(p.ui.page(view), id);
            }
        }
        _ => {}
    }
}

/// The input after (or before) `id` in tab order, wrapping around; the
/// thresholds only with `levels` (this computer's roles shown).
fn next_input(id: &str, forward: bool, levels: bool) -> &'static str {
    let order: Vec<&'static str> =
        TAB_ORDER.into_iter().filter(|i| levels || ![FLOOR, WARN].contains(i)).collect();
    let at = order.iter().position(|i| *i == id).unwrap_or(0);
    let step = if forward { 1 } else { order.len() - 1 };
    order[(at + step) % order.len()]
}

fn select(page: &mut Page, id: String) {
    page.selected = Some(id);
    page.menu = None;
    page.confirm_remove = false;
}

/// Text typed into `input` on `view`'s page: whether the roles changed.
/// A title or prompt goes to the list and role its inputs were filled
/// with, not to one chosen since and not drawn yet. A project with no
/// roles of its own gets a copy of this computer's on its first change;
/// text that changes nothing makes no copy.
fn typed(p: &mut Orchestrator, view: u64, input: &str, text: &str) -> bool {
    let page = p.ui.page(view);
    (page.confirm_remove, page.confirm_drop) = (false, false);
    match input {
        FLOOR | WARN => {
            let saved = set_threshold(&mut p.roles, &mut page.bad, &mut page.shown, input, text);
            // Other pages show the saved pair at their next draw.
            if saved {
                store::save(&p.roles);
                p.refill_pages(None, Some(view));
            }
            saved
        }
        TITLE | PROMPT => {
            let Some((scope, id)) = page.filled.clone() else { return false };
            let mut list = p.list(scope.as_deref()).clone();
            let Some(r) = list.get_mut(&id) else { return false };
            let (field, new) = match input {
                TITLE => (&mut r.title, text.trim()),
                _ => (&mut r.prompt, text),
            };
            if new == field.as_str() || (input == TITLE && new.is_empty()) {
                return false;
            }
            new.clone_into(field);
            p.keep(scope.as_deref(), list);
            p.refill_pages(scope.as_deref(), Some(view));
            true
        }
        _ => false,
    }
}

/// A threshold typed into `input` (`FLOOR` or `WARN`). The pair on the
/// page is saved: each typed value that is a whole number from 0 to 100,
/// else the saved one. An unreadable value is noted in `bad`, and a floor
/// above the warn level as [`ORDER`]; then the last good pair stays.
/// Whether the saved pair changed.
fn set_threshold(
    roles: &mut Roles,
    bad: &mut Vec<&'static str>,
    shown: &mut Shown,
    input: &str,
    text: &str,
) -> bool {
    shown[usize::from(input != FLOOR)] = Some(text.to_owned());
    let read = |t: &Option<String>| {
        let t = t.as_deref()?.trim().trim_end_matches('%');
        t.parse::<u32>().ok().filter(|n| *n <= 100)
    };
    let typed = [read(&shown[0]), read(&shown[1])];
    bad.clear();
    for (key, (text, value)) in [FLOOR, WARN].into_iter().zip(shown.iter().zip(typed)) {
        if text.is_some() && value.is_none() {
            bad.push(key);
        }
    }
    let (floor, warn) = (typed[0].unwrap_or(roles.floor), typed[1].unwrap_or(roles.warn));
    let before = (roles.floor, roles.warn);
    if roles.set_thresholds(floor, warn).is_err() {
        bad.push(ORDER);
    }
    (roles.floor, roles.warn) != before
}

/// An action on `view`'s page.
fn act(p: &mut Orchestrator, view: u64, action: &str) {
    let (name, arg) = action.split_once(':').unwrap_or((action, ""));
    let page = p.ui.page(view);
    if name != "remove" {
        page.confirm_remove = false;
    }
    if name != "use-computer" {
        page.confirm_drop = false;
    }
    match name {
        "select" => return select(page, arg.to_owned()),
        "menu" => {
            page.menu = (page.menu.as_deref() != Some(arg)).then(|| arg.to_owned());
            return;
        }
        // The selected role stays when the other list has it.
        "scope" => {
            page.scope = Some(arg.to_owned()).filter(|a| !a.is_empty());
            (page.menu, page.confirm_remove) = (None, false);
            return;
        }
        // A project's "Start new threads with Orchestrate on": no roles change.
        "orchestrate-new" => {
            if let Some(project) = page.scope.clone() {
                let on = !p.orchestrates_new(&project);
                p.set_orchestrate_new(&project, on);
            }
            return;
        }
        "use-computer" => {
            if !page.confirm_drop {
                page.confirm_drop = true;
                return;
            }
            page.confirm_drop = false;
            if let Some(project) = page.scope.clone()
                && p.drop_own(&project)
            {
                p.refill_pages(Some(&project), None);
            }
            return;
        }
        _ => {}
    }
    page.menu = None;
    let (scope, id) = (page.scope.clone(), page.selected.clone());
    let mut list = p.list(scope.as_deref()).clone();
    let Some(id) = selected(&list, id.as_deref()).map(|r| r.id.clone()) else { return };
    let (index, value) = arg.split_once(':').unwrap_or((arg, ""));
    let index = index.parse::<usize>().ok();
    let value = Some(value.to_owned()).filter(|v| !v.is_empty());
    let Some(role) = list.get_mut(&id) else { return };
    let at = index.filter(|i| *i < role.candidates.len());
    match (name, at) {
        ("add", _) => {
            let model = arg.to_owned();
            role.candidates.push(Candidate { model, effort: None, account: None });
        }
        ("model", Some(i)) => {
            let c = &mut role.candidates[i];
            let same_provider = c.model.split_once(':').map(|m| m.0)
                == value.as_deref().and_then(|v| v.split_once(':')).map(|m| m.0);
            if !same_provider {
                c.account = None;
            }
            c.model = value.unwrap_or_default();
        }
        ("effort", Some(i)) => role.candidates[i].effort = value,
        ("account", Some(i)) => role.candidates[i].account = value,
        ("up", Some(i)) if i > 0 => role.candidates.swap(i - 1, i),
        ("drop", Some(i)) => {
            role.candidates.remove(i);
        }
        ("reset-prompt", _) => {
            let Some(s) = store::shipped(&id).filter(|s| s.prompt != role.prompt) else { return };
            s.prompt.clone_into(&mut role.prompt);
            p.keep(scope.as_deref(), list);
            return p.refill_pages(scope.as_deref(), None);
        }
        ("remove", _) => {
            let page = p.ui.page(view);
            if !page.confirm_remove {
                page.confirm_remove = true;
                return;
            }
            list.remove(&id);
            let first = list.roles.first().map(|r| r.id.clone()).unwrap_or_default();
            select(page, first);
        }
        _ => return,
    }
    p.keep(scope.as_deref(), list);
}

// ---- Drawing --------------------------------------------------------------------

pub fn render(p: &mut Orchestrator, view: &ViewInfo) -> El {
    let page = p.ui.page(view.id);
    take(page, prop(view, "project"));
    let (scope, id) = (page.scope.clone(), page.selected.clone());
    let world = p.world(scope.as_deref());
    let own = scope.as_deref().is_some_and(|f| p.has_own(f));
    let orchestrate_new = scope.as_deref().map(|f| p.orchestrates_new(f));
    let roles = p.list(scope.as_deref()).clone();
    let Some(role) = selected(&roles, id.as_deref()) else { return div() };
    // The inputs keep text set before they're drawn; filled again when
    // the list or the role shown changes, or the list changed elsewhere.
    let page = p.ui.page(view.id);
    let filled = (scope, role.id.clone());
    if page.stale || page.filled.as_ref() != Some(&filled) {
        host::set_input_text(&input_id(TITLE, view.id), &role.title);
        host::set_input_text(&input_id(PROMPT, view.id), &role.prompt);
        host::set_input_text(&input_id(FLOOR, view.id), &roles.floor.to_string());
        host::set_input_text(&input_id(WARN, view.id), &roles.warn.to_string());
        (page.shown, page.stale) = (Shown::default(), false);
        page.bad.clear();
        page.filled = Some(filled);
    }
    let page = &*page;
    let hl = highlighted_setting(view);
    // A narrow page (another computer's Settings in a pane) stacks the
    // role list over the role.
    let narrow = view.width > 0. && view.width < NARROW_BELOW;
    let two_lines = view.width > 0. && view.width < ONE_LINE_ROW_FROM;
    let at = Drawn { roles: &roles, page, world: &world, view: view.id };
    let highlighted = hl.as_deref() == Some(crate::ORCHESTRATE_NEW_SETTING);
    div()
        .size_full()
        .flex_col()
        .child(scope_bar(page, own))
        .children(orchestrate_new_row(orchestrate_new, highlighted))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex_row()
                .when(narrow, |d| d.flex_col())
                .child(role_list(&at, &role.id, narrow))
                .child(detail(&at, role, hl.as_deref(), narrow, two_lines)),
        )
}

/// Opened from a Run section's Roles…: the page shows that project,
/// once; the user can choose another after.
fn take(page: &mut Page, project: Option<String>) {
    if let Some(project) = project.filter(|f| !f.is_empty())
        && page.took.as_ref() != Some(&project)
    {
        page.took = Some(project.clone());
        page.scope = Some(project);
        (page.menu, page.confirm_remove, page.confirm_drop) = (None, false, false);
    }
}

/// What a page draws from.
struct Drawn<'a> {
    roles: &'a Roles,
    page: &'a Page,
    world: &'a World,
    view: u64,
}

/// Whose roles the page shows, with a menu of this computer and each
/// project, and what that means.
fn scope_bar(page: &Page, own: bool) -> El {
    let projects = host::projects();
    let label = match &page.scope {
        None => "This computer".to_owned(),
        Some(f) => projects
            .iter()
            .find(|p| &p.path == f)
            .map_or_else(|| cli::project_name(f).to_owned(), |p| p.name.clone()),
    };
    let current = page.scope.as_deref().unwrap_or_default();
    let menu = (page.menu.as_deref() == Some("scope")).then(|| {
        let item = |folder: &str, name: &str| {
            ui::menu_item(name.to_owned())
                .selected(folder == current)
                .on_click(format!("scope:{folder}"))
                .into_el()
        };
        // This computer, then the projects under a line.
        let rows = std::iter::once(item("", "This computer"))
            .chain((!projects.is_empty()).then(ui::menu_separator))
            .chain(projects.iter().map(|p| item(&p.path, &p.name)));
        menu(rows, OverlayAnchor::BelowLeft, 260., 320.)
    });
    let trigger = MenuTrigger::new(label).bordered().on_click("menu:scope").menu_opt(menu);
    let note = match (&page.scope, own) {
        (None, _) => "Every project with no roles of its own uses these.",
        (Some(_), false) => {
            "This project uses the roles of this computer. Editing a role gives this project its own \
             list."
        }
        (Some(_), true) => "This project has its own roles.",
    };
    let drop = own.then(|| {
        let label = if page.confirm_drop {
            "Click again to use the roles of this computer"
        } else {
            "Use the roles of this computer"
        };
        // A bordered button that wraps its label rather than leave the bar.
        let color = if page.confirm_drop { "danger" } else { "text" };
        div()
            .min_w_0()
            .px(10.)
            .py(4.)
            .rounded(ui::CONTROL_RADIUS)
            .bg("surface")
            .border_1()
            .border_color(if page.confirm_drop { "danger" } else { "border" })
            .text_xs()
            .text_color(color)
            .hover(|s| s.bg("surface-hover"))
            .on_click("use-computer")
            .tooltip("Removes this project's own roles".to_owned())
            .child(text(label))
    });
    div()
        .flex_none()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(10.)
        .px(18.)
        .py(10.)
        .border_b(1.)
        .border_color("border")
        .child(text("Roles of").text_sm().text_color("text-muted").flex_none())
        // Never wider than the bar: a long name truncates, the chevron stays.
        .child(div().min_w_0().max_w(260.).child(trigger))
        .child(text(note).text_xs().text_color("text-muted").flex_1().min_w(160.))
        .children(drop)
}

/// A project's "Start new threads with Orchestrate on" (`on`). With this
/// computer's roles shown (`None`), nothing; or, when Settings search led
/// here, where to set it.
fn orchestrate_new_row(on: Option<bool>, highlighted: bool) -> Option<El> {
    const ACTION: &str = "orchestrate-new";
    let row = match on {
        Some(on) => div()
            .flex_col()
            .gap(2.)
            .child(
                // One click target, as `ui::toggle`; the label wraps when narrow.
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .on_click(ACTION)
                    .child(ui::switch_pill(on).flex_none())
                    .child(
                        text("Start new threads with Orchestrate on")
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(if highlighted { "accent" } else { "text" }),
                    ),
            )
            .child(
                text(
                    "A new thread in this project starts as the coordinator. Its Orchestrate \
                     chip still switches it.",
                )
                .text_xs()
                .text_color("text-muted"),
            ),
        None if highlighted => {
            text("Start new threads with Orchestrate on: choose a project above to set it.")
                .text_sm()
                .text_color("accent")
        }
        None => return None,
    };
    Some(div().flex_none().px(18.).py(10.).border_b(1.).border_color("border").child(row))
}

fn role_list(at: &Drawn<'_>, current: &str, narrow: bool) -> El {
    let world = at.world;
    let rows = at.roles.roles.iter().map(|r| {
        let on = r.id == current;
        let (first, color) = match r.candidates.first() {
            Some(c) => {
                let v = world.judge(c);
                let (said, color) = cli::standing(&v, at.roles.warn);
                let said = if color == "warning" { format!(" · {said}") } else { String::new() };
                (format!("{}{said}", world.model_name(&c.model, false)), color)
            }
            None if r.id == store::COORDINATOR => ("The composer's model".to_owned(), "text-faint"),
            None => ("The parent's model".to_owned(), "text-faint"),
        };
        div()
            .flex_none()
            .flex_col()
            .gap(2.)
            .px(10.)
            .py(7.)
            .rounded(ui::MENU_ITEM_RADIUS)
            .when(on, |d| d.bg("surface-hover"))
            .hover(|s| s.bg("surface-hover"))
            .on_click(format!("select:{}", r.id))
            .child(text(r.title.clone()).text_sm().text_color("text").truncate())
            .child(
                text(first)
                    .text_xs()
                    .text_color(if color == "warning" { "warning" } else { "text-faint" })
                    .truncate(),
            )
    });
    let list = div().flex_none().flex_col().gap(2.).p(12.).border_color("border").scroll_y();
    (if narrow {
        list.w_full().max_h(220.).border_b(1.)
    } else {
        list.w(170.).h_full().border_r(1.)
    })
    .child(div().px(10.).pb(6.).child(ui::section_heading("Roles")))
    .children(rows)
    .child(div().mt(6.).child(field(
        &input_id(NEW_ROLE, at.view),
        "New role name ⏎",
        1,
        &["enter", "tab", "shift-tab"],
    )))
}

fn detail(at: &Drawn<'_>, role: &Role, hl: Option<&str>, narrow: bool, two_lines: bool) -> El {
    let (world, page) = (at.world, at.page);
    let shipped = store::shipped(&role.id);
    let resolved = resolve::resolve(role, at.roles, world);
    let rows = role.candidates.iter().enumerate().map(|(i, c)| candidate_row(at, i, c, two_lines));
    let empty = role.candidates.is_empty().then(|| empty_note(world, role));
    let next = match &resolved {
        Ok(resolve::Choice { candidate: None, .. }) => div(),
        Ok(choice) => text(format!("The next thread gets {}.", choice.reason))
            .text_xs()
            .text_color("text-muted"),
        Err(err) => text(err.clone()).text_xs().text_color("danger"),
    };
    let add =
        MenuTrigger::new("+ Add a model").bordered().chevron(false).on_click("menu:add").menu_opt(
            (page.menu.as_deref() == Some("add"))
                .then(|| model_menu(world, None, "add", OverlayAnchor::AboveLeft, 240.)),
        );
    let prompt_changed = shipped.is_some_and(|s| s.prompt != role.prompt);
    div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .when(!narrow, |d| d.h_full())
        .id(format!("detail:{}", role.id))
        .scroll_y()
        .flex_col()
        .gap(10.)
        .p(18.)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(div().flex_1().child(field(
                    &input_id(TITLE, at.view),
                    "Role name",
                    1,
                    &TAB_KEYS,
                )))
                .when(role.id != store::COORDINATOR, |d| {
                    let label =
                        if page.confirm_remove { "Click again to remove" } else { "Remove role" };
                    d.child(ghost_button(label).text_xs().text_color("danger").on_click("remove"))
                }),
        )
        .child(
            text(format!(
                "A thread started with --role {} gets the first model in this list that can be \
                 used and has allowance left, and this prompt. Changes apply to threads started \
                 after them.",
                role.id
            ))
            .text_xs()
            .text_color("text-muted"),
        )
        .child(div().h(4.))
        .child(ui::section_heading_highlighted("Models, in order", hl == Some("models")))
        .child(
            div()
                .flex_col()
                .rounded(ui::MENU_RADIUS)
                .border_1()
                .border_color("border")
                .when(role.candidates.is_empty(), |d| d.p(10.))
                .children(rows)
                .children(empty),
        )
        .child(
            div()
                .flex_row()
                .items_center()
                .when(narrow, |d| d.flex_col().items_start())
                .gap(10.)
                .child(add)
                .child(div().flex_1().min_w_0().child(next)),
        )
        .child(div().h(4.))
        // The thresholds are this computer's, for every list.
        .when(page.scope.is_none(), |d| {
            d.child(thresholds(&page.bad, hl, narrow, at.view)).child(div().h(4.))
        })
        .child(prompt_heading(hl, prompt_changed))
        .child(
            field(
                &input_id(PROMPT, at.view),
                "What a thread with this role is told, on top of its brief",
                30,
                &TAB_KEYS,
            )
            // Not shrunk to fit the column: the min height alone would let it
            // shrink, and the text would draw past its border.
            .flex_none()
            .min_h(110.),
        )
}

/// The prompt's heading, with a reset when it isn't the shipped one.
fn prompt_heading(hl: Option<&str>, changed: bool) -> El {
    div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .child(
            div().flex_1().child(ui::section_heading_highlighted("Prompt", hl == Some("prompt"))),
        )
        .when(changed, |d| {
            d.child(ghost_button("Reset to the default").text_xs().on_click("reset-prompt"))
        })
}

/// What a role with no models does, and why it has none.
fn empty_note(world: &World, role: &Role) -> El {
    let missing = store::shipped(&role.id)
        .and_then(|s| s.family.as_ref())
        .filter(|f| world.offers_family(f) == Some(false))
        .map(|f| format!(" The model catalog has no {} model to start it on.", f.label));
    let whose =
        if role.id == store::COORDINATOR { "the composer's model" } else { "its parent's model" };
    text(format!(
        "No models: a thread with this role takes {whose}.{}",
        missing.unwrap_or_default()
    ))
    .text_xs()
    .text_color("text-faint")
}

fn candidate_row(at: &Drawn<'_>, i: usize, c: &Candidate, two_lines: bool) -> El {
    let world = at.world;
    let open = |what: &str| at.page.menu.as_deref() == Some(format!("{what}:{i}").as_str());
    // The provider goes on the line below, so the model's name fits.
    let model = MenuTrigger::new(world.model_name(&c.model, false))
        .bordered()
        .on_click(format!("menu:model:{i}"))
        .menu_opt(open("model").then(|| {
            // Lower rows open upward, so the menu stays in the window.
            let anchor = if i >= 2 { OverlayAnchor::AboveLeft } else { OverlayAnchor::BelowLeft };
            model_menu(world, Some(&c.model), &format!("model:{i}"), anchor, 240.)
        }));
    let levels = world.model(&c.model).map(|m| m.effort_levels.clone()).unwrap_or_default();
    let shown = match (&c.effort, resolve::default_effort(&levels)) {
        (Some(effort), _) => effort.clone(),
        (None, Some(default)) => default,
        (None, None) => "default".to_owned(),
    };
    let effort = MenuTrigger::new(shown).bordered().on_click(format!("menu:effort:{i}")).menu_opt(
        open("effort").then(|| {
            let items = levels.iter().map(|l| (l.clone(), l.clone()));
            choice_menu(items, c.effort.as_deref(), &format!("effort:{i}"), i, 160.)
        }),
    );
    let accounts = world.accounts_of(&c.model).filter(|l| !l.list.is_empty());
    let account = accounts.map(|list| {
        let name = c.account.as_deref().map_or_else(
            || "default".to_owned(),
            |id| {
                list.list
                    .iter()
                    .find(|a| a.id == id)
                    .map_or_else(|| format!("{id} (gone)"), |a| a.name.clone())
            },
        );
        MenuTrigger::new(name).bordered().on_click(format!("menu:account:{i}")).menu_opt(
            open("account").then(|| {
                let items = list.list.iter().map(|a| (a.id.clone(), a.name.clone()));
                choice_menu(items, c.account.as_deref(), &format!("account:{i}"), i, 180.)
            }),
        )
    });
    let verdict = world.judge(c);
    let (said, color) = cli::standing(&verdict, at.roles.warn);
    let resets = match verdict {
        resolve::Verdict::Left(_, Some(at)) => allowance::countdown(at, world.now),
        _ => None,
    };
    let mut standing = match resets {
        Some(r) => format!("{said} · resets in {r}"),
        None => said,
    };
    if let Some(p) = c.model.split_once(':').and_then(|(p, _)| world.providers.name(p)) {
        standing = format!("{p} · {standing}");
    }
    let buttons = row_buttons(i);
    let choices = [Some(effort), account]
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(n, m)| div().flex_none().when(n > 0, |d| d.max_w(160.)).child(m));
    let number = text(format!("{}", i + 1)).flex_none().text_xs().text_color("text-faint").w(14.);
    let line = div().flex_row().items_center().gap(8.).child(number);
    // Below ONE_LINE_ROW_FROM, the model has the first line to itself and the rest wraps
    // below it. The one line wraps too, for large text.
    let lines = if two_lines {
        vec![
            line.child(div().flex_1().min_w_0().child(model)),
            div()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(8.)
                .pl(22.)
                .children(choices)
                .child(buttons),
        ]
    } else {
        vec![
            line.flex_wrap()
                .child(div().flex_1().min_w(140.).child(model))
                .children(choices)
                .child(buttons),
        ]
    };
    div()
        .flex_col()
        .gap(4.)
        .px(10.)
        .py(8.)
        .when(i > 0, |d| d.border_t(1.).border_color("border"))
        .children(lines)
        .child(div().pl(22.).child(text(standing).text_xs().text_color(color)))
}

/// A model row's move-up and remove buttons; the first row's move-up keeps its place unseen.
fn row_buttons(i: usize) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(
            icon_button("arrow-up")
                .flex_none()
                .when(i == 0, |d| d.opacity(0.))
                .when(i > 0, |d| d.on_click(format!("up:{i}")).tooltip("Move up".to_owned())),
        )
        .child(
            icon_button("x")
                .flex_none()
                .on_click(format!("drop:{i}"))
                .tooltip("Remove this model".to_owned()),
        )
}

/// The models to pick from, by provider; `then` is the action prefix.
fn model_menu(
    world: &World,
    current: Option<&str>,
    then: &str,
    anchor: OverlayAnchor,
    max_h: f32,
) -> El {
    let latest = hal_sdk::models::latest(&world.models, current, &world.providers);
    let owned: Vec<ModelInfo> = latest.into_iter().cloned().collect();
    let mut rows = Vec::new();
    for group in hal_sdk::models::by_provider(&owned, &world.providers) {
        rows.push(ui::menu_heading(group.name.clone()));
        for m in group.models {
            let id = hal_sdk::models::model_id(m, &world.providers);
            rows.push(
                ui::menu_item(m.display_name.clone())
                    .selected(current == Some(id.as_str()))
                    .on_click(format!("{then}:{id}"))
                    .into_el(),
            );
        }
    }
    menu(rows, anchor, 260., max_h)
}

/// A menu of `(value, label)` items under "default" (the empty value),
/// sending `<then>:<value>`, with `current` ticked. Row `row` and lower
/// ones from the third open upward, as the model menu does.
fn choice_menu(
    items: impl Iterator<Item = (String, String)>,
    current: Option<&str>,
    then: &str,
    row: usize,
    w: f32,
) -> El {
    let items = std::iter::once((String::new(), "default".to_owned())).chain(items);
    let rows = items.map(|(v, label)| {
        ui::menu_item(label)
            .selected(current.unwrap_or_default() == v)
            .on_click(format!("{then}:{v}"))
            .into_el()
    });
    let anchor = if row >= 2 { OverlayAnchor::AboveRight } else { OverlayAnchor::BelowRight };
    menu(rows, anchor, w, 240.)
}

fn menu(rows: impl IntoIterator<Item = El>, anchor: OverlayAnchor, w: f32, max_h: f32) -> El {
    ui::menu_frame(anchor, "close").w(w).max_h(max_h).scroll_y().children(rows)
}

/// The floor and warn rows, shared by every role, and an error for a bad one.
fn thresholds(bad: &[&str], hl: Option<&str>, narrow: bool, view: u64) -> El {
    let floor = threshold(
        &input_id(FLOOR, view),
        "Skip a model at or under",
        "% left (every role)",
        hl == Some("floor"),
        narrow,
    );
    div()
        .flex_col()
        .gap(10.)
        .child(floor)
        .child(threshold(
            &input_id(WARN, view),
            "Warn under",
            "% left (alerts, every role)",
            false,
            narrow,
        ))
        .when(bad.contains(&ORDER), |d| {
            d.child(
                text("The floor can't be above the warn level. The last good pair is kept.")
                    .text_xs()
                    .text_color("danger"),
            )
        })
        .when(bad.iter().any(|b| *b != ORDER), |d| {
            d.child(
                text("A threshold is a whole number from 0 to 100. The last good one is kept.")
                    .text_xs()
                    .text_color("danger"),
            )
        })
}

/// One threshold; a narrow page puts the label above the input.
fn threshold(id: &str, label: &str, after: &str, highlighted: bool, narrow: bool) -> El {
    let label = text(label.to_owned()).text_sm().flex_none().text_color(if highlighted {
        "accent"
    } else {
        "text"
    });
    let input = div()
        .flex_row()
        .items_center()
        .gap(10.)
        .child(div().flex_none().w(64.).child(field(id, "", 1, &TAB_KEYS)))
        .when(narrow, |d| d.flex_wrap())
        .child(
            text(after.to_owned())
                .flex_1()
                // Narrow, the unit goes below the input rather than a word per line.
                .when(narrow, |d| d.min_w(120.))
                .when(!narrow, |d| d.min_w_0())
                .text_sm()
                .text_color("text-muted"),
        );
    if narrow {
        div().flex_col().gap(4.).child(label).child(input)
    } else {
        div()
            .flex_row()
            .items_center()
            .gap(10.)
            .child(label.w(165.))
            .child(input.flex_1().min_w_0())
    }
}

fn field(id: &str, placeholder: &str, lines: u32, keys: &[&str]) -> El {
    div()
        .px(10.)
        .py(6.)
        .rounded(ui::CONTROL_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border-strong")
        .text_sm()
        .child(text_input(id, placeholder).max_lines(lines).intercept(keys))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each threshold keeps its own error: a good value typed in one
    /// doesn't hide a bad one in the other. What's saved is the pair on the
    /// page, or nothing while the page shows a pair in the wrong order.
    #[test]
    fn thresholds_are_checked_apart() {
        let mut page = (store::Roles::default(), Vec::new(), Shown::default());
        let mut set = |input, text| {
            let changed = set_threshold(&mut page.0, &mut page.1, &mut page.2, input, text);
            (changed, (page.0.floor, page.0.warn), page.1.clone())
        };
        assert_eq!(set(FLOOR, "101"), (false, (10, 20), vec![FLOOR]));
        // The warn level is saved; the floor's error and last good value stay.
        assert_eq!(set(WARN, "30"), (true, (10, 30), vec![FLOOR]));
        assert_eq!(set(FLOOR, "15%"), (true, (15, 30), vec![]));
        // A floor above the warn level: refused, the last good pair kept.
        assert_eq!(set(FLOOR, "40"), (false, (15, 30), vec![ORDER]));
        // A warn level above the floor shown: the pair shown, 40/50, is saved.
        assert_eq!(set(WARN, "50"), (true, (40, 50), vec![]));
        // Under the floor shown again: refused while the page shows 40/35.
        assert_eq!(set(WARN, "35"), (false, (40, 50), vec![ORDER]));
    }

    /// Two pages (two views) keep their own typed thresholds: a floor one
    /// refused doesn't go with a warn level the other saves.
    #[test]
    fn two_pages_keep_their_own_thresholds() {
        let mut p = Orchestrator::default();
        p.roles.set_thresholds(15, 30).unwrap();
        assert!(!typed(&mut p, 1, FLOOR, "40"));
        assert_eq!((p.roles.floor, p.roles.warn), (15, 30));
        assert!(typed(&mut p, 2, WARN, "50"));
        assert_eq!((p.roles.floor, p.roles.warn), (15, 50), "page 2 shows floor 15");
        assert!(p.ui.pages[&2].bad.is_empty());
        // Page 1 is filled again with the saved pair, 15/50.
        assert!(p.ui.pages[&1].stale && !p.ui.pages[&2].stale, "page 1 refills");
        assert!(typed(&mut p, 1, FLOOR, "35"));
        assert_eq!((p.roles.floor, p.roles.warn), (35, 50));
        assert!(p.ui.pages[&1].bad.is_empty());
    }

    fn prompt_of(p: &mut Orchestrator, project: Option<&str>) -> String {
        p.list(project).get("builder").unwrap().prompt.clone()
    }

    /// What a draw does to a page's inputs: they hold `project`'s `role`.
    fn drawn(p: &mut Orchestrator, view: u64, project: Option<&str>, role: &str) {
        let page = p.ui.page(view);
        page.filled = Some((project.map(str::to_owned), role.to_owned()));
        page.stale = false;
    }

    /// The same role shown for project A, then B, in one page: typing
    /// changes only the list the inputs hold.
    #[test]
    fn typing_changes_only_the_list_shown() {
        let mut p = Orchestrator::default();
        let computer = prompt_of(&mut p, None);
        act(&mut p, 1, "select:builder");
        act(&mut p, 1, "scope:/work/a");
        drawn(&mut p, 1, Some("/work/a"), "builder");
        assert!(typed(&mut p, 1, PROMPT, "A's prompt"));
        act(&mut p, 1, "scope:/work/b");
        assert_eq!(p.ui.pages[&1].selected.as_deref(), Some("builder"), "the role stays");
        drawn(&mut p, 1, Some("/work/b"), "builder");
        assert!(typed(&mut p, 1, PROMPT, "B's prompt"));
        assert_eq!(prompt_of(&mut p, Some("/work/a")), "A's prompt");
        assert_eq!(prompt_of(&mut p, Some("/work/b")), "B's prompt");
        assert_eq!(prompt_of(&mut p, None), computer);
        act(&mut p, 1, "scope:");
        assert_eq!(p.ui.pages[&1].scope, None, "this computer");
    }

    /// An edit that arrives after the list or role changed, before the
    /// draw that fills the inputs again (a paired view's input), goes to
    /// the list and role its text came from.
    #[test]
    fn a_late_edit_goes_to_the_list_its_text_came_from() {
        let mut p = Orchestrator::default();
        let computer = prompt_of(&mut p, None);
        act(&mut p, 1, "select:builder");
        act(&mut p, 1, "scope:/work/a");
        drawn(&mut p, 1, Some("/work/a"), "builder");
        act(&mut p, 1, "scope:");
        act(&mut p, 1, "select:coordinator");
        assert!(typed(&mut p, 1, PROMPT, "A's prompt, late"));
        assert_eq!(prompt_of(&mut p, None), computer, "not the list shown now");
        assert_eq!(prompt_of(&mut p, Some("/work/a")), "A's prompt, late");
        // Never drawn: no input to take text from.
        assert!(!typed(&mut p, 2, PROMPT, "nothing"));
    }

    /// Two pages, each on its own project: each types into its own list,
    /// and the other page keeps what it has; a page on the computer's
    /// roles keeps its typed floor.
    #[test]
    fn two_pages_on_two_projects_keep_apart() {
        let mut p = Orchestrator::default();
        act(&mut p, 1, "scope:/work/a");
        act(&mut p, 2, "scope:/work/b");
        drawn(&mut p, 1, Some("/work/a"), "coordinator");
        drawn(&mut p, 2, Some("/work/b"), "coordinator");
        drawn(&mut p, 3, None, "coordinator");
        assert!(!typed(&mut p, 3, FLOOR, "40"), "waits for a higher warn level");
        assert!(typed(&mut p, 2, TITLE, "Lead"));
        assert_eq!(p.list(Some("/work/b")).get("coordinator").unwrap().title, "Lead");
        assert!(!p.has_own("/work/a"), "page 1's project has no copy");
        assert!(!p.ui.pages[&1].stale && !p.ui.pages[&3].stale);
        assert_eq!(p.ui.pages[&3].bad, [ORDER], "the floor typed waits");
        // A change to the computer's roles reaches the pages of projects
        // that use them, not one with its own.
        assert!(typed(&mut p, 3, TITLE, "Lead too"));
        assert!(p.ui.pages[&1].stale && !p.ui.pages[&2].stale);
        // A page's own menu and confirmations.
        act(&mut p, 1, "menu:scope");
        act(&mut p, 2, "remove");
        assert_eq!(p.ui.pages[&1].menu.as_deref(), Some("scope"));
        assert_eq!(p.ui.pages[&2].menu, None);
        assert!(p.ui.pages[&2].confirm_remove && !p.ui.pages[&1].confirm_remove);
    }

    /// Text that is already there (inputs filled again) makes no copy, and
    /// a blank title changes nothing.
    #[test]
    fn filling_the_inputs_makes_no_copy() {
        let mut p = Orchestrator::default();
        act(&mut p, 1, "scope:/work/a");
        drawn(&mut p, 1, Some("/work/a"), "coordinator");
        let title = p.roles.roles[0].title.clone();
        let prompt = p.roles.roles[0].prompt.clone();
        assert!(!typed(&mut p, 1, TITLE, &title));
        assert!(!typed(&mut p, 1, PROMPT, &prompt));
        assert!(!typed(&mut p, 1, TITLE, "  "));
        assert!(!p.has_own("/work/a"));
    }

    /// "Use the roles of this computer" asks once more, then removes the
    /// project's own list.
    #[test]
    fn use_the_computers_roles_asks_once_more() {
        let mut p = Orchestrator::default();
        act(&mut p, 1, "scope:/work/a");
        act(&mut p, 1, "select:builder");
        act(&mut p, 1, "drop:0");
        act(&mut p, 1, "add:hal.claude:claude-opus-5-5");
        assert!(p.has_own("/work/a"), "an edit made the copy");
        assert!(p.roles.get("builder").unwrap().candidates.is_empty(), "not the computer's");
        act(&mut p, 1, "use-computer");
        assert!(p.has_own("/work/a") && p.ui.pages[&1].confirm_drop);
        act(&mut p, 1, "use-computer");
        assert!(!p.has_own("/work/a"));
        assert!(store::kv_get("roles:/work/a").is_none());
        // Disarmed by anything else.
        act(&mut p, 1, "add:hal.claude:claude-opus-5-5");
        act(&mut p, 1, "use-computer");
        act(&mut p, 1, "menu:add");
        assert!(!p.ui.pages[&1].confirm_drop);
    }

    /// The Run section's project is taken once by its page.
    #[test]
    fn a_page_takes_the_runs_project_once() {
        let mut page = Page::default();
        take(&mut page, None);
        take(&mut page, Some(String::new()));
        assert_eq!(page.scope, None);
        take(&mut page, Some("/work/a".into()));
        assert_eq!(page.scope.as_deref(), Some("/work/a"));
        page.scope = None;
        take(&mut page, Some("/work/a".into()));
        assert_eq!(page.scope, None, "the user's choice stays");
        take(&mut page, Some("/work/b".into()));
        assert_eq!(page.scope.as_deref(), Some("/work/b"));
    }

    #[test]
    fn input_ids_are_the_views_own() {
        assert_eq!(input_id(PROMPT, 7), "prompt:7");
        assert_eq!(input_of("prompt:7"), PROMPT);
        assert_eq!(input_of(NEW_ROLE), NEW_ROLE);
    }

    #[test]
    fn tab_moves_through_the_inputs_and_wraps() {
        assert_eq!(next_input(NEW_ROLE, true, true), TITLE);
        assert_eq!(next_input(PROMPT, true, true), NEW_ROLE);
        assert_eq!(next_input(NEW_ROLE, false, true), PROMPT);
        assert_eq!(next_input(FLOOR, false, true), TITLE);
        // A project's roles: the thresholds aren't shown.
        assert_eq!(next_input(TITLE, true, false), PROMPT);
        assert_eq!(next_input(PROMPT, false, false), TITLE);
    }

    /// A remove armed by one click is disarmed by anything else done first.
    #[test]
    fn another_action_disarms_remove() {
        let mut p = Orchestrator::default();
        p.ui.page(1).confirm_remove = true;
        act(&mut p, 1, "menu:add");
        assert!(!p.ui.pages[&1].confirm_remove);
    }
}
