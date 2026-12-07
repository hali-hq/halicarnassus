//! The model menu: which model a thread runs and at what effort. ⌥P or a
//! click on the model chip opens it with its filter focused; typing filters
//! the models, ↑/↓ and Enter pick one, ←/→ change the effort (it stays open),
//! Escape closes.
//!
//! Picking another provider's model for a thread that has started hands it
//! over to that provider (the host ends the session and sends the new one a
//! recap of the conversation), so the menu asks first: Enter hands over,
//! Escape goes back to the models.

use hal_sdk::{
    accounts,
    agent::AccountsView,
    ui::{self, FilterAction},
};

use super::*;

/// The menu's filter field for `thread`.
pub(crate) fn filter_id(thread: &str) -> String {
    format!("composer-model:{thread}")
}

/// The models the menu offers `info`'s thread: the newest of each family,
/// less the hidden ones, plus its own (see `shown_models`).
fn listed(info: &ThreadInfo, models: &[ModelInfo]) -> Vec<ModelInfo> {
    let (current, _) = model_name(info, models);
    shown_models(latest_models(models, current.as_deref()), current.as_deref())
        .into_iter()
        .cloned()
        .collect()
}

/// One row in the model menu (local or remote): a model, on one of its
/// provider's accounts where that provider has several.
#[derive(Clone)]
struct MenuModel {
    id: String,
    display_name: String,
    provider_id: String,
    provider_name: String,
    /// The account this row runs the model on: (id, name). `None` where the
    /// provider has one account (or none).
    account: Option<(String, String)>,
    /// The row the thread is on: its model, on its account.
    current: bool,
}

impl MenuModel {
    /// "Claude Code · Work": the group it's in.
    fn group(&self) -> Option<String> {
        self.account.as_ref().map(|(_, name)| format!("{} · {name}", self.provider_name))
    }

    fn account_id(&self) -> Option<&str> {
        self.account.as_ref().map(|(id, _)| id.as_str())
    }
}

/// Mark the row `info`'s thread is on in `rows`: its model (`current`), on
/// the account `ticked` names for its provider. A thread whose account was
/// removed (on `removed_on`, its provider) has no row ticked on another
/// account, nor on the one account left (a row that names none).
fn mark_current(
    rows: &mut [MenuModel],
    current: Option<&str>,
    removed_on: Option<&str>,
    ticked: impl Fn(&str) -> Option<String>,
) {
    for row in rows.iter_mut() {
        row.current = current == Some(row.id.as_str())
            && removed_on != Some(row.provider_id.as_str())
            && row.account_id().is_none_or(|id| ticked(&row.provider_id).as_deref() == Some(id));
    }
}

/// The provider whose account `info`'s thread was bound to and that was
/// removed, if it was.
fn removed_on(info: &ThreadInfo) -> Option<&str> {
    info.account.as_ref().filter(|a| a.removed).map(|a| a.provider.as_str())
}

/// `rows`, each model of a provider with several accounts once per account:
/// grouped by account (in the provider's order), where its first model was.
fn by_account(rows: &[MenuModel], views: &[AccountsView]) -> Vec<MenuModel> {
    let mut out: Vec<MenuModel> = Vec::with_capacity(rows.len());
    let mut done: Vec<String> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let Some(accounts) = accounts::several(views, &row.provider_id) else {
            out.push(MenuModel { account: None, ..row.clone() });
            continue;
        };
        if done.contains(&row.provider_id) {
            continue;
        }
        done.push(row.provider_id.clone());
        for account in accounts {
            for m in rows[i..].iter().filter(|m| m.provider_id == row.provider_id) {
                out.push(MenuModel {
                    account: Some((account.id.clone(), account.name.clone())),
                    ..m.clone()
                });
            }
        }
    }
    out
}

