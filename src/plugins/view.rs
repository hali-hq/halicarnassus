//! `PluginView`: a mounted panel or layout. Calls the plugin's `render`,
//! turns the returned nodes into GPUI elements, and routes events back.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, Anchor, CursorStyle, Div, ElementId,
    Entity, ExternalPaths, FocusHandle, Focusable, FollowMode, FontWeight, Hsla, InteractiveElement,
    IntoElement, KeyDownEvent, ListAlignment, ListState, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, StyledImage, Subscription, Window, anchored, deferred, div, img, list,
    point, prelude::FluentBuilder, px, relative,
};

use super::{
    inputs,
    registry::{self, RenderEpoch},
    runtime::t,
};
use crate::ui::{
    icons::Icon,
    markdown,
    selection::{SelCtx, Selection, SelectionState, SharedSelection},
    spinner, text_input, theme,
};

/// Rows of different lists get disjoint selection keys.
const LIST_KEY_STRIDE: usize = 1_000_000;

struct ListEntry {
    state: ListState,
    keys: Vec<String>,
    cache: HashMap<String, Rc<Vec<t::Node>>>,
    base: usize,
}

pub struct PluginView {
    pub plugin: String,
    pub surface: String,
    pub props: String,
    view_id: u64,
    nodes: Option<Rc<Vec<t::Node>>>,
    /// (render epoch, plugin generation) of `nodes`.
    rendered: Option<(u64, u64)>,
    error: Option<String>,
    lists: HashMap<String, ListEntry>,
    list_generation: u64,
    slots: HashMap<String, Entity<PluginView>>,
    selection: SharedSelection,
    focus_handle: FocusHandle,
    _observe: Subscription,
}

/// Text color inherited down the tree (icons don't inherit it on their own).
#[derive(Clone, Default)]
struct Inherited {
    color: Option<Hsla>,
    hover: Option<(SharedString, Hsla)>,
}

impl PluginView {
    pub fn new(plugin: String, surface: String, props: String, cx: &mut Context<Self>) -> Self {
        let view_id = {
            let registry = cx.default_global::<registry::PluginRegistry>();
            registry.next_view_id += 1;
            registry.next_view_id
        };
        PluginView {
            plugin,
            surface,
            props,
            view_id,
            nodes: None,
            rendered: None,
            error: None,
            lists: HashMap::new(),
            list_generation: 0,
            slots: HashMap::new(),
            selection: Rc::new(RefCell::new(SelectionState::default())),
            focus_handle: cx.focus_handle(),
            _observe: cx.observe_global::<RenderEpoch>(|_, cx| cx.notify()),
        }
    }

    fn info(&self) -> t::ViewInfo {
        t::ViewInfo {
            id: self.view_id,
            surface: self.surface.clone(),
            props: self.props.clone(),
        }
    }

