//! The element builder: a GPUI/Tailwind-flavored way to describe views.
//!
//! Sizes are in pixels unless a method says otherwise. Colors are theme
//! tokens (`"accent"`, `"text-muted"`, …) or `rgba(0xRRGGBBAA)`.
//!
//! Theme tokens: app-bg, sidebar-bg, surface, surface-raised, surface-hover,
//! code-bg, user-bubble, border, border-strong, divider (between a split's
//! panes), text, text-muted, text-faint,
//! accent, accent-hover, accent-soft, selection, success, danger, danger-soft,
//! warning, warning-soft, info, series-1 … series-8, diff-add-bg, diff-del-bg,
//! ansi-0 … ansi-15 (terminal colors: black … white, then bright), syntax-comment,
//! syntax-keyword, syntax-operator, syntax-string, syntax-number, syntax-constant,
//! syntax-function, syntax-type, syntax-tag, syntax-attribute, syntax-variable (code).
//!
//! Icons: plus, arrow-up, arrow-left, stop, folder, folder-open, chevron-right,
//! chevron-down, terminal, file, pencil, search, globe, check, x, sparkle,
//! copy, list, bot, shield, message, tool, alert, paperclip, slash, trash,
//! help, info, puzzle, layout, refresh, command, sidebar, columns, rows, grip,
//! fork, code, archive, unarchive, pin, sliders, palette, git-branch, git-merge, panel-right,
//! details (a panel with lines of text), circle, circle-dashed,
//! circle-dashed-dot (a faint dashed ring around a dot: subthreads working), circle-half,
//! circle-check, circle-x (statuses), maximize, image, bell, bell-off,
//! external-link (a box with an arrow out: open in the browser), monitor (a
//! screen: this device, `remote::this_device_mark`), key (a stored secret). `glow` is a
//! soft round light that fades out to its edge, for behind things: tint it
//! with `text_color` (e.g. `faded("accent", 0.3)`). And `halicarnassus`, the
//! app icon, drawn in its own colors (`text_color` doesn't tint it). Plugins add
//! their own as `"<plugin id>/<name>"` with [`register_icon`].

use crate::{
    Align, Axis, Color, CursorStyle, EventKind, FileViewSpec, Halo, Handler, InputSpec, Justify,
    Length, LinearGradient, ListSpec, Node, NodeKind, OverlayAnchor, SlotSpec, SplitSpec, Style,
    TerminalSpec, TextSpec, Weight,
};

/// An element: one node of a view, with its children.
#[derive(Clone, Debug)]
pub struct El {
    kind: NodeKind,
    id: Option<String>,
    style: Vec<Style>,
    hover: Vec<Style>,
    children: Vec<El>,
    on: Vec<Handler>,
    tooltip: Option<String>,
}

impl El {
    fn new(kind: NodeKind) -> Self {
        El {
            kind,
            id: None,
            style: Vec::new(),
            hover: Vec::new(),
            children: Vec::new(),
            on: Vec::new(),
            tooltip: None,
        }
    }

    /// Flatten into the wire format (children first, root last).
    pub fn into_nodes(self) -> Vec<Node> {
        let mut out = Vec::new();
        self.push_into(&mut out);
        out
    }

    fn push_into(self, out: &mut Vec<Node>) -> u32 {
        let children = self.children.into_iter().map(|child| child.push_into(out)).collect();
        out.push(Node {
            kind: self.kind,
            id: self.id,
            style: self.style,
            hover: self.hover,
            children,
            on: self.on,
            tooltip: self.tooltip,
        });
        (out.len() - 1) as u32
    }

    // ---- Structure ----------------------------------------------------------

    /// Add a child: an element, or a string as [`text`].
    pub fn child(mut self, child: impl Into<El>) -> Self {
        self.children.push(child.into());
        self
    }

    /// Add children in order (elements or strings).
    pub fn children<E: Into<El>>(mut self, children: impl IntoIterator<Item = E>) -> Self {
        self.children.extend(children.into_iter().map(Into::into));
        self
    }

    /// Stable identity; needed for scrolling and hover styles to persist.
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// On a [`split`]: a title per child, for the mobile app, which shows a
    /// split as tabs on a narrow phone. The Mac's window doesn't draw them.
    /// Does nothing on other elements.
    pub fn pane_titles<S: Into<String>>(mut self, titles: impl IntoIterator<Item = S>) -> Self {
        if let NodeKind::Split(spec) = &mut self.kind {
            spec.titles = titles.into_iter().map(Into::into).collect();
        }
        self
    }

    /// On a [`list`]: tell the plugin the lowest row the user sees
    /// (`host-event::list-seen`). Nothing on other nodes.
    pub fn report_seen(mut self) -> Self {
        if let NodeKind::List(spec) = &mut self.kind {
            spec.report_seen = true;
        }
        self
    }

    /// Text shown when the pointer rests on this element.
    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    /// Apply `f` only if `condition` holds: `.when(selected, |e| e.bg("selection"))`.
    pub fn when(self, condition: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if condition { f(self) } else { self }
    }

    /// Apply `f` with the value only if there is one.
    pub fn when_some<T>(self, value: Option<T>, f: impl FnOnce(Self, T) -> Self) -> Self {
        match value {
            Some(value) => f(self, value),
            None => self,
        }
    }

    /// Styles applied while the pointer is over this element.
    pub fn hover(mut self, f: impl FnOnce(HoverStyle) -> HoverStyle) -> Self {
        self.hover.extend(f(HoverStyle(Vec::new())).0);
        self
    }

    // ---- Events ---------------------------------------------------------------

    fn on(mut self, event: EventKind, action: impl Into<String>) -> Self {
        self.on.push(Handler { event, action: action.into() });
        self
    }

    /// What a click with ⌘ held does, instead of [`El::on_click`]'s action
    /// (e.g. open in a new pane).
    pub fn on_cmd_click(self, action: impl Into<String>) -> Self {
        self.on(EventKind::CmdClick, action)
    }

    /// Clicking sends `UiEvent::Action(action)`. Also sets the pointer cursor.
    pub fn on_click(self, action: impl Into<String>) -> Self {
        self.on(EventKind::Click, action).cursor_pointer()
    }

    /// On a [`markdown`](crate::markdown) element: links the app doesn't
    /// open itself (not web pages, `thread:` or `file:`) come back as
    /// `UiEvent::Action` with `action` and then the URL, and are drawn as
    /// chips. Open the ones you don't handle with `host::open_url`.
    pub fn on_link(self, action: impl Into<String>) -> Self {
        self.on(EventKind::Link, action)
    }
    /// A mouse press outside this element sends `UiEvent::Action(action)`
    /// (closing menus and popovers; see [`overlay`]).
    pub fn on_click_outside(self, action: impl Into<String>) -> Self {
        self.on(EventKind::ClickOutside, action)
    }
    /// A right click sends `UiEvent::Action(action)` (e.g. a context menu).
    pub fn on_right_click(self, action: impl Into<String>) -> Self {
        self.on(EventKind::RightClick, action)
    }
    /// A middle-button click (the wheel) sends `UiEvent::Action(action)`:
    /// closing a tab, as browsers do.
    pub fn on_middle_click(self, action: impl Into<String>) -> Self {
        self.on(EventKind::MiddleClick, action)
    }
    /// Files dropped from Finder: you get `UiEvent::FilesDropped((action, paths))`.
    pub fn on_drop(self, action: impl Into<String>) -> Self {
        self.on(EventKind::DropFiles, action)
    }
    /// Pointer enters/leaves: you get `"<action>:in"` / `"<action>:out"`.
    pub fn on_hover(self, action: impl Into<String>) -> Self {
        self.on(EventKind::Hover, action)
    }

