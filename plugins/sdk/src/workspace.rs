//! What the user is working on in the workspace on screen: where a panel that
//! opens on a folder (git history, files, an issue tracker) should open.
//!
//! The active thread is the one focused last, which can be in another
//! workspace; the layout says what the one on screen is about
//! (`host::current_workspace`). [`here`] reads that.

use crate::{Ref, host};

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

    /// It's a thread or project on another computer: panels that need its
    /// files say they aren't available (`crate::remote::NOT_HERE`).
    pub fn remote(&self) -> bool {
        match self {
            Here::Thread(id) | Here::Project(id) => crate::is_remote(id),
            Here::Nothing | Here::Unknown => false,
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
    /// now (a worktree it went into, say), or the project's folder. None for
    /// a thread or project on another computer: its folder isn't here (see
    /// [`Here::remote`]).
    pub fn folder(&self) -> Option<String> {
        if self.remote() {
            return None;
        }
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

/// Canonical tiling pane slot (`"pane-3"`) from any view slot inside that
/// pane, including sub-slots such as `"pane-3/header"` when a floating drawer
/// hangs from the pane's header.
fn pane_slot(slot: &str) -> Option<String> {
    let rest = slot.strip_prefix("pane-")?;
    let id = rest.split('/').next()?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| format!("pane-{id}"))
}

/// Open `reference` as a tab in the pane showing `thread`. Walks up from
/// `view` (a drawer section or summary view) first so the exact pane wins when
/// the same thread is open twice, then falls back to matching `thread:<id>`.
/// When another layout is active (or the thread pane isn't found), delegates to
/// [`host::open_in_tab`].
pub fn open_in_thread_tab(view: Option<u64>, thread: &str, reference: &str) {
    if host::current_layout() == "hal.layouts/tiling" {
        let views = host::views();
        let pane_from_view = view.and_then(|mut id| {
            for _ in 0..8 {
                let v = views.iter().find(|v| v.id == id)?;
                if let Some(slot) = pane_slot(&v.slot) {
                    return Some(slot);
                }
                id = v.parent?;
            }
            None
        });
        let target = Ref::thread(thread.to_owned()).as_string();
        let slot = pane_from_view.or_else(|| {
            views.into_iter().find(|v| v.reference == target).and_then(|v| pane_slot(&v.slot))
        });
        if let Some(slot) = slot {
            host::call_plugin(
                "hal.layouts",
                "open-at",
                &[reference.to_owned(), "--tab".into(), "--pane".into(), slot, "--focus".into()],
            );
            return;
        }
    }
    host::open_in_tab(reference);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_pane_slot_handles_docked_and_floating_header_slots() {
        assert_eq!(pane_slot("pane-3").as_deref(), Some("pane-3"));
        assert_eq!(pane_slot("pane-1048577/header").as_deref(), Some("pane-1048577"));
        assert_eq!(pane_slot("pane-3/header/drawer").as_deref(), Some("pane-3"));
        assert_eq!(pane_slot("sidebar"), None);
        assert_eq!(pane_slot("pane-"), None);
        assert_eq!(pane_slot("pane-abc"), None);
    }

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
