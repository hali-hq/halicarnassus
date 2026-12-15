//! The model menu: which model a thread runs and at what effort. ⌥P or a
//! click on the model chip opens it with its filter focused; typing filters
//! the models, ↑/↓ and Enter pick one, ←/→ change the effort (it stays open),
//! Escape closes.
//!
//! Picking another provider's model for a thread that has started hands it
//! over to that provider (the host ends the session and sends the new one a
//! recap of the conversation), so the menu asks first: Enter hands over,
//! Escape goes back to the models.
//!
//! The models are grouped under a heading per provider and account
//! ("Claude Code · Work", "Claude Code · Personal", "Codex"), each account's
//! section with the models its own folder lists. A thread on another
//! computer lists that computer's accounts. Picking another account for a
//! thread that has started moves it there, so that asks first too. A row's
//! model and account go as one choice (`set-model-and-account`).
//!
//! A new local thread's menu ends with Environment…: variables for every
//! process the thread starts (`set-thread-env`), typed as `KEY=VALUE`
//! words in the filter field. Enter saves and closes the menu, Escape goes
//! back to the models. On Claude, it notes the variables the thread's
//! account adds at its first launch (Settings → Claude Code → Accounts).

use std::borrow::Cow;

use hal_sdk::{
    env_vars,
    ui::{self, FilterAction},
};

use super::*;
use crate::accounts::{self, Accounts};

/// The provider model `value` names for `info`'s thread: another
/// computer's by its prefix (its providers needn't be installed here).
pub(crate) fn provider_in(info: &ThreadInfo, value: &str) -> String {
    if hal_sdk::is_remote(&info.id) {
        accounts::remote_provider(value).to_owned()
    } else {
        provider_of(value)
    }
}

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

/// One row in the model menu (local or remote).
struct MenuModel {
    /// What picking it picks: the model, and the account if it names one
    /// ([`accounts::row_id`]).
    id: String,
    model: String,
    account: Option<String>,
    display_name: String,
    provider_name: String,
    /// Its provider's icon.
    icon: String,
    /// The heading it's listed under: the provider, the account if it
    /// names one, and the model's group if it has one ("Claude Code · Work",
    /// "Pi · Work · OpenRouter"), as one heading.
    section: String,
}

/// A row's heading: its provider, then its account and its group, those it has.
fn section(provider: &str, account: Option<&accounts::Account>, group: Option<&str>) -> String {
    let mut parts = vec![provider];
    parts.extend(account.map(|a| a.name.as_str()));
    parts.extend(group);
    parts.join(" · ")
}

/// Models offered in `info`'s model menu, whether local or remote, plus
/// whether a remote server's catalog is still loading. A provider with
/// several `accounts` has its models listed once per account.
fn menu_models(
    info: &ThreadInfo,
    accounts: &[Accounts],
    local_models: &[ModelInfo],
) -> (Option<String>, Vec<MenuModel>, Vec<String>, Option<String>, bool) {
    if hal_sdk::is_remote(&info.id) {
        let fetched = host::remote_models(&info.id);
        let loading = fetched.is_none();
        let choice = hal_sdk::remote::resolve_model(info, fetched.as_deref());
        let current = choice.id;
        let levels = choice.effort_levels;
        let effort = hal_sdk::remote::effort(info, &levels);
        let facts = remote_facts(&info.id);
        let rows = remote_rows(info, fetched.unwrap_or_default(), accounts, &facts);
        return (current, rows, levels, effort, loading);
    }
    let (current, _) = model_name(info, local_models);
    let levels = effort_levels(info, local_models);
    let effort = pinned_effort(info, local_models);
    let rows = listed(info, local_models)
        .into_iter()
        .flat_map(|m| {
            let id = model_id(&m);
            let provider_id = provider_of(&m.value);
            let provider_name = plugin_provider(&m.value)
                .map(|(_, name)| name)
                .unwrap_or_else(|| provider_id.clone());
            let (icon, group) = (provider_icon(&provider_id), model_group(&m.value));
            let row = |account: Option<&accounts::Account>| MenuModel {
                id: account.map_or_else(|| id.clone(), |a| accounts::row_id(&id, &a.id)),
                model: id.clone(),
                account: account.map(|a| a.id.clone()),
                display_name: m.display_name.clone(),
                provider_name: provider_name.clone(),
                icon: icon.clone(),
                section: section(&provider_name, account, group.as_deref()),
            };
            per_account(accounts, &provider_id, &m.value, row)
        })
        .collect();
    (current, rows, levels, effort, false)
}

