//! Settings → Keybindings: every command, every key a plugin handles itself
//! (the composer's send, queue, newline) and the app's own, each with its
//! shortcuts. Record one by pressing it (`host::capture_keys` hands us the
//! keystrokes, so even taken ones can be recorded); a chord is keystrokes
//! pressed in a row, finished by a short pause. Taking a shortcut another
//! binding has asks first, then moves it.

use hal_sdk::*;

pub const FILTER_INPUT: &str = "keybindings-filter";
/// A chord ends this long after its last keystroke.
const CHORD_PAUSE_MS: u32 = 900;
/// Keystrokes in a chord at most.
const MAX_STROKES: usize = 3;

/// A shortcut being recorded for `id`.
pub struct Recording {
    id: String,
    strokes: Vec<String>,
    /// Tells this recording's pause timer from an older one's.
    seq: u64,
}

/// A recorded shortcut that other bindings already have.
pub struct Conflict {
    id: String,
    keys: String,
    /// (id, "Title (Owner)") of each binding that has it.
    with: Vec<(String, String)>,
}

#[derive(Default)]
pub struct Keybindings {
    filter: String,
    recording: Option<Recording>,
    conflict: Option<Conflict>,
    error: Option<String>,
    seq: u64,
    /// The binding Settings' search opened the section at.
    highlight: Option<String>,
    /// The section view that last took the `setting` prop.
    took_prop: Option<u64>,
}

impl Keybindings {
    pub fn render(&mut self, view: &ViewInfo) -> El {
        if self.took_prop != Some(view.id) {
            // A new view: whatever was being recorded was abandoned (closing
            // Settings ends the capture).
            self.took_prop = Some(view.id);
            self.recording = None;
            self.conflict = None;
            self.highlight =
                highlighted_setting(view).and_then(|s| s.strip_prefix("kb:").map(str::to_owned));
            if let Some(id) = &self.highlight
                && let Some(b) = host::keybindings().into_iter().find(|b| &b.id == id)
            {
                // Show just that one; the box gets the text once it exists.
                self.filter = b.title;
                host::set_timer(30, "kb-fill-filter");
            }
        }
        let all = host::keybindings();
        let scoped = host::scoped_commands();
        let query = self.filter.trim().to_lowercase();
        let shown: Vec<&Keybinding> = all
            .iter()
            .filter(|b| {
                query.is_empty()
                    || format!(
                        "{} {} {}",
                        b.title,
                        b.owner,
                        b.keys.iter().map(|k| util::pretty_keys(k)).collect::<Vec<_>>().join(" ")
                    )
                    .to_lowercase()
                    .contains(&query)
            })
            .collect();
        let mut groups: Vec<(String, Vec<&Keybinding>)> = Vec::new();
        for b in shown {
            match groups.iter_mut().find(|(owner, _)| *owner == b.owner) {
                Some((_, list)) => list.push(b),
                None => groups.push((b.owner.clone(), vec![b])),
            }
        }
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(
                text(
                    "Click + and press a shortcut to add it; a chord is keys pressed in a row. Esc \
                     cancels. A command can have several shortcuts.",
                )
                .text_xs()
                .text_color("text-muted"),
            )
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .px(10.)
                    .py(6.)
                    .rounded(8.)
                    .bg("surface")
                    .border_1()
                    .border_color("border-strong")
                    .text_sm()
                    // Up 2px: centred on the text's capitals, not its line box.
                    .child(icon("search").size(13.).text_color("text-faint").mb(4.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(text_input(FILTER_INPUT, "Filter shortcuts").max_lines(1)),
                    ),
            )
            .when_some(self.error.clone(), |d, err| {
                d.child(text(err).text_xs().text_color("danger"))
            })
            .children(self.conflict_banner(&all))
            .when(groups.is_empty(), |d| {
                d.child(text("Nothing matches.").text_sm().text_color("text-muted"))
            })
            .children(groups.into_iter().map(|(owner, list)| {
                div()
                    .flex_col()
                    .pt(6.)
                    .child(text(owner).text_xs().semibold().text_color("text-faint").pb(4.))
                    .children(list.into_iter().map(|b| self.row(b, scoped.contains(&b.id))))
            }))
    }

