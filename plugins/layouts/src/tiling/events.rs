//! Tiling events (clicks, drags, keys, timers) and the pane menu's actions.

use super::*;

impl Tiling {
    pub(super) fn drop_pane(&mut self, source: u32, target: u32, edge: DropEdge) -> bool {
        if source == target || self.root.pane(source).is_none() || self.root.pane(target).is_none()
        {
            return false;
        }
        let Some((axis, before)) = split_of(edge) else {
            if !merge_pane_into(&mut self.root, source, target) {
                return false;
            }
            self.recent.retain(|&id| id != source);
            if self.menu == Some(source) {
                self.menu = None;
            }
            if self.confirm_close == Some(source) {
                self.confirm_close = None;
            }
            if self.tab_menu.as_ref().is_some_and(|m| m.pane == source) {
                self.tab_menu = None;
            }
            if self.tab_list.as_ref().is_some_and(|(id, _)| *id == source) {
                self.tab_list = None;
            }
            self.focus(target);
            self.scroll_current_tab_into_view(target);
            return true;
        };
        if let Some(pane) = self.root.take(source) {
            self.root.insert(target, pane, axis, before, &mut self.next_id);
            self.focus(source);
            self.scroll_all_current_tabs_into_view();
            return true;
        }
        false
    }

    /// Handle a tiling event. Returns whether the tree changed (and so needs saving).
    pub fn handle(&mut self, event: &UiEvent) -> bool {
        // Whatever was dragged in has landed: no tab to preview, even before
        // the host says the drag is over.
        if matches!(event, UiEvent::ReferenceDropped(_)) {
            self.ref_hover = None;
        }
        match event {
            UiEvent::SplitResized((id, sizes)) => {
                // Dragged in the preview, whose splits aren't `root`'s:
                // give up on the ghost and keep the panes as they were.
                if self.drop_ghost() {
                    return false;
                }
                let id = id.strip_prefix("tile-").and_then(|s| s.parse().ok());
                let changed = id.is_some_and(|id| self.root.set_sizes(id, sizes));
                if changed {
                    self.scroll_all_current_tabs_into_view();
                }
                changed
            }
            // A tab dragged along its strip, into another pane's strip, or
            // out over a pane (see `drag`).
            UiEvent::Dropped(drop) if drop.payload.starts_with("tab:") => {
                // What it showed is what this does: done with it.
                self.drag = None;
                let Some(tab) = pane_and_tab(&drop.payload, "tab:") else { return false };
                if let Some(target) =
                    drop.action.strip_prefix("tile-drop:").and_then(|s| s.parse().ok())
                {
                    return self.drop_tab_out(tab, target, drop.edge);
                }
                if let Some(target) =
                    drop.action.strip_prefix("tab-strip:").and_then(|s| s.parse().ok())
                {
                    return self.drop_tab_out(tab, target, DropEdge::Center);
                }
                let Some((to_pane, to)) = pane_and_tab(&drop.action, "tab-drop:") else {
                    return false;
                };
                let (from_pane, from) = tab;
                if from_pane != to_pane {
                    let after = matches!(drop.edge, DropEdge::Right | DropEdge::Bottom);
                    return self.drop_tab_into(tab, to_pane, to, after);
                }
                let to = drop_place(from, to, drop.edge);
                let moved = self.root.pane_mut(to_pane).is_some_and(|p| p.move_tab(from, to));
                if moved {
                    self.scroll_current_tab_into_view(to_pane);
                }
                moved
            }
            // Something dropped on a tab strip: a new tab showing it there.
            UiEvent::ReferenceDropped(drop) if drop.action.starts_with("tab-") => {
                if let Some((pane, ix)) = pane_and_tab(&drop.action, "tab-drop:") {
                    let after = matches!(drop.edge, DropEdge::Right | DropEdge::Bottom);
                    self.drop_tab(pane, &drop.payload, Some(ix + usize::from(after)))
                } else if let Some(pane) =
                    drop.action.strip_prefix("tab-strip:").and_then(|s| s.parse().ok())
                {
                    self.drop_tab(pane, &drop.payload, None)
                } else {
                    false
                }
            }
            UiEvent::Dropped(drop) => {
                let pane = |s: &str, prefix: &str| {
                    s.strip_prefix(prefix).and_then(|s| s.parse::<u32>().ok())
                };
                let target = pane(&drop.action, "tile-drop:")
                    .map(|t| (t, drop.edge))
                    .or_else(|| pane(&drop.action, "tab-strip:").map(|t| (t, DropEdge::Center)));
                match (pane(&drop.payload, "pane:"), target) {
                    (Some(source), Some((target, edge))) => {
                        // What it showed is what this does: done with it.
                        self.drag = None;
                        self.drop_pane(source, target, edge)
                    }
                    _ => false,
                }
            }
            UiEvent::ReferenceDropped(drop) => {
                let target =
                    drop.action.strip_prefix("tile-drop:").and_then(|s| s.parse::<u32>().ok());
                let changed = target
                    .is_some_and(|target| self.drop_reference(&drop.payload, target, drop.edge));
                if changed
                    && let Some(thread) = drop.payload.strip_prefix("thread:")
                    && host::active_thread().as_deref() != Some(thread)
                {
                    host::select_thread(thread);
                }
                changed
            }
            UiEvent::Action(action) => self.action(action),
            UiEvent::InputChanged(state) => {
                if self.tab_list_input_changed(state) {
                    return false;
                }
                if let Some(changed) = self.tab_menu_input(&state.id, &state.text, None) {
                    return changed;
                }
                if state.id == GHOST_INPUT || state.id == RESIZE_INPUT {
                    // A ghost or a divider only moves: what's typed goes nowhere.
                    if !state.text.is_empty() {
                        host::set_input_text(&state.id, "");
                    }
                } else if let Some(id) = picker_input(&state.id) {
                    self.picker_typed(id, &state.text);
                }
                false
            }
            // A pane's picker field took the keyboard (a click, or the
            // field focused after a split): that pane is the one `open`
            // fills now. The host can't tell, as the field is in our own
            // view, and something may have focused another pane since the
            // split (closing ⌘K hands the keyboard back to where it was).
            UiEvent::InputFocus((id, true)) => {
                picker_input(id).is_some_and(|pane| self.focus_picker(pane))
            }
            // The keyboard went elsewhere (a click in a pane, ⌥⌘ + arrow):
            // resize mode is over, with the sizes as they are.
            UiEvent::InputFocus((id, false)) if id == RESIZE_INPUT => self.end_resize(true),
            UiEvent::InputKey((state, key)) if state.id == GHOST_INPUT => {
                let changed = self.ghost_key(key);
                if changed {
                    self.scroll_all_current_tabs_into_view();
                }
                changed
            }
            UiEvent::InputKey((state, key)) if state.id == RESIZE_INPUT => {
                let changed = self.resize_key(key);
                if changed {
                    self.scroll_all_current_tabs_into_view();
                }
                // Over (Enter, Escape): back to the pane.
                if self.resize.is_none() {
                    self.give_keyboard(self.focused());
                }
                changed
            }
            UiEvent::InputKey((state, key)) => {
                if let Some(changed) = self.tab_list_key(state, key) {
                    return changed;
                }
                match picker_input(&state.id) {
                    Some(id) => self.picker_key(id, key),
                    None => self.tab_menu_input(&state.id, &state.text, Some(key)).unwrap_or(false),
                }
            }
            UiEvent::Timer(token) => {
                if token.starts_with("tile-focus-resize") {
                    if self.resize.is_some() {
                        host::focus_input(RESIZE_INPUT);
                    }
                } else if let Some(pane) =
                    token.strip_prefix("tab-focus-name:").and_then(|s| s.parse::<u32>().ok())
                {
                    if self.tab_menu.as_ref().is_some_and(|m| m.pane == pane) {
                        // Selected, so typing replaces the name.
                        host::select_input(&tab_name_input(pane));
                    }
                } else if token.starts_with("tile-focus-ghost") && self.ghost.is_some() {
                    host::focus_input(GHOST_INPUT);
                } else if let Some(id) = token
                    .strip_prefix("tile-focus-view:")
                    .and_then(|s| s.split(':').next()?.parse::<u32>().ok())
                {
                    if let Some(view) = self.pane_view(id) {
                        host::focus_view(view);
                    }
                } else if let Some(id) = token
                    .strip_prefix("tile-focus:")
                    .and_then(|s| s.split(':').next()?.parse::<u32>().ok())
                {
                    host::focus_input(&filter_id(id));
                }
                false
            }
            _ => false,
        }
    }

