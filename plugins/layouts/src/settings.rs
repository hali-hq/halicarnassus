//! Settings → Layout → Workspaces.

use hal_sdk::{
    json::{Persist, Value},
    *,
};

use crate::tiling::How;

pub(super) const SURFACE: &str = "settings";
pub(super) const OPEN_THREAD_PLACEMENT: &str = "open-thread-placement";
pub(super) const TOGGLE_PLACEMENT_MENU: &str = "toggle-placement-menu";
pub(super) const CLOSE_PLACEMENT_MENU: &str = "close-placement-menu";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OpenThreadPlacement {
    #[default]
    NewPane,
    NewTab,
    Replace,
}

impl OpenThreadPlacement {
    const ALL: [Self; 3] = [Self::NewPane, Self::NewTab, Self::Replace];

    pub(super) fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_str() == value)
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::NewPane => "new-pane",
            Self::NewTab => "new-tab",
            Self::Replace => "replace",
        }
    }

    pub(crate) fn how(self) -> How {
        match self {
            Self::NewPane => How::Beside,
            Self::NewTab => How::Tab,
            Self::Replace => How::Replace,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::NewPane => "New pane",
            Self::NewTab => "New tab",
            Self::Replace => "Replace pane",
        }
    }

    fn behavior(self) -> String {
        match self {
            Self::NewPane => "open beside the active pane".into(),
            Self::NewTab => "open in a new tab in the active pane".into(),
            Self::Replace => format!(
                "replace the active pane ({} goes back)",
                hal_sdk::util::pretty_keys("cmd-[")
            ),
        }
    }
}

impl Persist for OpenThreadPlacement {
    fn to_json(&self) -> Value {
        Value::String(self.as_str().into())
    }

    fn from_json(value: &Value) -> Option<Self> {
        Self::parse(value.as_str()?)
    }
}

pub(super) fn render(selected: OpenThreadPlacement, open: bool, highlighted: bool) -> El {
    const MENU_WIDTH: f32 = 200.;
    let menu = || {
        ui::menu_frame(OverlayAnchor::BelowLeft, CLOSE_PLACEMENT_MENU).w(MENU_WIDTH).children(
            OpenThreadPlacement::ALL.into_iter().map(|mode| {
                ui::menu_item(mode.label())
                    .selected(mode == selected)
                    .on_click(action(OPEN_THREAD_PLACEMENT, mode.as_str()))
            }),
        )
    };
    let field = ui::menu_trigger(selected.label())
        .bordered()
        .on_click(TOGGLE_PLACEMENT_MENU)
        .menu_opt(open.then(menu))
        .into_el()
        .w(MENU_WIDTH);
    div()
        .size_full()
        .scroll_y()
        .p(18.)
        .flex_col()
        .gap(10.)
        .child(settings_heading("Opening threads", highlighted))
        .child(field)
        .child(
            text(format!(
                "Unshown threads from notifications, {}, or links {}. This also applies when \
                 jumping to a project’s workspace. Child threads open as tabs in their parent’s \
                 pane if it’s open. In the current workspace, the sidebar replaces the active \
                 pane for unshown threads without an open ancestor.",
                hal_sdk::util::pretty_keys("cmd-k"),
                selected.behavior()
            ))
            .text_xs()
            .text_color("text-muted"),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Layouts;

    #[test]
    fn open_thread_placement_round_trips_through_kv_and_hot_reload() {
        for (mode, value) in
            OpenThreadPlacement::ALL.into_iter().zip(["new-pane", "new-tab", "replace"])
        {
            assert_eq!(mode.as_str(), value);
            assert_eq!(OpenThreadPlacement::parse(value), Some(mode));
            let layouts = Layouts {
                open_thread_placement: mode,
                open_thread_placement_menu: true,
                ..Layouts::default()
            };
            let restored = Layouts::from_json(&layouts.to_json()).unwrap();
            assert_eq!(restored.open_thread_placement, mode);
            assert!(!restored.open_thread_placement_menu);
        }
        assert_eq!(OpenThreadPlacement::parse("unknown"), None);
        assert_eq!(
            Layouts::from_json(&Value::parse("{}").unwrap()).unwrap().open_thread_placement,
            OpenThreadPlacement::NewPane
        );
    }
}