/// Models offered in `info`'s model menu, whether local or remote, plus
/// whether a remote server's catalog is still loading.
fn menu_models(
    info: &ThreadInfo,
) -> (Option<String>, Vec<MenuModel>, Vec<String>, Option<String>, bool) {
    if hal_sdk::is_remote(&info.id) {
        let fetched = host::remote_models(&info.id);
        let loading = fetched.is_none();
        let choice = hal_sdk::remote::resolve_model(info, fetched.as_deref());
        let current = choice.id;
        let levels = choice.effort_levels;
        let effort = hal_sdk::remote::effort(info, &levels);
        let rows = fetched
            .unwrap_or_default()
            .into_iter()
            .map(|m| {
                let provider_id = provider_of(&m.value);
                let provider_name =
                    if m.provider.is_empty() { provider_id.clone() } else { m.provider };
                // That computer's own accounts, never joined to ours.
                let account = m.account.map(|id| {
                    let name = m.account_name.unwrap_or_else(|| id.clone());
                    (id, name)
                });
                MenuModel {
                    id: m.value,
                    display_name: m.display_name,
                    provider_id,
                    provider_name,
                    account,
                    current: false,
                }
            })
            .collect::<Vec<_>>();
        // The account the owner says the thread is on; else, the model's
        // first row (an owner that doesn't say).
        let bound = info.account.as_ref().map(|a| a.id.clone());
        let mut rows = rows;
        mark_current(&mut rows, current.as_deref(), removed_on(info), |_| bound.clone());
        if bound.is_none()
            && let Some(row) = rows.iter_mut().find(|r| current.as_deref() == Some(r.id.as_str()))
        {
            row.current = true;
        }
        return (current, rows, levels, effort, loading);
    }
    let models = all_models();
    let (current, _) = model_name(info, &models);
    let levels = effort_levels(info, &models);
    let effort = pinned_effort(info, &models);
    let rows: Vec<MenuModel> = listed(info, &models)
        .into_iter()
        .map(|m| {
            let id = model_id(&m);
            let provider_id = provider_of(&m.value);
            let provider_name = plugin_provider(&m.value)
                .map(|(_, name)| name)
                .unwrap_or_else(|| provider_id.clone());
            MenuModel {
                id,
                display_name: m.display_name,
                provider_id,
                provider_name,
                account: None,
                current: false,
            }
        })
        .collect();
    let views = accounts::views();
    let mut rows = by_account(&rows, &views);
    mark_current(&mut rows, current.as_deref(), removed_on(info), |provider| {
        accounts::ticked(info.account.as_ref(), provider, &views)
    });
    (current, rows, levels, effort, false)
}

/// Indices into `models` of those matching `query`, best first (all of them,
/// in order, when nothing's typed). The name counts for more than the id.
fn matching_menu(models: &[MenuModel], query: &str) -> Vec<usize> {
    let query = query.trim();
    if query.is_empty() {
        return (0..models.len()).collect();
    }
    let mut scored: Vec<(i32, usize)> = models
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let score = util::fuzzy_score(query, &m.display_name)
                .map(|s| s + 1000)
                .or_else(|| util::fuzzy_score(query, &m.id))
                .or_else(|| util::fuzzy_score(query, &m.group()?))?;
            Some((score, i))
        })
        .collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, i)| i).collect()
}

/// Indices into `models` of those matching `query`, best first (all of them,
/// in order, when nothing's typed). The name counts for more than the id.
#[cfg(test)]
pub(crate) fn matching(models: &[ModelInfo], query: &str) -> Vec<usize> {
    let query = query.trim();
    if query.is_empty() {
        return (0..models.len()).collect();
    }
    let mut scored: Vec<(i32, usize)> = models
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let score = util::fuzzy_score(query, &m.display_name)
                .map(|s| s + 1000)
                .or_else(|| util::fuzzy_score(query, &m.value))?;
            Some((score, i))
        })
        .collect();
    // Stable: equal scores keep the catalog's order.
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, i)| i).collect()
}

impl Composer {
    /// Open (or, if it's open, close) `thread`'s model menu, its model
    /// highlighted and the filter focused once it's drawn.
    pub(crate) fn toggle_model_menu(&mut self, thread: &str) {
        if self.menu.as_ref().is_some_and(|(t, m)| t == thread && *m == Menu::Model) {
            self.close_model_menu(thread);
            return;
        }
        if !hal_sdk::remote::supports(thread, "settings") {
            return;
        }
        let Some(info) = host::thread(thread) else { return };
        let (_, rows, _, _, _) = menu_models(&info);
        let initial = rows.iter().position(|m| m.current).unwrap_or(0);
        self.close_menus();
        self.model_menu.open(filter_id(thread), initial);
        self.menu = Some((thread.to_owned(), Menu::Model));
    }

