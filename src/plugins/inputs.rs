//! Native text inputs owned by plugins, keyed by plugin id, then input id.
//! The text lives here, so it survives re-renders and plugin hot reloads.

use std::{
    collections::HashMap,
    ops::Range,
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use super::paths::PluginPath as _;
use gpui::{App, AppContext as _, Entity, Focusable, Global, Subscription};

use super::{
    by_node::ByNode, host_api::to_wit_attachment, registry, runtime::t, screen::DrawnView,
};
use crate::{
    attachments,
    ui::text_input::{Span, TextInput, TextInputEvent},
};

struct InputEntry {
    entity: Entity<TextInput>,
    /// The view that last drew it (events are delivered with its info).
    view: Option<DrawnView>,
    /// When this input was last created, drawn, or interacted with.
    last_seen: Instant,
    /// Whether this input currently has keyboard focus (from focus/blur events).
    focused: bool,
    _subscription: Subscription,
}

#[derive(Default)]
pub struct Inputs {
    map: ByNode<InputEntry>,
    /// The input that last had focus: typing elsewhere is redirected to it.
    pub last_focused: Option<(String, String)>,
    /// An input asked to be focused before it existed (a plugin draws a box
    /// and focuses it in the same render, but inputs are created as the
    /// view's elements are built, after that), and when: it gets the focus
    /// once it's created, if that's within [`PENDING_FOCUS`].
    pending_focus: Option<PendingFocus>,
    /// A deferred idle sweep is already queued for after this frame.
    sweep_scheduled: bool,
}

/// Whether a focus asked for earlier is still wanted when it can be given
/// (a paired computer's view: only while its mount has the keyboard here).
pub type StillWanted = std::rc::Rc<dyn Fn(&App) -> bool>;

/// A focus waiting for its input to be created ([`focus_while`]).
struct PendingFocus {
    key: (String, String),
    at: Instant,
    still: Option<StillWanted>,
}

/// How long a focus asked for before its input exists is kept.
const PENDING_FOCUS: Duration = Duration::from_secs(2);

/// How long an empty, unfocused, undrawn input stays before a sweep drops it.
const IDLE_TTL: Duration = Duration::from_secs(120);

/// Don't bother sweeping until more than this many inputs are held.
const SWEEP_THRESHOLD: usize = 64;

impl Global for Inputs {}

/// What a plugin input held when the app restarted in place: its text, and
/// the cursor's byte offset.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InputHandoff {
    pub plugin: String,
    pub id: String,
    pub text: String,
    pub cursor: usize,
    /// Its chips (`set-input-spans`, `set-input-chips`).
    #[serde(default)]
    pub spans: Vec<Span>,
}

/// What an input held when the app restarted: text, cursor and chips.
type Held = (String, usize, Vec<Span>);

/// (plugin id, input id) -> what it held.
type Restored = HashMap<(String, String), Held>;

/// Texts handed over by the previous build, put back as each input is created.
static RESTORED: LazyLock<Mutex<Restored>> = LazyLock::new(Default::default);

/// Every input with text in it, for the restart handoff.
pub fn export(cx: &App) -> Vec<InputHandoff> {
    let Some(inputs) = cx.try_global::<Inputs>() else { return Vec::new() };
    inputs
        .map
        .iter()
        // A local plugin's input for another computer's thread
        // (`composer:remote:…`) is the user's draft and is handed over like
        // a local one; an input in another computer's own view isn't.
        .filter(|(plugin, _, _)| !crate::computers::ids::is_remote(plugin))
        .filter_map(|(plugin, id, entry)| {
            let input = entry.entity.read(cx);
            (!input.text().is_empty()).then(|| InputHandoff {
                plugin: plugin.clone(),
                id: id.clone(),
                text: input.text().to_owned(),
                cursor: input.cursor(),
                spans: input.spans().to_vec(),
            })
        })
        .collect()
}

/// Texts from the previous build (`hal restart`): each goes back into its
/// input when the plugin first draws it.
pub fn import(handed_over: Vec<InputHandoff>) {
    let mut restored = RESTORED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for h in handed_over {
        restored.insert((h.plugin, h.id), (h.text, h.cursor, h.spans));
    }
}

