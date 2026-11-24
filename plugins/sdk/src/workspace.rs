//! What the user is working on in the workspace on screen: where a panel that
//! opens on a folder (git history, files, an issue tracker) should open.
//!
//! The active thread is the one focused last, which can be in another
//! workspace; the layout says what the one on screen is about
//! (`host::current_workspace`). [`here`] reads that.

use crate::host;

/// What the workspace on screen is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Here {
    /// A thread it shows (the one in the pane focused most recently), in its
    /// project if it's tagged with one.
    Thread(String),
    /// The project it's tagged with: no pane there shows one of its threads.
    Project(String),
    /// It isn't tagged and shows no thread: nothing to go by. Don't reach
    /// for another workspace's thread.
    Nothing,
    /// The layout doesn't say (it has no workspaces): go by the active
    /// thread ([`Here::or_active_thread`]).
    Unknown,
}

/// What the workspace on screen is about, as the layout says.
pub fn here() -> Here {
    let Some(context) = host::current_workspace() else { return Here::Unknown };
    let thread = context.thread.filter(|t| host::thread(t).is_some());
    resolve(context.project, thread, |thread| {
        host::projects().into_iter().find(|p| p.threads.iter().any(|t| t == thread)).map(|p| p.path)
    })
}

/// A workspace tagged with `project` and showing `thread`: the thread if it's
/// in that project (`project_of`), else the project.
fn resolve(
    project: Option<String>,
    thread: Option<String>,
    project_of: impl Fn(&str) -> Option<String>,
) -> Here {
    match (project, thread) {
        (Some(project), Some(thread))
            if project_of(&thread).as_deref() == Some(project.as_str()) =>
        {
            Here::Thread(thread)
        }
        (Some(project), _) => Here::Project(project),
        (None, Some(thread)) => Here::Thread(thread),
        (None, None) => Here::Nothing,
    }
}

impl Here {
    /// [`Here::Unknown`] becomes the active thread (or nothing).
    #[must_use]
    pub fn or_active_thread(self) -> Here {
        match self {
            Here::Unknown => host::active_thread().map_or(Here::Nothing, Here::Thread),
            here => here,
        }
    }

    /// The thread, if it's one.
    pub fn thread(&self) -> Option<&str> {
        match self {
            Here::Thread(thread) => Some(thread),
            _ => None,
        }
    }

    /// The folder to open on: a thread's checkout's top folder where it works
    /// now (a worktree it went into, say), or the project's folder.
    pub fn folder(&self) -> Option<String> {
        match self {
            Here::Thread(thread) => {
                let location = host::thread_location(thread)?;
                Some(location.checkout.unwrap_or(location.dir))
            }
            Here::Project(project) => Some(project.clone()),
            Here::Nothing | Here::Unknown => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_of(thread: &str) -> Option<String> {
        match thread {
            "a1" | "a2" => Some("/a".into()),
            "b1" => Some("/b".into()),
            _ => None,
        }
    }

    fn s(v: &str) -> Option<String> {
        Some(v.into())
    }

    #[test]
    fn a_tagged_workspace_goes_by_its_thread_in_that_project() {
        assert_eq!(resolve(s("/a"), s("a2"), project_of), Here::Thread("a2".into()));
    }

    #[test]
    fn a_tagged_workspace_showing_another_projects_thread_goes_by_its_project() {
        assert_eq!(resolve(s("/a"), s("b1"), project_of), Here::Project("/a".into()));
        assert_eq!(resolve(s("/a"), None, project_of), Here::Project("/a".into()));
    }

    #[test]
    fn an_untagged_workspace_goes_by_its_thread_or_nothing() {
        assert_eq!(resolve(None, s("b1"), project_of), Here::Thread("b1".into()));
        assert_eq!(resolve(None, None, project_of), Here::Nothing);
    }
}
