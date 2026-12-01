//! Paired computers' sections in the sidebar, below the local projects.
//!
//! Each paired server shows its name, connection state, its projects (empty
//! ones included) and their threads in the server's order. Offline keeps the
//! last list greyed; unpaired or unrecognised servers point to Settings →
//! Computers. Remote rows are read-only here: no pins, reordering, collapse
//! state, unseen dots, or thread-mutating actions.

use std::collections::HashMap;

use hal_sdk::host::{RemoteComputer, RemoteProject, RemoteServer, RemoteServerState, RemoteThread};
use hal_sdk::*;

/// Visual status for one paired server section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerStatus {
    /// Theme token for the status dot.
    pub dot: &'static str,
    /// Short state label shown beside the server name.
    pub label: &'static str,
    /// Grey out the cached projects/threads list beneath the header.
    pub greyed: bool,
    /// Show the inline prompt pointing to Settings → Computers.
    pub needs_settings: bool,
    /// Explanation shown above the Settings → Computers link.
    pub settings_note: Option<&'static str>,
    /// Notice shown when no projects are listed yet (not while searching).
    pub empty_note: &'static str,
}

/// Derive the sidebar status display from `server` and its matching entry in
/// `remote_computers()` (which carries `unknown` when the server no longer
/// recognises this desktop).
pub(crate) fn server_status(
    server: &RemoteServer,
    computer: Option<&RemoteComputer>,
) -> ServerStatus {
    let unknown = computer.is_some_and(|c| c.unknown);
    let dot = hal_sdk::remote::state_dot(server, unknown);
    let label = hal_sdk::remote::state_label(server, unknown);
    match server.state {
        RemoteServerState::Connected if server.synced => ServerStatus {
            dot,
            label,
            greyed: false,
            needs_settings: false,
            settings_note: None,
            empty_note: "No projects",
        },
        RemoteServerState::Connected => ServerStatus {
            dot,
            label,
            greyed: true,
            needs_settings: false,
            settings_note: None,
            empty_note: "Syncing projects…",
        },
        RemoteServerState::Connecting => ServerStatus {
            dot,
            label,
            greyed: true,
            needs_settings: false,
            settings_note: None,
            empty_note: "Connecting…",
        },
        RemoteServerState::Offline if unknown => ServerStatus {
            dot,
            label,
            greyed: true,
            needs_settings: true,
            settings_note: Some("This computer isn't recognised. Pair again in Settings."),
            empty_note: "",
        },
        RemoteServerState::Offline => ServerStatus {
            dot,
            label,
            greyed: true,
            needs_settings: false,
            settings_note: None,
            empty_note: "Offline",
        },
        RemoteServerState::Unpaired => ServerStatus {
            dot,
            label,
            greyed: true,
            needs_settings: true,
            settings_note: Some("This computer needs pairing again."),
            empty_note: "",
        },
    }
}

/// Order `project.threads` in the server's order, resolving each qualified id
/// against `by_id` and applying the sidebar search `words` (empty = all).
pub(crate) fn project_threads<'a>(
    server_name: &str,
    project: &RemoteProject,
    by_id: &HashMap<&str, &'a RemoteThread>,
    words: &[String],
) -> Vec<&'a RemoteThread> {
    let searching = !words.is_empty();
    let project_lc = searching.then(|| project.name.to_lowercase());
    let server_lc = searching.then(|| server_name.to_lowercase());
    project
        .threads
        .iter()
        .filter_map(|id| by_id.get(id.as_str()).copied())
        .filter(|rt| {
            if !searching {
                return true;
            }
            let title = rt.summary.title.as_deref().unwrap_or("New thread").to_lowercase();
            let p = project_lc.as_deref().unwrap_or("");
            let s = server_lc.as_deref().unwrap_or("");
            words.iter().all(|w| {
                let w = w.as_str();
                title.contains(w) || p.contains(w) || s.contains(w)
            })
        })
        .collect()
}

/// Right-click menu for a remote thread: view placement only (no thread-mutating
/// actions).
pub(crate) fn row_menu(id: &str, offscreen: bool) -> El {
    let item = |label: &str, hint: &str, act: String| ui::menu_item(label).hint(hint).on_click(act);
    ui::menu_frame(OverlayAnchor::BelowLeft, "close-menu")
        .id(format!("thread-menu-{id}"))
        .mt(2.)
        .w(220.)
        .child(item("Open", "", action("select", id)))
        .when(offscreen, |d| d.child(item("Open here", "⌥-click", action("open-here", id))))
        .child(item("Open in a new pane", "⌘-click", action("open-choosing", id)))
        .child(item("Open in a new tab", "⌘⇧-click", action("open-in-tab", id)))
}

/// Server section header row: cpu icon, server name, status dot and label.
pub(crate) fn server_header(
    node_id: String,
    server: &RemoteServer,
    status: &ServerStatus,
    cursor: bool,
    has_divider: bool,
) -> El {
    let tip = match status.settings_note {
        Some(note) => format!("{} — {note}", server.name),
        None => format!("{} · {}", server.name, status.label),
    };
    let label_color = if status.needs_settings { status.dot } else { "text-faint" };
    div()
        .id(node_id)
        .when(has_divider, |d| d.mt(4.).pt(10.).border_t(1.).border_color("border"))
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .px(8.)
                .py(4.)
                .rounded(6.)
                .text_xs()
                .medium()
                .text_color("text-muted")
                .when(cursor, |d| d.bg("selection").text_color("text"))
                .when(status.needs_settings, |d| {
                    d.hover(|s| s.bg("surface-hover").text_color("text")).on_click("open-computers")
                })
                .tooltip(tip)
                .child(icon("cpu").size(12.).flex_none().text_color("text-faint"))
                .child(div().flex_1().min_w_0().truncate().child(server.name.clone()))
                .child(
                    div()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(5.)
                        .child(div().flex_none().size(6.).rounded_full().bg(status.dot))
                        .child(div().text_xs().text_color(label_color).child(status.label)),
                ),
        )
}