    /// Let the user drag this element onto your [`El::drop_target`]s; they get
    /// `payload`. A [`El::tooltip`] labels the drag preview.
    pub fn draggable(self, payload: impl Into<String>) -> Self {
        self.on(EventKind::Drag, payload)
    }
    /// Accept your [`El::draggable`]s: you get `UiEvent::Dropped(DropInfo)`
    /// with this `action`, the payload, and the edge it landed on. The host
    /// tints the target while hovering, as for a file drop.
    /// For items of a list you reorder (rows, tabs), `host::list_drops` makes
    /// it a line before or after the item instead. Nested targets: the
    /// smallest under the pointer that takes the drag gets it.
    pub fn drop_target(self, action: impl Into<String>) -> Self {
        self.on(EventKind::Drop, action)
    }
    /// Let the user drag this reference (see [`crate::Ref`]) onto any
    /// plugin's [`El::reference_drop_target`], e.g. a thread onto a pane.
    /// A [`El::tooltip`] labels the drag.
    pub fn draggable_reference(self, reference: impl Into<String>) -> Self {
        self.on(EventKind::DragReference, reference)
    }
    /// Accept references dragged from any plugin: you get
    /// `UiEvent::ReferenceDropped(DropInfo)` with this `action`, the reference
    /// as `payload`, and the edge it landed on.
    pub fn reference_drop_target(self, action: impl Into<String>) -> Self {
        self.on(EventKind::DropReference, action)
    }

    /// Drag an item offered via `host::set_mentionables` into the composer.
    /// Pass the registered source kind and the item's token.
    pub fn draggable_mention(self, kind: &str, token: &str) -> Self {
        self.draggable_reference(format!("mention:{kind}:{token}"))
    }

    /// Accept mention references from any plugin. `UiEvent::ReferenceDropped`
    /// carries `mention:<kind>:<token>` and the supplied action.
    pub fn mention_drop_target(self, action: impl Into<String>) -> Self {
        self.reference_drop_target(format!("\0mention:{}", action.into()))
    }

    // ---- Input-only options ---------------------------------------------------

    /// For [`text_input`]: keystrokes to receive as `UiEvent::InputKey`.
    pub fn intercept(mut self, keys: &[&str]) -> Self {
        if let NodeKind::TextInput(spec) = &mut self.kind {
            spec.intercept = keys.iter().map(|k| (*k).to_owned()).collect();
        }
        self
    }

    /// For [`split`]: the smallest a child can be dragged to (px).
    pub fn min_size(mut self, px: f32) -> Self {
        if let NodeKind::Split(spec) = &mut self.kind {
            spec.min_size = px;
        }
        self
    }

    /// For [`text_input`]: grow to this many lines before scrolling.
    pub fn max_lines(mut self, lines: u32) -> Self {
        if let NodeKind::TextInput(spec) = &mut self.kind {
            spec.max_lines = lines;
        }
        self
    }

    // ---- Terminal-only options ------------------------------------------------

    /// For [`terminal`] and [`file_view`]: font size in px (default: the
    /// app's mono size).
    pub fn terminal_font_size(mut self, px: f32) -> Self {
        match &mut self.kind {
            NodeKind::Terminal(spec) => spec.font_size = Some(px),
            NodeKind::FileView(spec) => spec.font_size = Some(px),
            _ => {}
        }
        self
    }

    // ---- File-view-only options -----------------------------------------------

    /// For [`file_view`]: show or hide the line-number gutter (shown by default).
    pub fn line_numbers(mut self, show: bool) -> Self {
        if let NodeKind::FileView(spec) = &mut self.kind {
            spec.line_numbers = show;
        }
        self
    }
}

impl Styled for El {
    fn push_style(&mut self, style: Style) {
        self.style.push(style);
    }
}

/// Collects styles for [`El::hover`].
pub struct HoverStyle(Vec<Style>);

impl Styled for HoverStyle {
    fn push_style(&mut self, style: Style) {
        self.0.push(style);
    }
}

impl From<&str> for El {
    fn from(s: &str) -> Self {
        text(s)
    }
}

impl From<String> for El {
    fn from(s: String) -> Self {
        text(s)
    }
}

impl From<&String> for El {
    fn from(s: &String) -> Self {
        text(s.clone())
    }
}

// ---- Constructors ---------------------------------------------------------------

/// A box (flex container once you add `flex_row`/`flex_col`).
pub fn div() -> El {
    El::new(NodeKind::Container)
}

/// Plain text, styled by inherited text styles. The user can select and
/// copy it, unless it's inside something pressed or dragged (a `click`,
/// `right-click`, `drag`… handler): a button's label isn't selectable.
pub fn text(content: impl Into<String>) -> El {
    El::new(NodeKind::Text(TextSpec { content: content.into(), selectable: false }))
}

/// Text the user can select and copy, even inside a button or a row that
/// takes clicks (plain [`text`] is selectable everywhere else).
pub fn sel_text(content: impl Into<String>) -> El {
    El::new(NodeKind::Text(TextSpec { content: content.into(), selectable: true }))
}

/// Markdown rendered natively (selectable, with code blocks and links).
pub fn markdown(source: impl Into<String>) -> El {
    El::new(NodeKind::Markdown(source.into()))
}

/// Markdown written for the web (a GitHub comment, a README): as
/// [`markdown`], with its HTML drawn and `http(s)` pictures downloaded and
/// shown. Keep agent text in [`markdown`], where `Vec<T>` stays text.
pub fn web_markdown(source: impl Into<String>) -> El {
    El::new(NodeKind::WebMarkdown(source.into()))
}

/// A built-in icon (see the module docs), or one a plugin registered
/// ([`register_icon`]). Size it with `size(..)`, color it with
/// `text_color(..)`; defaults to 16px in the current text color.
pub fn icon(name: &str) -> El {
    El::new(NodeKind::Icon(name.into()))
}

/// Give an icon of your own the name `name` (a-z, 0-9 and `-`), in `init`
/// only. `svg` is a whole SVG document of at most 32 KB, drawn like the
/// built-in icons: black on a 24×24 `viewBox`, tinted by the theme. Returns
/// its full name, `"<your id>/<name>"`, for [`icon`], `.settings(..)`,
/// menus or `ProviderInfo.icon`; an `Err` says why it was refused (that
/// name then draws the generic icon). Each build starts with none.
pub fn register_icon(name: &str, svg: &str) -> Result<String, String> {
    crate::host::register_icon(name, svg)
}

/// An image file on disk, or `"vector:<name>"` for a vector scene you set
/// (see [`vector`](crate::vector())).
pub fn image(path: impl Into<String>) -> El {
    El::new(NodeKind::Image(path.into()))
}

/// A file displayed at full resolution while the element is on screen.
/// Changing the path or removing the element releases its image cache.
pub fn scoped_image(path: &str) -> El {
    image(format!("scoped-image:{path}"))
}

/// A small square center crop of a file's first frame, decoded off the UI
/// thread. Intended for gallery thumbnails up to 64 points on a 2× display.
pub fn thumbnail(path: &str) -> El {
    image(format!("thumbnail:{path}"))
}