    /// Re-render through the plugin if anything changed since last time.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let epoch = cx.try_global::<RenderEpoch>().map_or(0, |e| e.0);
        let generation = registry::generation(&self.plugin, cx);
        if self.rendered == Some((epoch, generation)) {
            return;
        }
        if std::env::var_os("HAL_TRACE_VIEWS").is_some() {
            eprintln!("[view] {}/{} render epoch={epoch} gen={generation}", self.plugin, self.surface);
        }
        if self.rendered.is_some_and(|(_, g)| g != generation) {
            // A new build of the plugin: rows may render differently now.
            self.list_generation += 1;
            for entry in self.lists.values_mut() {
                entry.cache.clear();
                let count = entry.keys.len();
                entry.state.splice(0..count, count);
            }
        }
        self.rendered = Some((epoch, generation));
        let info = self.info();
        match registry::call(&self.plugin, cx, |p, s| p.call_render(s, &info)) {
            Ok(nodes) if !nodes.is_empty() => {
                self.nodes = Some(Rc::new(nodes));
                self.error = None;
            }
            Ok(_) => self.nodes = None,
            Err(err) => self.error = Some(err),
        }
    }

    fn fire(&mut self, event: t::UiEvent, cx: &mut Context<Self>) {
        let info = self.info();
        registry::dispatch(&self.plugin, Some(&info), event, cx);
    }

    // ---- Building elements -------------------------------------------------------

    fn build(
        &mut self,
        nodes: &Rc<Vec<t::Node>>,
        ix: usize,
        sel: &mut SelCtx,
        inherited: &Inherited,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node = &nodes[ix];
        let mut inherited = inherited.clone();
        if let Some(color) = node.style.iter().rev().find_map(|s| match s {
            t::Style::TextColor(c) => Some(resolve_color(c)),
            _ => None,
        }) {
            inherited.color = Some(color);
        }

        match &node.kind {
            t::NodeKind::Icon(name) => return self.build_icon(node, ix, name, &inherited, cx),
            t::NodeKind::Overlay(anchor) => {
                return self.build_overlay(nodes, ix, *anchor, sel, &inherited, window, cx);
            }
            _ => {}
        }

        let mut el = self.base(node, ix, &mut inherited, cx);
        match &node.kind {
            t::NodeKind::Container => {
                for &child in &node.children {
                    el = el.child(self.build(nodes, child as usize, sel, &inherited, window, cx));
                }
            }
            t::NodeKind::Text(spec) => {
                el = if spec.selectable {
                    el.child(sel.text(spec.content.clone()))
                } else {
                    el.child(SharedString::from(spec.content.clone()))
                };
            }
            t::NodeKind::Markdown(source) => {
                let id = format!("md-{}-{ix}", self.view_id);
                el = el.child(markdown::render(id, source, sel));
            }
            t::NodeKind::Image(path) => {
                let fit = if node.style.iter().any(|s| matches!(s, t::Style::ObjectCover)) {
                    gpui::ObjectFit::Cover
                } else {
                    gpui::ObjectFit::Contain
                };
                el = el.child(img(std::path::PathBuf::from(path)).size_full().object_fit(fit));
            }
            t::NodeKind::Spinner => {
                el = el.child(spinner(("spin", ix)));
            }
            t::NodeKind::TextInput(spec) => {
                let info = self.info();
                let input = inputs::get_or_create(&self.plugin, spec, &info, cx);
                let max_h = spec.max_lines.max(1) as f32 * 21. + 4.;
                el = el.child(
                    div()
                        .id(SharedString::from(format!("input-scroll-{}", spec.id)))
                        .w_full()
                        .max_h(px(max_h))
                        .overflow_y_scroll()
                        .child(input),
                );
            }
            t::NodeKind::List(spec) => {
                let state = self.sync_list(spec);
                let list_id = spec.id.clone();
                el = el.child(
                    list(
                        state,
                        cx.processor(move |this, row: usize, window, cx| {
                            this.render_row(&list_id, row, window, cx)
                        }),
                    )
                    .size_full(),
                );
            }
            t::NodeKind::Slot(spec) => {
                el = el.child(self.build_slot(spec, cx));
            }
            t::NodeKind::Terminal(spec) => {
                el = el.child(crate::ui::terminal::element(&self.plugin, spec, window, cx));
            }
            t::NodeKind::Icon(_) | t::NodeKind::Overlay(_) => unreachable!(),
        }
        el.into_any_element()
    }

    /// A box with the node's styles, hover styles and event handlers.
    fn base(
        &mut self,
        node: &t::Node,
        ix: usize,
        inherited: &mut Inherited,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = match &node.id {
            Some(id) => ElementId::Name(id.clone().into()),
            None => ElementId::Integer(ix as u64),
        };
        let mut el = div().id(id);
        // Slots, lists and terminals fill the box they're put in (overridable by styles):
        // a mounted panel, a virtual list or a terminal has no natural size of its own.
        if matches!(node.kind, t::NodeKind::Slot(_) | t::NodeKind::List(_) | t::NodeKind::Terminal(_)) {
            el = el.size_full().flex().flex_col();
        }
        let mut el = apply_styles(el, &node.style);
        for style in &node.style {
            match style {
                t::Style::ScrollY => el = el.overflow_y_scroll(),
                t::Style::ScrollX => el = el.overflow_x_scroll(),
                t::Style::WindowDrag => {
                    el = el.on_mouse_down(MouseButton::Left, |event, window, _| {
                        if event.click_count == 2 {
                            window.titlebar_double_click();
                        } else {
                            window.start_window_move();
                        }
                    })
                }
                _ => {}
            }
        }
        if !node.hover.is_empty() {
            let hover = node.hover.clone();
            if let Some(color) = hover.iter().rev().find_map(|s| match s {
                t::Style::TextColor(c) => Some(resolve_color(c)),
                _ => None,
            }) {
                let group: SharedString = format!("hover-{}-{ix}", self.view_id).into();
                el = el.group(group.clone());
                inherited.hover = Some((group, color));
            }
            el = el.hover(move |s| apply_styles(s, &hover));
        }
        if let Some(text) = &node.tooltip {
            let text: SharedString = text.clone().into();
            el = el.tooltip(move |_, cx| cx.new(|_| Tooltip(text.clone())).into());
        }
        for handler in &node.on {
            let action = handler.action.clone();
            el = match handler.event {
                t::EventKind::Click => el
                    // Keep the press from starting a window drag or a text selection.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.fire(t::UiEvent::Action(action.clone()), cx)
                    })),
                t::EventKind::RightClick => el.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.fire(t::UiEvent::Action(action.clone()), cx)
                    }),
                ),
                t::EventKind::ClickOutside => el.on_mouse_down_out(cx.listener(
                    move |this, _: &MouseDownEvent, _, cx| {
                        this.fire(t::UiEvent::Action(action.clone()), cx)
                    },
                )),
                t::EventKind::DropFiles => el
                    .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(theme::accent_soft()))
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                        let paths = paths
                            .paths()
                            .iter()
                            .map(|p| p.display().to_string())
                            .collect();
                        this.fire(t::UiEvent::FilesDropped((action.clone(), paths)), cx)
                    })),
                t::EventKind::Hover => el.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    let edge = if *hovered { "in" } else { "out" };
                    this.fire(t::UiEvent::Action(format!("{action}:{edge}")), cx)
                })),
            };
        }
        el
    }

    fn build_icon(
        &mut self,
        node: &t::Node,
        ix: usize,
        name: &str,
        inherited: &Inherited,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut svg = Icon::from_name(name).unwrap_or(Icon::Tool).svg().size_4();
        if let Some(color) = inherited.color {
            svg = svg.text_color(color);
        }
        if let Some((group, color)) = inherited.hover.clone() {
            svg = svg.group_hover(group, move |s| s.text_color(color));
        }
        let svg = apply_styles(svg, &node.style);
        if node.on.is_empty() && node.tooltip.is_none() && node.hover.is_empty() {
            return svg.into_any_element();
        }
        // Interactive icon: give it a box for the handlers.
        let bare = t::Node {
            kind: t::NodeKind::Container,
            id: node.id.clone(),
            style: Vec::new(),
            hover: node.hover.clone(),
            children: Vec::new(),
            on: node.on.clone(),
            tooltip: node.tooltip.clone(),
        };
        let mut inherited = inherited.clone();
        self.base(&bare, ix, &mut inherited, cx)
            .child(svg)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn build_overlay(
        &mut self,
        nodes: &Rc<Vec<t::Node>>,
        ix: usize,
        anchor: t::OverlayAnchor,
        sel: &mut SelCtx,
        inherited: &Inherited,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node = &nodes[ix];
        // The floating box gets the node's styles; `click-outside` handlers
        // become a backdrop so the click doesn't also hit what's below.
        let outside: Vec<String> = node
            .on
            .iter()
            .filter(|h| h.event == t::EventKind::ClickOutside)
            .map(|h| h.action.clone())
            .collect();
        let floating = t::Node {
            on: node
                .on
                .iter()
                .filter(|h| h.event != t::EventKind::ClickOutside)
                .cloned()
                .collect(),
            ..node.clone()
        };
        let mut inner_inherited = inherited.clone();
        let mut content = self
            .base(&floating, ix, &mut inner_inherited, cx)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        for &child in &node.children {
            content = content.child(self.build(nodes, child as usize, sel, &inner_inherited, window, cx));
        }
        let corner = match anchor {
            t::OverlayAnchor::BelowLeft => Anchor::TopLeft,
            t::OverlayAnchor::BelowRight => Anchor::TopRight,
            t::OverlayAnchor::AboveLeft => Anchor::BottomLeft,
            t::OverlayAnchor::AboveRight => Anchor::BottomRight,
        };
        let mut anchor_box = div().absolute().size_0();
        anchor_box = match anchor {
            t::OverlayAnchor::BelowLeft => anchor_box.top_full().left_0(),
            t::OverlayAnchor::BelowRight => anchor_box.top_full().right_0(),
            t::OverlayAnchor::AboveLeft => anchor_box.bottom_full().left_0(),
            t::OverlayAnchor::AboveRight => anchor_box.bottom_full().right_0(),
        };
        let backdrop = (!outside.is_empty()).then(|| {
            let viewport = window.viewport_size();
            deferred(
                anchored()
                    .position_mode(gpui::AnchoredPositionMode::Window)
                    .position(point(px(0.), px(0.)))
                    .child(
                        div()
                            .id(SharedString::from(format!("backdrop-{}-{ix}", self.view_id)))
                            .w(viewport.width)
                            .h(viewport.height)
                            .occlude()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                    for action in &outside {
                                        this.fire(t::UiEvent::Action(action.clone()), cx);
                                    }
                                }),
                            ),
                    ),
            )
            .priority(1)
        });
        anchor_box
            .children(backdrop)
            .child(
                deferred(
                    anchored()
                        .anchor(corner)
                        .snap_to_window_with_margin(px(8.))
                        .child(content),
                )
                .priority(2),
            )
            .into_any_element()
    }

    fn build_slot(&mut self, spec: &t::SlotSpec, cx: &mut Context<Self>) -> AnyElement {
        let chosen = cx
            .global::<super::config::UiConfig>()
            .regions
            .get(&spec.region)
            .cloned()
            .filter(|p| registry::has_surface(p, cx));
        let Some(panel) = chosen.or_else(|| spec.fallback.clone()) else {
            return div().into_any_element();
        };
        if !registry::has_surface(&panel, cx) {
            return missing_panel(&panel);
        }
        let Some((plugin, surface)) = registry::split_qualified(&panel) else {
            return missing_panel(&panel);
        };
        let key = format!("{}|{panel}|{}", spec.region, spec.props);
        let view = self
            .slots
            .entry(key)
            .or_insert_with(|| {
                let (plugin, surface, props) =
                    (plugin.to_owned(), surface.to_owned(), spec.props.clone());
                cx.new(|cx| PluginView::new(plugin, surface, props, cx))
            })
            .clone();
        div().size_full().child(view).into_any_element()
    }

    // ---- Lists -------------------------------------------------------------------

    /// Bring a list's rows in line with the latest keys, re-measuring only rows
    /// whose keys changed.
    fn sync_list(&mut self, spec: &t::ListSpec) -> ListState {
        let next_base = (self.lists.len() + 1) * LIST_KEY_STRIDE;
        let entry = self.lists.entry(spec.id.clone()).or_insert_with(|| {
            let state = ListState::new(0, ListAlignment::Top, px(800.));
            if spec.follow_tail {
                state.set_follow_mode(FollowMode::Tail);
            }
            ListEntry {
                state,
                keys: Vec::new(),
                cache: HashMap::new(),
                base: next_base,
            }
        });
        let (old, new) = (&entry.keys, &spec.items);
        if old != new {
            let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
            let max_suffix = old.len().min(new.len()) - prefix;
            let suffix = old
                .iter()
                .rev()
                .zip(new.iter().rev())
                .take(max_suffix)
                .take_while(|(a, b)| a == b)
                .count();
            entry
                .state
                .splice(prefix..old.len() - suffix, new.len() - prefix - suffix);
            let keep: std::collections::HashSet<&String> = new.iter().collect();
            entry.cache.retain(|k, _| keep.contains(k));
            entry.keys = new.clone();
        }
        entry.state.clone()
    }

    fn render_row(
        &mut self,
        list_id: &str,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entry) = self.lists.get(list_id) else {
            return div().into_any_element();
        };
        let Some(key) = entry.keys.get(row).cloned() else {
            return div().into_any_element();
        };
        let base = entry.base;
        let nodes = match entry.cache.get(&key) {
            Some(nodes) => nodes.clone(),
            None => {
                let info = self.info();
                let list = list_id.to_owned();
                let result =
                    registry::call(&self.plugin, cx, |p, s| p.call_render_item(s, &info, &list, &key));
                match result {
                    Ok(nodes) if !nodes.is_empty() => {
                        let nodes = Rc::new(nodes);
                        if let Some(entry) = self.lists.get_mut(list_id) {
                            entry.cache.insert(key, nodes.clone());
                        }
                        nodes
                    }
                    Ok(_) => return div().into_any_element(),
                    Err(err) => return error_box(&err, None, cx),
                }
            }
        };
        let mut sel = SelCtx::new(self.selection.clone(), base + row + 1);
        let root = nodes.len() - 1;
        self.build(&nodes, root, &mut sel, &Inherited::default(), window, cx)
    }

    // ---- Selection & keys ------------------------------------------------------------

    fn selection_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mut state = self.selection.borrow_mut();
        let Some(at) = state.hit(event.position) else {
            let had = state.selection.take().is_some();
            drop(state);
            if had {
                cx.notify();
            }
            return;
        };
        let selection = match event.click_count {
            2 => state.word_at(at),
            n if n >= 3 => state.block_at(at),
            _ if event.modifiers.shift && state.selection.is_some() => {
                let mut s = state.selection.unwrap();
                s.head = at;
                s
            }
            _ => Selection { anchor: at, head: at },
        };
        state.selection = Some(selection);
        state.dragging = true;
        drop(state);
        // Take focus so ⌘C reaches us (typing hands focus back to the input).
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn selection_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mut state = self.selection.borrow_mut();
        if !state.dragging || event.pressed_button != Some(MouseButton::Left) {
            state.dragging = false;
            return;
        }
        if let Some(at) = state.nearest(event.position)
            && let Some(selection) = state.selection.as_mut()
            && selection.head != at
        {
            selection.head = at;
            drop(state);
            cx.notify();
        }
    }

    fn selection_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.selection.borrow_mut().dragging = false;
    }

    fn copy_selection(&mut self, _: &text_input::Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.selection.borrow().selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Typing while the view has focus (after selecting text) goes to the
    /// input the user last typed in.
    fn redirect_typing(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.is_focused(window) {
            return;
        }
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform || keystroke.modifiers.control || keystroke.modifiers.function {
            return;
        }
        let Some(text) = keystroke.key_char.clone() else {
            return;
        };
        if let Some(input) = inputs::focus_last(cx) {
            input.update(cx, |input, cx| input.insert(&text, window, cx));
            cx.stop_propagation();
        }
    }

}

