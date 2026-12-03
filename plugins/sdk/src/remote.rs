//! Threads and folders on other computers (remote threads; see the WIT's
//! "Threads on other computers").
//!
//! A paired computer's threads have qualified ids, `remote:<server>:<id>`,
//! and its folders `remote:<server>:<path there>`: a remote thread's `cwd`
//! is one of those, never a local path. The host refuses them wherever a
//! local folder is meant (reading files, watching, searching, running
//! programs), so a panel that works on the active thread's folder should
//! check [`is_remote`] first and say it isn't available, rather than show
//! the host's refusal or fall back to another folder (the home folder, the
//! last local thread's).

use crate::host::{self, RemoteModel, RemoteServer, RemoteServerState, ThreadInfo};
use crate::models;

/// What qualified ids and folders start with.
pub const PREFIX: &str = "remote:";

/// Host channel announcing changes to paired computers: a server came or went,
/// its connection state or name changed, or its project list changed.
pub const SERVERS_CHANNEL: &str = "hal.remote/servers";

/// Panel id of Settings → Remote, for [`crate::open_settings`].
pub const REMOTE_SETTINGS: &str = "hal.remote/settings";

/// Compatibility alias of [`REMOTE_SETTINGS`] for callers written before
/// Settings → Mobile and Settings → Computers merged into Settings → Remote.
#[deprecated(note = "use REMOTE_SETTINGS")]
pub const COMPUTERS_SETTINGS: &str = REMOTE_SETTINGS;

/// Whether `id` (a thread id, a project id or a folder) is another
/// computer's.
pub fn is_remote(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// Whether `id` is a new thread on another computer before (or just after)
/// its first message: a draft (`host::remote-draft`), `remote:<server>:new-…`.
pub fn is_draft(id: &str) -> bool {
    id.strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(_, inner)| inner.starts_with("new-"))
}

/// The thread a draft's first message started (qualified), once it has.
pub fn draft_thread(id: &str) -> Option<String> {
    if !is_draft(id) {
        return None;
    }
    host::remote_draft(id)?.thread
}

/// Extract the `<server>` id from a qualified remote id or folder
/// (`remote:<server>:<rest>`). Returns `None` for local or malformed ids.
pub fn server_id(qualified: &str) -> Option<&str> {
    let rest = qualified.strip_prefix(PREFIX)?;
    let (server, tail) = rest.split_once(':')?;
    (!server.is_empty() && !tail.is_empty()).then_some(server)
}

/// Whether `view` was mounted by another device (a paired computer's pane,
/// a phone's) rather than in a slot of this Mac's window. Don't rearrange
/// this Mac's window for one (a launcher that swaps itself with
/// `hal.layouts` `show-instead`): resolve it in place; and don't offer what
/// acts on this Mac's own window, composer or Finder. Only such a view comes
/// with a project or thread; one with neither (an app panel, a tab it
/// opened) is looked up in `host::phone_views`, a host call: from `render`,
/// keep the answer per view id.
pub fn mounted_elsewhere(view: &crate::ViewInfo) -> bool {
    view.project.is_some()
        || view.thread.is_some()
        || host::phone_views().iter().any(|v| v.id == view.id)
}

/// Another computer's panel or file (`remote:<server>:<reference>`, with
/// its context after `#ctx=`): its server's id and the reference as that
/// computer has it (`panel:hal.usage/card`). `None` for a thread (an id,
/// without a colon), a folder (a path) or anything local.
pub fn computer_reference(reference: &str) -> Option<(&str, &str)> {
    let rest = reference.strip_prefix(PREFIX)?;
    let (server, inner) = rest.split_once(':')?;
    // The context has no `#` (JSON writes it `\u0023`): the last `#ctx=`
    // starts it.
    let inner = inner.rsplit_once("#ctx=").map_or(inner, |(base, _)| base);
    (inner.contains(':') && !inner.starts_with('/')).then_some((server, inner))
}

/// The chip that names the computer something is on: a bordered pill with
/// the cpu icon, the computer's name and its connection dot, and
/// "On <name> · <state>" as its tooltip. A remote thread's header and a pane
/// showing anything of another computer's draw it beside their title.
/// `shrinkable`: in a row with little room it gives way before the title
/// beside it does, its name truncating (to [`computer_chip_in`]'s fallback
/// when there's too little room for any of it). Else it keeps its size.
pub fn computer_chip(server: &RemoteServer, unknown: bool, shrinkable: bool) -> crate::El {
    use crate::{Styled as _, div, icon};
    let dot = div().flex_none().size(5.).rounded_full().bg(state_dot(server, unknown));
    chip_frame(server, unknown)
        .when(shrinkable, |d| d.min_w_0().shrink(100.))
        .when(!shrinkable, |d| d.flex_none())
        .gap(5.)
        .px(7.)
        .py(2.)
        .child(icon("cpu").size(11.).flex_none().text_color("text-faint"))
        .child(div().min_w(NAME_MIN_W).max_w(NAME_MAX_W).truncate().child(server.name.clone()))
        .child(dot)
}

