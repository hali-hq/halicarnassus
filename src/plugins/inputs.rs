//! Native text inputs owned by plugins, keyed by plugin id, then input id.
//! The text lives here, so it survives re-renders and plugin hot reloads.

use std::{
    collections::HashMap,
    ops::Range,
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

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
    pending_focus: Option<((String, String), Instant)>,
}

/// How long a focus asked for before its input exists is kept.
const PENDING_FOCUS: Duration = Duration::from_secs(2);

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
        // An input for another computer's thread (`composer:remote:…`)
        // isn't handed over: the handoff is written to disk.
        .filter(|(_, id, _)| !id.contains(crate::computers::ids::PREFIX))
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
    let inputs = cx.default_global::<Inputs>();
    let focus_now = inputs
        .pending_focus
        .take_if(|(k, _)| *k == key)
        .is_some_and(|(_, at)| at.elapsed() < PENDING_FOCUS);
    inputs.map.insert(
        plugin_id,
        spec.id.clone(),
        InputEntry { entity: entity.clone(), view: Some(view), _subscription: subscription },
    );
    // The window is being drawn: focus it once that's done.
    if focus_now {
        let (plugin, id) = (plugin_id.to_owned(), spec.id.clone());
        cx.defer(move |cx| focus(&plugin, &id, cx));
    }
    entity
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
        TextInputEvent::Changed => t::UiEvent::InputChanged(state),
        TextInputEvent::Focused => {
            let inputs = cx.default_global::<Inputs>();
            inputs.last_focused = Some((plugin.to_owned(), input_id.to_owned()));
            // Keyboard focus (⌘L, a click) moves view focus to the input's view.
            let drew =
                inputs.map.get(plugin, input_id).and_then(|e| e.view.as_ref()).map(|v| v.record.id);
            let handle = entity.focus_handle(cx);
            cx.defer(move |cx| super::screen::focus_widget(&handle, drew, cx));
            t::UiEvent::InputFocus((input_id.to_owned(), true))
        }
        TextInputEvent::Blurred => t::UiEvent::InputFocus((input_id.to_owned(), false)),
        TextInputEvent::Key(key) => t::UiEvent::InputKey((state, key.clone())),
        TextInputEvent::SpanClicked(action) => t::UiEvent::Action(action.clone()),
        TextInputEvent::PasteImage(image) => {
            let Some(media_type) = attachments::media_type_for_format(image.format) else {
                return;
            };
            let bytes = image.bytes.clone();
            let task = cx.background_spawn(async move {
                attachments::store_bytes(bytes, media_type, "Pasted image".into())
                    .inspect_err(|err| log!("[inputs] couldn't store pasted image: {err:#}"))
                    .into_iter()
                    .collect()
            });
            return deliver_attachments(plugin, input_id, task, false, cx);
        }
        TextInputEvent::PastePaths(paths) => {
            let (images, others): (Vec<_>, Vec<_>) =
                paths.iter().cloned().partition(|p| attachments::is_image(p));
            if !others.is_empty() {
                let others = others.iter().map(|p| p.display().to_string()).collect();
                dispatch_to_input(
                    plugin,
                    input_id,
                    t::UiEvent::InputPaths((input_id.to_owned(), others)),
                    cx,
                );
            }
            if !images.is_empty() {
                import_in_background(plugin, input_id, images, None, cx);
            }
            return;
        }
    };
    dispatch_to_input(plugin, input_id, event, cx);
}

/// Send `plugin` an event about its input `input_id`, with the view that
/// last drew it (none if no view did).
fn dispatch_to_input(plugin: &str, input_id: &str, event: t::UiEvent, cx: &mut App) {
    let view = cx
        .default_global::<Inputs>()
        .map
        .get(plugin, input_id)
        .and_then(|e| e.view.as_ref().map(DrawnView::info));
    registry::dispatch(plugin, view.as_ref(), event, cx);
}

/// Import the image files `paths` as attachments off the main thread
/// (large ones are decoded and downscaled), then send `plugin` the ones that
/// made it as `input-attachments` for `input_id`.
///
/// `called` is the plugin's name when it asked (`import-attachments`): it
/// hears back even if none made it, and the user is told about the ones
/// that didn't. `None` for image files pasted into an input: only what
/// made it is sent, and failures are just logged.
pub fn import_in_background(
    plugin: &str,
    input_id: &str,
    paths: Vec<PathBuf>,
    called: Option<String>,
    cx: &mut App,
) {
    let task = cx.background_spawn(async move {
        let mut failed = Vec::new();
        let imported = paths
            .iter()
            .filter_map(|path| {
                attachments::import_file(path)
                    .inspect_err(|err| {
                        log!("[inputs] couldn't attach {}: {err:#}", path.display());
                        let name = path.file_name().unwrap_or(path.as_os_str());
                        failed.push((name.to_string_lossy().into_owned(), format!("{err:#}")));
                    })
                    .ok()
            })
            .collect();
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
    task: gpui::Task<Vec<attachments::Attachment>>,
    always: bool,
    cx: &mut App,
) {
    let (plugin, input_id) = (plugin.to_owned(), input_id.to_owned());
    cx.spawn(async move |cx| {
        let imported = task.await;
        if imported.is_empty() && !always {
            return;
        }
        let imported = imported.iter().map(to_wit_attachment).collect();
        cx.update(|cx| {
            let event = t::UiEvent::InputAttachments((input_id.clone(), imported));
            dispatch_to_input(&plugin, &input_id, event, cx);
        });
    })
    .detach();
}

/// Route an intercepted keystroke to the focused plugin input, if it wants it.
pub fn intercept(key: &str, window: &mut gpui::Window, cx: &mut App) -> bool {
    let focused = cx.try_global::<Inputs>().and_then(|inputs| {
        inputs
            .map
            .iter()
            .map(|(_, _, e)| e)
            .find(|e| e.entity.focus_handle(cx).is_focused(window))
            .map(|e| e.entity.clone())
    });
    match focused {
        Some(input) => input.update(cx, |input, cx| input.intercept_key(key, cx)),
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
    let inputs = cx.default_global::<Inputs>();
    let Some(entry) = inputs.map.get(plugin, id) else {
        // Not created yet: it gets the focus when it is (`get_or_create`).
        inputs.pending_focus = Some(((plugin.to_owned(), id.to_owned()), Instant::now()));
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

pub fn set_text(plugin: &str, id: &str, text: &str, cx: &mut App) {
    let Some(input) = entity(plugin, id, cx) else {
        return;
    };
    let text = text.to_owned();
    with_window(cx, move |window, cx| {
        input.update(cx, |input, cx| input.set_text(text, window, cx));
    });
}

pub fn replace_range(plugin: &str, id: &str, range: Range<usize>, text: &str, cx: &mut App) {
    let Some(input) = entity(plugin, id, cx) else {
        return;
    };
    let text = text.to_owned();
    with_window(cx, move |window, cx| {
        input.update(cx, |input, cx| input.replace_range(range, &text, window, cx));
    });
}

/// Draw ranges of an input's text as chips (`set-input-spans`, `set-input-chips`).
pub fn set_chips(plugin: &str, id: &str, chips: Vec<t::InputChip>, cx: &mut App) {
    let Some(input) = entity(plugin, id, cx) else {
        return;
    };
    let spans = chips
        .into_iter()
        .map(|c| Span { range: c.start as usize..c.end as usize, action: c.action, label: c.label })
        .collect();
    input.update(cx, |input, cx| input.set_spans(spans, cx));
}

#[cfg(test)]
mod tests {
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
}