/// The input for `spec`, created on first use and kept in sync with it.
pub fn get_or_create(
    plugin_id: &str,
    spec: &t::InputSpec,
    view: DrawnView,
    cx: &mut App,
) -> Entity<TextInput> {
    // Drawn on every frame: finding it takes no allocation.
    if let Some(entry) = cx.default_global::<Inputs>().map.get_mut(plugin_id, &spec.id) {
        entry.view = Some(view);
        entry.last_seen = Instant::now();
        let entity = entry.entity.clone();
        entity.update(cx, |input, cx| {
            input.configure(&spec.placeholder, &spec.intercept, spec.max_lines, cx)
        });
        return entity;
    }
    let key = (plugin_id.to_owned(), spec.id.clone());
    let handed_over =
        RESTORED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&key);
    let entity = cx.new(|cx| {
        let mut input = TextInput::new(spec.placeholder.clone(), cx);
        input.configure(&spec.placeholder, &spec.intercept, spec.max_lines, cx);
        if let Some((text, cursor, spans)) = handed_over {
            input.restore(text, cursor);
            input.set_spans(spans, cx);
        }
        input
    });
    let plugin = plugin_id.to_owned();
    let input_id = spec.id.clone();
    let subscription = cx.subscribe(&entity, move |entity, event: &TextInputEvent, cx| {
        on_input_event(&plugin, &input_id, &entity, event, cx)
    });
    let focus_now = take_pending_focus(&key, cx);
    let inputs = cx.default_global::<Inputs>();
    inputs.map.insert(
        plugin_id,
        spec.id.clone(),
        InputEntry {
            entity: entity.clone(),
            view: Some(view),
            last_seen: Instant::now(),
            focused: false,
            _subscription: subscription,
        },
    );
    if !inputs.sweep_scheduled && inputs.map.iter().count() > SWEEP_THRESHOLD {
        inputs.sweep_scheduled = true;
        cx.defer(|cx| sweep_idle(Instant::now(), cx));
    }
    // The window is being drawn: focus it once that's done.
    if let Some(still) = focus_now {
        let (plugin, id) = (plugin_id.to_owned(), spec.id.clone());
        cx.defer(move |cx| {
            if still(cx) {
                focus(&plugin, &id, cx);
            }
        });
    }
    entity
}

/// The focus asked for `key` before it existed, if it's due now: asked
/// within [`PENDING_FOCUS`] and still wanted. It carries the check to make
/// again once the frame is drawn (always yes for this device's inputs).
fn take_pending_focus(key: &(String, String), cx: &mut App) -> Option<StillWanted> {
    let pending = cx.default_global::<Inputs>().pending_focus.take_if(|p| p.key == *key)?;
    let still = pending.still.unwrap_or_else(|| std::rc::Rc::new(|_| true));
    (pending.at.elapsed() < PENDING_FOCUS && still(cx)).then_some(still)
}

fn on_input_event(
    plugin: &str,
    input_id: &str,
    entity: &Entity<TextInput>,
    event: &TextInputEvent,
    cx: &mut App,
) {
    let state = {
        let input = entity.read(cx);
        t::InputState {
            id: input_id.to_owned(),
            text: input.text().to_owned(),
            cursor: input.cursor() as u32,
        }
    };
    let event = match event {
        TextInputEvent::Submit => t::UiEvent::InputSubmit(state),
        TextInputEvent::Changed => {
            if let Some(entry) = cx.default_global::<Inputs>().map.get_mut(plugin, input_id) {
                entry.last_seen = Instant::now();
            }
            t::UiEvent::InputChanged(state)
        }
        TextInputEvent::Focused => {
            let inputs = cx.default_global::<Inputs>();
            inputs.last_focused = Some((plugin.to_owned(), input_id.to_owned()));
            if let Some(entry) = inputs.map.get_mut(plugin, input_id) {
                entry.focused = true;
                entry.last_seen = Instant::now();
            }
            // Keyboard focus (⌘L, a click) moves view focus to the input's view.
            let drew =
                inputs.map.get(plugin, input_id).and_then(|e| e.view.as_ref()).map(|v| v.record.id);
            let handle = entity.focus_handle(cx);
            cx.defer(move |cx| super::screen::focus_widget(&handle, drew, cx));
            t::UiEvent::InputFocus((input_id.to_owned(), true))
        }
        TextInputEvent::Blurred => {
            if let Some(entry) = cx.default_global::<Inputs>().map.get_mut(plugin, input_id) {
                entry.focused = false;
            }
            t::UiEvent::InputFocus((input_id.to_owned(), false))
        }
        TextInputEvent::Key(key) => {
            if let Some(entry) = cx.default_global::<Inputs>().map.get_mut(plugin, input_id) {
                entry.last_seen = Instant::now();
            }
            t::UiEvent::InputKey((state, key.clone()))
        }
        TextInputEvent::SpanClicked(action) => t::UiEvent::Action(action.clone()),
        // Pasted files and pictures don't cross to another computer.
        TextInputEvent::PasteImage(_) | TextInputEvent::PastePaths(_)
            if crate::computers::ids::is_remote(plugin) =>
        {
            return;
        }
        TextInputEvent::PasteImage(image) => {
            let Some(media_type) = attachments::media_type_for_format(image.format) else {
                return;
            };
            let bytes = image.bytes.clone();
            let name = "Pasted image".to_owned();
            let task = if for_remote_thread(plugin, input_id, cx) {
                cx.background_spawn(async move {
                    let prepared = attachments::prepare_bytes(bytes, media_type)
                        .inspect_err(|err| log!("[inputs] couldn't take pasted image: {err:#}"));
                    Imported::Held(
                        prepared.into_iter().map(|(b, t)| (b, t, name.clone())).collect(),
                    )
                })
            } else {
                cx.background_spawn(async move {
                    Imported::Stored(
                        attachments::store_bytes(bytes, media_type, name)
                            .inspect_err(|err| {
                                log!("[inputs] couldn't store pasted image: {err:#}")
                            })
                            .into_iter()
                            .collect(),
                    )
                })
            };
            return deliver_attachments(plugin, input_id, task, false, cx);
        }
        TextInputEvent::PastePaths(paths) => {
            let (images, others): (Vec<_>, Vec<_>) =
                paths.iter().cloned().partition(|p| attachments::is_image(p));
            if !others.is_empty() {
                let others = others.iter().map(|p| p.plugin_path()).collect();
                dispatch_to_input(
                    plugin,
                    input_id,
                    t::UiEvent::InputPaths((input_id.to_owned(), others)),
                    cx,
                );
            }
            if !images.is_empty() {
                let memory = for_remote_thread(plugin, input_id, cx);
                import_in_background(plugin, input_id, images, None, memory, cx);
            }
            return;
        }
    };
    dispatch_to_input(plugin, input_id, event, cx);
}