/// A slider at `stop`, as wide as its box allows: the host draws it if
/// you've registered `prefix` with `host::sliders` (in `init`, e.g.
/// `host::sliders(&[("idle".into(), 8)])` for stops 0 to 7). Moving it sends
/// `UiEvent::Action("<prefix>:<stop>")`; render the new stop back. Clicks,
/// drags, arrows, Page Up/Down, Home and End move it.
pub fn slider(prefix: &str, stop: u32) -> El {
    div().w_full().h(20.).on_click(crate::action(prefix, stop))
}

/// The pulsing activity dot.
pub fn spinner() -> El {
    El::new(NodeKind::Spinner)
}

/// The native multi-line editor. `id` must be unique within your plugin and
/// stable across renders; its text lives in the host (you get
/// `UiEvent::InputChanged`/`InputSubmit`, and set it with `host::set_input_text`).
pub fn text_input(id: impl Into<String>, placeholder: impl Into<String>) -> El {
    El::new(NodeKind::TextInput(InputSpec {
        id: id.into(),
        placeholder: placeholder.into(),
        intercept: Vec::new(),
        max_lines: 12,
    }))
}

/// The right padding a row in a scrolling list or box needs, so what's at
/// its right end (a time, a shortcut, hover actions) clears the scrollbar
/// the host draws over that edge while the pointer is on it (13 px), with
/// room to spare.
pub const SCROLLBAR_GUTTER: f32 = 16.;

/// A virtualized list. Each key becomes a row rendered by
/// [`crate::Plugin::render_item`] and cached by key — change a row's key to
/// re-render it.
pub fn list(id: impl Into<String>, items: Vec<String>, follow_tail: bool) -> El {
    El::new(NodeKind::List(ListSpec { id: id.into(), items, follow_tail, report_seen: false }))
}

/// Mount what a reference names (see [`crate::Ref`]): `panel:<plugin>/<panel>`
/// mounts that panel, any other kind the panel that shows it. `slot_id` names
/// this slot within your view (keep it stable: it's how [`crate::host::views`]
/// tells your slots apart). `props` is JSON (see [`crate::props`]).
pub fn mount(
    reference: impl Into<String>,
    slot_id: impl Into<String>,
    props: impl Into<String>,
) -> El {
    El::new(NodeKind::Slot(SlotSpec {
        show: reference.into(),
        id: slot_id.into(),
        props: props.into(),
    }))
}

/// The old way to mount a panel, kept so older plugins build: `panel`
/// (`"<plugin-id>/<panel>"`) in a slot named `slot_id`. Regions are gone, so
/// it's [`mount`] with `panel:<panel>`; use that.
#[deprecated(note = "use `mount(\"panel:<plugin-id>/<panel>\", slot_id, props)` instead")]
pub fn slot(slot_id: &str, panel: Option<&str>, props: impl Into<String>) -> El {
    mount(panel.map(|p| format!("panel:{p}")).unwrap_or_default(), slot_id, props)
}

/// A live terminal on one of your processes spawned with a `pty` (needs the
/// "process" capability). The host emulates it (colors, cursor, scrollback,
/// selection), sends it keystrokes and paste once the user clicks it, and
/// resizes the PTY to fit. It fills the box it's put in, and its screen
/// survives hot reloads.
pub fn terminal(process_id: impl Into<String>) -> El {
    El::new(NodeKind::Terminal(TerminalSpec { process: process_id.into(), font_size: None }))
}

/// A read-only view of a text file you opened with `host::file_open` (needs
/// the "read-files" capability). The host reads and draws only the lines on
/// screen, so a file of any size scrolls smoothly; it handles the wheel, its
/// scrollbar and the arrow/page keys, and ⌘C copies the clicked line. Scroll
/// it from code with `host::file_view_scroll`. It fills the box it's put in.
pub fn file_view(handle: u32) -> El {
    El::new(NodeKind::FileView(FileViewSpec { file: handle, line_numbers: true, font_size: None }))
}

/// Children side by side (`Axis::Horizontal`) or stacked (`Axis::Vertical`)
/// with draggable dividers between them. `sizes` are shares per child.
/// While the user drags, the host resizes live; on release you get
/// `UiEvent::SplitResized((id, sizes))`: store them and pass them back here.
/// Nest splits for any arrangement. Fills its box by default.
pub fn split(id: impl Into<String>, axis: Axis, sizes: Vec<f32>) -> El {
    El::new(NodeKind::Split(SplitSpec {
        id: id.into(),
        axis,
        sizes,
        min_size: 80.,
        titles: Vec::new(),
    }))
}

/// Children float above everything (menus, popovers), anchored to the
/// element this is a child of. Styles apply to the floating box. Give it
/// `on_click_outside(close)`: a press outside it, or Esc, then closes it.
pub fn overlay(anchor: OverlayAnchor) -> El {
    El::new(NodeKind::Overlay(anchor))
}

/// A small text button. Add `.on_click(..)`.
pub fn button(label: impl Into<String>) -> El {
    div()
        .px(10.)
        .py(4.)
        .rounded(crate::ui::CONTROL_RADIUS)
        .text_sm()
        .medium()
        .bg("surface-raised")
        .border_1()
        .border_color("border-strong")
        .text_color("text")
        .hover(|s| s.bg("surface-hover"))
        .child(text(label))
}

/// The accent-colored primary button.
pub fn primary_button(label: impl Into<String>) -> El {
    div()
        .px(10.)
        .py(4.)
        .rounded(crate::ui::CONTROL_RADIUS)
        .text_sm()
        .medium()
        .bg("accent")
        .text_color("app-bg")
        .hover(|s| s.bg("accent-hover"))
        .child(text(label))
}

/// A borderless button that lights up on hover.
pub fn ghost_button(label: impl Into<String>) -> El {
    div()
        .px(8.)
        .py(4.)
        .rounded(crate::ui::CONTROL_RADIUS)
        .text_sm()
        .text_color("text-muted")
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .child(text(label))
}

impl crate::EntryStatus {
    /// The reserved completion label from the host. Adding a new status kind
    /// instead would prevent already compiled catalog plugins from loading.
    pub fn asked(&self) -> bool {
        self.kind == crate::StatusKind::Done && self.label == "Asked you"
    }

    /// The theme token for the mark and its label.
    pub fn color(&self) -> &'static str {
        if self.asked() { "series-6" } else { status_color(self.kind) }
    }
}

/// A catalog entry's status (`CatalogEntry::status`) as a small static mark:
/// blue dotted circle while working (a faint one round a blue dot while only
/// subthreads work), amber shield/question when waiting on
/// the user, purple bot for background subagents, muted terminal for
/// background shell commands, green circled check when done, else a dot in
/// [`status_color`]. Its label is the tooltip; put the label beside it
/// yourself where there's room.
pub fn status_mark(status: &crate::EntryStatus) -> El {
    let mark = match status.kind {
        crate::StatusKind::Working => icon("circle-dashed").size(12.5).text_color("info"),
        crate::StatusKind::SubthreadsWorking => {
            icon("circle-dashed-dot").size(12.5).text_color("info")
        }
        crate::StatusKind::Attention => icon("shield").size(12.).text_color("warning"),
        crate::StatusKind::Question => icon("help").size(12.).text_color("warning"),
        crate::StatusKind::Decision => icon("alert").size(12.).text_color("warning"),
        crate::StatusKind::Waiting => icon("bot").size(12.).text_color("series-3"),
        crate::StatusKind::Background => icon("terminal").size(11.5).text_color("text-muted"),
        crate::StatusKind::Done if status.asked() => {
            icon("message").size(12.).text_color(status.color())
        }
        crate::StatusKind::Done => icon("circle-check").size(12.5).text_color("success"),
        crate::StatusKind::Failed | crate::StatusKind::Info => {
            div().size(7.).rounded_full().bg(status_color(status.kind))
        }
    };
    div()
        .flex_none()
        .size(14.)
        .flex_row()
        .items_center()
        .justify_center()
        .tooltip(status.label.clone())
        .child(mark)
}

