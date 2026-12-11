//! `hal.diagrams`: diagrams and charts drawn natively where markdown shows
//! ```` ```mermaid ```` and ```` ```vega-lite ```` blocks: in messages,
//! plans and files, from any provider.
//!
//! The plugin claims those fence languages (`fence-info`), so the host
//! mounts its `fence` panel in each closed block's place with the block's
//! language and source. Each block is drawn once (parse, measure, lay out:
//! see [`diagram`]) into a `contain` vector scene, cached by a hash of its
//! source, and shown scaled to the message's width. Its header expands it
//! over the whole window (`expanded`), where the host pans and zooms it
//! (`pan-zoom`) and our keys do the same; and copies its source. There ← and
//! → (or a strip of small drawings) step through every diagram in the
//! thread it came from (see [`gallery`]).
//!
//! A block it can't draw (a kind not done yet, a syntax error) shows its
//! source with a one-line note saying why. Hotspots (`click` in Mermaid)
//! that are app references or web addresses open in the app; others come
//! back as actions.

pub mod diagram;
pub mod gallery;
pub mod mermaid;
pub mod vegalite;

use diagram::{Diagram, Drawn, Measure};
use gallery::{Slide, key_of};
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
/// The most blocks the expanded view steps through, nearest the one
/// expanded. Only the ones on screen are drawn (see `draw_shown`).
const GALLERY_MAX: usize = 48;
/// A drawing in the expanded view's strip, and the space between them.
const THUMB_W: f32 = 144.;
const THUMB_H: f32 = 72.;
const THUMB_GAP: f32 = 8.;
/// Space either side of the strip.
const STRIP_PAD: f32 = 24.;
/// An inline drawing is no taller than this: a tall one shows narrower…
const MAX_INLINE_HEIGHT: f32 = 800.;
/// …but height-capping alone won't shrink it below this share of actual size,
/// so a very tall diagram scrolls vertically with the message rather than
/// turning into a narrow strip. Width always scales down to fit the pane.
const MIN_HEIGHT_SCALE: f32 = 0.75;
/// Charts laid out to the pane's width (tall horizontal bars, stacked
/// dashboards) get a much taller budget so their typography isn't shrunk.
const MAX_CHART_INLINE_HEIGHT: f32 = 1600.;
/// Phone inline caps: keep tall diagrams within roughly half a phone viewport
/// (tapping opens the native full-screen pinch-zoom viewer).
const PHONE_MAX_INLINE_HEIGHT: f32 = 380.;
const PHONE_MIN_HEIGHT_SCALE: f32 = 0.55;
/// Space around an inline drawing (desktop/tablet).
const INLINE_PAD: f32 = 16.;
/// Tighter inset on phones to preserve horizontal width.
const PHONE_INLINE_PAD: f32 = 10.;
/// Card corner radius for drawn figures.
const FIGURE_RADIUS: f32 = 12.;
/// Minimum touch-target size on phones, in px (dp).
const PHONE_TOUCH_TARGET: f32 = 44.;
/// A block's frame (`block`).
const BORDER: f32 = 1.;
/// Width bucket step for responsive chart layout, so tiny pane jitters don't
/// re-lay out the chart.
const WIDTH_BUCKET: f32 = 32.;
/// Default desktop chart width before the view reports its measured width.
const DEFAULT_CHART_WIDTH: f32 = 640.;
/// Pixel density for PNG clipboard export.
const PNG_SCALE: f32 = 2.;
/// How long the "Copied" confirmation stays on the button.
const COPIED_MS: u32 = 1500;

/// The window's keys: (name, title, defaults).
/// ← and → step between diagrams, as they step between files in `hal.preview`.
const KEYS: [(&str, &str, &[&str]); 11] = [
    ("diagram-prev", "Diagram: Previous in the thread", &["left"]),
    ("diagram-next", "Diagram: Next in the thread", &["right"]),
    ("diagram-zoom-in", "Diagram: Zoom in", &["cmd-=", "="]),
    ("diagram-zoom-out", "Diagram: Zoom out", &["cmd--", "-"]),
    ("diagram-fit", "Diagram: Fit to the window", &["cmd-0", "0"]),
    ("diagram-left", "Diagram: Look left", &["shift-left", "h"]),
    ("diagram-right", "Diagram: Look right", &["shift-right", "l"]),
    ("diagram-up", "Diagram: Look up", &["up", "shift-up", "k"]),
    ("diagram-down", "Diagram: Look down", &["down", "shift-down", "j"]),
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

/// Max cached width buckets per `(key, slot)` so two split panes showing the
/// same chart at different widths never thrash each other, while continuous
/// window resizes still stay bounded and never evict other diagrams.
const MAX_SLOT_WIDTHS: usize = 2;

/// Which view class owns a cache slot for a given block `key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CacheSlot {
    Default,
    Desktop,
    Tablet,
    Phone,
}

/// A block, drawn or not.
struct Entry {
    key: u64,
    lang: String,
    source: String,
    slot: CacheSlot,
    /// Quantized target width used to lay out a responsive chart, if any.
    width_bucket: Option<u32>,
    drawn: Drawn,
}

