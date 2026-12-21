//! Reusable UI components for Halicarnassus plugins: filterable dropdown
//! menus, plain menus, dropdown triggers, toggles, chips, badges, section
//! headers, and empty-state cards.
//!
//! All components are pure Rust built on top of [`crate::El`] and theme tokens,
//! so built-in and user plugins share consistent behavior and styling without
//! extra dependencies or ABI changes.
//!
//! # Filterable menus
//!
//! Use [`FilterMenu`] for any searchable dropdown or picker. It owns the filter
//! query, highlighted index, keyboard navigation (`↑`/`↓`/`Enter`/`Escape`),
//! focus-on-open, and automatic `host::scroll_to_child` whenever the highlight
//! moves or resets — and renders the filter input outside the scrolling list so
//! it can never scroll out of view.
//!
//! ```ignore
//! use hal_sdk::{ui::{self, FilterAction, FilterMenu}, *};
//!
//! #[derive(Default)]
//! struct MyPlugin {
//!     picker: FilterMenu,
//! }
//! ```

use crate::{
    El, InputState, OverlayAnchor, Styled, div, host, icon, overlay, sel_text, text, text_input,
};

/// Standard corner radius (px) for compact status/metadata badges and tags
/// (matching [`badge`]).
pub const BADGE_RADIUS: f32 = 4.;

/// Standard inner corner radius (px) for rows inside a [`menu_frame`]
/// (concentric with [`MENU_RADIUS`] and `p(4.)`), segmented-control items
/// inside a [`CONTROL_RADIUS`] track with `p(2.)`, icon buttons, and compact
/// borderless triggers.
pub const MENU_ITEM_RADIUS: f32 = 6.;

/// Standard corner radius (px) for buttons, text inputs, choice/filter chips,
/// segmented-control tracks, and bordered select triggers.
pub const CONTROL_RADIUS: f32 = 8.;

/// Standard corner radius (px) for leaf content cards (same step as
/// [`CONTROL_RADIUS`]).
pub const CARD_RADIUS: f32 = 8.;

/// Standard corner radius (px) for floating menu overlays and container cards
/// that hold [`CONTROL_RADIUS`] controls.
pub const MENU_RADIUS: f32 = 10.;

/// Base keys intercepted by [`FilterMenu`]'s filter input.
const FILTER_BASE_KEYS: [&str; 4] = ["up", "down", "enter", "escape"];

// ---- Plain menus ------------------------------------------------------------

/// A floating menu card anchored to its parent element.
///
/// Sets `on_click_outside(close_action)`, `surface-raised` background,
/// `border-strong` border, drop shadow, `10px` radius, `4px` padding, column
/// flex layout, `text_sm`, and a standard vertical offset away from the anchor.
/// Chain `.id(...)`, `.w(...)`, `.max_h(...)`, `.scroll_y()`, and `.children(...)`.
pub fn menu_frame(anchor: OverlayAnchor, close_action: impl Into<String>) -> El {
    let base = overlay(anchor).on_click_outside(close_action);
    let spaced = match anchor {
        OverlayAnchor::AboveLeft | OverlayAnchor::AboveRight => base.mb(6.),
        OverlayAnchor::BelowLeft | OverlayAnchor::BelowRight => base.mt(4.),
    };
    spaced
        .flex_col()
        .p(4.)
        .rounded(MENU_RADIUS)
        .bg("surface-raised")
        .border_1()
        .border_color("border-strong")
        .shadow()
        .text_sm()
}

/// An account's initials in a small chip (Claude's accounts: Settings and
/// the composer's model chip draw the same one).
pub fn account_badge(initials: impl Into<String>) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .min_w(22.)
        .px(5.)
        .py(1.)
        .rounded(5.)
        .bg("accent-soft")
        .text_xs()
        .text_color("accent")
        .child(initials.into())
}

/// A 1px horizontal separator between groups of items in a menu.
pub fn menu_separator() -> El {
    div().flex_none().h(1.).my(4.).bg("border")
}

/// A small faint section heading inside a menu (e.g. `"Projects"`, `"Worktrees"`).
pub fn menu_heading(label: impl Into<String>) -> El {
    div()
        .flex_none()
        .px(8.)
        .pt(8.)
        .pb(3.)
        .text_xs()
        .medium()
        .text_color("text-faint")
        .child(label.into())
}

/// A [`menu_heading`] with a right-aligned faint hint (e.g. keybindings).
pub fn menu_heading_with_hint(label: impl Into<String>, hint: impl Into<String>) -> El {
    let hint = hint.into();
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .pt(8.)
        .pb(3.)
        .text_xs()
        .text_color("text-faint")
        .child(div().flex_1().min_w_0().medium().child(label.into()))
        .when(!hint.is_empty(), |d| d.child(text(hint).flex_none().nowrap()))
}

/// Start building a menu row with [`MenuItem`]. Converts directly into [`El`]
/// (pass straight to `.child(...)` or call [`.into_el()`](MenuItem::into_el)).
pub fn menu_item(label: impl Into<String>) -> MenuItem {
    MenuItem::new(label)
}

/// Builder for a standard menu row: optional leading icon (or custom leading
/// element), label, optional inline detail, optional right-aligned hint,
/// optional second-line description, trailing accent checkmark when selected,
/// hover/keyboard highlight, tooltip, and click action.
///
/// Rows are always `.flex_none()` so they never collapse inside a `scroll_y()`
/// container.
#[derive(Clone, Debug)]
pub struct MenuItem {
    label: String,
    icon_name: Option<String>,
    leading: Option<El>,
    detail: Option<String>,
    hint: Option<String>,
    description: Option<String>,
    font_family: Option<String>,
    color: Option<String>,
    selected: Option<bool>,
    highlighted: bool,
    tooltip: Option<String>,
    action: Option<String>,
}