/// [`computer_chip`] in `room` px: whole when the name fits, its name cut
/// short when part of it does, and only its icon and dot
/// ([`computer_dot`]) when not even a few letters would: never a name
/// shrunk to a stray "…".
pub fn computer_chip_in(server: &RemoteServer, unknown: bool, room: f32) -> crate::El {
    use crate::Styled as _;
    if room < CHIP_FRAME_W + NAME_MIN_W {
        return computer_dot(server, unknown);
    }
    let name_w = (room - CHIP_FRAME_W).min(NAME_MAX_W);
    let chip = computer_chip(server, unknown, false);
    if name_w >= text_w(&server.name) { chip } else { chip.max_w(CHIP_FRAME_W + name_w) }
}

/// How wide `text` is at the chip's size (12 px text), about.
fn text_w(text: &str) -> f32 {
    text.chars().count() as f32 * 6.5
}

/// The chip without its name: padding, icon, gaps, dot and border.
const CHIP_FRAME_W: f32 = 40.;
/// The least of a chip's name shown ("Pau…"); less and it goes.
const NAME_MIN_W: f32 = 36.;
const NAME_MAX_W: f32 = 140.;

/// The chip of [`computer_chip`] without the name: its icon and dot, with
/// the same tooltip, for a tab (the pane's title shows the whole chip).
pub fn computer_dot(server: &RemoteServer, unknown: bool) -> crate::El {
    use crate::{Styled as _, div, icon};
    chip_frame(server, unknown)
        .flex_none()
        .gap(4.)
        .px(5.)
        .py(2.)
        .child(icon("cpu").size(11.).flex_none().text_color("text-faint"))
        .child(div().flex_none().size(5.).rounded_full().bg(state_dot(server, unknown)))
}