    /// One binding; `scoped`: it works only in its plugin's panes.
    fn row(&self, b: &Keybinding, scoped: bool) -> El {
        let recording = self.recording.as_ref().filter(|r| r.id == b.id);
        let highlighted = self.highlight.as_deref() == Some(b.id.as_str());
        let changed = b.keys != b.defaults;
        let chips = b.keys.iter().enumerate().map(|(ix, k)| {
            div()
                .flex_row()
                .items_center()
                .gap(4.)
                .pl(8.)
                .pr(4.)
                .py(2.)
                .rounded(6.)
                .bg("surface-raised")
                .border_1()
                .border_color("border")
                .text_xs()
                .mono()
                .child(util::pretty_keys(k))
                .child(
                    div()
                        .text_color("text-faint")
                        .hover(|d| d.text_color("danger"))
                        .on_click(action("kb-unbind", format!("{ix}|{}", b.id)))
                        .tooltip("Remove this shortcut")
                        .child(icon("x").size(10.)),
                )
        });
        div().flex_col().rounded(8.).when(highlighted, |d| d.bg("accent-soft")).child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .px(8.)
                .py(5.)
                .rounded(8.)
                .hover(|d| d.bg("surface-hover"))
                .child(title(b, highlighted, scoped))
                .child(div().flex_row().flex_wrap().gap(4.).children(chips))
                .when_some(recording, |d, r| {
                    d.child(
                        div()
                            .px(8.)
                            .py(2.)
                            .rounded(6.)
                            .border_1()
                            .border_color("accent")
                            .bg("accent-soft")
                            .text_xs()
                            .text_color("accent")
                            .child(if r.strokes.is_empty() {
                                "Press a shortcut…".to_owned()
                            } else {
                                format!("{} …", util::pretty_keys(&r.strokes.join(" ")))
                            }),
                    )
                })
                .when(recording.is_none(), |d| {
                    d.child(
                        icon_button("plus")
                            .tooltip(if b.single { "Add a key" } else { "Add a shortcut" })
                            .on_click(action("kb-record", &b.id)),
                    )
                })
                .when(changed && recording.is_none(), |d| {
                    d.child(
                        ghost_button("Reset")
                            .tooltip(if b.defaults.is_empty() {
                                "Back to no shortcut".to_owned()
                            } else {
                                format!(
                                    "Back to {}",
                                    b.defaults
                                        .iter()
                                        .map(|k| util::pretty_keys(k))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            })
                            .on_click(action("kb-reset", &b.id)),
                    )
                }),
        )
    }

    /// "⌘L is used by … Move it here?", shown at the top so it's seen.
    fn conflict_banner(&self, all: &[Keybinding]) -> Option<El> {
        let c = self.conflict.as_ref()?;
        let title = all.iter().find(|b| b.id == c.id).map(|b| b.title.clone()).unwrap_or_default();
        let names = c.with.iter().map(|(_, name)| name.clone()).collect::<Vec<_>>().join(", ");
        Some(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .px(10.)
                .py(6.)
                .rounded(8.)
                .bg("surface")
                .border_1()
                .border_color("warning")
                .child(
                    text(format!(
                        "{} is used by {names}. Move it to {title}?",
                        util::pretty_keys(&c.keys)
                    ))
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color("text"),
                )
                .child(primary_button("Move").flex_none().on_click("kb-move"))
                .child(ghost_button("Cancel").flex_none().on_click("kb-cancel")),
        )
    }

    /// Handle one of our actions ("kb-…"). Returns false if it isn't ours.
    pub fn action(&mut self, name: &str, arg: &str) -> bool {
        match name {
            "kb-record" => {
                self.seq += 1;
                self.conflict = None;
                self.error = None;
                self.recording =
                    Some(Recording { id: arg.to_owned(), strokes: Vec::new(), seq: self.seq });
                host::capture_keys(true);
            }
            "kb-unbind" => {
                let Some((ix, id)) = arg.split_once('|') else { return true };
                if let (Ok(ix), Some(b)) = (ix.parse::<usize>(), find(id)) {
                    let mut keys = b.keys;
                    if ix < keys.len() {
                        keys.remove(ix);
                        self.set(id, Some(&keys));
                    }
                }
            }
            "kb-reset" => self.set(arg, None),
            "kb-move" => {
                if let Some(c) = self.conflict.take() {
                    for (other, _) in &c.with {
                        if let Some(b) = find(other) {
                            let keys: Vec<String> =
                                b.keys.into_iter().filter(|k| *k != c.keys).collect();
                            self.set(other, Some(&keys));
                        }
                    }
                    self.add(&c.id, &c.keys);
                }
            }
            "kb-cancel" => self.conflict = None,
            _ => return false,
        }
        true
    }