    /// Close the menu; the keyboard goes back to the message.
    pub(crate) fn close_model_menu(&mut self, thread: &str) {
        self.close_menus();
        host::focus_input(&input_id(thread));
    }

    /// A key in the menu's filter: ↑/↓ move, Enter picks, ←/→ change the
    /// effort, Escape closes.
    pub(crate) fn model_key(&mut self, state: &InputState, thread: &str, key: &str) {
        let Some(info) = host::thread(thread) else { return };
        if self.handover_for(thread).is_some() {
            // Two rows: hand over, cancel.
            match self.model_menu.on_key(state, key, 2) {
                FilterAction::Submit(0) => self.answer_handover(thread),
                FilterAction::Submit(_) | FilterAction::SubmitEmpty | FilterAction::Close => {
                    self.cancel_handover(thread);
                }
                FilterAction::Moved(_) | FilterAction::Extra | FilterAction::Ignored => {}
            }
            return;
        }
        let (_, listed, levels, current_effort, _) = menu_models(&info);
        let rows = matching_menu(&listed, self.model_menu.query());
        match self.model_menu.on_key(state, key, rows.len()) {
            FilterAction::Submit(ix) => {
                if let Some(m) = rows.get(ix).and_then(|&i| listed.get(i)) {
                    self.pick_model(thread, &info, &m.id, m.account_id());
                } else {
                    self.close_model_menu(thread);
                }
            }
            FilterAction::SubmitEmpty | FilterAction::Close => self.close_model_menu(thread),
            FilterAction::Extra if matches!(key, "left" | "right") => {
                if levels.is_empty() {
                    return;
                }
                let at = levels.iter().position(|l| current_effort.as_deref() == Some(l.as_str()));
                let next = match (at, key) {
                    (None, _) => 0,
                    (Some(i), "left") => i.saturating_sub(1),
                    (Some(i), _) => (i + 1).min(levels.len() - 1),
                };
                host::set_effort(thread, Some(&levels[next]));
            }
            FilterAction::Moved(_) | FilterAction::Extra | FilterAction::Ignored => {}
        }
    }

    /// Back from the handover question to the models.
    pub(crate) fn cancel_handover(&mut self, thread: &str) {
        if let Some(question) = self.handover.take() {
            withdraw_handover(&question);
        }
        self.model_menu.open(filter_id(thread), 0);
    }

    /// The question the menu is asking about `thread`, if it is.
    fn handover_for(&self, thread: &str) -> Option<&HandoverQuestion> {
        self.handover.as_ref().filter(|q| q.thread == thread)
    }

    /// The host asks whether to hand `thread` over to `model`: a pick of
    /// ours would move it to another provider (`ask-handover`, which only
    /// the host may call). Answering picks the same model again, which the
    /// host takes as the user's confirmation only on the same binding and
    /// soon after; anything else ends the question there (#440).
    pub(crate) fn ask_handover(&mut self, thread: &str, model: &str, account: Option<&str>) {
        // Asked again about this thread: the host's question is the new
        // one, so the one shown isn't withdrawn (that would end it).
        if self.handover.as_ref().is_some_and(|q| q.thread == thread) {
            self.handover = None;
        }
        self.close_menus();
        self.handover = Some(HandoverQuestion {
            thread: thread.to_owned(),
            model: model.to_owned(),
            account: account.map(str::to_owned),
        });
        // The question's rows, Hand over first, and nothing typed.
        self.model_menu.open(filter_id(thread), 0);
        self.menu = Some((thread.to_owned(), Menu::Model));
    }

