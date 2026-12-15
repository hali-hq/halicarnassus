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

/// Whether `thread` is still alive: remote threads stay alive unless the host
/// confirms they are [`host::Existence::Removed`] or
/// [`host::Existence::Forgotten`] (offline and pending-sync threads keep their
/// remote identity); local threads must still be known to [`host::thread`].
fn thread_alive(thread: &str) -> bool {
    thread_alive_with(thread, host::thread_presence, |t| host::thread(t).is_some())
}

/// Pure core of [`thread_alive`], parameterized on remote presence and local
/// thread existence for tests.
fn thread_alive_with(
    thread: &str,
    presence: impl Fn(&str) -> host::Existence,
    known_local: impl Fn(&str) -> bool,
) -> bool {
    if crate::is_remote(thread) {
        !matches!(presence(thread), host::Existence::Removed | host::Existence::Forgotten)
    } else {
        known_local(thread)
    }
}

/// The owning project id/path of `thread`: [`host::remote_thread_info`]'s
/// `project` for a remote thread, else the local project holding it in
/// [`host::projects`].
fn project_of_thread(thread: &str) -> Option<String> {
    if crate::is_remote(thread) {
        host::remote_thread_info(thread).map(|r| r.project)
    } else {
        host::projects().into_iter().find(|p| p.threads.iter().any(|t| t == thread)).map(|p| p.path)
    }
}

/// The extra folders of `thread`'s project (Settings → Projects): none for
/// a thread on another computer or with no project. In such a project the
/// agent, not the app, decides on a new worktree ([`WORKTREE_NOTE_META`]).
pub fn extra_folders_of(thread: &str) -> Vec<String> {
    if crate::is_remote(thread) {
        return Vec::new();
    }
    project_of_thread(thread).map(|p| host::project_folders(&p)).unwrap_or_default()
}

/// Send-options meta for a first message that asks for a new worktree in a
/// project with extra folders: the app makes none, and tells the agent the
/// user wants one (the host adds that, out of sight).
pub const WORKTREE_NOTE_META: &str = "hal.worktree-note";

/// The layout publishes here its workspaces' ids, which stay the same
/// across restarts, the one on screen first: one value, [`IDS_KEY`], a JSON
/// array of numbers. A plugin that keeps a setting per workspace keys it by
/// these.
pub const IDS_CHANNEL: &str = "hal.layouts.workspaces/v1";
/// The key of [`IDS_CHANNEL`]'s one value.
pub const IDS_KEY: &str = "ids";

/// The workspaces' ids, the one on screen first ([`IDS_CHANNEL`]); empty
/// until the layout has said, or with another layout.
pub fn ids() -> Vec<u32> {
    if host::current_layout() != "hal.layouts/tiling" {
        return Vec::new();
    }
    crate::channels::published(IDS_CHANNEL, None)
        .into_iter()
        .find(|v| v.plugin == "hal.layouts" && v.key == IDS_KEY)
        .map(|v| parse_ids(&v.value))
        .unwrap_or_default()
}

fn parse_ids(json: &str) -> Vec<u32> {
    use crate::json::Value;
    let Some(value) = Value::parse(json) else { return Vec::new() };
    let Some(ids) = value.as_array() else { return Vec::new() };
    ids.iter()
        .filter_map(Value::as_f64)
        .filter(|id| id.fract() == 0. && (0. ..=f64::from(u32::MAX)).contains(id))
        .map(|id| id as u32)
        .collect()
}

/// What the workspace on screen is about, as the layout says.
pub fn here() -> Here {
    let Some(context) = host::current_workspace() else { return Here::Unknown };
    resolve_context(context.project, context.thread, thread_alive, project_of_thread)
}

/// The paired computer the workspace on screen is tagged with (its server's
/// id): its own computer, whose panes and rows go unmarked while what's on
/// this device gets [`crate::remote::this_device_mark`]. Only the explicit
/// tag counts, never the thread it shows ([`Here::project`] would): an
/// untagged workspace focused on another computer's thread keeps every
/// mark. None too before the layout has said what's on screen, and for a
/// forgotten computer's tag.
pub fn tagged_computer() -> Option<String> {
    tagged_project().and_then(|p| crate::remote::server_id(&p).map(str::to_owned))
}

/// The paired computer's project the workspace on screen is tagged with
/// (`remote:<server>:<path>`), as [`tagged_computer`] goes by: none for
/// an untagged workspace, one about this device's project or a forgotten
/// computer's.
pub fn tagged_project() -> Option<String> {
    tagged_project_with(host::current_workspace(), |id| {
        host::remote_servers().iter().any(|s| s.id == id)
    })
}