/// The theme token for a kind of status: blue working, amber waiting for you,
/// purple waiting on subagents, muted background command, green done, red
/// failed, faint otherwise.
pub fn status_color(kind: crate::StatusKind) -> &'static str {
    match kind {
        crate::StatusKind::Working | crate::StatusKind::SubthreadsWorking => "info",
        crate::StatusKind::Attention
        | crate::StatusKind::Question
        | crate::StatusKind::Decision => "warning",
        crate::StatusKind::Waiting => "series-3",
        crate::StatusKind::Background => "text-muted",
        crate::StatusKind::Done => "success",
        crate::StatusKind::Failed => "danger",
        crate::StatusKind::Info => "text-faint",
    }
}

/// Count running background tasks split into `(subagents, commands)`.
pub fn count_background_tasks(tasks: &[crate::BackgroundTask]) -> (usize, usize) {
    let mut agents = 0;
    let mut commands = 0;
    for task in tasks.iter().filter(|t| t.background && t.status == "running") {
        if task.kind == "local_agent" || matches!(task.tool.as_deref(), Some("Agent" | "Task")) {
            agents += 1;
        } else {
            commands += 1;
        }
    }
    (agents, commands)
}

/// Active-turn thread status mark: static blue dotted circle.
pub fn thread_working_mark() -> El {
    status_mark(&crate::EntryStatus { kind: crate::StatusKind::Working, label: "Working".into() })
}

/// Needs-input thread status mark: amber question circle or permission shield.
pub fn thread_input_mark(question: bool) -> El {
    let (kind, label) = if question {
        (crate::StatusKind::Question, "Waiting for your answer")
    } else {
        (crate::StatusKind::Attention, "Waiting for permission")
    };
    status_mark(&crate::EntryStatus { kind, label: label.into() })
}

/// What a thread that needs input (`needs-input`) waits on the user for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputNeed {
    /// An `AskUserQuestion` card waits for an answer.
    Question,
    /// A tool permission approval waits.
    Permission,
    /// A queued message may have been delivered (`outgoing-unconfirmed`):
    /// the user sends it again or discards it, and the queue waits.
    Decision,
}

/// What `thread`, which needs input, waits for. `question`: its
/// `pending-question`. Reads the thread's queue only when it isn't a
/// question.
pub fn input_need(thread: &str, question: bool) -> InputNeed {
    if question {
        return InputNeed::Question;
    }
    let unconfirmed = crate::host::thread(thread)
        .is_some_and(|t| t.outbox.iter().any(|o| crate::host::outgoing_unconfirmed(thread, o.id)));
    if unconfirmed { InputNeed::Decision } else { InputNeed::Permission }
}

/// Needs-input thread status mark for what it waits on (see [`input_need`]):
/// [`thread_input_mark`]'s, or an amber alert for a message that may have
/// been delivered.
pub fn thread_need_mark(need: InputNeed) -> El {
    status_mark(&need_status(need))
}

/// The status (kind and label) for what a thread that needs input waits on,
/// as the host's catalog gives it for local threads.
pub fn need_status(need: InputNeed) -> crate::EntryStatus {
    let (kind, label) = match need {
        InputNeed::Question => (crate::StatusKind::Question, "Waiting for your answer"),
        InputNeed::Permission => (crate::StatusKind::Attention, "Waiting for permission"),
        InputNeed::Decision => (crate::StatusKind::Decision, "May have been delivered"),
    };
    crate::EntryStatus { kind, label: label.into() }
}

/// Idle thread whose live subthreads work: a faint blue ring round a dot.
pub fn thread_subthreads_working_mark(count: usize) -> El {
    status_mark(&subthreads_working_status(count))
}

/// The status for an idle thread with `count` live subthreads at work, as
/// the host's catalog gives it for local threads.
fn subthreads_working_status(count: usize) -> crate::EntryStatus {
    let label = if count == 1 {
        "1 subthread working".into()
    } else {
        format!("{count} subthreads working")
    };
    crate::EntryStatus { kind: crate::StatusKind::SubthreadsWorking, label }
}

/// The status for an idle thread whose live subthread waits on the user
/// for `need`, as the host's catalog gives it for local threads.
fn subthread_need_status(need: InputNeed) -> crate::EntryStatus {
    let label = match need {
        InputNeed::Question => "Subthread waiting for your answer",
        InputNeed::Permission => "Subthread waiting for permission",
        InputNeed::Decision => "Subthread may have been delivered",
    };
    crate::EntryStatus { kind: need_status(need).kind, label: label.into() }
}

/// What a thread's live descendants (subthreads, theirs, and so on) are
/// doing: see [`rollup_subthreads`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubthreadRollup {
    /// How many run a turn.
    pub working: usize,
    /// The most pressing wait among them: a question beats a permission
    /// prompt, which beats a message that may have been delivered.
    pub needs_input: Option<InputNeed>,
}

impl SubthreadRollup {
    /// The status for an idle thread with this rollup, as the host's
    /// catalog gives it: a waiting subthread beats working ones; none when
    /// they're all idle.
    pub fn status(&self) -> Option<crate::EntryStatus> {
        match (self.needs_input, self.working) {
            (Some(need), _) => Some(subthread_need_status(need)),
            (None, 0) => None,
            (None, working) => Some(subthreads_working_status(working)),
        }
    }

    /// [`Self::status`]'s mark.
    pub fn mark(&self) -> Option<El> {
        self.status().map(|s| status_mark(&s))
    }
}

impl From<crate::host::ThreadWait> for InputNeed {
    fn from(wait: crate::host::ThreadWait) -> Self {
        match wait {
            crate::host::ThreadWait::Question => InputNeed::Question,
            crate::host::ThreadWait::Permission => InputNeed::Permission,
            crate::host::ThreadWait::Decision => InputNeed::Decision,
        }
    }
}

impl crate::host::ThreadState {
    /// Its turn ended on a question still visible on this device.
    pub fn asked(&self) -> bool {
        self.status.as_ref().is_some_and(crate::EntryStatus::asked)
    }

    /// What it waits on the user for itself.
    pub fn need(&self) -> Option<InputNeed> {
        self.waiting.map(InputNeed::from)
    }

    /// What its live subthreads are doing, as [`rollup_subthreads`] gives it.
    pub fn rollup(&self) -> SubthreadRollup {
        SubthreadRollup {
            working: self.subthreads_working as usize,
            needs_input: self.subthreads_waiting.map(InputNeed::from),
        }
    }
}

/// What each of `ids` is doing (`host::thread-activity`), by id: the ones
/// the host knows (a paired computer's once it's fresh).
pub fn thread_activity<'a>(
    ids: impl IntoIterator<Item = &'a str>,
) -> std::collections::HashMap<String, crate::host::ThreadState> {
    let ids: Vec<String> = ids.into_iter().map(str::to_owned).collect();
    if ids.is_empty() {
        return std::collections::HashMap::new();
    }
    let states = crate::host::thread_activity(&ids);
    ids.into_iter().zip(states).filter_map(|(id, s)| Some((id, s?))).collect()
}