    /// Ask the host to switch `thread` to model `id` (on `account`, a row
    /// of a provider with several), and close the menu. Whether that hands
    /// the thread over to another provider, or moves it to another
    /// account, is the host's to say: if so, it doesn't switch but asks
    /// ([`Composer::ask_handover`]), and only the question's answer
    /// ([`Composer::answer_handover`]) moves it.
    pub(crate) fn pick_model(
        &mut self,
        thread: &str,
        info: &ThreadInfo,
        id: &str,
        account: Option<&str>,
    ) {
        let current = current_model(thread, info);
        if let Some(question) = self.handover.take() {
            withdraw_handover(&question);
        }
        // Every pick goes to the host, which tells nothing from a change
        // and a handover: what the menu shows for a thread with no model
        // of its own is a guess (#440). Picking the current model costs a
        // remote thread one request the owner finds there's nothing to do.
        match account {
            Some(account) => host::set_model_account(thread, Some(id), Some(account)),
            None => host::set_model(thread, Some(id)),
        }
        // Another account than the thread's: the host asks first.
        let moves = account.is_some_and(|a| info.account.as_ref().is_some_and(|b| b.id != a));
        // Saying what it switched to only where it surely did: a handover
        // says so itself, and with no model of its own the thread's
        // provider is the host's to know.
        if info.model.is_some()
            && current.as_deref() != Some(id)
            && !moves
            && !crosses_providers(info, current.as_deref(), id)
        {
            if !hal_sdk::is_remote(thread) {
                pin_effort(thread);
            }
            if let Some(info) = host::thread(thread) {
                notify_model(&info, Some(id));
            }
        }
        self.close_model_menu(thread);
    }

    /// "Hand over", the question's answer: the one model change that may
    /// hand `thread` over, and only to the model the host asked about, on
    /// the same binding (it asks again otherwise).
    pub(crate) fn answer_handover(&mut self, thread: &str) {
        let Some(question) = self.handover.take().filter(|q| q.thread == thread) else {
            return self.close_model_menu(thread);
        };
        let answer = format!("{HANDOVER_ANSWER}{}", question.model);
        host::set_model_account(thread, Some(&answer), question.account.as_deref());
        self.close_model_menu(thread);
    }

    /// The menu, drawn above the model chip: the filter, the effort levels
    /// (always in view), then the matching models, one compact line each.
    pub(crate) fn model_menu(&self, info: &ThreadInfo) -> El {
        let (current, listed, levels, effort, loading) = menu_models(info);
        if let Some(question) = self.handover_for(&info.id) {
            let from = current.as_deref().map(provider_of);
            return self.handover_question(&listed, question, from.as_deref());
        }
        let rows = matching_menu(&listed, self.model_menu.query());
        // With more than one provider, each model says whose it is.
        let mixed = listed.iter().any(|m| {
            Some(m.provider_name.as_str()) != listed.first().map(|f| f.provider_name.as_str())
        });
        let picked = self.model_menu.picked();

        let empty = if loading {
            format!("Loading models from {}…", remote::server_name(&info.id))
        } else if listed.is_empty() {
            "No models are available for this thread".to_owned()
        } else {
            "No model matches".to_owned()
        };

        // Nothing typed: a heading over each account's models. Typing mixes
        // them, so each row says whose account it is.
        let grouped = self.model_menu.query().trim().is_empty();
        let mut last_group: Option<String> = None;
        let items = rows
            .iter()
            .enumerate()
            .filter_map(|(ix, &i)| listed.get(i).map(|m| (ix, m)))
            .map(|(ix, m)| {
                let group = m.group();
                // Typed: the account goes first and takes the row's spare
                // width (a hint is capped, and "Claude Code · " would
                // leave no room for the name at large text sizes).
                let account = m.account.as_ref().filter(|_| !grouped).map(|(_, name)| {
                    if mixed { format!("{name} · {}", m.provider_name) } else { name.clone() }
                });
                let whose = match &group {
                    None if mixed => m.provider_name.clone(),
                    Some(_) | None => String::new(),
                };
                let glyph = models::provider_icon(&m.provider_id);
                let pick = match m.account_id() {
                    Some(account) => action("model-account", format!("{account} {}", m.id)),
                    None => action("model", &m.id),
                };
                let mut item = ui::menu_item(m.display_name.clone()).icon(glyph).hint(whose);
                if let Some(account) = account {
                    item = item.detail(account);
                }
                let item =
                    item.selected(m.current).highlighted(ix == picked).on_click(pick).into_el();
                // The heading goes in its group's first row, so each row
                // stays one child of the list (the highlight scrolls by
                // index).
                let heading = (grouped && group.is_some() && group != last_group)
                    .then(|| group.clone().unwrap_or_default());
                last_group = group;
                match heading {
                    Some(heading) => {
                        div().flex_none().flex_col().child(ui::menu_heading(heading)).child(item)
                    }
                    None => item,
                }
            });

        self.model_menu
            .view_ref(OverlayAnchor::AboveLeft, "close-menu", "Find a model · ←→ effort")
            .width(320.)
            .max_height(280.)
            .extra_keys(&["left", "right"])
            .header(effort_row(&levels, effort.as_deref()))
            .header(ui::menu_separator())
            .empty(empty)
            .rows(items)
            .into_el()
    }
}