impl MenuItem {
    /// Create a menu row with `label`.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            icon_name: None,
            leading: None,
            detail: None,
            hint: None,
            description: None,
            font_family: None,
            color: None,
            selected: None,
            highlighted: false,
            tooltip: None,
            action: None,
        }
    }

    /// Leading built-in icon (14px; tinted `"accent"` when selected, else `"text-faint"`).
    pub fn icon(mut self, name: impl Into<String>) -> Self {
        self.icon_name = Some(name.into());
        self
    }

    /// Custom leading element (e.g. a project icon tile) instead of a built-in icon.
    pub fn leading(mut self, el: El) -> Self {
        self.leading = Some(el);
        self
    }

    /// Inline faint text beside the label (e.g. a shortened path or branch).
    /// The label stays un-truncated and `detail` truncates to fill remaining space.
    pub fn detail(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.detail = Some(text);
        }
        self
    }

    /// Right-aligned faint metadata (e.g. a shortcut like `"⌘-click"` or a provider name).
    pub fn hint(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.hint = Some(text);
        }
        self
    }

    /// Second line of faint explanatory text underneath the label.
    pub fn description(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.description = Some(text);
        }
        self
    }

    /// Render the label in a specific font family (e.g. a font picker preview).
    pub fn font_family(mut self, family: impl Into<String>) -> Self {
        let family = family.into();
        if !family.is_empty() {
            self.font_family = Some(family);
        }
        self
    }

    /// Override the label's text color token (defaults to `"text"`).
    pub fn color(mut self, token: impl Into<String>) -> Self {
        self.color = Some(token.into());
        self
    }

    /// Mark whether this row is the currently active/chosen value: draws a
    /// trailing accent checkmark when `true` and tints any leading icon
    /// `"accent"`, or reserves the checkmark slot when `false` so right-aligned
    /// hints stay in one column across rows of a checkable menu.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }

    /// Highlight this row (e.g. keyboard focus in a [`FilterMenu`]).
    pub fn highlighted(mut self, highlighted: bool) -> Self {
        self.highlighted = highlighted;
        self
    }

    /// Tooltip shown when hovering the row.
    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.tooltip = Some(text);
        }
        self
    }

    /// Action emitted when the row is clicked (`UiEvent::Action`).
    pub fn on_click(mut self, action: impl Into<String>) -> Self {
        self.action = Some(action.into());
        self
    }

    /// Finish building into an [`El`].
    pub fn into_el(self) -> El {
        let two_line = self.description.is_some();
        let label_color = self.color.unwrap_or_else(|| "text".into());
        let icon_color = if self.selected == Some(true) { "accent" } else { "text-faint" };

        let mut row = div()
            .flex_none()
            .flex_row()
            .when(two_line, Styled::items_start)
            .when(!two_line, Styled::items_center)
            .gap(8.)
            .px(8.)
            .py(5.)
            .rounded(MENU_ITEM_RADIUS)
            .when(self.highlighted, |d| d.bg("surface-hover"))
            .hover(|s| s.bg("surface-hover"))
            .when_some(self.tooltip, El::tooltip)
            .when_some(self.action, El::on_click);

        if let Some(leading) = self.leading {
            row = row.child(leading);
        } else if let Some(name) = self.icon_name {
            row = row.child(
                icon(&name)
                    .size(14.)
                    .flex_none()
                    .text_color(icon_color)
                    .when(two_line, |d| d.mt(2.)),
            );
        }

        let mut label_el = text(self.label).text_sm().text_color(label_color);
        if let Some(family) = self.font_family {
            label_el = label_el.font_family(family);
        }

        if let Some(desc) = self.description {
            let first_line = if let Some(detail) = self.detail {
                div()
                    .flex_row()
                    .items_baseline()
                    .gap(6.)
                    // A long label truncates rather than pushing the
                    // check off the row; the detail takes what's left.
                    .child(label_el.nowrap().truncate().min_w_0())
                    .child(
                        text(detail)
                            .text_xs()
                            .text_color("text-faint")
                            .truncate()
                            .min_w_0()
                            .flex_1(),
                    )
            } else {
                label_el
            };
            row = row.child(
                div()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(first_line)
                    .child(text(desc).text_xs().text_color("text-faint")),
            );
        } else if let Some(detail) = self.detail {
            row = row.child(label_el.nowrap().truncate().min_w_0()).child(
                text(detail).text_xs().text_color("text-faint").truncate().min_w_0().flex_1(),
            );
        } else {
            row = row.child(label_el.nowrap().truncate().min_w_0().flex_1());
        }

        if let Some(hint) = self.hint {
            row = row.child(
                text(hint)
                    .text_xs()
                    .text_color("text-faint")
                    .nowrap()
                    .max_w(120.)
                    .truncate()
                    .flex_none(),
            );
        }

        if let Some(selected) = self.selected {
            row = row.child(if selected {
                icon("check")
                    .size(14.)
                    .text_color("accent")
                    .flex_none()
                    .when(two_line, |d| d.mt(2.))
            } else {
                div().w(14.).flex_none()
            });
        }

        row
    }
}

impl From<MenuItem> for El {
    fn from(item: MenuItem) -> Self {
        item.into_el()
    }
}

// ---- Filterable dropdown / picker -------------------------------------------

/// Result of handling a key in [`FilterMenu::on_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterAction {
    /// The event did not target this menu (closed or different input id).
    Ignored,
    /// `↑` or `↓` moved the highlight to this index (already scrolled into view).
    Moved(usize),
    /// `Enter` picked this index.
    Submit(usize),
    /// `Enter` was pressed while the filtered list was empty.
    SubmitEmpty,
    /// `Escape` was pressed to close the menu.
    Close,
    /// Another intercepted key (passed via [`FilterMenuView::extra_keys`]) was
    /// pressed; inspect `key` to handle it.
    Extra,
}

/// Stateful helper for a filterable dropdown menu.
///
/// Owns the open state, scoped input/list/menu IDs, filter query, highlighted
/// row index, whether the user has moved/typed since opening, and pending
/// focus-on-open. Every transition that changes the highlighted row calls
/// `host::scroll_to_child` on the scrolling list container automatically, and
/// [`FilterMenu::view`] renders the borderless filter input pinned above the
/// scrolling list so it never scrolls out of view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilterMenu {
    open: bool,
    id: String,
    query: String,
    picked: usize,
    moved: bool,
    focus_pending: bool,
}