impl Focusable for PluginView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PluginView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        self.selection.borrow_mut().begin_frame();
        let content = match (&self.error, self.nodes.clone()) {
            (Some(err), _) => error_box(err, Some(self.plugin.clone()), cx),
            (None, Some(nodes)) => {
                let mut sel = SelCtx::new(self.selection.clone(), 0);
                self.build(&nodes, nodes.len() - 1, &mut sel, &Inherited::default(), window, cx)
            }
            (None, None) => div().into_any_element(),
        };
        div()
            .key_context("PluginView")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::copy_selection))
            .on_key_down(cx.listener(Self::redirect_typing))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::selection_mouse_down))
            .on_mouse_move(cx.listener(Self::selection_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::selection_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::selection_mouse_up))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(content)
    }
}

// ---- Styles -------------------------------------------------------------------------

pub fn resolve_color(color: &t::Color) -> Hsla {
    match color {
        t::Color::Token(name) => theme::token(name).unwrap_or_else(theme::text),
        t::Color::Rgba(value) => gpui::rgba(*value).into(),
        t::Color::Faded((name, opacity)) => theme::token(name)
            .unwrap_or_else(theme::text)
            .opacity(opacity.clamp(0., 1.)),
    }
}

fn length(l: &t::Length) -> gpui::Length {
    match l {
        t::Length::Px(v) => px(*v).into(),
        t::Length::Fraction(f) => relative(*f).into(),
        t::Length::Auto => gpui::Length::Auto,
    }
}