/// Every thread's [`SubthreadRollup`] by id, for the threads with busy
/// descendants only. A thread counts toward each of its ancestors (by
/// `parent` thread) once; a cycle in the links ends the walk. Reads a
/// thread's queue ([`input_need`]) only when it needs input and isn't
/// asking a question.
pub fn rollup_subthreads<'a>(
    threads: impl IntoIterator<Item = &'a crate::ThreadSummary>,
) -> std::collections::HashMap<String, SubthreadRollup> {
    rollup_subthreads_with(threads, |t| input_need(&t.id, t.pending_question))
}

/// [`rollup_subthreads`], asking `need` what a thread that needs input
/// waits for: a caller that already has its own answer (the palette's,
/// which tests stand in for).
pub fn rollup_subthreads_with<'a>(
    threads: impl IntoIterator<Item = &'a crate::ThreadSummary>,
    need: impl Fn(&crate::ThreadSummary) -> InputNeed,
) -> std::collections::HashMap<String, SubthreadRollup> {
    use std::collections::{HashMap, HashSet};
    fn parent_of(t: &crate::ThreadSummary) -> Option<&str> {
        match &t.parent {
            Some(crate::ThreadParent::Thread(p)) => Some(p),
            _ => None,
        }
    }
    let threads: Vec<_> = threads.into_iter().collect();
    let by_id: HashMap<&str, &crate::ThreadSummary> =
        threads.iter().map(|t| (t.id.as_str(), *t)).collect();
    let rank = |n: Option<InputNeed>| match n {
        None => 0,
        Some(InputNeed::Decision) => 1,
        Some(InputNeed::Permission) => 2,
        Some(InputNeed::Question) => 3,
    };
    let mut out: HashMap<String, SubthreadRollup> = HashMap::new();
    for t in &threads {
        let running = t.status == crate::ThreadStatus::Running;
        if !running && !t.needs_input {
            continue;
        }
        let waits = t.needs_input.then(|| need(t));
        let mut seen = HashSet::from([t.id.as_str()]);
        let mut next = parent_of(t);
        while let Some(up) = next.filter(|up| seen.insert(up)) {
            let acc = out.entry(up.to_owned()).or_default();
            acc.working += usize::from(running);
            if rank(waits) > rank(acc.needs_input) {
                acc.needs_input = waits;
            }
            next = by_id.get(up).copied().and_then(parent_of);
        }
    }
    out
}

/// A final question that still awaits a reply or dismissal.
pub fn thread_asked_mark() -> El {
    icon("message").size(12.).text_color("series-6").tooltip("Asked you a question")
}

/// Finished-unseen thread status mark: green circled check.
pub fn thread_done_mark() -> El {
    status_mark(&crate::EntryStatus { kind: crate::StatusKind::Done, label: "Finished".into() })
}

/// Quiet chip for idle threads waiting on running background subagents.
pub fn background_agent_chip(count: usize) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(3.)
        .h(16.)
        .px(4.)
        .rounded(crate::ui::BADGE_RADIUS)
        .bg(faded("series-3", 0.14))
        .border_1()
        .border_color("border-strong")
        .text_xs()
        .medium()
        .text_color("series-3")
        .tooltip(if count == 1 {
            "Waiting on 1 subagent".to_owned()
        } else {
            format!("Waiting on {count} subagents")
        })
        .child(icon("bot").size(10.5))
        .child(text(count.to_string()))
}

/// Quiet chip for idle threads with running background shell/monitor processes.
pub fn background_command_chip(count: usize) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(3.)
        .h(16.)
        .px(4.)
        .rounded(crate::ui::BADGE_RADIUS)
        .bg("surface-raised")
        .border_1()
        .border_color("border-strong")
        .text_xs()
        .medium()
        .text_color("text-muted")
        .tooltip(if count == 1 {
            "1 background process running".to_owned()
        } else {
            format!("{count} background processes running")
        })
        .child(icon("terminal").size(10.5))
        .child(text(count.to_string()))
}

/// A project's icon, `size` px square: its image (`Project::icon`, the one
/// the user picked or a logo in its repository), else its initials on a
/// color its name picks ([`project_initials`], [`project_color`]).
pub fn project_icon(name: &str, image_path: Option<&str>, size: f32) -> El {
    project_icon_with_initials(name, None, image_path, size)
}

/// Like [`project_icon`], with optional custom initials (`ProjectSettings::initials`).
/// Pass `image_path: None` when custom initials should take precedence over a
/// repository-detected logo (while keeping a user-picked image).
pub fn project_icon_with_initials(
    name: &str,
    initials: Option<&str>,
    image_path: Option<&str>,
    size: f32,
) -> El {
    let tile = div()
        .flex_none()
        .size(size)
        .rounded((size * 0.25).round())
        .overflow_hidden()
        .flex_row()
        .items_center()
        .justify_center();
    match image_path {
        Some(path) => tile.child(image(path).size(size)),
        None => {
            let color = project_color(name);
            let letters = initials
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_uppercase)
                .unwrap_or_else(|| project_initials(name));
            tile.bg(faded(color, 0.2))
                .text_color(color)
                .text_size((size * 0.46).round())
                .bold()
                .line_height(1.)
                .nowrap()
                .child(letters)
        }
    }
}

/// Effective image path for a project's icon, letting a user-picked image win,
/// then custom initials (no image), then a repository-detected logo.
pub fn project_icon_image<'a>(
    project: &'a crate::Project,
    custom_initials: Option<&str>,
) -> Option<&'a str> {
    if project.icon_picked {
        project.icon.as_deref()
    } else if custom_initials.is_some_and(|s| !s.trim().is_empty()) {
        None
    } else {
        project.icon.as_deref()
    }
}

/// Up to two letters for a project called `name`: the first letters of its
/// first two words ("web-app", "webApp" and "Web App" give "WA"), else the
/// first two of its one word ("halicarnassus" gives "HA"). Uppercase.
pub fn project_initials(name: &str) -> String {
    // Words: runs of letters and digits, also split where a lowercase
    // letter is followed by an uppercase one.
    let mut words: Vec<Vec<char>> = Vec::new();
    let mut prev: Option<char> = None;
    for c in name.chars() {
        if c.is_alphanumeric() {
            let new_word = prev.is_none_or(|p| !p.is_alphanumeric())
                || prev.is_some_and(|p| p.is_lowercase() && c.is_uppercase());
            match words.last_mut() {
                Some(word) if !new_word => word.push(c),
                _ => words.push(vec![c]),
            }
        }
        prev = Some(c);
    }
    let letters: String = match &words[..] {
        [] => return "?".into(),
        [one] => one.iter().take(2).collect(),
        [a, b, ..] => [a[0], b[0]].iter().collect(),
    };
    letters.to_uppercase()
}

/// The theme token a project called `name` is drawn in: one of the series
/// colors, always the same for a name. Not `series-8`, the themes' grey.
pub fn project_color(name: &str) -> &'static str {
    const SERIES: [&str; 7] =
        ["series-1", "series-2", "series-3", "series-4", "series-5", "series-6", "series-7"];
    // FNV-1a: stable across builds and platforms, unlike `DefaultHasher`.
    let mut hash =
        name.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    // Murmur3's finalizer: FNV's low bits barely change between short
    // names, so without it many land on the same color.
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x85eb_ca6b);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(0xc2b2_ae35);
    hash ^= hash >> 16;
    SERIES[hash as usize % SERIES.len()]
}

/// A square icon-only button.
pub fn icon_button(name: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .size(24.)
        .rounded(crate::ui::MENU_ITEM_RADIUS)
        .text_color("text-faint")
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .child(icon(name).size(14.))
}

// ---- Colors ---------------------------------------------------------------------

