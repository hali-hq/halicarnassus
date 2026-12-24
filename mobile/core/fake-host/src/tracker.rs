//! Interactive panels the fake Mac offers (T-egkd), so the phone's text
//! inputs, menus, lazy lists, splits, commands, refused capabilities and
//! "start a thread" can be built against the fake host alone:
//!
//! - `panel:fake/tracker`, shaped like Tasks: a split (Issues | Detail, titled
//!   for the phone's tabs), a filter input and a "new issue" input that
//!   submits, a lazy list of issues whose rows come on request, a status
//!   picker overlay, commands (New issue, Refresh, a Show done toggle), "Run
//!   checks", which needs a capability the fake Mac refuses, and "Start
//!   thread", which makes a thread and opens it on the phone.
//! - `panel:fake/console`: a read-only terminal whose screen changes every
//!   two seconds, and a 2,000-line file.

use hal_remote_proto::view::{
    Align, Color, EventKind, Length, ListRow, NodeKind, OverlayAnchor, Style, ViewCommand, Weight,
};
use hal_remote_proto::{PanelOffer, PanelScope, ViewNode};

use super::views::Tree;

pub const TRACKER: &str = "panel:fake/tracker";
pub const CONSOLE: &str = "panel:fake/console";

/// The terminal's process and the file's handle the console shows.
pub const PROCESS: &str = "build";
pub const FILE: u32 = 1;
/// How many lines the console's file has.
pub const FILE_LINES: u64 = 2000;

/// The capability "Run checks" needs, which the fake Mac never granted.
pub const REFUSED: &str = "process";

pub fn offers() -> Vec<PanelOffer> {
    let offer = |panel: &str, title: &str, icon: &str| PanelOffer {
        plugin: "fake".into(),
        panel: panel.into(),
        title: title.into(),
        project: None,
        scope: PanelScope::Project,
        icon: Some(icon.into()),
        extension_point: None,
        summary: None,
        order: None,
        threads: None,
    };
    vec![offer("console", "Console", "terminal"), offer("tracker", "Tracker", "list")]
}

const STATUSES: [&str; 3] = ["todo", "in-progress", "done"];

#[derive(Clone)]
struct Issue {
    id: String,
    title: String,
    status: String,
    /// Goes up when it changes, so its row gets a new key.
    rev: u64,
}

impl Issue {
    fn key(&self) -> String {
        format!("{}@{}", self.id, self.rev)
    }
}

/// A text input's text as the fake Mac holds it for one view.
#[derive(Clone, Default)]
pub struct Input {
    pub text: String,
    pub edit: u64,
    pub reset: u64,
}

/// One tracker view's state.
pub struct Tracker {
    issues: Vec<Issue>,
    next: u32,
    pub filter: Input,
    pub new: Input,
    open: Option<String>,
    picker: bool,
    show_done: bool,
}

/// What an action or command asks of the fake Mac besides a new tree.
#[derive(Default)]
pub struct Asked {
    /// Start a thread in the view's project with this title, and open it
    /// on the phone.
    pub start_thread: Option<String>,
    /// Refuse this capability, as the Mac does for a phone's tap.
    pub refused: Option<&'static str>,
}

impl Tracker {
    pub fn new() -> Self {
        let issue = |id: &str, title: &str, status: &str| Issue {
            id: id.into(),
            title: title.into(),
            status: status.into(),
            rev: 1,
        };
        let mut issues = vec![
            issue("F-1", "Pick a name for the release", "in-progress"),
            issue("F-2", "Signup form validation", "todo"),
            issue("F-3", "Compress the screenshots", "todo"),
            issue("F-4", "Dark mode for the settings page", "done"),
        ];
        // Enough rows that the list has to be lazy.
        for n in 5..=60 {
            issues.push(issue(&format!("F-{n}"), &format!("Backlog item {n}"), "todo"));
        }
        Tracker {
            issues,
            next: 61,
            filter: Input::default(),
            new: Input::default(),
            open: Some("F-1".into()),
            picker: false,
            show_done: true,
        }
    }

    /// The keys of the rows the list shows now.
    fn keys(&self) -> Vec<String> {
        let filter = self.filter.text.to_lowercase();
        (self.issues.iter())
            .filter(|i| self.show_done || i.status != "done")
            .filter(|i| filter.is_empty() || i.title.to_lowercase().contains(&filter))
            .map(|i| self.row_key(i))
            .collect()
    }

    /// A row's key: a row's content never changes under its key, so it
    /// changes when the issue does, or is opened or closed (its highlight).
    fn row_key(&self, issue: &Issue) -> String {
        let open = self.open.as_deref() == Some(issue.id.as_str());
        format!("{}{}", issue.key(), if open { "*" } else { "" })
    }

    fn add(&mut self, title: &str) {
        let id = format!("F-{}", self.next);
        self.next += 1;
        self.issues.insert(
            0,
            Issue { id: id.clone(), title: title.into(), status: "todo".into(), rev: 1 },
        );
        self.open = Some(id);
    }

