//! The shared sidebar preference. Only an explicit workspace project tag
//! narrows the list, so focusing a thread from another project can't move it.

use hal_sdk::*;

pub(super) const FOLLOW: &str = "follow-workspace-project";

#[derive(Default)]
pub(super) struct Scope {
    pub follow: bool,
    menu: Option<Menu>,
}

struct Menu {
    view: u64,
    follow: bool,
}

impl Scope {
    pub fn toggle_menu(&mut self, view: u64) {
        if self.menu.take().is_none_or(|m| m.view != view) {
            self.menu = Some(Menu { view, follow: self.follow });
            host::focus_view_itself(view);
        }
    }

    pub fn close_menu(&mut self) {
        self.menu = None;
    }

    /// Consume list keys while the chooser has focus.
    pub fn menu_key(&mut self, view: u64, key: &str) -> bool {
        let Some(menu) = self.menu.as_mut().filter(|m| m.view == view) else { return false };
        match key {
            "prev" => menu.follow = false,
            "next" => menu.follow = true,
            "leave" => self.close_menu(),
            "open" => {
                let follow = menu.follow;
                self.choose(follow);
            }
            _ => {}
        }
        true
    }

    pub fn load(&mut self) {
        self.follow = host::kv_get(FOLLOW).as_deref() == Some("on");
        self.publish();
    }

    pub fn choose(&mut self, follow: bool) {
        self.menu = None;
        if self.follow != follow {
            self.follow = follow;
            host::kv_set(FOLLOW, follow.then_some("on"));
            self.publish();
        }
    }

    fn publish(&self) {
        host::set_command_state(FOLLOW, &CommandState { title: None, on: Some(self.follow) });
    }

    pub fn project(&self) -> Option<String> {
        if self.follow { host::current_workspace()?.project } else { None }
    }

    pub fn button(&self, view: u64, project: Option<&str>) -> El {
        let tip = match (self.follow, project) {
            (_, Some(path)) => format!("Following workspace project · {path}"),
            (true, None) => "Following workspace · No project assigned".into(),
            (false, _) => "Search scope · All projects".into(),
        };
        let menu = self.menu.as_ref().filter(|m| m.view == view);
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .rounded(5.)
            .px(3.)
            .h(super::FIELD_H - 4.)
            .text_color(if self.follow { "accent" } else { "text-muted" })
            .hover(|s| s.bg("surface-hover"))
            .tooltip(tip)
            .on_click("scope-menu")
            .child(icon("search").size(13.))
            .child(icon("chevron-down").size(10.))
            .when_some(menu, |button, selection| {
                let mut menu = overlay(OverlayAnchor::BelowLeft)
                    .id("sidebar-scope-menu")
                    .on_click_outside("close-scope")
                    .mt(2.)
                    .w(214.)
                    .p(4.)
                    .rounded(8.)
                    .bg("surface-raised")
                    .border_1()
                    .border_color("border-strong")
                    .shadow()
                    .flex_col();
                for (label, follow, action) in [
                    ("All projects", false, "scope-all"),
                    ("Follow workspace project", true, "scope-follow"),
                ] {
                    let mark = if self.follow == follow { "✓" } else { "" };
                    menu = menu.child(
                        super::menu_item(label, mark, action.into())
                            .when(selection.follow == follow, |d| d.bg("surface-hover")),
                    );
                }
                button.child(menu)
            })
    }
}