impl From<&str> for Color {
    fn from(token: &str) -> Self {
        Color::Token(token.into())
    }
}

impl From<String> for Color {
    fn from(token: String) -> Self {
        Color::Token(token)
    }
}

/// A literal 0xRRGGBBAA color.
pub fn rgba(value: u32) -> Color {
    Color::Rgba(value)
}

/// A theme token at an opacity (0–1), e.g. `faded("danger", 0.4)` for a soft
/// border that still follows the theme.
pub fn faded(token: &str, opacity: f32) -> Color {
    Color::Faded((token.into(), opacity))
}

// ---- Styling ------------------------------------------------------------------

/// Style methods shared by [`El`] and hover styles.
pub trait Styled: Sized {
    /// Add one style. The other methods call this; implement it to be [`Styled`].
    fn push_style(&mut self, style: Style);

    /// Add one style and return `self`, for styles without a method of their own.
    fn with(mut self, style: Style) -> Self {
        self.push_style(style);
        self
    }

    // Flex layout
    /// Lay children out in a row.
    fn flex_row(self) -> Self {
        self.with(Style::FlexRow)
    }
    /// Lay children out in a column.
    fn flex_col(self) -> Self {
        self.with(Style::FlexCol)
    }
    /// Wrap children onto more lines when they don't fit.
    fn flex_wrap(self) -> Self {
        self.with(Style::FlexWrap)
    }
    /// Take `n` shares of the free space (CSS `flex: n 1 0`).
    fn grow(self, n: f32) -> Self {
        self.with(Style::Grow(n))
    }
    /// `grow(1.)`: fill the remaining space.
    fn flex_1(self) -> Self {
        self.grow(1.)
    }
    /// How much this child gives up when space runs short, relative to its
    /// siblings (CSS `flex-shrink`; 1 by default).
    fn shrink(self, n: f32) -> Self {
        self.with(Style::Shrink(n))
    }
    /// Never shrink below the content size.
    fn flex_none(self) -> Self {
        self.with(Style::Shrink(0.))
    }
    /// Space between children, in px.
    fn gap(self, px: f32) -> Self {
        self.with(Style::Gap(px))
    }
    /// Align children to the start of the cross axis (top of a row).
    fn items_start(self) -> Self {
        self.with(Style::Items(Align::Start))
    }
    /// Center children on the cross axis.
    fn items_center(self) -> Self {
        self.with(Style::Items(Align::Center))
    }
    /// Align children to the end of the cross axis.
    fn items_end(self) -> Self {
        self.with(Style::Items(Align::End))
    }
    /// Stretch children across the cross axis.
    fn items_stretch(self) -> Self {
        self.with(Style::Items(Align::Stretch))
    }
    /// Align children's text baselines (in a row).
    fn items_baseline(self) -> Self {
        self.with(Style::Items(Align::Baseline))
    }
    /// Pack children at the start of the main axis.
    fn justify_start(self) -> Self {
        self.with(Style::Justify(Justify::Start))
    }
    /// Center children on the main axis.
    fn justify_center(self) -> Self {
        self.with(Style::Justify(Justify::Center))
    }
    /// Pack children at the end of the main axis.
    fn justify_end(self) -> Self {
        self.with(Style::Justify(Justify::End))
    }
    /// Spread children out: first and last at the edges, equal space between.
    fn justify_between(self) -> Self {
        self.with(Style::Justify(Justify::Between))
    }
    /// Spread children out with equal space around each.
    fn justify_around(self) -> Self {
        self.with(Style::Justify(Justify::Around))
    }
    /// Align this child to the start of its parent's cross axis.
    fn self_start(self) -> Self {
        self.with(Style::SelfAlign(Align::Start))
    }
    /// Center this child on its parent's cross axis.
    fn self_center(self) -> Self {
        self.with(Style::SelfAlign(Align::Center))
    }
    /// Align this child to the end of its parent's cross axis.
    fn self_end(self) -> Self {
        self.with(Style::SelfAlign(Align::End))
    }
    /// Stretch this child across its parent's cross axis.
    fn self_stretch(self) -> Self {
        self.with(Style::SelfAlign(Align::Stretch))
    }

    // Sizing
    /// Width in px.
    fn w(self, px: f32) -> Self {
        self.with(Style::W(Length::Px(px)))
    }
    /// Height in px.
    fn h(self, px: f32) -> Self {
        self.with(Style::H(Length::Px(px)))
    }
    /// Width as a fraction of the parent (1.0 = full).
    fn w_frac(self, f: f32) -> Self {
        self.with(Style::W(Length::Fraction(f)))
    }
    /// Height as a fraction of the parent (1.0 = full).
    fn h_frac(self, f: f32) -> Self {
        self.with(Style::H(Length::Fraction(f)))
    }
    /// As wide as the parent.
    fn w_full(self) -> Self {
        self.w_frac(1.)
    }
    /// As tall as the parent.
    fn h_full(self) -> Self {
        self.h_frac(1.)
    }
    /// As wide and as tall as the parent.
    fn size_full(self) -> Self {
        self.w_full().h_full()
    }
    /// As wide as its content.
    fn w_auto(self) -> Self {
        self.with(Style::W(Length::Auto))
    }
    /// As tall as its content. On a [`mount`], the panel it shows is as
    /// tall as its own content too (one in a scrolling column, say), rather
    /// than filling the box the mount is in.
    fn h_auto(self) -> Self {
        self.with(Style::H(Length::Auto))
    }
    /// Width and height in px.
    fn size(self, px: f32) -> Self {
        self.w(px).h(px)
    }
    /// Minimum width in px.
    fn min_w(self, px: f32) -> Self {
        self.with(Style::MinW(Length::Px(px)))
    }
    /// Minimum height in px.
    fn min_h(self, px: f32) -> Self {
        self.with(Style::MinH(Length::Px(px)))
    }
    /// Let a flex child shrink below its content width (needed for truncation).
    fn min_w_0(self) -> Self {
        self.min_w(0.)
    }
    /// Let a flex child shrink below its content height (needed for scrolling).
    fn min_h_0(self) -> Self {
        self.min_h(0.)
    }
    /// Maximum width in px.
    fn max_w(self, px: f32) -> Self {
        self.with(Style::MaxW(Length::Px(px)))
    }
    /// Maximum height in px.
    fn max_h(self, px: f32) -> Self {
        self.with(Style::MaxH(Length::Px(px)))
    }

    // Spacing
    /// Padding on all sides, in px.
    fn p(self, px: f32) -> Self {
        self.with(Style::P(px))
    }
    /// Padding left and right, in px.
    fn px(self, px: f32) -> Self {
        self.with(Style::Px(px))
    }
    /// Padding top and bottom, in px.
    fn py(self, px: f32) -> Self {
        self.with(Style::Py(px))
    }
    /// Padding at the top, in px.
    fn pt(self, px: f32) -> Self {
        self.with(Style::Pt(px))
    }
    /// Padding on the right, in px.
    fn pr(self, px: f32) -> Self {
        self.with(Style::Pr(px))
    }
    /// Padding at the bottom, in px.
    fn pb(self, px: f32) -> Self {
        self.with(Style::Pb(px))
    }
    /// Padding on the left, in px.
    fn pl(self, px: f32) -> Self {
        self.with(Style::Pl(px))
    }
    /// Margin on all sides, in px.
    fn m(self, px: f32) -> Self {
        self.with(Style::M(px))
    }
    /// Margin left and right, in px.
    fn mx(self, px: f32) -> Self {
        self.with(Style::Mx(px))
    }
    /// Margin top and bottom, in px.
    fn my(self, px: f32) -> Self {
        self.with(Style::My(px))
    }
    /// Margin at the top, in px.
    fn mt(self, px: f32) -> Self {
        self.with(Style::Mt(px))
    }
    /// Margin on the right, in px.
    fn mr(self, px: f32) -> Self {
        self.with(Style::Mr(px))
    }
    /// Margin at the bottom, in px.
    fn mb(self, px: f32) -> Self {
        self.with(Style::Mb(px))
    }
    /// Margin on the left, in px.
    fn ml(self, px: f32) -> Self {
        self.with(Style::Ml(px))
    }