impl FilterMenu {
    /// Create a closed filter menu (same as [`Default::default`]).
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the menu is currently open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the menu is currently open for `id`.
    pub fn is_open_for(&self, id: &str) -> bool {
        self.open && self.id == id
    }

    /// The active menu's base ID (also used as the filter input's ID).
    pub fn filter_id(&self) -> &str {
        &self.id
    }

    /// The scrolling list container's ID (used for `host::scroll_to_child`).
    pub fn list_id(&self) -> String {
        format!("{}:list", self.id)
    }

    /// The floating overlay frame's ID.
    pub fn menu_id(&self) -> String {
        format!("{}:menu", self.id)
    }

    /// Current text typed in the filter input.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Currently highlighted row index in the filtered list.
    pub fn picked(&self) -> usize {
        self.picked
    }

    /// Whether the user has navigated or edited the filter since opening.
    /// Useful when async data arrives and you only want to auto-select the
    /// current item if the user hasn't interacted yet.
    pub fn moved(&self) -> bool {
        self.moved
    }

    /// Pure state transition for [`Self::open`]; returns the child index to scroll to.
    pub(crate) fn open_state(&mut self, id: impl Into<String>, initial_picked: usize) -> u32 {
        self.open = true;
        self.id = id.into();
        self.query.clear();
        self.picked = initial_picked;
        self.moved = false;
        self.focus_pending = true;
        u32::try_from(initial_picked).unwrap_or(0)
    }

    /// Open the menu with unique input ID `id` and highlight `initial_picked`.
    ///
    /// Clears any previous text in the host input, scrolls the list to
    /// `initial_picked`, and queues focus for the next render.
    pub fn open(&mut self, id: impl Into<String>, initial_picked: usize) {
        let scroll = self.open_state(id, initial_picked);
        host::set_input_text(&self.id, "");
        host::scroll_to_child(&self.list_id(), scroll);
    }

    /// Close the menu and reset transient state.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.picked = 0;
        self.moved = false;
        self.focus_pending = false;
    }

    /// Focus the filter input now (e.g. after clicking an inline control inside
    /// the menu header that should keep the menu open).
    pub fn focus(&self) {
        if self.open && !self.id.is_empty() {
            host::focus_input(&self.id);
        }
    }

    /// Consume any pending focus-on-open request, focusing the filter input.
    /// Called automatically by [`Self::view`].
    pub fn take_focus(&mut self) {
        if self.open && std::mem::take(&mut self.focus_pending) && !self.id.is_empty() {
            host::focus_input(&self.id);
        }
    }

    /// Pure state transition for [`Self::on_input_changed`].
    /// Returns `(matched_this_menu, scroll_target)`.
    pub(crate) fn input_changed_state(&mut self, id: &str, text: &str) -> (bool, Option<u32>) {
        if !self.open || self.id != id {
            return (false, None);
        }
        if text != self.query {
            text.clone_into(&mut self.query);
            self.picked = 0;
            self.moved = true;
            return (true, Some(0));
        }
        (true, None)
    }

    /// Handle a `UiEvent::InputChanged` event. Returns `true` if the event
    /// belonged to this menu's filter input.
    ///
    /// When the query text changes, resets `picked` to `0`, marks `moved`, and
    /// scrolls the list back to the top. Clearing the input on open does not
    /// clobber `initial_picked`.
    pub fn on_input_changed(&mut self, state: &InputState) -> bool {
        let (handled, scroll) = self.input_changed_state(&state.id, &state.text);
        if let Some(child) = scroll {
            host::scroll_to_child(&self.list_id(), child);
        }
        handled
    }

    /// Pure state transition for [`Self::on_key`].
    /// Returns `(action, scroll_target)`.
    pub(crate) fn key_state(
        &mut self,
        id: &str,
        key: &str,
        count: usize,
    ) -> (FilterAction, Option<u32>) {
        if !self.open || self.id != id {
            return (FilterAction::Ignored, None);
        }
        match key {
            "up" => {
                self.moved = true;
                self.picked = self.picked.min(count.saturating_sub(1)).saturating_sub(1);
                let scroll = (count > 0).then(|| u32::try_from(self.picked).unwrap_or(0));
                (FilterAction::Moved(self.picked), scroll)
            }
            "down" => {
                self.moved = true;
                self.picked = self.picked.saturating_add(1).min(count.saturating_sub(1));
                let scroll = (count > 0).then(|| u32::try_from(self.picked).unwrap_or(0));
                (FilterAction::Moved(self.picked), scroll)
            }
            "enter" => {
                if count == 0 {
                    (FilterAction::SubmitEmpty, None)
                } else {
                    (FilterAction::Submit(self.picked.min(count - 1)), None)
                }
            }
            "escape" => (FilterAction::Close, None),
            _ => (FilterAction::Extra, None),
        }
    }

    /// Handle a `UiEvent::InputKey` event given the current number of visible rows `count`.
    ///
    /// Automatically scrolls the list when `↑` or `↓` moves the highlight.
    pub fn on_key(&mut self, state: &InputState, key: &str, count: usize) -> FilterAction {
        let (action, scroll) = self.key_state(&state.id, key, count);
        if let Some(child) = scroll {
            host::scroll_to_child(&self.list_id(), child);
        }
        action
    }

    /// Pure state transition for [`Self::sync_items`].
    /// Returns the child index to scroll to if the menu is open.
    pub(crate) fn sync_items_state(
        &mut self,
        count: usize,
        preferred_if_unmoved: Option<usize>,
    ) -> Option<u32> {
        if !self.open {
            return None;
        }
        if self.query.is_empty() && !self.moved {
            if let Some(ix) = preferred_if_unmoved {
                self.picked = ix.min(count.saturating_sub(1));
            } else {
                self.picked = self.picked.min(count.saturating_sub(1));
            }
        } else {
            self.picked = self.picked.min(count.saturating_sub(1));
        }
        (count > 0).then(|| u32::try_from(self.picked).unwrap_or(0))
    }

    /// Reconcile `picked` after the backing item list changes (for example,
    /// when async data finishes loading).
    ///
    /// If the user hasn't typed or moved yet and `preferred_if_unmoved` is
    /// `Some(ix)`, highlights `ix`; otherwise clamps `picked` to `count`.
    /// Always scrolls the resulting highlight into view.
    pub fn sync_items(&mut self, count: usize, preferred_if_unmoved: Option<usize>) {
        if let Some(child) = self.sync_items_state(count, preferred_if_unmoved) {
            host::scroll_to_child(&self.list_id(), child);
        }
    }

    /// Clamp `picked` to `count` and scroll it into view.
    pub fn clamp(&mut self, count: usize) {
        self.sync_items(count, None);
    }

    /// Start building the rendered overlay for this menu, consuming any pending
    /// focus-on-open request.
    pub fn view(
        &mut self,
        anchor: OverlayAnchor,
        close_action: impl Into<String>,
        placeholder: impl Into<String>,
    ) -> FilterMenuView {
        self.take_focus();
        self.view_ref(anchor, close_action, placeholder)
    }

    /// Like [`Self::view`], for `&self` render helpers (call [`Self::take_focus`]
    /// from `&mut self` `Plugin::render` first).
    pub fn view_ref(
        &self,
        anchor: OverlayAnchor,
        close_action: impl Into<String>,
        placeholder: impl Into<String>,
    ) -> FilterMenuView {
        FilterMenuView {
            anchor,
            close_action: close_action.into(),
            menu_id: self.menu_id(),
            filter_id: self.id.clone(),
            list_id: self.list_id(),
            placeholder: placeholder.into(),
            width: 320.,
            max_height: 320.,
            extra_keys: Vec::new(),
            headers: Vec::new(),
            footers: Vec::new(),
            empty: None,
            rows: Vec::new(),
        }
    }
}

