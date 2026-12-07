//! Driving the UI from `hal`, the way a user would: see what's on screen
//! (`hal ui`), click elements (`hal click`), type (`hal keys`), and set or focus
//! inputs (`hal input`, `hal focus`). Everything goes through the same paths
//! as real input, so plugins can't tell the difference.
//!
//! The app can, and it doesn't let `hal` do through its own UI what a thread
//! may not do itself ([`synthetic`]):
//!
//! - The approval cards ("May this plugin run programs?") wait for the user.
//!   While one is up, the commands that could answer it (`click`, `keys`,
//!   `input`, `focus`, `mouse` but its scroll) refuse, and the card ignores
//!   what `hal` sends, so `hal keys {cmd-enter}` doesn't answer it.
//! - Built-in plugins lose what they may do for the user: driving threads
//!   (sending messages, stopping work, answering prompts, loosening a thread's mode) and the
//!   calls only built-ins may make. Clicking the composer's mode menu with
//!   `hal click` can't put a thread in full access, nor `hal input` and
//!   `{enter}` send a message as the user. Nor can `hal keys` record a
//!   shortcut in Settings (`keys::captured`), which it saves from a timer.
//! - Nothing it sets off starts or writes to a process
//!   (`processes::spawn`, `processes::write`, `processes::write_native`):
//!   typed into a terminal, `touch x{enter}` would run a command the
//!   thread's Bash rules may not allow. Keys, pastes, mouse reports and
//!   scrolls a terminal would send its program are refused, and the command
//!   fails with why ([`input`]). Provider lifecycle calls from the host
//!   still start and write to the provider CLIs.
//! - Plugins refuse changes that would let a thread get around its rules
//!   later with `host.refuse-hal-input` ([`refused`]): the terminal's shell
//!   setting, which names the program new terminals start.
//!
//! What it doesn't cover:
//!
//! - Timers and tasks a `hal`-driven change starts run later, unmarked, as
//!   the app's: e.g. the `/compact` idle-compact sends after `hal` moved its
//!   slider. Marking them would mark self-rearming timers for good.
//! - `hal call <plugin> <method>` isn't input: plugins' methods run with
//!   their usual rights, built-ins' too (`hal call hal.import import …`
//!   creates threads with "threads", but sends them nothing).

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui::{AnyWindowHandle, App, AsyncApp, Entity, Focusable as _, WindowHandle};

use super::{
    inputs,
    root::Root,
    runtime::t,
    view::{PluginView, Tree},
};

/// Labels and texts in `hal ui` are cut to this many characters.
const LABEL_MAX: usize = 70;

thread_local! {
    /// Set while a `hal` input command runs ([`update`]).
    static SYNTHETIC: Cell<bool> = const { Cell::new(false) };
    /// The first refusal ([`refused`]) of what the `hal` input command
    /// being handled set off, for [`input`] to answer with.
    static REFUSED: RefCell<Option<String>> = const { RefCell::new(None) };
    /// The non-built-ins that requested or forwarded the operation.
    static DELEGATION: RefCell<Delegation> = const { RefCell::new(Delegation {
        callers: Vec::new(),
        nearest: None,
    }) };
    /// The plugin a click, key or command is being delivered to, while it
    /// is: see [`user_event_for`].
    static USER_EVENT: RefCell<Option<String>> = const { RefCell::new(None) };
    /// The input event being delivered, and the view it came in: see
    /// [`delivered`].
    static DELIVERED: RefCell<Option<Rc<Delivered>>> = const { RefCell::new(None) };
}

/// The plugin an input event (a click, a key, a command: not a timer, a
/// file pick or a layout request) is being delivered to right now, if one
/// is. Only that plugin's own handling counts: a plugin it calls meanwhile
/// isn't handling it. Whether the user made the event is for
/// [`synthetic`] and [`for_plugin`] to say (see
/// `processes::grants::builtins_withheld`). A web page's changes, which
/// reach its plugin as an `action`, aren't input
/// (`registry::dispatch_from_host`).
pub fn user_event_for() -> Option<String> {
    USER_EVENT.with_borrow(Clone::clone)
}

/// An input event being delivered ([`delivering_in`]): what it was, and
/// the view it came in (by id, as the screen has it), if any.
#[derive(Debug)]
pub struct Delivered {
    pub view: Option<u64>,
    pub event: t::UiEvent,
}

/// The input event being delivered to [`user_event_for`]'s plugin right
/// now, with its view: host-owned evidence of what the user clicked or
/// typed, and where.
pub fn delivered() -> Option<Rc<Delivered>> {
    DELIVERED.with_borrow(Clone::clone)
}