    /// A text input changed (`submit`: its send key).
    pub fn input(
        &mut self,
        input: &str,
        text: &str,
        seq: u64,
        reset: u64,
        submit: bool,
    ) -> Result<(), String> {
        let held = match input {
            "filter" => &mut self.filter,
            "new" => &mut self.new,
            _ => return Err("That input isn't in the view".into()),
        };
        // As the Mac: not an edit made before the phone saw the text reset.
        if seq >= held.edit && reset >= held.reset {
            held.text = text.into();
            held.edit = seq;
        }
        if input == "new" && submit && !text.trim().is_empty() {
            self.add(text.trim());
            // As a plugin clears its input after a submit.
            self.new.text.clear();
            self.new.reset += 1;
        }
        Ok(())
    }

    pub fn action(&mut self, action: &str) -> Asked {
        let mut asked = Asked::default();
        if let Some(id) = action.strip_prefix("open:") {
            self.open = Some(id.into());
            self.picker = false;
        } else if action == "picker" {
            self.picker = !self.picker;
        } else if action == "picker:close" {
            self.picker = false;
        } else if let Some(status) = action.strip_prefix("status:") {
            if let Some(issue) = self.open_issue_mut() {
                issue.status = status.into();
                issue.rev += 1;
            }
            self.picker = false;
        } else if let Some(id) = action.strip_prefix("start:") {
            asked.start_thread =
                self.issues.iter().find(|i| i.id == id).map(|i| format!("{}: {}", i.id, i.title));
        } else if action == "checks" {
            asked.refused = Some(REFUSED);
        }
        asked
    }

    /// One of [`Tracker::commands`] ran.
    pub fn command(&mut self, name: &str) -> Result<(), String> {
        match name {
            "new" => self.add("Untitled issue"),
            "refresh" => {}
            "show-done" => self.show_done = !self.show_done,
            _ => return Err("The view doesn't offer that command".into()),
        }
        Ok(())
    }

    pub fn commands(&self) -> Vec<ViewCommand> {
        let command = |name: &str, title: &str, on| ViewCommand {
            name: name.into(),
            title: title.into(),
            on,
            keys: Vec::new(),
        };
        vec![
            command("new", "New issue", None),
            command("refresh", "Refresh", None),
            command("show-done", "Show done issues", Some(self.show_done)),
        ]
    }

    fn open_issue_mut(&mut self) -> Option<&mut Issue> {
        let open = self.open.clone()?;
        self.issues.iter_mut().find(|i| i.id == open)
    }

    /// The panel: a split of the list and the open issue.
    pub fn tree(&self) -> Vec<ViewNode> {
        let mut t = Tree::default();
        let input = |t: &mut Tree, id: &str, placeholder: &str, held: &Input| {
            t.add(
                NodeKind::TextInput {
                    id: id.into(),
                    placeholder: placeholder.into(),
                    max_lines: 1,
                    value: Some(held.text.clone()),
                    edit: held.edit,
                    reset: held.reset,
                    intercept: vec![],
                },
                vec![
                    Style::P(10.0),
                    Style::Rounded(8.0),
                    Style::Border(1.0),
                    Style::BorderColor(token("border")),
                ],
                vec![],
            )
        };
        let filter = input(&mut t, "filter", "Filter issues", &self.filter);
        let new = input(&mut t, "new", "New issue… (send to add)", &self.new);
        let keys = self.keys();
        let count = t.text(&format!("{} issues", keys.len()), vec![muted()]);
        let list = t.add(
            NodeKind::List { id: "issues".into(), items: keys, follow_tail: false, rows: true },
            vec![Style::Grow(1.0), Style::MinH(Length::Px(200.0))],
            vec![],
        );
        let issues_pane = t.add(NodeKind::Container, column(8.0), vec![filter, new, count, list]);
        let detail = self.detail(&mut t);
        let split = t.add(
            NodeKind::Split {
                id: "main".into(),
                horizontal: true,
                sizes: vec![1.0, 1.0],
                titles: vec!["Issues".into(), "Detail".into()],
                min_size: 0.,
            },
            vec![Style::Grow(1.0)],
            vec![issues_pane, detail],
        );
        let title =
            t.text("Tracker", vec![Style::FontWeight(Weight::Semibold), Style::TextSize(17.0)]);
        t.add(
            NodeKind::Container,
            [column(12.0), vec![Style::P(12.0)]].concat(),
            vec![title, split],
        );
        t.nodes
    }