/// What [`computer_chip`] and [`computer_dot`] share: the bordered pill and
/// its tooltip.
fn chip_frame(server: &RemoteServer, unknown: bool) -> crate::El {
    use crate::{Styled as _, div};
    div()
        .flex_row()
        .items_center()
        .rounded(6.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .text_xs()
        .text_color("text-muted")
        .tooltip(format!("On {} · {}", server.name, state_label(server, unknown)))
}

/// The [`computer_chip`] of the computer a pane's `reference` belongs to
/// ([`pane_server`]), if it's another one and paired; none for this Mac's.
/// Drawing many, read the computers once ([`Computers::read`]).
pub fn pane_chip(reference: &str, shrinkable: bool) -> Option<crate::El> {
    pane_server(reference)?;
    Computers::read().chip(reference, shrinkable)
}

/// The paired computers and which no longer recognise this one, read once
/// (`host::remote_servers`, `host::remote_computers`), for drawing the
/// chips of many panes ([`Computers::chip`]).
#[derive(Clone, Debug, Default)]
pub struct Computers {
    servers: Vec<RemoteServer>,
    unknown: Vec<String>,
    /// `host::computer_panels` by place, asked when a title needs it.
    panels: std::cell::RefCell<std::collections::HashMap<String, Vec<host::ExtensionRef>>>,
}

impl Computers {
    /// Read them from the host now.
    pub fn read() -> Self {
        let unknown =
            (host::remote_computers().into_iter()).filter(|c| c.unknown).map(|c| c.id).collect();
        Computers { servers: host::remote_servers(), unknown, panels: Default::default() }
    }

    /// [`pane_chip`], from what was read.
    pub fn chip(&self, reference: &str, shrinkable: bool) -> Option<crate::El> {
        let (server, unknown) = self.of(reference)?;
        Some(computer_chip(server, unknown, shrinkable))
    }

    /// [`computer_chip_in`] `room` px for `reference`, from what was read.
    pub fn chip_in(&self, reference: &str, room: f32) -> Option<crate::El> {
        let (server, unknown) = self.of(reference)?;
        Some(computer_chip_in(server, unknown, room))
    }

    /// The title another computer's catalog gives the panel `reference`
    /// shows (`remote:<server>:panel:…`), as its pane picker lists it there;
    /// none for anything else, or a panel it doesn't list (now).
    pub fn panel_title(&self, reference: &str) -> Option<String> {
        let (server, inner) = computer_reference(reference)?;
        inner.starts_with("panel:").then_some(())?;
        // The place it's shown for, as that computer's catalog is asked
        // for one: its thread, else its project, else the computer itself.
        let context =
            reference.rsplit_once("#ctx=").and_then(|(_, c)| crate::json::Value::parse(c));
        let id = |key| context.as_ref()?.get(key)?.as_str().map(str::to_owned);
        let place = format!(
            "{PREFIX}{server}:{}",
            id("thread").or_else(|| id("project")).unwrap_or_else(|| "/".into())
        );
        let mut panels = self.panels.borrow_mut();
        let offers = panels
            .entry(place.clone())
            .or_insert_with(|| host::computer_panels(&place, "").unwrap_or_default());
        offers
            .iter()
            .find(|o| computer_reference(&o.panel).is_some_and(|(_, theirs)| theirs == inner))
            .map(|o| o.title.clone())
    }

    /// [`computer_dot`] for `reference`, from what was read.
    pub fn dot(&self, reference: &str) -> Option<crate::El> {
        let (server, unknown) = self.of(reference)?;
        Some(computer_dot(server, unknown))
    }

    /// The computer a pane's `reference` is on, if it's paired, and whether
    /// it no longer recognises this one.
    pub fn of(&self, reference: &str) -> Option<(&RemoteServer, bool)> {
        let id = pane_server(reference)?;
        let server = self.servers.iter().find(|s| s.id == id)?;
        Some((server, self.unknown.contains(&server.id)))
    }
}

/// The computer a pane's reference belongs to, if it isn't this one: its
/// server's id. Any reference whose id is qualified counts, whatever its
/// kind: another computer's thread or draft (`thread:remote:<server>:…`),
/// panel or file (`remote:<server>:panel:…`), and kinds to come. Panes
/// with one show its [`computer_chip`].
pub fn pane_server(reference: &str) -> Option<&str> {
    if let Some(server) = server_id(reference) {
        return Some(server);
    }
    let (kind, id) = reference.split_once(':')?;
    (!kind.is_empty() && !kind.contains('/')).then_some(())?;
    server_id(id)
}

/// Look up the paired [`RemoteServer`] that owns `qualified` (a remote thread
/// id, project id or folder), if that computer is paired.
pub fn server_of(qualified: &str) -> Option<RemoteServer> {
    let id = server_id(qualified)?;
    host::remote_servers().into_iter().find(|s| s.id == id)
}

/// Whether the paired computer `server_id` currently reports that it no longer
/// recognises this desktop (`RemoteComputer::unknown`).
///
/// Calls [`host::remote_computers`], which reads `Topic::Settings`: callers
/// inside `render` should include `Topic::Settings` in their interests.
pub fn is_unknown(server_id: &str) -> bool {
    host::remote_computers().into_iter().any(|c| c.id == server_id && c.unknown)
}

/// Short human-readable connection state label for `server`.
///
/// Pass `unknown = true` when the matching [`host::RemoteComputer`] has
/// `unknown: true` (the remote computer no longer recognises this desktop).
pub fn state_label(server: &RemoteServer, unknown: bool) -> &'static str {
    match server.state {
        RemoteServerState::Connected if server.synced => "Connected",
        RemoteServerState::Connected => "Syncing…",
        RemoteServerState::Connecting => "Connecting…",
        RemoteServerState::Offline if unknown => "Not recognised",
        RemoteServerState::Offline => "Offline",
        RemoteServerState::Unpaired => "Needs pairing",
    }
}

/// Theme colour token for `server`'s status indicator dot, shared across the
/// sidebar and conversation header so both use the same colour for every state.
pub fn state_dot(server: &RemoteServer, unknown: bool) -> &'static str {
    match server.state {
        RemoteServerState::Connected if server.synced => "success",
        RemoteServerState::Connected | RemoteServerState::Connecting => "info",
        RemoteServerState::Offline if unknown => "warning",
        RemoteServerState::Offline => "text-faint",
        RemoteServerState::Unpaired => "danger",
    }
}

/// What a panel that needs this computer's files says for a remote thread
/// or folder.
pub const NOT_HERE: &str = "This thread is on another computer: its files aren't on this one.";

/// Whether `operation` (see the WIT's `thread-support`) works on `thread`
/// as it would on a local thread: supported, not only kept here.
pub fn supports(thread: &str, operation: &str) -> bool {
    host::thread_support(thread, operation) == host::OperationSupport::Supported
}

/// The folder as its computer names it, for showing: a remote thread's
/// `remote-thread.path`, else `cwd` itself (a local folder).
pub fn display_folder(thread: &str, cwd: &str) -> String {
    if is_remote(thread)
        && let Some(info) = host::remote_thread_info(thread)
    {
        return info.path;
    }
    cwd.strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once(':'))
        .map_or_else(|| cwd.to_owned(), |(_, path)| path.to_owned())
}

/// Short display name for a remote folder path: the last non-empty path
/// segment (falls back to `path` itself when there are no segments).
pub fn project_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').find(|s| !s.is_empty()).unwrap_or(path)
}