/// The name of `account` as the exact (`model`, `account`) row has it, else
/// its id. Account ids are each provider's own ("work" can be two providers'
/// accounts), so a row for another model, perhaps another provider's, never
/// names it.
fn account_name(listed: &[MenuModel], model: &str, account: &str) -> String {
    listed
        .iter()
        .filter(|m| m.id == model && m.provider_id == provider_of(model))
        .find_map(|m| m.account.as_ref().filter(|(a, _)| a == account).map(|(_, n)| n.clone()))
        .unwrap_or_else(|| account.to_owned())
}

impl Composer {
    /// The menu asking whether to hand the thread over to another
    /// provider's model, or move it to another account of its own (`from`:
    /// the provider it's on): Hand over / Move (Enter) and Cancel.
    fn handover_question(
        &self,
        listed: &[MenuModel],
        question: &HandoverQuestion,
        from: Option<&str>,
    ) -> El {
        let model = question.model.as_str();
        let account = question.account.as_deref();
        let to = listed
            .iter()
            .find(|m| m.id == model && (account.is_none() || m.account_id() == account))
            .or_else(|| listed.iter().find(|m| m.id == model));
        let to_provider_id = to.map_or_else(|| provider_of(model), |m| m.provider_id.clone());
        let to_provider = to.map_or_else(|| provider_of(model), |m| m.provider_name.clone());
        let to_model = to.map_or_else(|| model.to_owned(), |m| m.display_name.clone());
        // The account's name as its row has it, else its id.
        let to_account = account.map(|id| account_name(listed, model, id));
        let picked = self.model_menu.picked();
        let glyph = models::provider_icon(&to_provider_id);
        let moves = from == Some(to_provider_id.as_str()) && to_account.is_some();
        let (title, answer, note) = match &to_account {
            Some(name) if moves => (
                format!("Move to {to_provider} · {name}?"),
                format!("Move to {name}"),
                Some(MOVE_NOTE),
            ),
            Some(name) => (
                format!("Hand over to {to_provider} · {name}?"),
                format!("Hand over to {to_model}"),
                None,
            ),
            None => {
                (format!("Hand over to {to_provider}?"), format!("Hand over to {to_model}"), None)
            }
        };
        let mut menu = self
            .model_menu
            .view_ref(
                OverlayAnchor::AboveLeft,
                "close-menu",
                if moves { "Move?" } else { "Hand over?" },
            )
            .width(320.)
            .max_height(280.)
            .header(div().px(6.).pb(4.).text_sm().text_color("text").child(title));
        if let Some(note) = note {
            menu = menu.header(div().px(6.).pb(4.).text_xs().text_color("text-muted").child(note));
        }
        menu.header(ui::menu_separator())
            .row(
                ui::menu_item(answer)
                    .icon(glyph)
                    .hint("↵")
                    .highlighted(picked == 0)
                    .on_click(action("handover-answer", "")),
            )
            .row(
                ui::menu_item("Cancel")
                    .hint("esc")
                    .highlighted(picked == 1)
                    .on_click(action("handover-cancel", "")),
            )
            .into_el()
    }
}

/// What moving a started thread to another account of its provider does
/// (docs/design/provider-accounts.md §3).
const MOVE_NOTE: &str =
    "The conversation carries on there with its full history. Running background tasks stop.";

/// The menu asking whether to hand a thread over to another provider's
/// model, as the host asked ([`Composer::ask_handover`]).
pub(crate) struct HandoverQuestion {
    thread: String,
    /// The model it asks about: answering picks exactly this one.
    model: String,
    /// The account it asks about, when the host named one: answering picks
    /// exactly this one too.
    account: Option<String>,
}

/// The user said no to `question` (or left it): end it at the host too,
/// which needs no model and changes none.
pub(crate) fn withdraw_handover(question: &HandoverQuestion) {
    host::set_model(&question.thread, Some(HANDOVER_WITHDRAW));
}