    // Positioning
    /// Take this element out of the flow and place it with [`Styled::top`] and
    /// friends, relative to its nearest [`Styled::relative`] ancestor.
    fn absolute(self) -> Self {
        self.with(Style::Absolute)
    }
    /// Make this element the box its [`Styled::absolute`] children are placed in.
    fn relative(self) -> Self {
        self.with(Style::Relative)
    }
    /// For [`Styled::absolute`]: offset from the top, in px.
    fn top(self, px: f32) -> Self {
        self.with(Style::Top(px))
    }
    /// For [`Styled::absolute`]: offset from the right, in px.
    fn right(self, px: f32) -> Self {
        self.with(Style::Right(px))
    }
    /// For [`Styled::absolute`]: offset from the bottom, in px.
    fn bottom(self, px: f32) -> Self {
        self.with(Style::Bottom(px))
    }
    /// For [`Styled::absolute`]: offset from the left, in px.
    fn left(self, px: f32) -> Self {
        self.with(Style::Left(px))
    }
    /// For [`Styled::absolute`]: the same offset from all four sides, in px.
    fn inset(self, px: f32) -> Self {
        self.with(Style::Inset(px))
    }
    /// Clip children to this element's box.
    fn overflow_hidden(self) -> Self {
        self.with(Style::OverflowHidden)
    }
    /// Scroll vertically. The element needs an `id`.
    fn scroll_y(self) -> Self {
        self.with(Style::ScrollY)
    }
    /// Scroll horizontally, a vertical wheel included (a tab strip). The
    /// element needs an `id`.
    fn scroll_x(self) -> Self {
        self.with(Style::ScrollX)
    }
    /// Scroll horizontally only: a vertical wheel over it scrolls what's
    /// around it (a wide block in a scrolling page). The element needs an `id`.
    fn scroll_x_only(self) -> Self {
        self.with(Style::ScrollXOnly)
    }

    // Look
    /// Background color (a theme token, [`rgba`] or [`faded`]).
    fn bg(self, color: impl Into<Color>) -> Self {
        self.with(Style::Bg(color.into()))
    }
    /// Background that blends from `start` to `end` across the whole box,
    /// running at `angle` degrees as in CSS (0 up, 90 right, 180 down).
    /// `bg_gradient(180., "app-bg", faded("app-bg", 0.))` fades the pane's
    /// color out downwards. For a blend over part of the box, pass a
    /// [`LinearGradient`] to `with(Style::BgGradient(..))`.
    fn bg_gradient(self, angle: f32, start: impl Into<Color>, end: impl Into<Color>) -> Self {
        self.with(Style::BgGradient(LinearGradient {
            angle,
            start: start.into(),
            start_at: 0.,
            end: end.into(),
            end_at: 1.,
        }))
    }
    /// Border on all sides, `px` wide.
    fn border(self, px: f32) -> Self {
        self.with(Style::Border(px))
    }
    /// A 1px border on all sides.
    fn border_1(self) -> Self {
        self.border(1.)
    }
    /// Border at the top, `px` wide.
    fn border_t(self, px: f32) -> Self {
        self.with(Style::BorderT(px))
    }
    /// Border on the right, `px` wide.
    fn border_r(self, px: f32) -> Self {
        self.with(Style::BorderR(px))
    }
    /// Border at the bottom, `px` wide.
    fn border_b(self, px: f32) -> Self {
        self.with(Style::BorderB(px))
    }
    /// Border on the left, `px` wide.
    fn border_l(self, px: f32) -> Self {
        self.with(Style::BorderL(px))
    }
    /// The border's color (the theme's `border` if unset).
    fn border_color(self, color: impl Into<Color>) -> Self {
        self.with(Style::BorderColor(color.into()))
    }
    /// Corner radius in px.
    fn rounded(self, px: f32) -> Self {
        self.with(Style::Rounded(px))
    }
    /// Fully rounded: a pill, or a circle if square.
    fn rounded_full(self) -> Self {
        self.rounded(9999.)
    }
    /// A drop shadow (for floating boxes).
    fn shadow(self) -> Self {
        self.with(Style::Shadow)
    }
    /// Opacity of the element and its children, 0 (invisible) to 1.
    fn opacity(self, opacity: f32) -> Self {
        self.with(Style::Opacity(opacity))
    }