fn tagged_project_with(
    context: Option<host::WorkspaceContext>,
    paired: impl Fn(&str) -> bool,
) -> Option<String> {
    let project = context?.project?;
    crate::remote::tagged_server(Some(&project), paired)?;
    Some(project)
}

/// Filter `thread` by `is_alive`, then resolve `(project, thread)` via [`resolve`].
fn resolve_context(
    project: Option<String>,
    thread: Option<String>,
    is_alive: impl Fn(&str) -> bool,
    project_of: impl Fn(&str) -> Option<String>,
) -> Here {
    let thread = thread.filter(|t| is_alive(t));
    resolve(project, thread, project_of)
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

    /// The owning project (local folder path or qualified `remote:` project id):
    /// the project itself for [`Here::Project`], or the thread's owning project
    /// for [`Here::Thread`]. `None` for [`Here::Nothing`] / [`Here::Unknown`]
    /// or a thread whose project is unknown.
    pub fn project(&self) -> Option<String> {
        self.project_with(project_of_thread)
    }

    fn project_with(&self, project_of: impl Fn(&str) -> Option<String>) -> Option<String> {
        match self {
            Here::Project(project) => Some(project.clone()),
            Here::Thread(thread) => project_of(thread),
            Here::Nothing | Here::Unknown => None,
        }
    }

    /// The owning local project folder path, if this context is local and its
    /// project is local (`None` when [`Self::remote`] or when the owning
    /// project is remote or unknown).
    pub fn local_project(&self) -> Option<String> {
        self.local_project_with(project_of_thread)
    }

    fn local_project_with(&self, project_of: impl Fn(&str) -> Option<String>) -> Option<String> {
        if self.remote() {
            return None;
        }
        self.project_with(project_of).filter(|p| !crate::is_remote(p))
    }

    /// The folder to open on: a thread's checkout's top folder where it works
    /// now (a worktree it went into, say), or the project's folder. None for
    /// a thread or project on another computer: its folder isn't here (see
    /// [`Here::remote`]).
    pub fn folder(&self) -> Option<String> {
        self.folder_with(host::thread_location)
    }

    fn folder_with(
        &self,
        thread_location: impl Fn(&str) -> Option<host::WorkLocation>,
    ) -> Option<String> {
        if self.remote() {
            return None;
        }
        match self {
            Here::Thread(thread) => {
                let location = thread_location(thread)?;
                Some(location.checkout.unwrap_or(location.dir)).filter(|p| !crate::is_remote(p))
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
/// [`host::open_in_tab`]. So does a view another device mounted (a paired
/// computer's drawer): its tab opens in that computer's window, beside it.
pub fn open_in_thread_tab(view: Option<u64>, thread: &str, reference: &str) {
    if view.is_some_and(|id| host::phone_views().iter().any(|v| v.id == id)) {
        host::open_in_tab(reference);
        return;
    }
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
    fn workspace_ids_read_whole_numbers_only() {
        assert_eq!(parse_ids("[3, 0, 1]"), [3, 0, 1]);
        assert_eq!(parse_ids("[2, -1, 1.5, \"x\", 4]"), [2, 4]);
        assert!(parse_ids("{}").is_empty());
        assert!(parse_ids("not json").is_empty());
    }

    #[test]
    fn the_own_computer_comes_from_the_explicit_tag_only() {
        const B: &str = "0123456789abcdef";
        let paired = |id: &str| id == B;
        let ctx = |project: Option<&str>, thread: Option<&str>| {
            Some(host::WorkspaceContext {
                project: project.map(str::to_owned),
                thread: thread.map(str::to_owned),
            })
        };
        let on_b = format!("remote:{B}:/Users/me/app");
        // Tagged with B's project.
        assert_eq!(tagged_project_with(ctx(Some(&on_b), None), paired), Some(on_b.clone()));
        // Untagged, focused on a thread on B: no own computer, every mark stays.
        let thread = format!("remote:{B}:2b1c");
        assert_eq!(tagged_project_with(ctx(None, Some(&thread)), paired), None);
        // No layout snapshot yet: none, never "local".
        assert_eq!(tagged_project_with(None, paired), None);
        // A local tag, and a forgotten computer's tag.
        assert_eq!(tagged_project_with(ctx(Some("/Users/me/app"), None), paired), None);
        let forgotten = "remote:fedcba9876543210:/Users/me/app";
        assert_eq!(tagged_project_with(ctx(Some(forgotten), None), paired), None);
    }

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
            "a1" | "a2" | "a-wt" => Some("/a".into()),
            "b1" => Some("/b".into()),
            "remote:srv1:r1" => Some("remote:srv1:/srv/p".into()),
            "remote:srv1:r2" => Some("remote:srv1:/srv/other".into()),
            // Offline/unknown remote thread whose project isn't cached yet.
            "remote:srv1:offline" => None,
            _ => None,
        }
    }

    fn is_alive_with<'a>(
        local_known: &'a [&'a str],
        presence: impl Fn(&str) -> host::Existence + 'a,
    ) -> impl Fn(&str) -> bool + 'a {
        move |t: &str| thread_alive_with(t, &presence, |id| local_known.contains(&id))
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

    #[test]
    fn tagged_local_workspace_distinguishes_matching_worktree_from_foreign_thread() {
        let alive = is_alive_with(&["a-wt", "b1"], |_| host::Existence::Removed);
        let matching = resolve_context(s("/a"), s("a-wt"), &alive, project_of);
        assert_eq!(matching, Here::Thread("a-wt".into()));
        assert!(!matching.remote());
        assert_eq!(matching.project_with(project_of).as_deref(), Some("/a"));
        assert_eq!(matching.local_project_with(project_of).as_deref(), Some("/a"));
        assert_eq!(
            matching.folder_with(|t| {
                (t == "a-wt").then(|| host::WorkLocation {
                    dir: "/a/.hal/worktrees/feat".into(),
                    checkout: Some("/a/.hal/worktrees/feat".into()),
                    branch: Some("feat".into()),
                    commit: None,
                    worktree: true,
                    worktree_status: None,
                })
            }),
            Some("/a/.hal/worktrees/feat".into())
        );

        // Foreign thread collapses to the tagged project.
        let foreign = resolve_context(s("/a"), s("b1"), &alive, project_of);
        assert_eq!(foreign, Here::Project("/a".into()));
        assert_eq!(foreign.project_with(project_of).as_deref(), Some("/a"));
        assert_eq!(foreign.local_project_with(project_of).as_deref(), Some("/a"));
        assert_eq!(foreign.folder_with(|_| None).as_deref(), Some("/a"));
    }

    #[test]
    fn tagged_remote_workspace_matches_remote_thread_and_rejects_foreign() {
        let alive = is_alive_with(&[], |t| match t {
            "remote:srv1:r1" | "remote:srv1:r2" => host::Existence::Present,
            "remote:srv1:gone" => host::Existence::Removed,
            _ => host::Existence::Offline,
        });
        let matched =
            resolve_context(s("remote:srv1:/srv/p"), s("remote:srv1:r1"), &alive, project_of);
        assert_eq!(matched, Here::Thread("remote:srv1:r1".into()));
        assert!(matched.remote());
        assert_eq!(matched.project_with(project_of).as_deref(), Some("remote:srv1:/srv/p"));
        assert_eq!(matched.local_project_with(project_of), None);
        assert_eq!(matched.folder_with(|_| unreachable!("remote has no local folder")), None);

        // Foreign remote thread falls back to tagged remote project.
        let foreign =
            resolve_context(s("remote:srv1:/srv/p"), s("remote:srv1:r2"), &alive, project_of);
        assert_eq!(foreign, Here::Project("remote:srv1:/srv/p".into()));
        assert!(foreign.remote());
        assert_eq!(foreign.project_with(project_of).as_deref(), Some("remote:srv1:/srv/p"));
        assert_eq!(foreign.local_project_with(project_of), None);
        assert_eq!(foreign.folder_with(|_| None), None);

        // Removed remote thread falls back to tagged remote project.
        let gone =
            resolve_context(s("remote:srv1:/srv/p"), s("remote:srv1:gone"), &alive, project_of);
        assert_eq!(gone, Here::Project("remote:srv1:/srv/p".into()));
    }

    #[test]
    fn untagged_remote_threads_preserve_identity_when_online_offline_or_pending() {
        for (existence, keep) in [
            (host::Existence::Present, true),
            (host::Existence::Offline, true),
            (host::Existence::PendingSync, true),
            (host::Existence::Removed, false),
            (host::Existence::Forgotten, false),
        ] {
            let alive = is_alive_with(&[], |_| existence);
            let got = resolve_context(None, s("remote:srv1:offline"), &alive, project_of);
            if keep {
                assert_eq!(got, Here::Thread("remote:srv1:offline".into()), "{existence:?}");
                assert!(got.remote(), "{existence:?}");
                assert_eq!(got.local_project_with(project_of), None);
                assert_eq!(got.folder_with(|_| None), None);
            } else {
                assert_eq!(got, Here::Nothing, "{existence:?}");
                assert!(!got.remote());
                assert_eq!(got.project_with(project_of), None);
                assert_eq!(got.local_project_with(project_of), None);
                assert_eq!(got.folder_with(|_| None), None);
            }
        }
        assert_eq!(Here::Unknown.project_with(project_of), None);
        assert_eq!(Here::Unknown.local_project_with(project_of), None);
        assert_eq!(Here::Unknown.folder_with(|_| None), None);
    }
}