/// What `set-model` carries for the question's answer: this, then the
/// model. The host tells it from an ordinary pick by it (its
/// `HANDOVER_ANSWER`; no WIT change).
const HANDOVER_ANSWER: &str = "\nhandover-answer\n";

/// What `set-model` carries, alone, when the question is dismissed (the
/// host's `HANDOVER_WITHDRAW`).
const HANDOVER_WITHDRAW: &str = "\nhandover-withdraw\n";

/// The model `thread` (`info`) runs now, as its menu marks it.
fn current_model(thread: &str, info: &ThreadInfo) -> Option<String> {
    if hal_sdk::is_remote(thread) {
        hal_sdk::remote::resolve_model(info, host::remote_models(thread).as_deref()).id
    } else {
        model_name(info, &all_models()).0
    }
}

/// Whether picking `id` for `info`'s thread, now on `current`, may move a
/// thread that holds conversation to another provider (a handover), as far
/// as a plugin can see: a session, held messages, or anything in its
/// transcript. Only for what the menu says; the host decides.
fn crosses_providers(info: &ThreadInfo, current: Option<&str>, id: &str) -> bool {
    let Some(current) = current else { return false };
    let bound = info.session_id.is_some()
        || !info.outbox.is_empty()
        || (!hal_sdk::is_remote(&info.id) && !host::thread_items(&info.id).is_empty());
    bound && provider_of(current) != provider_of(id)
}

