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
/// An inline drawing is no taller than this: a tall one shows narrower.
const MAX_INLINE_HEIGHT: f32 = 800.;

/// The window's keys: (name, title, defaults).
const KEYS: [(&str, &str, &[&str]); 8] = [
    ("diagram-zoom-in", "Diagram: Zoom in", &["cmd-=", "="]),
    ("diagram-zoom-out", "Diagram: Zoom out", &["cmd--", "-"]),
    ("diagram-fit", "Diagram: Fit to the window", &["cmd-0", "0"]),
    ("diagram-left", "Diagram: Look left", &["left", "h"]),
    ("diagram-right", "Diagram: Look right", &["right", "l"]),
    ("diagram-up", "Diagram: Look up", &["up", "k"]),
    ("diagram-down", "Diagram: Look down", &["down", "j"]),
    ("diagram-copy", "Diagram: Copy its source", &["c"]),
];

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
}

impl Plugin for Diagrams {
    fn manifest(&self) -> Manifest {
        let manifest = manifest(ID, "Diagrams")
            .description("Mermaid diagrams and Vega-Lite charts, drawn natively in messages")
            .panel(FENCE, "Diagram")
            .window(EXPANDED, "Diagram", WindowSize::Dialog)
            .fence("mermaid", FENCE)
            .fence("vega-lite", FENCE)
            .fence("vegalite", FENCE);
        KEYS.iter()
            .fold(manifest, |m, (name, title, defaults)| m.key(name, title, defaults))
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // What we draw is our own; the window's hints show its keys.
        interests::subscribe(&[Interest::all(Topic::Keybindings), Interest::all(Topic::Views)]);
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
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::KeybindingsChanged => {
                self.keys = None;
                host::request_render();
            }
            HostEvent::ViewsChanged if self.expanded.is_some() && !is_open() => {
                self.focused = None;
            }
            _ => {}
        }
    }
}

impl Diagrams {
    fn render_fence(&mut self, view: &ViewInfo) -> El {
        let Some((lang, source)) = props(&view.props) else {
            return div();
        };
        let entry = self.entry(&lang, &source);
        let key = entry.key;
        let header = header(entry, key);
        let body = match &entry.drawn {
            Ok(d) => {
                let (w, h) = (d.scene.width, d.scene.height);
                // As wide as the message allows, no wider than actual size,
                // and no taller than `MAX_INLINE_HEIGHT`.
                let max_w = w.min(w * MAX_INLINE_HEIGHT / h.max(1.));
                let picture = vector(&scene_name(key, false), &d.scene)
                    .w_full()
                    .max_w(max_w)
                    .aspect_ratio(w / h);
                div().w_full().p(12.).flex_row().justify_center().child(picture)
            }
            Err(why) => not_drawn(&entry.source, why),
        };
        block().child(header).child(body)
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
            Err(why) => div()
                .flex_1()
                .min_h_0()
                .scroll_y()
                .id("expanded-source")
                .child(not_drawn(&entry.source, why)),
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
            .child(ghost_button("Copy source").on_click(format!("copy:{:016x}", entry.key)))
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

    fn copy(&self, key: u64) {
        if let Some(entry) = self.cache.iter().find(|e| e.key == key) {
            host::copy_to_clipboard(&entry.source);
        }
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

fn is_open() -> bool {
    host::views().iter().any(|v| v.plugin == ID && v.surface == EXPANDED && v.slot == "modal")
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
        .rounded(8.)
        .border(1.)
        .border_color("border")
        .bg("code-bg")
        .overflow_hidden()
}

/// What it is, and its buttons: expand (when drawn) and copy.
fn header(entry: &Entry, key: u64) -> El {
    let drawn = entry.drawn.is_ok();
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
                })
                .child(
                    icon_button("copy").on_click(format!("copy:{key:016x}")).tooltip("Copy source"),
                ),
        )
}

/// A block that isn't drawn: its source, and why not.
fn not_drawn(source: &str, why: &str) -> El {
    div()
        .w_full()
        .flex_col()
        .child(
            div()
                .w_full()
                .px(12.)
                .py(8.)
                .mono()
                .text_size(12.5)
                .line_height(1.5)
                .text_color("text")
                .scroll_x()
                .id("source")
                .child(sel_text(source.to_owned()).nowrap()),
        )
        .child(
            div()
                .px(12.)
                .py(6.)
                .border_t(1.)
                .border_color("border")
                .text_xs()
                .text_color("text-faint")
                .child(text(format!("Not drawn: {why}"))),
        )
}

export_plugin!(Diagrams);
