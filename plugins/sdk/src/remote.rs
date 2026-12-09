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

pub mod devices;
mod hand_over;
mod initials;
mod terminals;
pub use hand_over::{Equivalent, HAND_OVER, destination as hand_over_destination, hand_over};
pub use initials::name_initials;
pub use terminals::{NEW_TERMINAL, context_project, context_str, tag_parts, terminal_launcher};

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

/// The path another computer gives its "No project" group
/// (`hal_remote_proto::PROJECTLESS_KEY`): a group, not a folder.
pub const NO_PROJECT_PATH: &str = "hal:no-project";

/// Whether `project` (a path there, or a qualified project id) is another
/// computer's "No project" group ([`NO_PROJECT_PATH`]).
pub fn is_no_project(project: &str) -> bool {
    let path = project
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once(':'))
        .map_or(project, |(_, path)| path);
    path == NO_PROJECT_PATH
}

/// Qualified project ids of reachable (connected or connecting) paired
/// computers, for "sole project" choices: offline and unpaired ones are left
/// out so they don't hijack it, and so is each computer's "No project"
/// group, which isn't a project to start in.
pub fn usable_remote_projects() -> Vec<String> {
    usable_projects(&host::remote_servers(), host::remote_threads)
}

/// [`usable_remote_projects`] over `servers`, each one's share from `share`.
pub fn usable_projects(
    servers: &[RemoteServer],
    share: impl Fn(&str) -> Option<host::RemoteShare>,
) -> Vec<String> {
    servers
        .iter()
        .filter(|s| matches!(s.state, RemoteServerState::Connected | RemoteServerState::Connecting))
        .filter_map(|s| share(&s.id))
        .flat_map(|share| share.projects)
        .filter(|p| !is_no_project(&p.path))
        .map(|p| p.id)
        .collect()
}

