//! The ⌘K command palette: every plugin's commands, threads, and layouts in
//! one fuzzy list. Plugins contribute entries just by declaring commands.

use hal_sdk::*;

const INPUT: &str = "palette";

#[derive(Default)]
struct Palette {
    query: String,
    selected: usize,
}

#[derive(Clone)]
enum Target {
    Command(String),
    Thread(String),
    /// Something from the catalog: a panel, a terminal, an open file…
    Open(String),
    Layout(String),
    Plugins,
}

struct Entry {
    title: String,
    detail: String,
    keys: Option<String>,
    icon: String,
    target: Target,
}

impl Palette {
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
            });
        }
        all.push(Entry {
            title: "Plugins…".into(),
            detail: "Manage, customize and create plugins".into(),
            keys: None,
            icon: "puzzle".into(),
            target: Target::Plugins,
        });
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
            });
        }
        if self.query.trim().is_empty() {
            return all;
        }
        let mut scored: Vec<(i32, Entry)> = all
            .into_iter()
            .filter_map(|e| {
                let haystack = format!("{} {}", e.title, e.detail);
                util::fuzzy_score(self.query.trim(), &haystack).map(|s| (s, e))
            })
            .collect();
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored.into_iter().map(|(_, e)| e).collect()
    }

    fn open(&mut self) {
        self.query.clear();
        self.selected = 0;
        host::open_modal("hal.palette/palette", "{}");
        host::set_input_text(INPUT, "");
        // The input exists once the modal has rendered.
        host::set_timer(30, "focus");
    }

    fn run(&mut self, target: Target) {
        host::close_modal();
        match target {
            Target::Command(id) => host::run_command(&id),
            Target::Thread(id) => host::open(&Ref::thread(id).as_string(), Placement::Auto),
            Target::Open(reference) => host::open(&reference, Placement::Auto),
            Target::Layout(id) => host::set_layout(&id),
            Target::Plugins => host::open_modal("hal.plugins/plugins", "{\"modal\":\"true\"}"),
        }
    }
}

impl Plugin for Palette {
    fn manifest(&self) -> Manifest {
        manifest("hal.palette", "Command palette")
            .description("⌘K: run any plugin's commands, jump to threads, switch layouts")
            .panel("palette", "Command palette")
            .command("open", "Command palette", Some("cmd-k"))
            .build()
    }

    fn render(&mut self, _view: &ViewInfo) -> El {
        let entries = self.entries();
        self.selected = self.selected.min(entries.len().saturating_sub(1));
        let rows = entries.into_iter().take(60).enumerate().map(|(ix, entry)| {
            let selected = ix == self.selected;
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
        });
        div()
            .w_full()
            .max_h(480.)
            .flex_col()
            .rounded(14.)
            .bg("surface-raised")
            .border_1()
            .border_color("border-strong")
            .shadow()
            .overflow_hidden()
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
            .child(div().id("palette-rows").flex_1().min_h_0().scroll_y().p(6.).flex_col().children(rows))
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(c) if c == "open" => self.open(),
            UiEvent::Timer(t) if t == "focus" => host::focus_input(INPUT),
            UiEvent::InputChanged(state) => {
                if state.text != self.query {
                    self.query = state.text;
                    self.selected = 0;
                }
            }
            UiEvent::InputKey((_, key)) => match key.as_str() {
                "up" | "ctrl-p" => self.selected = self.selected.saturating_sub(1),
                "down" | "ctrl-n" => self.selected += 1,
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
