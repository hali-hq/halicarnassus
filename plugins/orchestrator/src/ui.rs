//! Settings → Roles: the role list on the left; the selected role on the
//! right, with its models in order (and how each stands now), the two
//! thresholds and its prompt. Every change is saved at once.

use std::collections::HashMap;

use hal_sdk::{
    allowance,
    ui::{self, MenuTrigger},
    *,
};

use crate::{
    Orchestrator, cli,
    resolve::{self, World},
    store::{self, Candidate, Role},
};

const TITLE: &str = "title";
const PROMPT: &str = "prompt";
const FLOOR: &str = "floor";
const WARN: &str = "warn";
const NEW_ROLE: &str = "new-role";
/// In `Ui::bad_thresholds`: the floor typed is above the warn level.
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
    /// The selected role's id.
    selected: Option<String>,
    /// The open menu: `model:<i>`, `effort:<i>`, `account:<i>` or `add`.
    menu: Option<String>,
    /// Remove was pressed once for the selected role.
    confirm_remove: bool,
    /// Each view's page: a new mount (the Settings window opened again,
    /// or a page on another computer) starts with empty inputs.
    pages: HashMap<u64, Page>,
}

/// What one view's page holds apart from the saved roles.
#[derive(Default)]
struct Page {
    /// The role whose text its inputs were filled with, once.
    role: String,
    /// The floor and warn text typed since.
    shown: Shown,
    /// The thresholds typed wrong (`FLOOR`, `WARN`, or [`ORDER`]).
    bad: Vec<&'static str>,
}

/// The floor's and the warn level's typed text (none: the saved value).
type Shown = [Option<String>; 2];

impl Ui {
    /// Fill the inputs again at the next draw: the roles changed elsewhere
    /// (`hal call orchestrator`).
    pub fn refill(&mut self) {
        self.pages.clear();
    }
}

fn selected(p: &Orchestrator) -> Option<&Role> {
    let id = p.ui.selected.as_deref();
    id.and_then(|id| p.roles.get(id)).or_else(|| p.roles.roles.first())
}

/// An event from `view`'s page.
pub fn handle(p: &mut Orchestrator, view: Option<u64>, event: UiEvent) {
    match event {
        UiEvent::Action(action) => act(p, &action),
        UiEvent::InputChanged(state) => {
            if typed(p, view.unwrap_or_default(), &state.id, &state.text) {
                store::save(&p.roles);
            }
        }
        UiEvent::InputKey((input, key)) if TAB_KEYS.contains(&key.as_str()) => {
            host::focus_input(next_input(&input.id, key == "tab"));
        }
        UiEvent::InputKey((input, key)) if input.id == NEW_ROLE && key == "enter" => {
            p.ui.confirm_remove = false;
            if let Some(id) = p.roles.add(&input.text) {
                host::set_input_text(NEW_ROLE, "");
                select(p, id);
                store::save(&p.roles);
            }
        }
        _ => {}
    }
}

/// The input after (or before) `id` in tab order, wrapping around.
fn next_input(id: &str, forward: bool) -> &'static str {
    let at = TAB_ORDER.iter().position(|i| *i == id).unwrap_or(0);
    let step = if forward { 1 } else { TAB_ORDER.len() - 1 };
    TAB_ORDER[(at + step) % TAB_ORDER.len()]
}

fn select(p: &mut Orchestrator, id: String) {
    p.ui.selected = Some(id);
    p.ui.menu = None;
    p.ui.confirm_remove = false;
    p.ui.refill();
}

/// Text typed into `input` on `view`'s page: whether the roles changed.
fn typed(p: &mut Orchestrator, view: u64, input: &str, text: &str) -> bool {
    p.ui.confirm_remove = false;
    let Some(id) = selected(p).map(|r| r.id.clone()) else { return false };
    match input {
        TITLE if !text.trim().is_empty() => {
            if let Some(r) = p.roles.get_mut(&id) {
                text.trim().clone_into(&mut r.title);
            }
        }
        PROMPT => {
            if let Some(r) = p.roles.get_mut(&id) {
                text.clone_into(&mut r.prompt);
            }
        }
        FLOOR | WARN => {
            let page = p.ui.pages.entry(view).or_default();
            let saved = set_threshold(&mut p.roles, &mut page.bad, &mut page.shown, input, text);
            // Other pages show the saved pair at their next draw.
            if saved {
                p.ui.pages.retain(|v, _| *v == view);
            }
            return saved;
        }
        _ => return false,
    }
    true
}

/// A threshold typed into `input` (`FLOOR` or `WARN`). The pair on the
/// page is saved: each typed value that is a whole number from 0 to 100,
/// else the saved one. An unreadable value is noted in `bad`, and a floor
/// above the warn level as [`ORDER`]; then the last good pair stays.
/// Whether the saved pair changed.
fn set_threshold(
    roles: &mut store::Roles,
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

fn act(p: &mut Orchestrator, action: &str) {
    let (name, arg) = action.split_once(':').unwrap_or((action, ""));
    if name != "remove" {
        p.ui.confirm_remove = false;
    }
    if name == "select" {
        return select(p, arg.to_owned());
    }
    if name == "menu" {
        p.ui.menu = (p.ui.menu.as_deref() != Some(arg)).then(|| arg.to_owned());
        return;
    }
    p.ui.menu = None;
    let Some(id) = selected(p).map(|r| r.id.clone()) else { return };
    let (index, value) = arg.split_once(':').unwrap_or((arg, ""));
    let index = index.parse::<usize>().ok();
    let value = Some(value.to_owned()).filter(|v| !v.is_empty());
    let Some(role) = p.roles.get_mut(&id) else { return };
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
            if let Some(s) = store::shipped(&id) {
                s.prompt.clone_into(&mut role.prompt);
                host::set_input_text(PROMPT, s.prompt);
            }
        }
        ("remove", _) => {
            if !p.ui.confirm_remove {
                p.ui.confirm_remove = true;
                return;
            }
            p.roles.remove(&id);
            let first = p.roles.roles.first().map(|r| r.id.clone()).unwrap_or_default();
            select(p, first);
        }
        _ => return,
    }
    store::save(&p.roles);
}