/// The effort levels the thread's model takes, as a row of small chips,
/// the current one lit (or a note when it takes none).
fn effort_row(levels: &[String], effort: Option<&str>) -> El {
    let row = div().flex_row().items_center().gap(4.).px(6.).pb(2.).text_xs();
    if levels.is_empty() {
        return row.text_color("text-muted").child("No effort levels for this model");
    }
    row.child(text("Effort").text_color("text-faint").flex_none().mr(2.)).children(
        levels.iter().map(|level| {
            let selected = effort == Some(level.as_str());
            div()
                .px(6.)
                .py(2.)
                .rounded(5.)
                .flex_none()
                .when(selected, |d| d.bg("accent-soft").text_color("text"))
                .when(!selected, |d| d.text_color("text-muted").hover(|s| s.bg("surface-hover")))
                .on_click(action("effort", level))
                .child(effort_label(level))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::AccountRef;

    fn model(value: &str, name: &str) -> ModelInfo {
        ModelInfo {
            value: value.into(),
            display_name: name.into(),
            description: String::new(),
            effort_levels: Vec::new(),
        }
    }

    fn row(id: &str, provider: &str) -> MenuModel {
        MenuModel {
            id: id.into(),
            display_name: id.into(),
            provider_id: provider.into(),
            provider_name: provider.into(),
            account: None,
            current: false,
        }
    }

    fn claude_accounts(ids: &[(&str, &str, bool)]) -> Vec<AccountsView> {
        vec![AccountsView {
            provider: "hal.claude".into(),
            accounts: ids
                .iter()
                .map(|(id, name, default)| hal_sdk::agent::AccountEntry {
                    id: (*id).into(),
                    name: (*name).into(),
                    initials: name[..1].into(),
                    default: *default,
                    state: "ready".into(),
                })
                .collect(),
        }]
    }

    #[test]
    fn a_provider_with_several_accounts_lists_its_models_once_per_account() {
        let rows = vec![
            row("hal.claude:opus", "hal.claude"),
            row("hal.codex:gpt", "hal.codex"),
            row("hal.claude:sonnet", "hal.claude"),
        ];
        let views = claude_accounts(&[("work", "Work", true), ("personal", "Personal", false)]);
        let got: Vec<(String, Option<String>)> = by_account(&rows, &views)
            .into_iter()
            .map(|m| (m.id, m.account.map(|(id, _)| id)))
            .collect();
        let pair = |id: &str, a: Option<&str>| (id.to_owned(), a.map(str::to_owned));
        assert_eq!(
            got,
            [
                pair("hal.claude:opus", Some("work")),
                pair("hal.claude:sonnet", Some("work")),
                pair("hal.claude:opus", Some("personal")),
                pair("hal.claude:sonnet", Some("personal")),
                pair("hal.codex:gpt", None),
            ]
        );
        // One account: as before, one row per model.
        let one = claude_accounts(&[("main", "Main", true)]);
        let rows = vec![row("hal.claude:opus", "hal.claude")];
        assert!(by_account(&rows, &one).iter().all(|m| m.account.is_none()));
    }

    #[test]
    fn only_the_threads_model_and_account_is_ticked() {
        let views = claude_accounts(&[("work", "Work", true), ("personal", "Personal", false)]);
        let rows = || by_account(&[row("hal.claude:opus", "hal.claude")], &views);
        let ticked = |account: Option<AccountRef>| {
            let mut rows = rows();
            let removed = account.as_ref().filter(|a| a.removed).map(|a| a.provider.clone());
            mark_current(&mut rows, Some("hal.claude:opus"), removed.as_deref(), |p| {
                accounts::ticked(account.as_ref(), p, &views)
            });
            rows.into_iter().filter(|m| m.current).map(|m| m.account.unwrap().0).collect::<Vec<_>>()
        };
        let on = |id: &str, removed: bool| {
            Some(AccountRef {
                provider: "hal.claude".into(),
                id: id.into(),
                name: id.into(),
                removed,
            })
        };
        assert_eq!(ticked(on("personal", false)), ["personal"]);
        // A draft: the default, where it will start.
        assert_eq!(ticked(None), ["work"]);
        // Removed: no other account is ticked for it.
        assert!(ticked(on("old", true)).is_empty());
    }

    #[test]
    fn a_removed_account_ticks_nothing_with_one_account_left() {
        let views = claude_accounts(&[("main", "Main", true)]);
        let mut rows = by_account(
            &[row("hal.claude:opus", "hal.claude"), row("hal.codex:gpt", "hal.codex")],
            &views,
        );
        let work = AccountRef {
            provider: "hal.claude".into(),
            id: "work".into(),
            name: "Work".into(),
            removed: true,
        };
        mark_current(&mut rows, Some("hal.claude:opus"), Some("hal.claude"), |p| {
            accounts::ticked(Some(&work), p, &views)
        });
        assert!(rows.iter().all(|m| !m.current), "Main's Opus isn't the thread's");
        // Not removed: the one row is ticked as before.
        mark_current(&mut rows, Some("hal.claude:opus"), None, |p| {
            accounts::ticked(None, p, &views)
        });
        assert!(rows[0].current);
    }

    #[test]
    fn typing_an_account_name_finds_its_rows() {
        let views = claude_accounts(&[("work", "Work", true), ("personal", "Personal", false)]);
        let rows = by_account(&[row("hal.claude:opus", "hal.claude")], &views);
        let found = matching_menu(&rows, "personal");
        assert_eq!(found.len(), 1);
        assert_eq!(rows[found[0]].account_id(), Some("personal"));
    }

    #[test]
    fn typing_finds_models_by_name_before_id() {
        let models = [
            model("claude-opus-5-5", "Opus 5.5"),
            model("claude-sonnet-5-5", "Sonnet 5.5"),
            model("claude-haiku-5-5", "Haiku 5.5"),
        ];
        assert_eq!(matching(&models, ""), [0, 1, 2]);
        assert_eq!(matching(&models, "son"), [1]);
        // Matches no name, but one id.
        assert_eq!(matching(&models, "claude-hai"), [2]);
        assert!(matching(&models, "zzz").is_empty());
    }

    #[test]
    fn the_confirm_names_the_target_providers_own_account() {
        // Two providers both have a "work", named differently; the other's
        // row comes first.
        let with = |id: &str, provider: &str, name: &str| MenuModel {
            account: Some(("work".into(), name.into())),
            ..row(id, provider)
        };
        let listed = [
            with("user.llm:big", "user.llm", "Someone else's"),
            with("hal.claude:opus", "hal.claude", "Work"),
        ];
        assert_eq!(account_name(&listed, "hal.claude:opus", "work"), "Work");
        // No exact row: its id, never another provider's name.
        assert_eq!(account_name(&listed[..1], "hal.claude:opus", "work"), "work");
        // A row claiming another provider's model id doesn't name it either.
        let forged = [with("hal.claude:opus", "user.llm", "Forged")];
        assert_eq!(account_name(&forged, "hal.claude:opus", "work"), "work");
    }
}