/// Builder returned by [`FilterMenu::view`] that renders the floating overlay
/// with a borderless top-row filter input pinned above the scrolling list.
#[derive(Clone, Debug)]
pub struct FilterMenuView {
    anchor: OverlayAnchor,
    close_action: String,
    menu_id: String,
    filter_id: String,
    list_id: String,
    placeholder: String,
    width: f32,
    max_height: f32,
    extra_keys: Vec<String>,
    headers: Vec<El>,
    footers: Vec<El>,
    empty: Option<String>,
    rows: Vec<El>,
}

impl FilterMenuView {
    /// Width of the floating menu card in px (default `320.`).
    pub fn width(mut self, px: f32) -> Self {
        self.width = px;
        self
    }

    /// Maximum height of the scrolling list box in px (default `320.`).
    pub fn max_height(mut self, px: f32) -> Self {
        self.max_height = px;
        self
    }

    /// Additional keys to intercept on the filter input besides `↑`/`↓`/`Enter`/`Escape`
    /// (e.g. `&["left", "right"]`).
    pub fn extra_keys(mut self, keys: &[&str]) -> Self {
        self.extra_keys.extend(keys.iter().map(|k| (*k).to_owned()));
        self
    }

    /// Add a pinned element between the filter input and the scrolling list
    /// (e.g. an inline control row or [`menu_separator`]).
    pub fn header(mut self, el: impl Into<El>) -> Self {
        self.headers.push(el.into());
        self
    }

    /// Add a pinned element below the scrolling list (e.g. a loading indicator).
    pub fn footer(mut self, el: impl Into<El>) -> Self {
        self.footers.push(el.into());
        self
    }

    /// Message shown when no rows are provided.
    pub fn empty(mut self, message: impl Into<String>) -> Self {
        let message = message.into();
        if !message.is_empty() {
            self.empty = Some(message);
        }
        self
    }

    /// Append a single row to the scrolling list.
    pub fn row(mut self, row: impl Into<El>) -> Self {
        self.rows.push(row.into());
        self
    }

    /// Append rows to the scrolling list (accepts [`MenuItem`] or [`El`]).
    pub fn rows<E: Into<El>>(mut self, rows: impl IntoIterator<Item = E>) -> Self {
        self.rows.extend(rows.into_iter().map(Into::into));
        self
    }

    /// Finish building into an [`El`].
    pub fn into_el(self) -> El {
        let mut keys: Vec<&str> = FILTER_BASE_KEYS.to_vec();
        for extra in &self.extra_keys {
            if !keys.contains(&extra.as_str()) {
                keys.push(extra.as_str());
            }
        }
        let is_empty = self.rows.is_empty();
        menu_frame(self.anchor, self.close_action)
            .id(self.menu_id)
            .w(self.width)
            .gap(2.)
            .child(
                div().flex_none().px(8.).py(6.).text_sm().child(
                    text_input(self.filter_id, self.placeholder).max_lines(1).intercept(&keys),
                ),
            )
            .children(self.headers)
            .when(is_empty, |d| {
                d.when_some(self.empty, |d, msg| {
                    d.child(
                        div()
                            .flex_none()
                            .px(8.)
                            .py(6.)
                            .text_xs()
                            .text_color("text-muted")
                            .child(msg),
                    )
                })
            })
            .when(!is_empty, |d| {
                d.child(
                    div()
                        .id(self.list_id)
                        .flex_col()
                        .max_h(self.max_height)
                        .scroll_y()
                        .children(self.rows),
                )
            })
            .children(self.footers)
    }
}

impl From<FilterMenuView> for El {
    fn from(view: FilterMenuView) -> Self {
        view.into_el()
    }
}

// ---- Dropdown triggers ------------------------------------------------------

/// Start building a dropdown trigger chip/button with [`MenuTrigger`].
pub fn menu_trigger(label: impl Into<String>) -> MenuTrigger {
    MenuTrigger::new(label)
}

/// A button/chip that opens a dropdown menu overlay.
///
/// Defaults to a compact borderless toolbar chip (`text_xs`, lights up on
/// hover/open, trailing chevron). Call [`.bordered()`](Self::bordered) for an
/// input-like select field (as used in Settings / Themes).
#[derive(Clone, Debug)]
pub struct MenuTrigger {
    label: String,
    icon_name: Option<String>,
    suffix: Option<String>,
    color: Option<String>,
    font_family: Option<String>,
    open: bool,
    bordered: bool,
    compact: bool,
    chevron: bool,
    tooltip: Option<String>,
    action: Option<String>,
    menu: Option<El>,
}

