//! `hal.diagrams`: diagrams and charts drawn natively where markdown shows
//! ```` ```mermaid ```` and ```` ```vega-lite ```` blocks: in messages,
//! plans and files, from any provider.
//!
//! The plugin claims those fence languages (`fence-info`), so the host
//! mounts its `fence` panel in each closed block's place with the block's
//! language and source. Each block is drawn once (parse, measure, lay out:
//! see [`diagram`]) into a `contain` vector scene, cached by a hash of its
//! source, and shown scaled to the message's width. Its header expands it
//! into the `expanded` window, where the host pans and zooms it (`pan-zoom`)
//! and our keys do the same; and copies its source.
//!
//! A block it can't draw (a kind not done yet, a syntax error) shows its
//! source with a one-line note saying why. Hotspots (`click` in Mermaid)
//! that are app references or web addresses open in the app; others come
//! back as actions.

pub mod diagram;
pub mod mermaid;
pub mod vegalite;

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};

use diagram::{Diagram, Drawn, Measure};
use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

const ID: &str = "hal.diagrams";
/// Mounted in a block's place.
const FENCE: &str = "fence";
/// One block full size, over the window.
const EXPANDED: &str = "expanded";
/// Blocks kept drawn. A long thread's worth; the oldest go first.
const CACHE: usize = 96;
/// An inline drawing is no taller than this: a tall one shows narrower…
const MAX_INLINE_HEIGHT: f32 = 800.;
/// …but height-capping alone won't shrink it below this share of actual size,
/// so a very tall diagram scrolls vertically with the message rather than
/// turning into a narrow strip. Width always scales down to fit the pane.
const MIN_HEIGHT_SCALE: f32 = 0.75;
/// Phone inline caps: keep tall diagrams within roughly half a phone viewport
/// (tapping opens the native full-screen pinch-zoom viewer).
const PHONE_MAX_INLINE_HEIGHT: f32 = 380.;
const PHONE_MIN_HEIGHT_SCALE: f32 = 0.55;
/// Space around an inline drawing.
const INLINE_PAD: f32 = 12.;
/// Tighter inset on phones to preserve horizontal width.
const PHONE_INLINE_PAD: f32 = 10.;
/// Minimum touch-target size on phones, in px (dp).
const PHONE_TOUCH_TARGET: f32 = 44.;
/// A block's frame (`block`).
const BORDER: f32 = 1.;
/// Pixel density for PNG clipboard export.
const PNG_SCALE: f32 = 2.;
/// How long the "Copied" confirmation stays on the button.
const COPIED_MS: u32 = 1500;