/// Model `value`'s rows (`row` makes one): once per account of its
/// provider that offers it, when that provider has several; else one.
fn per_account(
    accounts: &[Accounts],
    provider: &str,
    value: &str,
    row: impl Fn(Option<&accounts::Account>) -> MenuModel,
) -> Vec<MenuModel> {
    match accounts::of(accounts, provider).filter(|a| a.several()) {
        Some(a) => {
            a.list.iter().filter(|acc| a.offers(acc, value)).map(|acc| row(Some(acc))).collect()
        }
        None => vec![row(None)],
    }
}

/// A remote thread's menu rows from its computer's models: a provider's
/// once per account (each with the models it offers), when it has several.
fn remote_rows(
    info: &ThreadInfo,
    models: Vec<host::RemoteModel>,
    accounts: &[Accounts],
    facts: &models::Facts,
) -> Vec<MenuModel> {
    models
        .into_iter()
        .flat_map(|m| {
            let provider_id = provider_in(info, &m.value);
            let provider_name =
                if m.provider.is_empty() { provider_id.clone() } else { m.provider.clone() };
            let (icon, group) = (facts.model_icon(&m.value), facts.group(&m.value));
            let row = |account: Option<&accounts::Account>| MenuModel {
                id: account.map_or_else(|| m.value.clone(), |a| accounts::row_id(&m.value, &a.id)),
                model: m.value.clone(),
                account: account.map(|a| a.id.clone()),
                display_name: m.display_name.clone(),
                provider_name: provider_name.clone(),
                icon: icon.to_owned(),
                section: section(&provider_name, account, group),
            };
            per_account(accounts, &provider_id, &m.value, row)
        })
        .collect()
}

/// The accounts of the provider `model` (`info`'s thread's) runs on, if
/// it lists any.
pub(crate) fn accounts_for<'a>(
    info: &ThreadInfo,
    accounts: &'a [Accounts],
    model: Option<&str>,
) -> Option<&'a Accounts> {
    accounts::of(accounts, &provider_in(info, model?))
}

/// The account `info`'s thread, on `model`, runs on, if its provider has
/// accounts. Another computer's started thread: what its list says, never
/// a guessed default (none until it says).
pub(crate) fn current_account(
    info: &ThreadInfo,
    accounts: &[Accounts],
    model: Option<&str>,
) -> Option<String> {
    let accounts = accounts_for(info, accounts, model)?;
    let named = host::thread_account(&info.id);
    if hal_sdk::is_remote(&info.id) && !hal_sdk::remote::is_draft(&info.id) {
        return named.filter(|_| accounts.several());
    }
    accounts.resolve(named.as_deref()).map(|a| a.id.clone())
}

/// Whether remote draft `thread`'s first message is on its way: what it
/// starts with can't change any more.
pub(crate) fn draft_locked(thread: &str) -> bool {
    hal_sdk::remote::is_draft(thread)
        && host::remote_sends(thread).iter().any(|s| s.new_thread && starting(s))
}

/// Whether row `m` is what the thread runs now.
fn is_current(m: &MenuModel, current: Option<&str>, account: Option<&str>) -> bool {
    current == Some(m.model.as_str()) && (m.account.is_none() || m.account.as_deref() == account)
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
                .or_else(|| util::fuzzy_score(query, &m.model))?;
            Some((score, i))
        })
        .collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, i)| i).collect()
}

/// A heading in the menu and the rows under it (indices into its models).
#[derive(Debug, PartialEq)]
struct Section<'a> {
    heading: &'a str,
    rows: Vec<usize>,
}

/// The models matching `query`, under their headings: each section where
/// its best match ranks, so Enter after typing takes the best match overall
/// (with nothing typed, the order they come in `models`), and its rows in
/// match order. Sections with no match aren't there.
fn sections<'a>(models: &'a [MenuModel], query: &str) -> Vec<Section<'a>> {
    let mut out: Vec<Section<'a>> = Vec::new();
    for i in matching_menu(models, query) {
        let heading = models[i].section.as_str();
        match out.iter_mut().find(|s| s.heading == heading) {
            Some(s) => s.rows.push(i),
            None => out.push(Section { heading, rows: vec![i] }),
        }
    }
    out
}

/// The rows in the order they're drawn: the arrow keys move through these,
/// so they never land on a heading.
fn flat(sections: &[Section]) -> Vec<usize> {
    sections.iter().flat_map(|s| s.rows.iter().copied()).collect()
}