impl MenuTrigger {
    /// Create a dropdown trigger with `label`.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            icon_name: None,
            suffix: None,
            color: None,
            font_family: None,
            open: false,
            bordered: false,
            compact: false,
            chevron: true,
            tooltip: None,
            action: None,
            menu: None,
        }
    }

    /// Leading icon (14px, colored with the trigger's color).
    pub fn icon(mut self, name: impl Into<String>) -> Self {
        self.icon_name = Some(name.into());
        self
    }

    /// Non-truncating suffix drawn directly after the label (e.g. `"· High"`).
    pub fn suffix(mut self, suffix: impl Into<String>) -> Self {
        let suffix = suffix.into();
        if !suffix.is_empty() {
            self.suffix = Some(suffix);
        }
        self
    }

    /// Text and icon color token (defaults to `"text-muted"`, or `"text"` when bordered).
    pub fn color(mut self, token: impl Into<String>) -> Self {
        self.color = Some(token.into());
        self
    }

    /// Font family for the label (e.g. a font picker trigger).
    pub fn font_family(mut self, family: impl Into<String>) -> Self {
        let family = family.into();
        if !family.is_empty() {
            self.font_family = Some(family);
        }
        self
    }

    /// Whether the trigger's menu is currently open (highlights the trigger and
    /// mounts any attached `.menu(...)`).
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    /// Use an input-like bordered select-field appearance (`surface` background,
    /// 1px border that highlights in `"accent"` when open, `text_sm`).
    pub fn bordered(mut self) -> Self {
        self.bordered = true;
        self
    }

    /// Use tighter padding and a smaller chevron (for compact header toolbars).
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    /// Show or hide the trailing `chevron-down` icon (shown by default).
    pub fn chevron(mut self, show: bool) -> Self {
        self.chevron = show;
        self
    }

    /// Tooltip shown on hover.
    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.tooltip = Some(text);
        }
        self
    }

    /// Action emitted when the trigger is clicked.
    pub fn on_click(mut self, action: impl Into<String>) -> Self {
        self.action = Some(action.into());
        self
    }

    /// Attach the floating menu element to draw while [`Self::open`] is `true`.
    pub fn menu(mut self, menu: impl Into<El>) -> Self {
        self.menu = Some(menu.into());
        self
    }

    /// Attach an optional floating menu element (lazily built only when open;
    /// implies [`Self::open`]`(true)` when `Some`).
    pub fn menu_opt(mut self, menu: Option<impl Into<El>>) -> Self {
        if let Some(menu) = menu {
            self.open = true;
            self.menu = Some(menu.into());
        }
        self
    }

    /// Finish building into an [`El`].
    pub fn into_el(self) -> El {
        let text_color = self
            .color
            .clone()
            .unwrap_or_else(|| if self.bordered { "text" } else { "text-muted" }.into());
        let mut el = div().flex_row().items_center().min_w_0();
        if self.bordered {
            el = el
                .gap(8.)
                .px(10.)
                .py(4.)
                .rounded(CONTROL_RADIUS)
                .bg("surface")
                .border_1()
                .border_color(if self.open { "accent" } else { "border" })
                .text_sm()
                .text_color(text_color.clone())
                .hover(|s| s.bg("surface-hover"));
        } else if self.compact {
            el = el
                .gap(2.)
                .px(5.)
                .py(1.)
                .rounded(BADGE_RADIUS)
                .text_xs()
                .text_color(text_color.clone())
                .when(self.open, |d| d.bg("surface-hover").text_color("text"))
                .hover(|s| s.bg("surface-hover").text_color("text"));
        } else {
            el = el
                .gap(6.)
                .px(8.)
                .py(4.)
                .rounded(MENU_ITEM_RADIUS)
                .text_xs()
                .text_color(text_color.clone())
                .when(self.open, |d| d.bg("surface-hover"))
                .hover(|s| s.bg("surface-hover"));
        }

        el = el.when_some(self.tooltip, El::tooltip).when_some(self.action, El::on_click);

        if let Some(name) = self.icon_name {
            let icon_color = match &self.color {
                Some(c) => c.as_str(),
                None if self.bordered => "text-muted",
                None => text_color.as_str(),
            };
            el = el.child(icon(&name).size(14.).text_color(icon_color).flex_none());
        }

        if !self.label.is_empty() {
            let mut label_el = text(self.label).nowrap().truncate().min_w_0();
            if self.bordered {
                label_el = label_el.flex_1();
            }
            if let Some(family) = self.font_family {
                label_el = label_el.font_family(family);
            }
            el = el.child(label_el);
        }

        if let Some(suffix) = self.suffix {
            el = el.child(text(suffix).nowrap().flex_none().when(!self.bordered, |d| d.ml(-2.)));
        }

        if self.chevron {
            let chev_size = if self.compact { 10. } else { 12. };
            let chev_color = if self.bordered { "text-muted" } else { "text-faint" };
            el = el.child(icon("chevron-down").size(chev_size).text_color(chev_color).flex_none());
        }

        if self.open
            && let Some(menu) = self.menu
        {
            el = el.child(menu);
        }

        el
    }
}

impl From<MenuTrigger> for El {
    fn from(trigger: MenuTrigger) -> Self {
        trigger.into_el()
    }
}

// ---- Common controls --------------------------------------------------------

/// The pill of [`switch`] alone, with no click: for a row that takes the
/// click itself (as [`toggle`] does).
pub fn switch_pill(on: bool) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .w(28.)
        .h(16.)
        .p(2.)
        .rounded_full()
        .bg(if on { "accent" } else { "border-strong" })
        .when(on, Styled::justify_end)
        .when(!on, Styled::justify_start)
        .child(div().size(12.).rounded_full().bg("app-bg"))
}

/// A compact pill toggle switch without a label.
pub fn switch(on: bool, action: impl Into<String>) -> El {
    switch_pill(on).on_click(action)
}

/// A labeled toggle switch row: clicking anywhere on the row emits `action`.
pub fn toggle(label: impl Into<String>, on: bool, action: impl Into<String>) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .on_click(action)
        .child(switch_pill(on))
        .child(text(label.into()).text_sm().text_color("text"))
}