/// [`delivering`] `event`, an input event in `view`, to `plugin`
/// ([`delivered`]). Only a click's action and a field's submit are kept:
/// nothing reads the others, and a text change carries a whole draft.
pub fn delivering_in<R>(
    plugin: &str,
    view: Option<u64>,
    event: &t::UiEvent,
    f: impl FnOnce() -> R,
) -> R {
    let kept = matches!(event, t::UiEvent::Action(_) | t::UiEvent::InputSubmit(_))
        .then(|| Rc::new(Delivered { view, event: event.clone() }));
    delivering(Some(plugin), || {
        DELIVERED.set(kept);
        f()
    })
}

/// Run `f` delivering an input event to `plugin` ([`user_event_for`]), or
/// some other event (`None`), as it was again afterwards.
pub fn delivering<R>(plugin: Option<&str>, f: impl FnOnce() -> R) -> R {
    /// Puts both back even if `f` unwinds.
    struct Reset(Option<String>, Option<Rc<Delivered>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            USER_EVENT.set(self.0.take());
            DELIVERED.set(self.1.take());
        }
    }
    // Only [`delivering_in`] says what the event was.
    let _reset = Reset(USER_EVENT.replace(plugin.map(str::to_owned)), DELIVERED.take());
    f()
}

#[derive(Clone)]
pub(super) struct Delegation {
    callers: Vec<String>,
    // A plugin can forward more than once, even though it appears only once
    // in the list used for grant checks.
    nearest: Option<usize>,
}

/// The first non-built-in plugin in the current request: a command it ran,
/// a plugin it called, or a notification it activated, including deferred
/// effects and timers (see `registry`). Delegated thread-control calls check
/// the whole chain's grants (see `HostState::drive_threads`). Built-in-only actions
/// such as turning remote access on, pairing a phone, or installing an
/// update still require the user's own input.
///
/// That includes a chain of timers a built-in arms while serving it: each
/// fires for that plugin too, for as long as the chain goes on.
///
/// Not carried: other replies a built-in waits for while serving it (a
/// worker's, a process's output, an HTTP response). Those arrive as the
/// built-in's own.
pub fn for_plugin() -> Option<String> {
    DELEGATION.with_borrow(|scope| scope.callers.first().cloned())
}

/// The last non-built-in plugin to forward this request.
pub(super) fn nearest_plugin() -> Option<String> {
    DELEGATION.with_borrow(|scope| scope.nearest.map(|index| scope.callers[index].clone()))
}

/// The delegated callers, starting with the originating plugin.
pub(super) fn delegation() -> Vec<String> {
    DELEGATION.with_borrow(|scope| scope.callers.clone())
}

pub(super) fn capture_delegation() -> Delegation {
    DELEGATION.with_borrow(Clone::clone)
}

pub(super) fn restore_delegation<R>(scope: Delegation, f: impl FnOnce() -> R) -> R {
    let nearest = scope.nearest.map(|index| scope.callers[index].clone());
    with_delegation(scope.callers.into_iter().chain(nearest), f)
}

/// Add a non-built-in forwarding plugin for the duration of `f`.
pub fn as_plugin<R>(plugin: Option<String>, f: impl FnOnce() -> R) -> R {
    with_delegation(plugin, f)
}

/// Carry the caller chain across a deferred effect or timer. Keep each
/// plugin only once when nested dispatch or a re-armed timer passes it on.
pub(super) fn with_delegation<R>(
    plugins: impl IntoIterator<Item = String>,
    f: impl FnOnce() -> R,
) -> R {
    struct Reset {
        len: usize,
        nearest: Option<usize>,
    }
    impl Drop for Reset {
        fn drop(&mut self) {
            DELEGATION.with_borrow_mut(|scope| {
                scope.callers.truncate(self.len);
                scope.nearest = self.nearest;
            });
        }
    }
    let _reset = DELEGATION.with_borrow_mut(|scope| {
        let previous = Reset { len: scope.callers.len(), nearest: scope.nearest };
        for plugin in plugins {
            let index = match scope.callers.iter().position(|caller| caller == &plugin) {
                Some(index) => index,
                None => {
                    let index = scope.callers.len();
                    scope.callers.push(plugin);
                    index
                }
            };
            scope.nearest = Some(index);
        }
        previous
    });
    f()
}

/// For tests: where a plugin's request went, and for whom
/// ([`for_plugin`] there), so dropping an [`as_plugin`] on the way fails
/// one.
#[cfg(test)]
pub mod probe {
    use std::cell::RefCell;