/// The list's child that shows drawn row `row`, counting the headings
/// before it. With `heading`, a section's first row gives its heading, so
/// moving up shows the heading too.
fn child_of(sections: &[Section], row: usize, heading: bool) -> u32 {
    let mut child = 0;
    let mut left = row;
    for s in sections {
        if left < s.rows.len() {
            let at = if heading && left == 0 { child } else { child + 1 + left };
            return u32::try_from(at).unwrap_or(0);
        }
        left -= s.rows.len();
        child += 1 + s.rows.len();
    }
    0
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
    /// The accounts `thread` can run on, by provider: this Mac's, or for
    /// a thread on another computer, that computer's.
    pub(crate) fn accounts_of(&self, thread: &str) -> Cow<'_, [Accounts]> {
        if hal_sdk::is_remote(thread) {
            Cow::Owned(accounts::remote(thread))
        } else {
            Cow::Borrowed(&self.accounts)
        }
    }

    /// Open (or, if it's open, close) `thread`'s model menu, its model
    /// highlighted and the filter focused once it's drawn.
    pub(crate) fn toggle_model_menu(&mut self, thread: &str) {
        if self.menu.as_ref().is_some_and(|(t, m)| t == thread && *m == Menu::Model) {
            self.close_model_menu(thread);
            return;
        }
        if !hal_sdk::remote::supports(thread, "settings") || draft_locked(thread) {
            return;
        }
        let Some(info) = host::thread(thread) else { return };
        if !hal_sdk::is_remote(thread) {
            self.ensure_models();
        }
        let accounts = self.accounts_of(thread);
        let (current, listed, _, _, _) = menu_models(&info, &accounts, self.models.get());
        let account = current_account(&info, &accounts, current.as_deref());
        drop(accounts);
        let sections = sections(&listed, "");
        let initial = flat(&sections)
            .iter()
            .position(|&i| is_current(&listed[i], current.as_deref(), account.as_deref()))
            .unwrap_or(0);
        self.close_menus();
        self.model_menu.open(filter_id(thread), initial);
        // `open` counts rows only; the headings are children too. `true`:
        // show the row's heading too if it's first in its section.
        host::scroll_to_child(&self.model_menu.list_id(), child_of(&sections, initial, true));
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
        if self.env_edit.as_deref() == Some(thread) {
            // Two rows: save, cancel.
            match self.model_menu.on_key(state, key, 2) {
                FilterAction::Submit(0) => self.save_env(thread),
                FilterAction::Submit(_) | FilterAction::SubmitEmpty | FilterAction::Close => {
                    self.back_to_models(thread);
                }
                FilterAction::Moved(_) | FilterAction::Extra | FilterAction::Ignored => {}
            }
            return;
        }
        if let Some(row) = self.handover_for(thread).map(str::to_owned) {
            // Two rows: hand over (or move), cancel. The row keeps its
            // account.
            match self.model_menu.on_key(state, key, 2) {
                FilterAction::Submit(0) => self.pick_model(thread, &info, &row),
                FilterAction::Submit(_) | FilterAction::SubmitEmpty | FilterAction::Close => {
                    self.back_to_models(thread);
                }
                FilterAction::Moved(_) | FilterAction::Extra | FilterAction::Ignored => {}
            }
            return;
        }
        if !hal_sdk::is_remote(thread) {
            self.ensure_models();
        }
        let (_, listed, levels, current_effort, _) =
            menu_models(&info, &self.accounts_of(thread), self.models.get());
        let sections = sections(&listed, self.model_menu.query());
        let rows = flat(&sections);
        // Environment… is a row after the models.
        let env_row = offers_env(&info) && env_vars::editable(&host::thread_env(thread));
        let count = rows.len() + usize::from(env_row);
        match self.model_menu.on_key(state, key, count) {
            FilterAction::Submit(ix) => {
                if let Some(m) = rows.get(ix).and_then(|&i| listed.get(i)) {
                    self.pick_model(thread, &info, &m.id);
                } else if ix == rows.len() && env_row {
                    self.edit_env(thread);
                } else {
                    self.close_model_menu(thread);
                }
            }
            // The Environment… row is below the list, always in view.
            FilterAction::Moved(ix) if ix >= rows.len() => {}
            FilterAction::Moved(ix) => {
                // `on_key` counts rows only; the headings are children too.
                let child = child_of(&sections, ix, key == "up");
                host::scroll_to_child(&self.model_menu.list_id(), child);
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
            FilterAction::Extra | FilterAction::Ignored => {}
        }
    }

    /// Back from the handover question (or the environment) to the models.
    pub(crate) fn back_to_models(&mut self, thread: &str) {
        self.handover = None;
        self.env_edit = None;
        self.model_menu.open(filter_id(thread), 0);
    }

    /// Edit `thread`'s environment in the menu, its variables in the field.
    pub(crate) fn edit_env(&mut self, thread: &str) {
        self.handover = None;
        self.env_edit = Some(thread.to_owned());
        self.model_menu.open(filter_id(thread), 0);
        host::set_input_text(&filter_id(thread), &env_vars::text(&host::thread_env(thread)));
    }

    /// Give `thread` the environment typed in the menu and close it; with a
    /// word that isn't `KEY=VALUE`, stay open (the menu says why).
    pub(crate) fn save_env(&mut self, thread: &str) {
        let Ok(env) = env_vars::parse(self.model_menu.query()) else { return };
        host::set_thread_env(thread, &env);
        self.close_model_menu(thread);
    }

    /// The row (model and account) the menu is asking to hand `thread`
    /// over or move it to, if it is.
    fn handover_for(&self, thread: &str) -> Option<&str> {
        self.handover.as_ref().filter(|(t, _)| t == thread).map(|(_, m)| m.as_str())
    }

    /// Switch `thread` to row `id`'s model and account (if it isn't on
    /// them) and close the menu. Another provider's model, or another
    /// account, for a thread that has started asks first (see
    /// [`crosses_providers`], [`moves_account`]); picking it again, or Enter,
    /// goes ahead.
    pub(crate) fn pick_model(&mut self, thread: &str, info: &ThreadInfo, id: &str) {
        let row = id;
        let (id, account) = accounts::split(row);
        let current = if hal_sdk::is_remote(thread) {
            hal_sdk::remote::resolve_model(info, host::remote_models(thread).as_deref()).id
        } else {
            let models = self.ensure_models();
            model_name(info, models).0
        };
        let now = current_account(info, &self.accounts_of(thread), current.as_deref());
        let asked = self.handover_for(thread) == Some(row);
        match pick_plan(info, row, current.as_deref(), now.as_deref(), asked) {
            Pick::Ask => {
                self.handover = Some((thread.to_owned(), row.to_owned()));
                // The question's rows, Hand over first, and nothing typed.
                self.model_menu.open(filter_id(thread), 0);
                return;
            }
            Pick::Set => host::set_model_and_account(thread, id, account),
            Pick::Nothing => {}
        }
        self.handover = None;
        let model_changes = current.as_deref() != Some(id);
        // A provider that runs only some modes (Pi: Full access): the host
        // switched to its first; say so.
        let allowed = crate::modes_for(thread, id);
        if !allowed.contains(&info.mode)
            && let Some(mode) = allowed.first()
        {
            crate::notify_mode(info, *mode);
        }
        if model_changes {
            if !hal_sdk::is_remote(thread) {
                self.pin_effort(thread);
            }
            if let Some(info) = host::thread(thread) {
                let models = if hal_sdk::is_remote(thread) { &[] } else { self.ensure_models() };
                notify_model(&info, Some(id), models);
            }
        }
        self.close_model_menu(thread);
    }

    /// The menu, drawn above the model chip: the filter, the effort levels
    /// (always in view), then the matching models, one compact line each.
    pub(crate) fn model_menu(&self, info: &ThreadInfo) -> El {
        if self.env_edit.as_deref() == Some(info.id.as_str()) {
            return self.env_menu(info);
        }
        let accounts = self.accounts_of(&info.id);
        let (current, listed, levels, effort, loading) =
            menu_models(info, &accounts, self.models.get());
        if let Some(row) = self.handover_for(&info.id) {
            return self.handover_question(info, &listed, row, current.as_deref());
        }
        let sections = sections(&listed, self.model_menu.query());
        let picked = self.model_menu.picked();

        let empty = if loading {
            format!("Loading models from {}…", remote::server_name(&info.id))
        } else if listed.is_empty() {
            "No models are available for this thread".to_owned()
        } else {
            "No model matches".to_owned()
        };

        let account = current_account(info, &accounts, current.as_deref());
        let mut items = Vec::new();
        let mut ix = 0;
        for section in &sections {
            items.push(ui::menu_heading(section.heading));
            for &i in &section.rows {
                let m = &listed[i];
                let selected = is_current(m, current.as_deref(), account.as_deref());
                items.push(
                    ui::menu_item(m.display_name.clone())
                        .icon(m.icon.clone())
                        .selected(selected)
                        .highlighted(ix == picked)
                        .on_click(action("model", &m.id))
                        .into_el(),
                );
                ix += 1;
            }
        }

        let mut view = self
            .model_menu
            .view_ref(OverlayAnchor::AboveLeft, "close-menu", "Find a model · ←→ effort")
            .width(320.)
            .max_height(280.)
            .extra_keys(&["left", "right"])
            .header(effort_row(&levels, effort.as_deref()))
            .header(ui::menu_separator())
            .empty(empty)
            .rows(items);
        let env = if offers_env(info) { host::thread_env(&info.id) } else { Vec::new() };
        if offers_env(info) && env_vars::editable(&env) {
            let mut row = ui::menu_item("Environment…")
                .icon("terminal")
                .highlighted(picked == ix)
                .on_click(action("env-edit", ""));
            if !env.is_empty() {
                row = row.detail(env_vars::summary(&env)).tooltip(env_vars::text(&env));
            }
            view = view.footer(ui::menu_separator()).footer(row);
        }
        view.into_el()
    }

    /// The menu editing a new thread's environment: what the field holds
    /// (or why it can't be saved) and what its account adds, then Save
    /// (Enter) and Cancel.
    fn env_menu(&self, info: &ThreadInfo) -> El {
        let picked = self.model_menu.picked();
        let defaults = self.account_env(info).map(|(name, env)| {
            let note = format!("Also gets {name}'s defaults: {}. Yours win.", env_vars::text(&env));
            div().px(6.).pb(4.).text_xs().text_color("text-muted").child(note)
        });
        let (note, color) = match env_vars::parse(self.model_menu.query()) {
            Ok(env) if env.is_empty() => ("No extra variables".to_owned(), "text-muted"),
            Ok(_) => ("Set for every process this thread starts".to_owned(), "text-muted"),
            Err(word) => (format!("\"{word}\" isn't KEY=VALUE"), "danger"),
        };
        let mut view = self
            .model_menu
            .view_ref(OverlayAnchor::AboveLeft, "close-menu", "KEY=VALUE KEY2=VALUE2")
            .width(320.)
            .max_height(280.)
            .header(div().px(6.).pb(4.).text_xs().text_color(color).child(note));
        if let Some(defaults) = defaults {
            view = view.header(defaults);
        }
        view.header(ui::menu_separator())
            .row(
                ui::menu_item("Save")
                    .hint("↵")
                    .highlighted(picked == 0)
                    .on_click(action("env-save", "")),
            )
            .row(
                ui::menu_item("Cancel")
                    .hint("esc")
                    .highlighted(picked == 1)
                    .on_click(action("handover-cancel", "")),
            )
            .into_el()
    }

    /// The name and variables of the account `info`'s thread starts on, if
    /// its provider has accounts and that one has any.
    fn account_env(&self, info: &ThreadInfo) -> Option<(String, Vec<(String, String)>)> {
        let (current, _) = model_name(info, self.models.get());
        let all = self.accounts_of(&info.id);
        let accounts = accounts_for(info, &all, current.as_deref())?;
        let account =
            accounts.resolve(current_account(info, &all, current.as_deref()).as_deref())?;
        (!account.env.is_empty()).then(|| (account.name.clone(), account.env.clone()))
    }
}

