//! The model menu: which model a thread runs and at what effort. ⌥P or a
//! click on the model chip opens it with its filter focused; typing filters
//! the models, ↑/↓ and Enter pick one, ←/→ change the effort (it stays open),
//! Escape closes.

use super::*;

/// The menu's filter field for `thread`.
pub(crate) fn filter_id(thread: &str) -> String {
    format!("composer-model:{thread}")
}

/// The scrolling box holding the model rows (for `scroll_to_child`).
const LIST_ID: &str = "model-menu-list";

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

/// Indices into `models` of those matching `query`, best first (all of them,
/// in order, when nothing's typed). The name counts for more than the id.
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
        let Some(info) = host::thread(thread) else { return };
        let models = all_models();
        let (current, _) = model_name(&info, &models);
        self.model_query.clear();
        self.model_picked = current
            .and_then(|id| listed(&info, &models).iter().position(|m| model_id(m) == id))
            .unwrap_or(0);
        self.menu = Some((thread.to_owned(), Menu::Model));
        // The field outlives the menu: clear what was typed last time.
        host::set_input_text(&filter_id(thread), "");
        host::scroll_to_child(LIST_ID, u32::try_from(self.model_picked).unwrap_or(0));
        host::set_timer(50, &format!("model-focus:{thread}"));
    }

    /// Close the menu; the keyboard goes back to the message.
    pub(crate) fn close_model_menu(&mut self, thread: &str) {
        self.menu = None;
        self.model_query.clear();
        host::focus_input(&input_id(thread));
    }

    /// A key in the menu's filter: ↑/↓ move, Enter picks, ←/→ change the
    /// effort, Escape closes.
    pub(crate) fn model_key(&mut self, thread: &str, key: &str) {
        let Some(info) = host::thread(thread) else { return };
        let models = all_models();
        let listed = listed(&info, &models);
        let rows = matching(&listed, &self.model_query);
        match key {
            "up" => self.model_picked = self.model_picked.saturating_sub(1),
            "down" => self.model_picked = (self.model_picked + 1).min(rows.len().saturating_sub(1)),
            "enter" => {
                if let Some(m) = rows.get(self.model_picked).and_then(|&i| listed.get(i)) {
                    self.pick_model(thread, &info, &model_id(m));
                } else {
                    self.close_model_menu(thread);
                }
            }
            "left" | "right" => {
                let levels = effort_levels(&info, &models);
                if levels.is_empty() {
                    return;
                }
                let current = pinned_effort(&info, &models);
                let at = levels.iter().position(|l| current.as_deref() == Some(l.as_str()));
                let next = match (at, key) {
                    (None, _) => 0,
                    (Some(i), "left") => i.saturating_sub(1),
                    (Some(i), _) => (i + 1).min(levels.len() - 1),
                };
                host::set_effort(thread, Some(&levels[next]));
            }
            "escape" => self.close_model_menu(thread),
            _ => {}
        }
        if matches!(key, "up" | "down") {
            host::scroll_to_child(LIST_ID, u32::try_from(self.model_picked).unwrap_or(0));
        }
    }

    /// The filter's text changed: the best match is highlighted.
    pub(crate) fn model_filter(&mut self, text: String) {
        if text != self.model_query {
            self.model_query = text;
            self.model_picked = 0;
            host::scroll_to_child(LIST_ID, 0);
        }
    }

    /// Switch `thread` to model `id` (if it isn't on it) and close the menu.
    pub(crate) fn pick_model(&mut self, thread: &str, info: &ThreadInfo, id: &str) {
        let (current, _) = model_name(info, &all_models());
        if current.as_deref() != Some(id) {
            host::set_model(thread, Some(id));
            pin_effort(thread);
            if let Some(info) = host::thread(thread) {
                notify_model(&info, Some(id));
            }
        }
        self.close_model_menu(thread);
    }

    /// The menu, drawn above the model chip: the filter, the effort levels
    /// (always in view), then the matching models, one compact line each.
    pub(crate) fn model_menu(&self, thread: &str, info: &ThreadInfo) -> El {
        let models = all_models();
        let (current, _) = model_name(info, &models);
        let listed = listed(info, &models);
        let rows = matching(&listed, &self.model_query);
        // With more than one provider, each model says whose it is.
        let provider = |m: &ModelInfo| plugin_provider(&m.value).map(|(_, name)| name);
        let mixed = listed.iter().any(|m| provider(m) != listed.first().and_then(&provider));

        let list = div().id(LIST_ID).flex_col().max_h(280.).scroll_y().children(
            rows.iter().enumerate().filter_map(|(ix, &i)| listed.get(i).map(|m| (ix, m))).map(
                |(ix, m)| {
                    let id = model_id(m);
                    let selected = current.as_deref() == Some(id.as_str());
                    let whose = if mixed {
                        provider(m).unwrap_or_else(|| provider_of(&m.value))
                    } else {
                        String::new()
                    };
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .px(6.)
                        .py(4.)
                        .rounded(6.)
                        .when(ix == self.model_picked, |d| d.bg("surface-hover"))
                        .hover(|s| s.bg("surface-hover"))
                        .on_click(action("model", &id))
                        .child(div().w(14.).flex_none().when(selected, |d| {
                            d.child(icon("check").size(12.).text_color("accent"))
                        }))
                        .child(
                            text(m.display_name.clone())
                                .text_sm()
                                .text_color("text")
                                .nowrap()
                                .truncate()
                                .min_w_0()
                                .flex_1(),
                        )
                        .when(!whose.is_empty(), |d| {
                            d.child(text(whose).text_xs().text_color("text-faint").flex_none())
                        })
                },
            ),
        );
        let empty = if listed.is_empty() {
            Some("No models are available for this thread")
        } else if rows.is_empty() {
            Some("No model matches")
        } else {
            None
        };

        menu_frame("model-menu")
            .w(320.)
            .gap(4.)
            .child(
                div().px(6.).py(4.).text_sm().child(
                    text_input(filter_id(thread), "Find a model · ←→ effort")
                        .max_lines(1)
                        .intercept(&["up", "down", "left", "right", "enter", "escape"]),
                ),
            )
            .child(effort_row(info, &models))
            .child(div().h(1.).bg("border"))
            .when_some(empty, |d, msg| {
                d.child(div().px(6.).py(4.).text_xs().text_color("text-muted").child(msg))
            })
            .child(list)
    }
}

/// The effort levels the thread's model takes, as a row of small chips,
/// the current one lit (or a note when it takes none).
fn effort_row(info: &ThreadInfo, models: &[ModelInfo]) -> El {
    let levels = effort_levels(info, models);
    let effort = pinned_effort(info, models);
    let row = div().flex_row().items_center().gap(4.).px(6.).pb(2.).text_xs();
    if levels.is_empty() {
        return row.text_color("text-muted").child("No effort levels for this model");
    }
    row.child(text("Effort").text_color("text-faint").flex_none().mr(2.)).children(
        levels.iter().map(|level| {
            let selected = effort.as_deref() == Some(level.as_str());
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
