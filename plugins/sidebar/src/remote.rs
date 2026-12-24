//! Paired computers' sections in the sidebar, below the local projects.
//!
//! Each paired server shows its name, connection state, its projects (empty
//! ones included) and their threads. Offline keeps the last list greyed;
//! unpaired or unrecognised servers point to Settings → Remote.
//!
//! Unseen marks come from the server; pins (`host::remote_pinned`) and
//! collapse memory (opaque keys only, never remote paths) are this computer's
//! own; context-menu actions are driven by `host::thread_support`.

use std::collections::{HashMap, HashSet};

use hal_sdk::host::{
    OperationSupport, RemoteComputer, RemoteProject, RemoteServer, RemoteServerState, RemoteThread,
};
use hal_sdk::*;

/// Opaque collapse key for a remote server section (`server.id` is 16 hex digits).
pub(crate) fn server_collapse_key(server_id: &str) -> String {
    format!("s:{server_id}")
}

/// Opaque collapse key for a remote project: server id + 64-bit FNV-1a hash of
/// the qualified project id, so no remote folder path is ever persisted to disk.
pub(crate) fn project_collapse_key(server_id: &str, project_id: &str) -> String {
    format!("p:{server_id}:{:016x}", fnv1a_64(project_id.as_bytes()))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Drop collapse keys whose server is no longer paired. Returns whether any
/// key was removed.
pub(crate) fn prune_collapse_keys(keys: &mut Vec<String>, servers: &[RemoteServer]) -> bool {
    let before = keys.len();
    keys.retain(|key| {
        let server_id = key.strip_prefix("s:").or_else(|| {
            key.strip_prefix("p:").and_then(|rest| rest.split_once(':').map(|(s, _)| s))
        });
        server_id.is_some_and(|id| servers.iter().any(|s| s.id == id))
    });
    keys.len() != before
}

/// Visual status for one paired server section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerStatus {
    /// Theme token for the status dot.
    pub dot: &'static str,
    /// Short state label shown beside the server name.
    pub label: &'static str,
    /// Grey out the cached projects/threads list beneath the header.
    pub greyed: bool,
    /// Show the inline prompt pointing to Settings → Remote.
    pub needs_settings: bool,
    /// Explanation shown above the Settings → Remote link.
    pub settings_note: Option<&'static str>,
    /// Notice shown when no projects are listed yet (not while searching).
    pub empty_note: &'static str,
}

/// Derive the sidebar status display from `server` and its matching entry in
/// `remote_computers()` (which carries `unknown` when the server no longer
/// recognises this computer).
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
            settings_note: Some(
                "That computer no longer recognises this device. Pair again in Settings.",
            ),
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
            settings_note: Some("That computer needs pairing again."),
            empty_note: "",
        },
    }
}

/// The paired computer's project a list is narrowed to (a workspace
/// following a remote project): its qualified id, `remote:<server>:<path>`,
/// and its server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Scope<'a> {
    pub(crate) project: &'a str,
    pub(crate) server: &'a str,
}

impl<'a> Scope<'a> {
    /// None for no scope or a local project's.
    pub(crate) fn of(project_scope: Option<&'a str>) -> Option<Self> {
        let project = project_scope.filter(|p| hal_sdk::remote::is_remote(p))?;
        let server = hal_sdk::remote::server_id(project)?;
        Some(Self { project, server })
    }
}