/// Whether `info`'s menu offers Environment…: a local thread that hasn't
/// started (after that, `hal thread env` changes it).
fn offers_env(info: &ThreadInfo) -> bool {
    !hal_sdk::is_remote(&info.id) && info.session_id.is_none()
}

impl Composer {
    /// The menu asking whether to hand the thread over to row `row`'s
    /// model, another provider's (or move it to the row's account): Hand
    /// over (Enter) and Cancel. Both keep the whole row, its account too.
    fn handover_question(
        &self,
        info: &ThreadInfo,
        listed: &[MenuModel],
        row: &str,
        current: Option<&str>,
    ) -> El {
        let (bare, account) = accounts::split(row);
        let all = self.accounts_of(&info.id);
        if moves_account(info, current_account(info, &all, current).as_deref(), account)
            && !crosses_providers(info, current, bare)
            && let Some(to) = accounts_for(info, &all, Some(bare)).and_then(|a| a.resolve(account))
        {
            return self.move_question(info, row, &to.name);
        }
        let to = listed.iter().find(|m| m.id == row);
        let to_provider = to.map_or_else(|| provider_in(info, bare), |m| m.provider_name.clone());
        let to_model = to.map_or_else(|| bare.to_owned(), |m| m.display_name.clone());
        let picked = self.model_menu.picked();
        let glyph = to.map_or_else(|| provider_icon(&provider_in(info, bare)), |m| m.icon.clone());
        self.model_menu
            .view_ref(OverlayAnchor::AboveLeft, "close-menu", "Hand over?")
            .width(320.)
            .max_height(280.)
            .header(
                div()
                    .px(6.)
                    .pb(4.)
                    .text_sm()
                    .text_color("text")
                    .child(format!("Hand over to {to_provider}?")),
            )
            .header(ui::menu_separator())
            .row(
                ui::menu_item(format!("Hand over to {to_model}"))
                    .icon(glyph)
                    .hint("↵")
                    .highlighted(picked == 0)
                    .on_click(action("model", row)),
            )
            .row(
                ui::menu_item("Cancel")
                    .hint("esc")
                    .highlighted(picked == 1)
                    .on_click(action("handover-cancel", "")),
            )
            .into_el()
    }

