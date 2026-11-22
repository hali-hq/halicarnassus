//! "New thread in a worktree…": a small window asking for the worktree's
//! name and, optionally, the thread's first message.

use hal_sdk::*;

/// The window's panel, unqualified.
pub const PANEL: &str = "new-worktree";
const NAME: &str = "worktree-name";
const PROMPT: &str = "worktree-prompt";
const FOCUS_TIMER: &str = "focus-worktree";

/// What the window holds while it's open.
#[derive(Default)]
pub struct Form {
    /// The view showing it: a new view (opened again) starts a fresh form.
    view: u64,
    /// A folder in the repository to branch from.
    cwd: String,
    name: String,
    prompt: String,
    error: Option<String>,
}

/// Open the window for the repository `cwd` is in.
pub fn open(cwd: &str) {
    host::open_modal(&format!("hal.sidebar/{PANEL}"), &props(&[("cwd", cwd)]));
}

/// The folder to branch from when none was given (opened from ⌘K): the
/// active thread's, else the first project's.
fn default_cwd() -> String {
    host::active_thread()
        .and_then(|id| host::thread(&id))
        .map(|t| t.cwd)
        .or_else(|| host::projects().into_iter().next().map(|p| p.path))
        .unwrap_or_default()
}

impl Form {
    pub fn render(&mut self, view: &ViewInfo) -> El {
        if self.view != view.id {
            *self = Form {
                view: view.id,
                cwd: prop(view, "cwd")
                    .filter(|c| !c.is_empty())
                    .unwrap_or_else(default_cwd),
                ..Form::default()
            };
            // The inputs keep their text between openings: start empty.
            host::set_input_text(NAME, "");
            host::set_input_text(PROMPT, "");
            host::set_timer(30, FOCUS_TIMER);
        }
        let project = host::projects()
            .into_iter()
            // Whole folders: `/a/foo-bar` isn't in `/a/foo`.
            .filter(|p| std::path::Path::new(&self.cwd).starts_with(&p.path))
            .max_by_key(|p| p.path.len());
        let repo = project.map_or_else(|| self.cwd.clone(), |p| p.name);
        let name = self.branch_name();
        let path = if name.is_empty() {
            ".claude/worktrees/<name>".to_owned()
        } else {
            format!(".claude/worktrees/{name}")
        };
        let label = |text: &str| {
            div()
                .text_xs()
                .medium()
                .text_color("text-muted")
                .child(text.to_owned())
        };
        let field = |input: El| {
            div()
                .px(10.)
                .py(6.)
                .rounded(6.)
                .bg("surface")
                .border_1()
                .border_color("border")
                .text_sm()
                .child(input)
        };
        div()
            .w_full()
            .flex_col()
            .gap(10.)
            .p(16.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(icon("git-branch").size(16.).text_color("accent"))
                    .child(div().text_base().medium().text_color("text").child(format!("New thread in a worktree of {repo}"))),
            )
            .child(label("Branch and worktree name"))
            .child(field(
                text_input(NAME, "fix-the-thing").max_lines(1).intercept(&["enter", "escape", "tab"]),
            ))
            .child(div().text_xs().text_color("text-faint").child(format!(
                "A new branch from the main checkout's HEAD (or the existing branch of that name), in {path}"
            )))
            .child(label("First message (optional)"))
            .child(field(
                text_input(PROMPT, "What should Claude do there?")
                    .max_lines(6)
                    .intercept(&["enter", "escape", "tab"]),
            ))
            .when_some(self.error.clone(), |d, err| d.child(div().text_xs().text_color("danger").child(err)))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(div().flex_1().text_xs().text_color("text-faint").child(
                        "Enter to start it · Shift-Enter for a new line · Tab to switch fields · Esc to cancel",
                    ))
                    .child(button("Start thread").on_click("worktree-create")),
            )
    }

    /// Handle an event meant for the form; `false` if it wasn't one.
    pub fn handle(&mut self, event: &UiEvent) -> bool {
        match event {
            UiEvent::Timer(t) if t == FOCUS_TIMER => host::focus_input(NAME),
            UiEvent::InputChanged(state) if state.id == NAME => {
                self.name = state.text.clone();
                self.error = None;
            }
            UiEvent::InputChanged(state) if state.id == PROMPT => self.prompt = state.text.clone(),
            UiEvent::InputKey((state, key)) if state.id == NAME || state.id == PROMPT => {
                match key.as_str() {
                    "enter" => self.create(),
                    "escape" => host::close_modal(),
                    "tab" => host::focus_input(if state.id == NAME { PROMPT } else { NAME }),
                    _ => {}
                }
            }
            UiEvent::InputSubmit(state) if state.id == NAME || state.id == PROMPT => self.create(),
            UiEvent::Action(a) if a == "worktree-create" => self.create(),
            _ => return false,
        }
        true
    }

    /// The name as typed, with spaces as dashes ("fix the thing" →
    /// "fix-the-thing").
    fn branch_name(&self) -> String {
        self.name.split_whitespace().collect::<Vec<_>>().join("-")
    }

    fn create(&mut self) {
        match host::new_worktree_thread(&self.cwd, &self.branch_name(), self.prompt.trim()) {
            Ok(_) => {
                host::close_modal();
                // The next open starts afresh.
                self.view = 0;
            }
            Err(err) => self.error = Some(err),
        }
    }
}