    /// Stop recording (Settings moved to another section or a search hit):
    /// the keys must go back to typing.
    pub fn cancel(&mut self) {
        if self.recording.take().is_some() {
            host::capture_keys(false);
        }
        self.conflict = None;
    }

    pub fn input_changed(&mut self, text: String) {
        self.filter = text;
        self.highlight = None;
    }

    pub fn fill_filter(&self) {
        host::set_input_text(FILTER_INPUT, &self.filter);
    }

    /// A keystroke while recording.
    pub fn key_captured(&mut self, key: String) {
        let Some(r) = self.recording.as_mut() else {
            // Nothing to record into (left over): stop capturing.
            host::capture_keys(false);
            return;
        };
        if key == "escape" {
            self.recording = None;
            host::capture_keys(false);
            return;
        }
        r.strokes.push(key);
        let single = find(&r.id).is_some_and(|b| b.single);
        if single || r.strokes.len() >= MAX_STROKES {
            self.finish();
        } else {
            self.seq += 1;
            r.seq = self.seq;
            host::set_timer(CHORD_PAUSE_MS, &format!("kb-done:{}", r.seq));
        }
    }

    /// A chord's pause timer fired.
    pub fn timer(&mut self, seq: &str) {
        if self.recording.as_ref().is_some_and(|r| r.seq.to_string() == seq) {
            self.finish();
        }
    }

    fn finish(&mut self) {
        host::capture_keys(false);
        let Some(r) = self.recording.take() else { return };
        if r.strokes.is_empty() {
            return;
        }
        let keys = r.strokes.join(" ");
        // Only bindings in the same place clash: a command scoped to its
        // plugin's panes wins there over a global one with the same keys.
        let scoped = host::scoped_commands();
        let scope = |id: &str| {
            scoped
                .iter()
                .any(|s| s == id)
                .then(|| id.split('/').next().unwrap_or_default().to_owned())
        };
        let mine = scope(&r.id);
        let with: Vec<(String, String)> = host::keybindings()
            .into_iter()
            .filter(|b| b.id != r.id && b.keys.contains(&keys) && scope(&b.id) == mine)
            .map(|b| (b.id, format!("{} ({})", b.title, b.owner)))
            .collect();
        if with.is_empty() {
            self.add(&r.id, &keys);
        } else {
            self.conflict = Some(Conflict { id: r.id, keys, with });
        }
    }

    fn add(&mut self, id: &str, keys: &str) {
        let Some(b) = find(id) else { return };
        let mut list = b.keys;
        if !list.iter().any(|k| k == keys) {
            list.push(keys.to_owned());
        }
        self.set(id, Some(&list));
    }

    fn set(&mut self, id: &str, keys: Option<&[String]>) {
        self.error = host::set_keybinding(id, keys).err();
    }
}

fn find(id: &str) -> Option<Keybinding> {
    host::keybindings().into_iter().find(|b| b.id == id)
}

/// A binding's title, and where it works if only in its plugin's panes.
fn title(b: &Keybinding, highlighted: bool, scoped: bool) -> El {
    div()
        .flex_1()
        .min_w_0()
        .flex_row()
        .items_center()
        .gap(6.)
        .child(
            text(b.title.clone())
                .min_w_0()
                .truncate()
                .text_sm()
                .text_color(if highlighted { "accent" } else { "text" }),
        )
        .when(scoped, |d| {
            d.child(
                text(format!("in {} panes", b.owner))
                    .flex_none()
                    .text_xs()
                    .text_color("text-faint")
                    .tooltip("Works only while one of its panes has the keyboard, where it wins over the same keys elsewhere"),
            )
        })
}