    fn detail(&self, t: &mut Tree) -> u32 {
        let Some(issue) =
            self.open.as_ref().and_then(|id| self.issues.iter().find(|i| i.id == *id))
        else {
            let none = t.text("Pick an issue", vec![muted()]);
            return t.add(NodeKind::Container, column(8.0), vec![none]);
        };
        let id = t.text(&issue.id, vec![muted(), Style::Mono]);
        let title =
            t.text(&issue.title, vec![Style::FontWeight(Weight::Medium), Style::TextSize(16.0)]);
        // The status button, with its picker floating below it.
        let label = t.text(&format!("Status: {} ▾", issue.status), vec![]);
        let mut status_children = vec![label];
        if self.picker {
            let options: Vec<u32> = STATUSES
                .iter()
                .map(|s| {
                    let mark = if *s == issue.status { "✓ " } else { "" };
                    let text = t.text(&format!("{mark}{s}"), vec![]);
                    let row = t.add(
                        NodeKind::Container,
                        vec![Style::Px(14.0), Style::Py(12.0), Style::MinH(Length::Px(44.0))],
                        vec![text],
                    );
                    t.on(row, EventKind::Click, &format!("status:{s}"));
                    row
                })
                .collect();
            let menu = t.add(
                NodeKind::Container,
                [
                    column(0.0),
                    vec![
                        Style::Bg(token("surface-raised")),
                        Style::Rounded(10.0),
                        Style::Shadow,
                        Style::MinW(Length::Px(180.0)),
                    ],
                ]
                .concat(),
                options,
            );
            t.on(menu, EventKind::ClickOutside, "picker:close");
            let overlay = t.add(NodeKind::Overlay(OverlayAnchor::BelowLeft), vec![], vec![menu]);
            status_children.push(overlay);
        }
        let status = t.add(NodeKind::Container, button(), status_children);
        t.on(status, EventKind::Click, "picker");
        let start_label = t.text("Start a thread", vec![]);
        let start = t.add(NodeKind::Container, button(), vec![start_label]);
        t.on(start, EventKind::Click, &format!("start:{}", issue.id));
        let checks_label = t.text("Run checks", vec![]);
        let checks = t.add(NodeKind::Container, button(), vec![checks_label]);
        t.on(checks, EventKind::Click, "checks");
        t.add(NodeKind::Container, column(10.0), vec![id, title, status, start, checks])
    }

    /// The rows of `keys` (those the list has now).
    pub fn rows(&self, keys: &[String]) -> Vec<ListRow> {
        keys.iter()
            .filter_map(|key| {
                let issue = self.issues.iter().find(|i| self.row_key(i) == *key)?;
                let mut t = Tree::default();
                let title = t.text(&issue.title, vec![Style::Truncate, Style::Grow(1.0)]);
                let status = t.text(&issue.status, vec![muted()]);
                let selected = self.open.as_deref() == Some(issue.id.as_str());
                let mut style = vec![
                    Style::FlexRow,
                    Style::Items(Align::Center),
                    Style::Gap(8.0),
                    Style::Px(10.0),
                    Style::MinH(Length::Px(44.0)),
                ];
                if selected {
                    style.push(Style::Bg(token("selection")));
                }
                let row = t.add(NodeKind::Container, style, vec![title, status]);
                t.on(row, EventKind::Click, &format!("open:{}", issue.id));
                Some(ListRow { key: key.clone(), nodes: t.nodes })
            })
            .collect()
    }
}

/// The console: a terminal over the file it writes.
pub fn console() -> Vec<ViewNode> {
    let mut t = Tree::default();
    let label = t.text("Build output", vec![muted()]);
    let terminal = t.add(
        NodeKind::TerminalText { process: PROCESS.into() },
        vec![Style::H(Length::Px(220.0)), Style::Bg(token("surface"))],
        vec![],
    );
    let file_label = t.text("build.log", vec![muted(), Style::Mono]);
    let file = t.add(
        NodeKind::FileText { file: FILE, line_numbers: true },
        vec![Style::Grow(1.0), Style::MinH(Length::Px(240.0))],
        vec![],
    );
    t.add(
        NodeKind::Container,
        [column(8.0), vec![Style::P(12.0)]].concat(),
        vec![label, terminal, file_label, file],
    );
    t.nodes
}

/// The terminal's screen `seconds` after the view was mounted: it ticks.
pub fn screen(seconds: u64) -> Vec<String> {
    let mut lines = vec!["$ cargo build --release".to_owned()];
    let steps = ["Compiling hal-remote-proto", "Compiling hal-mobile-core", "Compiling fake-host"];
    for (n, step) in steps.iter().enumerate() {
        if seconds >= 2 * n as u64 {
            lines.push(format!("   {step} v0.1.0"));
        }
    }
    lines.push(format!("    Building [{}>] {seconds}s", "=".repeat((seconds % 20) as usize)));
    lines
}

/// Lines `start..start + count` of the console's file.
pub fn file_lines(start: u64, count: u32) -> Vec<String> {
    (start..(start + u64::from(count)).min(FILE_LINES))
        .map(|n| format!("[{:>5}] step {} finished in {} ms", n + 1, n % 37, (n * 7919) % 1000))
        .collect()
}

fn token(name: &str) -> Color {
    Color::Token(name.into())
}

fn muted() -> Style {
    Style::TextColor(token("text-muted"))
}

fn column(gap: f32) -> Vec<Style> {
    vec![Style::FlexCol, Style::Gap(gap)]
}

fn button() -> Vec<Style> {
    vec![
        Style::FlexRow,
        Style::Items(Align::Center),
        Style::Px(14.0),
        Style::MinH(Length::Px(44.0)),
        Style::Rounded(8.0),
        Style::Bg(token("surface-raised")),
        Style::SelfAlign(Align::Start),
    ]
}
