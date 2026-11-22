//! The ⌘K command palette: every plugin's commands, threads, and layouts in
//! one fuzzy list. Plugins contribute entries just by declaring commands.
//!
//! What you used last comes first: commands and layouts you ran from here,
//! and the threads, files, terminals and panels you've been in.

use hal_sdk::*;

const INPUT: &str = "palette";
/// The box of rows (it scrolls).
const ROWS: &str = "palette-rows";
/// Rows shown at most.
const MAX_ROWS: usize = 60;
/// Where the recent list is saved (`host::kv_*`), so it survives restarts.
const RECENT_KEY: &str = "recent";
const MAX_RECENT: usize = 30;
/// Shown first with an empty query.
const SHOWN_RECENT: usize = 8;

#[derive(Default)]
struct Palette {
    query: String,
    selected: usize,
    /// Entry keys ([`Target::key`]), most recent first.
    recent: Vec<String>,
    /// What had focus when the palette opened: listed after the other recents,
    /// since you're already there.
    current: Option<String>,
}

#[derive(Clone)]
enum Target {
    Command(String),
    Thread(String),
    /// Something from the catalog: a panel, a terminal, an open file…
    Open(String),
    Layout(String),
}

impl Target {
    /// Identifies an entry in the recent list. Threads and catalog entries
    /// use their reference, so places visited outside the palette match too.
    fn key(&self) -> String {
        match self {
            Target::Command(id) => format!("command:{id}"),
            Target::Thread(id) => Ref::thread(id).as_string(),
            Target::Open(reference) => reference.clone(),
            Target::Layout(id) => format!("layout:{id}"),
        }
    }
}

struct Entry {
    title: String,
    detail: String,
    keys: Option<String>,
    icon: String,
    target: Target,
    recent: bool,
}

impl Palette {
    fn touch(&mut self, key: String) {
        if self.recent.first() == Some(&key) {
            return;
        }
        self.recent.retain(|k| k != &key);
        self.recent.insert(0, key);
        self.recent.truncate(MAX_RECENT);
        host::kv_set(RECENT_KEY, util::save(&self.recent).as_deref());
    }

    /// The place behind the focused view: the thread, file or terminal its
    /// pane shows. Parts of a conversation (its composer, header) count as
    /// their thread. Panels don't count: clicking in the sidebar isn't a
    /// visit (they're recent once opened from here).
    fn focused_place() -> Option<String> {
        let views = host::views();
        let mut id = host::focused_view();
        while let Some(view) = id.and_then(|id| views.iter().find(|v| v.id == id)) {
            if view.plugin == "hal.palette" {
                return None;
            }
            if let Some(r) = Ref::parse(&view.reference) {
                if r.kind == Ref::PANEL && (r.id.starts_with("hal.conversation/") || r.id == "hal.composer/composer") {
                    // The thread it belongs to, if it says.
                    if let Some(thread) = json::Value::parse(&view.props)
                        .and_then(|p| p.get("thread").and_then(json::Value::as_str).map(str::to_owned))
                    {
                        return Some(Ref::thread(thread).as_string());
                    }
                } else if r.kind == Ref::PANEL {
                    return None;
                } else {
                    return Some(view.reference.clone());
                }
            }
            id = view.parent;
        }
        None
    }