/// Inline callout shown under an unrecognised or unpaired server, pointing to
/// Settings → Computers.
pub(crate) fn settings_callout(server_id: &str, status: &ServerStatus) -> El {
    let note = status.settings_note.unwrap_or("Check this computer in Settings.");
    let (border, bg) = if status.dot == "danger" {
        (faded("danger", 0.35), "danger-soft")
    } else {
        (faded("warning", 0.35), "warning-soft")
    };
    div()
        .id(format!("remote-settings-{server_id}"))
        .mx(4.)
        .px(8.)
        .py(6.)
        .rounded(6.)
        .border_1()
        .border_color(border)
        .bg(bg)
        .flex_col()
        .gap(4.)
        .child(div().text_xs().text_color("text-muted").child(note))
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(4.)
                .text_xs()
                .medium()
                .text_color("accent")
                .hover(|s| s.underline())
                .cursor_pointer()
                .on_click("open-computers")
                .child("Open Settings → Computers"),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::host::RemoteComputerState;

    fn server(state: RemoteServerState, synced: bool) -> RemoteServer {
        RemoteServer { id: "0123456789abcdef".into(), name: "Linux box".into(), state, synced }
    }

    fn computer(unknown: bool) -> RemoteComputer {
        RemoteComputer {
            id: "0123456789abcdef".into(),
            name: "Linux box".into(),
            state: RemoteComputerState::Offline,
            pairing: false,
            digits: None,
            confirmed: false,
            note: None,
            retrying: false,
            unknown,
            projects: 0,
            threads: 0,
            paired_at: None,
            last_connected: None,
        }
    }

    fn remote_thread(id: &str, title: Option<&str>) -> RemoteThread {
        RemoteThread {
            summary: ThreadSummary {
                id: id.into(),
                title: title.map(str::to_owned),
                cwd: "remote:0123456789abcdef:/srv/app".into(),
                status: ThreadStatus::Idle,
                updated_at: 100,
                needs_input: false,
                pending_question: false,
                plugin_source: None,
                parent: None,
                background: false,
            },
            server: "0123456789abcdef".into(),
            project: "remote:0123456789abcdef:/srv/app".into(),
            path: "/srv/app".into(),
            branch: None,
            unseen: false,
        }
    }

    #[test]
    fn status_covers_connected_syncing_connecting_offline_unknown_and_unpaired() {
        let connected = server_status(&server(RemoteServerState::Connected, true), None);
        assert_eq!(connected.label, "Connected");
        assert!(!connected.greyed);
        assert!(!connected.needs_settings);

        let syncing = server_status(&server(RemoteServerState::Connected, false), None);
        assert_eq!(syncing.label, "Syncing…");
        assert!(syncing.greyed);

        let connecting = server_status(&server(RemoteServerState::Connecting, false), None);
        assert_eq!(connecting.label, "Connecting…");
        assert!(connecting.greyed);

        let offline =
            server_status(&server(RemoteServerState::Offline, false), Some(&computer(false)));
        assert_eq!(offline.label, "Offline");
        assert!(offline.greyed);
        assert!(!offline.needs_settings);

        let unknown =
            server_status(&server(RemoteServerState::Offline, false), Some(&computer(true)));
        assert_eq!(unknown.label, "Not recognised");
        assert!(unknown.greyed);
        assert!(unknown.needs_settings);

        let unpaired = server_status(&server(RemoteServerState::Unpaired, false), None);
        assert_eq!(unpaired.label, "Needs pairing");
        assert!(unpaired.greyed);
        assert!(unpaired.needs_settings);
    }

    #[test]
    fn project_threads_preserves_server_order_and_filters() {
        let t1 = remote_thread("remote:s:t1", Some("Fix login"));
        let t2 = remote_thread("remote:s:t2", Some("Add tests"));
        let t3 = remote_thread("remote:s:t3", None);
        let by_id: HashMap<&str, &RemoteThread> =
            [("remote:s:t1", &t1), ("remote:s:t2", &t2), ("remote:s:t3", &t3)]
                .into_iter()
                .collect();
        let project = RemoteProject {
            id: "remote:s:/srv/app".into(),
            path: "/srv/app".into(),
            name: "backend".into(),
            // Server order: t2 first, then t1, then a missing id, then t3.
            threads: vec![
                "remote:s:t2".into(),
                "remote:s:t1".into(),
                "remote:s:missing".into(),
                "remote:s:t3".into(),
            ],
            git: Some(true),
        };
        let all: Vec<&str> = project_threads("Linux box", &project, &by_id, &[])
            .into_iter()
            .map(|t| t.summary.id.as_str())
            .collect();
        assert_eq!(all, ["remote:s:t2", "remote:s:t1", "remote:s:t3"]);

        // Search matches thread title, project name, or server name.
        let by_title: Vec<&str> = project_threads("Linux box", &project, &by_id, &["login".into()])
            .into_iter()
            .map(|t| t.summary.id.as_str())
            .collect();
        assert_eq!(by_title, ["remote:s:t1"]);

        let by_server: Vec<&str> =
            project_threads("Linux box", &project, &by_id, &["linux".into(), "tests".into()])
                .into_iter()
                .map(|t| t.summary.id.as_str())
                .collect();
        assert_eq!(by_server, ["remote:s:t2"]);
    }
}
