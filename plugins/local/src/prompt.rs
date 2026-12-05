//! What the model reads: a short system prompt that stays the same from
//! turn to turn (so the server's prefix cache keeps it), and the app's state
//! in front of each question (the threads with their statuses, the thread
//! the user is looking at), so most questions need no tool call.
//!
//! The wording carries what the benchmark taught (T-odye): spell the
//! statuses out, say that most threads being in one project doesn't make it
//! the default, and say to call `escalate` rather than talk about it.

/// A thread, as the state lists it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThreadLine {
    pub id: String,
    /// `working`, `waiting` or `idle`.
    pub status: &'static str,
    /// Seconds since it last changed.
    pub age: u64,
    pub project: String,
    pub title: String,
}

/// Where the thread works, for the system prompt.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Setting {
    /// Its folder.
    pub cwd: String,
    /// The project that folder is (name), or `None` when it has none of its
    /// own (the mini-agent, which stands above every project).
    pub project: Option<String>,
    /// Every project: (name, folder).
    pub projects: Vec<(String, String)>,
    /// Anything the thread's starter asked to add.
    pub instructions: Option<String>,
}

/// Threads listed in the state, at most.
pub const MAX_THREADS: usize = 30;

pub fn system(setting: &Setting) -> String {
    let place = match &setting.project {
        Some(name) => format!(
            "You work in the project {name} ({}). Files, searches and issues are in it unless the \
             user names another project.",
            setting.cwd
        ),
        None => "You have no project of your own. When something needs a project (filing an \
                 issue, a search) and the user didn't name one, ask which. Most threads being in \
                 one project does not make it the default. Don't call create_issue without a \
                 project the user named."
            .to_owned(),
    };
    let projects = setting
        .projects
        .iter()
        .map(|(name, path)| format!("{name} = {path}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut prompt = format!(
        "You are a small, fast assistant running on the user's machine inside Hal (Halicarnassus), a \
desktop app where the user runs coding-agent threads, one per conversation, grouped by project. \
You answer quick questions about Hal, its threads and the user's files, and do small chores.

{place}

Rules:
- Act only on the last message. Earlier ones have been dealt with (answered, or handed to \
Claude): never act on them again.
- Be brief: a few lines. Answer, then stop.
- Answer from the context in the user's message when you can. Use a tool only when it doesn't \
have what you need.
- Use the hal tool for app commands, including checking and enabling plugins. For plugin setup, guide the user through terminal installation or sign-in, then recheck and enable the plugin.\n\
- Actions (hal, create_issue, send_to_thread) are shown to the user to approve; just call them. File \
an issue only when the user asks for one to be filed: asking for the work itself is for escalate.
- Requests that need real work (writing or changing code, refactoring, debugging, running shell \
commands or tests, design, long investigation) are not yours: call the escalate tool. Don't \
answer them in text and don't ask questions first; escalating hands the whole request to Claude, \
a bigger model. Also escalate when you can't answer confidently.

A thread's status is one of: \"working\" (running a turn now), \"idle\" (done, nothing needed), \
or \"waiting\" (needs the user: a question or a permission). \"Waiting for me\" means status \
\"waiting\"; if no thread has it, say none are.

Projects: {projects}."
    );
    if let Some(extra) = setting.instructions.as_deref().filter(|i| !i.trim().is_empty()) {
        prompt.push_str("\n\n");
        prompt.push_str(extra.trim());
    }
    prompt
}

/// The state put in front of a question: the time, the threads, and the
/// thread the user is looking at with its last entries.
pub fn state(now: &str, threads: &[ThreadLine], focused: Option<(&ThreadLine, &str)>) -> String {
    let mut out = format!("<context>\nNow: {now}.\n");
    if threads.is_empty() {
        out.push_str("No other threads.\n");
    } else {
        out.push_str("Threads (id · status · last active · project · title), most recent first:\n");
        for t in threads.iter().take(MAX_THREADS) {
            out.push_str("- ");
            out.push_str(&line(t));
            out.push('\n');
        }
    }
    if let Some((thread, entries)) = focused {
        out.push_str("The thread the user is looking at (\"this thread\", \"it\", \"here\"): ");
        out.push_str(&line(thread));
        out.push('\n');
        out.push_str(entries.trim_end());
        out.push('\n');
    }
    out.push_str("</context>");
    out
}

fn line(t: &ThreadLine) -> String {
    let title = if t.title.is_empty() { "(untitled)" } else { t.title.as_str() };
    format!("{} · {} · {} · {} · {title}", short_id(&t.id), t.status, age(t.age), t.project)
}

/// The start of a thread id the state shows (enough to tell them apart).
pub fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// "now", "5m ago", "3h ago", "2d ago".
pub fn age(seconds: u64) -> String {
    match seconds {
        0..60 => "now".into(),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86_400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

/// The question as the model gets it: the state, then the message,
/// labelled. Without the label a small model reads a short message ("thanks")
/// as a cue to redo the last request (4 of 5 runs did, against 0 of 5 with
/// it; a system message for the state worked too, but Qwen's chat template
/// refuses one after the first on llama.cpp and LM Studio).
pub fn question(state: &str, text: &str) -> String {
    format!("{state}\n\n{LABEL}{text}")
}

/// What comes between the state and the user's message.
pub const LABEL: &str = "The user's message (reply to this one):\n";

/// The question as sent, without the `<focused-thread id="…" …/>` line the
/// mini-agent puts first, and that thread's id.
pub fn focused_thread(text: &str) -> (Option<String>, String) {
    let Some((first, rest)) = text.split_once('\n') else { return (None, text.to_owned()) };
    if !first.starts_with("<focused-thread") {
        return (None, text.to_owned());
    }
    let id = first
        .split_once("id=\"")
        .and_then(|(_, after)| after.split_once('"'))
        .map(|(id, _)| id.to_owned());
    (id, rest.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(project: Option<&str>) -> Setting {
        Setting {
            cwd: "/p/app".into(),
            project: project.map(str::to_owned),
            projects: vec![("app".into(), "/p/app".into()), ("web".into(), "/p/web".into())],
            instructions: Some("Extra.".into()),
        }
    }

    #[test]
    fn the_prompt_says_where_it_works() {
        let mine = system(&setting(Some("app")));
        assert!(mine.contains("You work in the project app (/p/app)"));
        assert!(mine.ends_with("Projects: app = /p/app, web = /p/web.\n\nExtra."));
        let above = system(&setting(None));
        assert!(above.contains("does not make it the default"));
        assert!(above.contains("call the escalate tool"));
    }

    #[test]
    fn the_prompt_stays_lean() {
        // ~4 characters a token: well under the 1-2k-token budget with tools.
        assert!(system(&setting(None)).len() < 2800, "{}", system(&setting(None)).len());
    }

    #[test]
    fn state_lists_threads_and_the_focused_one() {
        let t = ThreadLine {
            id: "0123456789".into(),
            status: "waiting",
            age: 125,
            project: "app".into(),
            title: "Fix".into(),
        };
        let state = state("Tue 24 Nov, 10:31", std::slice::from_ref(&t), Some((&t, "user: hi\n")));
        assert!(state.contains("- 01234567 · waiting · 2m ago · app · Fix\n"), "{state}");
        assert!(state.contains("looking at (\"this thread\", \"it\", \"here\"): 01234567"));
        assert!(state.ends_with("user: hi\n</context>"));
    }

    #[test]
    fn reads_the_focused_thread_line() {
        let (id, rest) = focused_thread("<focused-thread id=\"t1\" title=\"x\" />\nWhat's up?");
        assert_eq!((id.as_deref(), rest.as_str()), (Some("t1"), "What's up?"));
        assert_eq!(focused_thread("plain\ntext"), (None, "plain\ntext".into()));
    }
}