fn apply_styles<E: Styled>(mut e: E, styles: &[t::Style]) -> E {
    use t::Style as S;
    for style in styles {
        e = match style {
            S::FlexRow => e.flex().flex_row(),
            S::FlexCol => e.flex().flex_col(),
            S::FlexWrap => e.flex_wrap(),
            S::Grow(n) => {
                let st = e.style();
                st.flex_grow = Some(*n);
                st.flex_shrink = Some(1.);
                st.flex_basis = Some(relative(0.).into());
                e
            }
            S::Shrink(n) => {
                e.style().flex_shrink = Some(*n);
                e
            }
            S::Gap(v) => e.gap(px(*v)),
            S::Items(a) => match a {
                t::Align::Start => e.items_start(),
                t::Align::Center => e.items_center(),
                t::Align::End => e.items_end(),
                t::Align::Stretch => e.items_stretch(),
                t::Align::Baseline => e.items_baseline(),
            },
            S::Justify(j) => match j {
                t::Justify::Start => e.justify_start(),
                t::Justify::Center => e.justify_center(),
                t::Justify::End => e.justify_end(),
                t::Justify::Between => e.justify_between(),
                t::Justify::Around => e.justify_around(),
            },
            S::SelfAlign(a) => match a {
                t::Align::Start => e.self_start(),
                t::Align::Center => e.self_center(),
                t::Align::End => e.self_end(),
                t::Align::Stretch => e.self_stretch(),
                t::Align::Baseline => e.self_baseline(),
            },
            S::W(l) => e.w(length(l)),
            S::H(l) => e.h(length(l)),
            S::MinW(l) => e.min_w(length(l)),
            S::MinH(l) => e.min_h(length(l)),
            S::MaxW(l) => e.max_w(length(l)),
            S::MaxH(l) => e.max_h(length(l)),
            S::P(v) => e.p(px(*v)),
            S::Px(v) => e.px(px(*v)),
            S::Py(v) => e.py(px(*v)),
            S::Pt(v) => e.pt(px(*v)),
            S::Pr(v) => e.pr(px(*v)),
            S::Pb(v) => e.pb(px(*v)),
            S::Pl(v) => e.pl(px(*v)),
            S::M(v) => e.m(px(*v)),
            S::Mx(v) => e.mx(px(*v)),
            S::My(v) => e.my(px(*v)),
            S::Mt(v) => e.mt(px(*v)),
            S::Mr(v) => e.mr(px(*v)),
            S::Mb(v) => e.mb(px(*v)),
            S::Ml(v) => e.ml(px(*v)),
            S::Absolute => e.absolute(),
            S::Relative => e.relative(),
            S::Top(v) => e.top(px(*v)),
            S::Right(v) => e.right(px(*v)),
            S::Bottom(v) => e.bottom(px(*v)),
            S::Left(v) => e.left(px(*v)),
            S::Inset(v) => e.inset(px(*v)),
            S::OverflowHidden => e.overflow_hidden(),
            S::ScrollY | S::ScrollX | S::WindowDrag | S::ObjectCover => e,
            S::Bg(c) => e.bg(resolve_color(c)),
            S::Border(v) => {
                let w: gpui::AbsoluteLength = px(*v).into();
                let st = e.style();
                st.border_widths.top = Some(w);
                st.border_widths.right = Some(w);
                st.border_widths.bottom = Some(w);
                st.border_widths.left = Some(w);
                e
            }
            S::BorderT(v) => {
                e.style().border_widths.top = Some(px(*v).into());
                e
            }
            S::BorderR(v) => {
                e.style().border_widths.right = Some(px(*v).into());
                e
            }
            S::BorderB(v) => {
                e.style().border_widths.bottom = Some(px(*v).into());
                e
            }
            S::BorderL(v) => {
                e.style().border_widths.left = Some(px(*v).into());
                e
            }
            S::BorderColor(c) => e.border_color(resolve_color(c)),
            S::Rounded(v) => e.rounded(px(*v)),
            S::Shadow => e.shadow_lg(),
            S::Opacity(o) => e.opacity(*o),
            S::TextColor(c) => e.text_color(resolve_color(c)),
            S::TextSize(v) => e.text_size(px(*v)),
            S::FontWeight(w) => e.font_weight(match w {
                t::Weight::Light => FontWeight::LIGHT,
                t::Weight::Normal => FontWeight::NORMAL,
                t::Weight::Medium => FontWeight::MEDIUM,
                t::Weight::Semibold => FontWeight::SEMIBOLD,
                t::Weight::Bold => FontWeight::BOLD,
            }),
            S::Mono => e.font_family(theme::MONO_FONT),
            S::Italic => e.italic(),
            S::LineHeight(m) => e.line_height(relative(*m)),
            S::Truncate => e.truncate(),
            S::TextCenter => e.text_center(),
            S::TextRight => e.text_right(),
            S::Nowrap => e.whitespace_nowrap(),
            S::Underline => e.underline(),
            S::Strikethrough => e.line_through(),
            S::Cursor(c) => {
                e.style().mouse_cursor = Some(match c {
                    t::CursorStyle::Arrow => CursorStyle::Arrow,
                    t::CursorStyle::Pointer => CursorStyle::PointingHand,
                    t::CursorStyle::Text => CursorStyle::IBeam,
                    t::CursorStyle::ResizeCol => CursorStyle::ResizeColumn,
                    t::CursorStyle::ResizeRow => CursorStyle::ResizeRow,
                });
                e
            }
        };
    }
    e
}