/// Send `plugin` an event about its input `input_id`, with the view that
/// last drew it (none if no view did).
fn dispatch_to_input(plugin: &str, input_id: &str, event: t::UiEvent, cx: &mut App) {
    // A remote view's input (keyed by its mount, never a plugin id): to
    // its computer, never to a local plugin.
    if crate::computers::ids::is_remote(plugin) {
        return crate::computers::panels::input(plugin, event, cx);
    }
    let view = cx
        .default_global::<Inputs>()
        .map
        .get(plugin, input_id)
        .and_then(|e| e.view.as_ref().map(DrawnView::info));
    registry::dispatch(plugin, view.as_ref(), event, cx);
}

/// A text change of input `input_id` of `plugin` (a plugin, or a remote
/// view's scope key), routed as a real one is: for tests.
#[cfg(test)]
pub fn dispatch_for_test(plugin: &str, input_id: &str, cx: &mut App) {
    let state = t::InputState { id: input_id.to_owned(), text: "typed".into(), cursor: 5 };
    dispatch_to_input(plugin, input_id, t::UiEvent::InputChanged(state), cx);
}

/// Import the image files `paths` as attachments off the main thread
/// (large ones are decoded and downscaled), then send `plugin` the ones that
/// made it as `input-attachments` for `input_id`.
///
/// `called` is the plugin's name when it asked (`import-attachments`): it
/// hears back even if none made it, and the user is told about the ones
/// that didn't. `None` for image files pasted into an input: only what
/// made it is sent, and failures are just logged.
///
/// `memory`: they're for a thread on another computer, so they're held in
/// memory only (`computers::outgoing`), never copied to the data folder.
pub fn import_in_background(
    plugin: &str,
    input_id: &str,
    paths: Vec<PathBuf>,
    called: Option<String>,
    memory: bool,
    cx: &mut App,
) {
    let task = cx.background_spawn(async move {
        let mut failed = Vec::new();
        let mut fail = |path: &PathBuf, err: anyhow::Error| {
            log!("[inputs] couldn't attach {}: {err:#}", path.display());
            let name = path.file_name().unwrap_or(path.as_os_str());
            failed.push((name.to_string_lossy().into_owned(), format!("{err:#}")));
        };
        let imported = if memory {
            Imported::Held(
                paths
                    .iter()
                    .filter_map(|path| {
                        attachments::prepare_file(path).map_err(|err| fail(path, err)).ok()
                    })
                    .collect(),
            )
        } else {
            Imported::Stored(
                paths
                    .iter()
                    .filter_map(|path| {
                        attachments::import_file(path).map_err(|err| fail(path, err)).ok()
                    })
                    .collect(),
            )
        };
        (imported, failed)
    });
    let always = called.is_some();
    let plugin_id = plugin.to_owned();
    let task = cx.spawn(async move |cx| {
        let (imported, failed) = task.await;
        if let Some(name) = called
            && let Some(spec) = failure_notice(&failed)
        {
            let id = super::notifications::next_id();
            cx.update(|cx| super::notifications::notify(id, &plugin_id, &name, spec, cx));
        }
        imported
    });
    deliver_attachments(plugin, input_id, task, always, cx);
}

/// Whether `plugin`'s input `input_id` was last drawn in a view showing a
/// thread on another computer (its composer): pictures pasted into it are
/// for that computer, and held in memory only.
fn for_remote_thread(plugin: &str, input_id: &str, cx: &App) -> bool {
    drawn_for_remote(
        cx.try_global::<Inputs>()
            .and_then(|inputs| inputs.map.get(plugin, input_id))
            .and_then(|entry| entry.view.as_ref()),
    )
}

/// Whether an input drawn in `view` (none: not drawn yet) is in a view of
/// a thread on another computer.
fn drawn_for_remote(view: Option<&DrawnView>) -> bool {
    view.is_some_and(|view| {
        super::view::shows_remote_thread(&view.record.reference, &view.record.props)
    })
}

/// Pictures imported for an input.
enum Imported {
    /// Copied into the data folder (`attachments::store_bytes`).
    Stored(Vec<attachments::Attachment>),
    /// Fit for sending and still to be held in memory, on the main thread
    /// (bytes, type, name): for another computer's thread.
    Held(Vec<(Vec<u8>, String, String)>),
}