/// A small semibold section header (`text_xs`, `"text-faint"`).
pub fn section_heading(label: impl Into<String>) -> El {
    section_heading_highlighted(label, false)
}

/// A [`section_heading`] that lights up in `"accent"` when `highlighted` is true
/// (e.g. when Settings search jumps to it).
pub fn section_heading_highlighted(label: impl Into<String>, highlighted: bool) -> El {
    text(label.into()).text_xs().semibold().text_color(if highlighted {
        "accent"
    } else {
        "text-faint"
    })
}

/// Start building a selectable option chip with [`Chip`].
pub fn chip(label: impl Into<String>) -> Chip {
    Chip::new(label)
}

/// A selectable bordered choice chip (accent-tinted when selected).
#[derive(Clone, Debug)]
pub struct Chip {
    label: String,
    icon_name: Option<String>,
    selected: bool,
    dimmed: bool,
    tooltip: Option<String>,
    action: Option<String>,
}

impl Chip {
    /// Create a choice chip with `label`.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            icon_name: None,
            selected: false,
            dimmed: false,
            tooltip: None,
            action: None,
        }
    }

    /// Optional leading icon (13px).
    pub fn icon(mut self, name: impl Into<String>) -> Self {
        self.icon_name = Some(name.into());
        self
    }

    /// Whether this choice is currently selected.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Visually de-emphasize the chip while unselected (e.g. an inherited or
    /// disabled-provider option).
    pub fn dimmed(mut self, dimmed: bool) -> Self {
        self.dimmed = dimmed;
        self
    }

    /// Tooltip shown on hover.
    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.tooltip = Some(text);
        }
        self
    }

    /// Action emitted when clicked.
    pub fn on_click(mut self, action: impl Into<String>) -> Self {
        self.action = Some(action.into());
        self
    }

    /// Finish building into an [`El`].
    pub fn into_el(self) -> El {
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(10.)
            .py(5.)
            .rounded(CONTROL_RADIUS)
            .border_1()
            .text_sm()
            .border_color(if self.selected { "accent" } else { "border" })
            .when(self.selected, |d| d.bg("accent-soft").text_color("text"))
            .when(!self.selected, |d| d.text_color("text-muted"))
            .when(self.dimmed && !self.selected, |d| d.opacity(0.65))
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .when_some(self.tooltip, El::tooltip)
            .when_some(self.action, El::on_click)
            .when_some(self.icon_name, |d, g| {
                d.child(icon(&g).size(13.).flex_none().text_color(if self.selected {
                    "accent"
                } else {
                    "text-faint"
                }))
            })
            .child(text(self.label).nowrap())
    }
}

impl From<Chip> for El {
    fn from(chip: Chip) -> Self {
        chip.into_el()
    }
}

/// Start building a compact status/metadata badge with [`Badge`].
pub fn badge(label: impl Into<String>) -> Badge {
    Badge::new(label)
}

/// A compact status or metadata badge (`text_xs`, [`BADGE_RADIUS`]).
#[derive(Clone, Debug)]
pub struct Badge {
    label: String,
    icon_name: Option<String>,
    color: String,
    bg: String,
    tooltip: Option<String>,
    action: Option<String>,
}

impl Badge {
    /// Create a badge with `label`.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            icon_name: None,
            color: "text-muted".into(),
            bg: "surface-raised".into(),
            tooltip: None,
            action: None,
        }
    }

    /// Leading icon (11px).
    pub fn icon(mut self, name: impl Into<String>) -> Self {
        self.icon_name = Some(name.into());
        self
    }

    /// Text and icon color token (default `"text-muted"`).
    pub fn color(mut self, token: impl Into<String>) -> Self {
        self.color = token.into();
        self
    }

    /// Background color token (default `"surface-raised"`).
    pub fn bg(mut self, token: impl Into<String>) -> Self {
        self.bg = token.into();
        self
    }

    /// Tooltip shown on hover.
    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.tooltip = Some(text);
        }
        self
    }

    /// Make the badge clickable.
    pub fn on_click(mut self, action: impl Into<String>) -> Self {
        self.action = Some(action.into());
        self
    }

    /// Finish building into an [`El`].
    pub fn into_el(self) -> El {
        let clickable = self.action.is_some();
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(4.)
            .px(6.)
            .py(2.)
            .rounded(BADGE_RADIUS)
            .bg(self.bg)
            .when(clickable, |d| d.hover(|s| s.bg("surface-hover")))
            .text_xs()
            .text_color(self.color)
            .when_some(self.tooltip, El::tooltip)
            .when_some(self.action, El::on_click)
            .when_some(self.icon_name, |d, g| d.child(icon(&g).size(11.).flex_none()))
            .child(text(self.label).nowrap())
    }
}

impl From<Badge> for El {
    fn from(badge: Badge) -> Self {
        badge.into_el()
    }
}

/// Start building an empty-state placeholder with [`EmptyState`].
pub fn empty_state(title: impl Into<String>) -> EmptyState {
    EmptyState::new(title)
}

/// A centered empty-state message with optional icon, description, and action buttons.
#[derive(Clone, Debug)]
pub struct EmptyState {
    title: String,
    icon_name: Option<String>,
    description: Option<String>,
    selectable: bool,
    actions: Vec<El>,
}

impl EmptyState {
    /// Create an empty state with `title`.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            icon_name: None,
            description: None,
            selectable: false,
            actions: Vec::new(),
        }
    }

    /// Optional icon shown above the message (24px, `"text-faint"`).
    pub fn icon(mut self, name: impl Into<String>) -> Self {
        self.icon_name = Some(name.into());
        self
    }

    /// Secondary explanation underneath the title.
    pub fn description(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.description = Some(text);
        }
        self
    }

    /// Make the title text selectable (useful for error messages or commands
    /// the user may want to copy).
    pub fn selectable(mut self) -> Self {
        self.selectable = true;
        self
    }

    /// Append an action button or control underneath the message.
    pub fn action(mut self, el: impl Into<El>) -> Self {
        self.actions.push(el.into());
        self
    }

    /// Finish building into an [`El`].
    pub fn into_el(self) -> El {
        let title_el = if self.selectable {
            sel_text(self.title).text_center()
        } else {
            text(self.title).text_center()
        };
        div()
            .flex_1()
            .flex_col()
            .items_center()
            .gap(10.)
            .pt(32.)
            .px(16.)
            .text_color("text-faint")
            .when_some(self.icon_name, |d, g| d.child(icon(&g).size(24.).text_color("text-faint")))
            .child(title_el)
            .when_some(self.description, |d, desc| {
                d.child(text(desc).text_xs().text_color("text-muted").text_center())
            })
            .children(self.actions)
    }
}