/// Resolve `project.threads` against `by_id` and apply sidebar search `words`
/// (empty = all). Those `above` an archived thread it found stay too.
pub(crate) fn project_threads<'a>(
    server_name: &str,
    project: &RemoteProject,
    by_id: &HashMap<&str, &'a RemoteThread>,
    words: &[String],
    above: &HashSet<&str>,
) -> Vec<&'a RemoteThread> {
    let searching = !words.is_empty();
    let project_lc = searching.then(|| project.name.to_lowercase());
    let server_lc = searching.then(|| server_name.to_lowercase());
    project
        .threads
        .iter()
        .filter_map(|id| by_id.get(id.as_str()).copied())
        .filter(|rt| {
            if !searching || above.contains(rt.summary.id.as_str()) {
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

/// Remove remote thread ids from `folded` whose server is no longer in
/// `live_servers`. Local thread ids are untouched. Returns whether anything
/// changed.
pub(crate) fn prune_folded_keys(folded: &mut Vec<String>, live_servers: &[RemoteServer]) -> bool {
    let before = folded.len();
    folded.retain(|id| {
        let Some(server) = hal_sdk::remote::server_id(id) else {
            return true;
        };
        live_servers.iter().any(|s| s.id == server)
    });
    folded.len() != before
}

/// Capabilities read from `host::thread_support` for a thread's context menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "one menu item each, independent of the others")]
pub(crate) struct MenuCaps {
    pub organize: bool,
    pub fork: bool,
    pub background: bool,
    pub archive: bool,
    pub rename: bool,
    pub move_to: bool,
}

impl MenuCaps {
    pub(crate) fn for_thread(id: &str) -> Self {
        Self {
            organize: host::thread_support(id, "organize") != OperationSupport::Unavailable,
            fork: hal_sdk::remote::supports(id, "fork"),
            background: hal_sdk::remote::supports(id, "background"),
            archive: hal_sdk::remote::supports(id, "archive"),
            rename: hal_sdk::remote::supports(id, "rename"),
            // Only with somewhere to go: there's no folder picker for another computer.
            move_to: hal_sdk::remote::supports(id, "move") && !move_targets(id).is_empty(),
        }
    }

    pub(crate) fn any_extra(self, has_subthreads: bool, has_title: bool) -> bool {
        self.organize
            || has_subthreads
            || ((self.fork || self.rename) && has_title)
            || self.background
            || self.move_to
            || self.archive
    }
}

/// Right-click menu for a remote thread, driven by `thread-support`.
pub(crate) fn row_menu(
    thread: &ThreadSummary,
    offscreen: bool,
    pinned: bool,
    subthreads: usize,
    folded: bool,
    caps: MenuCaps,
    ask: Option<El>,
) -> El {
    let item = |label: &str, hint: &str, act: String| ui::menu_item(label).hint(hint).on_click(act);
    let id = &thread.id;
    let has_title = thread.title.is_some();
    let has_extra = caps.any_extra(subthreads > 0, has_title);
    ui::menu_frame(OverlayAnchor::BelowLeft, "close-menu")
        .id(format!("thread-menu-{id}"))
        .mt(2.)
        .w(crate::menu_width())
        .child(item("Open", "", action("select", id)))
        .when(offscreen, |d| {
            d.child(item(
                "Open here",
                &hal_sdk::util::with_modifiers("alt", "click"),
                action("open-here", id),
            ))
        })
        .child(item(
            "Open in a new pane",
            &hal_sdk::util::with_modifiers("cmd", "click"),
            action("open-choosing", id),
        ))
        .child(item(
            "Open in a new tab",
            &hal_sdk::util::with_modifiers("cmd-shift", "click"),
            action("open-in-tab", id),
        ))
        .when(has_extra, |d| d.child(ui::menu_separator()))
        .when(caps.rename && has_title, |d| d.child(item("Rename", "", action("rename", id))))
        .when(caps.fork && has_title, |d| d.child(item("Fork", "", action("fork", id))))
        .when(subthreads > 0, |d| {
            let (label, act) = if folded {
                ("Expand subthreads", action("unfold-thread", id))
            } else {
                ("Collapse subthreads", action("fold-thread", id))
            };
            d.child(item(label, "", act))
        })
        .when(caps.organize, |d| {
            d.child(if pinned {
                item("Unpin", "", action("unpin", id))
            } else {
                item("Pin", "", action("pin", id))
            })
        })
        .when(caps.background, |d| {
            d.child(if thread.background {
                item("Move to foreground", "", action("foreground", id))
            } else {
                item("Move to background", "", action("background", id))
            })
        })
        .when(caps.move_to, |d| d.child(item("Move to project…", "", action("move-menu", id))))
        .children(ask)
        .when(caps.archive, |d| d.child(item("Archive", "", action("archive", id))))
}

/// The other projects of remote thread `id`'s computer, to move it to:
/// (qualified path, name, path there), in that computer's order. No folder
/// picker: it would pick a folder on this computer.
pub(crate) fn move_targets(id: &str) -> Vec<(String, String, String)> {
    let Some(server) = hal_sdk::remote::server_id(id) else { return Vec::new() };
    let Some(share) = host::remote_threads(server) else { return Vec::new() };
    share
        .projects
        .into_iter()
        .filter(|p| !p.threads.iter().any(|t| t == id))
        // "No project" is a group there, not a folder.
        .filter(|p| !hal_sdk::remote::is_no_project(&p.path))
        .map(|p| (p.id, p.name, p.path))
        .collect()
}

/// Bare computer place (`remote:<server>`), for querying its app-wide panels
/// via `host::computer_panels`.
pub(crate) fn computer_place(server_id: &str) -> String {
    format!("{}{server_id}", hal_sdk::remote::PREFIX)
}

/// Filter a paired computer's app panels against sidebar search `words`
/// (empty = all, preserving catalog order).
pub(crate) fn filter_app_panels<'a>(
    server_name: &str,
    panels: &'a [ExtensionRef],
    words: &[String],
) -> Vec<&'a ExtensionRef> {
    if words.is_empty() {
        return panels.iter().collect();
    }
    let server_lc = server_name.to_lowercase();
    panels
        .iter()
        .filter(|p| {
            let title_lc = p.title.to_lowercase();
            words.iter().all(|w| title_lc.contains(w.as_str()) || server_lc.contains(w.as_str()))
        })
        .collect()
}

/// Quiet sub-heading above a paired computer's app-wide panels.
pub(crate) fn panels_heading() -> El {
    div().px(8.).py(2.).text_xs().medium().text_color("text-faint").child("Panels")
}

/// Right-click menu for a paired computer's app panel row.
pub(crate) fn panel_menu(reference: &str, offscreen: bool) -> El {
    let item = |label: &str, hint: &str, act: String| ui::menu_item(label).hint(hint).on_click(act);
    ui::menu_frame(OverlayAnchor::BelowLeft, "close-remote-panel-menu")
        .id(format!("remote-panel-menu-{reference}"))
        .mt(2.)
        .w(crate::menu_width())
        .child(item("Open", "", action("open-remote-panel", reference)))
        .when(offscreen, |d| {
            d.child(item(
                "Open here",
                &hal_sdk::util::with_modifiers("alt", "click"),
                action("open-remote-panel-here", reference),
            ))
        })
        .child(item(
            "Open in a new pane",
            &hal_sdk::util::with_modifiers("cmd", "click"),
            action("open-remote-panel-choosing", reference),
        ))
        .child(item(
            "Open in a new tab",
            &hal_sdk::util::with_modifiers("cmd-shift", "click"),
            action("open-remote-panel-in-tab", reference),
        ))
}

/// A paired computer's app-wide panel row: matches thread rows' look, with
/// open/offscreen indicators, icon, keyboard cursor and drag-to-pane support.
pub(crate) fn panel_row(
    node_id: String,
    panel: &ExtensionRef,
    server_name: &str,
    active: bool,
    shown: crate::Shown,
    cursor: bool,
    menu_open: bool,
) -> El {
    let shown_here = shown == crate::Shown::Here;
    let shown_elsewhere = shown == crate::Shown::Elsewhere;
    let icon_name = if panel.icon.is_empty() { "layout" } else { panel.icon.as_str() };
    let tip = format!("{} · On {server_name}", panel.title);
    div()
        .id(node_id)
        .relative()
        .flex_row()
        .items_center()
        .gap(8.)
        .pl(28.)
        .pr(6.)
        .py(5.)
        .rounded(6.)
        .text_sm()
        .when(active, |d| d.bg("surface-raised").text_color("text"))
        .when(!active && shown_here, |d| d.text_color("text"))
        .when(!active && !shown_here, |d| d.text_color("text-muted"))
        .when(shown_here, |d| {
            d.child(
                div().absolute().left(15.).top(0.).bottom(0.).flex_row().items_center().child(
                    div()
                        .size(5.)
                        .rounded_full()
                        .bg(if active { "accent" } else { "text-faint" })
                        .tooltip("Open in a pane"),
                ),
            )
        })
        .when(shown_elsewhere, |d| {
            d.child(div().absolute().left(14.).top(0.).bottom(0.).flex_row().items_center().child(
                div().size(7.).rounded_full().border_1().border_color("text-faint").tooltip(
                    format!(
                        "Open in another tab or workspace ({} opens it here)",
                        hal_sdk::util::with_modifiers("alt", "click")
                    ),
                ),
            ))
        })
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .when(cursor, |d| d.bg("selection").text_color("text"))
        .on_click(action("open-remote-panel", &panel.panel))
        .on_cmd_click(action("open-remote-panel-choosing", &panel.panel))
        .on_right_click(action("remote-panel-menu", &panel.panel))
        .draggable_reference(panel.panel.clone())
        .tooltip(tip)
        .child(icon(icon_name).size(13.).flex_none().text_color(if active {
            "accent"
        } else {
            "text-faint"
        }))
        .child(div().flex_1().min_w_0().truncate().child(panel.title.clone()))
        .when(menu_open, |d| d.child(panel_menu(&panel.panel, shown_elsewhere)))
}

/// Right-click menu for a remote project header on computer `computer`:
/// a new thread there, or archive the project there (`closable`: that
/// computer can). `confirm`: archiving was chosen, so it asks first.
pub(crate) fn project_menu(
    project: &RemoteProject,
    computer: &str,
    closable: bool,
    confirm: bool,
) -> El {
    let id = &project.id;
    let menu = ui::menu_frame(OverlayAnchor::BelowLeft, "close-remote-project-menu")
        .id(format!("remote-project-menu-{id}"))
        .mt(2.)
        .w(240.);
    if !confirm {
        return menu.child(ui::menu_item("New thread").on_click(action("new-in", id))).when(
            closable,
            |d| {
                d.child(ui::menu_separator()).child(
                    ui::menu_item("Archive project").on_click(action("remote-remove-project", id)),
                )
            },
        );
    }
    let note = format!(
        "Its threads on {computer} will be archived; restoring one brings the project back. \
         Running ones stop."
    );
    menu.child(
        div()
            .flex_col()
            .gap(6.)
            .px(10.)
            .py(6.)
            .child(div().text_sm().text_color("text").child(format!("Archive {}?", project.name)))
            .child(div().text_xs().text_color("text-muted").child(note))
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .justify_end()
                    .child(crate::small_button(
                        "Cancel",
                        "text-muted",
                        "close-remote-project-menu".to_owned(),
                    ))
                    .child(crate::small_button(
                        "Archive",
                        "danger",
                        action("remote-remove-project-confirmed", id),
                    )),
            ),
    )
}