/// What to tell the user about images that couldn't be attached (name,
/// why); `None` if there are none.
fn failure_notice(failed: &[(String, String)]) -> Option<t::NotificationSpec> {
    let title = match failed {
        [] => return None,
        [(name, _)] => format!("Couldn't attach {name}"),
        _ => format!("Couldn't attach {} images", failed.len()),
    };
    let body = failed.iter().map(|(name, why)| format!("{name}: {why}")).collect::<Vec<_>>();
    Some(t::NotificationSpec {
        key: String::new(),
        kind: "attachments.failed".into(),
        level: t::NotificationLevel::Warning,
        title,
        body: Some(body.join("\n")),
        open: None,
        actions: Vec::new(),
        sticky: false,
    })
}

/// Once `task` has stored them, send `plugin` the attachments as
/// `input-attachments` for `input_id`: `always`, or only if there are any.
fn deliver_attachments(
    plugin: &str,
    input_id: &str,
    task: gpui::Task<Imported>,
    always: bool,
    cx: &mut App,
) {
    let (plugin, input_id) = (plugin.to_owned(), input_id.to_owned());
    cx.spawn(async move |cx| {
        let imported = task.await;
        cx.update(|cx| {
            let imported = match imported {
                Imported::Stored(stored) => stored,
                Imported::Held(prepared) => crate::computers::outgoing::hold_all(prepared, cx),
            };
            if imported.is_empty() && !always {
                return;
            }
            let imported = imported.iter().map(to_wit_attachment).collect();
            let event = t::UiEvent::InputAttachments((input_id.clone(), imported));
            dispatch_to_input(&plugin, &input_id, event, cx);
        });
    })
    .detach();
}

/// Route an intercepted keystroke to the focused plugin input, if it wants it.
/// For a remote panel's input (whose `intercept` keys don't cross the wire),
/// `escape` hands the keyboard back to the remote view itself so view keys
/// work after leaving the input.
pub fn intercept(key: &str, window: &mut gpui::Window, cx: &mut App) -> bool {
    let focused = cx.try_global::<Inputs>().and_then(|inputs| {
        inputs
            .map
            .iter()
            .find(|(_, _, e)| e.entity.focus_handle(cx).is_focused(window))
            .map(|(plugin, _, e)| (plugin.to_owned(), e.entity.clone()))
    });
    match focused {
        Some((plugin, input)) => {
            if input.update(cx, |input, cx| input.intercept_key(key, cx)) {
                return true;
            }
            // In a pane, Esc leaves a computer's input for its view; in a
            // window (a computer's Settings) it closes the window, as Esc
            // in this Mac's own does.
            if key == "escape"
                && crate::computers::ids::is_remote(&plugin)
                && !super::root::modal_open(cx)
                && let Some(view) = cx.try_global::<super::screen::Screen>().and_then(|s| s.focused)
            {
                super::screen::focus_view_itself(view, window, cx);
                return true;
            }
            false
        }
        None => false,
    }
}

pub fn entity(plugin: &str, id: &str, cx: &mut App) -> Option<Entity<TextInput>> {
    cx.default_global::<Inputs>().map.get(plugin, id).map(|e| e.entity.clone())
}

pub fn with_window(cx: &mut App, f: impl FnOnce(&mut gpui::Window, &mut App)) {
    if let Some(window) = cx.windows().into_iter().next() {
        window.update(cx, |_, window, cx| f(window, cx)).ok();
    }
}

/// Give an input the keyboard, and move view focus to the view that drew it.
/// Moving keyboard focus alone isn't enough: when the input already has it
/// (focus moved to another view without taking the keyboard, e.g. a click on
/// something that isn't focusable), there's no `Focused` event to do it.
pub fn focus(plugin: &str, id: &str, cx: &mut App) {
    focus_while(plugin, id, None, cx);
}

/// [`focus`], for an input that may not exist yet. If it doesn't, the
/// focus waits for it to be created, and is given then only if `still`
/// says it's wanted (a paired computer's view still has the keyboard):
/// the user may have moved on meanwhile.
pub fn focus_while(plugin: &str, id: &str, still: Option<StillWanted>, cx: &mut App) {
    let inputs = cx.default_global::<Inputs>();
    let Some(entry) = inputs.map.get(plugin, id) else {
        // Not created yet: it gets the focus when it is (`get_or_create`).
        let key = (plugin.to_owned(), id.to_owned());
        inputs.pending_focus = Some(PendingFocus { key, at: Instant::now(), still });
        return;
    };
    inputs.pending_focus = None;
    let (input, drew) = (entry.entity.clone(), entry.view.as_ref().map(|v| v.record.id));
    let handle = input.focus_handle(cx);
    with_window(cx, |window, cx| window.focus(&handle, cx));
    super::screen::focus_widget(&handle, drew, cx);
}

/// `select-input`: give an input the keyboard with all its text selected.
pub fn select(plugin: &str, id: &str, cx: &mut App) {
    focus(plugin, id, cx);
    if let Some(input) = entity(plugin, id, cx) {
        with_window(cx, |window, cx| {
            input.update(cx, |input, cx| input.select_everything(window, cx))
        });
    }
}