impl From<EmptyState> for El {
    fn from(empty: EmptyState) -> Self {
        empty.into_el()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EventKind, NodeKind, Style};

    #[test]
    fn filter_menu_open_navigation_filter_and_close() {
        let mut menu = FilterMenu::new();
        assert!(!menu.is_open());

        // Open at index 3: sets ids, clears query, requests scroll to 3 and focus.
        let scroll = menu.open_state("composer-model:t1", 3);
        assert_eq!(scroll, 3);
        assert!(menu.is_open());
        assert!(menu.is_open_for("composer-model:t1"));
        assert!(!menu.is_open_for("composer-model:t2"));
        assert_eq!(menu.filter_id(), "composer-model:t1");
        assert_eq!(menu.list_id(), "composer-model:t1:list");
        assert_eq!(menu.menu_id(), "composer-model:t1:menu");
        assert_eq!(menu.query(), "");
        assert_eq!(menu.picked(), 3);
        assert!(!menu.moved());
        assert!(menu.focus_pending);

        // Clearing the input on open (same empty text) must NOT reset `picked` or `moved`.
        assert_eq!(menu.input_changed_state("composer-model:t1", ""), (true, None));
        assert_eq!(menu.picked(), 3);
        assert!(!menu.moved());

        // Unrelated input id is ignored.
        assert_eq!(menu.input_changed_state("other", "abc"), (false, None));
        assert_eq!(menu.key_state("other", "down", 5), (FilterAction::Ignored, None));

        // Down clamps at count - 1 and scrolls.
        assert_eq!(
            menu.key_state("composer-model:t1", "down", 5),
            (FilterAction::Moved(4), Some(4))
        );
        assert!(menu.moved());
        assert_eq!(
            menu.key_state("composer-model:t1", "down", 5),
            (FilterAction::Moved(4), Some(4))
        );

        // Up saturates at 0 and scrolls.
        assert_eq!(menu.key_state("composer-model:t1", "up", 5), (FilterAction::Moved(3), Some(3)));

        // Extra key returns Extra without moving or scrolling.
        assert_eq!(menu.key_state("composer-model:t1", "right", 5), (FilterAction::Extra, None));
        assert_eq!(menu.picked(), 3);

        // Enter submits current index; Enter on empty list returns SubmitEmpty.
        assert_eq!(
            menu.key_state("composer-model:t1", "enter", 5),
            (FilterAction::Submit(3), None)
        );
        assert_eq!(
            menu.key_state("composer-model:t1", "enter", 2),
            (FilterAction::Submit(1), None)
        );
        assert_eq!(
            menu.key_state("composer-model:t1", "enter", 0),
            (FilterAction::SubmitEmpty, None)
        );

        // Typing a query resets picked to 0 and scrolls to 0.
        assert_eq!(menu.input_changed_state("composer-model:t1", "son"), (true, Some(0)));
        assert_eq!(menu.query(), "son");
        assert_eq!(menu.picked(), 0);

        // Escape signals Close.
        assert_eq!(menu.key_state("composer-model:t1", "escape", 5), (FilterAction::Close, None));

        menu.close();
        assert!(!menu.is_open());
        assert_eq!(menu.query(), "");
        assert_eq!(menu.picked(), 0);
        assert!(!menu.moved());
    }

    #[test]
    fn filter_menu_sync_items_respects_unmoved_and_clamps() {
        let mut menu = FilterMenu::new();
        assert_eq!(menu.sync_items_state(5, Some(2)), None);

        // Open before async refresh arrives: unmoved + empty query lets refresh target current row.
        menu.open_state("wt:t1", 0);
        assert_eq!(menu.sync_items_state(10, Some(4)), Some(4));
        assert_eq!(menu.picked(), 4);

        // Once user moves, async refresh keeps their position (clamped to new len).
        menu.key_state("wt:t1", "down", 10);
        assert_eq!(menu.picked(), 5);
        assert_eq!(menu.sync_items_state(10, Some(1)), Some(5));
        assert_eq!(menu.picked(), 5);

        // List shrinks below picked -> clamps and scrolls.
        assert_eq!(menu.sync_items_state(3, Some(1)), Some(2));
        assert_eq!(menu.picked(), 2);

        // Empty list clamps safely to 0 without emitting a scroll request.
        assert_eq!(menu.sync_items_state(0, Some(1)), None);
        assert_eq!(menu.picked(), 0);

        // Navigating on an empty list emits no scroll request.
        assert_eq!(menu.key_state("wt:t1", "down", 0), (FilterAction::Moved(0), None));
        assert_eq!(menu.key_state("wt:t1", "up", 0), (FilterAction::Moved(0), None));

        // Pressing up from an out-of-range picked clamps into the new list.
        menu.open_state("wt:t1", 10);
        assert_eq!(menu.key_state("wt:t1", "up", 4), (FilterAction::Moved(2), Some(2)));
    }

