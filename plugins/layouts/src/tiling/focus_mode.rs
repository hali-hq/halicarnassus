//! Focus mode (⇧⌘F): the focused pane alone, centred, without its frame or
//! header; only its tabs stay, along the top. Each workspace has its own.
//!
//! It shows whichever pane has the focus, so `open`, ⌥⌘ + arrow and closing a
//! pane keep working; the other panes are only out of sight (offscreen, as
//! tabs behind others are). What rearranges the panes (splitting, ⌘P,
//! presets, resizing…) leaves it first, so the user sees what they arrange.

use super::*;

/// The widest the pane gets (px); a narrower window gives it all its width.
const FOCUS_MAX_W: f32 = 960.;

impl Tiling {
    pub fn in_focus_mode(&self) -> bool {
        self.focus_mode
    }

    /// ⇧⌘F: in or out. Going in, a ghost being placed (or resize mode) is given up on and the
    /// shown pane gets the keyboard (from the sidebar: the pane used last).
    pub fn toggle_focus_mode(&mut self) {
        if self.focus_mode {
            self.leave_focus_mode();
        } else {
            self.enter_focus_mode(self.command_pane());
        }
    }

    /// Enter focus mode on `pane` (focusing it first if another pane had the
    /// focus). Returns whether `pane` exists.
    pub fn enter_focus_mode(&mut self, pane: u32) -> bool {
        if self.root.pane(pane).is_none() {
            return false;
        }
        self.focus(pane);
        self.focus_mode = true;
        self.drop_ghost();
        self.resize = None;
        self.menu = None;
        self.tab_list = None;
        self.scroll_current_tab_into_view(pane);
        self.refocus_soon();
        true
    }

    pub fn leave_focus_mode(&mut self) {
        self.focus_mode = false;
        self.scroll_all_current_tabs_into_view();
    }

    /// The pane focus mode shows, while it's on.
    pub(super) fn focus_mode_pane(&self) -> Option<u32> {
        self.focus_mode.then(|| self.command_pane())
    }

    /// The layout in focus mode, `width` px wide (0 until it's known): the
    /// pane in a centred column, its tab strip in the title bar's row.
    pub(super) fn focus_mode_view(&self, pane: &Pane, width: f32, cx: &mut Ctx) -> El {
        let id = pane.id;
        let w = if width > 0. { width.min(FOCUS_MAX_W) } else { FOCUS_MAX_W };
        // Only a column as wide as the window runs beside the window's controls
        // (the traffic lights, or the buttons at the right off the Mac).
        let left = width <= FOCUS_MAX_W;
        // The buttons' room, less the margin beside the centred column.
        let right = (title_row_right(0.) - ((width - w) / 2.).max(0.)).max(0.);
        cx.panes = 1;
        cx.bare = true;
        cx.widths = vec![(id, w)];
        let content = if pane.show.is_empty() {
            div().flex_1().min_h_0().child(mount(
                Ref::panel(PICKER),
                slot_of(pane),
                props(&[("pane", &id.to_string())]),
            ))
        } else {
            div().flex_1().min_h_0().child(mount(pane.show.as_str(), slot_of(pane), "{}"))
        };
        let column = div()
            .when(width > 0., |d| d.w(w))
            .when(width <= 0., El::w_full)
            .h_full()
            .flex_none()
            .flex_col()
            .when(pane.show == SIDEBAR, |d| d.bg("sidebar-bg"))
            .child(self.tab_strip(pane, true, left, right, cx))
            .child(content);
        div()
            .size_full()
            .relative()
            .flex_row()
            .justify_center()
            // The title bar's row still moves the window, beside the column too.
            .child(div().absolute().top(0.).left(0.).w_full().h(TITLEBAR_H).window_drag())
            .child(column)
    }
}