/// Focus the input the user typed in last (when typing lands elsewhere).
/// Whether the input the user last typed in was drawn in the last frame.
pub fn last_is_drawn(cx: &mut App) -> bool {
    let Some((plugin, id)) = cx.default_global::<Inputs>().last_focused.clone() else {
        return false;
    };
    entity(&plugin, &id, cx)
        .is_some_and(|input| super::screen::is_drawn(&input.focus_handle(cx), cx))
}

pub fn focus_last(cx: &mut App) -> Option<Entity<TextInput>> {
    let (plugin, id) = cx.default_global::<Inputs>().last_focused.clone()?;
    let input = entity(&plugin, &id, cx)?;
    focus(&plugin, &id, cx);
    Some(input)
}

fn with_restored<R>(f: impl FnOnce(&mut Restored) -> R) -> R {
    let mut restored = RESTORED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let out = f(&mut restored);
    drop(restored);
    out
}

pub fn set_text(plugin: &str, id: &str, text: &str, cx: &mut App) {
    let Some(input) = entity(plugin, id, cx) else {
        let key = (plugin.to_owned(), id.to_owned());
        let val = (!text.is_empty()).then(|| (text.to_owned(), text.len(), Vec::new()));
        with_restored(|restored| match val {
            Some(v) => {
                restored.insert(key, v);
            }
            None => {
                restored.remove(&key);
            }
        });
        return;
    };
    let text = text.to_owned();
    with_window(cx, move |window, cx| {
        input.update(cx, |input, cx| input.set_text(text, window, cx));
    });
}

/// A remote view's input taking its merged text from a new tree
/// (`computers::panels`). Nothing changes when it has that text already.
/// One the user is typing in keeps their text unless `forced` (its
/// plugin set it). No edit goes back: the computer has this text. One not
/// drawn yet starts with it.
pub fn take_remote_text(plugin: &str, id: &str, text: &str, forced: bool, cx: &mut App) {
    let Some(input) = entity(plugin, id, cx) else {
        return set_text(plugin, id, text, cx);
    };
    if input.read(cx).text() == text {
        return;
    }
    let text = text.to_owned();
    with_window(cx, move |window, cx| {
        if !forced && input.focus_handle(cx).is_focused(window) {
            return;
        }
        input.update(cx, |input, cx| input.set_text_quietly(text, window, cx));
    });
}

pub fn replace_range(plugin: &str, id: &str, range: Range<usize>, text: &str, cx: &mut App) {
    let Some(input) = entity(plugin, id, cx) else {
        let key = (plugin.to_owned(), id.to_owned());
        with_restored(|restored| {
            let (buf, cursor, spans) =
                restored.entry(key.clone()).or_insert_with(|| (String::new(), 0, Vec::new()));
            let start = buf.floor_char_boundary(range.start.min(buf.len()));
            let end = buf.floor_char_boundary(range.end.min(buf.len()).max(start));
            buf.replace_range(start..end, text);
            *cursor = start + text.len();
            spans.clear();
            if buf.is_empty() {
                restored.remove(&key);
            }
        });
        return;
    };
    let text = text.to_owned();
    with_window(cx, move |window, cx| {
        input.update(cx, |input, cx| input.replace_range(range, &text, window, cx));
    });
}

/// Draw ranges of an input's text as chips (`set-input-spans`, `set-input-chips`).
pub fn set_chips(plugin: &str, id: &str, chips: Vec<t::InputChip>, cx: &mut App) {
    let spans: Vec<Span> = chips
        .into_iter()
        .map(|c| Span { range: c.start as usize..c.end as usize, action: c.action, label: c.label })
        .collect();
    let Some(input) = entity(plugin, id, cx) else {
        let key = (plugin.to_owned(), id.to_owned());
        with_restored(|restored| match restored.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                entry.get_mut().2 = spans;
            }
            std::collections::hash_map::Entry::Vacant(entry) if !spans.is_empty() => {
                entry.insert((String::new(), 0, spans));
            }
            std::collections::hash_map::Entry::Vacant(_) => {}
        });
        return;
    };
    input.update(cx, |input, cx| input.set_spans(spans, cx));
}

/// Drop idle inputs that hold nothing the user would lose: empty text, no
/// IME composition, unfocused, not drawn in the last frame, and untouched for
/// at least [`IDLE_TTL`].
fn sweep_idle(now: Instant, cx: &mut App) {
    if !cx.has_global::<Inputs>() {
        return;
    }
    cx.global_mut::<Inputs>().sweep_scheduled = false;
    let mut focused_handles = Vec::new();
    for window in cx.windows() {
        let Ok(handle) = window.update(cx, |_, window, cx| window.focused(cx)) else {
            // Inside a window update: skip rather than risk dropping a focused input.
            return;
        };
        if let Some(handle) = handle {
            focused_handles.push(handle);
        }
    }
    let stale: Vec<(String, String)> = {
        let Some(inputs) = cx.try_global::<Inputs>() else { return };
        inputs
            .map
            .iter()
            .filter_map(|(plugin, id, entry)| {
                if now.saturating_duration_since(entry.last_seen) < IDLE_TTL || entry.focused {
                    return None;
                }
                if inputs
                    .pending_focus
                    .as_ref()
                    .is_some_and(|p| p.key.0 == *plugin && p.key.1 == *id)
                {
                    return None;
                }
                let handle = entry.entity.focus_handle(cx);
                if focused_handles.contains(&handle) || super::screen::is_drawn(&handle, cx) {
                    return None;
                }
                let input = entry.entity.read(cx);
                (input.text().is_empty() && !input.has_marked_text() && !input.has_history())
                    .then(|| (plugin.clone(), id.clone()))
            })
            .collect()
    };
    if stale.is_empty() {
        return;
    }
    let inputs = cx.default_global::<Inputs>();
    for (plugin, id) in stale {
        inputs.map.take(&plugin, &id);
    }
}