    fn entries(&self) -> Vec<Entry> {
        let mut all = Vec::new();
        for command in host::commands() {
            if command.id == "hal.palette/open" {
                continue;
            }
            all.push(Entry {
                title: command.title,
                detail: command.plugin_name,
                keys: command.keys,
                icon: "command".into(),
                target: Target::Command(command.id),
                recent: false,
            });
        }
        let current = host::current_layout();
        for surface in host::surfaces().into_iter().filter(|s| s.is_layout) {
            let title = format!("Layout: {}", surface.title);
            // A layout plugin may already offer a command for it.
            if all.iter().any(|e| e.title == title) {
                continue;
            }
            all.push(Entry {
                title,
                detail: if surface.id == current { "current".into() } else { surface.description },
                keys: None,
                icon: "layout".into(),
                target: Target::Layout(surface.id),
                recent: false,
            });
        }
        let mut threads = host::threads();
        threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        for thread in threads {
            let project = thread.cwd.rsplit('/').next().unwrap_or_default().to_owned();
            all.push(Entry {
                title: thread.title.unwrap_or_else(|| "New thread".into()),
                detail: project,
                keys: None,
                icon: "message".into(),
                target: Target::Thread(thread.id),
                recent: false,
            });
        }
        // Everything else a pane can show (threads are above). Parts of a
        // conversation pane aren't worth opening on their own.
        for item in host::catalog() {
            let Some(r) = Ref::parse(&item.entry.reference) else { continue };
            if r.kind == Ref::THREAD
                || (r.kind == Ref::PANEL && (r.id.starts_with("hal.conversation/") || r.id == "hal.composer/composer"))
            {
                continue;
            }
            all.push(Entry {
                title: format!("Open: {}", item.entry.title),
                detail: item.entry.detail.clone().unwrap_or_default(),
                keys: None,
                icon: item.entry.icon.clone().unwrap_or_else(|| "layout".into()),
                target: Target::Open(item.entry.reference),
                recent: false,
            });
        }
        // Panels that open as windows. One with a "<Title>…" command
        // already has its row.
        for surface in host::surfaces() {
            if surface.window.is_none()
                || surface.id.starts_with("hal.palette/")
                || all.iter().any(|e| matches!(e.target, Target::Command(_)) && e.title == format!("{}…", surface.title))
            {
                continue;
            }
            all.push(Entry {
                title: surface.title,
                detail: if surface.description.is_empty() { "Window".into() } else { surface.description },
                keys: None,
                icon: "layout".into(),
                target: Target::Open(Ref::panel(surface.id).as_string()),
                recent: false,
            });
        }
        // How recently each entry was used: 0 is the latest. Where you are
        // now isn't recent (going there does nothing): it keeps its usual place.
        let rank = |e: &Entry| {
            let key = e.target.key();
            let ix = self.recent.iter().position(|k| *k == key)?;
            Some(if self.current.as_deref() == Some(key.as_str()) { MAX_RECENT } else { ix })
        };
        if self.query.trim().is_empty() {
            let mut recent: Vec<(usize, Entry)> = Vec::new();
            let mut rest = Vec::new();
            for e in all {
                match rank(&e) {
                    Some(r) if r < MAX_RECENT => recent.push((r, e)),
                    _ => rest.push(e),
                }
            }
            recent.sort_by_key(|(r, _)| *r);
            let mut out: Vec<Entry> = Vec::new();
            for (ix, (_, mut e)) in recent.into_iter().enumerate() {
                if ix < SHOWN_RECENT {
                    e.recent = true;
                    out.push(e);
                } else {
                    rest.push(e);
                }
            }
            out.extend(rest);
            return out;
        }
        let mut scored: Vec<(i32, Entry)> = all
            .into_iter()
            .filter_map(|e| {
                let haystack = format!("{} {}", e.title, e.detail);
                let score = util::fuzzy_score(self.query.trim(), &haystack)?;
                // Recently used things win close matches: worth about one
                // well-placed character for the latest, fading out.
                let bonus = rank(&e).map_or(0, |r| i32::try_from(MAX_RECENT.saturating_sub(r) * 20).unwrap_or(0));
                Some((score + bonus, e))
            })
            .collect();
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored.into_iter().map(|(_, e)| e).collect()
    }

    fn open(&mut self) {
        // Where you are: what has focus, or the active thread when focus is
        // in a panel such as the sidebar.
        self.current = Self::focused_place().or_else(|| host::active_thread().map(|t| Ref::thread(t).as_string()));
        if let Some(place) = self.current.clone() {
            self.touch(place);
        }
        self.query.clear();
        self.selected = 0;
        host::open_modal("hal.palette/palette", "{}");
        host::set_input_text(INPUT, "");
        // The input exists once the modal has rendered.
        host::set_timer(30, "focus");
    }

    fn run(&mut self, target: Target) {
        self.touch(target.key());
        host::close_modal();
        match target {
            Target::Command(id) => host::run_command(&id),
            Target::Thread(id) => host::open(&Ref::thread(id).as_string(), Placement::Auto),
            Target::Open(reference) => host::open(&reference, Placement::Auto),
            Target::Layout(id) => host::set_layout(&id),
        }
    }
}

impl Plugin for Palette {
    fn manifest(&self) -> Manifest {
        manifest("hal.palette", "Command palette")
            .description("⌘K: run any plugin's commands, jump to threads, switch layouts")
            .window("palette", "Command palette", WindowSize::Compact)
            .command("open", "Command palette", Some("cmd-k"))
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        self.recent = util::restore(host::kv_get(RECENT_KEY)).unwrap_or_default();
    }

    fn on_host_event(&mut self, event: HostEvent) {
        // Places you've been, however you got there.
        match event {
            HostEvent::ActiveThreadChanged(Some(thread)) => self.touch(Ref::thread(thread).as_string()),
            HostEvent::FocusChanged(Some(_)) => {
                if let Some(place) = Self::focused_place() {
                    self.touch(place);
                }
            }
            _ => {}
        }
    }