/// Whether computer `server` opens and closes project folders for this one.
pub(crate) fn opens_folders(server: &str) -> bool {
    hal_sdk::remote::supports(&folder(server, "~"), "projects")
}

/// Whether computer `server`'s header (its `status`) offers "Open folder…".
pub(crate) fn header_opens_folders(server: &str, status: &ServerStatus) -> bool {
    !status.needs_settings && opens_folders(server)
}

/// Folder `path` on computer `server`, qualified.
pub(crate) fn folder(server: &str, path: &str) -> String {
    format!("remote:{server}:{path}")
}

/// The path field "Open folder…" shows under a computer's header.
pub(crate) const OPEN_FOLDER: &str = "remote-open-folder";

/// What a path field starts with: empty, the placeholder shows the form.
pub(crate) const OPEN_FOLDER_START: &str = "";

/// Right-click menu for a computer's header (`server`'s id).
pub(crate) fn server_menu(server: &str) -> El {
    ui::menu_frame(OverlayAnchor::BelowLeft, "close-remote-server-menu")
        .id(format!("remote-server-menu-{server}"))
        .mt(2.)
        .w(200.)
        .child(
            ui::menu_item("Open folder…")
                .icon("folder-open")
                .on_click(action("remote-open-folder", server)),
        )
}