    thread_local! {
        static SEEN: RefCell<Vec<(&'static str, Vec<String>)>> = const { RefCell::new(Vec::new()) };
    }

    /// `what` ran now.
    pub fn saw(what: &'static str) {
        SEEN.with_borrow_mut(|seen| seen.push((what, super::delegation())));
    }

    /// What ran since the last take.
    pub fn take() -> Vec<(&'static str, Option<String>)> {
        take_delegations()
            .into_iter()
            .map(|(what, chain)| (what, chain.into_iter().next()))
            .collect()
    }

    pub fn take_delegations() -> Vec<(&'static str, Vec<String>)> {
        SEEN.take()
    }
}

/// Who asks for what's being handled, when it isn't the user: "The plugin
/// <id>" ([`for_plugin`]) or "Input from `hal`" ([`synthetic`]), to start a
/// refusal with.
pub fn who_asks() -> String {
    match for_plugin() {
        Some(plugin) if !synthetic() => format!("The plugin {plugin}"),
        _ => "Input from `hal`".to_owned(),
    }
}

/// Whether what's being handled now comes from `hal` input rather than the
/// user's: the approval card doesn't answer it, and built-ins act with no
/// more rights than any plugin (see `processes::grants`).
pub fn synthetic() -> bool {
    SYNTHETIC.get()
}

/// Why a built-in won't `doing` (as in "send messages to Claude threads")
/// now: it's `hal` input or another plugin ([`for_plugin`]), not the user,
/// that asks.
pub fn refusal(doing: &str) -> String {
    format!(
        "{} can't make the app's own plugins {doing}: only the user can, in the window.",
        who_asks()
    )
}

/// Note that `err` refused something `hal` input set off where the error
/// can't reach `hal` (a keystroke's handler returns nothing), so [`input`]
/// fails the command with it. Logged for `plugin`, once per command (a
/// refused `hal keys` is a refusal per key). Returns `err`.
pub fn refused(plugin: &str, err: String) -> String {
    REFUSED.with_borrow_mut(|first| {
        if first.is_none() {
            plugin_log!(plugin, "[plugin {plugin}] {err}");
            *first = Some(err.clone());
        }
    });
    err
}

/// [`update`] for a command that answers `hal`: it fails if anything it
/// set off was [`refused`], even where `f` itself got on fine (`hal keys`
/// sends its keystrokes whether or not a terminal takes them).
pub fn input(
    cx: &AsyncApp,
    f: impl FnOnce(&mut App) -> Result<String, String>,
) -> Result<String, String> {
    REFUSED.take();
    let reply = update(cx, f);
    match (REFUSED.take(), reply) {
        (None, reply) => reply,
        (Some(err), Ok(done) | Err(done)) => Err(format!("{done}\n{err}")),
    }
}

/// Run one `hal` input command, `f`, in an app update of its own with
/// [`synthetic`] set. GPUI runs what the input sets off before the update
/// returns: the handlers it reaches, the events they emit, the work they
/// defer and the plugin effects applied then. So all of that counts as
/// `hal`'s, and nothing stays marked after. (Tasks and timers it starts run
/// later, unmarked.)
pub fn update<R>(cx: &AsyncApp, f: impl FnOnce(&mut App) -> R) -> R {
    as_synthetic(|| cx.update(f))
}

/// Run `f` with [`synthetic`] set, as it was again afterwards.
pub(crate) fn as_synthetic<R>(f: impl FnOnce() -> R) -> R {
    /// Puts the flag back even if `f` unwinds.
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            SYNTHETIC.set(self.0);
        }
    }
    let _reset = Reset(SYNTHETIC.replace(true));
    f()
}

/// Refuse input while an approval card is up: it covers the window, and
/// only the user may answer it.
fn no_approval_waiting(cx: &App) -> Result<(), String> {
    let waiting = cx
        .try_global::<crate::processes::grants::PendingApprovals>()
        .is_some_and(|p| !p.0.is_empty());
    if waiting {
        Err("An approval card is waiting for the user to answer it. Input from `hal` waits until they have.".into())
    } else {
        Ok(())
    }
}

fn root_window(cx: &App) -> Option<WindowHandle<Root>> {
    cx.windows().into_iter().find_map(|w| w.downcast::<Root>())
}

/// The window without leasing `Root`: input handlers may update it.
fn any_window(cx: &App) -> Option<AnyWindowHandle> {
    root_window(cx).map(Into::into)
}