// ---- Small native pieces --------------------------------------------------------------

struct Tooltip(SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme::surface_raised())
            .border_1()
            .border_color(theme::border_strong())
            .text_xs()
            .text_color(theme::text())
            .child(self.0.clone())
    }
}

fn missing_panel(panel: &str) -> AnyElement {
    div()
        .p_3()
        .text_xs()
        .text_color(theme::text_faint())
        .child(format!("“{panel}” isn't available"))
        .into_any_element()
}

/// Shown in place of a plugin's view when it crashed.
pub fn error_box(err: &str, plugin: Option<String>, cx: &mut App) -> AnyElement {
    let _ = cx;
    div()
        .m_3()
        .p_3()
        .rounded_lg()
        .bg(theme::danger_soft())
        .border_1()
        .border_color(theme::danger().opacity(0.4))
        .flex()
        .flex_col()
        .gap_2()
        .text_sm()
        .text_color(theme::text())
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::danger())
                .child(match &plugin {
                    Some(p) => format!("{p} stopped working"),
                    None => "This row failed to render".into(),
                }),
        )
        .child(
            div()
                .font_family(theme::MONO_FONT)
                .text_xs()
                .text_color(theme::text_muted())
                .child(err.to_owned()),
        )
        .when_some(plugin, |d, plugin| {
            d.child(
                div()
                    .id("reload-crashed")
                    .self_start()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme::surface_raised())
                    .border_1()
                    .border_color(theme::border_strong())
                    .text_xs()
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::surface_hover()))
                    .child("Reload plugin")
                    .on_click(move |_, _, cx| super::manager::reload_by_id(&plugin, cx)),
            )
        })
        .into_any_element()
}