    #[test]
    fn filter_menu_view_pins_input_outside_scroll_box() {
        let mut menu = FilterMenu::new();
        menu.open_state("proj:t1", 0);
        let el = menu
            .view_ref(OverlayAnchor::AboveLeft, "close-menu", "Find a project…")
            .width(360.)
            .max_height(300.)
            .extra_keys(&["left", "right"])
            .rows([menu_item("alpha").icon("folder").selected(true).on_click("pick:0")])
            .into_el();
        let nodes = el.into_nodes();
        let root = nodes.last().expect("root overlay node");
        assert!(matches!(root.kind, NodeKind::Overlay(OverlayAnchor::AboveLeft)));
        assert_eq!(root.id.as_deref(), Some("proj:t1:menu"));
        assert!(
            root.on.iter().any(|h| h.event == EventKind::ClickOutside && h.action == "close-menu")
        );

        // Find the text input and scroll_y list container; verify input is NOT inside the scroll box.
        let scroll_ix = nodes
            .iter()
            .position(|n| n.id.as_deref() == Some("proj:t1:list"))
            .expect("scrolling list node");
        let input_ix = nodes
            .iter()
            .position(|n| matches!(&n.kind, NodeKind::TextInput(spec) if spec.id == "proj:t1"))
            .expect("filter input node");
        assert!(nodes[scroll_ix].style.iter().any(|s| matches!(s, Style::ScrollY)));
        assert!(!nodes[scroll_ix].children.contains(&(input_ix as u32)));
        if let NodeKind::TextInput(spec) = &nodes[input_ix].kind {
            assert_eq!(spec.intercept, ["up", "down", "enter", "escape", "left", "right"]);
        }
    }

    #[test]
    fn menu_item_uses_trailing_checkmark_and_flex_none() {
        let el: El = menu_item("Main checkout")
            .icon("folder")
            .detail("main")
            .selected(true)
            .highlighted(true)
            .on_click("pick:1")
            .into();
        let nodes = el.into_nodes();
        let root = nodes.last().expect("row root");
        assert!(
            root.style.iter().any(|s| matches!(s, Style::Shrink(v) if *v == 0.)),
            "menu row must be flex_none"
        );
        // Trailing child should be the check icon.
        let last_child = &nodes[*root.children.last().expect("children") as usize];
        assert!(matches!(&last_child.kind, NodeKind::Icon(name) if name == "check"));
        // Leading child should be the folder icon.
        let first_child = &nodes[root.children[0] as usize];
        assert!(matches!(&first_child.kind, NodeKind::Icon(name) if name == "folder"));
    }

    #[test]
    fn menu_frame_uses_10px_radius_and_anchor_offset() {
        let above = menu_frame(OverlayAnchor::AboveLeft, "close").into_nodes();
        let above_root = above.last().unwrap();
        assert!(above_root.style.iter().any(|s| matches!(s, Style::Rounded(v) if *v == 10.)));
        assert!(above_root.style.iter().any(|s| matches!(s, Style::Mb(v) if *v == 6.)));

        let below = menu_frame(OverlayAnchor::BelowRight, "close").into_nodes();
        let below_root = below.last().unwrap();
        assert!(below_root.style.iter().any(|s| matches!(s, Style::Rounded(v) if *v == 10.)));
        assert!(below_root.style.iter().any(|s| matches!(s, Style::Mt(v) if *v == 4.)));
    }

    #[test]
    fn filter_menu_view_shows_empty_message_without_scroll_box() {
        let mut menu = FilterMenu::new();
        menu.open_state("lang:pane-1", 0);
        let nodes = menu
            .view_ref(OverlayAnchor::BelowRight, "close-lang", "Filter languages")
            .empty("No such language")
            .into_el()
            .into_nodes();
        assert!(nodes.iter().all(|n| n.id.as_deref() != Some("lang:pane-1:list")));
        assert!(
            nodes
                .iter()
                .any(|n| matches!(&n.kind, NodeKind::Text(t) if t.content == "No such language"))
        );
    }

    #[test]
    fn controls_build_valid_element_trees() {
        let trig = menu_trigger("Opus 5.5")
            .icon("claude")
            .suffix("· High")
            .open(true)
            .on_click("menu:model")
            .menu(menu_frame(OverlayAnchor::AboveLeft, "close"))
            .into_el()
            .into_nodes();
        assert!(trig.iter().any(|n| matches!(n.kind, NodeKind::Overlay(OverlayAnchor::AboveLeft))));

        let tog = toggle("Enabled", true, "toggle-it").into_nodes();
        assert!(
            tog.last()
                .unwrap()
                .on
                .iter()
                .any(|h| h.event == EventKind::Click && h.action == "toggle-it")
        );

        let ch = chip("High").selected(true).on_click("effort:high").into_el().into_nodes();
        assert!(ch.iter().any(|n| matches!(&n.kind, NodeKind::Text(t) if t.content == "High")));

        let bg = badge("process").icon("terminal").color("success").into_el().into_nodes();
        assert!(bg.iter().any(|n| matches!(&n.kind, NodeKind::Icon(i) if i == "terminal")));

        let emp = empty_state("Nothing here")
            .description("Open a folder to begin")
            .selectable()
            .into_el()
            .into_nodes();
        assert!(emp.iter().any(|n| matches!(&n.kind, NodeKind::Text(t) if t.selectable)));
    }

    #[test]
    fn menu_item_reserves_check_slot_when_selected_is_set() {
        let plain = menu_item("Split").hint("⌘D").into_el().into_nodes();
        let unchecked = menu_item("Tab 2").hint("⌘2").selected(false).into_el().into_nodes();
        let checked = menu_item("Tab 1").hint("⌘1").selected(true).into_el().into_nodes();

        // Plain row has label + hint (2 children); checkable rows have label + hint + check/spacer (3).
        assert_eq!(plain.last().unwrap().children.len(), 2);
        assert_eq!(unchecked.last().unwrap().children.len(), 3);
        assert_eq!(checked.last().unwrap().children.len(), 3);
        assert!(checked.iter().any(|n| matches!(&n.kind, NodeKind::Icon(i) if i == "check")));
        assert!(!unchecked.iter().any(|n| matches!(&n.kind, NodeKind::Icon(i) if i == "check")));
    }

    #[test]
    fn radius_scale_is_ordered_and_concentric() {
        assert_eq!(BADGE_RADIUS, 4.);
        assert_eq!(MENU_ITEM_RADIUS, 6.);
        assert_eq!(CONTROL_RADIUS, 8.);
        assert_eq!(CARD_RADIUS, 8.);
        assert_eq!(MENU_RADIUS, 10.);
        assert_eq!(MENU_RADIUS - 4., MENU_ITEM_RADIUS);
        assert_eq!(CONTROL_RADIUS - 2., MENU_ITEM_RADIUS);
    }
}