/// Every mounted plugin view, depth first: the layout, the panels in its
/// slots (and theirs), then the modal.
pub(crate) fn all_views(cx: &App) -> Vec<Entity<PluginView>> {
    let Some(window) = root_window(cx) else {
        return Vec::new();
    };
    let Ok(top) = window.read(cx).map(|root| root.top_views()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack: Vec<Entity<PluginView>> = top.into_iter().rev().collect();
    while let Some(view) = stack.pop() {
        stack.extend(view.read(cx).child_views().into_iter().rev());
        out.push(view);
    }
    out
}

/// One thing a user could interact with.
enum Target {
    Click {
        action: String,
        label: String,
    },
    /// A `click-outside` handler (closes menus and popovers).
    Outside {
        action: String,
    },
    Input {
        id: String,
    },
    Text(String),
    /// A `file-view` of the file with this handle.
    FileView(u32),
}

fn targets(trees: &[Rc<Tree>], with_text: bool) -> Vec<Target> {
    let mut out = Vec::new();
    for tree in trees {
        let Some(root) = tree.nodes.len().checked_sub(1) else {
            continue;
        };
        walk(&tree.nodes, root, with_text, &mut out);
    }
    out
}

/// In document order (trees list children by index; the root is last).
fn walk(nodes: &[t::Node], ix: usize, with_text: bool, out: &mut Vec<Target>) {
    let Some(node) = nodes.get(ix) else { return };
    match &node.kind {
        t::NodeKind::TextInput(spec) => out.push(Target::Input { id: spec.id.clone() }),
        t::NodeKind::Text(spec) if with_text => out.push(Target::Text(spec.content.clone())),
        t::NodeKind::Markdown(md) | t::NodeKind::WebMarkdown(md) if with_text => {
            out.push(Target::Text(md.clone()));
        }
        t::NodeKind::FileView(spec) => out.push(Target::FileView(spec.file)),
        _ => {}
    }
    for handler in &node.on {
        match handler.event {
            // `hal click` fires the action itself, so a ⌘-click is one more target.
            t::EventKind::Click | t::EventKind::CmdClick => {
                out.push(Target::Click { action: handler.action.clone(), label: label(nodes, ix) })
            }
            t::EventKind::ClickOutside => {
                out.push(Target::Outside { action: handler.action.clone() })
            }
            _ => {}
        }
    }
    for &child in &node.children {
        walk(nodes, child as usize, with_text, out);
    }
}

/// What a clickable element shows: its text, else its tooltip, else its icon.
fn label(nodes: &[t::Node], ix: usize) -> String {
    let mut texts = Vec::new();
    let mut icon = None;
    collect_text(nodes, ix, &mut texts, &mut icon);
    let text = texts.join(" ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let node = &nodes[ix];
    let label = if !text.is_empty() {
        text
    } else if let Some(tooltip) = &node.tooltip {
        tooltip.clone()
    } else if let Some(icon) = icon {
        format!("[{icon} icon]")
    } else {
        String::new()
    };
    truncate(&label)
}

fn collect_text(nodes: &[t::Node], ix: usize, texts: &mut Vec<String>, icon: &mut Option<String>) {
    let Some(node) = nodes.get(ix) else { return };
    match &node.kind {
        t::NodeKind::Text(spec) => texts.push(spec.content.clone()),
        t::NodeKind::Markdown(md) | t::NodeKind::WebMarkdown(md) => texts.push(md.clone()),
        t::NodeKind::Icon(name) if icon.is_none() => *icon = Some(name.clone()),
        _ => {}
    }
    for &child in &node.children {
        collect_text(nodes, child as usize, texts, icon);
    }
}

fn truncate(s: &str) -> String {
    if s.chars().count() <= LABEL_MAX {
        s.to_owned()
    } else {
        let cut: String = s.chars().take(LABEL_MAX - 1).collect();
        format!("{cut}…")
    }
}

fn view_name(view: &PluginView) -> String {
    format!("{}/{}", view.plugin, view.surface)
}

/// `hal ui [plugin] [--text]`: what's on screen that can be clicked or typed
/// into (and with `with_text`, the text shown too).
pub fn describe(plugin: Option<&str>, with_text: bool, cx: &mut App) -> String {
    let window = any_window(cx);
    let mut lines: Vec<String> = Vec::new();
    for view in all_views(cx) {
        let (name, owner, trees) = {
            let v = view.read(cx);
            (view_name(v), v.plugin.clone(), v.rendered_trees())
        };
        if plugin.is_some_and(|p| p != owner) {
            continue;
        }
        let found = targets(&trees, with_text);
        lines.push(name);
        if found.is_empty() {
            lines.push("  (nothing to click or type into)".into());
        }
        for target in found {
            match target {
                Target::Click { action, label } => {
                    lines.push(format!("  click  {action:<36} {label}"));
                }
                Target::Outside { action } => {
                    lines.push(format!("  click  {action:<36} (click outside)"));
                }
                Target::Text(text) => {
                    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !text.is_empty() {
                        lines.push(format!("  text   {}", truncate(&text)));
                    }
                }
                Target::Input { id } => {
                    let (text, focused) = input_state(&owner, &id, window, cx);
                    let focused = if focused { "  [focused]" } else { "" };
                    lines.push(format!("  input  {id:<36} {:?}{focused}", truncate(&text)));
                }
                Target::FileView(handle) => {
                    lines.extend(file_view_lines(&owner, handle, with_text, window, cx));
                }
            }
        }
    }
    if lines.is_empty() {
        return match plugin {
            Some(p) => format!("No view of {p} is on screen."),
            None => "Nothing is on screen yet.".into(),
        };
    }
    lines.join("\n")
}

fn input_state(
    plugin: &str,
    id: &str,
    window: Option<AnyWindowHandle>,
    cx: &mut App,
) -> (String, bool) {
    let Some(input) = inputs::entity(plugin, id, cx) else {
        return (String::new(), false);
    };
    let text = input.read(cx).text().to_owned();
    let handle = input.read(cx).focus_handle(cx);
    let focused = window
        .and_then(|w| w.update(cx, |_, window, _| handle.is_focused(window)).ok())
        .unwrap_or(false);
    (text, focused)
}

/// A file view: what's on screen and where the cursor is, then (with
/// `with_text`) each line on screen, numbered from 1 as shown.
fn file_view_lines(
    plugin: &str,
    handle: u32,
    with_text: bool,
    window: Option<AnyWindowHandle>,
    cx: &mut App,
) -> Vec<String> {
    let Some(shown) = crate::ui::file_view::describe(plugin, handle, cx) else {
        return vec![format!("  file   {handle}  (not drawn yet)")];
    };
    let focused = match (window, crate::ui::file_view::focus_handle(plugin, handle, cx)) {
        (Some(window), Some(focus)) => {
            window.update(cx, |_, window, _| focus.is_focused(window)).unwrap_or(false)
        }
        _ => false,
    };
    let mut lines = vec![format!(
        "  file   {handle:<36} {}{}",
        shown.summary,
        if focused { "  [focused]" } else { "" }
    )];
    if with_text {
        for (line, text) in shown.lines {
            lines.push(format!("  line   {:<6} {}", line + 1, truncate(&text)));
        }
    }
    lines
}

/// `hal click <action> [plugin]`: an exact action, or else the one action
/// containing it.
pub fn click(action: &str, plugin: Option<&str>, cx: &mut App) -> Result<String, String> {
    no_approval_waiting(cx)?;
    // Best match wins: the exact action, else actions it starts (up to a `:`),
    // else actions containing it.
    let mut exact: Vec<(Entity<PluginView>, String, String)> = Vec::new();
    let mut prefix: Vec<(Entity<PluginView>, String, String)> = Vec::new();
    let mut partial: Vec<(Entity<PluginView>, String, String)> = Vec::new();
    for view in all_views(cx) {
        let (owner, trees) = {
            let v = view.read(cx);
            (v.plugin.clone(), v.rendered_trees())
        };
        if plugin.is_some_and(|p| p != owner) {
            continue;
        }
        for target in targets(&trees, false) {
            let (a, label) = match target {
                Target::Click { action, label } => (action, label),
                Target::Outside { action } => (action, "click outside".to_owned()),
                _ => continue,
            };
            if a == action {
                exact.push((view.clone(), a, label));
            } else if a.strip_prefix(action).is_some_and(|rest| rest.starts_with(':')) {
                prefix.push((view.clone(), a, label));
            } else if a.contains(action) {
                partial.push((view.clone(), a, label));
            }
        }
    }
    // The same action can appear more than once (e.g. a row and its button); one
    // fire is what a click does.
    let candidates =
        [exact, prefix, partial].into_iter().find(|c| !c.is_empty()).unwrap_or_default();
    let mut distinct: Vec<&(Entity<PluginView>, String, String)> = Vec::new();
    for c in &candidates {
        if !distinct.iter().any(|d| d.0 == c.0 && d.1 == c.1) {
            distinct.push(c);
        }
    }
    match distinct.as_slice() {
        [] => Err(format!(
            "Nothing on screen has the action `{action}`. `hal ui` lists what can be clicked."
        )),
        [(view, a, label)] => {
            let (view, a, label) = (view.clone(), a.clone(), label.clone());
            let name = view_name(view.read(cx));
            // A real click presses first, which focuses the view (`screen`).
            let id = view.read(cx).id();
            super::screen::focus(Some(id), cx);
            view.update(cx, |v, cx| v.fire_action(a.clone(), cx));
            Ok(format!("Clicked {a} ({label}) in {name}."))
        }
        many => {
            let list: Vec<String> = many
                .iter()
                .map(|(v, a, label)| format!("  {a:<36} {label}  ({})", view_name(v.read(cx))))
                .collect();
            Err(format!("`{action}` matches several actions; pick one:\n{}", list.join("\n")))
        }
    }
}

/// `hal keys <spec>`: type into whatever has focus. Same syntax as `HAL_KEYS`:
/// characters as typed, `{cmd-k}`-style keystrokes for anything else.
pub fn keys(spec: &str, cx: &mut App) -> Result<String, String> {
    let keystrokes = crate::dev::parse_keys(spec);
    if keystrokes.is_empty() {
        return Err("No keys given.".into());
    }
    no_approval_waiting(cx)?;
    let window = any_window(cx).ok_or("There's no window to type into.")?;
    let count = keystrokes.len();
    window
        .update(cx, |_, window, cx| {
            for keystroke in keystrokes {
                window.dispatch_keystroke(keystroke, cx);
            }
        })
        .map_err(|e| format!("The window is gone: {e}"))?;
    Ok(format!("Sent {count} keystroke{}.", if count == 1 { "" } else { "s" }))
}

/// `hal modifiers <spec>`: hold modifier keys, as a real modifiers-changed
/// event ("cmd-shift"; "" or "none" releases them all).
pub fn modifiers(spec: &str, cx: &mut App) -> Result<String, String> {
    use gpui::{Modifiers, ModifiersChangedEvent, PlatformInput};
    let mut modifiers = Modifiers::default();
    for name in spec.split(['-', '+', ' ']).filter(|n| !n.is_empty() && *n != "none") {
        match name {
            "ctrl" | "control" => modifiers.control = true,
            "alt" | "option" => modifiers.alt = true,
            "shift" => modifiers.shift = true,
            "cmd" | "command" | "platform" => modifiers.platform = true,
            "fn" | "function" => modifiers.function = true,
            other => {
                return Err(format!("`{other}` isn't a modifier (ctrl, alt, shift, cmd, fn)."));
            }
        }
    }
    let window = any_window(cx).ok_or("There's no window to send it to.")?;
    let event =
        PlatformInput::ModifiersChanged(ModifiersChangedEvent { modifiers, ..Default::default() });
    window
        .update(cx, |_, window, cx| {
            window.dispatch_event(event, cx);
        })
        .map_err(|e| format!("The window is gone: {e}"))?;
    Ok(if modifiers.modified() {
        format!("Holding {spec}.")
    } else {
        "Released the modifiers.".into()
    })
}

/// `hal input <plugin> <input-id> <text>`: replace an input's text (the plugin
/// gets `input-changed`, as if it had been typed).
pub fn set_input(plugin: &str, id: &str, text: &str, cx: &mut App) -> Result<String, String> {
    no_approval_waiting(cx)?;
    inputs::entity(plugin, id, cx).ok_or_else(|| no_input(plugin, id))?;
    inputs::set_text(plugin, id, text, cx);
    Ok(format!("Set {plugin} input {id}."))
}

/// `hal focus <plugin> <input-id>`.
pub fn focus(plugin: &str, id: &str, cx: &mut App) -> Result<String, String> {
    no_approval_waiting(cx)?;
    inputs::entity(plugin, id, cx).ok_or_else(|| no_input(plugin, id))?;
    inputs::focus(plugin, id, cx);
    Ok(format!("Focused {plugin} input {id}."))
}

fn no_input(plugin: &str, id: &str) -> String {
    format!("{plugin} has no input `{id}` on screen. `hal ui {plugin}` lists its inputs.")
}

/// Draw a frame now, so plugins render what the last commands changed (and
/// new inputs and slots get created). macOS rarely redraws a window that's
/// behind others, and `hal ui` reads what was last drawn.
/// Send the window a real pointer event at (`x`, `y`) in window points, as
/// if the user did it: `down` or `up` with `button`, or `move` (with
/// the left button held when `pressed`). Unlike `click`, this goes through
/// hit testing, so it exercises what a real mouse does: focus, clicks that
/// need the press and release on the same element, drags and drops. Keys
/// `hal modifiers` holds are held for it too.
pub fn mouse(
    kind: &str,
    x: f32,
    y: f32,
    pressed: bool,
    cmd: bool,
    button: gpui::MouseButton,
    cx: &mut App,
) -> Result<String, String> {
    use gpui::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, point,
        px,
    };
    no_approval_waiting(cx)?;
    let window = any_window(cx).ok_or("There's no window to send it to.")?;
    let position = point(px(x), px(y));
    // What `hal modifiers` holds comes along, as with a real mouse.
    let held = window.update(cx, |_, window, _| window.modifiers()).unwrap_or_default();
    let modifiers = Modifiers { platform: cmd || held.platform, ..held };
    let event = match kind {
        "down" => PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        "up" => {
            PlatformInput::MouseUp(MouseUpEvent { button, position, modifiers, click_count: 1 })
        }
        "move" => PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: pressed.then_some(MouseButton::Left),
            modifiers,
        }),
        other => return Err(format!("Unknown pointer event `{other}` (down, up or move).")),
    };
    window
        .update(cx, |_, window, cx| {
            window.dispatch_event(event, cx);
        })
        .map_err(|e| format!("The window is gone: {e}"))?;
    Ok(format!("{kind} at {x},{y}"))
}