/// The window's keys: (name, title, defaults).
const KEYS: [(&str, &str, &[&str]); 9] = [
    ("diagram-zoom-in", "Diagram: Zoom in", &["cmd-=", "="]),
    ("diagram-zoom-out", "Diagram: Zoom out", &["cmd--", "-"]),
    ("diagram-fit", "Diagram: Fit to the window", &["cmd-0", "0"]),
    ("diagram-left", "Diagram: Look left", &["left", "h"]),
    ("diagram-right", "Diagram: Look right", &["right", "l"]),
    ("diagram-up", "Diagram: Look up", &["up", "k"]),
    ("diagram-down", "Diagram: Look down", &["down", "j"]),
    ("diagram-copy", "Diagram: Copy its source", &["c"]),
    ("diagram-copy-png", "Diagram: Copy as PNG", &["p"]),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum CopyKind {
    Source,
    Png,
}

/// Brief confirmation on whichever copy button was just pressed.
struct Copied {
    key: u64,
    kind: CopyKind,
    token: String,
}

/// A block, drawn or not.
struct Entry {
    key: u64,
    lang: String,
    source: String,
    drawn: Drawn,
}

#[derive(Default)]
struct Diagrams {
    /// Drawn blocks, the most recently shown last.
    cache: Vec<Entry>,
    /// The block the window shows.
    expanded: Option<u64>,
    /// The keys bound to `KEYS` now, once asked.
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// The window view last given the keyboard: once per opening.
    focused: Option<u64>,
    /// Last copy confirmation, cleared when its timer fires.
    copied: Option<Copied>,
}

impl Plugin for Diagrams {
    fn manifest(&self) -> Manifest {
        let manifest = manifest(ID, "Diagrams")
            .description("Mermaid diagrams and Vega-Lite charts, drawn natively in messages")
            .panel(FENCE, "Diagram")
            .window(EXPANDED, "Diagram", WindowSize::Dialog)
            .fence("mermaid", FENCE)
            .fence("vega-lite", FENCE)
            .fence("vegalite", FENCE)
            .skill(
                "diagrams",
                "Use before drawing a diagram or chart in a reply: which ```mermaid \
                 (flowchart, sequenceDiagram) and ```vega-lite features this app draws natively \
                 in the conversation, and how to write them so they read well.",
                include_str!("skill.md"),
            );
        KEYS.iter()
            .fold(manifest, |m, (name, title, defaults)| m.key(name, title, defaults))
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // What we draw is our own; the window's hints show its keys (the
        // blocks in messages say for themselves that they need nothing).
        interests::subscribe(&[Interest::all(Topic::Keybindings)]);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            EXPANDED => self.render_expanded(view),
            _ => self.render_fence(view),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Action(action) => {
                let (name, arg) = action.split_once(':').unwrap_or((&action, ""));
                let key = u64::from_str_radix(arg, 16).ok();
                match (name, key) {
                    ("expand", Some(key)) => self.expand(key),
                    ("copy", Some(key)) => self.copy(key),
                    ("copy-png", Some(key)) => self.copy_png(key),
                    // Hotspots that aren't links (`click X call f()`): nothing yet.
                    _ => {}
                }
            }
            UiEvent::InputKey((input, key)) if input.id.is_empty() => {
                let name = KEYS
                    .iter()
                    .map(|(name, ..)| *name)
                    .find(|name| self.keys_of(name).contains(&key));
                if let Some(name) = name {
                    self.run(name);
                }
            }
            UiEvent::Timer(token) if self.copied.as_ref().is_some_and(|c| c.token == token) => {
                self.copied = None;
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        if let HostEvent::KeybindingsChanged = event {
            self.keys = None;
            host::request_render();
        }
    }
}

impl Diagrams {
    fn render_fence(&mut self, view: &ViewInfo) -> El {
        // A block draws only from its props: nothing in the app re-renders it.
        interests::subscribe_view(view.id, &[]);
        let Some((lang, source)) = props(&view.props) else {
            return div();
        };
        let key = key_of(&lang, &source);
        let copied = self.copied_kind(key);
        let form_factor = view.form_factor;
        let entry = self.entry(&lang, &source);
        fence_card(entry, copied, form_factor, |d| vector(&scene_name(entry.key, false), &d.scene))
    }

    fn render_expanded(&mut self, view: &ViewInfo) -> El {
        self.sync_keys();
        if self.focused != Some(view.id) {
            self.focused = Some(view.id);
            host::focus_view_itself(view.id);
        }
        let entry = self.expanded.and_then(|key| self.cache.iter().find(|e| e.key == key));
        let Some(entry) = entry else {
            return div()
                .size_full()
                .flex_col()
                .items_center()
                .justify_center()
                .text_color("text-faint")
                .child(text("Nothing to show"));
        };
        let stage = match &entry.drawn {
            Ok(d) => div()
                .flex_1()
                .min_h_0()
                .w_full()
                .bg("code-bg")
                .child(vector(&scene_name(entry.key, true), &d.scene).size_full().pan_zoom()),
            Err(why) => div().flex_1().min_h_0().scroll_y().id("expanded-source").child(not_drawn(
                &entry.source,
                why,
                view.form_factor,
            )),
        };
        div().size_full().flex_col().child(stage).child(self.hints(entry))
    }

    /// The window's footer: what the keys do.
    fn hints(&self, entry: &Entry) -> El {
        let key = |name: &str| {
            self.keys_of(name).first().map(|k| util::pretty_keys(k)).unwrap_or_default()
        };
        let hint = |keys: String, what: &str| {
            div()
                .flex_row()
                .gap(6.)
                .items_center()
                .child(text(keys).mono().text_color("text-muted"))
                .child(text(what.to_owned()))
        };
        let drawn = entry.drawn.is_ok();
        let copied = self.copied_kind(entry.key);
        let copied_png = copied == Some(CopyKind::Png);
        let copied_source = copied == Some(CopyKind::Source);
        div()
            .flex_row()
            .items_center()
            .gap(16.)
            .px(14.)
            .py(8.)
            .border_t(1.)
            .border_color("border")
            .text_xs()
            .text_color("text-faint")
            .child(text(kind_of(entry)).text_color("text-muted"))
            .child(div().flex_1())
            .child(hint(
                format!("{} {}", key("diagram-zoom-in"), key("diagram-zoom-out")),
                "zoom (or pinch, ⌘-scroll)",
            ))
            .child(hint(key("diagram-fit"), "fit (or double-click)"))
            .child(hint("← ↑ → ↓".into(), "look about (or drag)"))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(4.)
                    .when(drawn, |d| {
                        d.child(
                            ghost_button(if copied_png { "Copied PNG" } else { "Copy PNG" })
                                .when(copied_png, |b| b.text_color("success"))
                                .on_click(format!("copy-png:{:016x}", entry.key)),
                        )
                    })
                    .child(
                        ghost_button(if copied_source { "Copied" } else { "Copy source" })
                            .when(copied_source, |b| b.text_color("success"))
                            .on_click(format!("copy:{:016x}", entry.key)),
                    ),
            )
    }

    /// The block `lang`/`source`, drawn now if it's new, as the newest.
    fn entry(&mut self, lang: &str, source: &str) -> &Entry {
        let key = key_of(lang, source);
        if let Some(ix) = self.cache.iter().position(|e| e.key == key) {
            let entry = self.cache.remove(ix);
            self.cache.push(entry);
        } else {
            let drawn = draw(lang, source, &mut diagram::Host);
            self.cache.push(Entry { key, lang: lang.to_owned(), source: source.to_owned(), drawn });
            if self.cache.len() > CACHE {
                let old = self.cache.remove(0);
                host::clear_vector_scene(&scene_name(old.key, false));
                host::clear_vector_scene(&scene_name(old.key, true));
            }
        }
        self.cache.last().expect("just pushed")
    }

    fn expand(&mut self, key: u64) {
        if !self.cache.iter().any(|e| e.key == key) {
            return;
        }
        self.expanded = Some(key);
        self.focused = None;
        host::open_modal(&format!("{ID}/{EXPANDED}"), "{}");
    }

    fn copy(&mut self, key: u64) {
        let Some(source) = self.cache.iter().find(|e| e.key == key).map(|e| e.source.clone())
        else {
            return;
        };
        host::copy_to_clipboard(&source);
        self.mark_copied(key, CopyKind::Source);
    }

    fn copy_png(&mut self, key: u64) {
        let Some(scene) = self
            .cache
            .iter()
            .find(|e| e.key == key)
            .and_then(|e| e.drawn.as_ref().ok())
            .map(|d| d.scene.clone())
        else {
            return;
        };
        let bg = Color::Token(diagram::look::LABEL_BG.into());
        match host::rasterize_vector_scene(&scene, PNG_SCALE, Some(&bg)) {
            Ok(png) => {
                host::copy_image_to_clipboard(&png);
                self.mark_copied(key, CopyKind::Png);
            }
            Err(err) => {
                host::log(&format!("couldn't copy diagram as PNG: {err}"));
                if let Err(notify_err) = host::notify(&NotificationSpec {
                    kind: "diagrams.copy-png-failed".into(),
                    level: NotificationLevel::Error,
                    title: "Couldn't copy diagram as PNG".into(),
                    body: Some(err),
                    ..Default::default()
                }) {
                    host::log(&format!("couldn't notify PNG copy failure: {notify_err}"));
                }
            }
        }
    }

    fn mark_copied(&mut self, key: u64, kind: CopyKind) {
        let token = timer_token("copied");
        host::set_timer(COPIED_MS, &token);
        self.copied = Some(Copied { key, kind, token });
    }

    fn copied_kind(&self, key: u64) -> Option<CopyKind> {
        self.copied.as_ref().filter(|c| c.key == key).map(|c| c.kind)
    }

    fn run(&mut self, name: &str) {
        let Some(key) = self.expanded else { return };
        let op = match name {
            "diagram-zoom-in" => VectorZoomOp::ZoomIn,
            "diagram-zoom-out" => VectorZoomOp::ZoomOut,
            "diagram-fit" => VectorZoomOp::Fit,
            "diagram-left" => VectorZoomOp::PanLeft,
            "diagram-right" => VectorZoomOp::PanRight,
            "diagram-up" => VectorZoomOp::PanUp,
            "diagram-down" => VectorZoomOp::PanDown,
            "diagram-copy" => return self.copy(key),
            "diagram-copy-png" => return self.copy_png(key),
            _ => return,
        };
        host::vector_zoom(&scene_name(key, true), op);
    }

    /// Read the keys once, and claim them while the window has the keyboard.
    fn sync_keys(&mut self) {
        if self.keys.is_some() {
            return;
        }
        let keys: Vec<_> = KEYS.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect();
        // Before the first render `keys-for` has nothing: try again then.
        if keys.iter().all(|(_, k)| k.is_empty()) {
            return;
        }
        host::set_view_keys(&keys.iter().flat_map(|(_, k)| k.iter().cloned()).collect::<Vec<_>>());
        self.keys = Some(keys);
    }

    fn keys_of(&self, name: &str) -> Vec<String> {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map(|(_, k)| k.clone())
            .unwrap_or_default()
    }
}

/// The widest an inline `w` x `h` drawing shows: at most actual size, and
/// narrowed for tall drawings so they stay within the inline height cap down
/// to the minimum height scale. The container's `w_full()` always shrinks it
/// further to fit the message pane.
fn inline_max_width(w: f32, h: f32, form_factor: FormFactor) -> f32 {
    let (max_h, min_scale) = match form_factor {
        FormFactor::Phone => (PHONE_MAX_INLINE_HEIGHT, PHONE_MIN_HEIGHT_SCALE),
        FormFactor::Desktop | FormFactor::Tablet => (MAX_INLINE_HEIGHT, MIN_HEIGHT_SCALE),
    };
    w * (max_h / h).clamp(min_scale, 1.)
}

/// Draw a block in `lang`.
pub fn draw(lang: &str, source: &str, m: &mut dyn Measure) -> Drawn {
    match lang.to_ascii_lowercase().as_str() {
        "mermaid" => mermaid::draw(source, m),
        "vega-lite" | "vegalite" => vegalite::draw(source, m),
        other => Err(format!("“{other}” blocks aren't drawn.")),
    }
}

/// The fence panel's props: `{"lang", "source"}`.
fn props(props: &str) -> Option<(String, String)> {
    let value = json::Value::parse(props)?;
    let lang = value.get("lang")?.as_str()?.to_owned();
    let source = value.get("source")?.as_str()?.to_owned();
    Some((lang, source))
}

fn key_of(lang: &str, source: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    lang.to_ascii_lowercase().hash(&mut hasher);
    source.hash(&mut hasher);
    hasher.finish()
}

/// The scene a block is drawn as: one for messages, another for the window,
/// so zooming the window leaves the message alone.
fn scene_name(key: u64, expanded: bool) -> String {
    format!("{}-{key:016x}", if expanded { "x" } else { "d" })
}

fn kind_of(entry: &Entry) -> String {
    match &entry.drawn {
        Ok(Diagram { kind, .. }) => format!("{} · {kind}", entry.lang),
        Err(_) => entry.lang.clone(),
    }
}

/// A block's frame, like a code block's.
fn block() -> El {
    div()
        .w_full()
        .flex_col()
        .rounded(ui::CARD_RADIUS)
        .border(BORDER)
        .border_color("border")
        .bg("code-bg")
        .overflow_hidden()
}

/// Assemble a fence card from its header and either the drawn diagram (built
/// via `make_picture`, sized to the form factor's inline width cap) or its
/// error card (`not_drawn`). Separated from `host::set_vector_scene` so unit
/// tests can verify desktop, tablet and phone trees without host imports.
fn fence_card(
    entry: &Entry,
    copied: Option<CopyKind>,
    form_factor: FormFactor,
    make_picture: impl FnOnce(&Diagram) -> El,
) -> El {
    let pad = match form_factor {
        FormFactor::Phone => PHONE_INLINE_PAD,
        FormFactor::Desktop | FormFactor::Tablet => INLINE_PAD,
    };
    let body = match &entry.drawn {
        Ok(d) => {
            let (w, h) = (d.scene.width.max(1.), d.scene.height.max(1.));
            let max_w = inline_max_width(w, h, form_factor);
            let picture = make_picture(d).w_full().max_w(max_w).aspect_ratio(w / h);
            div().w_full().p(pad).flex_row().justify_center().child(picture)
        }
        Err(why) => not_drawn(&entry.source, why, form_factor),
    };
    block().child(header(entry, copied, form_factor)).child(body)
}

/// What it is, and its buttons: desktop offers expand, copy as PNG (when drawn),
/// and copy source; phone and tablet offer 44 px expand (when drawn, handled
/// natively by the phone's full-screen viewer) and copy buttons, omitting
/// copy-png (dropped on remote clients).
fn header(entry: &Entry, copied: Option<CopyKind>, form_factor: FormFactor) -> El {
    match form_factor {
        FormFactor::Phone | FormFactor::Tablet => {
            touch_header(entry, copied == Some(CopyKind::Source))
        }
        FormFactor::Desktop => desktop_header(entry, copied),
    }
}

fn touch_header(entry: &Entry, copied_source: bool) -> El {
    let key = entry.key;
    let drawn = entry.drawn.is_ok();
    let copy_btn = div()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(5.)
        .min_h(PHONE_TOUCH_TARGET)
        .px(10.)
        .rounded(ui::MENU_ITEM_RADIUS)
        .text_size(13.)
        .medium()
        .text_color(if copied_source { "success" } else { "text-faint" })
        .on_click(format!("copy:{key:016x}"))
        .child(icon(if copied_source { "check" } else { "copy" }).size(16.))
        .child(text(if copied_source { "Copied" } else { "Copy" }).nowrap());
    let actions = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(2.)
        .when(drawn, |d| {
            d.child(
                div()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .min_w(PHONE_TOUCH_TARGET)
                    .min_h(PHONE_TOUCH_TARGET)
                    .rounded(ui::MENU_ITEM_RADIUS)
                    .text_color("text-faint")
                    .on_click(expand_vector_action(&scene_name(key, false)))
                    .tooltip("Expand")
                    .child(icon("maximize").size(16.)),
            )
        })
        .child(copy_btn);
    div()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .min_h(PHONE_TOUCH_TARGET)
        .pl(12.)
        .pr(4.)
        .border_b(1.)
        .border_color("border")
        .child(
            text(kind_of(entry))
                .text_size(13.)
                .medium()
                .text_color("text-faint")
                .truncate()
                .flex_1()
                .min_w_0(),
        )
        .child(actions)
}

fn desktop_header(entry: &Entry, copied: Option<CopyKind>) -> El {
    let key = entry.key;
    let drawn = entry.drawn.is_ok();
    let copied_source = copied == Some(CopyKind::Source);
    let copied_png = copied == Some(CopyKind::Png);
    div()
        .flex_row()
        .items_center()
        .justify_between()
        .pl(12.)
        .pr(6.)
        .py(2.)
        .border_b(1.)
        .border_color("border")
        .text_xs()
        .text_color("text-faint")
        .child(text(kind_of(entry)))
        .child(
            div()
                .flex_row()
                .gap(2.)
                .when(drawn, |d| {
                    d.child(
                        icon_button("maximize")
                            .on_click(format!("expand:{key:016x}"))
                            .tooltip("Expand"),
                    )
                    .child(
                        icon_button(if copied_png { "check" } else { "image" })
                            .when(copied_png, |b| b.text_color("success"))
                            .on_click(format!("copy-png:{key:016x}"))
                            .tooltip(if copied_png { "Copied PNG" } else { "Copy as PNG" }),
                    )
                })
                .child(
                    icon_button(if copied_source { "check" } else { "copy" })
                        .when(copied_source, |b| b.text_color("success"))
                        .on_click(format!("copy:{key:016x}"))
                        .tooltip(if copied_source { "Copied source" } else { "Copy source" }),
                ),
        )
}

/// A block that isn't drawn: its source, and why not.
fn not_drawn(source: &str, why: &str, form_factor: FormFactor) -> El {
    let (source_py, source_size) = match form_factor {
        FormFactor::Phone => (10., 14.),
        FormFactor::Desktop | FormFactor::Tablet => (8., 12.5),
    };
    let source_box = div()
        .w_full()
        .px(12.)
        .py(source_py)
        .mono()
        .text_size(source_size)
        .line_height(1.5)
        .text_color("text")
        .scroll_x_only()
        .id("source")
        .child(sel_text(source.to_owned()).nowrap());
    let footer = match form_factor {
        FormFactor::Phone => div()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(12.)
            .py(8.)
            .border_t(1.)
            .border_color("border")
            .text_size(13.)
            .text_color("text-muted")
            .child(icon("alert").size(14.).flex_none())
            .child(text(format!("Not drawn: {why}")).flex_1().min_w_0()),
        FormFactor::Desktop | FormFactor::Tablet => div()
            .px(12.)
            .py(6.)
            .border_t(1.)
            .border_color("border")
            .text_xs()
            .text_color("text-faint")
            .child(text(format!("Not drawn: {why}"))),
    };
    div().w_full().flex_col().child(source_box).child(footer)
}

export_plugin!(Diagrams);

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(lang: &str, source: &str) -> Entry {
        let key = key_of(lang, source);
        let drawn = draw(lang, source, &mut diagram::Estimate);
        Entry { key, lang: lang.to_owned(), source: source.to_owned(), drawn }
    }

    fn click_actions(el: El) -> Vec<String> {
        el.into_nodes()
            .into_iter()
            .flat_map(|n| n.on)
            .filter(|h| h.event == EventKind::Click)
            .map(|h| h.action)
            .collect()
    }

    fn texts(el: El) -> Vec<String> {
        el.into_nodes()
            .into_iter()
            .filter_map(|n| match n.kind {
                NodeKind::Text(spec) => Some(spec.content),
                _ => None,
            })
            .collect()
    }

    fn icons(el: El) -> Vec<String> {
        el.into_nodes()
            .into_iter()
            .filter_map(|n| match n.kind {
                NodeKind::Icon(name) => Some(name),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn inline_max_width_caps_actual_size_and_tall_drawings() {
        // Desktop & tablet: capped at actual width; tall drawings capped at 800 down to 0.75.
        for ff in [FormFactor::Desktop, FormFactor::Tablet] {
            assert_eq!(inline_max_width(300., 200., ff), 300.);
            assert_eq!(inline_max_width(1400., 200., ff), 1400.);
            assert_eq!(inline_max_width(300., 1000., ff), 240.);
            assert_eq!(inline_max_width(300., 4000., ff), 300. * MIN_HEIGHT_SCALE);
        }

        // Phone: tall drawings cap tighter at 380 down to 0.55 so they don't swallow a screen.
        assert_eq!(inline_max_width(300., 200., FormFactor::Phone), 300.);
        assert_eq!(inline_max_width(300., 600., FormFactor::Phone), 190.);
        assert_eq!(inline_max_width(300., 2000., FormFactor::Phone), 300. * PHONE_MIN_HEIGHT_SCALE);
    }

    #[test]
    fn touch_header_omits_desktop_only_buttons_and_uses_touch_target() {
        let entry = sample_entry("mermaid", "flowchart LR\n  A --> B");
        assert!(entry.drawn.is_ok());

        let desktop = click_actions(header(&entry, None, FormFactor::Desktop));
        assert_eq!(desktop.len(), 3);
        assert!(desktop[0].starts_with("expand:"));
        assert!(desktop[1].starts_with("copy-png:"));
        assert!(desktop[2].starts_with("copy:"));

        let expected_expand = format!("app:expand-vector:d-{:016x}", entry.key);
        for ff in [FormFactor::Phone, FormFactor::Tablet] {
            let touch_el = header(&entry, None, ff);
            assert_eq!(
                click_actions(touch_el.clone()),
                vec![expected_expand.clone(), format!("copy:{:016x}", entry.key)]
            );
            assert_eq!(icons(touch_el.clone()), vec!["maximize", "copy"]);
            assert!(texts(touch_el.clone()).contains(&"Copy".to_owned()));
            // Touch target: header, expand button, and copy button all carry min_h(44.),
            // and the icon-only expand button carries min_w(44.).
            let nodes = touch_el.into_nodes();
            let min_heights: Vec<f32> = nodes
                .iter()
                .flat_map(|n| &n.style)
                .filter_map(|s| match s {
                    Style::MinH(Length::Px(px)) => Some(*px),
                    _ => None,
                })
                .collect();
            assert!(min_heights.len() >= 3 && min_heights.iter().all(|&h| h >= PHONE_TOUCH_TARGET));
            let expand_has_min_w = nodes
                .iter()
                .filter(|n| {
                    n.on.iter().any(|h| h.event == EventKind::Click && h.action == expected_expand)
                })
                .flat_map(|n| &n.style)
                .any(|s| matches!(s, Style::MinW(Length::Px(px)) if *px >= PHONE_TOUCH_TARGET));
            assert!(expand_has_min_w);

            // Copied state swaps only the copy icon and label, keeping expand.
            let copied_el = header(&entry, Some(CopyKind::Source), ff);
            assert_eq!(icons(copied_el.clone()), vec!["maximize", "check"]);
            assert!(texts(copied_el).contains(&"Copied".to_owned()));
        }
    }

    #[test]
    fn drawn_fence_card_uses_form_factor_padding_and_max_width() {
        let entry = sample_entry("mermaid", "flowchart TD\n  A --> B\n  B --> C");
        let diagram = entry.drawn.as_ref().expect("sample flowchart should draw");

        let body_padding_and_max_w = |ff: FormFactor| {
            let card = fence_card(&entry, None, ff, |_| div());
            let nodes = card.into_nodes();
            let pads: Vec<f32> = nodes
                .iter()
                .flat_map(|n| &n.style)
                .filter_map(|s| match s {
                    Style::P(px) => Some(*px),
                    _ => None,
                })
                .collect();
            let max_ws: Vec<f32> = nodes
                .iter()
                .flat_map(|n| &n.style)
                .filter_map(|s| match s {
                    Style::MaxW(Length::Px(px)) => Some(*px),
                    _ => None,
                })
                .collect();
            (pads, max_ws)
        };

        let (w, h) = (diagram.scene.width.max(1.), diagram.scene.height.max(1.));
        let (phone_pads, phone_max_ws) = body_padding_and_max_w(FormFactor::Phone);
        assert_eq!(phone_pads, vec![PHONE_INLINE_PAD]);
        assert_eq!(phone_max_ws, vec![inline_max_width(w, h, FormFactor::Phone)]);

        for ff in [FormFactor::Desktop, FormFactor::Tablet] {
            let (pads, max_ws) = body_padding_and_max_w(ff);
            assert_eq!(pads, vec![INLINE_PAD]);
            assert_eq!(max_ws, vec![inline_max_width(w, h, ff)]);
        }
    }

    #[test]
    fn phone_error_card_includes_alert_icon_and_reason() {
        let entry = sample_entry("mermaid", "gantt\n  title nope");
        assert!(entry.drawn.is_err());

        let phone_card = fence_card(&entry, None, FormFactor::Phone, |_| div());
        assert_eq!(icons(phone_card.clone()), vec!["copy", "alert"]);
        let all_text = texts(phone_card);
        assert!(all_text.iter().any(|t| t.starts_with("Not drawn:")));
        assert!(all_text.iter().any(|t| t.contains("gantt")));
    }
}