    fn render(&mut self, _view: &ViewInfo) -> El {
        let entries = self.entries();
        self.selected = self.selected.min(entries.len().saturating_sub(1));
        let mut rows = Vec::new();
        let mut in_recent = false;
        for (ix, entry) in entries.into_iter().take(MAX_ROWS).enumerate() {
            if entry.recent && ix == 0 {
                rows.push(section_label("Recent"));
                in_recent = true;
            } else if in_recent && !entry.recent {
                rows.push(section_label("Everything else"));
                in_recent = false;
            }
            rows.push(row(ix, entry, ix == self.selected));
        }
        // The host draws the card (a compact window); this caps its height.
        div()
            .w_full()
            .max_h(480.)
            .flex_col()
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(10.)
                    .px(16.)
                    .py(12.)
                    .border_b(1.)
                    .border_color("border")
                    .child(icon("search").size(16.).text_color("text-faint"))
                    .child(
                        div().flex_1().text_base().child(
                            text_input(INPUT, "Run a command, open a thread, switch layout…")
                                .intercept(&["up", "down", "enter", "escape", "ctrl-n", "ctrl-p"])
                                .max_lines(1),
                        ),
                    ),
            )
            .child(div().id(ROWS).flex_1().min_h_0().scroll_y().p(6.).flex_col().children(rows))
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(c) if c == "open" => self.open(),
            UiEvent::Timer(t) if t == "focus" => host::focus_input(INPUT),
            UiEvent::InputChanged(state) => {
                if state.text != self.query {
                    self.query = state.text;
                    self.selected = 0;
                    host::scroll_to_child(ROWS, 0);
                }
            }
            UiEvent::InputKey((_, key)) => match key.as_str() {
                "up" | "ctrl-p" | "down" | "ctrl-n" => {
                    let recent: Vec<bool> = self.entries().iter().take(MAX_ROWS).map(|e| e.recent).collect();
                    self.selected = match key.as_str() {
                        "up" | "ctrl-p" => self.selected.saturating_sub(1),
                        _ => (self.selected + 1).min(recent.len().saturating_sub(1)),
                    };
                    host::scroll_to_child(ROWS, row_child(&recent, self.selected));
                }
                "escape" => host::close_modal(),
                "enter" => {
                    if let Some(entry) = self.entries().into_iter().nth(self.selected) {
                        self.run(entry.target);
                    }
                }
                _ => {}
            },
            UiEvent::InputSubmit(_) => {
                if let Some(entry) = self.entries().into_iter().nth(self.selected) {
                    self.run(entry.target);
                }
            }
            UiEvent::Action(a) => {
                if let Some(ix) = a.strip_prefix("run:").and_then(|s| s.parse::<usize>().ok())
                    && let Some(entry) = self.entries().into_iter().nth(ix)
                {
                    self.run(entry.target);
                }
            }
            _ => {}
        }
    }
}

/// Where row `ix` sits among the rows box's children, given which rows are
/// recent: "Recent" heads the list when the first one is, and "Everything
/// else" comes after the last recent one. The first row of a section gives
/// its heading's place, so the heading scrolls into view too.
fn row_child(recent: &[bool], ix: usize) -> u32 {
    let first_recent = recent.first() == Some(&true);
    let ends = recent.iter().position(|r| !r).filter(|_| first_recent);
    let before = usize::from(first_recent) + usize::from(ends.is_some_and(|end| ix >= end));
    let starts_section = (first_recent && ix == 0) || ends == Some(ix);
    (ix + before - usize::from(starts_section)) as u32
}

fn row(ix: usize, entry: Entry, selected: bool) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(10.)
        .px(12.)
        .py(7.)
        .rounded(8.)
        .text_sm()
        .when(selected, |d| d.bg("accent-soft"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(action("run", ix))
        .child(icon(&entry.icon).size(14.).text_color(if selected { "accent" } else { "text-faint" }))
        .child(div().flex_none().text_color("text").child(entry.title))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color("text-faint")
                .child(entry.detail),
        )
        .when_some(entry.keys, |d, keys| {
            d.child(
                div()
                    .px(6.)
                    .py(1.)
                    .rounded(4.)
                    .bg("surface")
                    .border_1()
                    .border_color("border")
                    .text_xs()
                    .text_color("text-muted")
                    .child(pretty_keys(&keys)),
            )
        })
}

fn section_label(label: &str) -> El {
    div().px(12.).pt(6.).pb(2.).text_xs().medium().text_color("text-faint").child(label.to_owned())
}

/// "cmd-shift-f" → "⌘⇧F".
fn pretty_keys(keys: &str) -> String {
    keys.split_whitespace()
        .map(|stroke| {
            stroke
                .split('-')
                .map(|part| match part {
                    "cmd" => "⌘".to_owned(),
                    "shift" => "⇧".to_owned(),
                    "alt" => "⌥".to_owned(),
                    "ctrl" => "⌃".to_owned(),
                    "escape" => "Esc".to_owned(),
                    "enter" => "↩".to_owned(),
                    other => other.to_uppercase(),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

export_plugin!(Palette);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_children_count_the_headings() {
        // Recent: [heading, r0, r1], Everything else: [heading, e2, e3].
        let recent = [true, true, false, false];
        assert_eq!((0..4).map(|ix| row_child(&recent, ix)).collect::<Vec<_>>(), vec![0, 2, 3, 5]);
        // Nothing recent: no headings.
        assert_eq!(row_child(&[false, false], 1), 1);
    }
}