    /// The menu asking whether to move the thread to account `name` (row
    /// `row`): Move (Enter) and Cancel. A running reply stops.
    fn move_question(&self, info: &ThreadInfo, row: &str, name: &str) -> El {
        let picked = self.model_menu.picked();
        let question = if info.status == ThreadStatus::Running {
            format!("Move to {name}? This stops the reply that's running.")
        } else {
            format!("Move to {name}?")
        };
        self.model_menu
            .view_ref(OverlayAnchor::AboveLeft, "close-menu", "Move?")
            .width(320.)
            .max_height(280.)
            .header(div().px(6.).pb(4.).text_sm().text_color("text").child(question))
            .header(ui::menu_separator())
            .row(
                ui::menu_item(format!("Move to {name}"))
                    .hint("↵")
                    .highlighted(picked == 0)
                    .on_click(action("model", row)),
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

/// What picking a row does ([`pick_plan`]).
#[derive(Debug, PartialEq)]
enum Pick {
    /// Ask first: it hands the thread over or moves its account.
    Ask,
    /// Send the row's model and account as one choice
    /// (`set-model-and-account`; a draft keeps the pair, so a row without
    /// an account clears it).
    Set,
    /// It's what the thread runs already.
    Nothing,
}

/// What picking row `row` does for `info`'s thread, on model `current` and
/// account `now` ([`current_account`]); `asked`: the user said yes to the
/// question about this very row.
fn pick_plan(
    info: &ThreadInfo,
    row: &str,
    current: Option<&str>,
    now: Option<&str>,
    asked: bool,
) -> Pick {
    let (model, account) = accounts::split(row);
    if (crosses_providers(info, current, model) || moves_account(info, now, account)) && !asked {
        return Pick::Ask;
    }
    if current != Some(model) || account.is_some_and(|a| now != Some(a)) {
        Pick::Set
    } else {
        Pick::Nothing
    }
}

/// Whether picking `account` moves `info`'s started thread, on account
/// `now`, to another account.
fn moves_account(info: &ThreadInfo, now: Option<&str>, account: Option<&str>) -> bool {
    account.is_some_and(|account| info.session_id.is_some() && now != Some(account))
}

/// Whether picking `id` for `info`'s thread, now on `current`, moves a
/// thread that has started to another provider (a handover).
fn crosses_providers(info: &ThreadInfo, current: Option<&str>, id: &str) -> bool {
    let Some(current) = current else { return false };
    info.session_id.is_some() && provider_in(info, current) != provider_in(info, id)
}

/// The effort levels the thread's model takes, as a row of small chips,
/// the current one lit (or a note when it takes none).
fn effort_row(levels: &[String], effort: Option<&str>) -> El {
    let row = div().flex_row().items_start().gap(4.).px(6.).pb(2.).text_xs();
    if levels.is_empty() {
        return row.text_color("text-muted").child("No effort levels for this model");
    }
    // The chips wrap as a block of their own (at narrow widths and the
    // largest text sizes), so a second line starts under the first chip.
    let chips = div().flex_row().flex_wrap().items_center().gap(4.).flex_1().min_w_0().children(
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
    );
    // Padded as a chip is, so the label sits on the first line's text.
    row.child(text("Effort").text_color("text-faint").flex_none().py(2.).mr(2.)).child(chips)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Many effort levels wrap as a block of their own beside the label, so
    /// a second line starts under the first chip, not under "Effort".
    #[test]
    fn effort_chips_wrap_beside_the_label() {
        let levels: Vec<String> =
            ["off", "minimal", "low", "medium", "high", "xhigh"].map(String::from).into();
        let nodes = effort_row(&levels, Some("high")).into_nodes();
        let wrapping: Vec<_> =
            nodes.iter().filter(|n| n.style.iter().any(|s| matches!(s, Style::FlexWrap))).collect();
        assert_eq!(wrapping.len(), 1);
        let chips = &wrapping[0].children;
        assert_eq!(chips.len(), levels.len());
        for &ix in chips {
            let chip = &nodes[ix as usize];
            assert!(
                chip.on.iter().any(|h| h.action.starts_with("effort:")),
                "not a chip: {chip:?}"
            );
        }
    }

    fn model(value: &str, name: &str) -> ModelInfo {
        ModelInfo {
            value: value.into(),
            display_name: name.into(),
            description: String::new(),
            effort_levels: Vec::new(),
        }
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

    fn row(model: &str, name: &str, section: &str) -> MenuModel {
        MenuModel {
            id: model.into(),
            model: model.into(),
            account: None,
            display_name: name.into(),
            provider_name: String::new(),
            icon: String::new(),
            section: section.into(),
        }
    }

    /// Two Claude accounts and Codex, as `menu_models` lists them: Claude's
    /// models once per account, interleaved.
    fn menu() -> Vec<MenuModel> {
        vec![
            row("claude-opus-5-5", "Opus 5.5", "Claude Code · Work"),
            row("claude-opus-5-5", "Opus 5.5", "Claude Code · Personal"),
            row("claude-sonnet-5-5", "Sonnet 5.5", "Claude Code · Work"),
            row("claude-sonnet-5-5", "Sonnet 5.5", "Claude Code · Personal"),
            row("gpt-6", "GPT-6", "Codex"),
        ]
    }

    #[test]
    fn models_are_grouped_under_their_heading() {
        let models = menu();
        let got = sections(&models, "");
        let want = [
            Section { heading: "Claude Code · Work", rows: vec![0, 2] },
            Section { heading: "Claude Code · Personal", rows: vec![1, 3] },
            Section { heading: "Codex", rows: vec![4] },
        ];
        assert_eq!(got, want);
        assert_eq!(flat(&got), [0, 2, 1, 3, 4]);
    }

    #[test]
    fn filtering_hides_empty_sections() {
        let models = menu();
        let got = sections(&models, "son");
        assert_eq!(
            got,
            [
                Section { heading: "Claude Code · Work", rows: vec![2] },
                Section { heading: "Claude Code · Personal", rows: vec![3] },
            ]
        );
        assert_eq!(sections(&models, "gpt"), [Section { heading: "Codex", rows: vec![4] }]);
        assert!(sections(&models, "zzz").is_empty());
    }

    #[test]
    fn rows_map_to_children_past_the_headings() {
        let models = menu();
        let got = sections(&models, "");
        // Children: 0 Work, 1 Opus, 2 Sonnet, 3 Personal, 4 Opus, 5 Sonnet,
        // 6 Codex, 7 GPT-6.
        let children: Vec<u32> = (0..5).map(|row| child_of(&got, row, false)).collect();
        assert_eq!(children, [1, 2, 4, 5, 7]);
        // Moving up onto a section's first row shows its heading.
        assert_eq!(child_of(&got, 2, true), 3);
        assert_eq!(child_of(&got, 3, true), 5);
    }

    fn remote_info(model: &str, started: bool) -> ThreadInfo {
        let mut info = crate::remote::tests::info(Some(model), None, &[]);
        info.id = "remote:0123456789abcdef:t1".into();
        info.session_id = started.then(String::new);
        info
    }

    fn two_accounts() -> Vec<Accounts> {
        let account = |id: &str, name: &str, models: &[&str]| {
            let mut a = accounts::Account::new(id, name);
            a.initials = name.chars().take(1).collect();
            a.models = models.iter().map(|m| (*m).to_owned()).collect();
            a
        };
        vec![Accounts::new(
            CLAUDE,
            "work",
            vec![
                account("work", "Work", &[]),
                account("home", "Home", &["hal.claude:claude-sonnet-5-5"]),
            ],
        )]
    }

    fn remote_model(value: &str, name: &str, provider: &str) -> host::RemoteModel {
        host::RemoteModel {
            value: value.into(),
            display_name: name.into(),
            description: String::new(),
            provider: provider.into(),
            effort_levels: Vec::new(),
            default: false,
        }
    }

    #[test]
    fn a_remote_threads_claude_rows_are_grouped_by_its_computers_accounts() {
        let info = remote_info("hal.claude:claude-opus-5-5", false);
        let models = vec![
            remote_model("hal.claude:claude-opus-5-5", "Opus 5.5", "Claude Code"),
            remote_model("hal.claude:claude-sonnet-5-5", "Sonnet 5.5", "Claude Code"),
            remote_model("hal.codex:gpt-6", "GPT-6", "Codex"),
        ];
        let none = models::Facts::default();
        let rows = remote_rows(&info, models.clone(), &two_accounts(), &none);
        let got: Vec<(&str, &str)> =
            rows.iter().map(|m| (m.id.as_str(), m.section.as_str())).collect();
        assert_eq!(
            got,
            [
                ("hal.claude:claude-opus-5-5\twork", "Claude Code · Work"),
                ("hal.claude:claude-sonnet-5-5\twork", "Claude Code · Work"),
                // Home offers only what it lists, by full value.
                ("hal.claude:claude-sonnet-5-5\thome", "Claude Code · Home"),
                ("hal.codex:gpt-6", "Codex"),
            ]
        );
        // One account (or an older computer): no accounts on the rows.
        let rows = remote_rows(&info, models, &[], &none);
        assert!(rows.iter().all(|m| m.account.is_none() && !m.id.contains('\t')));
        // Codex is Codex there, whatever is installed here.
        assert_eq!(rows[2].provider_name, "Codex");
        // An older computer sends no icons.
        assert!(rows.iter().all(|m| m.icon == "bot"));
    }

    /// A computer that announces icons and groups: each row has its
    /// provider's icon, and a model's group joins its heading, after the
    /// account, as one heading.
    #[test]
    fn a_models_group_joins_its_heading() {
        let info = remote_info("hal.claude:claude-opus-5-5", false);
        let models = vec![
            remote_model("hal.claude:claude-opus-5-5", "Opus 5.5", "Claude Code"),
            remote_model("hal.pi:openrouter/m", "M", "Pi"),
            remote_model("hal.pi:local/m", "M", "Pi"),
        ];
        let facts = models::Facts::parse(
            r#"{"providers": {}, "models": {
                "hal.claude:claude-opus-5-5": {"icon": "claude"},
                "hal.pi:openrouter/m": {"icon": "bot", "group": "OpenRouter"},
                "hal.pi:local/m": {"group": "Local"}
            }}"#,
        );
        let rows = remote_rows(&info, models, &two_accounts(), &facts);
        let got: Vec<(&str, &str)> =
            rows.iter().map(|m| (m.section.as_str(), m.icon.as_str())).collect();
        assert_eq!(
            got,
            [("Claude Code · Work", "claude"), ("Pi · OpenRouter", "bot"), ("Pi · Local", "bot"),]
        );
        let work = accounts::Account::new("work", "Work");
        assert_eq!(section("Pi", Some(&work), Some("OpenRouter")), "Pi · Work · OpenRouter");
        assert_eq!(section("Codex", None, None), "Codex");
    }

    /// Each provider's models are listed once per account of its own, and
    /// an id both use names each provider's own account.
    #[test]
    fn each_provider_lists_its_models_per_account_of_its_own() {
        let mut all = two_accounts();
        all.push(Accounts::new(
            "hal.codex",
            "work",
            ["work", "lab"].map(|id| accounts::Account::new(id, format!("Codex {id}"))).into(),
        ));
        let row =
            |a: Option<&accounts::Account>| row("m", a.map_or("none", |a| a.name.as_str()), "");
        let names = |provider: &str, value: &str| -> Vec<String> {
            per_account(&all, provider, value, row).into_iter().map(|r| r.display_name).collect()
        };
        assert_eq!(names("hal.codex", "hal.codex:gpt-6"), ["Codex work", "Codex lab"]);
        assert_eq!(names(CLAUDE, "hal.claude:claude-opus-5-5"), ["Work"], "Home doesn't offer it");
        assert_eq!(names(CLAUDE, "hal.claude:claude-sonnet-5-5"), ["Work", "Home"]);
        assert_eq!(names("hal.antigravity", "hal.antigravity:g"), ["none"], "lists no accounts");
        let info = remote_info("hal.codex:gpt-6", true);
        let codex = accounts_for(&info, &all, Some("hal.codex:gpt-6")).unwrap();
        assert_eq!(codex.resolve(Some("work")).unwrap().name, "Codex work");
        assert!(accounts_for(&info, &all, None).is_none());
    }

    #[test]
    fn the_question_keeps_the_rows_account() {
        // A started Codex thread picks "Claude Code · Home": it asks first
        // (a handover), and saying yes (Enter or a click, both with the
        // whole row) sends the model with Home.
        let info = remote_info("hal.codex:gpt-6", true);
        let row = "hal.claude:claude-sonnet-5-5\thome";
        let current = Some("hal.codex:gpt-6");
        assert_eq!(pick_plan(&info, row, current, None, false), Pick::Ask);
        assert_eq!(pick_plan(&info, row, current, None, true), Pick::Set);
        // A started Claude thread on Work moving to Home asks too.
        let info = remote_info("hal.claude:claude-sonnet-5-5", true);
        let current = Some("hal.claude:claude-sonnet-5-5");
        assert_eq!(pick_plan(&info, row, current, Some("work"), false), Pick::Ask);
        assert_eq!(pick_plan(&info, row, current, Some("work"), true), Pick::Set);
        // Already on it: nothing.
        assert_eq!(pick_plan(&info, row, current, Some("home"), false), Pick::Nothing);
    }

    #[test]
    fn a_non_claude_thread_picking_the_default_accounts_row_sends_it() {
        // Its list names no account (it's not on Claude): the default's row
        // is still a change, with its account.
        let info = remote_info("hal.codex:gpt-6", false);
        let row = "hal.claude:claude-opus-5-5\twork";
        assert_eq!(pick_plan(&info, row, Some("hal.codex:gpt-6"), None, false), Pick::Set);
        // A draft (not started) on the default model picking another
        // account of it: a change, no question.
        let info = remote_info("hal.claude:claude-opus-5-5", false);
        let current = Some("hal.claude:claude-opus-5-5");
        let home = "hal.claude:claude-opus-5-5\thome";
        assert_eq!(pick_plan(&info, home, current, Some("work"), false), Pick::Set);
    }

    #[test]
    fn the_best_match_comes_first_whatever_its_section() {
        // "mini" is only in the Claude row's id, but in the Codex row's name.
        let models = [
            row("claude-mini-test", "Alpha", "Claude Code · Work"),
            row("gpt-6.2-mini", "GPT-6.2 Mini", "Codex"),
        ];
        assert_eq!(
            sections(&models, "mini"),
            [
                Section { heading: "Codex", rows: vec![1] },
                Section { heading: "Claude Code · Work", rows: vec![0] },
            ]
        );
    }
}