#[derive(Default)]
struct Diagrams {
    /// Drawn blocks, the most recently shown last.
    cache: Vec<Entry>,
    /// What the expanded view steps through, by key: the thread's blocks in
    /// order, or just the one expanded when it isn't in a thread.
    gallery: Vec<Slide>,
    /// Which of them it shows.
    index: usize,
    /// The thread last expanded from, read item by item.
    scan: gallery::ThreadScan,
    /// The keys bound to `KEYS`.
    keys: keys::ViewKeys,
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
            // Opened only full-window (`host::open_fullscreen`); as a viewer
            // it stays out of ⌘K and pane pickers, as `hal.preview` does.
            .panel(EXPANDED, "Diagram")
            .viewer(ID, EXPANDED)
            .fence("mermaid", FENCE)
            .fence("vega-lite", FENCE)
            .fence("vegalite", FENCE)
            .skill(
                "diagrams",
                "Lists which Mermaid flowchart/sequence and Vega-Lite chart/dashboard features \
                 this app draws natively in replies, and how to write them. Use whenever creating \
                 a diagram, architecture flowchart, sequence diagram, chart, graph, plot, or \
                 metrics dashboard.",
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

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Action(action) => {
                let (name, arg) = action.split_once(':').unwrap_or((&action, ""));
                let key = u64::from_str_radix(arg, 16).ok();
                match (name, key) {
                    ("expand", Some(key)) => self.expand(key, view.map(|v| v.id)),
                    ("go", Some(key)) => self.go(key),
                    ("copy", Some(key)) => self.copy(key),
                    ("copy-png", Some(key)) => self.copy_png(key),
                    ("close", _) => host::close_modal(),
                    // Hotspots that aren't links (`click X call f()`): nothing yet.
                    _ => {}
                }
            }
            UiEvent::InputKey((input, key)) if input.id.is_empty() => {
                if let Some(name) = self.keys.resolve(&KEYS, &input, &key) {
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
            self.keys.invalidate();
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
        let pad = match form_factor {
            FormFactor::Phone => PHONE_INLINE_PAD,
            FormFactor::Desktop | FormFactor::Tablet => INLINE_PAD,
        };
        let slot = cache_slot(&lang, form_factor);
        let target_width = chart_target_width(&lang, view.width, pad, form_factor);
        // On desktop, skip laying out a new chart on the initial unmeasured
        // frame (`view.width <= 0`): the host measures `w_full()` and
        // immediately re-renders at the real pane width.
        if slot == CacheSlot::Desktop && target_width.is_none() {
            if let Some(entry) = self.cache.iter().rev().find(|e| e.key == key && e.slot == slot) {
                let name = scene_name(entry.key, false, entry.slot, entry.width_bucket);
                return fence_card(entry, copied, form_factor, |d| vector(&name, &d.scene));
            }
            return block(true).h(220.);
        }
        let entry = self.entry(&lang, &source, slot, target_width);
        let name = scene_name(entry.key, false, entry.slot, entry.width_bucket);
        fence_card(entry, copied, form_factor, |d| vector(&name, &d.scene))
    }

    fn render_expanded(&mut self, view: &ViewInfo) -> El {
        // Its title row leaves room for the window's controls, but none in
        // full screen, which comes as a `views` change. Only this view:
        // the blocks in messages don't care.
        interests::subscribe_view(
            view.id,
            &[Interest::all(Topic::Keybindings), Interest::all(Topic::Views)],
        );
        self.sync_keys();
        if self.focused != Some(view.id) {
            self.focused = Some(view.id);
            host::focus_view_itself(view.id);
        }
        self.draw_shown(view.width);
        let entry = self.expanded().and_then(|key| {
            self.cache.iter().find(|e| e.key == key && e.slot == CacheSlot::Default)
        });
        let Some(entry) = entry else {
            return div()
                .size_full()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(12.)
                .bg("surface")
                .text_color("text-faint")
                .child(text("Nothing to show"))
                .child(ghost_button("Close").on_click("close"));
        };
        let stage = match &entry.drawn {
            Ok(d) => div().flex_1().min_h_0().w_full().bg(diagram::look::CARD_BG).child(
                vector(&scene_name(entry.key, true, CacheSlot::Default, None), &d.scene)
                    .size_full()
                    .pan_zoom(),
            ),
            Err(why) => div().flex_1().min_h_0().scroll_y().id("expanded-source").child(not_drawn(
                &entry.source,
                why,
                view.form_factor,
            )),
        };
        let total = self.gallery.len();
        div()
            .size_full()
            .flex_col()
            .bg("surface")
            .child(top_bar(entry, (total > 1).then_some((self.index, total))))
            .child(stage)
            .when(total > 1, |d| d.child(self.strip(view.width)))
            .child(self.hints(entry))
    }

    /// The gallery, small, as many as fit around the one shown.
    fn strip(&self, width: f32) -> El {
        let shown = gallery::window(self.gallery.len(), self.index, thumbs_fitting(width));
        div()
            .flex_none()
            .flex_row()
            .justify_center()
            .gap(THUMB_GAP)
            .px(STRIP_PAD)
            .py(10.)
            .border_t(1.)
            .border_color("border")
            .children(self.gallery[shown.clone()].iter().zip(shown).filter_map(|(slide, ix)| {
                let entry = self
                    .cache
                    .iter()
                    .find(|e| e.key == slide.key && e.slot == CacheSlot::Default)?;
                Some(thumb(entry, ix == self.index, |d| {
                    // The default-width scene: a block scrolled out of view
                    // hasn't set it, and inline responsive renders stay separate.
                    vector(&scene_name(entry.key, false, CacheSlot::Default, None), &d.scene)
                }))
            }))
    }

    /// Draw what the expanded view shows (the strip's blocks, then the
    /// current one, so it's dropped last). Only those: drawing a long
    /// thread's whole gallery at once could push the blocks other panes
    /// show out of the cache, and blank them.
    fn draw_shown(&mut self, width: f32) {
        let gallery = std::mem::take(&mut self.gallery);
        let strip = if gallery.len() > 1 {
            gallery::window(gallery.len(), self.index, thumbs_fitting(width))
        } else {
            0..0
        };
        for slide in strip.chain(self.index..=self.index).filter_map(|ix| gallery.get(ix)) {
            self.entry(&slide.lang, &slide.source, CacheSlot::Default, None);
        }
        self.gallery = gallery;
    }

    /// The window's footer: what the keys do.
    fn hints(&self, entry: &Entry) -> El {
        let key = keys::pretty;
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
            .child(div().flex_1())
            .when(self.gallery.len() > 1, |d| {
                d.child(hint(format!("{} {}", key("diagram-prev"), key("diagram-next")), "switch"))
            })
            .child(hint(
                format!("{} {}", key("diagram-zoom-in"), key("diagram-zoom-out")),
                &format!("zoom (or pinch, {})", hal_sdk::util::with_modifiers("cmd", "scroll")),
            ))
            .child(hint(key("diagram-fit"), "fit (or double-click)"))
            .child(hint(
                ["diagram-left", "diagram-up", "diagram-right", "diagram-down"].map(key).join(" "),
                "look about (or drag)",
            ))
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

    /// The block `lang`/`source` in `slot` at `target_width`, drawn now if new
    /// or resized, and moved to the newest position.
    fn entry(
        &mut self,
        lang: &str,
        source: &str,
        slot: CacheSlot,
        target_width: Option<f32>,
    ) -> &Entry {
        self.entry_with(lang, source, slot, target_width, &mut diagram::Host, |name| {
            host::clear_vector_scene(name);
        })
    }

    /// Testable core of [`Self::entry`]: keeps at most `MAX_SLOT_WIDTHS`
    /// active width buckets per `(key, slot)` so split panes showing the same
    /// chart at two widths hit cache without thrashing, while continuous
    /// window resizes evict only the oldest width for that slot instead of
    /// pushing other diagrams out of the cache.
    fn entry_with(
        &mut self,
        lang: &str,
        source: &str,
        slot: CacheSlot,
        target_width: Option<f32>,
        measure: &mut dyn Measure,
        mut clear_scene: impl FnMut(&str),
    ) -> &Entry {
        let key = key_of(lang, source);
        let bucket = target_width.map(|w| w.round() as u32);
        if let Some(ix) = self
            .cache
            .iter()
            .position(|e| e.key == key && e.slot == slot && e.width_bucket == bucket)
        {
            let entry = self.cache.remove(ix);
            self.cache.push(entry);
            return self.cache.last().expect("just pushed");
        }
        let slot_count = self.cache.iter().filter(|e| e.key == key && e.slot == slot).count();
        if slot_count >= MAX_SLOT_WIDTHS
            && let Some(old_ix) = self.cache.iter().position(|e| e.key == key && e.slot == slot)
        {
            let old = self.cache.remove(old_ix);
            clear_scene(&scene_name(old.key, false, old.slot, old.width_bucket));
        }
        let drawn = draw_in(lang, source, target_width, measure);
        self.cache.push(Entry {
            key,
            lang: lang.to_owned(),
            source: source.to_owned(),
            slot,
            width_bucket: bucket,
            drawn,
        });
        if self.cache.len() > CACHE {
            let old = self.cache.remove(0);
            clear_scene(&scene_name(old.key, false, old.slot, old.width_bucket));
            if !self.cache.iter().any(|e| e.key == old.key) {
                clear_scene(&scene_name(old.key, true, CacheSlot::Default, None));
            }
        }
        self.cache.last().expect("just pushed")
    }

    /// The block the expanded view shows.
    fn expanded(&self) -> Option<u64> {
        self.gallery.get(self.index).map(|s| s.key)
    }

    /// Expand block `key`, from the fence view `from`: with the blocks in
    /// that view's thread to step through (drawn as they're shown).
    fn expand(&mut self, key: u64, from: Option<u64>) {
        let Some(clicked) = self.cache.iter().find(|e| e.key == key).map(|e| Slide {
            key,
            lang: e.lang.clone(),
            source: e.source.clone(),
        }) else {
            return;
        };
        let slides = from
            .and_then(thread_of)
            .map(|thread| gallery::around(self.thread_blocks(&thread), key, GALLERY_MAX))
            .unwrap_or_default();
        // Not in a thread (a file, a plan), or not found there: just it.
        self.gallery = if slides.is_empty() { vec![clicked] } else { slides };
        self.index = self.gallery.iter().position(|s| s.key == key).unwrap_or(0);
        self.focused = None;
        // The whole window, as `hal.preview` shows pictures: a dialog was too small.
        host::open_fullscreen(&format!("{ID}/{EXPANDED}"), "{}");
    }

    /// Every block the replies in `thread` draw, in order (only items
    /// changed since the last opening are read again). The user's own
    /// messages show as text, so a block pasted there isn't one.
    fn thread_blocks(&mut self, thread: &str) -> Vec<gallery::Block> {
        let items = host::thread_items_of(thread, &[ItemKind::Assistant], &[])
            .unwrap_or_else(|| host::thread_items(thread))
            .into_iter()
            .map(|k| (k.id, k.rev));
        self.scan.blocks(thread, items, |id| match host::thread_item(thread, id)? {
            Item::Assistant((text, _)) => Some(text),
            _ => None,
        })
    }

    /// Show the gallery's block `key`.
    fn go(&mut self, key: u64) {
        if let Some(ix) = self.gallery.iter().position(|s| s.key == key) {
            self.index = ix;
        }
        // The expanded view renders again after the event (the blocks in
        // messages don't: they draw only from their props).
    }

    /// Step one block `forward` or back; with nothing to step to, ← and → pan
    /// as they did before there was a gallery.
    fn step(&mut self, forward: bool, key: u64) {
        if self.gallery.len() > 1 {
            self.index = if forward {
                (self.index + 1).min(self.gallery.len() - 1)
            } else {
                self.index.saturating_sub(1)
            };
        } else {
            let op = if forward { VectorZoomOp::PanRight } else { VectorZoomOp::PanLeft };
            host::vector_zoom(&scene_name(key, true, CacheSlot::Default, None), op);
        }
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
        // Prefer the widest desktop layout cached for this block so a phone
        // render doesn't shrink a desktop PNG export.
        let Some(scene) = self
            .cache
            .iter()
            .filter(|e| e.key == key)
            .max_by_key(|e| e.width_bucket.unwrap_or(DEFAULT_CHART_WIDTH as u32))
            .and_then(|e| e.drawn.as_ref().ok())
            .map(|d| d.scene.clone())
        else {
            return;
        };
        let bg = Color::Token(diagram::look::CARD_BG.into());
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
        let Some(key) = self.expanded() else { return };
        let op = match name {
            "diagram-prev" => return self.step(false, key),
            "diagram-next" => return self.step(true, key),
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
        host::vector_zoom(&scene_name(key, true, CacheSlot::Default, None), op);
    }

    /// Read the keys once, and claim them while the window has the keyboard.
    fn sync_keys(&mut self) {
        self.keys.sync(&KEYS);
    }
}

/// The widest an inline `w` x `h` drawing shows: at most actual size, and
/// narrowed for tall drawings so they stay within the inline height cap down
/// to the minimum height scale. Charts laid out to the pane's width aren't
/// squished horizontally by the diagram height cap. The container's `w_full()`
/// always shrinks it further to fit the message pane.
fn inline_max_width(w: f32, h: f32, form_factor: FormFactor, is_chart: bool) -> f32 {
    let (max_h, min_scale) = match form_factor {
        FormFactor::Phone => (PHONE_MAX_INLINE_HEIGHT, PHONE_MIN_HEIGHT_SCALE),
        FormFactor::Desktop | FormFactor::Tablet if is_chart => {
            (MAX_CHART_INLINE_HEIGHT, MIN_HEIGHT_SCALE)
        }
        FormFactor::Desktop | FormFactor::Tablet => (MAX_INLINE_HEIGHT, MIN_HEIGHT_SCALE),
    };
    w * (max_h / h).clamp(min_scale, 1.)
}

fn is_chart_lang(lang: &str) -> bool {
    matches!(lang.to_ascii_lowercase().as_str(), "vega-lite" | "vegalite")
}

fn cache_slot(lang: &str, form_factor: FormFactor) -> CacheSlot {
    if !is_chart_lang(lang) {
        return CacheSlot::Default;
    }
    match form_factor {
        FormFactor::Phone => CacheSlot::Phone,
        FormFactor::Tablet => CacheSlot::Tablet,
        FormFactor::Desktop => CacheSlot::Desktop,
    }
}

/// Target inner width for responsive Vega-Lite charts, quantized into buckets
/// so tiny pane resizes don't re-lay out the scene. Returns `None` on Desktop
/// while `view_width <= 0` so the initial unmeasured frame doesn't lay out
/// twice.
fn chart_target_width(
    lang: &str,
    view_width: f32,
    pad: f32,
    form_factor: FormFactor,
) -> Option<f32> {
    if !is_chart_lang(lang) {
        return None;
    }
    let raw = if view_width > 0. {
        (view_width - 2. * pad - 2. * BORDER).clamp(320., 1200.)
    } else {
        match form_factor {
            FormFactor::Desktop => return None,
            FormFactor::Phone => 340.,
            FormFactor::Tablet => DEFAULT_CHART_WIDTH,
        }
    };
    Some(((raw / WIDTH_BUCKET).round() * WIDTH_BUCKET).clamp(320., 1200.))
}

/// Draw a block in `lang`.
pub fn draw(lang: &str, source: &str, m: &mut dyn Measure) -> Drawn {
    draw_in(lang, source, None, m)
}

/// Draw a block in `lang`, targeting `target_width` px when laying out a chart.
pub fn draw_in(lang: &str, source: &str, target_width: Option<f32>, m: &mut dyn Measure) -> Drawn {
    match lang.to_ascii_lowercase().as_str() {
        "mermaid" => mermaid::draw(source, m),
        "vega-lite" | "vegalite" => vegalite::draw_in(source, target_width, m),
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

/// The thread the view `view` is in: the one its nearest thread-showing
/// ancestor shows.
fn thread_of(view: u64) -> Option<String> {
    let views = host::views();
    let mut id = view;
    // At most one step per view: a parent loop can't spin.
    for _ in 0..views.len() {
        let entry = views.iter().find(|v| v.id == id)?;
        // An empty id is a draft: no thread yet.
        if let Some(thread) = entry.reference.strip_prefix("thread:").filter(|t| !t.is_empty()) {
            return Some(thread.to_owned());
        }
        id = entry.parent?;
    }
    None
}

/// How many drawings the strip has room for in a view `width` across.
fn thumbs_fitting(width: f32) -> usize {
    if width <= 0. {
        // Not laid out yet: the view renders again once it is.
        return 1;
    }
    let fits = ((width - 2. * STRIP_PAD + THUMB_GAP) / (THUMB_W + THUMB_GAP)).floor();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 1..=GALLERY_MAX and floored, so it neither wraps nor truncates"
    )]
    let fits = fits.clamp(1., GALLERY_MAX as f32) as usize;
    fits
}

/// One block in the strip: its drawing (`make_picture`), outlined when it's
/// the one shown.
fn thumb(entry: &Entry, current: bool, make_picture: impl FnOnce(&Diagram) -> El) -> El {
    let frame = div()
        .id(format!("thumb-{:016x}", entry.key))
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .w(THUMB_W)
        .h(THUMB_H)
        .p(4.)
        .rounded(6.)
        .border(2.)
        .border_color(if current { "accent" } else { "border" })
        .bg(diagram::look::CARD_BG)
        .opacity(if current { 1. } else { 0.65 })
        .hover(|s| s.opacity(1.))
        .tooltip(kind_of(entry))
        .on_click(format!("go:{:016x}", entry.key));
    match &entry.drawn {
        Ok(d) => frame.child(make_picture(d).size_full()),
        Err(_) => frame.text_color("text-faint").child(icon("alert").size(16.)),
    }
}

/// The full-window view's title row: what it is, which of the gallery's
/// (`position`: index and count, when there's more than one), and a close
/// button (a fullscreen panel has no frame of its own).
fn top_bar(entry: &Entry, position: Option<(usize, usize)>) -> El {
    let room = hal_sdk::util::window_controls_room();
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(12.)
        .h(44.)
        // Clear of the window's controls: the traffic lights, or the
        // buttons at the right off the Mac.
        .pl(if room.0 > 0. { 84. } else { 12. })
        .pr(12. + room.1)
        .border_b(1.)
        .border_color("border")
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_row()
                .items_baseline()
                .gap(8.)
                .child(text(kind_of(entry)).semibold().truncate())
                .when_some(position, |d, (ix, total)| {
                    d.child(
                        text(format!("{} of {total}", ix + 1))
                            .text_xs()
                            .text_color("text-faint")
                            .nowrap(),
                    )
                }),
        )
        .child(icon_button("x").on_click("close").tooltip("Close (Esc)"))
}

/// The scene a block is drawn as: isolated per `(slot, width_bucket)` for
/// inline renders and separate for the expanded window, so zooming, split
/// panes at two widths, or rendering on another form factor never clobber
/// another view.
fn scene_name(key: u64, expanded: bool, slot: CacheSlot, width_bucket: Option<u32>) -> String {
    if expanded {
        return format!("x-{key:016x}");
    }
    let tag = match slot {
        CacheSlot::Default => return format!("d-{key:016x}"),
        CacheSlot::Desktop => "desk",
        CacheSlot::Tablet => "tab",
        CacheSlot::Phone => "phone",
    };
    match width_bucket {
        Some(b) => format!("d-{key:016x}-{tag}-{b}"),
        None => format!("d-{key:016x}-{tag}"),
    }
}

fn kind_of(entry: &Entry) -> String {
    match &entry.drawn {
        Ok(Diagram { kind, .. }) => format!("{} · {kind}", entry.lang),
        Err(_) => entry.lang.clone(),
    }
}

/// A human-friendly caption for untitled inline figures ("Flowchart", "Bar chart").
fn kind_caption(kind: &str) -> String {
    let mut chars = kind.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// A block's frame: an elevated figure card when drawn, or a code block on fallback.
fn block(drawn: bool) -> El {
    div()
        .w_full()
        .flex_col()
        .rounded(if drawn { FIGURE_RADIUS } else { ui::CARD_RADIUS })
        .border(BORDER)
        .border_color("border")
        .bg(if drawn { diagram::look::CARD_BG } else { "code-bg" })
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
    let drawn = entry.drawn.is_ok();
    let body = match &entry.drawn {
        Ok(d) => {
            let (w, h) = (d.scene.width.max(1.), d.scene.height.max(1.));
            let max_w = inline_max_width(w, h, form_factor, d.is_chart);
            let picture = make_picture(d).w_full().max_w(max_w).aspect_ratio(w / h);
            let wrap = div().w_full().flex_row().justify_center().child(picture);
            match form_factor {
                FormFactor::Desktop => wrap.px(pad).pb(pad).pt(if d.titled { 2. } else { 8. }),
                FormFactor::Phone | FormFactor::Tablet => wrap.p(pad),
            }
        }
        Err(why) => not_drawn(&entry.source, why, form_factor),
    };
    block(drawn).child(header(entry, copied, form_factor)).child(body)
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
                    .on_click(expand_vector_action(&scene_name(
                        key,
                        false,
                        entry.slot,
                        entry.width_bucket,
                    )))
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
    let copied_source = copied == Some(CopyKind::Source);
    let copied_png = copied == Some(CopyKind::Png);
    let actions = div()
        .flex_row()
        .gap(2.)
        .when(entry.drawn.is_ok(), |d| {
            d.child(
                icon_button("maximize").on_click(format!("expand:{key:016x}")).tooltip("Expand"),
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
        );
    match &entry.drawn {
        Ok(d) => {
            let left = if d.titled {
                div()
            } else {
                text(kind_caption(&d.kind)).text_xs().text_color("text-faint")
            };
            div()
                .flex_row()
                .items_center()
                .justify_between()
                .pl(16.)
                .pr(8.)
                .pt(8.)
                .text_xs()
                .text_color("text-faint")
                .child(left)
                .child(actions.opacity(0.75).hover(|s| s.opacity(1.)))
        }
        Err(_) => div()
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
            .child(actions),
    }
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
        Entry {
            key,
            lang: lang.to_owned(),
            source: source.to_owned(),
            slot: CacheSlot::Default,
            width_bucket: None,
            drawn,
        }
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
        // Desktop & tablet diagrams: capped at actual width; tall drawings capped at 800 down to 0.75.
        for ff in [FormFactor::Desktop, FormFactor::Tablet] {
            assert_eq!(inline_max_width(300., 200., ff, false), 300.);
            assert_eq!(inline_max_width(1400., 200., ff, false), 1400.);
            assert_eq!(inline_max_width(300., 1000., ff, false), 240.);
            assert_eq!(inline_max_width(300., 4000., ff, false), 300. * MIN_HEIGHT_SCALE);
            // Charts laid out to pane width keep 1:1 width up to 1600 px, then cap softly.
            assert_eq!(inline_max_width(640., 1200., ff, true), 640.);
            assert_eq!(inline_max_width(640., 2400., ff, true), 640. * MIN_HEIGHT_SCALE);
        }

        // Phone: tall drawings cap tighter at 380 down to 0.55 so they don't swallow a screen.
        assert_eq!(inline_max_width(300., 200., FormFactor::Phone, false), 300.);
        assert_eq!(inline_max_width(300., 600., FormFactor::Phone, false), 190.);
        assert_eq!(
            inline_max_width(300., 2000., FormFactor::Phone, false),
            300. * PHONE_MIN_HEIGHT_SCALE
        );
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

        let body_padding_and_max_w = |entry: &Entry, ff: FormFactor| {
            let card = fence_card(entry, None, ff, |_| div());
            let nodes = card.into_nodes();
            // The body wrapper is the only non-clickable node using `justify_center`.
            let body = nodes
                .iter()
                .find(|n| {
                    n.on.is_empty()
                        && n.style.iter().any(|s| matches!(s, Style::Justify(Justify::Center)))
                })
                .expect("diagram body wrapper");
            let pads: Vec<(char, f32)> = body
                .style
                .iter()
                .filter_map(|s| match *s {
                    Style::P(px) => Some(('a', px)),
                    Style::Px(px) => Some(('x', px)),
                    Style::Py(px) => Some(('y', px)),
                    Style::Pt(px) => Some(('t', px)),
                    Style::Pb(px) => Some(('b', px)),
                    Style::Pl(px) => Some(('l', px)),
                    Style::Pr(px) => Some(('r', px)),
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
        let (phone_pads, phone_max_ws) = body_padding_and_max_w(&entry, FormFactor::Phone);
        assert_eq!(phone_pads, vec![('a', PHONE_INLINE_PAD)]);
        assert_eq!(phone_max_ws, vec![inline_max_width(w, h, FormFactor::Phone, false)]);

        let (tablet_pads, tablet_max_ws) = body_padding_and_max_w(&entry, FormFactor::Tablet);
        assert_eq!(tablet_pads, vec![('a', INLINE_PAD)]);
        assert_eq!(tablet_max_ws, vec![inline_max_width(w, h, FormFactor::Tablet, false)]);

        let (desk_pads, desk_max_ws) = body_padding_and_max_w(&entry, FormFactor::Desktop);
        assert_eq!(desk_pads, vec![('x', INLINE_PAD), ('b', INLINE_PAD), ('t', 8.)]);
        assert_eq!(desk_max_ws, vec![inline_max_width(w, h, FormFactor::Desktop, false)]);

        let titled = sample_entry(
            "vega-lite",
            r#"{"title":"Sales","data":{"values":[{"x":"a","y":1}]},"mark":"bar","encoding":{"x":{"field":"x"},"y":{"field":"y","type":"quantitative"}}}"#,
        );
        let (titled_pads, _) = body_padding_and_max_w(&titled, FormFactor::Desktop);
        assert_eq!(titled_pads, vec![('x', INLINE_PAD), ('b', INLINE_PAD), ('t', 2.)]);
    }

    #[test]
    fn chart_target_width_rounds_clamps_and_handles_zero() {
        // Non-chart languages never request a responsive chart width.
        assert_eq!(chart_target_width("mermaid", 800., INLINE_PAD, FormFactor::Desktop), None);
        // Unmeasured first frame (`width == 0`): Desktop defers layout, while
        // remote touch form factors fall back to a sensible bucket.
        assert_eq!(chart_target_width("vega-lite", 0., INLINE_PAD, FormFactor::Desktop), None);
        assert_eq!(
            chart_target_width("vega-lite", 0., PHONE_INLINE_PAD, FormFactor::Phone),
            Some(352.)
        );
        assert_eq!(
            chart_target_width("vegalite", 0., INLINE_PAD, FormFactor::Tablet),
            Some(DEFAULT_CHART_WIDTH)
        );
        // Quantizes to 32 px buckets and clamps to [320, 1200].
        assert_eq!(
            chart_target_width("vega-lite", 200., INLINE_PAD, FormFactor::Desktop),
            Some(320.)
        );
        assert_eq!(
            chart_target_width("vega-lite", 2000., INLINE_PAD, FormFactor::Desktop),
            Some(1200.)
        );
        let w1 = chart_target_width("vega-lite", 700., INLINE_PAD, FormFactor::Desktop).unwrap();
        let w2 = chart_target_width("vega-lite", 704., INLINE_PAD, FormFactor::Desktop).unwrap();
        assert_eq!(w1, w2);
        assert_eq!(w1 % WIDTH_BUCKET, 0.);
    }

    #[test]
    fn cache_replaces_width_in_place_and_evicts_cleanly() {
        struct CountingMeasure {
            calls: usize,
        }
        impl Measure for CountingMeasure {
            fn measure(&mut self, texts: &[TextMeasure]) -> Vec<(f32, f32)> {
                self.calls += 1;
                diagram::Estimate.measure(texts)
            }
        }

        let chart = r#"{"data":{"values":[{"x":"a","y":1}]},"mark":"bar","encoding":{"x":{"field":"x"},"y":{"field":"y","type":"quantitative"}}}"#;
        let flow = "flowchart LR\n  A --> B";
        let mut d = Diagrams::default();
        let mut cleared: Vec<String> = Vec::new();
        let mut measure = CountingMeasure { calls: 0 };
        d.entry_with("mermaid", flow, CacheSlot::Default, None, &mut measure, |n| {
            cleared.push(n.to_owned());
        });

        // Two split panes on Desktop at different widths plus a Tablet view all
        // hit cache with zero re-layouts on alternating redraws.
        d.entry_with("vega-lite", chart, CacheSlot::Desktop, Some(512.), &mut measure, |n| {
            cleared.push(n.to_owned());
        });
        d.entry_with("vega-lite", chart, CacheSlot::Desktop, Some(800.), &mut measure, |n| {
            cleared.push(n.to_owned());
        });
        d.entry_with("vega-lite", chart, CacheSlot::Tablet, Some(640.), &mut measure, |n| {
            cleared.push(n.to_owned());
        });
        let after_warm = measure.calls;
        for _ in 0..10 {
            d.entry_with("vega-lite", chart, CacheSlot::Desktop, Some(512.), &mut measure, |n| {
                cleared.push(n.to_owned());
            });
            d.entry_with("vega-lite", chart, CacheSlot::Desktop, Some(800.), &mut measure, |n| {
                cleared.push(n.to_owned());
            });
            d.entry_with("vega-lite", chart, CacheSlot::Tablet, Some(640.), &mut measure, |n| {
                cleared.push(n.to_owned());
            });
        }
        assert_eq!(measure.calls, after_warm, "alternating widths/devices must not re-lay out");

        // Continuous desktop resizes keep at most `MAX_SLOT_WIDTHS` entries in
        // Desktop and never evict the Mermaid diagram or Tablet entry.
        let flow_key = key_of("mermaid", flow);
        for step in 0..120 {
            let w = 320. + (step % 25) as f32 * WIDTH_BUCKET;
            d.entry_with("vega-lite", chart, CacheSlot::Desktop, Some(w), &mut measure, |n| {
                cleared.push(n.to_owned());
            });
        }
        let desk_entries = d.cache.iter().filter(|e| e.slot == CacheSlot::Desktop).count();
        assert_eq!(desk_entries, MAX_SLOT_WIDTHS);
        assert!(d.cache.iter().any(|e| e.key == flow_key));
        assert!(d.cache.iter().any(|e| e.slot == CacheSlot::Tablet));

        // Phone and Default/expanded slots stay isolated per key too.
        d.entry_with("vega-lite", chart, CacheSlot::Phone, Some(352.), &mut measure, |n| {
            cleared.push(n.to_owned());
        });
        d.entry_with("vega-lite", chart, CacheSlot::Default, None, &mut measure, |n| {
            cleared.push(n.to_owned());
        });
        assert_eq!(d.cache.len(), 1 + MAX_SLOT_WIDTHS + 3);

        // Filling past `CACHE` evicts the oldest entry and only clears the
        // expanded scene once the last slot for that key leaves.
        cleared.clear();
        for i in 0..CACHE {
            let src = format!("flowchart LR\n  N{i} --> M{i}");
            d.entry_with("mermaid", &src, CacheSlot::Default, None, &mut measure, |n| {
                cleared.push(n.to_owned());
            });
        }
        assert_eq!(d.cache.len(), CACHE);
        assert!(cleared.contains(&scene_name(flow_key, false, CacheSlot::Default, None)));
        assert!(cleared.contains(&scene_name(flow_key, true, CacheSlot::Default, None)));
    }

    #[test]
    fn strip_fits_whole_thumbs_and_always_one() {
        assert_eq!(thumbs_fitting(0.), 1);
        assert_eq!(thumbs_fitting(10.), 1);
        let one = 2. * STRIP_PAD + THUMB_W;
        assert_eq!(thumbs_fitting(one), 1);
        assert_eq!(thumbs_fitting(one + THUMB_GAP + THUMB_W), 2);
        assert_eq!(thumbs_fitting(one + THUMB_GAP + THUMB_W - 1.), 1);
        assert_eq!(thumbs_fitting(1.0e6), GALLERY_MAX);
    }

    #[test]
    fn top_bar_says_which_of_the_gallery() {
        let entry = sample_entry("mermaid", "flowchart LR\n  A --> B");
        let alone = texts(top_bar(&entry, None));
        assert_eq!(alone, vec!["mermaid · flowchart"]);
        let third = texts(top_bar(&entry, Some((2, 7))));
        assert_eq!(third, vec!["mermaid · flowchart", "3 of 7"]);
        assert_eq!(click_actions(top_bar(&entry, None)), vec!["close"]);
    }

    #[test]
    fn thumb_goes_to_its_block_and_outlines_the_current_one() {
        let entry = sample_entry("mermaid", "flowchart LR\n  A --> B");
        let go = format!("go:{:016x}", entry.key);
        assert_eq!(click_actions(thumb(&entry, false, |_| div())), vec![go]);
        let border = |el: El| {
            el.into_nodes().into_iter().flat_map(|n| n.style).find_map(|s| match s {
                Style::BorderColor(c) => Some(format!("{c:?}")),
                _ => None,
            })
        };
        assert_ne!(border(thumb(&entry, true, |_| div())), border(thumb(&entry, false, |_| div())));
        let broken = sample_entry("mermaid", "gantt\n  title nope");
        assert_eq!(icons(thumb(&broken, false, |_| div())), vec!["alert"]);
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

    #[test]
    fn thread_scan_with_assistant_keys_skips_non_assistant_items() {
        let mut scan = gallery::ThreadScan::default();
        // Simulated 1,000-item thread: 150 Assistant items (every ~7th), 850 others.
        let assistant_keys: Vec<(u64, u64)> =
            (1..=1000u64).filter(|id| id % 7 == 0).map(|id| (id, 1)).collect();
        let expected_calls = assistant_keys.len();
        let mut calls = 0usize;
        let blocks = scan.blocks("t1", assistant_keys, |id| {
            calls += 1;
            if id == 70 {
                Some("```mermaid\nflowchart LR\n  A --> B\n```".into())
            } else {
                Some("plain reply".into())
            }
        });
        assert_eq!(calls, expected_calls);
        assert_eq!(blocks.len(), 1);
    }
}
