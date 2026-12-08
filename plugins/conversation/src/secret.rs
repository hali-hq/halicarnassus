//! A secret an agent asked the user for (`hal secret ask`): a card above
//! the composer with its name and reason. Its button opens the host's
//! password box (`secret:<id>`), which takes the value: it never passes
//! through this plugin.

use hal_sdk::{json::Value, *};

/// Where the host publishes open requests: `{"thread", "name", "why"}` by
/// request id.
pub const CHANNEL: &str = "hal.secrets/v1";

/// The cards for `thread`'s open requests, if it has any, as wide as the
/// composer under them (`width`: the pane's). Many or long ones scroll.
pub fn cards(thread: &str, width: f32) -> Option<El> {
    let cards: Vec<El> = channels::published(CHANNEL, None)
        .into_iter()
        .filter(|v| v.plugin == "hal.host")
        .filter_map(|v| {
            let card = Value::parse(&v.value)?;
            (card.get("thread")?.as_str()? == thread).then_some(())?;
            Some(card_for(&v.key, card.get("name")?.as_str()?, card.get("why")?.as_str()?))
        })
        .collect();
    let side = if width > 0. && width < 400. { 12. } else { 24. };
    (!cards.is_empty()).then(|| {
        div()
            .id("secret-cards")
            .flex_none()
            .w_full()
            .max_h(220.)
            .scroll_y()
            .flex_col()
            .items_center()
            .gap(6.)
            .px(side)
            .py(6.)
            .children(cards)
    })
}

fn card_for(id: &str, name: &str, why: &str) -> El {
    div()
        .w_full()
        .max_w(crate::COMPOSER_MAX_W)
        .flex_row()
        .items_start()
        .gap(10.)
        .p(12.)
        .rounded(12.)
        .border_1()
        .border_color(faded("accent", 0.4))
        .bg("accent-soft")
        .child(icon("shield").size(14.).mt(2.).flex_none().text_color("accent"))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(2.)
                .child(
                    div()
                        .text_sm()
                        .medium()
                        .text_color("text")
                        .child(format!("Secret requested: {name}")),
                )
                .child(div().text_xs().text_color("text-muted").child(why.to_owned())),
        )
        .child(
            primary_button("Answer…")
                .flex_none()
                .cursor_pointer()
                .on_click(format!("secret-open:{id}")),
        )
}
