//! How wide the conversation's column is: one choice for every thread, in
//! Settings › Layout › Conversation and with two commands. The composer
//! keeps its own width.

use hal_sdk::*;

/// This plugin's Settings section (its panel).
pub const SETTINGS: &str = "settings";
/// The setting, for Settings' search, and its key in the plugin's store.
pub const SETTING: &str = "conversation-width";
/// A click on an option: `width:<name>`.
pub const ACTION: &str = "width";
pub const WIDER: &str = "conversation-wider";
pub const NARROWER: &str = "conversation-narrower";
/// Where the column's widest (px) is published, as `column`: focus mode
/// (`hal.layouts`) makes room for it.
const CHANNEL: &str = "hal.conversation.width/v1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Width {
    #[default]
    Narrow,
    Medium,
    Wide,
    /// As wide as the pane.
    Full,
}

impl Width {
    const ALL: [Self; 4] = [Self::Narrow, Self::Medium, Self::Wide, Self::Full];

    /// The saved choice, or the default.
    pub fn load() -> Self {
        host::kv_get(SETTING).as_deref().and_then(Self::parse).unwrap_or_default()
    }

    pub fn save(self) {
        host::kv_set(SETTING, Some(self.as_str()));
    }

    /// Tell other plugins how wide the column gets (see [`CHANNEL`]).
    pub fn publish(self) {
        if let Err(err) = channels::publish(CHANNEL, "column", &self.max_w().to_string()) {
            host::log(&format!("conversation width: {err}"));
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|w| w.as_str() == value)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Narrow => "narrow",
            Self::Medium => "medium",
            Self::Wide => "wide",
            Self::Full => "full",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Narrow => "Narrow",
            Self::Medium => "Medium",
            Self::Wide => "Wide",
            Self::Full => "Full",
        }
    }

    /// The column's width at most, in px.
    pub fn max_w(self) -> f32 {
        match self {
            Self::Narrow => 760.,
            Self::Medium => 960.,
            Self::Wide => 1200.,
            // No pane is this wide: the column fills it.
            Self::Full => 100_000.,
        }
    }

    /// The next width up (`wider`) or down, if there is one.
    pub fn step(self, wider: bool) -> Option<Self> {
        let at = Self::ALL.iter().position(|&w| w == self)?;
        let next = if wider { at.checked_add(1)? } else { at.checked_sub(1)? };
        Self::ALL.get(next).copied()
    }

    /// Added to the transcript's row keys, so cached rows are drawn again at
    /// the new width. Empty at the default: the keys stay as they were.
    pub fn key_tag(self) -> &'static str {
        match self {
            Self::Narrow => "",
            Self::Medium => "w1",
            Self::Wide => "w2",
            Self::Full => "w3",
        }
    }
}

/// Settings › Layout › Conversation.
pub fn settings(selected: Width, highlighted: bool) -> El {
    let option = |w: Width| {
        let on = w == selected;
        div()
            .flex_1()
            .flex_row()
            .items_center()
            .gap(10.)
            .px(10.)
            .py(8.)
            .rounded(8.)
            .border_1()
            .border_color(if on { "accent" } else { "border" })
            .when(on, |d| d.bg("accent-soft"))
            .hover(|s| s.bg("surface-hover"))
            .on_click(action(ACTION, w.as_str()))
            .child(icon("check").size(14.).text_color("accent").when(!on, |d| d.opacity(0.)))
            .child(text(w.label()).text_sm())
    };
    div()
        .size_full()
        .scroll_y()
        .p(18.)
        .flex_col()
        .gap(10.)
        .child(settings_heading("Conversation width", highlighted))
        .child(
            text(
                "How wide messages can be in every conversation. Narrow is 760 px, Medium 960 px \
                 and Wide 1200 px; Full fills the pane. The composer keeps its own width.",
            )
            .text_xs()
            .text_color("text-muted"),
        )
        .child(div().flex_row().gap(6.).children(Width::ALL.map(option)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_unknown_ones_are_refused() {
        for w in Width::ALL {
            assert_eq!(Width::parse(w.as_str()), Some(w));
        }
        assert_eq!(Width::parse("huge"), None);
        assert_eq!(Width::default(), Width::Narrow);
    }

    #[test]
    fn steps_stop_at_the_ends() {
        assert_eq!(Width::Narrow.step(true), Some(Width::Medium));
        assert_eq!(Width::Full.step(false), Some(Width::Wide));
        assert_eq!(Width::Full.step(true), None);
        assert_eq!(Width::Narrow.step(false), None);
    }

    #[test]
    fn only_the_default_leaves_row_keys_alone() {
        assert_eq!(Width::Narrow.key_tag(), "");
        let tags: std::collections::HashSet<&str> = Width::ALL.map(Width::key_tag).into();
        assert_eq!(tags.len(), Width::ALL.len());
    }
}