/// Whether `id` (a thread id, a project id or a folder) is another
/// computer's.
pub fn is_remote(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// Whether `path` is another computer's PDF, as a remote preview card hands
/// it to the preview (`remote:<server>:document/<ref>`): opened as a page,
/// the host fetches it from that computer.
pub fn is_document(path: &str) -> bool {
    path.strip_prefix(PREFIX).and_then(|rest| rest.split_once(':')).is_some_and(
        |(server, inner)| {
            !server.is_empty() && inner.len() > "document/".len() && inner.starts_with("document/")
        },
    )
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

/// Whether `reference` is a launcher (`<kind>:new`: "New terminal", a
/// Changes pane that opens on the workspace), this device's or another
/// computer's (`remote:<server>:<kind>:new`).
pub fn is_launcher(reference: &str) -> bool {
    let inner = computer_reference(reference).map_or(reference, |(_, i)| i);
    crate::Ref::parse(inner).is_some_and(|r| r.id == "new")
}

/// Another computer's panel (`host::computer_panels(place, "")`) as a
/// catalog entry for a pane picker or ⌘K ([`devices::device_catalog`]).
pub fn computer_panel_item(panel: crate::ExtensionRef) -> crate::CatalogItem {
    crate::CatalogItem {
        plugin: "hal".into(),
        entry: crate::CatalogEntry {
            reference: panel.panel,
            title: panel.title,
            icon: Some(panel.icon),
            // Its computer is the row's mark.
            detail: None,
            busy: false,
            status: None,
            keywords: vec![panel.plugin],
            resolves_in_place: false,
        },
    }
}

/// Minimum width and height of a paired computer's initials mark.
pub const COMPUTER_MARK_SIZE: f32 = 18.;

/// The computer's initials and connection dot, with its full name and
/// connection state on hover. The mark grows to fit enlarged initials.
pub fn computer_mark(server: &RemoteServer, unknown: bool) -> crate::El {
    computer_mark_on(server, unknown, "surface")
}

/// [`computer_mark`] whose tooltip names it `name`: its name with the end of
/// its id when another paired computer looks like it ([`display_names`]).
pub fn computer_mark_named(server: &RemoteServer, unknown: bool, name: &str) -> crate::El {
    computer_mark_with(server, unknown, "surface", name)
}

/// A computer mark whose status dot is edged with the surrounding surface color.
pub fn computer_mark_on(
    server: &RemoteServer,
    unknown: bool,
    cutout: impl Into<crate::Color>,
) -> crate::El {
    computer_mark_with(server, unknown, cutout, &server.name)
}

/// [`computer_mark_on`] whose tooltip names it `name` ([`display_names`]).
pub fn computer_mark_on_named(
    server: &RemoteServer,
    unknown: bool,
    cutout: impl Into<crate::Color>,
    name: &str,
) -> crate::El {
    computer_mark_with(server, unknown, cutout, name)
}

fn computer_mark_with(
    server: &RemoteServer,
    unknown: bool,
    cutout: impl Into<crate::Color>,
    name: &str,
) -> crate::El {
    use crate::{Styled as _, div, faded, project_color};
    let color = project_color(&server.id);
    let size = COMPUTER_MARK_SIZE;
    div()
        .relative()
        .flex_none()
        .min_h(size)
        .min_w(size)
        .aspect_ratio(1.)
        .px(2.)
        .py(4.)
        .rounded((size * 0.25).round())
        .flex_row()
        .items_center()
        .justify_center()
        .bg(faded(color, 0.2))
        .text_color(color)
        .text_size((size * 0.46).round())
        .bold()
        .line_height(1.)
        .nowrap()
        .tooltip(format!("{name} · {}", state_label(server, unknown)))
        .child(server.initials.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("?"))
        .child(
            div()
                .absolute()
                .right(-2.)
                .bottom(-2.)
                .size(6.)
                .rounded_full()
                .bg(state_dot(server, unknown))
                .border_1()
                .border_color(cutout),
        )
}

/// What [`this_device_mark`] is called.
pub const THIS_DEVICE: &str = "This device";
/// [`this_device_mark`]'s tooltip, and what rows of this device's say.
pub const ON_THIS_DEVICE: &str = "On this device";

/// The mark of what's on this device, in a workspace about another
/// computer's project: a screen in a computer mark's shape and size
/// ([`COMPUTER_MARK_SIZE`]), with no connection dot. It never names the kind
/// of computer this is.
pub fn this_device_mark() -> crate::El {
    use crate::{Styled as _, div, faded, icon};
    let size = COMPUTER_MARK_SIZE;
    // The box a computer mark's two initials make, so the two grow alike
    // with the text size: the same padding round the same text, unseen,
    // with the screen drawn over it.
    div()
        .relative()
        .flex_none()
        .min_h(size)
        .min_w(size)
        .aspect_ratio(1.)
        .px(2.)
        .py(4.)
        .rounded((size * 0.25).round())
        .flex_row()
        .items_center()
        .justify_center()
        .bg(faded("text-muted", 0.15))
        .text_color("text-muted")
        .text_size((size * 0.46).round())
        .bold()
        .line_height(1.)
        .nowrap()
        .tooltip(ON_THIS_DEVICE)
        .child(div().opacity(0.).child("MM"))
        .child(
            div()
                .absolute()
                .inset(0.)
                .flex_row()
                .items_center()
                .justify_center()
                .child(icon("monitor").size((size * 0.67).round())),
        )
}

/// The paired computer a workspace tagged with `project` is about (its
/// server's id), if `paired` says it still is: that workspace's own
/// computer, whose panes and rows go unmarked. None for no tag, a local one,
/// or a forgotten computer's (whose marks come back everywhere).
pub fn tagged_server(project: Option<&str>, paired: impl Fn(&str) -> bool) -> Option<&str> {
    project.filter(|p| is_remote(p)).and_then(server_id).filter(|id| paired(id))
}

/// How many hex digits of its id a look-alike computer's name ends with at
/// first ([`display_names`]).
const SUFFIX_DIGITS: usize = 4;

/// Names for paired computers (`(id, name)`, in order) that tell look-alikes
/// apart: computers that share a name (ignoring case and spaces at the ends)
/// get the end of their id, as in "Ada's MacBook Pro (…3f9a)". It starts at
/// four hex digits and grows a digit at a time until every name is unique,
/// which it is by the whole id. Others keep their name.
pub fn disambiguated<'a>(servers: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<String> {
    let servers: Vec<(&str, &str)> = servers.into_iter().collect();
    let key = |name: &str| name.trim().to_lowercase();
    let shared: Vec<bool> = (servers.iter())
        .map(|(_, name)| servers.iter().filter(|(_, n)| key(n) == key(name)).count() > 1)
        .collect();
    let longest = servers.iter().map(|(id, _)| id.chars().count()).max().unwrap_or(0);
    let label = |digits: usize| -> Vec<String> {
        (servers.iter().zip(&shared))
            .map(|((id, name), shared)| {
                if !shared {
                    return (*name).to_owned();
                }
                let chars: Vec<char> = id.chars().collect();
                let tail: String = chars[chars.len().saturating_sub(digits)..].iter().collect();
                format!("{} (…{tail})", name.trim())
            })
            .collect()
    };
    let mut digits = SUFFIX_DIGITS;
    loop {
        let names = label(digits);
        let mut keys: Vec<String> = names.iter().map(|n| key(n)).collect();
        keys.sort_unstable();
        keys.dedup();
        if keys.len() == names.len() || digits >= longest {
            return names;
        }
        digits += 1;
    }
}

/// [`disambiguated`] names of `servers`, in their order.
pub fn display_names(servers: &[RemoteServer]) -> Vec<String> {
    disambiguated(servers.iter().map(|s| (s.id.as_str(), s.name.as_str())))
}

/// The paired computer `server_id`'s [`display_names`] name, if it's paired.
pub fn display_name(server_id: &str) -> Option<String> {
    let servers = host::remote_servers();
    let ix = servers.iter().position(|s| s.id == server_id)?;
    display_names(&servers).into_iter().nth(ix)
}

/// The computer's mark, which always leaves room for its initials.
pub fn computer_chip(server: &RemoteServer, unknown: bool, _shrinkable: bool) -> crate::El {
    computer_mark(server, unknown)
}

/// The computer's mark, which takes the same space in a narrow row.
pub fn computer_chip_in(server: &RemoteServer, unknown: bool, _room: f32) -> crate::El {
    computer_mark(server, unknown)
}

/// The computer's mark in a tab or other compact row.
pub fn computer_dot(server: &RemoteServer, unknown: bool) -> crate::El {
    computer_mark(server, unknown)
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
    /// Their [`display_names`], in the same order.
    names: Vec<String>,
    unknown: Vec<String>,
}

impl Computers {
    /// Read them from the host now.
    pub fn read() -> Self {
        let unknown =
            (host::remote_computers().into_iter()).filter(|c| c.unknown).map(|c| c.id).collect();
        Computers::from_parts(host::remote_servers(), unknown)
    }

    /// From what was read already: the paired `servers`, and the ids of
    /// those that no longer recognise this one.
    pub fn from_parts(servers: Vec<RemoteServer>, unknown: Vec<String>) -> Self {
        Computers { names: display_names(&servers), servers, unknown }
    }

    /// The paired computers, in Settings' order.
    pub fn servers(&self) -> &[RemoteServer] {
        &self.servers
    }

    /// Whether `server_id` is paired (not forgotten).
    pub fn is_paired(&self, server_id: &str) -> bool {
        self.servers.iter().any(|s| s.id == server_id)
    }

    /// Paired computer `server_id`, and whether it no longer recognises this one.
    pub fn server(&self, server_id: &str) -> Option<(&RemoteServer, bool)> {
        let server = self.servers.iter().find(|s| s.id == server_id)?;
        Some((server, self.unknown.contains(&server.id)))
    }

    /// Paired computer `server_id`'s name, told apart from look-alikes
    /// ([`display_names`]).
    pub fn name(&self, server_id: &str) -> Option<&str> {
        let ix = self.servers.iter().position(|s| s.id == server_id)?;
        self.names.get(ix).map(String::as_str)
    }

    /// Paired computer `server_id`'s mark, its tooltip naming it as
    /// [`Computers::name`] does.
    pub fn mark(&self, server_id: &str) -> Option<crate::El> {
        self.mark_on(server_id, "surface")
    }

    /// [`Computers::mark`] on a `cutout` background (its status dot's edge).
    pub fn mark_on(&self, server_id: &str, cutout: impl Into<crate::Color>) -> Option<crate::El> {
        let (server, unknown) = self.server(server_id)?;
        let name = self.name(server_id).unwrap_or(&server.name);
        Some(computer_mark_on_named(server, unknown, cutout, name))
    }

    /// [`pane_chip`], from what was read.
    pub fn chip(&self, reference: &str, _shrinkable: bool) -> Option<crate::El> {
        self.mark(pane_server(reference)?)
    }

    /// [`computer_chip_in`] `room` px for `reference`, from what was read.
    pub fn chip_in(&self, reference: &str, _room: f32) -> Option<crate::El> {
        self.mark(pane_server(reference)?)
    }

    /// The title of a paired computer's declared panel.
    pub fn panel_title(&self, reference: &str) -> Option<String> {
        let (_, inner) = computer_reference(reference)?;
        inner.starts_with("panel:").then_some(())?;
        host::computer_titles(&[reference.to_owned()]).into_iter().next().flatten()
    }

    /// [`computer_dot`] for `reference`, from what was read.
    pub fn dot(&self, reference: &str) -> Option<crate::El> {
        self.mark(pane_server(reference)?)
    }

    /// The computer a pane's `reference` is on, if it's paired, and whether
    /// it no longer recognises this one.
    pub fn of(&self, reference: &str) -> Option<(&RemoteServer, bool)> {
        self.server(pane_server(reference)?)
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
/// The "No project" group ([`NO_PROJECT_PATH`]) reads "No project".
pub fn project_name(path: &str) -> &str {
    if path == NO_PROJECT_PATH {
        return "No project";
    }
    path.trim_end_matches('/').rsplit('/').find(|s| !s.is_empty()).unwrap_or(path)
}

/// How project `path` on a paired computer reads among `projects`, that
/// computer's list: its name there (else its folder's), with its path when
/// another reads the same, so two can't pass for one ([`project_labels`]).
/// One not listed reads as its folder, told apart from the listed ones.
pub fn project_label(projects: &[crate::host::RemoteProject], path: &str) -> String {
    let mut places: Vec<(String, &str)> =
        projects.iter().map(|p| (p.name.clone(), p.path.as_str())).collect();
    let at = match places.iter().position(|(_, p)| *p == path) {
        Some(at) => at,
        None => {
            places.push((String::new(), path));
            places.len() - 1
        }
    };
    project_labels(&places).swap_remove(at)
}

/// The labels of projects `places` (name, path) on one computer, every one
/// different from the others (ignoring case) unless two share a path.
/// Each reads as its name (its folder's if it has none); one whose label
/// another's equals adds its path, "app (/w/app)"; one that still collides
/// (another's name may be any text) reads as its path alone.
pub fn project_labels(places: &[(String, &str)]) -> Vec<String> {
    let label = |(name, path): &(String, &str), stage: u8| {
        let name = if name.trim().is_empty() { project_name(path) } else { name.trim() };
        match stage {
            0 => name.to_owned(),
            1 => format!("{name} ({path})"),
            _ => (*path).to_owned(),
        }
    };
    let mut stages = vec![0_u8; places.len()];
    loop {
        let labels: Vec<String> =
            places.iter().zip(&stages).map(|(place, stage)| label(place, *stage)).collect();
        let keys: Vec<String> = labels.iter().map(|l| l.to_lowercase()).collect();
        let mut changed = false;
        for (i, stage) in stages.iter_mut().enumerate() {
            let twin = keys.iter().enumerate().any(|(j, key)| j != i && *key == keys[i]);
            if twin && *stage < 2 {
                *stage += 1;
                changed = true;
            }
        }
        if !changed {
            return labels;
        }
    }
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

/// The effort a remote thread or draft runs at on a model taking `levels`:
/// its chosen one if the model takes it, else what its computer pins (high,
/// else the model's top level), as the phone shows it. None for a model
/// without levels.
pub fn effort(info: &ThreadInfo, levels: &[String]) -> Option<String> {
    if let Some(effort) = info.effort.as_ref().filter(|e| levels.contains(e)) {
        return Some(effort.clone());
    }
    if levels.iter().any(|l| l == "high") {
        return Some("high".to_owned());
    }
    levels.last().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colliding_project_labels_show_their_paths() {
        let project = |path: &str, name: &str| crate::host::RemoteProject {
            id: format!("remote:b:{path}"),
            path: path.into(),
            name: name.into(),
            threads: Vec::new(),
            git: None,
        };
        let projects =
            [project("/w/app", "app"), project("/old/app", "App"), project("/w/site", "Site")];
        assert_eq!(project_label(&projects, "/w/app"), "app (/w/app)");
        assert_eq!(project_label(&projects, "/old/app"), "App (/old/app)");
        assert_eq!(project_label(&projects, "/w/site"), "Site");
        // Not listed: its folder's name, unless a listed one reads the same.
        assert_eq!(project_label(&projects, "/x/notes"), "notes");
        assert_eq!(project_label(&projects, "/x/site"), "site (/x/site)");
        // Another's name may be any text, even a label with a path: the
        // labels as shown still differ.
        let projects =
            [project("/w/app", "app"), project("/z/b", "app"), project("/y", "app (/w/app)")];
        let labels: Vec<String> =
            projects.iter().map(|p| project_label(&projects, &p.path)).collect();
        assert_eq!(labels, ["/w/app", "app (/z/b)", "app (/w/app) (/y)"]);
        let mut keys: Vec<String> = labels.iter().map(|l| l.to_lowercase()).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), 3);
    }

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
            initials: None,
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
        assert_eq!(project_name(NO_PROJECT_PATH), "No project");
        assert!(is_no_project(NO_PROJECT_PATH));
        assert!(is_no_project("remote:0123456789abcdef:hal:no-project"));
        assert!(!is_no_project("remote:0123456789abcdef:/srv/no-project"));
        assert!(!is_no_project("/srv/hal:no-project"));
    }

    #[test]
    fn look_alike_computers_get_the_end_of_their_ids_growing_until_unique() {
        // Distinct names stay as they are.
        assert_eq!(
            disambiguated([("0123456789abcdef", "Build box"), ("fedcba9876543210", "Laptop")]),
            ["Build box", "Laptop"]
        );
        // Same name (ignoring case): four hex digits.
        assert_eq!(
            disambiguated([
                ("0123456789ab3f9a", "Ada's MacBook Pro"),
                ("fedcba98765411c2", "ada's macbook pro "),
                ("aaaaaaaaaaaaaaaa", "Build box"),
            ]),
            ["Ada's MacBook Pro (…3f9a)", "ada's macbook pro (…11c2)", "Build box"]
        );
        // Same name and the same last four digits: it grows until they differ.
        assert_eq!(
            disambiguated([("0123456789a13f9a", "Box"), ("fedcba9876523f9a", "Box")]),
            ["Box (…13f9a)", "Box (…23f9a)"]
        );
        assert_eq!(
            disambiguated([("0000000000013f9a", "Box"), ("0000000000023f9a", "Box")]),
            ["Box (…13f9a)", "Box (…23f9a)"]
        );
        // A name that reads like another's label grows it too. (The host's
        // copy, `mirror::display_name`, asserts this same table.)
        assert_eq!(
            disambiguated([
                ("0123456789ab3f9a", "Box"),
                ("fedcba9876543f9b", "Box"),
                ("1111111111111111", "Box (…3f9a)"),
            ]),
            ["Box (…b3f9a)", "Box (…43f9b)", "Box (…3f9a)"]
        );
    }

    #[test]
    fn a_workspaces_own_computer_is_its_paired_remote_tag() {
        let paired = |id: &str| id == "0123456789abcdef";
        assert_eq!(
            tagged_server(Some("remote:0123456789abcdef:/Users/me/app"), paired),
            Some("0123456789abcdef")
        );
        // Forgotten: its marks come back.
        assert_eq!(tagged_server(Some("remote:fedcba9876543210:/Users/me/app"), paired), None);
        assert_eq!(tagged_server(Some("/Users/me/app"), paired), None);
        assert_eq!(tagged_server(None, paired), None);
    }
}