#[cfg(test)]
mod tests {
    /// A restart hands over a local plugin's input for another computer's
    /// thread (the user's draft), never an input in that computer's view.
    #[gpui::test]
    fn the_handoff_keeps_drafts_for_other_computers_not_their_views(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let server = "0123456789abcdef";
            let mount = crate::computers::panels::scope_key(server, 3);
            for (plugin, id) in [
                ("hal.composer", format!("composer:remote:{server}:t1")),
                ("hal.composer", "composer:5d2c-local".to_owned()),
                (mount.as_str(), "search".to_owned()),
            ] {
                let entity = cx.new(|cx| {
                    let mut input = TextInput::new("", cx);
                    input.restore(format!("typed in {id}"), 0);
                    input
                });
                let entry = InputEntry {
                    entity,
                    view: None,
                    last_seen: Instant::now(),
                    focused: false,
                    _subscription: gpui::Subscription::new(|| {}),
                };
                cx.default_global::<Inputs>().map.insert(plugin, id, entry);
            }
            let mut ids: Vec<String> = export(cx).into_iter().map(|h| h.id).collect();
            ids.sort();
            assert_eq!(ids, ["composer:5d2c-local", &format!("composer:remote:{server}:t1")]);
        });
    }

    /// A remote view's input text that comes before the input is drawn is
    /// what it starts with.
    #[gpui::test]
    fn a_remote_inputs_text_waits_for_the_input(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let mount = crate::computers::panels::scope_key("0123456789abcdef", 41);
            super::take_remote_text(&mount, "prompt", "Saved prompt", false, cx);
            let key = (mount.clone(), "prompt".to_owned());
            let held = with_restored(|restored| restored.remove(&key));
            assert_eq!(held.map(|(text, ..)| text).as_deref(), Some("Saved prompt"));
        });
    }

    /// A drawn remote input takes its computer's text, forced or not,
    /// without an edit going back to that computer; the same text again
    /// changes nothing.
    #[gpui::test]
    fn a_remote_inputs_new_text_sends_no_edit_back(cx: &mut gpui::TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;
        let _window = cx.add_empty_window();
        let edits = Rc::new(Cell::new(0));
        let mount = crate::computers::panels::scope_key("0123456789abcdef", 42);
        let input = cx.update(|cx| {
            let entity = cx.new(|cx| TextInput::new("", cx));
            let counted = Rc::clone(&edits);
            let subscription = cx.subscribe(&entity, move |_, event: &TextInputEvent, _| {
                if matches!(event, TextInputEvent::Changed) {
                    counted.set(counted.get() + 1);
                }
            });
            let entry = InputEntry {
                entity: entity.clone(),
                view: None,
                last_seen: Instant::now(),
                focused: false,
                _subscription: subscription,
            };
            cx.default_global::<Inputs>().map.insert(&mount, "prompt".to_owned(), entry);
            entity
        });
        for (text, forced) in [("Saved prompt", true), ("Saved prompt", true), ("Next", false)] {
            cx.update(|cx| super::take_remote_text(&mount, "prompt", text, forced, cx));
            cx.run_until_parked();
            assert_eq!(cx.read(|cx| input.read(cx).text().to_owned()), text);
        }
        assert_eq!(edits.get(), 0, "no edit goes back to the computer");
    }

    #[gpui::test]
    fn a_queued_focus_its_mount_lost_meanwhile_isnt_given(cx: &mut gpui::TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;
        cx.update(|cx| {
            let key = ("remote:b1:9".to_owned(), "search".to_owned());
            // A paired computer's view asked before its input was drawn,
            // while its mount had the keyboard here.
            let has_keyboard = Rc::new(Cell::new(true));
            let still = Rc::clone(&has_keyboard);
            super::focus_while(&key.0, &key.1, Some(Rc::new(move |_| still.get())), cx);
            // The user went to a pane of this device's before it drew.
            has_keyboard.set(false);
            assert!(super::take_pending_focus(&key, cx).is_none());
            // Asked again while it has the keyboard: given, with the check
            // to make again once drawn.
            has_keyboard.set(true);
            let still = Rc::clone(&has_keyboard);
            super::focus_while(&key.0, &key.1, Some(Rc::new(move |_| still.get())), cx);
            let check = super::take_pending_focus(&key, cx).expect("due");
            has_keyboard.set(false);
            assert!(!check(cx));
            // This device's own inputs wait unconditionally, as before.
            super::focus("hal.palette", "palette", cx);
            let own = ("hal.palette".to_owned(), "palette".to_owned());
            assert!(super::take_pending_focus(&own, cx).is_some_and(|check| check(cx)));
        });
    }

    use super::*;

    #[test]
    fn failed_imports_make_one_notice() {
        assert!(failure_notice(&[]).is_none());
        let one = failure_notice(&[("a.png".into(), "couldn't decode image".into())]).unwrap();
        assert_eq!(one.title, "Couldn't attach a.png");
        assert_eq!(one.body.as_deref(), Some("a.png: couldn't decode image"));
        assert!(matches!(one.level, t::NotificationLevel::Warning));
        let two = failure_notice(&[("a.png".into(), "x".into()), ("b.gif".into(), "y".into())]);
        let two = two.unwrap();
        assert_eq!(two.title, "Couldn't attach 2 images");
        assert_eq!(two.body.as_deref(), Some("a.png: x\nb.gif: y"));
    }

    /// A paste goes to memory when its input is in a view of a remote
    /// thread (the composer under it, by its `thread` prop), to disk when
    /// it's a local thread's, or the input wasn't drawn yet.
    #[test]
    fn pastes_into_a_remote_threads_composer_stay_in_memory() {
        let drawn = |reference: &str, props: &str| DrawnView {
            record: super::super::screen::ViewRecord {
                id: 1,
                plugin: "hal.composer".into(),
                surface: "composer".into(),
                reference: reference.to_owned().into(),
                props: props.to_owned().into(),
                parent: None,
                slot: "".into(),
            },
            size: (100., 100.),
        };
        let remote = r#"{"thread":"remote:0123456789abcdef:t1"}"#;
        assert!(drawn_for_remote(Some(&drawn("", remote))));
        assert!(drawn_for_remote(Some(&drawn("thread:remote:0123456789abcdef:t1", "{}"))));
        assert!(!drawn_for_remote(Some(&drawn("", r#"{"thread":"5d2c-uuid"}"#))));
        assert!(!drawn_for_remote(None));
    }

    /// Pictures imported for another computer's thread are held in memory:
    /// nothing is written to the data folder's attachments.
    #[test]
    fn imports_for_another_computer_stay_in_memory() {
        let dir = std::env::temp_dir().join(format!("hal-import-mem-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot.png");
        // A 1x1 PNG.
        std::fs::write(
            &png,
            [
                0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44,
                0x52, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1f, 0x15, 0xc4, 0x89, 0, 0, 0, 0x0a,
                0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0, 1, 0, 0, 5, 0, 1, 0x0d, 0x0a, 0x2d,
                0xb4, 0, 0, 0, 0, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
            ],
        )
        .unwrap();
        let stored = || {
            std::fs::read_dir(crate::store::attachments_dir())
                .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let before = stored();
        let app = registry::tests::bare_app();
        app.update(|cx| {
            import_in_background("hal.composer", "import:1:t", vec![png.clone()], None, true, cx);
        });
        app.run_until_parked();
        app.update(|cx| {
            let held = cx.global::<crate::computers::outgoing::Outgoing>();
            assert!(held.bytes() > 0, "held in memory");
        });
        // No file of this import (others' tests may store their own).
        let new: Vec<_> = stored().into_iter().filter(|p| !before.contains(p)).collect();
        assert!(
            new.iter()
                .all(|p| std::fs::read(p).ok().as_deref() != std::fs::read(&png).ok().as_deref()),
            "{new:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[gpui::test]
    fn sweep_idle_drops_old_empty_unfocused_inputs_and_keeps_active_ones(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let base = Instant::now();
            let sweep_at = base + IDLE_TTL;

            // 180 empty, unfocused, old inputs -> should all be swept.
            for i in 0..180 {
                let entity = cx.new(|cx| TextInput::new("", cx));
                let entry = InputEntry {
                    entity,
                    view: None,
                    last_seen: base,
                    focused: false,
                    _subscription: gpui::Subscription::new(|| {}),
                };
                cx.default_global::<Inputs>().map.insert(
                    "hal.composer",
                    format!("empty:{i}"),
                    entry,
                );
            }

            // 10 old inputs with unsent draft text -> must stay.
            for i in 0..10 {
                let entity = cx.new(|cx| {
                    let mut input = TextInput::new("", cx);
                    input.restore(format!("draft {i}"), 0);
                    input
                });
                let entry = InputEntry {
                    entity,
                    view: None,
                    last_seen: base,
                    focused: false,
                    _subscription: gpui::Subscription::new(|| {}),
                };
                cx.default_global::<Inputs>().map.insert(
                    "hal.composer",
                    format!("draft:{i}"),
                    entry,
                );
            }

            // 10 old empty inputs that are focused -> must stay.
            for i in 0..10 {
                let entity = cx.new(|cx| TextInput::new("", cx));
                let entry = InputEntry {
                    entity,
                    view: None,
                    last_seen: base,
                    focused: true,
                    _subscription: gpui::Subscription::new(|| {}),
                };
                cx.default_global::<Inputs>().map.insert(
                    "hal.composer",
                    format!("focused:{i}"),
                    entry,
                );
            }

            // 1 recent empty unfocused input -> must stay.
            let recent_entity = cx.new(|cx| TextInput::new("", cx));
            cx.default_global::<Inputs>().map.insert(
                "hal.composer",
                "recent".to_owned(),
                InputEntry {
                    entity: recent_entity,
                    view: None,
                    last_seen: sweep_at - Duration::from_secs(10),
                    focused: false,
                    _subscription: gpui::Subscription::new(|| {}),
                },
            );

            assert_eq!(cx.global::<Inputs>().map.iter().count(), 201);
            sweep_idle(sweep_at, cx);
            assert_eq!(cx.global::<Inputs>().map.iter().count(), 21);

            let inputs = cx.global::<Inputs>();
            for i in 0..180 {
                assert!(inputs.map.get("hal.composer", &format!("empty:{i}")).is_none());
            }
            for i in 0..10 {
                assert!(inputs.map.get("hal.composer", &format!("draft:{i}")).is_some());
                assert!(inputs.map.get("hal.composer", &format!("focused:{i}")).is_some());
            }
            assert!(inputs.map.get("hal.composer", "recent").is_some());
        });
    }

    #[gpui::test]
    fn writing_to_a_swept_input_restores_text_and_chips_on_recreation(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let base = Instant::now();
            let plugin = "hal.composer";
            let id = "composer:swept-draft-test";
            let entity = cx.new(|cx| TextInput::new("", cx));
            cx.default_global::<Inputs>().map.insert(
                plugin,
                id.to_owned(),
                InputEntry {
                    entity,
                    view: None,
                    last_seen: base,
                    focused: false,
                    _subscription: gpui::Subscription::new(|| {}),
                },
            );
            sweep_idle(base + IDLE_TTL, cx);
            assert!(super::entity(plugin, id, cx).is_none());

            // Mutations against the swept input are buffered in RESTORED.
            set_text(plugin, id, "hello", cx);
            replace_range(plugin, id, 5..5, " world", cx);
            set_chips(
                plugin,
                id,
                vec![t::InputChip { start: 0, end: 5, action: "open".into(), label: "hi".into() }],
                cx,
            );

            // Re-creating the input restores text, cursor, and chips.
            let spec = t::InputSpec {
                id: id.to_owned(),
                placeholder: String::new(),
                intercept: Vec::new(),
                max_lines: 0,
            };
            let view = DrawnView {
                record: super::super::screen::ViewRecord {
                    id: 1,
                    plugin: plugin.into(),
                    surface: "composer".into(),
                    reference: "".into(),
                    props: "{}".into(),
                    parent: None,
                    slot: "".into(),
                },
                size: (100., 100.),
            };
            let recreated = get_or_create(plugin, &spec, view, cx);
            let input = recreated.read(cx);
            assert_eq!(input.text(), "hello world");
            assert_eq!(input.cursor(), 11);
            assert_eq!(input.spans().len(), 1);
            assert_eq!(input.spans()[0].range, 0..5);
        });
    }

    #[gpui::test]
    fn sweep_idle_preserves_hand_cleared_history_but_drops_set_text_cleared(
        app: &mut gpui::TestAppContext,
    ) {
        let win = app.add_empty_window();
        win.update(|window, cx| {
            let base = Instant::now();
            // Hand-cleared draft: has undo history -> must NOT be swept.
            let hand_cleared = cx.new(|cx| TextInput::new("", cx));
            hand_cleared.update(cx, |input, cx| {
                input.insert("draft", window, cx);
                input.replace_range(0..5, "", window, cx);
            });
            assert!(hand_cleared.read(cx).text().is_empty());
            assert!(hand_cleared.read(cx).has_history());

            // Sent composer cleared via set_text(""): history is empty -> MUST be swept.
            let sent_cleared = cx.new(|cx| TextInput::new("", cx));
            sent_cleared.update(cx, |input, cx| {
                input.insert("sent", window, cx);
                input.set_text("", window, cx);
            });
            assert!(sent_cleared.read(cx).text().is_empty());
            assert!(!sent_cleared.read(cx).has_history());

            let inputs = cx.default_global::<Inputs>();
            inputs.map.insert(
                "hal.composer",
                "hand-cleared".to_owned(),
                InputEntry {
                    entity: hand_cleared,
                    view: None,
                    last_seen: base,
                    focused: false,
                    _subscription: gpui::Subscription::new(|| {}),
                },
            );
            inputs.map.insert(
                "hal.composer",
                "sent-cleared".to_owned(),
                InputEntry {
                    entity: sent_cleared,
                    view: None,
                    last_seen: base,
                    focused: false,
                    _subscription: gpui::Subscription::new(|| {}),
                },
            );
        });
        app.update(|cx| {
            sweep_idle(Instant::now() + IDLE_TTL, cx);
            let inputs = cx.global::<Inputs>();
            assert!(inputs.map.get("hal.composer", "hand-cleared").is_some());
            assert!(inputs.map.get("hal.composer", "sent-cleared").is_none());
        });
    }
}