/// The path field under computer `server`'s header (`name`): a folder on
/// that computer, never one picked here.
pub(crate) fn open_folder_form(server: &str, name: &str) -> El {
    div()
        .id(format!("remote-open-folder-{server}"))
        .mx(4.)
        .px(8.)
        .py(6.)
        .rounded(6.)
        .border_1()
        .border_color("border")
        .bg("surface")
        .flex_col()
        .gap(6.)
        .child(div().text_xs().text_color("text-muted").child(format!("A folder on {name}")))
        .child(
            div()
                .px(6.)
                .py(3.)
                .rounded(6.)
                .text_sm()
                .bg("surface-raised")
                .border_1()
                .border_color("border-strong")
                .child(
                    text_input(OPEN_FOLDER, "~/path/to/folder").max_lines(1).intercept(&["escape"]),
                ),
        )
        .child(
            div()
                .flex_row()
                .gap(6.)
                .justify_end()
                .child(crate::small_button(
                    "Cancel",
                    "text-muted",
                    "remote-open-folder-cancel".to_owned(),
                ))
                .child(crate::small_button(
                    "Open",
                    "accent",
                    "remote-open-folder-submit".to_owned(),
                )),
        )
}

/// Server section header row: collapse chevron, cpu icon, server name, status
/// dot and label.
pub(crate) fn server_header(
    node_id: String,
    server: &RemoteServer,
    name: &str,
    status: &ServerStatus,
    collapsed: bool,
    cursor: bool,
    has_divider: bool,
) -> El {
    let opens_folders = header_opens_folders(&server.id, status);
    let tip = match status.settings_note {
        Some(note) => format!("{name} — {note}"),
        None => format!("{name} · {}", status.label),
    };
    let label_color = if status.needs_settings { status.dot } else { "text-faint" };
    let click = if status.needs_settings {
        "open-computers".to_owned()
    } else {
        action("toggle-remote-collapse", server_collapse_key(&server.id))
    };
    div()
        .id(node_id)
        .when(has_divider, |d| d.mt(4.).pt(10.).border_t(1.).border_color("border"))
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(5.)
                .px(8.)
                .py(4.)
                .rounded(6.)
                .text_xs()
                .medium()
                .text_color("text-muted")
                .hover(|s| s.bg("surface-hover").text_color("text"))
                .when(cursor, |d| d.bg("selection").text_color("text"))
                .on_click(click)
                .when(opens_folders, |d| d.on_right_click(action("remote-server-menu", &server.id)))
                .tooltip(tip)
                .child(
                    icon(if collapsed { "chevron-right" } else { "chevron-down" })
                        .size(11.)
                        .flex_none()
                        .text_color("text-faint"),
                )
                .child(icon("cpu").size(12.).flex_none().text_color("text-faint"))
                .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
                .when(opens_folders, |d| {
                    d.child(
                        icon_button("folder-open")
                            .size(18.)
                            .tooltip(format!("Open a folder on {name}…"))
                            .on_click(action("remote-open-folder", &server.id)),
                    )
                })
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
/// Settings → Remote.
pub(crate) fn settings_callout(server_id: &str, status: &ServerStatus) -> El {
    let note = status.settings_note.unwrap_or("Check that computer in Settings.");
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
                .child("Open Settings → Remote"),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::host::RemoteComputerState;

    fn server(state: RemoteServerState, synced: bool) -> RemoteServer {
        RemoteServer {
            id: "0123456789abcdef".into(),
            name: "Linux box".into(),
            initials: None,
            state,
            synced,
        }
    }

    fn computer(unknown: bool) -> RemoteComputer {
        RemoteComputer {
            id: "0123456789abcdef".into(),
            name: "Linux box".into(),
            initials: None,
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
            worktree_status: None,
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
    fn collapse_keys_are_opaque_and_pruned_when_server_is_forgotten() {
        let s_key = server_collapse_key("0123456789abcdef");
        let p_key =
            project_collapse_key("0123456789abcdef", "remote:0123456789abcdef:/home/alice/secret");
        assert_eq!(s_key, "s:0123456789abcdef");
        assert!(p_key.starts_with("p:0123456789abcdef:"));
        assert!(!p_key.contains("alice"));
        assert!(!p_key.contains("secret"));

        let other_p = project_collapse_key("fedcba9876543210", "remote:fedcba9876543210:/srv/b");
        let mut keys = vec![s_key.clone(), p_key.clone(), other_p];
        let keep = vec![server(RemoteServerState::Connected, true)];
        assert!(prune_collapse_keys(&mut keys, &keep));
        assert_eq!(keys, [s_key, p_key]);
        assert!(!prune_collapse_keys(&mut keys, &keep));

        let mut folded = vec![
            "local-thread-1".to_owned(),
            "remote:0123456789abcdef:t1".to_owned(),
            "remote:fedcba9876543210:t9".to_owned(),
        ];
        assert!(prune_folded_keys(&mut folded, &keep));
        assert_eq!(folded, ["local-thread-1", "remote:0123456789abcdef:t1"]);
        assert!(!prune_folded_keys(&mut folded, &keep));
    }

    #[test]
    fn menu_caps_reflects_remote_support() {
        let remote_caps = MenuCaps { organize: true, ..MenuCaps::default() };
        assert!(remote_caps.any_extra(false, false));
        let none = MenuCaps::default();
        assert!(!none.any_extra(false, true));
        assert!(none.any_extra(true, false));
    }

    #[test]
    fn scope_is_only_a_remote_project() {
        assert_eq!(Scope::of(None), None);
        assert_eq!(Scope::of(Some("/Users/me/app")), None);
        assert_eq!(Scope::of(Some("remote:")), None);
        assert_eq!(
            Scope::of(Some("remote:0123456789abcdef:/Users/me/app")),
            Some(Scope {
                project: "remote:0123456789abcdef:/Users/me/app",
                server: "0123456789abcdef",
            })
        );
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
            threads: vec![
                "remote:s:t2".into(),
                "remote:s:t1".into(),
                "remote:s:missing".into(),
                "remote:s:t3".into(),
            ],
            git: Some(true),
        };
        let all: Vec<&str> = project_threads("Linux box", &project, &by_id, &[], &HashSet::new())
            .into_iter()
            .map(|t| t.summary.id.as_str())
            .collect();
        assert_eq!(all, ["remote:s:t2", "remote:s:t1", "remote:s:t3"]);

        let by_title: Vec<&str> =
            project_threads("Linux box", &project, &by_id, &["login".into()], &HashSet::new())
                .into_iter()
                .map(|t| t.summary.id.as_str())
                .collect();
        assert_eq!(by_title, ["remote:s:t1"]);

        let by_server: Vec<&str> = project_threads(
            "Linux box",
            &project,
            &by_id,
            &["linux".into(), "tests".into()],
            &HashSet::new(),
        )
        .into_iter()
        .map(|t| t.summary.id.as_str())
        .collect();
        assert_eq!(by_server, ["remote:s:t2"]);
    }

    #[test]
    fn computer_place_and_app_panel_filtering() {
        assert_eq!(computer_place("0123456789abcdef"), "remote:0123456789abcdef");
        let panel = |plugin: &str, name: &str, title: &str| ExtensionRef {
            plugin: plugin.into(),
            plugin_name: title.into(),
            panel: format!("remote:0123456789abcdef:panel:{plugin}/{name}"),
            title: title.into(),
            icon: "layout".into(),
            summary: String::new(),
            order: 0,
        };
        let panels = vec![
            panel("hal.notifications", "history", "Notification history"),
            panel("hal.schedules", "pane", "Schedules"),
            panel("hal.usage", "pane", "Token usage"),
        ];
        fn titles(list: Vec<&ExtensionRef>) -> Vec<&str> {
            list.into_iter().map(|p| p.title.as_str()).collect()
        }
        assert_eq!(
            titles(filter_app_panels("Linux box", &panels, &[])),
            ["Notification history", "Schedules", "Token usage"]
        );
        assert_eq!(
            titles(filter_app_panels("Linux box", &panels, &["usage".into()])),
            ["Token usage"]
        );
        assert_eq!(
            titles(filter_app_panels("Linux box", &panels, &["linux".into(), "sched".into()])),
            ["Schedules"]
        );
        assert!(filter_app_panels("Linux box", &panels, &["nope".into()]).is_empty());
    }
}