    // Text
    /// Text and icon color, inherited by children.
    fn text_color(self, color: impl Into<Color>) -> Self {
        self.with(Style::TextColor(color.into()))
    }
    /// Font size in px, inherited by children.
    fn text_size(self, px: f32) -> Self {
        self.with(Style::TextSize(px))
    }
    /// 11px text.
    fn text_xs(self) -> Self {
        self.text_size(11.)
    }
    /// 13px text.
    fn text_sm(self) -> Self {
        self.text_size(13.)
    }
    /// 14px text.
    fn text_base(self) -> Self {
        self.text_size(14.)
    }
    /// 16px text.
    fn text_lg(self) -> Self {
        self.text_size(16.)
    }
    /// 19px text.
    fn text_xl(self) -> Self {
        self.text_size(19.)
    }
    /// Font weight, inherited by children.
    fn weight(self, weight: Weight) -> Self {
        self.with(Style::FontWeight(weight))
    }
    /// Medium weight.
    fn medium(self) -> Self {
        self.weight(Weight::Medium)
    }
    /// Semibold weight.
    fn semibold(self) -> Self {
        self.weight(Weight::Semibold)
    }
    /// Bold weight.
    fn bold(self) -> Self {
        self.weight(Weight::Bold)
    }
    /// The app's monospace font.
    fn mono(self) -> Self {
        self.with(Style::Mono)
    }
    /// Text in font family `family` (to preview a font, say). Prefer the
    /// app's own and [`mono`](Self::mono): they follow the user's choice.
    fn font_family(self, family: impl Into<String>) -> Self {
        self.with(Style::FontFamily(family.into()))
    }
    /// Italic text.
    fn italic(self) -> Self {
        self.with(Style::Italic)
    }
    /// Line height as a multiple of the font size.
    fn line_height(self, multiple: f32) -> Self {
        self.with(Style::LineHeight(multiple))
    }
    /// One line, cut off with "…".
    fn truncate(self) -> Self {
        self.with(Style::Truncate)
    }
    /// Wrapping text stops after `lines` lines, the last ending in "…"
    /// (inherited); what's past them is clipped. For a caption or a
    /// summary that should stay a few lines whatever its length.
    fn line_clamp(self, lines: u32) -> Self {
        self.with(Style::LineClamp(lines))
    }
    /// Center text in its box.
    fn text_center(self) -> Self {
        self.with(Style::TextCenter)
    }
    /// Align text to the right of its box.
    fn text_right(self) -> Self {
        self.with(Style::TextRight)
    }
    /// Keep text on one line (it overflows rather than wraps).
    fn nowrap(self) -> Self {
        self.with(Style::Nowrap)
    }
    /// Underlined text.
    fn underline(self) -> Self {
        self.with(Style::Underline)
    }
    /// Struck-through text.
    fn strikethrough(self) -> Self {
        self.with(Style::Strikethrough)
    }
    /// The pointer's shape over this element.
    fn cursor(self, cursor: CursorStyle) -> Self {
        self.with(Style::Cursor(cursor))
    }
    /// The pointing-hand cursor (clickable things; `on_click` sets it).
    fn cursor_pointer(self) -> Self {
        self.cursor(CursorStyle::Pointer)
    }
    /// The text I-beam cursor.
    fn cursor_text(self) -> Self {
        self.cursor(CursorStyle::Text)
    }
    /// Dragging this element moves the window (custom title bars).
    fn window_drag(self) -> Self {
        self.with(Style::WindowDrag)
    }
    /// For [`image`]: fill the box, cropping rather than letterboxing.
    fn object_cover(self) -> Self {
        self.with(Style::ObjectCover)
    }
    /// Keep the box `ratio` wide for each unit tall, its height following
    /// its width.
    fn aspect_ratio(self, ratio: f32) -> Self {
        self.with(Style::AspectRatio(ratio))
    }
    /// For an [`image`] showing a vector scene: let the user pan and zoom
    /// it (see [`crate::host::vector_zoom`] for keys).
    fn pan_zoom(self) -> Self {
        self.with(Style::PanZoom)
    }
    /// Make this node a soft light around the node with id `target`,
    /// drawn by the host where `target` is laid out in the same frame (see
    /// [`Halo`]). It draws nothing else and takes no room; put it before the
    /// nodes it should go under.
    fn halo(self, halo: Halo) -> Self {
        self.with(Style::Halo(halo))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(
        id: &str,
        parent: Option<&str>,
        running: bool,
        needs_input: bool,
    ) -> crate::ThreadSummary {
        crate::ThreadSummary {
            id: id.into(),
            title: None,
            cwd: String::new(),
            status: if running { crate::ThreadStatus::Running } else { crate::ThreadStatus::Idle },
            updated_at: 0,
            needs_input,
            pending_question: false,
            plugin_source: None,
            parent: parent.map(|p| crate::ThreadParent::Thread(p.into())),
            background: false,
        }
    }

    #[test]
    fn subthread_rollup_counts_every_ancestor_and_keeps_the_most_pressing_need() {
        let threads = [
            summary("root", None, false, false),
            summary("child", Some("root"), false, true),
            summary("grandchild", Some("child"), true, false),
            summary("asker", Some("root"), true, true),
            summary("idle", Some("root"), false, false),
            summary("plugin", None, true, false),
        ];
        let asked = std::cell::RefCell::new(Vec::new());
        let out = rollup_subthreads_with(&threads, |t| {
            asked.borrow_mut().push(t.id.clone());
            if t.id == "asker" { InputNeed::Question } else { InputNeed::Permission }
        });
        // Only threads that need input are asked what for.
        assert_eq!(*asked.borrow(), ["child", "asker"]);
        let get = |id| out.get(id).copied().unwrap_or_default();
        assert_eq!(
            get("root"),
            SubthreadRollup { working: 2, needs_input: Some(InputNeed::Question) }
        );
        assert_eq!(get("child"), SubthreadRollup { working: 1, needs_input: None });
        assert_eq!(get("grandchild"), SubthreadRollup::default());
        assert_eq!(out.len(), 2);
        assert!(get("idle").mark().is_none());
    }

    #[test]
    fn subthread_rollup_survives_cycles_and_is_empty_without_busy_threads() {
        let threads = [
            summary("a", Some("b"), true, false),
            summary("b", Some("a"), false, false),
            summary("c", Some("b"), true, false),
            summary("self", Some("self"), true, false),
        ];
        let out = rollup_subthreads_with(&threads, |_| InputNeed::Permission);
        assert_eq!(out["b"].working, 2);
        assert_eq!(out["a"].working, 1);
        assert!(!out.contains_key("self"));
        assert!(rollup_subthreads_with(&[], |_| InputNeed::Permission).is_empty());
        let idle = [summary("x", None, false, false), summary("y", Some("x"), false, false)];
        assert!(rollup_subthreads_with(&idle, |_| InputNeed::Permission).is_empty());
    }

    #[test]
    fn rollup_mark_prefers_a_waiting_subthread() {
        let waiting = SubthreadRollup { working: 3, needs_input: Some(InputNeed::Decision) };
        assert!(waiting.mark().is_some());
        assert!(SubthreadRollup { working: 1, needs_input: None }.mark().is_some());
        assert!(SubthreadRollup::default().mark().is_none());
    }

    #[test]
    fn project_icon_image_precedence_prefers_picked_then_custom_initials_then_repo_logo() {
        let mut p = crate::Project {
            path: "/repo".into(),
            name: "repo".into(),
            threads: Vec::new(),
            pinned: Vec::new(),
            icon: Some("/repo/icon.png".into()),
            icon_picked: false,
        };
        assert_eq!(project_icon_image(&p, None), Some("/repo/icon.png"));
        assert_eq!(project_icon_image(&p, Some("RP")), None);
        p.icon_picked = true;
        assert_eq!(project_icon_image(&p, Some("RP")), Some("/repo/icon.png"));
    }

    #[test]
    fn initials_take_two_words_or_two_letters() {
        assert_eq!(project_initials("halicarnassus"), "HA");
        assert_eq!(project_initials("web-app"), "WA");
        assert_eq!(project_initials("webApp"), "WA");
        assert_eq!(project_initials("Web App Three"), "WA");
        assert_eq!(project_initials("my_cool.repo"), "MC");
        assert_eq!(project_initials(".dotfiles"), "DO");
        assert_eq!(project_initials("x"), "X");
        assert_eq!(project_initials("2048"), "20");
        assert_eq!(project_initials("élan vital"), "ÉV");
        assert_eq!(project_initials("---"), "?");
        assert_eq!(project_initials(""), "?");
    }

    #[test]
    fn colors_are_stable_series_tokens() {
        assert_eq!(project_color("halicarnassus"), project_color("halicarnassus"));
        assert!(project_color("web-app").starts_with("series-"));
        let names = ["dotfiles", "web-app", "api", "frontend", "infra", "docs", "site", "server"];
        let picked = names.map(project_color);
        assert!(!picked.contains(&"series-8"), "the grey isn't a project color");
        let distinct: std::collections::HashSet<_> = picked.into_iter().collect();
        assert!(distinct.len() >= 5, "names should spread over the palette: {picked:?}");
    }

    #[test]
    fn background_tasks_split_running_agents_from_commands() {
        let task = |id: &str, kind: &str, tool: Option<&str>, bg: bool, status: &str| {
            crate::BackgroundTask {
                id: id.into(),
                kind: kind.into(),
                tool: tool.map(str::to_owned),
                item: None,
                description: String::new(),
                background: bg,
                status: status.into(),
                started_at: 0,
                ended_at: None,
                output_file: None,
                summary: None,
                tokens: None,
                tool_uses: None,
                last_tool: None,
            }
        };
        let tasks = [
            task("a1", "local_agent", Some("Agent"), true, "running"),
            task("a2", "other", Some("Task"), true, "running"),
            task("a3", "local_agent", Some("Agent"), true, "completed"),
            task("c1", "local_bash", Some("Bash"), true, "running"),
            task("c2", "local_bash", Some("Bash"), false, "running"),
        ];
        assert_eq!(count_background_tasks(&tasks), (2, 1));
    }
}