/// Resolved model selection for a remote thread or draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoice {
    /// Qualified model value as the remote computer names it, if resolved.
    pub id: Option<String>,
    /// Display name to show in the UI.
    pub name: String,
    /// Effort levels accepted by this model (empty when the model takes none).
    pub effort_levels: Vec<String>,
}

/// Resolve a remote thread's (or draft's) current model id, display name, and
/// supported effort levels against the server's `remote_models` catalog.
///
/// Unlike local models, a remote model whose `effort_levels` is empty truly
/// takes no effort setting (never falls back to Claude's 5 levels).
pub fn resolve_model(info: &ThreadInfo, remote_models: Option<&[RemoteModel]>) -> ModelChoice {
    let selected = info
        .model
        .as_deref()
        .filter(|m| !m.is_empty() && *m != "default" && !m.ends_with(":default"));
    let list = remote_models.unwrap_or(&[]);
    if let Some(sel) = selected {
        let bare = sel.split('[').next().unwrap_or(sel);
        let matched = list.iter().find(|m| {
            m.value == sel
                || m.value == bare
                || m.value.strip_prefix("hal.claude:") == Some(bare)
                || bare.strip_prefix("hal.claude:") == Some(m.value.as_str())
        });
        if let Some(m) = matched {
            return ModelChoice {
                id: Some(m.value.clone()),
                name: m.display_name.clone(),
                effort_levels: m.effort_levels.clone(),
            };
        }
        let name = if !info.model_label.trim().is_empty() {
            info.model_label.clone()
        } else if let Some((_, name)) = bare.split_once(':') {
            name.to_owned()
        } else {
            models::pretty_model_id(bare)
        };
        return ModelChoice {
            id: Some(bare.to_owned()),
            name,
            effort_levels: info.effort_levels.clone(),
        };
    }
    // No explicit model chosen (e.g. a new remote draft): show the server's
    // default model if the catalog has arrived.
    if let Some(def) = list.iter().find(|m| m.default).or_else(|| list.first()) {
        return ModelChoice {
            id: Some(def.value.clone()),
            name: def.display_name.clone(),
            effort_levels: def.effort_levels.clone(),
        };
    }
    let name = if !info.model_label.trim().is_empty() {
        info.model_label.clone()
    } else {
        "Default".to_owned()
    };
    ModelChoice { id: None, name, effort_levels: info.effort_levels.clone() }
}

/// Chosen effort for a remote thread or draft: only what's explicitly set and
/// accepted by the model's `levels` (never invents a local default).
pub fn effort(info: &ThreadInfo, levels: &[String]) -> Option<String> {
    if levels.is_empty() {
        return None;
    }
    info.effort.as_ref().filter(|e| levels.contains(e)).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_ids_and_folders_are_told_apart() {
        assert!(is_remote("remote:0123456789abcdef:t1"));
        assert!(is_remote("remote:0123456789abcdef:/srv/p"));
        assert!(!is_remote("/Users/me/p"));
        assert!(!is_remote("5d2c0000-uuid"));
    }

    #[test]
    fn extracts_server_id_and_formats_state_labels() {
        assert_eq!(server_id("remote:0123456789abcdef:t1"), Some("0123456789abcdef"));
        assert_eq!(server_id("remote:0123456789abcdef:/srv/p"), Some("0123456789abcdef"));
        assert_eq!(server_id("remote::t1"), None);
        assert_eq!(server_id("remote:abc:"), None);
        assert_eq!(server_id("local-id"), None);

        let srv = |state, synced| RemoteServer {
            id: "0123456789abcdef".into(),
            name: "Box".into(),
            state,
            synced,
        };
        let connected = srv(RemoteServerState::Connected, true);
        let syncing = srv(RemoteServerState::Connected, false);
        let connecting = srv(RemoteServerState::Connecting, false);
        let offline = srv(RemoteServerState::Offline, false);
        let unpaired = srv(RemoteServerState::Unpaired, false);

        assert_eq!(state_label(&connected, false), "Connected");
        assert_eq!(state_dot(&connected, false), "success");
        assert_eq!(state_label(&syncing, false), "Syncing…");
        assert_eq!(state_dot(&syncing, false), "info");
        assert_eq!(state_label(&connecting, false), "Connecting…");
        assert_eq!(state_dot(&connecting, false), "info");
        assert_eq!(state_label(&offline, false), "Offline");
        assert_eq!(state_dot(&offline, false), "text-faint");
        assert_eq!(state_label(&offline, true), "Not recognised");
        assert_eq!(state_dot(&offline, true), "warning");
        assert_eq!(state_label(&unpaired, false), "Needs pairing");
        assert_eq!(state_dot(&unpaired, false), "danger");
    }

    #[test]
    fn project_name_uses_last_non_empty_segment() {
        assert_eq!(project_name("/srv/work/api"), "api");
        assert_eq!(project_name("/srv/work/api/"), "api");
        assert_eq!(project_name("/"), "/");
    }
}