/// Send the window a real scroll at (`x`, `y`) in window points: `dy` points
/// of a trackpad's precise scroll (positive moves the content down, so the
/// view goes up, as when the fingers move down).
pub fn scroll(x: f32, y: f32, dy: f32, cx: &mut App) -> Result<String, String> {
    use gpui::{PlatformInput, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, point, px};
    let window = any_window(cx).ok_or("There's no window to send it to.")?;
    let event = PlatformInput::Scroll(ScrollEvent {
        position: point(px(x), px(y)),
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        modifiers: window.update(cx, |_, window, _| window.modifiers()).unwrap_or_default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    window
        .update(cx, |_, window, cx| {
            window.dispatch_event(event, cx);
        })
        .map_err(|e| format!("The window is gone: {e}"))?;
    Ok(format!("scroll {dy} at {x},{y}"))
}

pub fn settle(cx: &mut App) {
    if let Some(window) = any_window(cx) {
        // A closed window just has nothing to draw.
        window
            .update(cx, |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                #[cfg(feature = "window-capture")]
                crate::dev::pump_frames(window, cx);
            })
            .ok();
    }
}

#[cfg(test)]
mod tests {
    use gpui::AppContext as _;

    use super::*;

    #[test]
    fn synthetic_only_while_dispatching() {
        assert!(!synthetic());
        let inside = as_synthetic(|| {
            // A nested dispatch ending doesn't clear the outer one's flag.
            as_synthetic(|| assert!(synthetic()));
            synthetic()
        });
        assert!(inside);
        assert!(!synthetic());
    }

    struct Emitter;
    impl gpui::EventEmitter<()> for Emitter {}

    /// Who a request is carried out for: the first plugin that isn't the
    /// user's, for as long as it runs, even if it unwinds.
    #[test]
    fn a_plugins_request_is_its_own_until_it_ends() {
        assert_eq!(for_plugin(), None);
        as_plugin(Some("a".into()), || {
            assert_eq!(for_plugin().as_deref(), Some("a"));
            assert!(crate::processes::grants::builtins_withheld());
            assert!(refusal("pair phones").starts_with("The plugin a can't"));
            // Passed on by another: still the first's.
            as_plugin(Some("b".into()), || assert_eq!(for_plugin().as_deref(), Some("a")));
            as_plugin(None, || assert_eq!(for_plugin().as_deref(), Some("a")));
            assert_eq!(for_plugin().as_deref(), Some("a"));
        });
        assert_eq!(for_plugin(), None);
        let unwound = std::panic::catch_unwind(|| as_plugin(Some("c".into()), || panic!("boom")));
        assert!(unwound.is_err());
        assert_eq!(for_plugin(), None);
        assert!(!crate::processes::grants::builtins_withheld());
        assert!(refusal("pair phones").starts_with("Input from `hal`"));
    }

    /// The plugin input is delivered to is known only while it handles
    /// it: a timer or a call delivered within that is nobody's input.
    #[test]
    fn input_is_delivered_to_one_plugin_at_a_time() {
        assert_eq!(user_event_for(), None);
        delivering(Some("hal.composer"), || {
            assert_eq!(user_event_for().as_deref(), Some("hal.composer"));
            delivering(None, || assert_eq!(user_event_for(), None));
            assert_eq!(user_event_for().as_deref(), Some("hal.composer"));
        });
        assert_eq!(user_event_for(), None);
        let unwound = std::panic::catch_unwind(|| delivering(Some("x"), || panic!("boom")));
        assert!(unwound.is_err());
        assert_eq!(user_event_for(), None);
    }

    #[test]
    fn a_forwarder_can_be_nearest_even_if_already_in_the_chain() {
        let captured = with_delegation(["a".into(), "b".into(), "a".into()], || {
            assert_eq!(delegation(), ["a", "b"]);
            capture_delegation()
        });
        restore_delegation(captured, || {
            assert_eq!(for_plugin().as_deref(), Some("a"));
            assert_eq!(nearest_plugin().as_deref(), Some("a"));
            as_plugin(Some("b".into()), || assert_eq!(nearest_plugin().as_deref(), Some("b")));
            assert_eq!(nearest_plugin().as_deref(), Some("a"));
        });
        assert!(nearest_plugin().is_none());
    }

    /// What the input sets off runs inside the update, so it's `hal`'s: a
    /// text input's submit event, a deferred plugin call, its effects.
    #[test]
    fn update_marks_what_the_input_defers_and_emits() {
        let app = gpui::TestAppContext::single();
        let deferred = Rc::new(Cell::new(None));
        let emitted = Rc::new(Cell::new(None));
        let emitter = app.update(|cx| {
            let emitter = cx.new(|_| Emitter);
            let emitted = emitted.clone();
            cx.subscribe(&emitter, move |_, _: &(), _| emitted.set(Some(synthetic()))).detach();
            emitter
        });
        update(&app.to_async(), |cx| {
            let deferred = deferred.clone();
            // Deferred from deferred work too, as `apply_effects` is.
            cx.defer(move |cx| cx.defer(move |_| deferred.set(Some(synthetic()))));
            emitter.update(cx, |_, cx| cx.emit(()));
        });
        assert_eq!(deferred.get(), Some(true));
        assert_eq!(emitted.get(), Some(true));
        assert!(!synthetic());

        // The user's own input, after: nothing lingers.
        app.update(|cx| {
            let deferred = deferred.clone();
            cx.defer(move |_| deferred.set(Some(synthetic())));
            emitter.update(cx, |_, cx| cx.emit(()));
        });
        assert_eq!(deferred.get(), Some(false));
        assert_eq!(emitted.get(), Some(false));
    }

    /// What a `hal` command sets off and gets refused fails the command,
    /// once, and doesn't linger into the next.
    #[test]
    fn input_fails_with_what_it_set_off_and_had_refused() {
        let app = gpui::TestAppContext::single();
        let cx = app.to_async();
        let reply = input(&cx, |cx| {
            cx.defer(|_| {
                refused("p", "first".into());
                refused("p", "second".into());
            });
            Ok("Sent 2 keystrokes.".into())
        });
        assert_eq!(reply, Err("Sent 2 keystrokes.\nfirst".into()));
        assert_eq!(input(&cx, |_| Ok("Clicked.".into())), Ok("Clicked.".into()));
    }

    /// `hal keys` into a terminal: the keystroke handler's write to its
    /// process is refused before it reaches the process, and the command
    /// says so. The user's own typing (not synthetic) goes on to the
    /// registry, which here has no such process.
    #[test]
    fn terminal_writes_refused_while_driven() {
        if std::env::var("HAL_GRANT_ALL").is_ok_and(|v| v == "1") {
            return;
        }
        let app = gpui::TestAppContext::single();
        let cx = app.to_async();
        let mut written = None;
        let reply = input(&cx, |cx| {
            written = Some(crate::processes::write_native("p", "nope", b"touch x\r", cx));
            Ok("Sent 8 keystrokes.".into())
        });
        let Some(Err(err)) = written else { panic!("the write went through: {written:?}") };
        assert!(err.contains("doesn't reach terminals"), "{err}");
        assert_eq!(reply, Err(format!("Sent 8 keystrokes.\n{err}")));
        let own = app.update(|cx| crate::processes::write_native("p", "nope", b"ls\r", cx));
        assert!(own.is_err_and(|e| e.contains("no process")));
        // A terminal's answer to its program's query isn't input.
        let answer = app.update(|cx| {
            as_synthetic(|| crate::processes::answer_native("p", "nope", b"\x1b[1;1R", cx))
        });
        assert!(answer.is_err_and(|e| e.contains("no process")));
    }

    #[test]
    fn synthetic_resets_after_a_panic() {
        let caught = std::panic::catch_unwind(|| as_synthetic(|| panic!("dispatch failed")));
        assert!(caught.is_err());
        assert!(!synthetic());
    }
}