    /// Something dragged in from a plugin (a thread from the sidebar, a
    /// terminal tab, a file): on a pane's center it becomes a tab there (not
    /// in the sidebar's), on an edge it gets a new pane there.
    pub(super) fn drop_reference(&mut self, reference: &str, target: u32, edge: DropEdge) -> bool {
        if Ref::parse(reference).is_none() || self.root.pane(target).is_none() {
            return false;
        }
        // The centre: a tab, as on the header (the tab showing it already
        // comes forward). To replace what the pane shows, close the other.
        let Some((axis, before)) = split_of(edge) else {
            return self.drop_tab(target, reference, None);
        };
        let pane = Pane::new(self.next_id, reference);
        self.next_id += 1;
        let id = pane.id;
        if self.add_beside(target, pane, axis, before) {
            self.focus(id);
        }
        true
    }

    pub(super) fn action(&mut self, action: &str) -> bool {
        // A pane dragged by its header went somewhere else, or let go.
        if action == DRAG_WATCH {
            self.follow_drag(host::current_drag());
            return false;
        }
        // A reference dragged over a pane came, moved or went.
        if action == REF_HOVER {
            self.follow_reference(host::hovered_reference().and_then(RefHover::from_host));
            return false;
        }
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        let (pane, rest) = arg.split_once(':').unwrap_or((arg, ""));
        let pane: Option<u32> = pane.parse().ok();
        match (name, pane) {
            ("tile-close-menu", _) => {
                if let Some(menu) = self.menu.take()
                    && self.query.as_ref().is_some_and(|(id, _)| *id == menu)
                {
                    self.query = None;
                }
                false
            }
            ("tile-menu", Some(id)) => {
                self.menu = if self.menu == Some(id) { None } else { Some(id) };
                if self.menu.is_some() {
                    self.tab_list = None;
                }
                self.focus(id);
                if self.menu.is_some() {
                    self.start_picking(id);
                } else {
                    // Closed again: the keyboard goes back to the pane.
                    self.query = None;
                    self.give_keyboard(id);
                }
                false
            }
            // A click on a pane's header, tab strip, or empty-pane body, off
            // its buttons and title.
            ("tile-focus-pane", Some(id)) => {
                let changed = self.focus_pane(id);
                self.give_keyboard(id);
                // Going to a conversation is looking at it, even one already
                // focused: it clears a finished turn's mark.
                if let Some(thread) = self
                    .root
                    .pane(id)
                    .and_then(|p| p.show.strip_prefix("thread:"))
                    .filter(|t| !t.is_empty())
                {
                    host::select_thread(thread);
                }
                changed
            }
            ("tile-split-right", Some(id)) => {
                self.menu = None;
                self.split(id, Axis::Horizontal);
                true
            }
            ("tile-split-down", Some(id)) => {
                self.menu = None;
                self.split(id, Axis::Vertical);
                true
            }
            ("tile-focus-mode", Some(id)) => self.enter_focus_mode(id),
            ("tile-minimise", Some(id)) => self.minimise(id),
            ("tile-restore", Some(id)) => self.restore_minimised(id),
            ("tile-minimised-close", Some(id)) => self.close_minimised(id),
            ("tile-exit-focus-mode", _) => {
                if !self.in_focus_mode() {
                    return false;
                }
                self.leave_focus_mode();
                true
            }
            ("tile-close", Some(id)) => self.request_close(id),
            ("unsaved-cancel" | "unsaved-discard" | "unsaved-save", _) => {
                self.unsaved_action(name);
                false
            }
            ("tile-close-cancel", _) => {
                self.confirm_close = None;
                false
            }
            ("tile-show", Some(id)) if !rest.is_empty() => self.show_in(id, rest),
            ("tile-scope", Some(id)) => {
                self.pick_scope(id, rest);
                false
            }
            ("tile-device", Some(id)) => {
                self.pick_device(id, hal_sdk::remote::devices::Device::from_key(rest));
                false
            }
            ("tile-new-thread", Some(id)) => self.new_thread_in(id),
            ("tile-new-chat", Some(id)) => self.new_chat_in(id),
            ("tab-go", Some(id)) => rest.parse().is_ok_and(|ix| self.show_tab(id, ix)),
            ("tab-close", Some(id)) => rest.parse().is_ok_and(|ix| self.close_tab(id, ix)),
            ("tab-new", Some(id)) => self.new_tab_in(id),
            ("tab-menu", Some(id)) => {
                if let Ok(ix) = rest.parse() {
                    self.toggle_tab_menu(id, ix);
                }
                false
            }
            ("tab-close-menu", _) => {
                self.tab_menu = None;
                false
            }
            ("tab-menu-pick", _) => rest.parse().is_ok_and(|row| self.pick_tab_menu(row)),
            ("tab-list", Some(id)) => {
                self.toggle_tab_list(id);
                false
            }
            ("tab-list-close", _) => {
                self.close_tab_list();
                false
            }
            ("tile-preset", Some(id)) => match Preset::from_command(rest) {
                Some(preset) => {
                    // Its conversation is the one in this pane.
                    self.focus(id);
                    self.apply_preset(preset);
                    true
                }
                None => false,
            },
            ("tile-equalize", _) => {
                self.menu = None;
                self.equalize()
            }
            _ => false,
        }
    }
}