// ---- Drawing --------------------------------------------------------------------

pub fn render(p: &mut Orchestrator, world: &World, view: &ViewInfo) -> El {
    let Some(role) = selected(p).cloned() else { return div() };
    // The inputs keep text set before they're drawn.
    let page = p.ui.pages.entry(view.id).or_default();
    if page.role != role.id {
        host::set_input_text(TITLE, &role.title);
        host::set_input_text(PROMPT, &role.prompt);
        host::set_input_text(FLOOR, &p.roles.floor.to_string());
        host::set_input_text(WARN, &p.roles.warn.to_string());
        *page = Page { role: role.id.clone(), ..Page::default() };
    }
    let bad = page.bad.clone();
    let hl = highlighted_setting(view);
    // A narrow page (another computer's Settings in a pane) stacks the
    // role list over the role.
    let narrow = view.width > 0. && view.width < NARROW_BELOW;
    let two_lines = view.width > 0. && view.width < ONE_LINE_ROW_FROM;
    div()
        .size_full()
        .flex_row()
        .when(narrow, |d| d.flex_col())
        .child(role_list(p, world, &role.id, narrow))
        .child(detail(p, world, &role, hl.as_deref(), &bad, narrow, two_lines))
}

fn role_list(p: &Orchestrator, world: &World, current: &str, narrow: bool) -> El {
    let rows = p.roles.roles.iter().map(|r| {
        let on = r.id == current;
        let (first, color) = match r.candidates.first() {
            Some(c) => {
                let v = world.judge(c);
                let (said, color) = cli::standing(&v, p.roles.warn);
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
        NEW_ROLE,
        "New role name ⏎",
        1,
        &["enter", "tab", "shift-tab"],
    )))
}

fn detail(
    p: &Orchestrator,
    world: &World,
    role: &Role,
    hl: Option<&str>,
    bad: &[&str],
    narrow: bool,
    two_lines: bool,
) -> El {
    let shipped = store::shipped(&role.id);
    let resolved = resolve::resolve(role, &p.roles, world);
    let rows =
        role.candidates.iter().enumerate().map(|(i, c)| candidate_row(p, world, i, c, two_lines));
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
            (p.ui.menu.as_deref() == Some("add"))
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
                .child(div().flex_1().child(field(TITLE, "Role name", 1, &TAB_KEYS)))
                .when(role.id != store::COORDINATOR, |d| {
                    let label =
                        if p.ui.confirm_remove { "Click again to remove" } else { "Remove role" };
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
        .child(thresholds(bad, hl, narrow))
        .child(div().h(4.))
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .child(ui::section_heading_highlighted("Prompt", hl == Some("prompt"))),
                )
                .when(prompt_changed, |d| {
                    d.child(ghost_button("Reset to the default").text_xs().on_click("reset-prompt"))
                }),
        )
        .child(
            field(
                PROMPT,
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

fn candidate_row(p: &Orchestrator, world: &World, i: usize, c: &Candidate, two_lines: bool) -> El {
    let open = |what: &str| p.ui.menu.as_deref() == Some(format!("{what}:{i}").as_str());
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
    let (said, color) = cli::standing(&verdict, p.roles.warn);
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
fn thresholds(bad: &[&str], hl: Option<&str>, narrow: bool) -> El {
    let floor = threshold(
        FLOOR,
        "Skip a model at or under",
        "% left (every role)",
        hl == Some("floor"),
        narrow,
    );
    div()
        .flex_col()
        .gap(10.)
        .child(floor)
        .child(threshold(WARN, "Warn under", "% left (alerts, every role)", false, narrow))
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
        // Page 1 is filled again with the saved pair, 15/50, so an edit
        // there goes with what it shows.
        assert!(!p.ui.pages.contains_key(&1), "page 1 refills");
        assert!(typed(&mut p, 1, FLOOR, "35"));
        assert_eq!((p.roles.floor, p.roles.warn), (35, 50));
        assert!(p.ui.pages[&1].bad.is_empty());
    }

    #[test]
    fn tab_moves_through_the_inputs_and_wraps() {
        assert_eq!(next_input(NEW_ROLE, true), TITLE);
        assert_eq!(next_input(PROMPT, true), NEW_ROLE);
        assert_eq!(next_input(NEW_ROLE, false), PROMPT);
        assert_eq!(next_input(FLOOR, false), TITLE);
    }

    /// A remove armed by one click is disarmed by anything else done first.
    #[test]
    fn another_action_disarms_remove() {
        let mut p = Orchestrator::default();
        p.ui.confirm_remove = true;
        act(&mut p, "menu:add");
        assert!(!p.ui.confirm_remove);
    }
}
