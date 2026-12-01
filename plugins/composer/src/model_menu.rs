//! The model menu: which model a thread runs and at what effort. ⌥P or a
//! click on the model chip opens it with its filter focused; typing filters
//! the models, ↑/↓ and Enter pick one, ←/→ change the effort (it stays open),
//! Escape closes.

use hal_sdk::ui::{self, FilterAction};

use super::*;

/// The menu's filter field for `thread`.
pub(crate) fn filter_id(thread: &str) -> String {
    format!("composer-model:{thread}")
}

/// The models the menu offers `info`'s thread: the newest of each family it
/// can switch to, less the hidden ones, plus its own (see `shown_models`).
fn listed(info: &ThreadInfo, models: &[ModelInfo]) -> Vec<ModelInfo> {
    let (current, _) = model_name(info, models);
    let offered = offered_models(info, models);
    shown_models(latest_models(&offered, current.as_deref()), current.as_deref())
        .into_iter()
        .cloned()
        .collect()
}

/// One row in the model menu (local or remote).
struct MenuModel {
    id: String,
    display_name: String,
    provider_id: String,
    provider_name: String,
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
                MenuModel { id: m.value, display_name: m.display_name, provider_id, provider_name }
            })
            .collect();
        return (current, rows, levels, effort, loading);
    }
    let models = all_models();
    let (current, _) = model_name(info, &models);
    let levels = effort_levels(info, &models);
    let effort = pinned_effort(info, &models);
    let rows = listed(info, &models)
        .into_iter()
        .map(|m| {
            let id = model_id(&m);
            let provider_id = provider_of(&m.value);
            let provider_name = plugin_provider(&m.value)
                .map(|(_, name)| name)
                .unwrap_or_else(|| provider_id.clone());
            MenuModel { id, display_name: m.display_name, provider_id, provider_name }
        })
        .collect();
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
                .or_else(|| util::fuzzy_score(query, &m.id))?;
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
        let (current, rows, _, _, _) = menu_models(&info);
        let initial = current.and_then(|id| rows.iter().position(|m| m.id == id)).unwrap_or(0);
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
        let (_, listed, levels, current_effort, _) = menu_models(&info);
        let rows = matching_menu(&listed, self.model_menu.query());
        match self.model_menu.on_key(state, key, rows.len()) {
            FilterAction::Submit(ix) => {
                if let Some(m) = rows.get(ix).and_then(|&i| listed.get(i)) {
                    self.pick_model(thread, &info, &m.id);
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

    /// Switch `thread` to model `id` (if it isn't on it) and close the menu.
    pub(crate) fn pick_model(&mut self, thread: &str, info: &ThreadInfo, id: &str) {
        let current = if hal_sdk::is_remote(thread) {
            hal_sdk::remote::resolve_model(info, host::remote_models(thread).as_deref()).id
        } else {
            model_name(info, &all_models()).0
        };
        if current.as_deref() != Some(id) {
            host::set_model(thread, Some(id));
            if !hal_sdk::is_remote(thread) {
                pin_effort(thread);
            }
            if let Some(info) = host::thread(thread) {
                notify_model(&info, Some(id));
            }
        }
        self.close_model_menu(thread);
    }

    /// The menu, drawn above the model chip: the filter, the effort levels
    /// (always in view), then the matching models, one compact line each.
    pub(crate) fn model_menu(&self, info: &ThreadInfo) -> El {
        let (current, listed, levels, effort, loading) = menu_models(info);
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

        let items =
            rows.iter().enumerate().filter_map(|(ix, &i)| listed.get(i).map(|m| (ix, m))).map(
                |(ix, m)| {
                    let selected = current.as_deref() == Some(m.id.as_str());
                    let whose = if mixed { m.provider_name.clone() } else { String::new() };
                    let glyph = models::provider_icon(&m.provider_id);
                    ui::menu_item(m.display_name.clone())
                        .icon(glyph)
                        .hint(whose)
                        .selected(selected)
                        .highlighted(ix == picked)
                        .on_click(action("model", &m.id))
                },
            );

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
}
